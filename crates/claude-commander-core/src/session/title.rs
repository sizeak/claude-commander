//! A checkout's session title, fitted to the shared title rule
//! ([`claude_commander_protocol::title`]) from its branch's name.

use claude_commander_protocol::title::{MAX_TITLE_CHARS, cut_title_text, normalize_title};

/// `text` made a title the rule accepts, for a title made from an existing
/// branch's name — which git does not cap at the title's length (`git
/// check-ref-format refs/heads/dependabot/npm_and_yarn/` followed by 150 `x`s
/// exits 0 on git 2.56) and lets hold characters a title refuses (the same
/// check exits 0 on `refs/heads/fix` + U+200B + `-login`, and on U+202E in
/// place of U+200B).
///
/// A name the rule accepts is returned as it accepts it: trimmed, its spaces
/// made plain ones. Otherwise the refused characters are dropped, the rest
/// is cut on a character (or is `branch`, if nothing the rule allows is
/// left), and it ends in `-` and eight hex digits of a hash of the whole of
/// `text`, so two names that differ only past the cut, or only by a dropped
/// character, still fit to different titles.
pub(crate) fn fit_title(text: &str) -> String {
    /// `-` and eight hex digits.
    const SUFFIX_CHARS: usize = 9;
    if let Ok(title) = normalize_title(text) {
        return title;
    }
    let keep = cut_title_text(text, MAX_TITLE_CHARS - SUFFIX_CHARS);
    // A name of nothing the rule allows still gets a word to read.
    let keep = if keep.is_empty() { "branch" } else { &keep };
    format!("{keep}-{:08x}", fnv1a(text))
}

/// 32-bit FNV-1a: tiny, and a fixed algorithm, so a name always fits to the
/// same title — unlike std's `DefaultHasher`, whose docs say its algorithm is
/// unspecified across releases.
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

    /// git allows a no-break space in a branch name; the rule makes it a
    /// plain one rather than refusing the name, so no hash is needed.
    #[test]
    fn a_name_the_rule_accepts_once_spaced_is_not_hashed() {
        assert_eq!(fit_title("fix\u{A0}login"), "fix login");
        assert_eq!(fit_title("fix-login"), "fix-login");
    }

    /// git accepts a branch named only by a zero-width space; its title is
    /// still something to read, not a bare hash.
    #[test]
    fn a_name_of_nothing_the_rule_allows_still_has_a_word() {
        let fitted = fit_title("\u{200B}");
        assert!(fitted.starts_with("branch-"), "{fitted}");
        assert_eq!(normalize_title(&fitted).unwrap(), fitted);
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

    /// A cut through a subdivision flag would leave its tags loose, which the
    /// rule refuses; the fitted title drops them instead.
    #[test]
    fn a_cut_through_a_flag_still_meets_the_rule() {
        let england = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
        let name = format!("{}{england}{}", "x".repeat(89), "y".repeat(20));
        let fitted = fit_title(&name);
        assert_eq!(normalize_title(&fitted).unwrap(), fitted);
    }
}
