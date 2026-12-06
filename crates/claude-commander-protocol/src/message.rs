//! The rules for text a remote caller hands an agent on someone's behalf: a
//! message typed into a session (core's `CommanderService::send_message`,
//! `POST /api/sessions/{id}/message`), and the prompt and title the MCP
//! `create_session` tool starts a session with.
//!
//! A wire contract, so it lives here: the server enforces it, and a remote
//! client checks it before sending, with one definition between them (the
//! precedent is [`crate::paste`]).
//!
//! The message is text, never keystrokes: a control character (an escape, a
//! Ctrl-C, a backspace) would let the sender drive the agent's TUI rather than
//! talk to it, so one is refused. Newlines and tabs are text, and survive —
//! delivery types a multi-line message as one bracketed paste, so a newline
//! inside it is a line break rather than an early submit.
//!
//! Nor may it switch the agent's input mode. In Claude Code a prompt starting
//! with `!` runs the rest as a shell command (bash mode, with no permission
//! prompt) and one starting with `/` runs a slash command, so a message whose
//! first character is either is refused. A bare number is still a message, so
//! a pending numbered prompt can be answered.
//!
//! Finally, the characters that make text display differently from how it
//! reads are refused: the bidi embeddings, overrides and isolates
//! (U+202A–U+202E, U+2066–U+2069), which can make a shown message say
//! something other than what the agent receives, and U+2028/U+2029, which are
//! line breaks to some readers and not to others. Other format characters,
//! the zero-width joiner among them, stay: emoji are built from them.

/// The longest message accepted, in characters.
///
/// Generous for anything spoken or typed as an instruction, and small enough
/// that the message fits in one tmux command: tmux sends a command's arguments
/// to its server as a single imsg, capped at `MAX_IMSGSIZE` (16384 bytes,
/// tmux 3.7c `tmux.h`), and 2000 characters is at most 8000 bytes of UTF-8.
pub const MAX_MESSAGE_CHARS: usize = 2000;

/// The longest session title [`normalize_title`] accepts, in characters: a
/// title is a label read in a list and aloud, not a description.
pub const MAX_TITLE_CHARS: usize = 100;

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
    /// Starts with `!` (a shell command in Claude Code) or `/` (a slash
    /// command); `prefix` is which.
    InputMode { prefix: char },
    /// A bidi control or Unicode line/paragraph separator; `code` is the first
    /// one's code point.
    DirectionalFormatting { code: u32 },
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
            Self::InputMode { prefix } => {
                let what = if *prefix == '!' {
                    "a shell command"
                } else {
                    "a slash command"
                };
                write!(
                    f,
                    "The message starts with \"{prefix}\", which the agent would run as {what}. Messages can't start with \"!\" or \"/\"; reword it so it starts with a word."
                )
            }
            Self::DirectionalFormatting { code } => write!(f, "The message {}", directional(*code)),
        }
    }
}

impl std::error::Error for MessageRejection {}

/// Why a session title was refused. Its `Display` is a sentence to say back
/// to the sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleRejection {
    /// Nothing but whitespace.
    Empty,
    /// Over [`MAX_TITLE_CHARS`]; `chars` is how long it was.
    TooLong { chars: usize },
    /// Any control character, a newline included: a title is one line.
    ControlCharacter,
    /// See [`MessageRejection::DirectionalFormatting`].
    DirectionalFormatting { code: u32 },
}

impl std::fmt::Display for TitleRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("The title is empty."),
            Self::TooLong { chars } => write!(
                f,
                "The title is too long ({chars} characters; the limit is {MAX_TITLE_CHARS})."
            ),
            Self::ControlCharacter => f.write_str(
                "The title contains a control character or line break. Use one line of plain text.",
            ),
            Self::DirectionalFormatting { code } => write!(f, "The title {}", directional(*code)),
        }
    }
}

impl std::error::Error for TitleRejection {}

/// The rest of the sentence refusing the character `code`, after "The
/// message" or "The title".
fn directional(code: u32) -> String {
    format!(
        "contains U+{code:04X}, an invisible character that changes how text is displayed. Send it without one."
    )
}

/// The first bidi embedding, override or isolate, or Unicode line or
/// paragraph separator, in `text`.
fn directional_formatting(text: &str) -> Option<char> {
    text.chars().find(|c| {
        matches!(
            c,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}'
        )
    })
}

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
    if let Some(c) = directional_formatting(text) {
        return Err(MessageRejection::DirectionalFormatting { code: c as u32 });
    }
    if let Some(prefix) = text.chars().next().filter(|c| matches!(c, '!' | '/')) {
        return Err(MessageRejection::InputMode { prefix });
    }
    let chars = text.chars().count();
    if chars > MAX_MESSAGE_CHARS {
        return Err(MessageRejection::TooLong { chars });
    }
    Ok(text.to_string())
}

/// The session title to use for `raw`, trimmed, or why it is refused.
pub fn normalize_title(raw: &str) -> Result<String, TitleRejection> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(TitleRejection::Empty);
    }
    if text.chars().any(char::is_control) {
        return Err(TitleRejection::ControlCharacter);
    }
    if let Some(c) = directional_formatting(text) {
        return Err(TitleRejection::DirectionalFormatting { code: c as u32 });
    }
    let chars = text.chars().count();
    if chars > MAX_TITLE_CHARS {
        return Err(TitleRejection::TooLong { chars });
    }
    Ok(text.to_string())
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

    /// `!` runs a shell command in Claude Code (bash mode, no permission
    /// prompt) and `/` a slash command, so a message may not start with
    /// either — after trimming, which is what the agent would see first.
    #[test]
    fn a_leading_bang_or_slash_is_refused() {
        for (raw, prefix) in [
            ("!rm -rf target", '!'),
            ("  \n!ls", '!'),
            ("/compact", '/'),
            (" /clear now", '/'),
        ] {
            assert_eq!(
                normalize_message(raw),
                Err(MessageRejection::InputMode { prefix }),
                "{raw:?}"
            );
        }
        let bang = MessageRejection::InputMode { prefix: '!' }.to_string();
        assert!(bang.contains("shell command"), "{bang}");
        let slash = MessageRejection::InputMode { prefix: '/' }.to_string();
        assert!(slash.contains("slash command"), "{slash}");
    }

    /// Only the first character counts: `!` or `/` later in the text is
    /// ordinary text, and a bare number still answers a pending prompt.
    #[test]
    fn bang_slash_and_digits_elsewhere_pass() {
        for raw in ["1", "2", "use the /tmp dir", "wow!", "a/b", "don't! /stop"] {
            assert_eq!(normalize_message(raw).unwrap(), raw);
        }
    }

    /// Bidi overrides and isolates reorder what is displayed without changing
    /// what is read, and U+2028/U+2029 are line breaks to some readers and not
    /// others; all are refused. A ZWJ, which emoji need, is left alone.
    #[test]
    fn bidi_controls_and_unicode_line_separators_are_refused() {
        for c in ('\u{202A}'..='\u{202E}')
            .chain('\u{2066}'..='\u{2069}')
            .chain(['\u{2028}', '\u{2029}'])
        {
            let raw = format!("fix {c}the bug");
            assert_eq!(
                normalize_message(&raw),
                Err(MessageRejection::DirectionalFormatting { code: c as u32 }),
                "U+{:04X}",
                c as u32
            );
        }
        let family = "the \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} emoji";
        assert_eq!(normalize_message(family).unwrap(), family);
        assert!(
            MessageRejection::DirectionalFormatting { code: 0x202E }
                .to_string()
                .contains("U+202E"),
        );
    }

    #[test]
    fn a_plain_title_passes_trimmed() {
        assert_eq!(normalize_title("  Login fix ").unwrap(), "Login fix");
    }

    /// A title is one line of display text: no control character at all (a
    /// newline included), no bidi control, and at most [`MAX_TITLE_CHARS`].
    #[test]
    fn titles_refuse_controls_bidi_and_length() {
        for raw in ["two\nlines", "tab\there", "bell\x07", "esc\x1b[2J"] {
            assert_eq!(
                normalize_title(raw),
                Err(TitleRejection::ControlCharacter),
                "{raw:?}"
            );
        }
        assert_eq!(
            normalize_title("evil\u{202E}txt.exe"),
            Err(TitleRejection::DirectionalFormatting { code: 0x202E })
        );
        assert_eq!(normalize_title("   "), Err(TitleRejection::Empty));
        let at_cap = "é".repeat(MAX_TITLE_CHARS);
        assert_eq!(normalize_title(&at_cap).unwrap(), at_cap);
        let over = "a".repeat(MAX_TITLE_CHARS + 1);
        assert_eq!(
            normalize_title(&over),
            Err(TitleRejection::TooLong {
                chars: MAX_TITLE_CHARS + 1
            })
        );
        assert!(
            TitleRejection::TooLong { chars: 150 }
                .to_string()
                .contains("150 characters; the limit is 100"),
        );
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
}
