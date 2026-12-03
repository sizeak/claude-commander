//! Turning service data into short, spoken-friendly text.
//!
//! The primary MCP client is a voice assistant, so every tool answers in a few
//! plain sentences: session *titles* rather than ids, counts before lists, and
//! hard caps on anything that could run long. Each function here is pure (data
//! in, text out) so the wording and the caps are unit-tested without a server.
//! The structured JSON that rides alongside carries the ids a model needs for a
//! follow-up call.

use std::collections::BTreeMap;

use claude_commander_protocol::api::{ProjectInfo, SessionInfo};
use claude_commander_protocol::pr::{PrState, ReviewDecision};
use claude_commander_protocol::session::{AgentState, SessionId, SessionStatus};
use serde_json::{Value, json};

/// How many names a group in a summary lists before "and N more".
pub const MAX_NAMES: usize = 5;
/// How many sessions `list_sessions` lists before "and N more".
pub const MAX_LIST: usize = 50;
/// Default and maximum pane lines `read_session_output` returns.
pub const DEFAULT_OUTPUT_LINES: usize = 20;
pub const MAX_OUTPUT_LINES: usize = 200;
/// Caps on `get_session_diff(full = true)`.
pub const MAX_DIFF_LINES: usize = 400;
pub const MAX_DIFF_BYTES: usize = 40_000;

/// What a session is doing, from the operator's point of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    /// The agent is waiting on the operator (a permission prompt, a question).
    NeedsInput,
    /// The agent (or a git operation on its worktree) is busy.
    Working,
    /// Running and at its prompt, or running with an undetectable state.
    Idle,
    /// A cascade merge stopped on a conflict in this session.
    Conflict,
    /// Not running.
    Stopped,
}

impl Activity {
    fn label(self) -> &'static str {
        match self {
            Self::NeedsInput => "needs input",
            Self::Working => "working",
            Self::Idle => "idle",
            Self::Conflict => "stopped on a merge conflict",
            Self::Stopped => "stopped",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::NeedsInput => "needs_input",
            Self::Working => "working",
            Self::Idle => "idle",
            Self::Conflict => "conflict",
            Self::Stopped => "stopped",
        }
    }
}

/// Classify a session from its lifecycle status and detected agent state.
pub fn classify(info: &SessionInfo, agent: Option<AgentState>) -> Activity {
    match info.status {
        SessionStatus::Stopped => Activity::Stopped,
        SessionStatus::CascadePaused => Activity::Conflict,
        SessionStatus::Creating | SessionStatus::Merging | SessionStatus::Pushing => {
            Activity::Working
        }
        SessionStatus::Running => match agent {
            Some(AgentState::WaitingForInput) => Activity::NeedsInput,
            Some(AgentState::Working) => Activity::Working,
            Some(AgentState::Idle | AgentState::Unknown) | None => Activity::Idle,
        },
    }
}

/// Whether more than one project is represented, which is when a name needs its
/// project alongside it to be unambiguous.
fn spans_projects(sessions: &[&SessionInfo]) -> bool {
    sessions
        .windows(2)
        .any(|w| w[0].project_id != w[1].project_id)
}

fn display_name(info: &SessionInfo, with_project: bool) -> String {
    if with_project {
        format!("{} ({})", info.title, info.project_name)
    } else {
        info.title.clone()
    }
}

/// Join names as speech: "A", "A and B", "A, B and C", then "and N more" past
/// `cap`.
pub fn join_capped(names: &[String], cap: usize) -> String {
    let shown = &names[..names.len().min(cap)];
    let rest = names.len() - shown.len();
    let mut parts: Vec<String> = shown.to_vec();
    if rest > 0 {
        parts.push(format!("{rest} more"));
    }
    match parts.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A one-phrase PR description: "PR #12 open, approved, draft".
fn pr_phrase(info: &SessionInfo) -> Option<String> {
    let number = info.pr_number?;
    let state = match info.pr_state {
        PrState::Open => "open",
        PrState::Closed => "closed",
        PrState::Merged => "merged",
    };
    let mut parts = vec![format!("PR #{number} {state}")];
    if let Some(decision) = info.review_decision {
        parts.push(review_phrase(decision).to_string());
    }
    if info.pr_draft {
        parts.push("draft".to_string());
    }
    Some(parts.join(", "))
}

fn review_phrase(decision: ReviewDecision) -> &'static str {
    match decision {
        ReviewDecision::Approved => "approved",
        ReviewDecision::ChangesRequested => "changes requested",
        ReviewDecision::ReviewRequired => "review required",
    }
}

fn session_json(info: &SessionInfo, activity: Activity) -> Value {
    json!({
        "id": info.session_id,
        "title": info.title,
        "project": info.project_name,
        "branch": info.branch,
        "activity": activity.key(),
        "pr_number": info.pr_number,
        "unread": info.unread,
    })
}

/// Newest first: the session the operator started most recently is the one
/// they are most likely asking about.
fn newest_first(sessions: &[SessionInfo]) -> Vec<&SessionInfo> {
    let mut sorted: Vec<&SessionInfo> = sessions.iter().collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.created_at));
    sorted
}

/// The `overview` answer: counts, then who needs the operator, then what is
/// busy, idle or stuck, then open PRs. Stopped sessions are only counted.
pub fn overview(
    sessions: &[SessionInfo],
    states: &BTreeMap<SessionId, AgentState>,
) -> (String, Value) {
    if sessions.is_empty() {
        return ("There are no sessions.".to_string(), json!({ "total": 0 }));
    }
    let sorted = newest_first(sessions);
    let with_project = spans_projects(&sorted);
    let classified: Vec<(&SessionInfo, Activity)> = sorted
        .iter()
        .map(|s| (*s, classify(s, states.get(&s.session_id).copied())))
        .collect();
    let group = |a: Activity| -> Vec<&SessionInfo> {
        classified
            .iter()
            .filter(|(_, c)| *c == a)
            .map(|(s, _)| *s)
            .collect()
    };

    let order = [
        Activity::NeedsInput,
        Activity::Working,
        Activity::Idle,
        Activity::Conflict,
        Activity::Stopped,
    ];
    let counts: Vec<(Activity, usize)> = order.iter().map(|a| (*a, group(*a).len())).collect();
    let count_phrase = counts
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(a, n)| match a {
            Activity::NeedsInput => format!("{n} need{} input", if *n == 1 { "s" } else { "" }),
            Activity::Conflict => format!("{n} on a merge conflict"),
            other => format!("{n} {}", other.label()),
        })
        .collect::<Vec<_>>();

    let mut lines = vec![format!(
        "{}: {}.",
        plural(sessions.len(), "session", "sessions"),
        join_capped(&count_phrase, usize::MAX)
    )];
    for (activity, heading) in [
        (Activity::NeedsInput, "Needs input"),
        (Activity::Working, "Working"),
        (Activity::Idle, "Idle"),
        (Activity::Conflict, "Merge conflict"),
    ] {
        let names: Vec<String> = group(activity)
            .iter()
            .map(|s| display_name(s, with_project))
            .collect();
        if !names.is_empty() {
            lines.push(format!("{heading}: {}.", join_capped(&names, MAX_NAMES)));
        }
    }

    let open_prs: Vec<&SessionInfo> = sorted
        .iter()
        .copied()
        .filter(|s| s.pr_number.is_some() && s.pr_state == PrState::Open)
        .collect();
    if !open_prs.is_empty() {
        let prs: Vec<String> = open_prs
            .iter()
            .map(|s| {
                let mut phrase = format!("#{} {}", s.pr_number.unwrap_or_default(), s.title);
                let mut extras = Vec::new();
                if let Some(d) = s.review_decision {
                    extras.push(review_phrase(d));
                }
                if s.pr_draft {
                    extras.push("draft");
                }
                if !extras.is_empty() {
                    phrase.push_str(&format!(" ({})", extras.join(", ")));
                }
                phrase
            })
            .collect();
        lines.push(format!("Open PRs: {}.", join_capped(&prs, MAX_NAMES)));
    }

    let mut structured = serde_json::Map::new();
    structured.insert("total".into(), json!(sessions.len()));
    for (activity, n) in &counts {
        structured.insert(format!("{}_count", activity.key()), json!(n));
    }
    for activity in [
        Activity::NeedsInput,
        Activity::Working,
        Activity::Idle,
        Activity::Conflict,
    ] {
        let list: Vec<Value> = group(activity)
            .iter()
            .map(|s| session_json(s, activity))
            .collect();
        structured.insert(activity.key().into(), Value::Array(list));
    }
    structured.insert(
        "open_prs".into(),
        Value::Array(
            open_prs
                .iter()
                .map(|s| json!({ "id": s.session_id, "title": s.title, "pr_number": s.pr_number }))
                .collect(),
        ),
    );
    (lines.join("\n"), Value::Object(structured))
}

/// The `list_sessions` answer: one line per session, newest first.
pub fn session_list(
    sessions: &[SessionInfo],
    states: &BTreeMap<SessionId, AgentState>,
) -> (String, Value) {
    if sessions.is_empty() {
        return ("No sessions.".to_string(), json!({ "sessions": [] }));
    }
    let sorted = newest_first(sessions);
    let with_project = spans_projects(&sorted);
    let mut lines = vec![format!("{}:", plural(sorted.len(), "session", "sessions"))];
    let mut items = Vec::new();
    for s in sorted.iter().take(MAX_LIST) {
        let activity = classify(s, states.get(&s.session_id).copied());
        let mut parts = vec![display_name(s, with_project), activity.label().to_string()];
        if let Some(pr) = pr_phrase(s) {
            parts.push(pr);
        }
        if s.unread {
            parts.push("unread".to_string());
        }
        lines.push(format!("- {}", parts.join(" · ")));
        items.push(session_json(s, activity));
    }
    if sorted.len() > MAX_LIST {
        lines.push(format!("…and {} more.", sorted.len() - MAX_LIST));
    }
    (lines.join("\n"), json!({ "sessions": items }))
}

/// The `get_session` answer.
pub fn session_detail(
    info: &SessionInfo,
    agent: AgentState,
    diff_stat: Option<&str>,
) -> (String, Value) {
    let activity = classify(info, Some(agent));
    let mut lines = vec![
        format!("{} ({})", info.title, info.project_name),
        format!("Status: {}.", activity.label()),
        format!("Branch: {}.", info.branch),
        format!("Program: {}.", info.program),
    ];
    match pr_phrase(info) {
        Some(pr) => lines.push(format!("{pr}.")),
        None => lines.push("No PR yet.".to_string()),
    }
    match diff_stat.map(str::trim).filter(|d| !d.is_empty()) {
        Some(stat) => lines.push(format!("Changes: {stat}.")),
        None => lines.push("No changes yet.".to_string()),
    }
    if info.unread {
        lines.push("It has unread output.".to_string());
    }
    let mut value = session_json(info, activity);
    if let Value::Object(map) = &mut value {
        map.insert("diff_stat".into(), json!(diff_stat));
        map.insert("pr_url".into(), json!(info.pr_url));
        map.insert("program".into(), json!(info.program));
    }
    (lines.join("\n"), value)
}

/// The last `lines` non-blank-trailing lines of an already ANSI-stripped pane.
///
/// Trailing blank lines are dropped first — a pane is mostly empty rows below
/// the prompt, and "the last 20 lines" should mean the last 20 that say
/// something.
pub fn pane_tail(pane: &str, lines: usize) -> String {
    let all: Vec<&str> = pane.lines().map(str::trim_end).collect();
    let end = all.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
    let start = end.saturating_sub(lines);
    all[start..end].join("\n")
}

/// Clamp a requested line count into `1..=MAX_OUTPUT_LINES`, defaulting when
/// absent.
pub fn output_lines(requested: Option<u32>) -> usize {
    requested
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_OUTPUT_LINES)
        .clamp(1, MAX_OUTPUT_LINES)
}

/// Cap a full diff at [`MAX_DIFF_LINES`] lines / [`MAX_DIFF_BYTES`] bytes,
/// noting the truncation so the model knows the diff is partial.
pub fn cap_diff(diff: &str) -> String {
    let total = diff.lines().count();
    let mut out = String::new();
    let mut shown = 0;
    for line in diff.lines() {
        if shown == MAX_DIFF_LINES || out.len() + line.len() + 1 > MAX_DIFF_BYTES {
            if shown == 0 {
                // The first line alone is over the cap: show what fits of it
                // rather than an answer with no diff in it at all.
                out.push_str(prefix_within(line, MAX_DIFF_BYTES - 1));
                out.push('\n');
                out.push_str(&format!(
                    "[diff truncated: showing part of the first of {total} lines]\n"
                ));
                return out;
            }
            break;
        }
        out.push_str(line);
        out.push('\n');
        shown += 1;
    }
    if shown < total {
        out.push_str(&format!(
            "[diff truncated: showing the first {shown} of {total} lines]\n"
        ));
    }
    out
}

/// The longest prefix of `s` that is at most `max` bytes and ends on a char
/// boundary.
fn prefix_within(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let end = (0..=max)
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0);
    &s[..end]
}

/// The `list_projects` answer.
pub fn project_list(projects: &[ProjectInfo]) -> (String, Value) {
    if projects.is_empty() {
        return (
            "There are no projects.".to_string(),
            json!({ "projects": [] }),
        );
    }
    let names: Vec<String> = projects
        .iter()
        .map(|p| {
            let n = p.session_ids.len();
            if n == 0 {
                format!("{} (no sessions)", p.name)
            } else {
                format!("{} ({})", p.name, plural(n, "session", "sessions"))
            }
        })
        .collect();
    let text = format!(
        "{}: {}.",
        plural(projects.len(), "project", "projects"),
        join_capped(&names, usize::MAX)
    );
    let items: Vec<Value> = projects
        .iter()
        .map(|p| json!({ "id": p.id, "name": p.name, "sessions": p.session_ids.len() }))
        .collect();
    (text, json!({ "projects": items }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use claude_commander_protocol::session::ProjectId;

    /// A wire `SessionInfo` built from JSON, so the fixture tracks the shape.
    pub(crate) fn info(title: &str, project: &str, status: SessionStatus) -> SessionInfo {
        info_in(title, project, ProjectId::new(), status)
    }

    pub(crate) fn info_in(
        title: &str,
        project: &str,
        project_id: ProjectId,
        status: SessionStatus,
    ) -> SessionInfo {
        let id = SessionId::new();
        serde_json::from_value(json!({
            "id": id.to_string(),
            "session_id": id,
            "title": title,
            "branch": title.to_lowercase().replace(' ', "-"),
            "status": status,
            "program": "claude",
            "project_id": project_id,
            "project_name": project,
            "pr_number": null,
            "pr_url": null,
            "pr_state": "open",
            "pr_draft": false,
            "pr_labels": [],
            "review_decision": null,
            "pr_reviewers": [],
            "created_at": Utc::now(),
        }))
        .unwrap()
    }

    fn states(pairs: &[(&SessionInfo, AgentState)]) -> BTreeMap<SessionId, AgentState> {
        pairs.iter().map(|(s, a)| (s.session_id, *a)).collect()
    }

    #[test]
    fn classify_maps_status_and_agent_state() {
        let running = info("a", "p", SessionStatus::Running);
        assert_eq!(
            classify(&running, Some(AgentState::WaitingForInput)),
            Activity::NeedsInput
        );
        assert_eq!(
            classify(&running, Some(AgentState::Working)),
            Activity::Working
        );
        assert_eq!(classify(&running, Some(AgentState::Idle)), Activity::Idle);
        assert_eq!(classify(&running, None), Activity::Idle);
        let stopped = info("b", "p", SessionStatus::Stopped);
        // A stale agent state never outranks the lifecycle status.
        assert_eq!(
            classify(&stopped, Some(AgentState::WaitingForInput)),
            Activity::Stopped
        );
        let paused = info("c", "p", SessionStatus::CascadePaused);
        assert_eq!(classify(&paused, None), Activity::Conflict);
        let creating = info("d", "p", SessionStatus::Creating);
        assert_eq!(classify(&creating, None), Activity::Working);
    }

    #[test]
    fn join_capped_reads_as_speech() {
        let names = |n: usize| (1..=n).map(|i| format!("s{i}")).collect::<Vec<_>>();
        assert_eq!(join_capped(&names(1), 5), "s1");
        assert_eq!(join_capped(&names(2), 5), "s1 and s2");
        assert_eq!(join_capped(&names(3), 5), "s1, s2 and s3");
        assert_eq!(join_capped(&names(7), 5), "s1, s2, s3, s4, s5 and 2 more");
    }

    #[test]
    fn overview_leads_with_counts_and_names_who_needs_input() {
        let pid = ProjectId::new();
        let waiting = info_in("Fix login", "web", pid, SessionStatus::Running);
        let busy = info_in("Add MCP", "web", pid, SessionStatus::Running);
        let idle = info_in("Docs", "web", pid, SessionStatus::Running);
        let stopped = info_in("Old thing", "web", pid, SessionStatus::Stopped);
        let st = states(&[
            (&waiting, AgentState::WaitingForInput),
            (&busy, AgentState::Working),
            (&idle, AgentState::Idle),
        ]);
        let (text, json) = overview(&[waiting, busy, idle, stopped], &st);

        assert!(
            text.starts_with("4 sessions: 1 needs input, 1 working, 1 idle and 1 stopped."),
            "{text}"
        );
        assert!(text.contains("Needs input: Fix login."), "{text}");
        assert!(text.contains("Working: Add MCP."), "{text}");
        assert!(text.contains("Idle: Docs."), "{text}");
        // Stopped sessions are counted, never listed.
        assert!(!text.contains("Old thing"), "{text}");
        // One project: names need no qualifier.
        assert!(!text.contains("(web)"), "{text}");
        // Ids are for the model, not the listener.
        assert!(!text.contains(&json["needs_input"][0]["id"].as_str().unwrap()[..8]));
        assert_eq!(json["needs_input_count"], 1);
        assert_eq!(json["stopped_count"], 1);
    }

    #[test]
    fn overview_caps_each_group_and_qualifies_names_across_projects() {
        let mut sessions: Vec<SessionInfo> = (0..8)
            .map(|i| {
                info(
                    &format!("busy {i}"),
                    &format!("proj{i}"),
                    SessionStatus::Running,
                )
            })
            .collect();
        // Distinct creation times so "newest first" is deterministic.
        for (i, s) in sessions.iter_mut().enumerate() {
            s.created_at = Utc::now() - Duration::minutes(i as i64);
        }
        let st: BTreeMap<_, _> = sessions
            .iter()
            .map(|s| (s.session_id, AgentState::Working))
            .collect();
        let (text, _) = overview(&sessions, &st);
        assert!(
            text.contains("Working: busy 0 (proj0), busy 1 (proj1), busy 2 (proj2), busy 3 (proj3), busy 4 (proj4) and 3 more."),
            "{text}"
        );
    }

    #[test]
    fn overview_lists_open_prs_with_review_state() {
        let mut pr = info("Ship it", "p", SessionStatus::Stopped);
        pr.pr_number = Some(42);
        pr.review_decision = Some(ReviewDecision::Approved);
        let mut merged = info("Done", "p", SessionStatus::Stopped);
        merged.pr_number = Some(7);
        merged.pr_state = PrState::Merged;
        let (text, json) = overview(&[pr, merged], &BTreeMap::new());
        assert!(text.contains("Open PRs: #42 Ship it (approved)."), "{text}");
        assert!(!text.contains("#7"), "{text}");
        assert_eq!(json["open_prs"][0]["pr_number"], 42);
    }

    #[test]
    fn overview_of_nothing_says_so() {
        assert_eq!(overview(&[], &BTreeMap::new()).0, "There are no sessions.");
    }

    #[test]
    fn session_list_is_capped() {
        let sessions: Vec<SessionInfo> = (0..MAX_LIST + 3)
            .map(|i| info(&format!("s{i}"), "p", SessionStatus::Stopped))
            .collect();
        let (text, json) = session_list(&sessions, &BTreeMap::new());
        assert!(text.ends_with("…and 3 more."), "{text}");
        assert_eq!(json["sessions"].as_array().unwrap().len(), MAX_LIST);
    }

    #[test]
    fn session_detail_mentions_branch_pr_and_changes() {
        let mut s = info("Fix login", "web", SessionStatus::Running);
        s.pr_number = Some(9);
        s.pr_draft = true;
        let (text, _) = session_detail(
            &s,
            AgentState::WaitingForInput,
            Some("3 files changed, 10 insertions(+)"),
        );
        assert!(text.starts_with("Fix login (web)"), "{text}");
        assert!(text.contains("Status: needs input."), "{text}");
        assert!(text.contains("Branch: fix-login."), "{text}");
        assert!(text.contains("PR #9 open, draft."), "{text}");
        assert!(text.contains("Changes: 3 files changed"), "{text}");

        let (text, _) = session_detail(
            &info("x", "p", SessionStatus::Stopped),
            AgentState::Unknown,
            None,
        );
        assert!(text.contains("No PR yet."), "{text}");
        assert!(text.contains("No changes yet."), "{text}");
    }

    #[test]
    fn pane_tail_skips_trailing_blank_rows() {
        let pane = "one\ntwo\nthree\n\n   \n\n";
        assert_eq!(pane_tail(pane, 2), "two\nthree");
        assert_eq!(pane_tail(pane, 20), "one\ntwo\nthree");
        assert_eq!(pane_tail("\n\n", 5), "");
    }

    #[test]
    fn output_lines_defaults_and_clamps() {
        assert_eq!(output_lines(None), 20);
        assert_eq!(output_lines(Some(0)), 1);
        assert_eq!(output_lines(Some(50)), 50);
        assert_eq!(output_lines(Some(10_000)), 200);
    }

    #[test]
    fn cap_diff_truncates_long_diffs_and_says_so() {
        let short = "a\nb\n";
        assert_eq!(cap_diff(short), short);
        let long: String = (0..1000).map(|i| format!("+line {i}\n")).collect();
        let capped = cap_diff(&long);
        assert_eq!(capped.lines().count(), MAX_DIFF_LINES + 1);
        assert!(
            capped.ends_with("[diff truncated: showing the first 400 of 1000 lines]\n"),
            "{}",
            capped.lines().last().unwrap()
        );
        // The byte cap bites before the line cap on wide lines.
        let wide: String = (0..300)
            .map(|_| format!("+{}\n", "x".repeat(500)))
            .collect();
        assert!(cap_diff(&wide).len() <= MAX_DIFF_BYTES + 100);
    }

    /// A first line wider than the whole byte cap (a minified file, a lockfile)
    /// must still show *something* of the diff, cut on a char boundary.
    #[test]
    fn cap_diff_shows_part_of_an_oversized_first_line() {
        let huge = format!("+{}\n+next\n", "é".repeat(MAX_DIFF_BYTES));
        let capped = cap_diff(&huge);
        let first = capped.lines().next().unwrap();
        assert!(first.starts_with("+éé"), "{first:.40}");
        assert!(capped.len() <= MAX_DIFF_BYTES + 100, "{}", capped.len());
        assert!(
            capped.ends_with("[diff truncated: showing part of the first of 2 lines]\n"),
            "{}",
            capped.lines().last().unwrap()
        );
    }

    #[test]
    fn project_list_counts_sessions() {
        let projects: Vec<ProjectInfo> = serde_json::from_value(json!([
            { "id": ProjectId::new(), "name": "web", "repo_path": "/r/web", "main_branch": "main",
              "session_ids": [SessionId::new(), SessionId::new()] },
            { "id": ProjectId::new(), "name": "cli", "repo_path": "/r/cli", "main_branch": "main",
              "session_ids": [] },
        ]))
        .unwrap();
        let (text, _) = project_list(&projects);
        assert_eq!(text, "2 projects: web (2 sessions) and cli (no sessions).");
    }
}
