//! Session titles made from something else, for the frontends that make
//! them. The rule a title must meet is protocol's
//! ([`claude_commander_protocol::title`]); this is how a client fits a name
//! to it.

use claude_commander_protocol::title::{MAX_TITLE_CHARS, normalize_title, title_text};
use xxhash_rust::xxh3::xxh3_64;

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
/// different titles — and core can tell which branch a fitted title came
/// from (`CommanderService::create_session`).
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
    // xxh3 is a specified algorithm, so a name fits to the same title on
    // every build and platform (std's `DefaultHasher` promises neither).
    format!("{keep}-{:08x}", xxh3_64(text.as_bytes()) as u32)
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
