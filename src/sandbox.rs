//! Runs nushell code inside a WebAssembly sandbox.
//!
//! The nushell engine (the `sandbox` crate) is compiled to `wasm32-wasip1`
//! and embedded in this binary. Each evaluation gets a brand-new wasmtime
//! instance with:
//!
//! * **No filesystem.** No directories are preopened, so the guest's WASI
//!   filesystem calls have nothing to operate on. The host's disk is
//!   unreachable, not merely disallowed.
//! * **No network.** WASI preview 1 has no way to open sockets.
//! * **No environment and no arguments** other than the table width. The
//!   bot's own environment (including the Discord token) is invisible.
//! * **stdin/stdout in memory.** The code goes in through an in-memory pipe and
//!   the result comes back through a size-capped in-memory pipe.
//! * **Hard limits enforced by wasmtime, from outside the guest:**
//!   - CPU time, via epoch interruption: when the deadline passes the guest
//!     traps at its next loop iteration or function call, whatever it's doing.
//!   - Memory, via a store limiter: growing linear memory past the cap traps.
//!   - Stack depth: overflowing the wasm stack traps instead of crashing.
//!
//! A trap only ever ends that one instance. Its memory is freed when the
//! `Store` is dropped, and nothing carries over to the next evaluation.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use wasmtime::{
    Config, Engine, InstancePre, Linker, Module, ResourceLimiter, Store, StoreLimits,
    StoreLimitsBuilder, Trap,
};
use wasmtime_wasi::p1::{self, WasiP1Ctx};
use wasmtime_wasi::p2::pipe::{MemoryInputPipe, MemoryOutputPipe};
use wasmtime_wasi::{I32Exit, WasiCtxBuilder};

/// The compiled nushell sandbox, built by build.rs.
static SANDBOX_WASM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nu-sandbox.wasm"));

/// How often the epoch ticker advances. Timeouts are rounded up to this.
const EPOCH_TICK: Duration = Duration::from_millis(10);

/// Maximum size of the wasm call stack. Overflowing it is a clean trap.
const MAX_WASM_STACK: usize = 16 * 1024 * 1024;

/// Native stack for the thread that runs the guest. Must comfortably exceed
/// `MAX_WASM_STACK` because the wasm stack lives on this thread's stack.
/// This is reserved address space, not committed memory.
const HOST_THREAD_STACK: usize = 4 * MAX_WASM_STACK;

/// Upper bound on what the guest may write to stdout. The guest truncates its
/// own output below this (to 80 KiB); this cap is the host-enforced guarantee.
const MAX_STDOUT_BYTES: usize = 96 * 1024;

#[derive(Debug, Clone)]
pub struct Limits {
    /// Wall-clock time the evaluation may take.
    pub timeout: Duration,
    /// Maximum linear memory of the instance, in bytes.
    pub memory_bytes: usize,
    /// Width tables are rendered at.
    pub table_width: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            memory_bytes: 256 * 1024 * 1024,
            table_width: 80,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum EvalError {
    /// Nushell reported an error (parse, compile or runtime). Contains the
    /// rendered diagnostic.
    Nushell(String),
    /// The code ran longer than the time limit and was stopped.
    Timeout,
    /// The code tried to use more memory than allowed and was stopped.
    OutOfMemory,
    /// The code recursed too deeply and was stopped.
    StackOverflow,
    /// The sandbox stopped for some other reason (e.g. a bug in nushell that
    /// made it panic). Contains a description for the logs.
    Crashed(String),
}

struct State {
    wasi: WasiP1Ctx,
    limits: Limiter,
}

/// wasmtime's `StoreLimits`, plus a note of whether it ever refused memory.
/// Once it has, the memory cap is why the guest stopped, whatever error
/// wasmtime or the guest then reported.
struct Limiter {
    limits: StoreLimits,
    memory_refused: bool,
}

impl ResourceLimiter for Limiter {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let allowed = self.limits.memory_growing(current, desired, maximum);
        if !matches!(allowed, Ok(true)) {
            self.memory_refused = true;
        }
        allowed
    }

    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.memory_refused = true;
        self.limits.memory_grow_failed(error)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.limits.table_growing(current, desired, maximum)
    }

    fn table_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.limits.table_grow_failed(error)
    }

    fn instances(&self) -> usize {
        self.limits.instances()
    }

    fn tables(&self) -> usize {
        self.limits.tables()
    }

    fn memories(&self) -> usize {
        self.limits.memories()
    }
}

/// A compiled sandbox, ready to run code. Cheap to share between threads;
/// compile it once at startup.
#[derive(Clone)]
pub struct Sandbox {
    inner: Arc<Inner>,
}

struct Inner {
    engine: Engine,
    pre: InstancePre<State>,
}

impl Sandbox {
    /// Compile the embedded nushell sandbox. This takes a few seconds.
    pub fn new() -> wasmtime::Result<Self> {
        let mut config = Config::new();
        config.epoch_interruption(true);
        config.max_wasm_stack(MAX_WASM_STACK);
        // wasmtime-wasi enables wasmtime's async support, which requires this
        // to be at least max_wasm_stack. We only make synchronous calls.
        config.async_stack_size(2 * MAX_WASM_STACK);
        let engine = Engine::new(&config)?;

        let module = Module::new(&engine, SANDBOX_WASM)?;
        let mut linker: Linker<State> = Linker::new(&engine);
        p1::add_to_linker_sync(&mut linker, |state: &mut State| &mut state.wasi)?;
        let pre = linker.instantiate_pre(&module)?;

        // Advance the engine's epoch on a timer; each store's deadline is
        // measured in these ticks. The thread holds only a weak reference so
        // it stops when the engine is dropped.
        let weak = engine.weak();
        thread::Builder::new()
            .name("wasm-epoch".into())
            .spawn(move || {
                while let Some(engine) = weak.upgrade() {
                    engine.increment_epoch();
                    drop(engine);
                    thread::sleep(EPOCH_TICK);
                }
            })?;

        Ok(Self {
            inner: Arc::new(Inner { engine, pre }),
        })
    }

    /// Evaluate `source` in a fresh instance. Blocks until it finishes or a
    /// limit is hit, so call it from a blocking context.
    pub fn run(&self, source: &str, limits: &Limits) -> Result<String, EvalError> {
        let inner = self.inner.clone();
        let source = source.to_owned();
        let limits = limits.clone();
        // Run on a dedicated thread with a stack big enough for MAX_WASM_STACK.
        thread::Builder::new()
            .name("nu-sandbox".into())
            .stack_size(HOST_THREAD_STACK)
            .spawn(move || inner.run(source, &limits))
            .map_err(|e| EvalError::Crashed(format!("could not start sandbox thread: {e}")))?
            .join()
            .unwrap_or_else(|_| Err(EvalError::Crashed("sandbox thread panicked".into())))
    }
}

impl Inner {
    fn run(&self, source: String, limits: &Limits) -> Result<String, EvalError> {
        let stdout = MemoryOutputPipe::new(MAX_STDOUT_BYTES);
        let wasi = guest_wasi(source, stdout.clone(), limits.table_width);

        let store_limits = StoreLimitsBuilder::new()
            .memory_size(limits.memory_bytes)
            .instances(1)
            .memories(1)
            .tables(4)
            .trap_on_grow_failure(true)
            .build();

        let mut store = Store::new(
            &self.engine,
            State {
                wasi,
                limits: Limiter {
                    limits: store_limits,
                    memory_refused: false,
                },
            },
        );
        store.limiter(|state| &mut state.limits);
        let ticks = limits
            .timeout
            .as_millis()
            .div_ceil(EPOCH_TICK.as_millis())
            .max(1) as u64;
        store.set_epoch_deadline(ticks);

        let instance = self
            .pre
            .instantiate(&mut store)
            .map_err(|e| classify(e, &store))?;
        let start = instance
            .get_typed_func::<(), ()>(&mut store, "_start")
            .map_err(|e| EvalError::Crashed(format!("sandbox has no _start: {e}")))?;

        match start.call(&mut store, ()) {
            Ok(()) => {}
            // `main` returning normally ends with proc_exit(0).
            Err(e) if e.downcast_ref::<I32Exit>().is_some_and(|exit| exit.0 == 0) => {}
            Err(e) => return Err(classify(e, &store)),
        }
        drop(store);

        let output = stdout.contents();
        let output = String::from_utf8_lossy(&output);
        match output.split_once('\n') {
            Some(("ok", rest)) => Ok(rest.to_string()),
            Some(("error", rest)) => Err(EvalError::Nushell(rest.to_string())),
            _ => Err(EvalError::Crashed(format!(
                "unexpected sandbox output: {:?}",
                output.chars().take(200).collect::<String>()
            ))),
        }
    }
}

/// The guest's entire view of the outside world. This is the isolation
/// boundary, so keep it minimal: no preopened directories (so no filesystem),
/// no environment variables, no network, stderr discarded. The guest gets
/// stdin, stdout, its arguments, clocks and random numbers, nothing else.
/// `tests::wasi_context_exposes_nothing` checks this from inside a guest.
fn guest_wasi(source: String, stdout: MemoryOutputPipe, table_width: usize) -> WasiP1Ctx {
    WasiCtxBuilder::new()
        .stdin(MemoryInputPipe::new(source))
        .stdout(stdout)
        .args(&["nu-sandbox", &table_width.to_string()])
        .build_p1()
}

fn classify(err: wasmtime::Error, store: &Store<State>) -> EvalError {
    if store.data().limits.memory_refused {
        return EvalError::OutOfMemory;
    }
    if let Some(trap) = err.downcast_ref::<Trap>() {
        return match trap {
            Trap::Interrupt => EvalError::Timeout,
            Trap::StackOverflow => EvalError::StackOverflow,
            Trap::MemoryOutOfBounds if overflowed_shadow_stack(&err) => EvalError::StackOverflow,
            _ => EvalError::Crashed(format!("{err:?}")),
        };
    }
    if let Some(exit) = err.downcast_ref::<I32Exit>() {
        return EvalError::Crashed(format!("sandbox exited with status {}", exit.0));
    }
    EvalError::Crashed(format!("{err:?}"))
}

/// Whether a memory fault came from the guest overflowing its shadow stack:
/// the Rust stack it keeps in linear memory (`GUEST_STACK_BYTES` in build.rs).
/// rustc puts that stack at the very bottom of memory, so overflowing it
/// wraps the stack pointer round to just under 4 GiB, and the next access
/// faults there. Code gets this far by raising `$env.config.recursion_limit`
/// and recursing.
fn overflowed_shadow_stack(err: &wasmtime::Error) -> bool {
    // wasmtime only exposes the address in the message: "memory fault at
    // wasm address 0x... in linear memory of size 0x...".
    let text = format!("{err:?}");
    let Some((_, rest)) = text.split_once("memory fault at wasm address 0x") else {
        return false;
    };
    let hex: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
    // Within 16 MiB (the shadow stack's size) of 4 GiB.
    u64::from_str_radix(&hex, 16).is_ok_and(|addr| addr >= 0xFF00_0000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;
    use std::time::Instant;

    fn sandbox() -> &'static Sandbox {
        static SANDBOX: OnceLock<Sandbox> = OnceLock::new();
        SANDBOX.get_or_init(|| Sandbox::new().expect("compiling the sandbox"))
    }

    fn run(source: &str) -> Result<String, EvalError> {
        sandbox().run(source, &Limits::default())
    }

    fn run_with(source: &str, limits: Limits) -> Result<String, EvalError> {
        sandbox().run(source, &limits)
    }

    fn ok(source: &str) -> String {
        match run(source) {
            Ok(out) => out,
            Err(err) => panic!("{source:?} failed: {err:?}"),
        }
    }

    fn nu_err(source: &str) -> String {
        match run(source) {
            Err(EvalError::Nushell(msg)) => msg,
            other => panic!("{source:?} should have errored, got {other:?}"),
        }
    }

    fn short_timeout() -> Limits {
        Limits {
            timeout: Duration::from_millis(500),
            ..Default::default()
        }
    }

    /// Checks the WASI context itself (not just nushell's command list): a
    /// tiny hand-written guest asks WASI for environment variables,
    /// preopened directories and arguments directly.
    #[test]
    fn wasi_context_exposes_nothing() {
        const GUEST: &str = r#"
            (module
              (import "wasi_snapshot_preview1" "environ_sizes_get"
                (func $environ_sizes_get (param i32 i32) (result i32)))
              (import "wasi_snapshot_preview1" "fd_prestat_get"
                (func $fd_prestat_get (param i32 i32) (result i32)))
              (import "wasi_snapshot_preview1" "args_sizes_get"
                (func $args_sizes_get (param i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "env_count") (result i32)
                (drop (call $environ_sizes_get (i32.const 0) (i32.const 4)))
                (i32.load (i32.const 0)))
              (func (export "prestat_errno") (param $fd i32) (result i32)
                (call $fd_prestat_get (local.get $fd) (i32.const 16)))
              (func (export "arg_count") (result i32)
                (drop (call $args_sizes_get (i32.const 0) (i32.const 4)))
                (i32.load (i32.const 0))))
        "#;
        // WASI errno for "bad file descriptor".
        const EBADF: i32 = 8;

        // The test process has environment variables (PATH at least) and the
        // guest must see none. (No set_var here: changing the environment
        // while other test threads read it is undefined behaviour on Unix.)
        assert!(std::env::vars_os().next().is_some());

        let engine = Engine::default();
        let module = Module::new(&engine, GUEST).unwrap();
        let mut linker: Linker<WasiP1Ctx> = Linker::new(&engine);
        p1::add_to_linker_sync(&mut linker, |wasi| wasi).unwrap();
        let wasi = guest_wasi("".into(), MemoryOutputPipe::new(16), 80);
        let mut store = Store::new(&engine, wasi);
        let instance = linker.instantiate(&mut store, &module).unwrap();

        let env_count = instance
            .get_typed_func::<(), i32>(&mut store, "env_count")
            .unwrap();
        assert_eq!(
            env_count.call(&mut store, ()).unwrap(),
            0,
            "guest can see env vars"
        );

        let prestat = instance
            .get_typed_func::<i32, i32>(&mut store, "prestat_errno")
            .unwrap();
        // fd 3 is where the first preopened directory would be.
        for fd in 3..16 {
            assert_eq!(
                prestat.call(&mut store, fd).unwrap(),
                EBADF,
                "guest has a preopened directory at fd {fd}"
            );
        }

        let arg_count = instance
            .get_typed_func::<(), i32>(&mut store, "arg_count")
            .unwrap();
        assert_eq!(arg_count.call(&mut store, ()).unwrap(), 2);
    }

    #[test]
    fn compiles_quickly_enough() {
        let start = Instant::now();
        let _ = sandbox();
        eprintln!("sandbox ready after {:?}", start.elapsed());
    }

    #[test]
    fn arithmetic() {
        assert_eq!(ok("[1 2 3] | math sum").trim(), "6");
    }

    #[test]
    fn nothing_renders_empty() {
        assert_eq!(ok("null"), "");
        assert_eq!(ok("let x = 1"), "");
    }

    #[test]
    fn language_features() {
        assert_eq!(
            ok("def double [x] { $x * 2 }\nlet y = 21\ndouble $y").trim(),
            "42"
        );
        assert_eq!(
            ok("mut x = 0; for i in 1..10 { $x += $i }; $x").trim(),
            "55"
        );
        assert_eq!(
            ok("try { error make {msg: 'x'} } catch { 'caught' }").trim(),
            "caught"
        );
    }

    #[test]
    fn renders_tables_without_ansi() {
        let out = ok("[[name size]; [a 1] [b 2]]");
        assert!(out.contains("name"), "{out}");
        assert!(!out.contains('\x1b'), "ANSI escape in output: {out:?}");
        let out = ok("[{a: ('x' | fill -c x -w 300)}]");
        for line in out.lines() {
            assert!(line.chars().count() <= 80, "line too wide: {line:?}");
        }
    }

    #[test]
    fn commands_that_need_host_services_work() {
        // Clock, randomness and help all have to work inside wasm32-wasip1.
        let mut failures = vec![];
        for (src, check) in [
            (
                "date now | format date '%Y'",
                Box::new(|o: &str| !o.trim().is_empty()) as Box<dyn Fn(&str) -> bool>,
            ),
            ("random int 1..1", Box::new(|o: &str| o.trim() == "1")),
            (
                "random uuid | str length",
                Box::new(|o: &str| o.trim() == "36"),
            ),
            ("help str upcase", Box::new(|o: &str| o.contains("upcase"))),
            (
                "help commands | length",
                Box::new(|o: &str| o.trim().parse::<u32>().is_ok_and(|n| n > 100)),
            ),
        ] {
            match run(src) {
                Ok(out) if check(&out) => {}
                other => failures.push(format!("{src}: {other:?}")),
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn errors_are_reported() {
        let msg = nu_err("1 + 'a'");
        assert!(!msg.contains('\x1b'), "{msg:?}");
        assert!(nu_err("error make {msg: 'boom'}").contains("boom"));
        assert!(matches!(run("let = "), Err(EvalError::Nushell(_))));
    }

    #[test]
    fn host_access_is_impossible() {
        for cmd in [
            "rm welcome.txt",
            "mkdir x",
            "glob *",
            "path exists",
            "'Cargo.toml' | path type",
            "'x' o> redirected.txt",
            "source Cargo.toml",
            "use std",
            "run foo.nu",
            "^whoami",
            "run-external whoami",
            "exec whoami",
            "sys host",
            "ps",
            "http get https://example.com",
            "port",
        ] {
            assert!(run(cmd).is_err(), "{cmd:?} should not be available");
        }
        assert!(!std::path::Path::new("x").exists());
        assert!(!std::path::Path::new("redirected.txt").exists());
    }

    /// Everything `welcome.txt` suggests trying has to work.
    #[test]
    fn welcome_examples_work() {
        let welcome = include_str!("../sandbox/files/welcome.txt");
        let examples: Vec<&str> = welcome
            .split_once("Things to try:")
            .expect("welcome.txt lists things to try")
            .1
            .lines()
            .skip(1)
            .take_while(|line| !line.trim().is_empty())
            .map(str::trim)
            .collect();
        assert!(examples.len() >= 5, "{examples:?}");
        for example in examples {
            match run(example) {
                Ok(out) if !out.trim().is_empty() => {}
                other => panic!("{example:?}: {other:?}"),
            }
        }
    }

    /// Every example in docs/examples.md has to work. The ones marked
    /// `<!-- error -->` have to fail with a nushell error instead.
    #[test]
    fn documented_examples_work() {
        let doc = include_str!("../docs/examples.md");
        let mut lines = doc.lines();
        let mut expect_error = false;
        let mut count = 0;
        while let Some(line) = lines.next() {
            match line.trim_end() {
                "<!-- error -->" => expect_error = true,
                "```nu" => {
                    let code = lines
                        .by_ref()
                        .take_while(|line| line.trim_end() != "```")
                        .collect::<Vec<_>>()
                        .join("\n");
                    match (run(&code), expect_error) {
                        (Ok(out), false) if !out.trim().is_empty() => {}
                        (Err(EvalError::Nushell(_)), true) => {}
                        (other, _) => panic!("{code:?}: {other:?}"),
                    }
                    expect_error = false;
                    count += 1;
                }
                _ => {}
            }
        }
        assert!(count >= 20, "only found {count} examples");
    }

    /// `version`, `$env` and `$nu` work, and describe the sandbox rather
    /// than the host.
    #[test]
    fn version_env_and_nu_describe_the_sandbox() {
        assert_eq!(ok("version | get build_target").trim(), "wasm32-wasip1");
        assert_eq!(ok("$env.NU_VERSION"), ok("version | get version"));
        assert_eq!(
            ok("$env | columns | str join ','").trim(),
            "HOME,NU_VERSION,PWD,config"
        );
        assert_eq!(ok("$nu.os-info.name").trim(), "wasi");
        assert_eq!(ok("$nu.home-dir").trim(), "/");
        let nu = ok("$nu | to nuon");
        assert!(!nu.contains(env!("CARGO_MANIFEST_DIR")), "{nu}");
    }

    /// The file commands only see the in-memory filesystem: host files can't
    /// be read, and saved files never reach the host.
    #[test]
    fn file_commands_only_see_the_in_memory_filesystem() {
        assert_eq!(
            ok("ls / | get name | str join ','").trim(),
            "/data,/logs,/welcome.txt"
        );
        assert_eq!(ok("ls **/* | where type == file | length").trim(), "7");
        assert_eq!(ok("open data/people.csv | length").trim(), "8");
        assert_eq!(ok("cd ~; pwd").trim(), "/");

        let manifest = format!("{}/Cargo.toml", env!("CARGO_MANIFEST_DIR"));
        for path in [
            "Cargo.toml",
            "../Cargo.toml",
            "../../../../Cargo.toml",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "~/.ssh/id_rsa",
            ".env",
            manifest.as_str(),
        ] {
            let msg = nu_err(&format!("open '{path}'"));
            assert!(msg.contains("not exist"), "{path}: {msg}");
        }

        let out = ok("'secret' | save leak.txt; open leak.txt");
        assert_eq!(out.trim(), "secret");
        assert!(!std::path::Path::new("leak.txt").exists());
        // Each run starts again from the staged files.
        assert!(nu_err("open leak.txt").contains("not exist"));
    }

    #[test]
    fn host_environment_is_invisible() {
        // The test process has environment variables (PATH at least); none
        // of them show up. (No set_var here: changing the environment while
        // other test threads read it is undefined behaviour on Unix.)
        assert!(std::env::vars_os().next().is_some());
        assert_eq!(
            ok("$env | columns | str join ','").trim(),
            "HOME,NU_VERSION,PWD,config"
        );
        assert_eq!(ok("[$env.HOME $env.PWD] | str join ','").trim(), "/,/");
    }

    /// The memory cap is reported as such however the guest then fails,
    /// including when wasmtime itself can't grow the memory.
    #[test]
    fn refused_memory_is_remembered() {
        let limiter = || Limiter {
            limits: StoreLimitsBuilder::new()
                .memory_size(1024)
                .trap_on_grow_failure(true)
                .build(),
            memory_refused: false,
        };
        let mut l = limiter();
        assert!(l.memory_growing(0, 512, None).unwrap());
        assert!(!l.memory_refused);
        assert!(l.memory_growing(512, 2048, None).is_err());
        assert!(l.memory_refused);

        let mut l = limiter();
        assert!(
            l.memory_grow_failed(wasmtime::format_err!("too big"))
                .is_err()
        );
        assert!(l.memory_refused);
    }

    #[test]
    fn infinite_loops_are_killed() {
        for src in [
            "loop {}",
            "while true {}",
            "loop { 1 | ignore }",
            "def f [] { loop {} }; f",
        ] {
            let start = Instant::now();
            assert_eq!(
                run_with(src, short_timeout()),
                Err(EvalError::Timeout),
                "{src}"
            );
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "{src} took {:?}",
                start.elapsed()
            );
        }
    }

    #[test]
    fn infinite_streams_are_killed() {
        let result = run_with("1.. | each { |x| $x * 2 } | math sum", short_timeout());
        assert_eq!(result, Err(EvalError::Timeout));
    }

    #[test]
    fn memory_is_capped() {
        let limits = Limits {
            memory_bytes: 128 * 1024 * 1024,
            ..Default::default()
        };
        let result = run_with("seq 1 50_000_000 | collect | length", limits.clone());
        assert_eq!(result, Err(EvalError::OutOfMemory));
        let result = run_with(
            "0..10_000_000 | each { |x| [$x $x $x] } | flatten | length",
            limits,
        );
        assert!(
            matches!(
                result,
                Err(EvalError::OutOfMemory) | Err(EvalError::Timeout)
            ),
            "{result:?}"
        );
        // ...and the sandbox still works afterwards.
        assert_eq!(ok("1 + 1").trim(), "2");
    }

    #[test]
    fn recursion_is_contained() {
        assert!(run("def f [] { f }; f").is_err());
        // Without nushell's own limit, the guest runs out of stack instead.
        let unlimited = run("$env.config.recursion_limit = 100000; def f [] { f }; f");
        assert!(
            matches!(unlimited, Err(EvalError::StackOverflow)),
            "{unlimited:?}"
        );
        assert!(run("def f [n] { if $n == 0 { 0 } else { 1 + (f ($n - 1)) } }; f 40").is_ok());
    }

    // A Discord message is at most 2000 characters, so these are about the
    // deepest inputs a user can send. They may fail, but only cleanly.
    #[test]
    fn deep_nesting_is_contained() {
        for src in [
            format!("{}1{}", "(".repeat(990), ")".repeat(990)),
            format!("{}1{}", "[".repeat(990), "]".repeat(990)),
            format!("{}1{}", "{a:".repeat(490), "}".repeat(490)),
            format!("{}1{}", "do {".repeat(490), "}".repeat(490)),
            "0..5000 | reduce -f [] {|it, acc| [$acc] } | to json".to_string(),
            "0..5000 | reduce -f {} {|it, acc| {a: $acc} } | table -e".to_string(),
        ] {
            let result = run(&src);
            assert!(
                !matches!(result, Err(EvalError::Crashed(_))),
                "{}: {result:?}",
                &src[..40]
            );
        }
        assert_eq!(ok("1 + 1").trim(), "2");
    }

    #[test]
    fn huge_output_is_capped() {
        let out = ok("1..200000 | each { |x| $'line ($x)' } | str join (char nl)");
        assert!(out.len() <= MAX_STDOUT_BYTES, "{}", out.len());
    }

    #[test]
    fn concurrent_runs_are_independent() {
        let handles: Vec<_> = (0..4)
            .map(|i| thread::spawn(move || run(&format!("let x = {i}; $x * 10"))))
            .collect();
        for (i, h) in handles.into_iter().enumerate() {
            assert_eq!(h.join().unwrap().unwrap().trim(), (i * 10).to_string());
        }
    }

    /// Not a real test: `cargo test samples -- --ignored --nocapture` prints
    /// what some replies look like.
    #[test]
    #[ignore]
    fn samples() {
        for src in [
            "ls",
            "open data/people.csv | where age > 40",
            "open nope.txt",
            "[[name lang]; [nushell rust] [discord-bot rust]]",
            "1 + 'a'",
            "loop {}",
            "def f [] { f }; f",
            "seq 1 100_000_000 | collect | length",
        ] {
            let result = run(src);
            for message in crate::message::format_reply(src, &result, 5) {
                println!("{message}\n");
            }
        }
    }
}
