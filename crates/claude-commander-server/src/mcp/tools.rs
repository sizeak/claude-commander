//! The MCP tool surface: read-only questions about sessions and projects.
//!
//! Every handler is a thin call into [`CommanderService`] followed by a
//! [`format`](super::format) function. Failures a caller can act on (an unknown
//! name, an ambiguous one, a stopped session) are ordinary tool *results* with
//! helpful text, not protocol errors, so the model can relay or retry them.

use claude_commander_core::agent::strip_ansi;
use claude_commander_core::api::CommanderService;
use claude_commander_protocol::api::SessionInfo;
use claude_commander_protocol::session::AgentState;
use rmcp::{
    ErrorData, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    schemars, tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::Value;

use super::format;
use super::resolve::{Resolution, resolve, unresolved_message};

/// What the server tells a connecting model about itself.
const INSTRUCTIONS: &str = "\
Claude Commander runs coding-agent sessions (Claude Code and similar), each in \
its own git worktree, branch and tmux session, grouped by project. Use these \
tools to answer questions about what those sessions are doing. For a general \
\"what's going on\" or \"does anything need me\" question, call `overview` \
first. Refer to sessions by their title. Answers are written to be read \
aloud; keep relaying them brief.";

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ListSessionsArgs {
    /// Only list sessions in this project (name, case-insensitive; part of the
    /// name is enough).
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SessionArgs {
    /// The session's title, branch, or id. An approximate or spoken name is
    /// fine; if it matches several sessions the answer lists them.
    pub name: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct OutputArgs {
    /// The session's title, branch, or id.
    pub name: String,
    /// How many of the last lines to return (default 20, at most 200).
    #[serde(default)]
    pub lines: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DiffArgs {
    /// The session's title, branch, or id.
    pub name: String,
    /// Return the full diff (capped) instead of the summary of files changed.
    #[serde(default)]
    pub full: bool,
}

/// The MCP server handler. Cheap to clone: the service is `Arc`-backed.
#[derive(Clone)]
pub struct CommanderMcp {
    service: CommanderService,
    tool_router: ToolRouter<Self>,
}

impl CommanderMcp {
    pub fn new(service: CommanderService) -> Self {
        Self {
            service,
            tool_router: Self::tool_router(),
        }
    }

    /// Resolve a name, or the tool answer explaining why it did not resolve.
    async fn session(&self, name: &str) -> Result<SessionInfo, CallToolResult> {
        let resolution = resolve(&self.service, name)
            .await
            .map_err(|e| failure(&format!("Could not look up sessions: {e}")))?;
        match resolution {
            Resolution::Found(info) => Ok(*info),
            other => Err(text(
                unresolved_message(name, &other).unwrap_or_default(),
                None,
            )),
        }
    }
}

/// A successful answer: `body` for the listener, `structured` for the model.
fn text(body: impl Into<String>, structured: Option<Value>) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(body.into())]);
    result.structured_content = structured;
    result
}

/// A tool-level failure the model should relay rather than retry blindly.
fn failure(message: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.to_string())])
}

/// The answer when a `project` filter matches no project: the projects there
/// are, or that there are none.
fn no_project_matches(query: &str, projects: &[String]) -> String {
    if projects.is_empty() {
        return format!("No project matches \"{query}\". There are no projects.");
    }
    format!(
        "No project matches \"{query}\". Projects: {}.",
        format::join_capped(projects, usize::MAX)
    )
}

/// Unwrap a step's `Result<T, CallToolResult>` inside a handler, returning the
/// answer early on the error side.
macro_rules! answer_or_return {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(answer) => return Ok(answer),
        }
    };
}

#[tool_router]
impl CommanderMcp {
    #[tool(
        description = "Summary of every session: how many need input, are working, are idle or are stopped, which ones need the user, and open pull requests. Use this first for any general status question."
    )]
    async fn overview(&self) -> Result<CallToolResult, ErrorData> {
        let sessions = answer_or_return!(
            self.service
                .list_sessions(true)
                .await
                .map_err(|e| failure(&format!("Could not list sessions: {e}")))
        );
        let states = self.service.agent_states(false).await.states;
        let (body, json) = format::overview(&sessions, &states);
        Ok(text(body, Some(json)))
    }

    #[tool(
        description = "List sessions one per line with their state and pull request, newest first. Optionally only one project's."
    )]
    async fn list_sessions(
        &self,
        Parameters(ListSessionsArgs { project }): Parameters<ListSessionsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let mut sessions = answer_or_return!(
            self.service
                .list_sessions(true)
                .await
                .map_err(|e| failure(&format!("Could not list sessions: {e}")))
        );
        if let Some(project) = project.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            // Match against the projects themselves, not the sessions, so a
            // project with no sessions is told apart from no project at all.
            let needle = project.to_lowercase();
            let (matched, unmatched): (Vec<String>, Vec<String>) = self
                .service
                .list_projects()
                .await
                .into_iter()
                .map(|p| p.name)
                .partition(|name| name.to_lowercase().contains(&needle));
            if matched.is_empty() {
                return Ok(text(no_project_matches(project, &unmatched), None));
            }
            sessions.retain(|s| matched.contains(&s.project_name));
            if sessions.is_empty() {
                let verb = if matched.len() == 1 { "has" } else { "have" };
                return Ok(text(
                    format!(
                        "{} {verb} no sessions.",
                        format::join_capped(&matched, usize::MAX)
                    ),
                    None,
                ));
            }
        }
        let states = self.service.agent_states(false).await.states;
        let (body, json) = format::session_list(&sessions, &states);
        Ok(text(body, Some(json)))
    }

    #[tool(
        description = "Details of one session: its state, branch, pull request and how much it has changed."
    )]
    async fn get_session(
        &self,
        Parameters(SessionArgs { name }): Parameters<SessionArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let info = answer_or_return!(self.session(&name).await);
        let id = info.session_id.as_uuid().to_string();
        let detail = answer_or_return!(
            self.service
                .get_session_detail(&id, None)
                .await
                .map_err(|e| failure(&format!("Could not read {}: {e}", info.title)))
        );
        let (agent, stat) = match &detail {
            Some(d) => (d.agent_state, d.diff_stat.as_deref()),
            None => (AgentState::Unknown, None),
        };
        let (body, json) = format::session_detail(&info, agent, stat);
        Ok(text(body, Some(json)))
    }

    #[tool(
        description = "The last lines of a session's terminal, to see what its agent is saying or asking. Defaults to 20 lines."
    )]
    async fn read_session_output(
        &self,
        Parameters(OutputArgs { name, lines }): Parameters<OutputArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let info = answer_or_return!(self.session(&name).await);
        if !info.status.is_active() {
            return Ok(text(
                format!("{} is stopped, so it has no live output.", info.title),
                None,
            ));
        }
        let n = format::output_lines(lines);
        let id = info.session_id.as_uuid().to_string();
        // Capture a little more than asked: trailing blank rows are dropped
        // before the tail is taken.
        let pane = answer_or_return!(
            self.service
                .get_pane_content(&id, Some(format::MAX_OUTPUT_LINES))
                .await
                .map_err(|e| failure(&format!("Could not read {}'s output: {e}", info.title)))
        );
        let tail = pane
            .map(|p| format::pane_tail(&strip_ansi(&p), n))
            .unwrap_or_default();
        if tail.is_empty() {
            return Ok(text(format!("{} has no output yet.", info.title), None));
        }
        Ok(text(
            format!("Last lines of {}:\n{tail}", info.title),
            Some(serde_json::json!({ "id": info.session_id, "title": info.title, "output": tail })),
        ))
    }

    #[tool(
        description = "What a session has changed on its branch: by default a summary of files changed; with full=true the diff itself, truncated if long."
    )]
    async fn get_session_diff(
        &self,
        Parameters(DiffArgs { name, full }): Parameters<DiffArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let info = answer_or_return!(self.session(&name).await);
        if full {
            let diff = answer_or_return!(
                self.service
                    .branch_diff(&info.session_id)
                    .await
                    .map_err(|e| failure(&format!("Could not diff {}: {e}", info.title)))
            );
            if diff.trim().is_empty() {
                return Ok(text(format!("{} has no changes.", info.title), None));
            }
            return Ok(text(format::cap_diff(&diff), None));
        }
        let id = info.session_id.as_uuid().to_string();
        let detail = answer_or_return!(
            self.service
                .get_session_detail(&id, None)
                .await
                .map_err(|e| failure(&format!("Could not diff {}: {e}", info.title)))
        );
        let stat = detail
            .and_then(|d| d.diff_stat)
            .filter(|s| !s.trim().is_empty());
        Ok(match stat {
            Some(stat) => text(
                format!("{}: {}.", info.title, stat.trim()),
                Some(serde_json::json!({ "id": info.session_id, "diff_stat": stat })),
            ),
            None => text(format!("{} has no changes.", info.title), None),
        })
    }

    #[tool(description = "List projects (git repositories) and how many sessions each has.")]
    async fn list_projects(&self) -> Result<CallToolResult, ErrorData> {
        let projects = self.service.list_projects().await;
        let (body, json) = format::project_list(&projects);
        Ok(text(body, Some(json)))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for CommanderMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "claude-commander",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_commander_core::config::storage::AppState as CoreState;
    use claude_commander_core::session::{Project, SessionStatus, WorktreeSession};
    use tempfile::TempDir;

    /// A service seeded with stopped sessions (so no handler reaches tmux).
    fn seeded(dir: &TempDir, titles: &[&str]) -> CommanderMcp {
        let with_ids: Vec<(&str, Option<&str>)> = titles.iter().map(|t| (*t, None)).collect();
        seeded_with_ids(dir, &with_ids)
    }

    /// [`seeded`], with a chosen id for any session that names one.
    fn seeded_with_ids(dir: &TempDir, sessions: &[(&str, Option<&str>)]) -> CommanderMcp {
        let mut core = CoreState::default();
        let mut project = Project::new("commander", dir.path().join("repo"), "main");
        let pid = project.id;
        for (title, id) in sessions {
            let mut s = WorktreeSession::new(
                pid,
                *title,
                title.to_lowercase().replace(' ', "-"),
                dir.path().join("wt").join(title),
                "claude",
            );
            if let Some(id) = id {
                s.id = claude_commander_protocol::session::SessionId::from_uuid(
                    uuid::Uuid::parse_str(id).unwrap(),
                );
            }
            s.status = SessionStatus::Stopped;
            project.add_worktree(s.id);
            core.sessions.insert(s.id, s);
        }
        core.projects.insert(pid, project);
        let state = crate::handlers::test_support::test_state_with(dir, core);
        CommanderMcp::new(state.service)
    }

    fn body(result: &CallToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn overview_counts_seeded_sessions() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded(&dir, &["MCP server", "Login bug"]);
        let result = mcp.overview().await.unwrap();
        assert_eq!(body(&result), "2 sessions: 2 stopped.");
        assert_eq!(result.structured_content.unwrap()["total"], 2);
    }

    #[tokio::test]
    async fn get_session_resolves_exact_fuzzy_and_reports_misses() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded(&dir, &["MCP server", "Login bug", "Login page"]);
        let get = |name: &str| {
            let mcp = mcp.clone();
            let name = name.to_string();
            async move {
                body(
                    &mcp.get_session(Parameters(SessionArgs { name }))
                        .await
                        .unwrap(),
                )
            }
        };

        let exact = get("mcp server").await;
        assert!(exact.starts_with("MCP server (commander)"), "{exact}");
        assert!(exact.contains("Status: stopped."), "{exact}");

        let fuzzy = get("mcp").await;
        assert!(fuzzy.starts_with("MCP server"), "{fuzzy}");

        let ambiguous = get("login").await;
        assert!(ambiguous.contains("Did you mean"), "{ambiguous}");
        assert!(ambiguous.contains("Login bug (commander)"), "{ambiguous}");

        let missing = get("nothing like it").await;
        assert!(missing.contains("No session matches"), "{missing}");
    }

    #[tokio::test]
    async fn get_session_accepts_an_id_prefix() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded(&dir, &["MCP server"]);
        let id = mcp.service.list_sessions(true).await.unwrap()[0]
            .session_id
            .to_string();
        let result = mcp
            .get_session(Parameters(SessionArgs { name: id }))
            .await
            .unwrap();
        assert!(body(&result).starts_with("MCP server"), "{}", body(&result));
    }

    /// End to end through the service: a shared id prefix and Unicode
    /// case-equal titles are both answered with "did you mean", never with an
    /// arbitrary one of the matches.
    #[tokio::test]
    async fn get_session_reports_ambiguous_ids_and_unicode_titles() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded_with_ids(
            &dir,
            &[
                ("One", Some("3fa91111-0000-4000-8000-000000000000")),
                ("Two", Some("3fa92222-0000-4000-8000-000000000000")),
                ("Über fix", None),
                ("über fix", None),
            ],
        );
        for name in ["3fa9", "Über fix"] {
            let answer = body(
                &mcp.get_session(Parameters(SessionArgs { name: name.into() }))
                    .await
                    .unwrap(),
            );
            assert!(answer.contains("Did you mean"), "{name}: {answer}");
        }
    }

    #[tokio::test]
    async fn read_output_of_a_stopped_session_says_so() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded(&dir, &["MCP server"]);
        let result = mcp
            .read_session_output(Parameters(OutputArgs {
                name: "MCP server".into(),
                lines: None,
            }))
            .await
            .unwrap();
        assert_eq!(
            body(&result),
            "MCP server is stopped, so it has no live output."
        );
    }

    #[tokio::test]
    async fn diff_of_a_session_without_a_worktree_has_no_changes() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded(&dir, &["MCP server"]);
        let result = mcp
            .get_session_diff(Parameters(DiffArgs {
                name: "MCP server".into(),
                full: false,
            }))
            .await
            .unwrap();
        assert_eq!(body(&result), "MCP server has no changes.");
    }

    #[tokio::test]
    async fn list_sessions_filters_by_project_and_explains_a_miss() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded(&dir, &["MCP server", "Login bug"]);
        let all = body(
            &mcp.list_sessions(Parameters(ListSessionsArgs {
                project: Some("COMM".into()),
            }))
            .await
            .unwrap(),
        );
        assert!(all.starts_with("2 sessions:"), "{all}");
        let none = body(
            &mcp.list_sessions(Parameters(ListSessionsArgs {
                project: Some("webapp".into()),
            }))
            .await
            .unwrap(),
        );
        assert_eq!(none, "No project matches \"webapp\". Projects: commander.");
    }

    /// A project that exists but has no sessions is not "no project matches".
    #[tokio::test]
    async fn list_sessions_of_an_empty_project_says_it_has_none() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded(&dir, &[]);
        let result = mcp
            .list_sessions(Parameters(ListSessionsArgs {
                project: Some("Commander".into()),
            }))
            .await
            .unwrap();
        assert_eq!(body(&result), "commander has no sessions.");
    }

    /// With no projects at all there is no list to offer, so do not render an
    /// empty "Projects: ." one.
    #[tokio::test]
    async fn list_sessions_with_no_projects_says_so() {
        let dir = TempDir::new().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let mcp = CommanderMcp::new(state.service);
        let result = mcp
            .list_sessions(Parameters(ListSessionsArgs {
                project: Some("webapp".into()),
            }))
            .await
            .unwrap();
        assert_eq!(
            body(&result),
            "No project matches \"webapp\". There are no projects."
        );
    }

    #[tokio::test]
    async fn list_projects_names_them() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded(&dir, &["MCP server"]);
        let result = mcp.list_projects().await.unwrap();
        assert_eq!(body(&result), "1 project: commander (1 session).");
    }

    #[test]
    fn exactly_the_read_tools_are_registered() {
        let dir = TempDir::new().unwrap();
        let mcp = seeded(&dir, &[]);
        let mut names: Vec<String> = mcp
            .tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "get_session",
                "get_session_diff",
                "list_projects",
                "list_sessions",
                "overview",
                "read_session_output",
            ]
        );
    }
}
