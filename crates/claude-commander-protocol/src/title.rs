//! The rule for a session's title as a caller gives it: core's
//! `CommanderService` create, rename and edit (so `POST /api/sessions`,
//! `PATCH` and every frontend) and the MCP `create_session` tool.
//!
//! A wire contract, so it lives here: the server enforces it, and a remote
//! client can check it before sending, with one definition between them (the
//! precedent is [`crate::message`]).
//!
//! A title is one line of visible text, read in a list and aloud, at most
//! [`MAX_TITLE_CHARS`]. Its characters are an allow-list by Unicode general
//! category (`REFUSED`), so a character nobody thought of — or one Unicode
//! has yet to assign — is refused rather than let through.

use std::sync::LazyLock;

use regex::Regex;

/// The longest session title [`normalize_title`] accepts, in characters: a
/// title is a label read in a list and aloud, not a description.
pub const MAX_TITLE_CHARS: usize = 100;

/// One character a title may not hold.
///
/// Allowed: letters, marks, numbers, punctuation and symbols (`L`, `M`, `N`,
/// `P`, `S`) and the plain space — [`normalize_title`] first makes every
/// other space one ([`OTHER_SPACES`]). So refused: the line and paragraph
/// separators (`Zl`, `Zp`), and every control, format (bidi overrides and
/// isolates, the left-to-right and right-to-left marks, the zero-width
/// space, the byte-order mark, tag characters), private-use, surrogate and
/// unassigned code point (`C`).
///
/// Then any default-ignorable code point is refused too, whatever its
/// category, since none is visible: that catches the Hangul fillers, which
/// are letters (`Lo`), and the combining grapheme joiner, a mark (`Mn`).
///
/// Except the joiners and variation selectors, invisible as they are,
/// because they shape the visible characters beside them: the zero-width
/// non-joiner and joiner (`Cf`) in Persian and Indic words and emoji
/// sequences, the variation selectors (`Mn`) in emoji and CJK.
static REFUSED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"[[^\p{{L}}\p{{M}}\p{{N}}\p{{P}}\p{{S}}\x20]\p{{Default_Ignorable_Code_Point}}--[{JOINERS}]]"
    ))
    .expect("valid regex")
});

/// The joiners and variation selectors [`REFUSED`] keeps, as the inside of a
/// regex character class.
const JOINERS: &str = r"\x{200C}\x{200D}\x{FE00}-\x{FE0F}\x{E0100}-\x{E01EF}";

/// Every space separator (`Zs`) but the plain space: a no-break space
/// (Option+Space on a Mac), the ideographic space a CJK input method types.
/// Each is a space as the sender sees it, so it is made a plain one.
static OTHER_SPACES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{Zs}--\x20]").expect("valid regex"));

/// Nothing but joiners: allowed characters, but nothing to read.
static ONLY_JOINERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\A[{JOINERS}]*\z")).expect("valid regex"));

/// Why a session title was refused. Its `Display` is a sentence to say back
/// to the sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleRejection {
    /// Nothing visible: empty, whitespace, or only joiners.
    Empty,
    /// Over [`MAX_TITLE_CHARS`]; `chars` is how long it was.
    TooLong { chars: usize },
    /// A control character or line break, a newline or U+2028 included: a
    /// title is one line.
    ControlCharacter,
    /// Any other character outside the allow-list (`REFUSED`): invisible,
    /// or one that changes how the text around it is displayed.
    Invisible { code: u32 },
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
            Self::Invisible { code } => write!(
                f,
                "The title contains U+{code:04X}, a character that is invisible or changes how text is displayed. Use visible text only."
            ),
        }
    }
}

impl std::error::Error for TitleRejection {}

/// `text` with each run of whitespace made one plain space and every other
/// character a title refuses dropped: a title made from something else that
/// may hold them (a prompt's words), rather than a title refused for a
/// character the caller never typed into one.
pub fn title_text(text: &str) -> String {
    let mut title = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        let word = REFUSED.replace_all(word, "");
        if !ONLY_JOINERS.is_match(&word) {
            if !title.is_empty() {
                title.push(' ');
            }
            title.push_str(&word);
        }
    }
    title
}

/// The session title to use for `raw` — trimmed, its spaces made plain
/// ones — or why it is refused.
pub fn normalize_title(raw: &str) -> Result<String, TitleRejection> {
    let spaced = OTHER_SPACES.replace_all(raw, " ");
    let text = spaced.trim();
    if let Some(found) = REFUSED.find(text) {
        let c = found
            .as_str()
            .chars()
            .next()
            .expect("a match is one character");
        // The only whitespace left once other spaces are plain ones is a
        // control or a line or paragraph separator: a line break either way.
        return Err(if c.is_control() || c.is_whitespace() {
            TitleRejection::ControlCharacter
        } else {
            TitleRejection::Invisible { code: c as u32 }
        });
    }
    if ONLY_JOINERS.is_match(text) {
        return Err(TitleRejection::Empty);
    }
    let chars = text.chars().count();
    if chars > MAX_TITLE_CHARS {
        return Err(TitleRejection::TooLong { chars });
    }
    Ok(text.to_string())
}

/// `text` made a title the rule accepts, for a title made from an existing
/// branch's name — which git does not cap at the title's length (`git
/// check-ref-format refs/heads/dependabot/npm_and_yarn/` followed by 150 `x`s
/// exits 0 on git 2.56) and lets hold characters a title refuses (the same
/// check exits 0 on `refs/heads/fix` + U+200B + `-login`, and on U+202E in
/// place of U+200B).
///
/// A name the rule accepts is returned as-is. Otherwise the refused
/// characters are dropped, the rest is cut on a character, and it ends in `-`
/// and eight hex digits of a hash of the whole of `text`, so two names that
/// differ only past the cut, or only by a dropped character, still fit to
/// different titles. Core recognises a title fitted from a session's base
/// branch (`CommanderService::create_session`), so this is part of the
/// contract: a client and server of the same version fit a name alike.
pub fn fit_title(text: &str) -> String {
    /// `-` and eight hex digits.
    const SUFFIX_CHARS: usize = 9;
    if normalize_title(text).as_deref() == Ok(text) {
        return text.to_string();
    }
    let keep: String = title_text(text)
        .chars()
        .take(MAX_TITLE_CHARS - SUFFIX_CHARS)
        .collect();
    format!("{keep}-{:08x}", fnv1a(text))
}

/// 32-bit FNV-1a: tiny, and stable across Rust versions and platforms (std's
/// `DefaultHasher` promises neither), so a name always fits to the same title.
fn fnv1a(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A space is a space however it was typed — a no-break space, or the
    /// ideographic space a CJK input method types — so it is made a plain
    /// one rather than refused. A line or paragraph separator is a line
    /// break, refused as one.
    #[test]
    fn other_spaces_are_plain_spaces_and_separators_are_line_breaks() {
        assert_eq!(
            normalize_title("ログイン\u{3000}修正").unwrap(),
            "ログイン 修正"
        );
        assert_eq!(
            normalize_title("\u{00A0}fix\u{00A0}auth\u{00A0}").unwrap(),
            "fix auth"
        );
        for raw in ["a\u{2028}b", "a\u{2029}b"] {
            assert_eq!(
                normalize_title(raw),
                Err(TitleRejection::ControlCharacter),
                "{raw:?}"
            );
        }
    }

    /// A word that is only joiners once the refused characters are dropped is
    /// no word: it is left out, not kept as an invisible gap.
    #[test]
    fn title_text_drops_refused_characters_and_joiner_only_words() {
        assert_eq!(
            title_text("Fix\u{200B}  the \u{FE0F}\u{200D} bug"),
            "Fix the bug"
        );
        assert_eq!(title_text("\u{FE0F}"), "");
        assert_eq!(title_text("❤\u{FE0F} fix"), "❤\u{FE0F} fix");
    }

    /// An invisible character hides or disguises what a title says: a
    /// zero-width space makes two titles that look the same differ, and a
    /// left-to-right or right-to-left mark reorders what is displayed. So any
    /// one is refused — except the joiners and variation selectors, which shape
    /// the visible characters beside them (Persian and Indic words, emoji).
    #[test]
    fn titles_refuse_invisible_characters_but_keep_joiners() {
        for (raw, code) in [
            ("login\u{200B}fix", 0x200B),
            ("\u{200E}login", 0x200E),
            ("login\u{200F}", 0x200F),
            ("a\u{061C}b", 0x061C),
            ("a\u{2060}b", 0x2060),
            ("\u{FEFF}login", 0xFEFF),
            ("soft\u{00AD}hyphen", 0x00AD),
            ("\u{3164}", 0x3164),
            ("tag\u{E0041}", 0xE0041),
        ] {
            assert_eq!(
                normalize_title(raw),
                Err(TitleRejection::Invisible { code }),
                "{raw:?}"
            );
        }
        assert_eq!(
            TitleRejection::Invisible { code: 0x200B }.to_string(),
            "The title contains U+200B, a character that is invisible or changes how text is displayed. Use visible text only."
        );
        for kept in ["می\u{200C}خواهم", "👨\u{200D}👩\u{200D}👧", "❤\u{FE0F} fix"] {
            assert_eq!(normalize_title(kept).unwrap(), kept, "{kept:?}");
        }
        // Joiners alone are still nothing to read.
        assert_eq!(
            normalize_title("\u{200D}\u{FE0F}"),
            Err(TitleRejection::Empty)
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
            Err(TitleRejection::Invisible { code: 0x202E })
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

    /// Two names that differ only past the limit still fit to different
    /// titles. The cut keeps the name's start, and the same name always fits
    /// the same way.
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

    /// A branch name may hold characters a title refuses, so fitting drops
    /// them — and adds the hash, so two names differing only by one stay
    /// apart.
    #[test]
    fn fit_title_drops_what_the_rule_refuses() {
        for name in [
            "fix\u{200B}-login",
            "fix\u{202E}-login",
            "fix\u{200E}-login",
        ] {
            let fitted = fit_title(name);
            assert!(fitted.starts_with("fix-login-"), "{fitted:?}");
            assert_eq!(normalize_title(&fitted).unwrap(), fitted);
            assert_ne!(fitted, fit_title("fix-login"));
        }
        assert_ne!(
            fit_title("fix\u{200B}-login"),
            fit_title("fix\u{200E}-login")
        );
    }
}
