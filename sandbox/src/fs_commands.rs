//! The sandbox's own `ls`, `open`, `save`, `cd` and `pwd`, which work on the
//! in-memory filesystem in `vfs.rs` instead of a real disk.
//!
//! They follow nushell's commands closely enough for tutorials and pipelines
//! (same names, same output columns, the common flags), but they are not
//! nushell's implementations and only support a subset of their flags.

// `ShellError` is nushell's own (large) error type; boxing it here gains nothing.
#![allow(clippy::result_large_err)]

use chrono::{DateTime, FixedOffset, Utc};
use nu_engine::command_prelude::*;
use nu_glob::{MatchOptions, Pattern};
use nu_protocol::{DeclId, NuGlob, ir, shell_error::generic::GenericError};

use crate::vfs::{self, Kind, ROOT, WriteError, WriteMode};

/// The current directory: `$env.PWD`, as a path in the in-memory filesystem.
fn current_dir(engine_state: &EngineState, stack: &Stack) -> String {
    stack
        .get_env_var(engine_state, "PWD")
        .and_then(|pwd| pwd.as_str().ok())
        .map(|pwd| vfs::resolve(ROOT, pwd))
        .unwrap_or_else(|| ROOT.to_string())
}

fn error(title: impl Into<String>, msg: impl Into<String>, span: Span) -> GenericError {
    GenericError::new(title.into(), msg.into(), span)
}

fn not_found(path: &str, span: Span) -> ShellError {
    ShellError::Generic(
        error("File not found", format!("{path} does not exist"), span)
            .with_help("The sandbox has its own small filesystem. Use `ls` to see what's in it."),
    )
}

fn is_glob(glob: &NuGlob) -> bool {
    glob.is_expand() && glob.as_ref().contains(['*', '?', '['])
}

/// Absolute paths of everything matching `pattern`, in path order.
fn glob_matches(
    cwd: &str,
    pattern: &str,
    all: bool,
    span: Span,
) -> Result<Vec<String>, ShellError> {
    let absolute = vfs::resolve(cwd, pattern);
    let pattern = Pattern::new(&absolute).map_err(|err| {
        ShellError::Generic(error("Invalid glob pattern", err.msg.to_string(), span))
    })?;
    let options = MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: !all,
        recursive_match_hidden_dir: all,
    };
    Ok(vfs::with(|vfs| {
        vfs.iter()
            .filter(|(path, _)| pattern.matches_with(path, options))
            .map(|(path, _)| path.to_string())
            .collect()
    }))
}

/// How to show a path the user reached with a relative or absolute pattern.
fn display_path(pattern: &str, cwd: &str, absolute: &str) -> String {
    let relative = !(pattern.starts_with(['/', '\\', '~']));
    let prefix = if cwd == ROOT {
        ROOT.to_string()
    } else {
        format!("{cwd}/")
    };
    match absolute.strip_prefix(&prefix) {
        Some(rest) if relative => rest.to_string(),
        _ => absolute.to_string(),
    }
}

/// Extensions to look for converters for, longest first:
/// `a.tar.gz` gives `["tar.gz", "gz"]`.
fn extensions(file_name: &str) -> Vec<String> {
    let mut exts = Vec::new();
    let mut current = String::new();
    for part in file_name
        .split('.')
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        current = if current.is_empty() {
            part.to_lowercase()
        } else {
            format!("{}.{current}", part.to_lowercase())
        };
        exts.push(current.clone());
    }
    exts.reverse();
    exts
}

/// Find `from <ext>` or `to <ext>` for a file name, as nushell's `open` and
/// `save` do (so a user's own `def "from foo" [] {...}` works too).
fn find_converter(
    engine_state: &EngineState,
    direction: &str,
    file_name: &str,
) -> Option<(DeclId, String)> {
    extensions(file_name).into_iter().find_map(|ext| {
        let decl_id = engine_state.find_decl(format!("{direction} {ext}").as_bytes(), &[])?;
        // An alias can't be run on its own, so it can't be a converter.
        if engine_state.get_decl(decl_id).as_alias().is_some() {
            return None;
        }
        Some((decl_id, ext))
    })
}

fn run_converter(
    engine_state: &EngineState,
    stack: &mut Stack,
    decl_id: DeclId,
    head: Span,
    input: PipelineData,
) -> Result<PipelineData, ShellError> {
    let call = ir::Call::build(decl_id, head).finish();
    nu_engine::eval_ir_call(engine_state, stack, &call, input)
}

fn now() -> DateTime<FixedOffset> {
    Utc::now().fixed_offset()
}

#[derive(Clone)]
pub struct Ls;

impl Command for Ls {
    fn name(&self) -> &str {
        "ls"
    }

    fn description(&self) -> &str {
        "List the files in the sandbox's in-memory filesystem."
    }

    fn extra_description(&self) -> &str {
        "This is the Discord sandbox's own version of `ls`. The files are not on a real disk, and anything saved is gone after each message."
    }

    fn signature(&self) -> Signature {
        Signature::build("ls")
            .input_output_types(vec![(Type::Nothing, Type::table())])
            .rest(
                "pattern",
                SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]),
                "The glob pattern to use.",
            )
            .switch("all", "Show hidden files.", Some('a'))
            .switch(
                "long",
                "Accepted for compatibility; the sandbox has no extra columns to show.",
                Some('l'),
            )
            .switch(
                "short-names",
                "Only print the file names, and not the path.",
                Some('s'),
            )
            .switch("full-paths", "Display paths as absolute paths.", Some('f'))
            .switch(
                "directory",
                "List the specified directory itself instead of its contents.",
                Some('D'),
            )
            .category(Category::FileSystem)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "List the files in the current directory.",
                example: "ls",
                result: None,
            },
            Example {
                description: "List the CSV files in the data directory.",
                example: "ls data/*.csv",
                result: None,
            },
            Example {
                description: "List files bigger than 200 bytes, biggest first.",
                example: "ls **/* | where type == file and size > 200b | sort-by size -r",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let all = call.has_flag(engine_state, stack, "all")?;
        let short_names = call.has_flag(engine_state, stack, "short-names")?;
        let full_paths = call.has_flag(engine_state, stack, "full-paths")?;
        let directory = call.has_flag(engine_state, stack, "directory")?;
        let cwd = current_dir(engine_state, stack);

        let mut patterns = call.rest::<Spanned<NuGlob>>(engine_state, stack, 0)?;
        if patterns.is_empty() {
            patterns.push(NuGlob::DoNotExpand(String::new()).into_spanned(head));
        }

        // (shown name, absolute path)
        let mut found: Vec<(String, String)> = Vec::new();
        for pattern in &patterns {
            let text = pattern.item.as_ref();
            if is_glob(&pattern.item) {
                let matches = glob_matches(&cwd, text, all, pattern.span)?;
                if matches.is_empty() {
                    return Err(ShellError::Generic(error(
                        format!("No matches found for {text}"),
                        "Pattern, file or folder not found",
                        pattern.span,
                    )));
                }
                found.extend(
                    matches
                        .into_iter()
                        .map(|path| (display_path(text, &cwd, &path), path)),
                );
                continue;
            }

            let path = vfs::resolve(&cwd, text);
            let entries = vfs::with(|vfs| -> Option<Vec<(String, String)>> {
                let entry = vfs.get(&path)?;
                if !entry.is_dir() || directory {
                    let shown = if text.is_empty() { "." } else { text };
                    return Some(vec![(shown.to_string(), path.clone())]);
                }
                let prefix = match text.trim_end_matches(['/', '\\']) {
                    "" | "." if !text.starts_with(['/', '\\']) => String::new(),
                    "" => ROOT.to_string(),
                    dir => format!("{dir}/"),
                };
                Some(
                    vfs.children(&path)
                        .map(|(child, _)| vfs::file_name(child))
                        .filter(|name| all || !name.starts_with('.'))
                        .map(|name| (format!("{prefix}{name}"), vfs::resolve(&path, name)))
                        .collect(),
                )
            });
            match entries {
                Some(entries) => found.extend(entries),
                None => return Err(not_found(text, pattern.span)),
            }
        }

        let rows = vfs::with(|vfs| {
            found
                .into_iter()
                .filter_map(|(shown, path)| {
                    let entry = vfs.get(&path)?;
                    let name = if full_paths {
                        path.clone()
                    } else if short_names {
                        vfs::file_name(&path).to_string()
                    } else {
                        shown
                    };
                    Some(Value::record(
                        record! {
                            "name" => Value::string(name, head),
                            "type" => Value::string(if entry.is_dir() { "dir" } else { "file" }, head),
                            "size" => Value::filesize(entry.size() as i64, head),
                            "modified" => Value::date(entry.modified, head),
                        },
                        head,
                    ))
                })
                .collect::<Vec<_>>()
        });
        Ok(Value::list(rows, head).into_pipeline_data())
    }
}

#[derive(Clone)]
pub struct Open;

impl Command for Open {
    fn name(&self) -> &str {
        "open"
    }

    fn description(&self) -> &str {
        "Open a file from the sandbox's in-memory filesystem, parsing it based on its extension."
    }

    fn extra_description(&self) -> &str {
        "This is the Discord sandbox's own version of `open`. Files are parsed with the matching `from <extension>` command when there is one (try `help from`), so `open data/people.csv` gives a table."
    }

    fn signature(&self) -> Signature {
        Signature::build("open")
            .input_output_types(vec![(Type::Nothing, Type::Any), (Type::String, Type::Any)])
            .rest(
                "files",
                SyntaxShape::OneOf(vec![SyntaxShape::GlobPattern, SyntaxShape::String]),
                "The file(s) to open.",
            )
            .switch(
                "raw",
                "Open the file as text or binary, without parsing it.",
                Some('r'),
            )
            .category(Category::FileSystem)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Open a CSV file as a table.",
                example: "open data/people.csv",
                result: None,
            },
            Example {
                description: "Open a file as plain text.",
                example: "open --raw data/people.csv",
                result: None,
            },
            Example {
                description: "Parse a log file yourself.",
                example: "open logs/app.log | lines | parse '{date} {time} {level} {message}'",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let raw = call.has_flag(engine_state, stack, "raw")?;
        let cwd = current_dir(engine_state, stack);

        let mut paths = call.rest::<Spanned<NuGlob>>(engine_state, stack, 0)?;
        if paths.is_empty() {
            match input {
                PipelineData::Value(value, ..) => {
                    let span = value.span();
                    paths.push(NuGlob::Expand(value.coerce_into_string()?).into_spanned(span));
                }
                _ => {
                    return Err(ShellError::MissingParameter {
                        param_name: "needs filename".to_string(),
                        span: head,
                    });
                }
            }
        }

        // (name to show in errors, absolute path, span)
        let mut files: Vec<(String, String, Span)> = Vec::new();
        for path in &paths {
            let text = path.item.as_ref();
            if is_glob(&path.item) {
                let matches = glob_matches(&cwd, text, false, path.span)?;
                let matches: Vec<_> = vfs::with(|vfs| {
                    matches
                        .into_iter()
                        .filter(|p| vfs.get(p).is_some_and(|e| !e.is_dir()))
                        .collect()
                });
                if matches.is_empty() {
                    return Err(not_found(text, path.span));
                }
                files.extend(
                    matches
                        .into_iter()
                        .map(|p| (display_path(text, &cwd, &p), p, path.span)),
                );
            } else {
                files.push((text.to_string(), vfs::resolve(&cwd, text), path.span));
            }
        }

        let mut outputs = Vec::new();
        for (shown, path, span) in files {
            // Copy the data out before running any converter, which may be
            // user code that calls `open` again.
            let data = vfs::with(|vfs| match vfs.get(&path).map(|e| &e.kind) {
                None => Err(not_found(&shown, span)),
                Some(Kind::Dir) => Err(ShellError::Generic(
                    error("Is a directory", format!("{shown} is a directory"), span)
                        .with_help(format!("Use `ls {shown}` to see what's in it.")),
                )),
                Some(Kind::File(data)) => Ok(data.to_vec()),
            })?;
            let value = match String::from_utf8(data) {
                Ok(text) => Value::string(text, head),
                Err(err) => Value::binary(err.into_bytes(), head),
            };

            let converter = if raw {
                None
            } else {
                find_converter(engine_state, "from", vfs::file_name(&path))
            };
            let output = match converter {
                None => PipelineData::value(value, None),
                Some((decl_id, ext)) => run_converter(
                    engine_state,
                    stack,
                    decl_id,
                    head,
                    PipelineData::value(value, None),
                )
                .map_err(|inner| {
                    ShellError::Generic(
                        error(
                            format!("Error while parsing as {ext}"),
                            format!("Could not parse '{shown}' with `from {ext}`"),
                            span,
                        )
                        .with_help(format!(
                            "Check out `help from {ext}`, or open the raw text with `open --raw '{shown}'`"
                        ))
                        .with_inner([inner]),
                    )
                })?,
            };
            outputs.push(output);
        }

        if outputs.len() == 1 {
            return Ok(outputs.remove(0));
        }
        let values = outputs
            .into_iter()
            .map(|output| output.into_value(head))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Value::list(values, head).into_pipeline_data())
    }
}

#[derive(Clone)]
pub struct Save;

impl Command for Save {
    fn name(&self) -> &str {
        "save"
    }

    fn description(&self) -> &str {
        "Save to a file in the sandbox's in-memory filesystem."
    }

    fn extra_description(&self) -> &str {
        "This is the Discord sandbox's own version of `save`. Text is saved as it is; other data is converted with the matching `to <extension>` command when there is one. Saved files only last until the reply is sent."
    }

    fn signature(&self) -> Signature {
        Signature::build("save")
            .input_output_types(vec![(Type::Any, Type::Nothing)])
            .required("filename", SyntaxShape::Filepath, "The filename to use.")
            .switch(
                "raw",
                "Save the input as it is, without converting it.",
                Some('r'),
            )
            .switch(
                "append",
                "Append the input to the end of the file.",
                Some('a'),
            )
            .switch("force", "Overwrite the file if it exists.", Some('f'))
            .category(Category::FileSystem)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Save a table as JSON, then read it back.",
                example: "[[name score]; [ana 3] [bo 5]] | save scores.json; open scores.json",
                result: None,
            },
            Example {
                description: "Append a line to a text file.",
                example: "'hello' | save notes.txt; \"\\nworld\" | save --append notes.txt; open notes.txt",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let raw = call.has_flag(engine_state, stack, "raw")?;
        let append = call.has_flag(engine_state, stack, "append")?;
        let force = call.has_flag(engine_state, stack, "force")?;
        let target: Spanned<String> = call.req(engine_state, stack, 0)?;
        let path = vfs::resolve(&current_dir(engine_state, stack), &target.item);

        // Like Nushell's own `save`: text and byte streams are written as
        // they are (so `to json | save x.json` works); only other values go
        // through `to <ext>`.
        let as_is = raw
            || matches!(
                input,
                PipelineData::Value(Value::String { .. }, ..) | PipelineData::ByteStream(..)
            );
        let converter = if as_is {
            None
        } else {
            find_converter(engine_state, "to", vfs::file_name(&path))
        };
        let input = match converter {
            Some((decl_id, _)) => run_converter(engine_state, stack, decl_id, head, input)?,
            None => input,
        };
        let data = value_to_bytes(input.into_value(head)?, target.span)?;

        let mode = if append {
            WriteMode::Append
        } else if force {
            WriteMode::Overwrite
        } else {
            WriteMode::CreateNew
        };
        let name = &target.item;
        vfs::with_mut(|vfs| vfs.write(&path, data, mode, now())).map_err(|err| {
            ShellError::Generic(match err {
                WriteError::Exists => error(
                    "Destination file already exists",
                    format!("{name} already exists"),
                    target.span,
                )
                .with_help("Use -f (--force) to overwrite it, or -a (--append) to add to it."),
                WriteError::IsDir => error(
                    "Is a directory",
                    format!("{name} is a directory"),
                    target.span,
                ),
                WriteError::NoParent => error(
                    "Directory not found",
                    format!("the folder {name} would go in doesn't exist"),
                    target.span,
                ),
            })
        })?;
        Ok(PipelineData::empty())
    }
}

/// What `save` writes for a value that wasn't converted by a `to` command.
fn value_to_bytes(value: Value, span: Span) -> Result<Vec<u8>, ShellError> {
    let cant_save = |kind: String| {
        ShellError::Generic(
            error(
                format!("Can't save {kind} as text"),
                "save needs text or binary data here",
                span,
            )
            .with_help("Use a file extension nushell can convert to (.json, .nuon, .csv, .tsv, .yaml, .toml, .md, ...), or convert it first, for example with `to json`."),
        )
    };
    match value {
        Value::String { val, .. } => Ok(val.into_bytes()),
        Value::Binary { val, .. } => Ok(val.to_vec()),
        Value::Nothing { .. } => Ok(Vec::new()),
        Value::Error { error, .. } => Err(*error),
        Value::List { vals, .. } => {
            let mut text = String::new();
            for val in vals {
                let kind = val.get_type().to_string();
                text.push_str(
                    &val.coerce_into_string()
                        .map_err(|_| cant_save(format!("a list of {kind}")))?,
                );
                text.push('\n');
            }
            Ok(text.into_bytes())
        }
        value => {
            let kind = value.get_type().to_string();
            value
                .coerce_into_string()
                .map(String::into_bytes)
                .map_err(|_| cant_save(format!("a {kind}")))
        }
    }
}

#[derive(Clone)]
pub struct Cd;

impl Command for Cd {
    fn name(&self) -> &str {
        "cd"
    }

    fn description(&self) -> &str {
        "Change directory in the sandbox's in-memory filesystem."
    }

    fn signature(&self) -> Signature {
        Signature::build("cd")
            .input_output_types(vec![(Type::Nothing, Type::Nothing)])
            .optional("path", SyntaxShape::Directory, "The path to change to.")
            .category(Category::FileSystem)
    }

    fn examples(&self) -> Vec<Example<'_>> {
        vec![
            Example {
                description: "Change to the data directory and list it.",
                example: "cd data; ls",
                result: None,
            },
            Example {
                description: "Go back to the previous directory.",
                example: "cd data; cd -; pwd",
                result: None,
            },
        ]
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let head = call.head;
        let target: Option<Spanned<String>> = call.opt(engine_state, stack, 0)?;
        let cwd = current_dir(engine_state, stack);

        let (path, span) = match &target {
            None => (ROOT.to_string(), head),
            Some(t) if t.item == "-" => {
                let previous = stack
                    .get_env_var(engine_state, "OLDPWD")
                    .and_then(|v| v.as_str().ok())
                    .map(|p| vfs::resolve(ROOT, p))
                    .unwrap_or_else(|| cwd.clone());
                (previous, t.span)
            }
            Some(t) => (vfs::resolve(&cwd, &t.item), t.span),
        };
        let shown = target.as_ref().map_or(ROOT, |t| t.item.as_str());
        match vfs::with(|vfs| vfs.get(&path).map(|e| e.is_dir())) {
            Some(true) => {}
            Some(false) => {
                return Err(ShellError::Generic(error(
                    "Not a directory",
                    format!("{shown} is a file"),
                    span,
                )));
            }
            None => return Err(not_found(shown, span)),
        }

        stack.add_env_var("OLDPWD".into(), Value::string(cwd, head));
        stack.add_env_var("PWD".into(), Value::string(path, head));
        Ok(PipelineData::empty())
    }
}

#[derive(Clone)]
pub struct Pwd;

impl Command for Pwd {
    fn name(&self) -> &str {
        "pwd"
    }

    fn description(&self) -> &str {
        "Return the current directory in the sandbox's in-memory filesystem."
    }

    fn signature(&self) -> Signature {
        Signature::build("pwd")
            .input_output_types(vec![(Type::Nothing, Type::String)])
            .category(Category::FileSystem)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        _input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        Ok(Value::string(current_dir(engine_state, stack), call.head).into_pipeline_data())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_longest_first() {
        assert_eq!(extensions("people.csv"), vec!["csv"]);
        assert_eq!(extensions("a.tar.GZ"), vec!["tar.gz", "gz"]);
        assert!(extensions("Makefile").is_empty());
    }

    #[test]
    fn display_paths() {
        assert_eq!(display_path("*.txt", "/", "/welcome.txt"), "welcome.txt");
        assert_eq!(
            display_path("data/*", "/", "/data/people.csv"),
            "data/people.csv"
        );
        assert_eq!(
            display_path("/data/*", "/", "/data/people.csv"),
            "/data/people.csv"
        );
        assert_eq!(display_path("*", "/data", "/data/people.csv"), "people.csv");
        assert_eq!(
            display_path("../*", "/data", "/welcome.txt"),
            "/welcome.txt"
        );
    }
}
