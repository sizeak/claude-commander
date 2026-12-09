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
//! category (`REFUSED`), so a character nobody thought of is refused rather
//! than let through.

use std::sync::LazyLock;

use regex::Regex;

/// The longest session title [`normalize_title`] accepts, in characters: a
/// title is a label read in a list and aloud, not a description.
pub const MAX_TITLE_CHARS: usize = 100;

/// One character a title may not hold.
///
/// Allowed: letters, marks, numbers, punctuation and symbols (`L`, `M`, `N`,
/// `P`, `S`), private-use glyphs (`Co`: a Powerline or Nerd Font icon,
/// drawn by the font that defines it) and the plain space —
/// [`normalize_title`] first makes every other space one
/// ([`OTHER_SPACES`]). So refused: the line and paragraph
/// separators (`Zl`, `Zp`), and every control, format (bidi overrides and
/// isolates, the left-to-right and right-to-left marks, the zero-width
/// space, the byte-order mark, tag characters outside a flag
/// ([`FLAG_TAGS`])) and surrogate (`Cc`, `Cf`, `Cs`).
///
/// An unassigned code point (`Cn`) is allowed: it is most likely an emoji
/// newer than this build's Unicode tables, visible on the sender's device —
/// but not a noncharacter, which is never assigned.
///
/// Then any default-ignorable code point is refused too, whatever its
/// category, since none is visible: that catches the Hangul fillers, which
/// are letters (`Lo`), the combining grapheme joiner, a mark (`Mn`), and the
/// unassigned code points Unicode reserves for future invisible ones. And
/// U+2800, the blank Braille pattern: a symbol (`So`), but drawn as nothing.
///
/// Except the joiners and variation selectors ([`JOINERS`]), invisible as
/// they are, because they shape the visible characters beside them: the
/// zero-width non-joiner and joiner (`Cf`) in Persian and Indic words and
/// emoji sequences, the variation selectors (`Mn`) in emoji, CJK and
/// Mongolian. And the format characters that are drawn ([`DRAWN_FORMAT`]).
static REFUSED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"[[^\p{{L}}\p{{M}}\p{{N}}\p{{P}}\p{{S}}\p{{Co}}\p{{Cn}}\x20]\p{{Default_Ignorable_Code_Point}}\p{{Noncharacter_Code_Point}}\x{{2800}}--[{JOINERS}{DRAWN_FORMAT}]]"
    ))
    .expect("valid regex")
});

/// The joiners and variation selectors [`REFUSED`] keeps, as the inside of a
/// regex character class: the zero-width non-joiner and joiner, the
/// variation selectors, and the Mongolian free variation selectors.
const JOINERS: &str =
    r"\x{200C}\x{200D}\x{FE00}-\x{FE0F}\x{E0100}-\x{E01EF}\x{180B}-\x{180D}\x{180F}";

/// The format characters (`Cf`) that are drawn, not invisible: the prepended
/// concatenation marks that Arabic, Syriac and Kaithi number signs and the
/// end-of-ayah mark are written with. [`REFUSED`] keeps them.
const DRAWN_FORMAT: &str =
    r"\x{0600}-\x{0605}\x{06DD}\x{070F}\x{0890}\x{0891}\x{08E2}\x{110BD}\x{110CD}";

/// Every space separator (`Zs`) but the plain space, such as a no-break space
/// or the ideographic space (U+3000). Each is a space as the sender sees it,
/// so it is made a plain one.
static OTHER_SPACES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{Zs}--\x20]").expect("valid regex"));

/// A subdivision flag (England's, Scotland's): a black flag, tags spelling
/// an ISO 3166-2 code — two letters, then one to three letters or digits —
/// and a cancel tag. The only shape tag characters are allowed in, which
/// leaves them at most a short code's worth of hidden text, not a message.
static FLAG_TAGS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\x{1F3F4}[\x{E0061}-\x{E007A}]{2}[\x{E0030}-\x{E0039}\x{E0061}-\x{E007A}]{1,3}\x{E007F}",
    )
    .expect("valid regex")
});

/// A word of nothing but joiners: allowed characters, but nothing to read.
static ONLY_JOINERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"\A[{JOINERS}]*\z")).expect("valid regex"));

/// Why a session title was refused. Its `Display` is a sentence to say back
/// to the sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleRejection {
    /// Nothing visible: empty, or only whitespace, joiners or invisible
    /// characters.
    Empty,
    /// Over [`MAX_TITLE_CHARS`]; `chars` is how long it was.
    TooLong { chars: usize },
    /// A control character or line break, a newline or U+2028 included: a
    /// title is one line.
    ControlCharacter,
    /// Any other character outside the allow-list (`REFUSED`): invisible,
    /// or one that changes how the text around it is displayed. Or the first
    /// of a word of nothing but joiners, which is an invisible word.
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

/// Every character in `text` the rule refuses: a [`REFUSED`] match outside a
/// subdivision flag ([`FLAG_TAGS`]), whose tags are allowed. The one
/// definition both [`normalize_title`] and [`title_text`] judge by.
///
/// Both kinds of match come in order, so one pass walks them together: the
/// time is linear in `text`, not in matches times flags.
fn refused(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    let mut flags = FLAG_TAGS.find_iter(text).map(|m| m.range()).peekable();
    REFUSED.find_iter(text).filter(move |m| {
        while flags.next_if(|flag| flag.end <= m.start()).is_some() {}
        !flags.peek().is_some_and(|flag| flag.contains(&m.start()))
    })
}

/// `text` with each run of whitespace made one plain space and every other
/// character a title refuses dropped: a title made from something else that
/// may hold them (a prompt's words), rather than a title refused for a
/// character the caller never typed into one.
pub fn title_text(text: &str) -> String {
    let mut title = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        let mut kept = String::with_capacity(word.len());
        let mut from = 0;
        for found in refused(word) {
            kept.push_str(&word[from..found.start()]);
            from = found.end();
        }
        kept.push_str(&word[from..]);
        if !ONLY_JOINERS.is_match(&kept) {
            if !title.is_empty() {
                title.push(' ');
            }
            title.push_str(&kept);
        }
    }
    title
}

/// `text` made a title of at most `max` characters, by [`title_text`]:
/// cleaned, so only kept characters count towards `max`, then cut, then
/// cleaned again, so a cut through a subdivision flag drops its loose tags
/// rather than leaving what the rule refuses.
pub fn cut_title_text(text: &str, max: usize) -> String {
    title_text(&title_text(text).chars().take(max).collect::<String>())
}

/// The session title to use for `raw` — trimmed, its spaces made plain
/// ones — or why it is refused. The trim takes any whitespace, so a line
/// break or tab at either end (a pasted line's) is dropped, not refused.
pub fn normalize_title(raw: &str) -> Result<String, TitleRejection> {
    let spaced = plain_spaced(raw);
    let text = spaced.trim();
    let refused: Vec<char> = refused(text)
        .map(|found| {
            let mut c = found.as_str().chars();
            c.next().expect("a match is one character")
        })
        .collect();
    // The only whitespace left once other spaces are plain ones is a control
    // or a line or paragraph separator: a line break either way.
    if refused.iter().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(TitleRejection::ControlCharacter);
    }
    // Nothing to read once the invisible characters are left out (only
    // joiners, say): empty, rather than refused for one.
    if title_text(text).is_empty() {
        return Err(TitleRejection::Empty);
    }
    if let Some(&c) = refused.first() {
        return Err(TitleRejection::Invisible { code: c as u32 });
    }
    // Joiners are kept for the characters they shape; a word of nothing else
    // shapes nothing, and would be an invisible word.
    if let Some(word) = text.split_whitespace().find(|w| ONLY_JOINERS.is_match(w)) {
        let c = word.chars().next().expect("a word is not empty");
        return Err(TitleRejection::Invisible { code: c as u32 });
    }
    let chars = text.chars().count();
    if chars > MAX_TITLE_CHARS {
        return Err(TitleRejection::TooLong { chars });
    }
    Ok(text.to_string())
}

/// The new title `typed` gives a session titled `current` (`None` for a new
/// session): `Ok(None)` when it is the title the session already has, which
/// is not judged again — so a session titled before the rule can still be
/// saved — else the title by [`normalize_title`], or why it is refused.
pub fn changed_title(current: Option<&str>, typed: &str) -> Result<Option<String>, TitleRejection> {
    TitleChange::new(typed).against(current)
}

/// [`changed_title`] in two steps, for a caller that must judge a title
/// before it can read the current one: [`new`](Self::new) does the work over
/// the typed text — a title can be a whole request body — and
/// [`against`](Self::against) only compares strings, so it can run under a
/// lock.
#[derive(Debug, Clone)]
pub struct TitleChange {
    typed: String,
    judged: Result<String, TitleRejection>,
    /// The typed title trimmed, its spaces made plain ones — which a judged
    /// title already is, so kept only for a refused one.
    refused_trimmed: Option<String>,
}

impl TitleChange {
    pub fn new(typed: impl Into<String>) -> Self {
        let typed = typed.into();
        let judged = normalize_title(&typed);
        let refused_trimmed = judged
            .is_err()
            .then(|| plain_spaced(&typed).trim().to_string());
        Self {
            typed,
            judged,
            refused_trimmed,
        }
    }

    /// Why the typed title is refused as a new one, if it is.
    pub fn rejection(&self) -> Option<TitleRejection> {
        self.judged.as_ref().err().copied()
    }

    /// The title this gives a session titled `current`, as [`changed_title`]
    /// says. Unchanged is typed back as it is, or trimmed; any other
    /// difference — tidying a title stored before the rule, say — is a new
    /// title.
    pub fn against(self, current: Option<&str>) -> Result<Option<String>, TitleRejection> {
        let trimmed = self
            .judged
            .as_deref()
            .ok()
            .or(self.refused_trimmed.as_deref());
        if current.is_some_and(|current| self.typed == current || trimmed == Some(current)) {
            return Ok(None);
        }
        self.judged.map(Some)
    }
}

/// `text` with every space made a plain one ([`OTHER_SPACES`]).
fn plain_spaced(text: &str) -> std::borrow::Cow<'_, str> {
    OTHER_SPACES.replace_all(text, " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unchanged_title_is_not_judged_and_a_changed_one_is() {
        let long = "t".repeat(MAX_TITLE_CHARS + 1);
        assert_eq!(
            changed_title(Some(&long), &format!(" {long}\u{3000}")),
            Ok(None)
        );
        // A title stored before the rule, untrimmed or with other spaces,
        // is unchanged when typed back as it is.
        let old = format!(" {long}\u{3000}x");
        assert_eq!(changed_title(Some(&old), &old), Ok(None));
        assert_eq!(changed_title(Some("old"), " new "), Ok(Some("new".into())));
        assert_eq!(changed_title(Some("old"), "  "), Err(TitleRejection::Empty));
        assert_eq!(
            changed_title(None, &long),
            Err(TitleRejection::TooLong { chars: 101 })
        );
        assert_eq!(changed_title(None, " new "), Ok(Some("new".into())));
        // Tidying a title stored before the rule is a change, and is saved.
        assert_eq!(
            changed_title(Some(" fix\u{A0}auth "), "fix auth"),
            Ok(Some("fix auth".into()))
        );
    }

    /// A space is a space however it was typed — a no-break space, or the
    /// ideographic space (U+3000) of CJK text — so it is made a plain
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

    /// Emoji keep coming: one this build's Unicode tables do not know yet
    /// (U+1FAC8, Emoji 17 — unassigned in regex-syntax 0.8.11's tables, which
    /// are Unicode 16.0.0: `unicode_tables/general_category.rs`, `UNASSIGNED`
    /// holds 1FAC7–1FACD) is visible to the sender's phone, so an unassigned
    /// code point is allowed — though not a noncharacter, which never will
    /// be one. A subdivision flag (England's) is spelled in tag characters,
    /// allowed in that shape only.
    #[test]
    fn new_emoji_and_subdivision_flags_pass() {
        let england = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
        // A private-use glyph is drawn by the font that defines it: here
        // Powerline's branch icon.
        for kept in [
            "\u{1FAC8} fix",
            &format!("{england} release"),
            "\u{E0A0} fix",
        ] {
            assert_eq!(normalize_title(kept).unwrap(), kept, "{kept:?}");
        }
        for (raw, code) in [
            ("fix\u{2800}", 0x2800),
            ("a\u{FDD0}b", 0xFDD0),
            ("a\u{FFFF}b", 0xFFFF),
            // Tags outside a flag: an unterminated run, and one with no flag.
            ("\u{1F3F4}\u{E0067}\u{E0062} x", 0xE0067),
            ("x\u{E0067}\u{E0062}\u{E007F}", 0xE0067),
            // A flag's tags that are no subdivision code: a word ("secret"),
            // or a code starting with digits.
            (
                "\u{1F3F4}\u{E0073}\u{E0065}\u{E0063}\u{E0072}\u{E0065}\u{E0074}\u{E007F}",
                0xE0073,
            ),
            ("\u{1F3F4}\u{E0031}\u{E0032}\u{E0033}\u{E007F}", 0xE0031),
        ] {
            assert_eq!(
                normalize_title(raw),
                Err(TitleRejection::Invisible { code }),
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
        // What the rule allows, it keeps: a subdivision flag's tags too.
        let england = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
        assert_eq!(
            title_text(&format!("{england}\u{200B} release")),
            format!("{england} release")
        );
        assert_eq!(title_text("❤\u{FE0F} fix"), "❤\u{FE0F} fix");
    }

    /// The cut counts only what is kept: refused characters ahead of it use
    /// none of the budget, and a flag the cut goes through still loses its
    /// loose tags.
    #[test]
    fn cut_title_text_spends_its_budget_on_kept_characters() {
        let hidden = format!("{}{}", "\u{200B}".repeat(40), "a".repeat(20));
        assert_eq!(cut_title_text(&hidden, 10), "a".repeat(10));
        let england = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
        // The cut leaves the black flag and one tag; the tag goes, the flag
        // (a character in its own right) stays.
        assert_eq!(
            cut_title_text(&format!("fix {england}"), 6),
            "fix \u{1F3F4}"
        );
    }

    /// An invisible character hides or disguises what a title says: a
    /// zero-width space makes two titles that look the same differ, and a
    /// left-to-right or right-to-left mark reorders what is displayed. So any
    /// one is refused — except the joiners and variation selectors, which shape
    /// the visible characters beside them (Persian and Indic words, emoji).
    /// Those are allowed within any word, so they can still make two titles
    /// that look the same differ: the price of not judging which neighbours
    /// they shape. A word of nothing but joiners is refused.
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
            ("a\u{3164}", 0x3164),
            ("tag\u{E0041}", 0xE0041),
            // A word of joiners alone shapes nothing: an invisible word, at
            // either end or between two.
            ("\u{200D} fix", 0x200D),
            ("fix \u{FE0F}", 0xFE0F),
            ("fix \u{200C} it", 0x200C),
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
        for kept in [
            "می\u{200C}خواهم",
            "👨\u{200D}👩\u{200D}👧",
            "❤\u{FE0F} fix",
            // A Mongolian free variation selector shapes its letter too.
            "ᠠ\u{180B}",
            // The Arabic end-of-ayah mark is a format character, but drawn.
            "\u{06DD}١٢",
        ] {
            assert_eq!(normalize_title(kept).unwrap(), kept, "{kept:?}");
        }
        // Joiners alone are still nothing to read, spaced out or not — and
        // nor is a title of only refused invisible characters, which is
        // empty rather than refused for one of them.
        for blank in [
            "\u{200D}\u{FE0F}",
            "\u{200D} \u{200D}",
            "\u{FE0F} \u{FE0F}",
            "\u{200B}",
            "\u{200E} \u{200B}",
        ] {
            assert_eq!(
                normalize_title(blank),
                Err(TitleRejection::Empty),
                "{blank:?}"
            );
        }
    }

    #[test]
    fn a_plain_title_passes_trimmed() {
        assert_eq!(normalize_title("  Login fix ").unwrap(), "Login fix");
    }

    /// Judging a title is linear in its size, however it is crafted: many
    /// flags and many refused characters once took time in their product,
    /// and a request body can hold megabytes of both.
    #[test]
    fn a_crafted_title_is_judged_in_linear_time() {
        let england = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
        let raw = format!("{}{}", england.repeat(20_000), "\u{200B}".repeat(20_000));
        let started = std::time::Instant::now();
        assert_eq!(
            normalize_title(&raw),
            Err(TitleRejection::Invisible { code: 0x200B })
        );
        // A bound far from both: in a debug build this takes about a second
        // linear, and took 28 quadratic — so a loaded runner has room, and
        // the old cost still fails.
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(10), "{took:?}");
    }

    /// A title is one line of display text: no control character at all (a
    /// newline included), no bidi control, and at most [`MAX_TITLE_CHARS`].
    #[test]
    fn titles_refuse_controls_bidi_and_length() {
        // Only controls is still a control, not an empty title.
        for raw in [
            "two\nlines",
            "tab\there",
            "bell\x07",
            "esc\x1b[2J",
            "\x07",
            "\u{200B}\x1b",
        ] {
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
}
