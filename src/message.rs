//! Turning `/nu` input into nushell source, and results into replies.

use crate::sandbox::EvalError;

/// Discord rejects messages longer than this many characters.
pub const DISCORD_MESSAGE_LIMIT: usize = 2000;

/// The most messages one reply may take (`NU_BOT_MAX_MESSAGES` can't go
/// higher). The guest's `MAX_OUTPUT_BYTES` in `sandbox/src/main.rs` must
/// hold this many full messages of 4-byte characters.
pub const MAX_MESSAGES: usize = 10;

/// At most this much of the reply (fences included) echoes the code back.
const MAX_ECHOED_CODE: usize = 600;

/// The code to run from what the user typed or pasted. People paste code
/// blocks, so surrounding fences (with or without a language tag such as
/// `nu`) and inline backticks are removed. `None` if there's nothing to run.
pub fn extract_code(input: &str) -> Option<&str> {
    let input = input.trim();
    let code = if let Some(inner) = input
        .strip_prefix("```")
        .and_then(|rest| rest.strip_suffix("```"))
    {
        // Drop a language tag on the opening fence line ("```nu", "```nushell").
        match inner.split_once('\n') {
            Some((first, body)) if !first.trim().is_empty() && !first.trim().contains(' ') => body,
            _ => inner,
        }
    } else if let Some(inner) = input
        .strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
        // Inline code has no backticks inside. If there are some, the outer
        // ones belong to Nushell backtick strings (`a b` ++ `c`): keep them.
        .filter(|inner| !inner.contains('`'))
    {
        inner
    } else {
        input
    };
    Some(code.trim()).filter(|code| !code.is_empty())
}

const OUTPUT_TRUNCATED: &str = "\n… (output truncated)";

/// The messages that reply to a `/nu` command: the code that was run (so
/// everyone in the channel can see it), then its result. Output too long for
/// one message carries on in more, split between lines, up to `max_messages`
/// messages in all; whatever doesn't fit in those is cut off.
pub fn format_reply(
    code: &str,
    result: &Result<String, EvalError>,
    max_messages: usize,
) -> Vec<String> {
    let echoed = code_block("nu", code, MAX_ECHOED_CODE, "\n… (code truncated)");
    let stopped = |why: &str| vec![format!("{echoed}\n{why}")];
    let output = match result {
        Ok(out) if out.trim().is_empty() => "(no output)",
        Ok(out) => out.trim_end(),
        Err(EvalError::Nushell(msg)) => msg.trim_end(),
        Err(EvalError::Timeout) => return stopped("Stopped: the code ran too long."),
        Err(EvalError::OutOfMemory) => return stopped("Stopped: the code used too much memory."),
        Err(EvalError::StackOverflow) => return stopped("Stopped: the code recursed too deeply."),
        Err(EvalError::Crashed(_)) => return stopped("Nushell crashed while running that code."),
    };

    // One character for the newline after the echoed code.
    let first_budget = DISCORD_MESSAGE_LIMIT - echoed.chars().count() - 1 - FENCES;
    let chunks = split_output(
        &neutralise_backticks(output),
        first_budget,
        DISCORD_MESSAGE_LIMIT - FENCES,
        max_messages.max(1),
    );
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| match i {
            0 => format!("{echoed}\n```\n{chunk}\n```"),
            _ => format!("```\n{chunk}\n```"),
        })
        .collect()
}

/// Characters taken by the fences of an output code block.
const FENCES: usize = "```\n\n```".len();

/// Split `text` into at most `max_chunks` chunks: the first at most
/// `first_budget` characters, the others at most `budget`. Chunks end
/// between lines (the line break is dropped), so table rows stay whole; only
/// a line longer than a whole chunk is cut. If the text doesn't fit, the last
/// chunk ends with `OUTPUT_TRUNCATED`.
fn split_output(text: &str, first_budget: usize, budget: usize, max_chunks: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut rest = text;
    loop {
        let budget = if chunks.is_empty() {
            first_budget
        } else {
            budget
        };
        if rest.chars().count() <= budget {
            chunks.push(rest.to_owned());
            return chunks;
        }
        if chunks.len() + 1 == max_chunks {
            let (head, _) = take_lines(rest, budget - OUTPUT_TRUNCATED.chars().count());
            chunks.push(format!("{head}{OUTPUT_TRUNCATED}"));
            return chunks;
        }
        let (head, tail) = take_lines(rest, budget);
        chunks.push(head.to_owned());
        rest = tail;
    }
}

/// The longest start of `text` that has at most `max_chars` characters and
/// ends at a line break, and what comes after that line break. If the first
/// line alone is too long, it's cut at `max_chars` instead.
fn take_lines(text: &str, max_chars: usize) -> (&str, &str) {
    let Some((limit, _)) = text.char_indices().nth(max_chars) else {
        return (text, "");
    };
    let line_break = if text[limit..].starts_with('\n') {
        Some(limit)
    } else {
        text[..limit].rfind('\n')
    };
    match line_break {
        Some(at) if at > 0 => (&text[..at], &text[at + 1..]),
        _ => text.split_at(limit),
    }
}

/// Put a zero-width space after each backtick, so text in a code block can't
/// close the block early (or open a new one).
fn neutralise_backticks(text: &str) -> String {
    text.replace('`', "`\u{200b}")
}

/// Wrap text in a code block of at most `max_chars` characters, fences
/// included, with backticks neutralised.
fn code_block(lang: &str, text: &str, max_chars: usize, truncated: &str) -> String {
    let open = format!("```{lang}\n");
    const CLOSE: &str = "\n```";

    let text = neutralise_backticks(text);

    let budget = max_chars - open.chars().count() - CLOSE.chars().count();
    let body = if text.chars().count() <= budget {
        text
    } else {
        let keep = budget - truncated.chars().count();
        let mut body: String = text.chars().take(keep).collect();
        body.push_str(truncated);
        body
    };

    format!("{open}{body}{CLOSE}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_bare_code() {
        assert_eq!(extract_code("3 + 4"), Some("3 + 4"));
        assert_eq!(extract_code("  help commands  "), Some("help commands"));
    }

    #[test]
    fn extracts_inline_code() {
        assert_eq!(extract_code("`3 + 4`"), Some("3 + 4"));
        // Backticks that belong to the code itself stay.
        assert_eq!(extract_code("`a b` ++ `c`"), Some("`a b` ++ `c`"));
    }

    #[test]
    fn extracts_code_blocks() {
        assert_eq!(extract_code("```\n3 + 4\n```"), Some("3 + 4"));
        assert_eq!(extract_code("```nu\n3 + 4\n```"), Some("3 + 4"));
        assert_eq!(
            extract_code("```nushell\nlet x = 1\n$x\n```"),
            Some("let x = 1\n$x")
        );
        assert_eq!(extract_code("```3 + 4```"), Some("3 + 4"));
    }

    #[test]
    fn nothing_to_run() {
        assert_eq!(extract_code(""), None);
        assert_eq!(extract_code("   "), None);
        assert_eq!(extract_code("``"), None);
        assert_eq!(extract_code("```\n```"), None);
    }

    #[test]
    fn reply_shows_code_then_output() {
        assert_eq!(
            format_reply("3 + 4", &Ok("7\n".into()), 5),
            ["```nu\n3 + 4\n```\n```\n7\n```"]
        );
        assert_eq!(
            format_reply("null", &Ok("".into()), 5),
            ["```nu\nnull\n```\n```\n(no output)\n```"]
        );
        assert_eq!(
            format_reply("loop {}", &Err(EvalError::Timeout), 5),
            ["```nu\nloop {}\n```\nStopped: the code ran too long."]
        );
    }

    #[test]
    fn reply_cannot_escape_code_blocks() {
        let reply = format_reply("'```' + '@everyone'", &Ok("```\n@everyone".into()), 5);
        assert_eq!(reply.len(), 1);
        assert_eq!(reply[0].matches("```").count(), 4, "{reply:?}");
    }

    /// Every message fits in Discord's limit and is made of whole code
    /// blocks: the echoed code (first message only), then output.
    fn check_messages(code: &str, messages: &[String], max_messages: usize) {
        assert!(!messages.is_empty() && messages.len() <= max_messages);
        for (i, message) in messages.iter().enumerate() {
            let chars = message.chars().count();
            assert!(chars <= DISCORD_MESSAGE_LIMIT, "message {i}: {chars}");
            let fences = if i == 0 { 4 } else { 2 };
            assert_eq!(message.matches("```").count(), fences, "message {i}");
            assert!(message.ends_with("\n```"), "message {i}");
            if i == 0 {
                assert!(message.starts_with("```nu\n"));
            } else {
                assert!(message.starts_with("```\n"));
            }
        }
        if code.chars().count() < MAX_ECHOED_CODE / 2 {
            assert!(messages[0].contains(code));
        }
    }

    /// The output parts of the messages, without fences.
    fn output_parts(messages: &[String]) -> Vec<&str> {
        messages
            .iter()
            .map(|message| {
                let block = message
                    .rsplit_once("\n```\n```\n")
                    .map_or(message.as_str(), |(_, b)| b);
                let block = block.strip_prefix("```\n").unwrap_or(block);
                block.strip_suffix("\n```").unwrap()
            })
            .collect()
    }

    #[test]
    fn long_output_continues_in_more_messages() {
        // A table: whole rows go in each message, and nothing is lost.
        let table: String = (0..180)
            .map(|i| format!("│ {i:>3} │ {} │\n", "é".repeat(40)))
            .collect();
        let messages = format_reply("table", &Ok(table.clone()), 5);
        check_messages("table", &messages, 5);
        assert_eq!(messages.len(), 5);
        assert_eq!(output_parts(&messages).join("\n"), table.trim_end());
        for part in output_parts(&messages) {
            assert!(
                part.lines()
                    .all(|row| row.starts_with('│') && row.ends_with('│'))
            );
        }
    }

    #[test]
    fn output_past_the_last_message_is_cut() {
        // About 37,000 characters: more than `MAX_MESSAGES` messages hold.
        let rows: String = (0..4000).map(|i| format!("row {i}\n")).collect();
        for max in [1, 3, 5, MAX_MESSAGES] {
            let messages = format_reply("rows", &Ok(rows.clone()), max);
            check_messages("rows", &messages, max);
            assert_eq!(messages.len(), max);
            let parts = output_parts(&messages);
            let (last, whole) = parts.split_last().unwrap();
            let last = last.strip_suffix(OUTPUT_TRUNCATED).expect(last);
            // What's shown is the start of the output, in whole rows.
            let mut shown = whole.to_vec();
            shown.push(last);
            let shown = shown.join("\n") + "\n";
            assert!(rows.starts_with(&shown));
            // The messages are nearly full.
            assert!(
                messages
                    .iter()
                    .all(|m| m.chars().count() > DISCORD_MESSAGE_LIMIT - 20)
            );
        }
    }

    #[test]
    fn awkward_output_is_split_safely() {
        for (code, out) in [
            ("1".repeat(3000), "é".repeat(5000)),
            ("`".repeat(3000), "`".repeat(5000)),
            ("x".to_string(), "y".repeat(5000)),
            ("x".to_string(), "`\n".repeat(5000)),
            ("x".to_string(), "\n".repeat(5000) + "end"),
            ("x".to_string(), "🦀".repeat(30_000)),
        ] {
            for max in [1, 2, 5] {
                let messages = format_reply(&code, &Ok(out.clone()), max);
                check_messages(&code, &messages, max);
            }
        }
        // A line longer than a message is cut, and goes on in the next.
        let messages = format_reply("x", &Ok("y".repeat(5000)), 5);
        assert_eq!(messages.len(), 3);
        assert_eq!(output_parts(&messages).concat(), "y".repeat(5000));

        let messages = format_reply(&"1".repeat(3000), &Ok("7".into()), 5);
        assert!(messages[0].contains("(code truncated)"));
        assert!(messages[0].ends_with("```\n7\n```"), "{messages:?}");
    }
}
