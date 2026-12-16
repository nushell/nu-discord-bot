//! Parse, evaluate and render a snippet of nushell code.
//!
//! This runs inside the WebAssembly sandbox. There are no time limits here:
//! the host (wasmtime) enforces time, memory and stack limits from outside
//! and simply kills the instance if they're exceeded.

// `ShellError` is nushell's own (large) error type; boxing it here gains nothing.
#![allow(clippy::result_large_err)]

use nu_engine::eval_block;
use nu_parser::parse;
use nu_protocol::{
    PipelineData, ShellError, Span, Value,
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
    format_cli_error, ir,
};

use crate::context::create_sandboxed_context;
use crate::vfs;

/// Evaluate `source` in a fresh sandboxed engine.
///
/// `Ok` holds the rendered output (empty if the code produced nothing),
/// `Err` holds a rendered nushell diagnostic (parse, compile or runtime).
pub fn evaluate(source: &str, table_width: usize) -> Result<String, String> {
    let mut engine_state = create_sandboxed_context();
    // Start from the staged files, whatever an earlier evaluation saved.
    vfs::reset();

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
    let mut stack = Stack::new().collect_value();
    // The in-memory filesystem's current directory (see fs_commands.rs).
    stack.add_env_var("PWD".into(), Value::string(vfs::ROOT, Span::unknown()));
    let output =
        eval_block::<WithoutDebug>(&engine_state, &mut stack, &block, PipelineData::empty())
            .map_err(|err| shell_error(&engine_state, &err))?
            .body;

    render(&engine_state, &mut stack, output, table_width)
        .map_err(|err| shell_error(&engine_state, &err))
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

    let config = engine_state.get_config().clone();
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
            "version",
        ] {
            assert!(
                evaluate(cmd, 80).is_err(),
                "{cmd:?} should not be available"
            );
        }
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
