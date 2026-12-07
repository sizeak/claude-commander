//! How a frontend judges a title typed over an existing one.

use claude_commander_protocol::title::{TitleRejection, normalize_title};

/// The new title `typed` gives a session titled `original`: `None` when it is
/// unchanged, which is not judged again — so a session titled before the
/// title rule can still be saved — else the title by the shared rule
/// ([`normalize_title`]), or why it is refused.
pub fn changed_title(original: &str, typed: &str) -> Result<Option<String>, TitleRejection> {
    if typed.trim() == original {
        return Ok(None);
    }
    normalize_title(typed).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unchanged_title_is_not_judged_and_a_changed_one_is() {
        let long = "t".repeat(claude_commander_protocol::title::MAX_TITLE_CHARS + 1);
        assert_eq!(changed_title(&long, &format!(" {long} ")), Ok(None));
        assert_eq!(changed_title("old", " new "), Ok(Some("new".into())));
        assert_eq!(changed_title("old", "  "), Err(TitleRejection::Empty));
    }
}
