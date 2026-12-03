//! Turning a spoken session name into one session.
//!
//! An MCP client — especially a voice one — names sessions loosely: "the login
//! fix", "mcp server", a branch name read aloud. Resolution therefore runs in
//! tiers, strictest first, and stops at the first tier that matches anything:
//!
//! 1. **Exact** title (case-insensitive, Unicode-aware) or full id — the rule
//!    core's `session::lookup::find_session_exact` applies.
//! 2. **Id prefix** — any prefix of the full id, only for a query that looks
//!    like an id (see [`looks_like_id`]), so a word never prefix-matches one.
//!
//! Every tier runs here over one `list_sessions` snapshot rather than through
//! core's lookups, because core's answer an id prefix with the first match in
//! `HashMap` order and report an ambiguous title only as a count; a tier here
//! has to know *every* match to say "did you mean".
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

/// Whether `query` should be tried as an id prefix: 4+ hex digits (dashes
/// allowed), and either a decimal digit among them or the 8+ characters of a
/// copied display id. The digit rule keeps hex-letter words ("cafe", "added",
/// "decade") on the name tiers.
fn looks_like_id(query: &str) -> bool {
    query.len() >= 4
        && query.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
        && (query.len() >= 8 || query.chars().any(|c| c.is_ascii_digit()))
}

/// Tiers 1–2: exact title or full id, then id prefix.
fn resolve_exact(sessions: &[SessionInfo], query: &str) -> Option<Resolution> {
    let lower = query.to_lowercase();
    let exact: Vec<SessionInfo> = sessions
        .iter()
        .filter(|s| s.title.to_lowercase() == lower || s.session_id.as_uuid().to_string() == lower)
        .cloned()
        .collect();
    if let Some(r) = Resolution::from_matches(exact) {
        return Some(r);
    }
    if !looks_like_id(query) {
        return None;
    }
    let by_prefix: Vec<SessionInfo> = sessions
        .iter()
        .filter(|s| s.session_id.as_uuid().to_string().starts_with(&lower))
        .cloned()
        .collect();
    Resolution::from_matches(by_prefix)
}

/// Every tier over an already-fetched session list. Pure, so the matching
/// rules are unit-tested without a service.
pub fn resolve_in(sessions: &[SessionInfo], query: &str) -> Resolution {
    let query = query.trim();
    if query.is_empty() {
        return Resolution::NotFound;
    }
    resolve_exact(sessions, query).unwrap_or_else(|| resolve_loose(sessions, query))
}

/// Tiers 3–5 over an already-fetched session list. Pure, so the matching
/// rules are unit-tested without a service.
fn resolve_loose(sessions: &[SessionInfo], query: &str) -> Resolution {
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
    let sessions = service.list_sessions(true).await?;
    Ok(resolve_in(&sessions, query))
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
    use claude_commander_protocol::session::{SessionId, SessionStatus};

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
        assert!(looks_like_id("abcdef12"));
        assert!(!looks_like_id("abc"));
        assert!(!looks_like_id("fix login"));
    }

    fn with_id(title: &str, id: &str) -> SessionInfo {
        let mut s = info(title, "p", SessionStatus::Running);
        s.session_id = SessionId::from_uuid(uuid::Uuid::parse_str(id).unwrap());
        s
    }

    /// Two sessions whose ids share the queried prefix are ambiguous; the
    /// answer must not be whichever one a HashMap happened to yield first.
    #[test]
    fn a_shared_id_prefix_is_ambiguous() {
        let sessions = [
            with_id("One", "3fa91111-0000-4000-8000-000000000000"),
            with_id("Two", "3fa92222-0000-4000-8000-000000000000"),
            with_id("Three", "77770000-0000-4000-8000-000000000000"),
        ];
        let r = resolve_in(&sessions, "3fa9");
        let mut t = titles(&r);
        t.sort();
        assert_eq!(t, ["One", "Two"], "{r:?}");
        assert_eq!(titles(&resolve_in(&sessions, "3fa92")), ["Two"]);
        assert_eq!(titles(&resolve_in(&sessions, "3FA92")), ["Two"]);
    }

    /// A prefix longer than the 8-char display id still matches the full id.
    #[test]
    fn a_long_id_prefix_matches() {
        let sessions = [
            with_id("One", "3fa91111-0000-4000-8000-000000000000"),
            with_id("Two", "3fa91111-1111-4000-8000-000000000000"),
        ];
        assert_eq!(titles(&resolve_in(&sessions, "3fa91111-1")), ["Two"]);
        assert_eq!(
            titles(&resolve_in(
                &sessions,
                "3fa91111-0000-4000-8000-000000000000"
            )),
            ["One"]
        );
    }

    /// An English word made of hex letters ("cafe", "added", "decade") is a
    /// name, not an id prefix, even when some id happens to start with it.
    #[test]
    fn a_hex_word_is_a_name_not_an_id() {
        let sessions = [
            with_id("Unrelated", "cafe0000-0000-4000-8000-000000000000"),
            with_id("Cafe menu", "11110000-0000-4000-8000-000000000000"),
        ];
        assert_eq!(titles(&resolve_in(&sessions, "cafe")), ["Cafe menu"]);
        assert!(!looks_like_id("cafe"));
        assert!(!looks_like_id("decade"));
        assert!(!looks_like_id("added"));
    }

    /// Titles equal under Unicode case folding are ambiguous, as core's exact
    /// lookup says — not quietly narrowed to the ASCII-case-equal one.
    #[test]
    fn unicode_case_equal_titles_are_ambiguous() {
        let sessions = [
            info("Über fix", "p", SessionStatus::Running),
            info("über fix", "q", SessionStatus::Running),
        ];
        let r = resolve_in(&sessions, "ÜBER FIX");
        assert!(matches!(r, Resolution::Ambiguous(_)), "{r:?}");
        assert_eq!(titles(&r).len(), 2);
    }

    #[test]
    fn an_exact_title_beats_looser_tiers() {
        let sessions = [
            info("Login", "p", SessionStatus::Running),
            info("Login page", "p", SessionStatus::Running),
        ];
        assert_eq!(titles(&resolve_in(&sessions, "login")), ["Login"]);
    }
}
