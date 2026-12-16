//! Parse, evaluate and render a snippet of nushell code.
//!
//! This runs inside the WebAssembly sandbox. There are no time limits here:
//! the host (wasmtime) enforces time, memory and stack limits from outside
//! and simply kills the instance if they're exceeded.

// `ShellError` is nushell's own (large) error type; boxing it here gains nothing.
#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use nu_engine::eval_block;
use nu_parser::parse;
use nu_protocol::{
    IntoValue, NU_VARIABLE_ID, PipelineData, ShellError, Span, UseAnsiColoring, Value,
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
    format_cli_error, ir, record,
};

use crate::context::create_sandboxed_context;
use crate::vfs;

/// Evaluate `source` in a fresh sandboxed engine.
///
/// `Ok` holds the rendered output (empty if the code produced nothing),
/// `Err` holds a rendered nushell diagnostic (parse, compile or runtime).
pub fn evaluate(source: &str, table_width: usize) -> Result<String, String> {
    // Discord can't show ANSI escapes (colours), so remove any the code
    // produced: `ansi red`, say, or `table` after turning colours on.
    match evaluate_unstripped(source, table_width) {
        Ok(out) => Ok(strip_ansi(out)),
        Err(err) => Err(strip_ansi(err)),
    }
}

fn evaluate_unstripped(source: &str, table_width: usize) -> Result<String, String> {
    let started = Instant::now();
    let mut engine_state = create_sandboxed_context();
    // Start from the staged files, whatever an earlier evaluation saved.
    vfs::reset();
    let startup_time = started.elapsed();

    // Parse and compile.
    let block = {
        let mut working_set = StateWorkingSet::new(&engine_state);
        let block = parse(&mut working_set, Some("discord"), source.as_bytes(), false);

        if let Some(err) = working_set.parse_errors.first() {
            return Err(format_cli_error(None, &working_set, err, None));
        }
        if let Some(err) = working_set.compile_errors.first() {
            return Err(format_cli_error(None, &working_set, err, None));
        }

        let delta = working_set.render();
        engine_state
            .merge_delta(delta)
            .map_err(|err| shell_error(&engine_state, &err))?;
        block
    };

    // Evaluate, capturing output as values instead of printing it.
    let mut stack = starting_stack(&engine_state, startup_time);
    let output =
        eval_block::<WithoutDebug>(&engine_state, &mut stack, &block, PipelineData::empty())
            .map_err(|err| shell_error(&engine_state, &err))?
            .body;

    render(&engine_state, &mut stack, output, table_width)
        .map_err(|err| shell_error(&engine_state, &err))
}

/// The stack every run starts with, which is where `$env` and `$nu` come from.
///
/// Nushell normally fills these from the host: its environment variables,
/// config file paths, process id and so on. Here they describe the sandbox
/// instead, so nothing about the host shows up.
fn starting_stack(engine_state: &EngineState, startup_time: Duration) -> Stack {
    let span = Span::unknown();
    let mut stack = Stack::new().collect_value();

    // The in-memory filesystem's current directory (see fs_commands.rs).
    stack.add_env_var("PWD".into(), Value::string(vfs::ROOT, span));
    // `~` is the root of the in-memory filesystem too.
    stack.add_env_var("HOME".into(), Value::string(vfs::ROOT, span));
    if let Some(version) = nu_version(engine_state, &mut stack) {
        stack.add_env_var("NU_VERSION".into(), Value::string(version, span));
    }
    // Nushell keeps its settings in `$env.config`. Changing them works as
    // usual (`$env.config.table.mode = "light"`); see `render`.
    stack.add_env_var(
        "config".into(),
        engine_state.get_config().as_ref().clone().into_value(span),
    );

    // Nushell computes `$nu` with calls that panic under WASI (the temp
    // directory and the process id), so it's set here instead. Closures and
    // custom commands find it by looking it up in their caller's stack.
    stack.add_var(NU_VARIABLE_ID, nu_constant(startup_time, span));

    stack
}

/// The Nushell version, as the `version` command reports it.
fn nu_version(engine_state: &EngineState, stack: &mut Stack) -> Option<String> {
    let decl_id = engine_state.find_decl(b"version", &[])?;
    let command = engine_state.get_decl(decl_id);
    let span = Span::unknown();
    let output = ir::Call::build(decl_id, span)
        .with(stack, |stack, call| {
            command.run(engine_state, stack, call, PipelineData::empty())
        })
        .ok()?
        .into_value(span)
        .ok()?;
    output.get_data_by_key("version")?.coerce_into_string().ok()
}

/// `$nu` in the sandbox. Real Nushell also lists config file paths,
/// `temp-dir`, `pid` and `current-exe`; the sandbox has none of those.
fn nu_constant(startup_time: Duration, span: Span) -> Value {
    // Rust's std reports an empty OS name and family under WASI.
    let (os_name, os_family) = if cfg!(target_os = "wasi") {
        ("wasi", "wasm")
    } else {
        (std::env::consts::OS, std::env::consts::FAMILY)
    };
    let os_info = record! {
        "name" => Value::string(os_name, span),
        "arch" => Value::string(std::env::consts::ARCH, span),
        "family" => Value::string(os_family, span),
    };
    let startup_nanos = startup_time.as_nanos().try_into().unwrap_or(i64::MAX);
    Value::record(
        record! {
            "home-dir" => Value::string(vfs::ROOT, span),
            "os-info" => Value::record(os_info, span),
            "startup-time" => Value::duration(startup_nanos, span),
            "is-interactive" => Value::bool(false, span),
            "is-login" => Value::bool(false, span),
            "history-enabled" => Value::bool(false, span),
        },
        span,
    )
}

/// Render pipeline output the way the REPL would, via the `table` command.
fn render(
    engine_state: &EngineState,
    stack: &mut Stack,
    output: PipelineData,
    table_width: usize,
) -> Result<String, ShellError> {
    if output.is_nothing() {
        return Ok(String::new());
    }

    // Code can change the settings with `$env.config`, which nushell then
    // keeps on the stack. Use those, but never colour the output: Discord
    // code blocks can't show ANSI escapes.
    let mut config = stack.get_config(engine_state).as_ref().clone();
    config.use_ansi_coloring = UseAnsiColoring::False;
    let config = Arc::new(config);
    stack.config = Some(config.clone());

    let table = match engine_state.table_decl_id {
        Some(decl_id) => {
            let command = engine_state.get_decl(decl_id);
            let span = Span::unknown();
            let mut builder = ir::Call::build(decl_id, span);
            builder.add_named(
                stack,
                "width",
                "w",
                span,
                Value::int(table_width as i64, span),
            );
            builder.with(stack, |stack, call| {
                command.run(engine_state, stack, call, output)
            })?
        }
        None => output,
    };

    table.collect_string("", &config)
}

/// Remove ANSI escape sequences, leaving everything else (tabs and carriage
/// returns included) alone. Nushell's own helper strips those too.
fn strip_ansi(text: String) -> String {
    if !text.contains('\x1b') {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI (colours, cursor movement): ESC [ parameters, then a final
            // byte from @ to ~.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC (titles, links): ESC ] ..., ended by BEL or ESC \.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' {
                        chars.next();
                        break;
                    }
                }
            }
            // Anything else is ESC plus one character.
            _ => {}
        }
    }
    out
}

fn shell_error(engine_state: &EngineState, err: &ShellError) -> String {
    let working_set = StateWorkingSet::new(engine_state);
    format_cli_error(None, &working_set, err, None)
}

// These run natively (`cargo test` in this directory) for fast feedback on
// the nushell side. The bot's own tests run the same kinds of checks through
// the real WebAssembly sandbox, including the limits.
#[cfg(test)]
mod tests {
    use super::*;

    fn ok(source: &str) -> String {
        match evaluate(source, 80) {
            Ok(out) => out,
            Err(err) => panic!("{source:?} failed: {err}"),
        }
    }

    #[test]
    fn arithmetic() {
        assert_eq!(ok("3 + 4").trim(), "7");
    }

    #[test]
    fn nothing_renders_empty() {
        assert_eq!(ok("null"), "");
        assert_eq!(ok("let x = 1"), "");
    }

    #[test]
    fn multi_statement_and_custom_commands() {
        assert_eq!(
            ok("def double [x] { $x * 2 }\nlet y = 21\ndouble $y").trim(),
            "42"
        );
        assert_eq!(
            ok("mut x = 0; for i in 1..10 { $x += $i }; $x").trim(),
            "55"
        );
        assert_eq!(
            ok("match 3 { 1 => 'one', 3 => 'three', _ => 'other' }").trim(),
            "three"
        );
    }

    #[test]
    fn renders_tables_without_ansi() {
        let out = ok("[[name size]; [a 1] [b 2]]");
        assert!(out.contains("name"), "{out}");
        assert!(!out.contains('\x1b'), "ANSI escape in output: {out:?}");
    }

    #[test]
    fn tables_respect_width() {
        let out = ok("[{a: ('x' | fill -c x -w 300)}]");
        for line in out.lines() {
            assert!(line.chars().count() <= 80, "line too wide: {line:?}");
        }
    }

    #[test]
    fn errors_are_rendered_without_ansi() {
        let msg = evaluate("1 + 'a'", 80).unwrap_err();
        assert!(!msg.contains('\x1b'), "{msg:?}");
        let msg = evaluate("error make {msg: 'boom'}", 80).unwrap_err();
        assert!(msg.contains("boom"), "{msg}");
    }

    #[test]
    fn unavailable_commands_error() {
        for cmd in [
            "rm welcome.txt",
            "mkdir x",
            "glob *",
            "'welcome.txt' | path exists",
            "source Cargo.toml",
            "use std",
            "^whoami",
            "http get x",
            "exit",
            "print hi",
        ] {
            assert!(
                evaluate(cmd, 80).is_err(),
                "{cmd:?} should not be available"
            );
        }
    }

    #[test]
    fn version_env_and_nu() {
        let version = ok("version | get version");
        assert!(version.trim().contains('.'), "{version}");
        assert_eq!(ok("$env.NU_VERSION"), version);
        assert_eq!(
            ok("$env | columns | str join ','").trim(),
            "HOME,NU_VERSION,PWD,config"
        );
        assert_eq!(ok("$env.HOME").trim(), "/");
        assert_eq!(ok("$env.config.table.mode").trim(), "rounded");

        // `$nu` works at the top level, in closures and in custom commands.
        for src in [
            "$nu.home-dir",
            "do { $nu.home-dir }",
            "[1] | each { $nu.home-dir } | first",
            "def f [] { $nu.home-dir }; f",
            "def f [] { do { $nu.home-dir } }; f",
        ] {
            assert_eq!(ok(src).trim(), "/", "{src}");
        }
        assert_eq!(ok("$nu.is-interactive").trim(), "false");
        assert_eq!(ok("$nu.startup-time | describe").trim(), "duration");
    }

    #[test]
    fn experimental_options_are_on() {
        // All of them, except deprecated ones (only `example`, which does
        // nothing).
        let options = "debug experimental-options | where status !~ deprecated";
        assert_ne!(ok(&format!("{options} | length")).trim(), "0");
        assert_eq!(
            ok(&format!("{options} | where not enabled | length")).trim(),
            "0"
        );
        assert!(ok("version | get experimental_options").contains("cell-path-types=true"));
    }

    #[test]
    fn config_changes_apply_without_colour() {
        let light = ok("$env.config.table.mode = 'light'; [[a]; [1]]");
        assert!(light.contains('─') && !light.contains('╭'), "{light}");
        let plain = ok("$env.config.use_ansi_coloring = true; [[a]; [1]]");
        assert!(
            plain.contains('╭') && !plain.contains('\u{1b}'),
            "{plain:?}"
        );
        // Colours the code asks for itself are removed too.
        for src in [
            "$env.config.use_ansi_coloring = true; [[a]; [1]] | table",
            "$env.config.use_ansi_coloring = true; ls | table --expand",
            "$'(ansi red)red(ansi reset)'",
        ] {
            let out = ok(src);
            assert!(!out.contains('\u{1b}'), "{src}: {out:?}");
        }
        let err = evaluate("error make {msg: $'(ansi red)boom'}", 80).unwrap_err();
        assert!(err.contains("boom") && !err.contains('\u{1b}'), "{err:?}");
    }

    #[test]
    fn strips_only_ansi_escapes() {
        assert_eq!(
            strip_ansi("\x1b[1;31mred\x1b[0m\tok\r\n".into()),
            "red\tok\r\n"
        );
        assert_eq!(
            strip_ansi("\x1b]8;;https://nushell.sh\x1b\\link\x1b]8;;\x07!".into()),
            "link!"
        );
        assert_eq!(strip_ansi("plain".into()), "plain");
    }

    #[test]
    fn ls_lists_the_staged_files() {
        assert_eq!(
            ok("ls | get name | str join ','").trim(),
            "data,logs,welcome.txt"
        );
        assert_eq!(
            ok("ls / | get name | str join ','").trim(),
            "/data,/logs,/welcome.txt"
        );
        assert_eq!(
            ok("ls | where type == dir | get name | str join ','").trim(),
            "data,logs"
        );
        assert_eq!(
            ok("ls data | where name == data/people.csv | length").trim(),
            "1"
        );
        assert_eq!(ok("ls data/*.csv | get name.0").trim(), "data/people.csv");
        assert_eq!(ok("ls -s data/*.csv | get name.0").trim(), "people.csv");
        assert_eq!(
            ok("ls -f data/*.csv | get name.0").trim(),
            "/data/people.csv"
        );
        assert_eq!(ok("ls **/*.log | get name.0").trim(), "logs/app.log");
        assert_eq!(ok("ls -D data | get type.0").trim(), "dir");
        assert_eq!(
            ok("ls data/people.csv | get size.0 | $in > 100b").trim(),
            "true"
        );
        assert_eq!(ok("ls | get modified.0 | describe").trim(), "datetime");
        assert!(evaluate("ls nope", 80).is_err());
        assert!(evaluate("ls *.nope", 80).is_err());
    }

    #[test]
    fn open_parses_by_extension() {
        assert_eq!(ok("open data/people.csv | length").trim(), "8");
        assert_eq!(
            ok("open data/people.csv | where name == Ana | get age.0").trim(),
            "36"
        );
        assert_eq!(
            ok("open data/planets.json | where name == Earth | get orbit.period_days.0").trim(),
            "365.25"
        );
        assert_eq!(ok("open data/config.toml | get server.port").trim(), "8080");
        assert_eq!(
            ok("open data/services.yaml | get services | length").trim(),
            "3"
        );
        assert_eq!(
            ok("open data/inventory.nuon | get qty | math sum").trim(),
            "166"
        );
        assert_eq!(
            ok("open logs/app.log | lines | parse '{date} {time} {level} {message}' | where level == ERROR | length").trim(),
            "2"
        );
        assert_eq!(ok("open --raw data/people.csv | describe").trim(), "string");
        assert_eq!(ok("'data/people.csv' | open | length").trim(), "8");
        assert_eq!(ok("cd data; open people.csv | length").trim(), "8");
        // A user-defined converter is picked up, as in nushell.
        assert_eq!(
            ok("def 'from log' [] { lines | length }; open logs/app.log").trim(),
            "9"
        );
        assert!(ok("open welcome.txt").contains("Welcome"));
    }

    #[test]
    fn open_never_reaches_the_real_disk() {
        // These all exist on the machine running the tests, but not in the
        // sandbox's filesystem.
        let manifest = format!("{}/Cargo.toml", env!("CARGO_MANIFEST_DIR"));
        for path in [
            "Cargo.toml",
            "../Cargo.toml",
            "../../Cargo.toml",
            "src/main.rs",
            manifest.as_str(),
        ] {
            let err = evaluate(&format!("open '{path}'"), 80).unwrap_err();
            assert!(err.contains("not exist"), "{path}: {err}");
        }
        assert!(evaluate("open data", 80).unwrap_err().contains("directory"));
    }

    #[test]
    fn save_writes_to_memory_only() {
        assert_eq!(
            ok("[[name score]; [ana 3] [bo 5]] | save scores.json; open scores.json | get score | math sum").trim(),
            "8"
        );
        assert_eq!(
            ok("[[a]; [1]] | save t.csv; open --raw t.csv").trim(),
            "a\n1"
        );
        assert_eq!(
            ok("'hi' | save n.txt; ' there' | save -a n.txt; open n.txt").trim(),
            "hi there"
        );
        assert_eq!(
            ok("'x' | save data/x.txt; ls data/x.txt | get size.0").trim(),
            "1 B"
        );
        let err = evaluate("'x' | save welcome.txt", 80).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(
            ok("'x' | save -f welcome.txt; open welcome.txt").trim(),
            "x"
        );
        assert!(evaluate("'x' | save nope/a.txt", 80).is_err());
        assert!(evaluate("'x' | save data", 80).is_err());
        assert!(evaluate("{a: 1} | save a.dat", 80).is_err());

        // Nothing survives into the next evaluation...
        assert!(evaluate("open scores.json", 80).is_err());
        assert!(ok("open welcome.txt").contains("Welcome"));
        // ...or reaches the real disk.
        assert!(!std::path::Path::new("scores.json").exists());
        assert!(!std::path::Path::new("n.txt").exists());
    }

    #[test]
    fn save_writes_text_as_it_is() {
        assert_eq!(
            ok("{a: 1} | to json | save x.json; open x.json | get a").trim(),
            "1"
        );
        assert_eq!(
            ok("open data/people.csv | to json | save p.json; open p.json | length").trim(),
            "8"
        );
        assert_eq!(
            ok("\"a,b\\n1,2\" | save x.csv; open x.csv | get b.0").trim(),
            "2"
        );
        // Tables and records are still converted by extension.
        assert_eq!(
            ok("{a: 1} | save y.json; open y.json --raw | from json | get a").trim(),
            "1"
        );
    }

    #[test]
    fn cd_and_pwd() {
        assert_eq!(ok("pwd").trim(), "/");
        assert_eq!(ok("$env.PWD").trim(), "/");
        assert_eq!(ok("cd data; pwd").trim(), "/data");
        assert_eq!(ok("cd data; cd ..; pwd").trim(), "/");
        assert_eq!(ok("cd logs; cd -; pwd").trim(), "/");
        assert_eq!(ok("cd data; cd; pwd").trim(), "/");
        assert_eq!(ok("cd data; ls | length").trim(), "5");
        assert_eq!(ok("cd /logs; ls ../data | length").trim(), "5");
        assert!(evaluate("cd nope", 80).is_err());
        assert!(evaluate("cd welcome.txt", 80).is_err());
        // As in nushell, `cd` in a custom command only sticks with --env.
        assert_eq!(ok("def f [] { cd data }; f; pwd").trim(), "/");
        assert_eq!(ok("def --env f [] { cd data }; f; pwd").trim(), "/data");
    }

    #[test]
    fn file_commands_have_help() {
        for cmd in ["ls", "open", "save", "cd", "pwd"] {
            let out = ok(&format!("help {cmd}"));
            assert!(out.contains("in-memory"), "{cmd}: {out}");
        }
    }
}
