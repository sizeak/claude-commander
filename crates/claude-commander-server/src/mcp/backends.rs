//! The servers the MCP tools answer about: this machine's sessions, plus every
//! `[[remote_servers]]` entry's when `[mcp] include_remote_servers` is on.
//!
//! Two operations, which is all a tool needs:
//!
//! - [`McpBackends::fleet`] reads every server at once into one [`Fleet`]:
//!   projects, sessions and agent states, each remote's tagged with its name.
//!   A remote that errors or is slower than [`FAN_OUT_TIMEOUT`] is left out
//!   and named in [`Fleet::unreachable`], so one bad server never fails an
//!   answer. Only this machine's own failure is an error.
//! - [`Fleet::target`] routes an operation on a session to the backend that
//!   owns it, as a [`Target`] whose [`call`](Target::call) bounds a remote's
//!   answer by [`ROUTED_TIMEOUT`], and whose [`act`](Target::act) bounds a
//!   remote action by [`CREATE_TIMEOUT`] or [`ACT_TIMEOUT`].
//!
//! **No recursion.** A remote server reports only its own sessions, so the
//! fleet is exactly this machine plus each configured remote, never a remote's
//! remotes: the routes the remote backend reads, `GET /api/workspace` and the
//! preview, are served by that server's `CommanderService` from its own state
//! store (`handlers/snapshot.rs:20` → `CommanderService::snapshot`,
//! claude-commander-core `api.rs:2268-2275`, which builds both lists from
//! `self.store`; `handlers/sessions.rs:174` → `session_preview`, which looks
//! the id up in the same store, `api.rs:2389`). Nothing on that path consults
//! `[[remote_servers]]` or `[mcp]`.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use claude_commander_core::backend::{
    BResult, BackendError, CommanderBackend, PlaceholderBackend, RemoteBackendFactory,
};
use claude_commander_core::config::RemoteServerConfig;
use claude_commander_protocol::api::{ProjectInfo, SessionInfo};
use claude_commander_protocol::session::{AgentState, ProjectId, SessionId};

/// How long [`McpBackends::fleet`] waits for each remote before counting it
/// unreachable. Short, because it bounds every list-shaped answer, and a
/// healthy server on a LAN or tunnel answers these reads in well under one.
pub const FAN_OUT_TIMEOUT: Duration = Duration::from_secs(3);

/// How long a [`Target::call`] waits for a remote. Longer than the fan-out,
/// because it is the whole answer rather than one part of it, and composing a
/// diff can take a few seconds on a large branch.
pub const ROUTED_TIMEOUT: Duration = Duration::from_secs(10);

/// How long [`Target::act`] waits for a remote to create a session:
/// [`CREATE_SESSION_WAIT_SECS`](claude_commander_protocol::api::CREATE_SESSION_WAIT_SECS),
/// which the remote client's own budget for the request outlasts.
pub const CREATE_TIMEOUT: Duration =
    Duration::from_secs(claude_commander_protocol::api::CREATE_SESSION_WAIT_SECS);

/// How long [`Target::act`] waits for a remote to send a message, restart or
/// stop a session:
/// [`SESSION_ACTION_WAIT_SECS`](claude_commander_protocol::api::SESSION_ACTION_WAIT_SECS),
/// which the remote client's own budget for the request outlasts.
pub const ACT_TIMEOUT: Duration =
    Duration::from_secs(claude_commander_protocol::api::SESSION_ACTION_WAIT_SECS);

/// Which kind of action [`Target::act`] runs, which sets its timeout.
#[derive(Debug, Clone, Copy)]
pub enum Write {
    /// Creating a session: [`CREATE_TIMEOUT`].
    Create,
    /// Sending a message, restarting or stopping: [`ACT_TIMEOUT`].
    Act,
}

/// The remote action timeouts, by [`Write`] kind.
#[derive(Debug, Clone, Copy)]
struct WriteTimeouts {
    create: Duration,
    act: Duration,
}

impl WriteTimeouts {
    const DEFAULT: Self = Self {
        create: CREATE_TIMEOUT,
        act: ACT_TIMEOUT,
    };

    fn of(self, write: Write) -> Duration {
        match write {
            Write::Create => self.create,
            Write::Act => self.act,
        }
    }
}

/// A remote action that did not answer within its timeout. Not a failure:
/// the request was sent and may still complete.
#[derive(Debug)]
pub struct TimedOut {
    /// The remote server's name.
    pub server: String,
    /// How long it was given.
    pub after: Duration,
}

impl TimedOut {
    /// "buildbox did not answer within 2 minutes".
    pub fn sentence(&self) -> String {
        format!(
            "{} did not answer within {}",
            self.server,
            seconds(self.after)
        )
    }
}

/// One server the tools cover: this machine (no name) or a named remote.
#[derive(Clone)]
struct Server {
    name: Option<String>,
    backend: Arc<dyn CommanderBackend>,
}

/// This machine's backend plus any remotes'. Cheap to clone (the list is
/// shared), as the per-request MCP handler requires.
#[derive(Clone)]
pub struct McpBackends {
    servers: Arc<[Server]>,
    fan_out_timeout: Duration,
    routed_timeout: Duration,
    write_timeouts: WriteTimeouts,
}

impl McpBackends {
    /// Only this machine.
    pub fn local(backend: Arc<dyn CommanderBackend>) -> Self {
        Self {
            servers: Arc::from([Server {
                name: None,
                backend,
            }]),
            fan_out_timeout: FAN_OUT_TIMEOUT,
            routed_timeout: ROUTED_TIMEOUT,
            write_timeouts: WriteTimeouts::DEFAULT,
        }
    }

    /// This machine plus `remotes`, each built by `factory` — the binary's
    /// remote client, injected so this crate never depends on it. A remote the
    /// factory cannot build (a malformed URL, say) is kept as a
    /// [`PlaceholderBackend`], so it is reported unreachable rather than
    /// silently missing.
    pub fn with_remotes(
        local: Arc<dyn CommanderBackend>,
        remotes: &[RemoteServerConfig],
        factory: &RemoteBackendFactory,
    ) -> Self {
        let remotes = remotes.iter().map(|cfg| {
            let backend = factory(cfg).unwrap_or_else(|e| {
                tracing::warn!("MCP cannot reach remote server {:?}: {e}", cfg.name);
                Arc::new(PlaceholderBackend::new(&cfg.name, e.to_string()))
            });
            (cfg.name.clone(), backend)
        });
        Self::local(local).with_servers(remotes)
    }

    /// Add the remote `name`, served by `backend`.
    #[cfg(test)]
    pub fn with_remote(self, name: impl Into<String>, backend: Arc<dyn CommanderBackend>) -> Self {
        self.with_servers([(name.into(), backend)])
    }

    /// Add each named remote, in order.
    fn with_servers(
        self,
        remotes: impl IntoIterator<Item = (String, Arc<dyn CommanderBackend>)>,
    ) -> Self {
        let mut servers = self.servers.to_vec();
        servers.extend(remotes.into_iter().map(|(name, backend)| Server {
            name: Some(name),
            backend,
        }));
        Self {
            servers: servers.into(),
            ..self
        }
    }

    /// Replace the remote timeouts (tests use milliseconds).
    #[cfg(test)]
    pub fn with_timeouts(self, fan_out: Duration, routed: Duration) -> Self {
        Self {
            fan_out_timeout: fan_out,
            routed_timeout: routed,
            ..self
        }
    }

    /// Replace the remote action timeouts (tests use milliseconds).
    #[cfg(test)]
    pub fn with_write_timeouts(self, create: Duration, act: Duration) -> Self {
        Self {
            write_timeouts: WriteTimeouts { create, act },
            ..self
        }
    }

    /// Read every server concurrently into one [`Fleet`]. This machine's own
    /// failure is the error; a remote's (or its silence past
    /// [`FAN_OUT_TIMEOUT`]) only lands it in [`Fleet::unreachable`].
    pub async fn fleet(&self) -> BResult<Fleet> {
        let reads = self.servers.iter().map(|server| async move {
            let backend = server.backend.clone();
            let read = bounded(server.name.as_deref(), self.fan_out_timeout, async move {
                tokio::try_join!(backend.projects_and_sessions(), backend.agent_states(false))
            });
            (server, read.await)
        });
        let mut fleet = Fleet::default();
        for (server, read) in futures::future::join_all(reads).await {
            fleet.remotes.extend(server.name.clone());
            match (read, &server.name) {
                (Ok(((projects, sessions), states)), _) => {
                    let target = Target {
                        server: server.clone(),
                        timeout: self.routed_timeout,
                        writes: self.write_timeouts,
                    };
                    fleet.add(target, projects, sessions, states.states);
                }
                (Err(e), None) => return Err(e),
                (Err(e), Some(name)) => {
                    tracing::warn!("MCP: remote server {name:?} is unreachable: {e}");
                    fleet.unreachable.push(name.clone());
                }
            }
        }
        Ok(fleet)
    }
}

/// `op`, bounded by `after` when it goes to the remote `server`: its output,
/// or the [`TimedOut`] that says the remote did not answer in time. This
/// machine's own operations are not timed: they are the answer's floor.
async fn timed<T>(
    server: Option<&str>,
    after: Duration,
    op: impl Future<Output = T>,
) -> Result<T, TimedOut> {
    let Some(name) = server else {
        return Ok(op.await);
    };
    tokio::time::timeout(after, op).await.map_err(|_| TimedOut {
        server: name.to_string(),
        after,
    })
}

/// `read`, bounded as [`timed`] bounds it. A read that runs out of time is
/// that server being unavailable.
async fn bounded<T>(
    server: Option<&str>,
    timeout: Duration,
    read: impl Future<Output = BResult<T>>,
) -> BResult<T> {
    timed(server, timeout, read).await.unwrap_or_else(|t| {
        Err(BackendError::Unavailable {
            reason: t.sentence(),
        })
    })
}

/// A timeout as words: "3 seconds", "2 minutes", or milliseconds below one.
fn seconds(d: Duration) -> String {
    match d.as_secs() {
        0 => format!("{} ms", d.as_millis()),
        1 => "1 second".to_string(),
        n if n >= 120 && n % 60 == 0 => format!("{} minutes", n / 60),
        n => format!("{n} seconds"),
    }
}

/// Which remote server a session or project is on. This machine's are absent,
/// so its answers read exactly as they did before remotes were included.
#[derive(Debug, Default, Clone)]
pub struct ServerLabels {
    sessions: HashMap<SessionId, String>,
    projects: HashMap<ProjectId, String>,
}

impl ServerLabels {
    /// The remote server session `id` is on, or `None` for this machine's.
    pub fn session(&self, id: &SessionId) -> Option<&str> {
        self.sessions.get(id).map(String::as_str)
    }

    /// The remote server project `id` is on, or `None` for this machine's.
    pub fn project(&self, id: &ProjectId) -> Option<&str> {
        self.projects.get(id).map(String::as_str)
    }

    /// Record that session `id` is on the remote `server`.
    pub fn insert_session(&mut self, id: SessionId, server: impl Into<String>) {
        self.sessions.insert(id, server.into());
    }

    /// Record that project `id` is on the remote `server`.
    pub fn insert_project(&mut self, id: ProjectId, server: impl Into<String>) {
        self.projects.insert(id, server.into());
    }
}

/// Everything every reachable server reported, merged. Ids are UUIDs, so one
/// server's never collide with another's; should the same server be reached
/// twice (a remote entry pointing back at this machine), the first reading of
/// an id — this machine's — owns it.
#[derive(Default)]
pub struct Fleet {
    pub projects: Vec<ProjectInfo>,
    pub sessions: Vec<SessionInfo>,
    /// Cached agent states, as `overview` and `list_sessions` report them.
    pub states: BTreeMap<SessionId, AgentState>,
    pub labels: ServerLabels,
    /// Remote servers that errored or did not answer in time, in config order.
    pub unreachable: Vec<String>,
    /// Every remote server, reachable or not, in config order.
    pub remotes: Vec<String>,
    owners: HashMap<SessionId, Target>,
    /// Each server that answered, this machine's first.
    reachable: Vec<Target>,
}

impl Fleet {
    fn add(
        &mut self,
        target: Target,
        projects: Vec<ProjectInfo>,
        sessions: Vec<SessionInfo>,
        states: BTreeMap<SessionId, AgentState>,
    ) {
        let name = target.server_name().map(str::to_owned);
        self.reachable.push(target.clone());
        for project in projects {
            if self.projects.iter().any(|p| p.id == project.id) {
                continue;
            }
            if let Some(name) = &name {
                self.labels.insert_project(project.id, name.clone());
            }
            self.projects.push(project);
        }
        for session in sessions {
            if self.owners.contains_key(&session.session_id) {
                continue;
            }
            if let Some(name) = &name {
                self.labels.insert_session(session.session_id, name.clone());
            }
            self.owners.insert(session.session_id, target.clone());
            self.sessions.push(session);
        }
        for (id, state) in states {
            self.states.entry(id).or_insert(state);
        }
    }

    /// The backend that owns session `id`, to run an operation on it.
    pub fn target(&self, id: &SessionId) -> Option<Target> {
        self.owners.get(id).cloned()
    }

    /// The server `name` picks, to run an operation that belongs to no session
    /// yet (creating one): this machine for `None`, else the remote of that
    /// name, compared without case. Why there is none is the error.
    pub fn server(&self, name: Option<&str>) -> Result<Target, NoServer> {
        let Some(name) = name else {
            return Ok(self
                .reachable
                .iter()
                .find(|t| t.server_name().is_none())
                .cloned()
                .expect("a fleet always holds this machine: its failure fails the read"));
        };
        let same = |n: &str| n.eq_ignore_ascii_case(name);
        if let Some(target) = self
            .reachable
            .iter()
            .find(|t| t.server_name().is_some_and(same))
        {
            return Ok(target.clone());
        }
        match self.unreachable.iter().find(|n| same(n)) {
            Some(n) => Err(NoServer::Unreachable(n.clone())),
            None => Err(NoServer::Unknown),
        }
    }

    /// The projects on the server `target` is, by the labels' account.
    pub fn projects_on(&self, target: &Target) -> Vec<ProjectInfo> {
        self.projects
            .iter()
            .filter(|p| self.labels.project(&p.id) == target.server_name())
            .cloned()
            .collect()
    }
}

/// Why [`Fleet::server`] found no server by a name.
#[derive(Debug, PartialEq, Eq)]
pub enum NoServer {
    /// No `[[remote_servers]]` entry is called that (or remotes are not
    /// included at all).
    Unknown,
    /// Configured, but did not answer the fleet read; the configured spelling.
    Unreachable(String),
}

/// The backend owning one session, ready to run an operation there.
#[derive(Clone)]
pub struct Target {
    server: Server,
    timeout: Duration,
    writes: WriteTimeouts,
}

impl Target {
    /// The remote server's name, or `None` for this machine.
    pub fn server_name(&self) -> Option<&str> {
        self.server.name.as_deref()
    }

    /// Run `op` against the owning backend, bounded by [`ROUTED_TIMEOUT`] when
    /// that is a remote.
    pub async fn call<T, F, Fut>(&self, op: F) -> BResult<T>
    where
        F: FnOnce(Arc<dyn CommanderBackend>) -> Fut,
        Fut: Future<Output = BResult<T>>,
    {
        let read = op(self.server.backend.clone());
        bounded(self.server_name(), self.timeout, read).await
    }

    /// Run the action `op` against the owning backend: its result, or — when
    /// that is a remote that did not answer within `write`'s timeout — the
    /// [`TimedOut`] that says it may still be happening. This machine's
    /// actions are not timed.
    ///
    /// A remote's client gives the request longer than this waits
    /// ([`CREATE_SESSION_HTTP_TIMEOUT_SECS`](claude_commander_protocol::api::CREATE_SESSION_HTTP_TIMEOUT_SECS)),
    /// so this should give up first; should the client's own timeout fire
    /// anyway ([`BackendError::is_timed_out`]), that is the same "may still
    /// be happening", and is answered as one.
    pub async fn act<T, F, Fut>(&self, write: Write, op: F) -> Result<BResult<T>, TimedOut>
    where
        F: FnOnce(Arc<dyn CommanderBackend>) -> Fut,
        Fut: Future<Output = BResult<T>>,
    {
        let after = self.writes.of(write);
        let action = op(self.server.backend.clone());
        let result = timed(self.server_name(), after, action).await?;
        match (result, self.server_name()) {
            (Err(e), Some(server)) if e.is_timed_out() => Err(TimedOut {
                server: server.to_string(),
                after,
            }),
            (result, _) => Ok(result),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use claude_commander_core::backend::empty_snapshot;
    use claude_commander_core::backend::mock::MockBackend;

    fn mock(name: &str) -> Arc<MockBackend> {
        Arc::new(MockBackend::new(name, empty_snapshot()))
    }

    #[test]
    fn timeouts_read_as_words() {
        assert_eq!(seconds(Duration::from_secs(3)), "3 seconds");
        assert_eq!(seconds(Duration::from_secs(1)), "1 second");
        assert_eq!(seconds(Duration::from_millis(50)), "50 ms");
        assert_eq!(seconds(CREATE_TIMEOUT), "2 minutes");
        assert_eq!(seconds(ACT_TIMEOUT), "30 seconds");
    }

    /// A remote the factory cannot build is still listed, as unreachable.
    #[tokio::test]
    async fn an_unbuildable_remote_is_reported_unreachable() {
        let cfg = RemoteServerConfig {
            name: "buildbox".into(),
            url: "not a url".into(),
            token: None,
        };
        let factory = claude_commander_core::backend::no_remote_backends();
        let backends = McpBackends::with_remotes(mock("local"), &[cfg], &factory);
        let fleet = backends.fleet().await.unwrap();
        assert_eq!(fleet.unreachable, ["buildbox"]);
    }

    /// This machine failing is the one failure an answer cannot work around.
    #[tokio::test]
    async fn a_local_failure_is_an_error() {
        let local = mock("local");
        local.set_failing(true);
        let backends = McpBackends::local(local).with_remote("buildbox", mock("buildbox"));
        assert!(backends.fleet().await.is_err());
    }

    /// A remote entry that points back at this machine reports this
    /// machine's projects and sessions again. The first reading — this
    /// machine's — owns each id: listed once, and not labelled as the
    /// remote's.
    #[tokio::test]
    async fn a_remote_pointing_back_relabels_nothing() {
        let mut snapshot = empty_snapshot();
        let pid = ProjectId::new();
        snapshot.projects.push(ProjectInfo {
            id: pid,
            name: "commander".into(),
            repo_path: "/repo".into(),
            main_branch: "main".into(),
            session_ids: vec![],
            origin_url: None,
            workspace: None,
        });
        let local = Arc::new(MockBackend::new("local", snapshot.clone()));
        let loopback = Arc::new(MockBackend::new("loopback", snapshot));
        let fleet = McpBackends::local(local)
            .with_remote("loopback", loopback)
            .fleet()
            .await
            .unwrap();
        assert_eq!(fleet.projects.len(), 1);
        assert_eq!(fleet.labels.project(&pid), None);
    }

    /// A remote's routed call is bounded; this machine's is not.
    #[tokio::test]
    async fn a_slow_remote_call_times_out() {
        let remote = mock("buildbox");
        remote.set_delay(Duration::from_secs(30));
        let target = Target {
            server: Server {
                name: Some("buildbox".into()),
                backend: remote,
            },
            timeout: Duration::from_millis(20),
            writes: WriteTimeouts::DEFAULT,
        };
        let err = target
            .call(|b| async move { b.snapshot().await })
            .await
            .expect_err("timed out");
        assert!(
            err.to_string()
                .contains("buildbox did not answer within 20 ms"),
            "{err}"
        );
    }
}
