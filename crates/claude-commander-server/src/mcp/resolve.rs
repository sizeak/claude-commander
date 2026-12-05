//! Turning a tool's spoken session name into one session, or into the answer
//! that explains why it did not resolve.
//!
//! The matching rules — exact, id prefix, normalised, all words, fuzzy — are
//! client logic shared with the other frontends, so they live in
//! [`claude_commander_viewmodel::resolve`] and are unit-tested there. This
//! module owns only the MCP tools' wording.
//!
//! An ambiguous name is answered with a "did you mean" list rather than a
//! guess: these tools read state today, and will act on it later. A name only
//! the fuzzy tier matched does resolve, but the answer opens by saying which
//! session it was taken to mean, so a wrong guess is heard rather than relayed
//! as fact.
//!
//! The sessions searched are every server's at once (see
//! [`super::backends`]), so a remote candidate is always named with its
//! server, and same-titled candidates on different servers are told apart.

use claude_commander_protocol::api::SessionInfo;
use claude_commander_viewmodel::resolve::{Resolution, resolve_session};

use super::backends::ServerLabels;
use super::format::{display_name, join_shown};

/// A session a tool's name resolved to.
#[derive(Debug)]
pub struct Resolved {
    pub info: SessionInfo,
    /// For a guessed (fuzzy-only) match, the sentence naming the session the
    /// query was taken to mean, said before the tool's answer.
    pub note: Option<String>,
}

/// Resolve `query` against `sessions`: the one session it names, or the tool
/// answer for a name that matched none or several.
/// The query is trimmed once here, so every answer quotes the name as the
/// matcher saw it rather than with a transcription's padding.
pub fn resolve(
    sessions: &[SessionInfo],
    labels: &ServerLabels,
    query: &str,
) -> Result<Resolved, String> {
    let query = query.trim();
    let server = |s: &SessionInfo| labels.session(&s.session_id);
    match resolve_session(sessions, query) {
        Resolution::Found(info) => Ok(Resolved {
            info: info.clone(),
            note: None,
        }),
        Resolution::Guessed(info) => Ok(Resolved {
            info: info.clone(),
            note: Some(format!(
                "Taking \"{query}\" to mean {}.",
                display_name(info, false, server(info))
            )),
        }),
        Resolution::NotFound => Err(format!(
            "No session matches \"{query}\". Use list_sessions to see what is running."
        )),
        Resolution::Ambiguous { candidates, total } => {
            // Saying a shared title again would only repeat this answer, so
            // same-titled candidates are named by branch, which resolves —
            // unless the branch is shared too (one repository cloned on two
            // servers), when only the id tells them apart.
            let shares = |same: fn(&SessionInfo, &SessionInfo) -> bool| {
                candidates
                    .iter()
                    .enumerate()
                    .any(|(i, a)| candidates[..i].iter().any(|b| same(a, b)))
            };
            let named_by = |extra: fn(&SessionInfo) -> String| {
                candidates
                    .iter()
                    .map(|s| {
                        let mut parts = vec![s.project_name.clone(), extra(s)];
                        parts.extend(server(s).map(|n| format!("on {n}")));
                        format!("{} ({})", s.title, parts.join(", "))
                    })
                    .collect::<Vec<_>>()
            };
            let (names, ask) = if shares(|a, b| a.title == b.title && a.branch == b.branch) {
                let id =
                    |s: &SessionInfo| format!("id {}", &s.session_id.as_uuid().to_string()[..8]);
                (named_by(id), "the id")
            } else if shares(|a, b| a.title == b.title) {
                (named_by(|s| format!("branch {}", s.branch)), "the branch")
            } else {
                let names = candidates
                    .iter()
                    .map(|s| display_name(s, true, server(s)))
                    .collect();
                (names, "the exact title")
            };
            Err(format!(
                "\"{query}\" matches more than one session. Did you mean {}? Ask again with {ask}.",
                join_shown(&names, total, "or")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::format::tests::info;
    use claude_commander_protocol::session::SessionStatus;

    fn resolve(sessions: &[SessionInfo], query: &str) -> Result<Resolved, String> {
        super::resolve(sessions, &ServerLabels::default(), query)
    }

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
        assert_eq!(found.info.title, "MCP server");
    }

    #[test]
    fn an_ambiguous_name_offers_the_candidates() {
        let msg = resolve(&fixture(), "login").unwrap_err();
        assert!(msg.contains("Did you mean"), "{msg}");
        assert!(msg.contains("Login bug (webapp)"), "{msg}");
        assert!(msg.contains(" or "), "{msg}");
    }

    /// Candidates that share a title can't be told apart by saying the title
    /// again, so the answer names each one's branch, and the branch resolves.
    #[test]
    fn same_titled_candidates_are_told_apart_by_branch() {
        let mut a = info("Login bug", "webapp", SessionStatus::Running);
        a.branch = "login-bug".into();
        let mut b = info("Login bug", "mobile", SessionStatus::Running);
        b.branch = "login-bug-2".into();
        let sessions = vec![a, b];

        let msg = resolve(&sessions, "login bug").unwrap_err();
        assert!(
            msg.contains("Login bug (webapp, branch login-bug)"),
            "{msg}"
        );
        assert!(
            msg.contains("Login bug (mobile, branch login-bug-2)"),
            "{msg}"
        );
        assert!(msg.contains("Ask again with the branch"), "{msg}");

        let found = resolve(&sessions, "login-bug-2").unwrap();
        assert_eq!(found.info.project_name, "mobile");
    }

    /// The same title on two servers is told apart by server, and when the
    /// branch is shared too (one repository on both), by id — which resolves.
    #[test]
    fn a_cross_server_ambiguity_names_each_server() {
        let mine = info("Login bug", "webapp", SessionStatus::Running);
        let mut theirs = info("Login bug", "webapp", SessionStatus::Running);
        theirs.branch = "login-bug-2".into();
        let mut labels = ServerLabels::default();
        labels.insert_session(theirs.session_id, "buildbox");
        let sessions = vec![mine.clone(), theirs.clone()];

        let msg = super::resolve(&sessions, &labels, "login bug").unwrap_err();
        assert!(
            msg.contains("Login bug (webapp, branch login-bug) or Login bug (webapp, branch login-bug-2, on buildbox)"),
            "{msg}"
        );

        theirs.branch = mine.branch.clone();
        let sessions = vec![mine, theirs.clone()];
        let msg = super::resolve(&sessions, &labels, "login bug").unwrap_err();
        let id = theirs.session_id.as_uuid().to_string()[..8].to_string();
        assert!(
            msg.contains(&format!("Login bug (webapp, id {id}, on buildbox)")),
            "{msg}"
        );
        assert!(msg.contains("Ask again with the id"), "{msg}");
        let found = super::resolve(&sessions, &labels, &id).unwrap();
        assert_eq!(found.info.session_id, theirs.session_id);

        // Distinct titles across servers: each remote one carries its server.
        let other = info("Login page", "webapp", SessionStatus::Running);
        labels.insert_session(other.session_id, "devbox");
        let sessions = vec![sessions[0].clone(), other];
        let msg = super::resolve(&sessions, &labels, "login").unwrap_err();
        assert!(msg.contains("Login page (webapp, on devbox)"), "{msg}");
    }

    /// A guess names the server too, so a wrong one is heard.
    #[test]
    fn a_guessed_remote_session_names_its_server() {
        let theirs = info("MCP server", "commander", SessionStatus::Running);
        let mut labels = ServerLabels::default();
        labels.insert_session(theirs.session_id, "buildbox");
        let guessed = super::resolve(&[theirs], &labels, "mcp srvr").unwrap();
        assert_eq!(
            guessed.note.as_deref(),
            Some("Taking \"mcp srvr\" to mean MCP server (on buildbox).")
        );
    }

    /// Past the cap the answer still says how many more matched, so a long
    /// list is not mistaken for the whole of it.
    #[test]
    fn a_capped_ambiguity_says_how_many_more() {
        let many: Vec<SessionInfo> = (0..9)
            .map(|i| info(&format!("thing {i}"), "p", SessionStatus::Stopped))
            .collect();
        let msg = resolve(&many, "thing").unwrap_err();
        assert!(msg.contains("thing 3 (p), thing 4 (p) or 4 more?"), "{msg}");
        assert!(!msg.contains("thing 5"), "{msg}");
    }

    /// A name only the fuzzy tier matched resolves, but the answer says which
    /// session it was taken to mean; a confident match carries no such note.
    #[test]
    fn a_guessed_name_says_what_it_was_taken_to_mean() {
        let guessed = resolve(&fixture(), "mcp srvr").unwrap();
        assert_eq!(guessed.info.title, "MCP server");
        assert_eq!(
            guessed.note.as_deref(),
            Some("Taking \"mcp srvr\" to mean MCP server.")
        );
        assert!(resolve(&fixture(), "mcp server").unwrap().note.is_none());
    }

    /// A spoken name arrives padded; every answer quotes it trimmed.
    #[test]
    fn every_answer_quotes_the_name_trimmed() {
        let missing = resolve(&fixture(), "  zzzz qqqq \n").unwrap_err();
        assert!(
            missing.starts_with("No session matches \"zzzz qqqq\""),
            "{missing}"
        );
        let ambiguous = resolve(&fixture(), " login ").unwrap_err();
        assert!(ambiguous.starts_with("\"login\" matches"), "{ambiguous}");
    }

    #[test]
    fn an_unknown_name_points_at_list_sessions() {
        let msg = resolve(&fixture(), "zzzz qqqq").unwrap_err();
        assert!(msg.starts_with("No session matches \"zzzz qqqq\""), "{msg}");
        assert!(msg.contains("list_sessions"), "{msg}");
    }
}
