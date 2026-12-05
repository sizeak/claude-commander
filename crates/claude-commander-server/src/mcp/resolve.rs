//! Turning a tool's spoken session name into one session, or into the answer
//! that explains why it did not resolve.
//!
//! The matching rules — exact, id prefix, normalised, all words, fuzzy — are
//! client logic shared with the other frontends, so they live in
//! [`claude_commander_viewmodel::resolve`] and are unit-tested there. This
//! module owns only the MCP tools' wording.
//!
//! An ambiguous name is answered with a "did you mean" list rather than a
//! guess. For a question, a name only the fuzzy tier matched does resolve, but
//! the answer opens by saying which session it was taken to mean, so a wrong
//! guess is heard rather than relayed as fact. For an action (the write tools)
//! a guess is not enough: acting on the wrong session is worse than asking, so
//! [`resolve_confident`] answers a guess with "did you mean" too.

use claude_commander_protocol::api::{ProjectInfo, SessionInfo};
use claude_commander_viewmodel::resolve::{Resolution, resolve_project, resolve_session};

use super::format::{self, display_name, join_shown};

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
pub fn resolve(sessions: &[SessionInfo], query: &str) -> Result<Resolved, String> {
    let query = query.trim();
    match resolve_session(sessions, query) {
        Resolution::Found(info) => Ok(Resolved {
            info: info.clone(),
            note: None,
        }),
        Resolution::Guessed(info) => Ok(Resolved {
            info: info.clone(),
            note: Some(format!("Taking \"{query}\" to mean {}.", info.title)),
        }),
        Resolution::NotFound => Err(no_session_matches(query)),
        Resolution::Ambiguous { candidates, total } => {
            Err(ambiguous_sessions(query, &candidates, total))
        }
    }
}

/// [`resolve`] for a tool that acts on the session: only a confident match
/// resolves, and a guess is answered with "did you mean", never acted on.
pub fn resolve_confident(sessions: &[SessionInfo], query: &str) -> Result<SessionInfo, String> {
    let query = query.trim();
    match resolve_session(sessions, query) {
        Resolution::Found(info) => Ok(info.clone()),
        Resolution::Guessed(info) => Err(not_sure(query, &info.title, "title")),
        Resolution::NotFound => Err(no_session_matches(query)),
        Resolution::Ambiguous { candidates, total } => {
            Err(ambiguous_sessions(query, &candidates, total))
        }
    }
}

/// The project `query` confidently names, or the answer explaining why it
/// names none — a guess included, since a project is only named to act in it.
pub fn resolve_project_confident(
    projects: &[ProjectInfo],
    query: &str,
) -> Result<ProjectInfo, String> {
    let query = query.trim();
    match resolve_project(projects, query) {
        Resolution::Found(p) => Ok(p.clone()),
        Resolution::Guessed(p) => Err(not_sure(query, &p.name, "name")),
        Resolution::NotFound => {
            let names: Vec<String> = projects.iter().map(|p| p.name.clone()).collect();
            Err(no_project_matches(query, &names))
        }
        Resolution::Ambiguous { candidates, total } => {
            let names: Vec<String> = candidates.iter().map(|p| p.name.clone()).collect();
            Err(format!(
                "\"{query}\" matches more than one project. Did you mean {}? Ask again with the exact name.",
                join_shown(&names, total, "or")
            ))
        }
    }
}

/// The answer when a project name matches no project: the projects there
/// are, or that there are none.
pub fn no_project_matches(query: &str, projects: &[String]) -> String {
    if projects.is_empty() {
        return format!("No project matches \"{query}\". There are no projects.");
    }
    format!(
        "No project matches \"{query}\". Projects: {}.",
        format::join_words(projects, "and", Some(format::MAX_LIST))
    )
}

fn no_session_matches(query: &str) -> String {
    format!("No session matches \"{query}\". Use list_sessions to see what is running.")
}

/// A guess offered back rather than acted on.
fn not_sure(query: &str, name: &str, exact: &str) -> String {
    format!(
        "\"{query}\" is not an exact match. Did you mean {name}? Ask again with the exact {exact}."
    )
}

fn ambiguous_sessions(query: &str, candidates: &[&SessionInfo], total: usize) -> String {
    // Saying a shared title again would only repeat this answer, so
    // same-titled candidates are named by branch, which resolves.
    let shared_title = candidates
        .iter()
        .enumerate()
        .any(|(i, a)| candidates[..i].iter().any(|b| b.title == a.title));
    let (names, ask): (Vec<String>, _) = if shared_title {
        let names = candidates
            .iter()
            .map(|s| format!("{} ({}, branch {})", s.title, s.project_name, s.branch))
            .collect();
        (names, "the branch")
    } else {
        let names = candidates.iter().map(|s| display_name(s, true)).collect();
        (names, "the exact title")
    };
    format!(
        "\"{query}\" matches more than one session. Did you mean {}? Ask again with {ask}.",
        join_shown(&names, total, "or")
    )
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

    /// For an action, a guess is offered back, never taken; a confident match
    /// (here, an all-words one) still resolves, and ambiguity still asks.
    #[test]
    fn an_action_asks_about_a_guess_instead_of_taking_it() {
        let msg = resolve_confident(&fixture(), "mcp srvr").unwrap_err();
        assert_eq!(
            msg,
            "\"mcp srvr\" is not an exact match. Did you mean MCP server? \
             Ask again with the exact title."
        );
        assert_eq!(
            resolve_confident(&fixture(), "mcp").unwrap().title,
            "MCP server"
        );
        assert!(
            resolve_confident(&fixture(), "login")
                .unwrap_err()
                .contains("Did you mean")
        );
        assert!(
            resolve_confident(&fixture(), "zzzz qqqq")
                .unwrap_err()
                .starts_with("No session matches")
        );
    }

    fn project(name: &str) -> ProjectInfo {
        serde_json::from_value(serde_json::json!({
            "id": claude_commander_protocol::session::ProjectId::new(),
            "name": name,
            "repo_path": format!("/r/{name}"),
            "main_branch": "main",
            "session_ids": [],
        }))
        .unwrap()
    }

    #[test]
    fn a_project_resolves_only_when_named_confidently() {
        let projects = [
            project("webapp"),
            project("web tools"),
            project("commander"),
        ];
        assert_eq!(
            resolve_project_confident(&projects, " Commander ")
                .unwrap()
                .name,
            "commander"
        );
        assert_eq!(
            resolve_project_confident(&projects, "web").unwrap_err(),
            "\"web\" matches more than one project. Did you mean webapp or web tools? \
             Ask again with the exact name."
        );
        assert_eq!(
            resolve_project_confident(&projects, "comandr").unwrap_err(),
            "\"comandr\" is not an exact match. Did you mean commander? \
             Ask again with the exact name."
        );
        assert_eq!(
            resolve_project_confident(&projects, "zzzz").unwrap_err(),
            "No project matches \"zzzz\". Projects: webapp, web tools and commander."
        );
        assert_eq!(
            resolve_project_confident(&[], "zzzz").unwrap_err(),
            "No project matches \"zzzz\". There are no projects."
        );
    }

    #[test]
    fn an_unknown_name_points_at_list_sessions() {
        let msg = resolve(&fixture(), "zzzz qqqq").unwrap_err();
        assert!(msg.starts_with("No session matches \"zzzz qqqq\""), "{msg}");
        assert!(msg.contains("list_sessions"), "{msg}");
    }
}
