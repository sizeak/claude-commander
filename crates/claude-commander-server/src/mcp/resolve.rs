//! Turning a tool's spoken session name into one session, or into the answer
//! that explains why it did not resolve.
//!
//! The matching rules — exact, id prefix, normalised, all words, fuzzy — are
//! client logic shared with the other frontends, so they live in
//! [`claude_commander_viewmodel::resolve`] and are unit-tested there. This
//! module owns only the MCP tools' wording.
//!
//! An ambiguous name is answered with a "did you mean" list rather than a
//! guess: these tools read state today, and will act on it later.

use claude_commander_protocol::api::SessionInfo;
use claude_commander_viewmodel::resolve::{Resolution, resolve_session};

use super::format::join_words;

/// Resolve `query` against `sessions`: the one session it names, or the tool
/// answer for a name that matched none or several.
pub fn resolve(sessions: &[SessionInfo], query: &str) -> Result<SessionInfo, String> {
    match resolve_session(sessions, query) {
        Resolution::Found(info) => Ok(info.clone()),
        Resolution::NotFound => Err(format!(
            "No session matches \"{query}\". Use list_sessions to see what is running."
        )),
        Resolution::Ambiguous(candidates) => {
            let names: Vec<String> = candidates
                .iter()
                .map(|s| format!("{} ({})", s.title, s.project_name))
                .collect();
            Err(format!(
                "\"{query}\" matches more than one session. Did you mean {}? Ask again with the exact title.",
                join_words(&names, "or", None)
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::format::tests::info;
    use claude_commander_protocol::session::SessionStatus;

    fn fixture() -> Vec<SessionInfo> {
        vec![
            info("Login bug", "webapp", SessionStatus::Stopped),
            info("Login page styling", "webapp", SessionStatus::Running),
            info("MCP server", "commander", SessionStatus::Running),
        ]
    }

    #[test]
    fn a_unique_name_resolves_to_its_session() {
        let found = resolve(&fixture(), "mcp server").unwrap();
        assert_eq!(found.title, "MCP server");
    }

    #[test]
    fn an_ambiguous_name_offers_the_candidates() {
        let msg = resolve(&fixture(), "login").unwrap_err();
        assert!(msg.contains("Did you mean"), "{msg}");
        assert!(msg.contains("Login bug (webapp)"), "{msg}");
        assert!(msg.contains(" or "), "{msg}");
    }

    #[test]
    fn an_unknown_name_points_at_list_sessions() {
        let msg = resolve(&fixture(), "zzzz qqqq").unwrap_err();
        assert!(msg.starts_with("No session matches \"zzzz qqqq\""), "{msg}");
        assert!(msg.contains("list_sessions"), "{msg}");
    }
}
