//! Turning `/nu` input into nushell source, and results into replies.

use crate::sandbox::EvalError;

/// Discord rejects messages longer than this many characters.
pub const DISCORD_MESSAGE_LIMIT: usize = 2000;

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

/// The reply to a `/nu` command: the code that was run (so everyone in the
/// channel can see it), then its result. Always fits in one message.
pub fn format_reply(code: &str, result: &Result<String, EvalError>) -> String {
    const OUTPUT_TRUNCATED: &str = "\n… (output truncated)";

    let echoed = code_block("nu", code, MAX_ECHOED_CODE, "\n… (code truncated)");
    // One character for the newline between the two parts.
    let budget = DISCORD_MESSAGE_LIMIT - echoed.chars().count() - 1;
    let result = match result {
        Ok(out) if out.trim().is_empty() => code_block("", "(no output)", budget, OUTPUT_TRUNCATED),
        Ok(out) => code_block("", out.trim_end(), budget, OUTPUT_TRUNCATED),
        Err(EvalError::Nushell(msg)) => code_block("", msg.trim_end(), budget, OUTPUT_TRUNCATED),
        Err(EvalError::Timeout) => "Stopped: the code ran too long.".into(),
        Err(EvalError::OutOfMemory) => "Stopped: the code used too much memory.".into(),
        Err(EvalError::StackOverflow) => "Stopped: the code recursed too deeply.".into(),
        Err(EvalError::Crashed(_)) => "Nushell crashed while running that code.".into(),
    };
    format!("{echoed}\n{result}")
}

/// Wrap text in a code block of at most `max_chars` characters, fences
/// included. Backticks inside are neutralised so the text can't close the
/// block early (or open a new one).
fn code_block(lang: &str, text: &str, max_chars: usize, truncated: &str) -> String {
    let open = format!("```{lang}\n");
    const CLOSE: &str = "\n```";

    // A zero-width space after each backtick.
    let text = text.replace('`', "`\u{200b}");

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
            format_reply("3 + 4", &Ok("7\n".into())),
            "```nu\n3 + 4\n```\n```\n7\n```"
        );
        assert_eq!(
            format_reply("null", &Ok("".into())),
            "```nu\nnull\n```\n```\n(no output)\n```"
        );
        assert_eq!(
            format_reply("loop {}", &Err(EvalError::Timeout)),
            "```nu\nloop {}\n```\nStopped: the code ran too long."
        );
    }

    #[test]
    fn reply_cannot_escape_code_blocks() {
        let reply = format_reply("'```' + '@everyone'", &Ok("```\n@everyone".into()));
        assert_eq!(reply.matches("```").count(), 4, "{reply}");
    }

    #[test]
    fn long_code_and_output_are_truncated() {
        for (code, out) in [
            ("1".repeat(3000), "é".repeat(5000)),
            ("`".repeat(3000), "`".repeat(5000)),
            ("x".to_string(), "y".repeat(5000)),
        ] {
            let reply = format_reply(&code, &Ok(out));
            assert!(
                reply.chars().count() <= DISCORD_MESSAGE_LIMIT,
                "{}",
                reply.chars().count()
            );
            assert!(reply.ends_with("```"));
            assert!(reply.contains("(output truncated)"));
        }
        let reply = format_reply(&"1".repeat(3000), &Ok("7".into()));
        assert!(reply.contains("(code truncated)"));
        assert!(reply.ends_with("```\n7\n```"), "{reply}");
    }
}
