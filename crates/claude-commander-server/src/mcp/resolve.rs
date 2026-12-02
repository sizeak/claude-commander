//! Turning a spoken session name into one session.
//!
//! An MCP client — especially a voice one — names sessions loosely: "the login
//! fix", "mcp server", a branch name read aloud. Resolution therefore runs in
//! tiers, strictest first, and stops at the first tier that matches anything:
//!
//! 1. **Exact** title (case-insensitive) or full id — core's
//!    `session::lookup::find_session_exact`, via `CommanderService`.
//! 2. **Id prefix** — core's `find_session`, only for a query that looks like an
//!    id (4+ hex characters), so a short word never prefix-matches an id.
//! 3. **Normalised equality** — title or branch equal once case and
//!    punctuation are ignored ("mcp-server" ≡ "MCP server").
//! 4. **All words** — every word of the query appears in the title or branch.
//! 5. **Fuzzy** — the subsequence scorer the TUI palette and the Flutter client
//!    use (`claude_commander_viewmodel::query`), best first.
//!
//! A tier that matches more than one session is *ambiguous*, which the tools
//! answer with a "did you mean" list rather than guessing: these tools read
//! state today, and will act on it later.

use claude_commander_core::api::CommanderService;
use claude_commander_core::session::SessionLookup;
use claude_commander_protocol::api::SessionInfo;
use claude_commander_viewmodel::query::fuzzy_score;

/// How many candidates an ambiguous answer offers.
pub const MAX_CANDIDATES: usize = 5;

/// The outcome of resolving a name.
#[derive(Debug)]
pub enum Resolution {
    Found(Box<SessionInfo>),
    /// Several sessions match equally well; best first, capped.
    Ambiguous(Vec<SessionInfo>),
    NotFound,
}

impl Resolution {
    fn from_matches(mut matches: Vec<SessionInfo>) -> Option<Self> {
        match matches.len() {
            0 => None,
            1 => Some(Self::Found(Box::new(matches.remove(0)))),
            _ => {
                matches.truncate(MAX_CANDIDATES);
                Some(Self::Ambiguous(matches))
            }
        }
    }
}

/// Lowercase, with every run of non-alphanumerics collapsed to one space.
fn normalise(s: &str) -> String {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn looks_like_id(query: &str) -> bool {
    query.len() >= 4 && query.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// Tiers 3–5 over an already-fetched session list. Pure, so the matching
/// rules are unit-tested without a service.
pub fn resolve_loose(sessions: &[SessionInfo], query: &str) -> Resolution {
    let q = normalise(query);
    if q.is_empty() {
        return Resolution::NotFound;
    }
    let fields = |s: &SessionInfo| [normalise(&s.title), normalise(&s.branch)];

    let equal: Vec<SessionInfo> = sessions
        .iter()
        .filter(|s| fields(s).contains(&q))
        .cloned()
        .collect();
    if let Some(r) = Resolution::from_matches(equal) {
        return r;
    }

    let words: Vec<&str> = q.split(' ').collect();
    let all_words: Vec<SessionInfo> = sessions
        .iter()
        .filter(|s| {
            let hay = fields(s).join(" ");
            words.iter().all(|w| hay.contains(w))
        })
        .cloned()
        .collect();
    if let Some(r) = Resolution::from_matches(all_words) {
        return r;
    }

    let mut scored: Vec<(i64, &SessionInfo)> = sessions
        .iter()
        .filter_map(|s| {
            fields(s)
                .iter()
                .filter_map(|f| fuzzy_score(f, &q))
                .max()
                .map(|score| (score, s))
        })
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    Resolution::from_matches(scored.into_iter().map(|(_, s)| s.clone()).collect())
        .unwrap_or(Resolution::NotFound)
}

/// Resolve `query` against the service's sessions, all tiers.
pub async fn resolve(
    service: &CommanderService,
    query: &str,
) -> claude_commander_core::Result<Resolution> {
    let query = query.trim();
    let sessions = service.list_sessions(true).await?;
    match service.find_session_exact(query).await? {
        SessionLookup::Found(info) => return Ok(Resolution::Found(Box::new(info))),
        SessionLookup::Ambiguous(_) => {
            // Core only reports the count; the candidates are the sessions
            // sharing the title.
            let same: Vec<SessionInfo> = sessions
                .into_iter()
                .filter(|s| s.title.eq_ignore_ascii_case(query))
                .collect();
            return Ok(Resolution::from_matches(same).unwrap_or(Resolution::NotFound));
        }
        SessionLookup::NotFound => {}
    }
    if looks_like_id(query)
        && let Some(info) = service.find_session(query).await?
    {
        return Ok(Resolution::Found(Box::new(info)));
    }
    Ok(resolve_loose(&sessions, query))
}

/// The tool answer for a name that did not resolve to exactly one session, or
/// `None` when it did.
pub fn unresolved_message(query: &str, resolution: &Resolution) -> Option<String> {
    match resolution {
        Resolution::Found(_) => None,
        Resolution::NotFound => Some(format!(
            "No session matches \"{query}\". Use list_sessions to see what is running."
        )),
        Resolution::Ambiguous(candidates) => {
            let names: Vec<String> = candidates
                .iter()
                .map(|s| format!("{} ({})", s.title, s.project_name))
                .collect();
            Some(format!(
                "\"{query}\" matches more than one session. Did you mean {}? Ask again with the exact title.",
                join_or(&names)
            ))
        }
    }
}

fn join_or(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} or {last}", init.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::format::tests::info;
    use claude_commander_protocol::session::SessionStatus;

    fn titles(r: &Resolution) -> Vec<String> {
        match r {
            Resolution::Found(s) => vec![s.title.clone()],
            Resolution::Ambiguous(v) => v.iter().map(|s| s.title.clone()).collect(),
            Resolution::NotFound => vec![],
        }
    }

    fn fixture() -> Vec<SessionInfo> {
        let mut a = info("MCP server", "commander", SessionStatus::Running);
        a.branch = "mcp".into();
        let mut b = info(
            "Fix web terminal resize",
            "commander",
            SessionStatus::Running,
        );
        b.branch = "fix-web-terminal-manual-window-resize".into();
        let mut c = info("Login bug", "webapp", SessionStatus::Stopped);
        c.branch = "login-bug".into();
        let mut d = info("Login page styling", "webapp", SessionStatus::Running);
        d.branch = "login-styling".into();
        vec![a, b, c, d]
    }

    #[test]
    fn punctuation_and_case_are_ignored_for_equality() {
        let r = resolve_loose(&fixture(), "mcp-server");
        assert!(matches!(r, Resolution::Found(_)), "{r:?}");
        assert_eq!(titles(&r), ["MCP server"]);
        // A branch name read aloud.
        assert_eq!(
            titles(&resolve_loose(&fixture(), "login bug")),
            ["Login bug"]
        );
    }

    #[test]
    fn every_word_must_appear() {
        let r = resolve_loose(&fixture(), "web terminal");
        assert!(matches!(r, Resolution::Found(_)), "{r:?}");
        assert_eq!(titles(&r), ["Fix web terminal resize"]);
    }

    #[test]
    fn a_word_shared_by_several_sessions_is_ambiguous() {
        let r = resolve_loose(&fixture(), "login");
        assert!(matches!(r, Resolution::Ambiguous(_)), "{r:?}");
        let mut t = titles(&r);
        t.sort();
        assert_eq!(t, ["Login bug", "Login page styling"]);
        let msg = unresolved_message("login", &r).unwrap();
        assert!(msg.contains("Did you mean"), "{msg}");
        assert!(msg.contains(" or "), "{msg}");
    }

    #[test]
    fn fuzzy_matching_catches_a_loose_name() {
        // Not a word match ("termnl" is a subsequence of "terminal").
        let r = resolve_loose(&fixture(), "termnl resize");
        assert_eq!(titles(&r), ["Fix web terminal resize"], "{r:?}");
    }

    #[test]
    fn nothing_matching_is_not_found() {
        let r = resolve_loose(&fixture(), "zzzz qqqq");
        assert!(matches!(r, Resolution::NotFound), "{r:?}");
        let msg = unresolved_message("zzzz qqqq", &r).unwrap();
        assert!(msg.contains("No session matches"), "{msg}");
        assert!(matches!(
            resolve_loose(&fixture(), "  --  "),
            Resolution::NotFound
        ));
    }

    #[test]
    fn ambiguity_is_capped() {
        let many: Vec<SessionInfo> = (0..9)
            .map(|i| info(&format!("thing {i}"), "p", SessionStatus::Running))
            .collect();
        match resolve_loose(&many, "thing") {
            Resolution::Ambiguous(v) => assert_eq!(v.len(), MAX_CANDIDATES),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_hex_queries_look_like_ids() {
        assert!(looks_like_id("3fa9c1"));
        assert!(looks_like_id("3fa9c1d2-aaaa"));
        assert!(!looks_like_id("abc"));
        assert!(!looks_like_id("fix login"));
    }
}
