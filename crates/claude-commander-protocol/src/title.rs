//! The rule for a session's title as a caller gives it when creating a
//! session: core's `CommanderService::create_session` (so `POST
//! /api/sessions` and every frontend) and the MCP `create_session` tool.
//!
//! A wire contract, so it lives here: the server enforces it, and a remote
//! client can check it before sending, with one definition between them (the
//! precedent is [`crate::message`]).
//!
//! A title is one line of display text, read in a list and aloud: no control
//! character at all (a newline included), none of the characters that make
//! text display differently from how it reads
//! ([`directional_formatting`]), and at most [`MAX_TITLE_CHARS`].

use crate::message::{directional, directional_formatting};

/// The longest session title [`normalize_title`] accepts, in characters: a
/// title is a label read in a list and aloud, not a description.
pub const MAX_TITLE_CHARS: usize = 100;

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
    /// See [`crate::message::MessageRejection::DirectionalFormatting`].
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

/// `text` fitted to at most [`MAX_TITLE_CHARS`] characters, for a title made
/// from something else that may be longer: an existing branch's name, which
/// git does not cap at this length (`git check-ref-format
/// refs/heads/dependabot/npm_and_yarn/` followed by 150 `x`s exits 0 on git
/// 2.56).
///
/// A short one is returned as-is. A longer one keeps its start, cut on a
/// character, and ends in `-` and eight hex digits of a hash of the whole of
/// `text` — because a session's own branch is named from its title, and two
/// names that differ only past the cut would otherwise fit to the same title
/// and collide.
pub fn fit_title(text: &str) -> String {
    /// `-` and eight hex digits.
    const SUFFIX_CHARS: usize = 9;
    if text.chars().count() <= MAX_TITLE_CHARS {
        return text.to_string();
    }
    let keep: String = text.chars().take(MAX_TITLE_CHARS - SUFFIX_CHARS).collect();
    format!("{keep}-{:08x}", fnv1a(text))
}

/// 32-bit FNV-1a: tiny, and stable across Rust versions and platforms
/// (std's `DefaultHasher` promises neither), so a name always fits to the
/// same title.
fn fnv1a(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name past the limit is cut to exactly the limit, which the rule then
    /// accepts; a shorter one is untouched.
    #[test]
    fn fit_title_cuts_to_the_limit_on_a_character() {
        let long = format!("dependabot/{}", "é".repeat(MAX_TITLE_CHARS));
        let fitted = fit_title(&long);
        assert_eq!(fitted.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(normalize_title(&fitted).unwrap(), fitted);
        assert_eq!(fit_title("fix-auth"), "fix-auth");
        let at_cap = "a".repeat(MAX_TITLE_CHARS);
        assert_eq!(fit_title(&at_cap), at_cap);
    }

    /// A session's own branch is made from its title, so two names that
    /// differ only past the limit must still fit to different titles — or the
    /// second session's branch would collide with the first's. The cut keeps
    /// the name's start, and the same name always fits the same way.
    #[test]
    fn names_that_differ_past_the_limit_fit_to_different_titles() {
        let stem = format!("dependabot/npm_and_yarn/{}", "x".repeat(MAX_TITLE_CHARS));
        let (a, b) = (format!("{stem}-1.2.3"), format!("{stem}-1.3.0"));
        let (fa, fb) = (fit_title(&a), fit_title(&b));
        assert_ne!(fa, fb);
        assert_eq!(fa, fit_title(&a));
        assert!(fa.starts_with("dependabot/npm_and_yarn/xxx"), "{fa}");
        assert_eq!(fa.chars().count(), MAX_TITLE_CHARS);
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
}
