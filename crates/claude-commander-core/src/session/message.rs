//! The rules for a message typed into a session's agent on someone's behalf
//! ([`CommanderService::send_message`](crate::api::CommanderService::send_message)).
//!
//! The message is text, never keystrokes: a control character (an escape, a
//! Ctrl-C, a backspace) would let the sender drive the agent's TUI rather than
//! talk to it, so one is refused. Newlines and tabs are text, and survive —
//! delivery types a multi-line message as one bracketed paste, so a newline
//! inside it is a line break rather than an early submit.

/// The longest message accepted, in characters.
///
/// Generous for anything spoken or typed as an instruction, and small enough
/// that the message fits in one tmux command: tmux sends a command's arguments
/// to its server as a single imsg, capped at `MAX_IMSGSIZE` (16384 bytes,
/// tmux 3.7c `tmux.h`), and 2000 characters is at most 8000 bytes of UTF-8.
pub const MAX_MESSAGE_CHARS: usize = 2000;

/// Why a message was refused. Its `Display` is a sentence to say back to the
/// sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRejection {
    /// Nothing but whitespace.
    Empty,
    /// Over [`MAX_MESSAGE_CHARS`]; `chars` is how long it was.
    TooLong { chars: usize },
    /// A control character other than newline or tab.
    ControlCharacter,
}

impl std::fmt::Display for MessageRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("The message is empty."),
            Self::TooLong { chars } => write!(
                f,
                "The message is too long ({chars} characters; the limit is {MAX_MESSAGE_CHARS})."
            ),
            Self::ControlCharacter => f.write_str(
                "The message contains a control character. Send plain text: newlines and tabs are fine, key presses are not.",
            ),
        }
    }
}

impl std::error::Error for MessageRejection {}

/// The text to type for `raw`, or why it is refused.
///
/// Line endings are normalised to `\n` (a `\r` is Enter to a terminal, and
/// would submit half the message), and surrounding whitespace is trimmed, so
/// a trailing newline does not add a blank line before the submit.
pub fn normalize_message(raw: &str) -> Result<String, MessageRejection> {
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim();
    if text.is_empty() {
        return Err(MessageRejection::Empty);
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(MessageRejection::ControlCharacter);
    }
    let chars = text.chars().count();
    if chars > MAX_MESSAGE_CHARS {
        return Err(MessageRejection::TooLong { chars });
    }
    Ok(text.to_string())
}

/// Whether `text` must be pasted rather than typed: a newline typed into a
/// pane is Enter, and a tab is a completion key in most agent TUIs.
pub fn needs_paste(text: &str) -> bool {
    text.contains(['\n', '\t'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_passes_trimmed() {
        assert_eq!(
            normalize_message("  check on the hung tmux \n").unwrap(),
            "check on the hung tmux"
        );
    }

    #[test]
    fn line_endings_become_newlines_and_survive() {
        assert_eq!(
            normalize_message("one\r\ntwo\rthree\n\tfour").unwrap(),
            "one\ntwo\nthree\n\tfour"
        );
    }

    #[test]
    fn empty_and_blank_messages_are_refused() {
        for raw in ["", "   ", "\n\r\n\t"] {
            assert_eq!(
                normalize_message(raw),
                Err(MessageRejection::Empty),
                "{raw:?}"
            );
        }
    }

    /// Escape sequences, Ctrl-C, backspace, DEL and C1 controls are key
    /// presses, not text.
    #[test]
    fn control_characters_are_refused() {
        for raw in ["stop\x03", "\x1b[A up", "oops\x08", "del\x7f", "c1\u{9b}2J"] {
            assert_eq!(
                normalize_message(raw),
                Err(MessageRejection::ControlCharacter),
                "{raw:?}"
            );
        }
    }

    /// The cap counts characters, not bytes, so non-ASCII text gets the same
    /// allowance.
    #[test]
    fn the_length_cap_counts_characters() {
        let at_cap = "é".repeat(MAX_MESSAGE_CHARS);
        assert_eq!(normalize_message(&at_cap).unwrap(), at_cap);
        let over = "a".repeat(MAX_MESSAGE_CHARS + 1);
        assert_eq!(
            normalize_message(&over),
            Err(MessageRejection::TooLong {
                chars: MAX_MESSAGE_CHARS + 1
            })
        );
        assert!(
            MessageRejection::TooLong { chars: 2500 }
                .to_string()
                .contains("2500 characters; the limit is 2000"),
        );
    }

    #[test]
    fn only_multi_line_or_tabbed_text_is_pasted() {
        assert!(!needs_paste("one line"));
        assert!(needs_paste("two\nlines"));
        assert!(needs_paste("a\ttab"));
    }
}
