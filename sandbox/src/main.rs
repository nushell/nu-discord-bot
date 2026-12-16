//! The WebAssembly guest: reads nushell source from stdin, evaluates it, and
//! writes the result to stdout.
//!
//! Protocol (kept deliberately trivial):
//! * argv[1] (optional): table width in columns.
//! * stdin: the nushell source code, UTF-8.
//! * stdout: `ok\n` followed by the rendered output, or `error\n` followed
//!   by a rendered nushell diagnostic.
//!
//! Anything else (a trap, running out of memory or time) is detected by the
//! host from how the instance stopped.

mod context;
mod eval;
mod fs_commands;
mod vfs;

use std::io::{Read, Write};

const DEFAULT_TABLE_WIDTH: usize = 80;

/// The host shows at most 10 Discord messages of 2000 characters
/// (`MAX_MESSAGES` in the bot's `src/message.rs`), and a character is at most
/// 4 bytes, so this is always enough; don't send it megabytes.
const MAX_OUTPUT_BYTES: usize = 80 * 1024;

fn main() {
    let table_width = std::env::args()
        .nth(1)
        .and_then(|w| w.parse().ok())
        .unwrap_or(DEFAULT_TABLE_WIDTH);

    let mut source = String::new();
    if std::io::stdin().read_to_string(&mut source).is_err() {
        let _ = std::io::stdout().write_all(b"error\nThe code was not valid UTF-8.");
        return;
    }

    let (status, mut text) = match eval::evaluate(&source, table_width) {
        Ok(out) => ("ok", out),
        Err(err) => ("error", err),
    };
    if text.len() > MAX_OUTPUT_BYTES {
        let mut cut = MAX_OUTPUT_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }

    let mut stdout = std::io::stdout().lock();
    let _ = write!(stdout, "{status}\n{text}");
    let _ = stdout.flush();
}
