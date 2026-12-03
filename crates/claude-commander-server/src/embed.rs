//! Starting the server from inside another process.
//!
//! The TUI runs the HTTP server in-process rather than shelling out to the
//! `claude-commander-server` binary, and shares its own [`CommanderService`]
//! with it. That sharing is the whole point: one set of background loops, one
//! `state.json` writer and one telemetry stream, with teardown falling out of
//! process exit instead of needing orphan cleanup.
//!
//! The standalone binary uses this module too, so there is exactly one
//! implementation of "bind a listener and serve the router" and one token
//! policy, rather than a second copy in `main.rs` that drifts.

use std::net::SocketAddr;
use std::path::Path;

use claude_commander_core::api::CommanderService;
use claude_commander_core::config::{McpConfig, ServerConfig};
use tokio::task::JoinHandle;

use crate::auth::AuthConfig;
use crate::config::check_no_auth_bind;
use crate::router::build_router;
use crate::state::AppState;

/// Where the bearer token for this run came from.
///
/// The distinction matters to the caller, not to the server: a `Generated` token
/// is one the operator has never seen, so a frontend has to either log it (the
/// standalone binary) or persist it so a paired client keeps working across
/// restarts (the TUI). Returning the decision instead of acting on it keeps this
/// function pure and testable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenDecision {
    /// A token was configured; use it and never log it.
    Existing(String),
    /// No token was configured, so this one was freshly generated.
    Generated(String),
}

impl TokenDecision {
    /// The token itself, however it was obtained.
    pub fn token(&self) -> &str {
        match self {
            Self::Existing(t) | Self::Generated(t) => t,
        }
    }

    /// Consume the decision, yielding the token.
    pub fn into_token(self) -> String {
        match self {
            Self::Existing(t) | Self::Generated(t) => t,
        }
    }
}

/// Decide this run's bearer token: the configured one, or a fresh random one.
///
/// Secure-by-default — a fresh install gets authentication without the operator
/// opting in. Generating (rather than disabling auth) is deliberate: an
/// unauthenticated port is reachable by anything else running on the machine,
/// which is not the same trust boundary as the operator's own shell.
///
/// Takes the configured token rather than a whole config table, because the
/// same policy settles both `[server] token` and `[mcp] token`.
pub fn token_decision(configured: Option<&str>) -> TokenDecision {
    match configured {
        Some(token) if !token.is_empty() => TokenDecision::Existing(token.to_string()),
        // An empty string is a hand-edited `token = ""`, which is an absent
        // token rather than a zero-length secret that would authenticate anyone.
        _ => TokenDecision::Generated(generate_token()),
    }
}

/// Generate a random bearer token: two v4 UUIDs (256 bits of OS-RNG entropy)
/// rendered as hex without separators.
fn generate_token() -> String {
    let a = uuid::Uuid::new_v4().simple().to_string();
    let b = uuid::Uuid::new_v4().simple().to_string();
    format!("{a}{b}")
}

/// Why the server could not be started.
///
/// Self-contained with a hand-written `Display`, and deliberately carries no
/// `#[from]` into `claude_commander_core::Error`: a crate that can be embedded
/// owes its host nothing, and every crossing should be spelled out at the call
/// site (the `protocol::paste::ImageRejection` precedent).
#[derive(Debug)]
pub enum StartError {
    /// `--allow-no-auth` was requested on a routable bind address.
    UnauthenticatedBind(String),
    /// The listener could not be bound — most often the port is already taken,
    /// which usually means a server is already running. Covers the MCP
    /// listener too; `addr` says which.
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
    /// `[mcp] token` is the same as the admin `[server]` token. The MCP token
    /// is handed to third parties, so sharing it would hand them the whole API.
    McpTokenReusesAdminToken,
    /// `[mcp]` is enabled with no `[mcp] token`. [`settle_mcp_token`] fills
    /// one in on loopback even when it cannot save it, so in practice this is a
    /// routable bind whose token could not be saved: there the token is the
    /// only gate (a tunnel's last hop is plain HTTP across the LAN), and a
    /// per-run token nobody can see is refused rather than generated.
    McpUnauthenticatedBind(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnauthenticatedBind(msg) => write!(f, "{msg}"),
            Self::Bind { addr, source } => {
                write!(f, "could not bind {addr}: {source}")
            }
            Self::McpUnauthenticatedBind(msg) => write!(f, "{msg}"),
            Self::McpTokenReusesAdminToken => f.write_str(
                "[mcp] token must differ from [server] token: the MCP token is given to \
                 third-party connectors and must not unlock the full API",
            ),
        }
    }
}

impl std::error::Error for StartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UnauthenticatedBind(_)
            | Self::McpTokenReusesAdminToken
            | Self::McpUnauthenticatedBind(_) => None,
            Self::Bind { source, .. } => Some(source),
        }
    }
}

/// A running server, owned by whoever started it.
///
/// Dropping it aborts the serving task, so an embedder gets teardown for free
/// and cannot leak a listener by forgetting to stop it. The standalone binary
/// instead [`join`](Self::join)s, since serving *is* its job.
pub struct EmbeddedServer {
    addr: SocketAddr,
    /// `Option` only so [`join`](Self::join) can take the handle out and await
    /// it: a `Drop` type cannot be destructured, and awaiting a handle `Drop`
    /// would then abort is not much of an await.
    task: Option<JoinHandle<()>>,
    /// The MCP listener, when `[mcp] enabled` started one. Aborted with the API.
    mcp: Option<Listener>,
}

/// A bound listener and the task serving it.
struct Listener {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl EmbeddedServer {
    /// The address actually bound. Worth reading rather than assuming: a
    /// configured port of 0 resolves to a real one here, which is how the tests
    /// avoid fighting over a fixed port.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// A base URL a client can be pointed at. See [`server_url`].
    pub fn url(&self) -> String {
        server_url(self.addr)
    }

    /// The MCP listener's bound address, when one is running.
    pub fn mcp_addr(&self) -> Option<SocketAddr> {
        self.mcp.as_ref().map(|l| l.addr)
    }

    /// The URL an MCP client is pointed at, when the MCP listener is running.
    pub fn mcp_url(&self) -> Option<String> {
        self.mcp_addr().map(mcp_url)
    }

    /// Serve until a listener stops (i.e. forever, absent an error).
    ///
    /// Returns as soon as *either* the API or the MCP listener ends, so a
    /// standalone server never carries on silently without half of what it was
    /// configured to serve; the survivor is aborted when `self` drops.
    pub async fn join(mut self) {
        // Taking the API handle disarms its abort in `Drop`, so awaiting it
        // cannot race that abort; the MCP handle is awaited by reference and
        // aborted on drop, which is a no-op if it is the one that finished.
        let Some(api) = self.task.take() else {
            return;
        };
        match self.mcp.as_mut() {
            Some(mcp) => {
                tokio::select! {
                    _ = api => tracing::error!("the API listener stopped"),
                    _ = &mut mcp.task => tracing::error!("the MCP listener stopped"),
                }
            }
            None => {
                let _ = api.await;
            }
        }
    }
}

impl Drop for EmbeddedServer {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
        if let Some(mcp) = &self.mcp {
            mcp.task.abort();
        }
    }
}

impl std::fmt::Debug for EmbeddedServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddedServer")
            .field("addr", &self.addr)
            .field("mcp_addr", &self.mcp_addr())
            .finish_non_exhaustive()
    }
}

/// Render a bound address as a base URL for a client.
///
/// An unspecified bind (`0.0.0.0` / `::`) is not a dialable host, so it renders
/// as `localhost` — correct from this machine, and a client on another one has
/// to be given this host's own address either way (which this process cannot
/// discover without enumerating interfaces).
pub fn server_url(addr: SocketAddr) -> String {
    if addr.ip().is_unspecified() {
        return format!("http://localhost:{}", addr.port());
    }
    // `SocketAddr`'s Display already brackets an IPv6 host for URL use.
    format!("http://{addr}")
}

/// The one path the MCP listener serves.
pub const MCP_PATH: &str = "/mcp";

/// The URL an MCP client is pointed at for a bound MCP listener address.
pub fn mcp_url(addr: SocketAddr) -> String {
    format!("{}{MCP_PATH}", server_url(addr))
}

/// Bind the configured address and serve the API on a background task — and,
/// when `mcp.enabled`, the MCP listener on its own address beside it.
///
/// The `service` is shared with the caller, so this deliberately does **not**
/// start background loops or the hibernation loop — a frontend that already runs
/// them (the TUI) would end up with two of each. The standalone binary starts
/// them itself before calling this.
///
/// Both listeners are bound before either is served, so a failure of either
/// (a taken port, a misconfigured MCP token) starts nothing at all rather than
/// leaving half a server up.
pub async fn start(
    service: CommanderService,
    cfg: &ServerConfig,
    auth: AuthConfig,
    mcp: &McpConfig,
) -> Result<EmbeddedServer, StartError> {
    check_no_auth_bind(cfg.bind, matches!(auth, AuthConfig::Disabled))
        .map_err(StartError::UnauthenticatedBind)?;
    let mcp_auth = mcp_auth(mcp, &auth)?;

    let (listener, addr) = bind(SocketAddr::new(cfg.bind, cfg.port)).await?;
    let mcp_bound = match mcp_auth {
        Some(mcp_auth) => Some((bind(SocketAddr::new(mcp.bind, mcp.port)).await?, mcp_auth)),
        None => None,
    };

    let state = AppState::new(service.clone(), auth).with_cors(cfg.cors_allowed_origins.clone());
    let app = build_router(state);
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("server stopped: {e}");
        }
    });

    let mcp =
        mcp_bound.map(|((listener, addr), auth)| serve_mcp(service, mcp, auth, listener, addr));

    Ok(EmbeddedServer {
        addr,
        task: Some(task),
        mcp,
    })
}

/// Bind `requested`, reporting the address actually bound (a configured port
/// of 0 resolves to a real one, and that is what a client has to be told).
async fn bind(requested: SocketAddr) -> Result<(tokio::net::TcpListener, SocketAddr), StartError> {
    let listener = tokio::net::TcpListener::bind(requested)
        .await
        .map_err(|source| StartError::Bind {
            addr: requested,
            source,
        })?;
    let addr = listener.local_addr().unwrap_or(requested);
    Ok((listener, addr))
}

/// Whether this build will serve `[mcp]`: it is enabled, and the `mcp` feature
/// is compiled in. Silent; [`start`] is what warns about an `enabled = true`
/// this build cannot honour, so the warning appears once.
fn mcp_will_serve(mcp: &McpConfig) -> bool {
    mcp.enabled && cfg!(feature = "mcp")
}

/// The MCP listener's auth, or `None` when it should not run.
///
/// The MCP listener **always** requires its token — there is no MCP equivalent
/// of `--allow-no-auth`, even on loopback, and even when the API itself runs
/// without auth. Deciding the token (generate, persist, keep an unsaved one on
/// loopback) is [`settle_mcp_token`]'s job alone, and the frontends run it
/// first; this only checks the result. So an enabled `[mcp]` arriving here
/// without a token is one `settle_mcp_token` deliberately left unset (it could
/// not be saved, off loopback), and it is refused rather than served.
fn mcp_auth(mcp: &McpConfig, admin: &AuthConfig) -> Result<Option<AuthConfig>, StartError> {
    if !mcp_will_serve(mcp) {
        if mcp.enabled {
            tracing::warn!(
                "[mcp] enabled = true, but this build has no MCP support (the `mcp` feature)"
            );
        }
        return Ok(None);
    }
    let Some(token) = mcp.token.as_deref().filter(|t| !t.is_empty()) else {
        return Err(StartError::McpUnauthenticatedBind(format!(
            "[mcp] is enabled on {} but [mcp] token is not set, and the MCP listener never \
             runs without one. Set [mcp] token, or remove it and restart so one is generated \
             and saved.",
            mcp.bind
        )));
    };
    if matches!(admin, AuthConfig::Token(admin) if admin == token) {
        return Err(StartError::McpTokenReusesAdminToken);
    }
    Ok(Some(AuthConfig::Token(token.to_string())))
}

#[cfg(feature = "mcp")]
fn serve_mcp(
    service: CommanderService,
    cfg: &McpConfig,
    auth: AuthConfig,
    listener: tokio::net::TcpListener,
    addr: SocketAddr,
) -> Listener {
    let app = crate::mcp::router(service, cfg, auth);
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!("MCP listener stopped: {e}");
        }
    });
    Listener { addr, task }
}

#[cfg(not(feature = "mcp"))]
fn serve_mcp(
    _service: CommanderService,
    _cfg: &McpConfig,
    _auth: AuthConfig,
    _listener: tokio::net::TcpListener,
    _addr: SocketAddr,
) -> Listener {
    unreachable!("mcp_auth returns None without the `mcp` feature")
}

/// What [`settle_mcp_token`] did.
#[derive(Debug)]
pub enum McpTokenOutcome {
    /// Nothing: `[mcp]` will not be served, or already has a token.
    Unchanged,
    /// A token was generated and written to `config.toml`.
    Persisted,
    /// A token was generated but could not be saved. On loopback it is kept
    /// and works for this run only; off loopback it is discarded, so [`start`]
    /// refuses. Carries the write error.
    Unsaved(claude_commander_core::Error),
}

/// Make sure an enabled `[mcp]` table has a token, generating and persisting
/// one if it has none, and mirroring it into `mcp` so the in-memory config
/// agrees with the file.
///
/// Unlike the admin token (which the standalone binary deliberately does not
/// persist), an MCP token is pasted into a third party's configuration — a
/// portal, a connector — so a per-run token would be useless. Both frontends
/// therefore call this before [`start`], and before any `ConfigStore` is built
/// over `config_path` (whose mtime cache would otherwise read this write as an
/// external edit).
///
/// A token that could not be saved is kept only on a loopback bind. Off
/// loopback it is dropped, leaving `mcp.token` unset so [`start`] refuses with
/// [`StartError::McpUnauthenticatedBind`]: a LAN-reachable port guarded by a
/// secret the operator was never shown is worse than one that does not start.
pub fn settle_mcp_token(mcp: &mut McpConfig, config_path: &Path) -> McpTokenOutcome {
    if !mcp_will_serve(mcp) {
        return McpTokenOutcome::Unchanged;
    }
    match token_decision(mcp.token.as_deref()) {
        TokenDecision::Existing(_) => McpTokenOutcome::Unchanged,
        TokenDecision::Generated(token) => {
            match claude_commander_core::config::persist_mcp_token(config_path, &token) {
                Ok(()) => {
                    mcp.token = Some(token);
                    McpTokenOutcome::Persisted
                }
                Err(e) => {
                    if mcp.bind.is_loopback() {
                        mcp.token = Some(token);
                    }
                    McpTokenOutcome::Unsaved(e)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn a_configured_token_is_used_as_is() {
        assert_eq!(
            token_decision(Some("configured")),
            TokenDecision::Existing("configured".into())
        );
    }

    #[test]
    fn a_missing_token_is_generated() {
        let decision = token_decision(None);
        assert!(
            matches!(decision, TokenDecision::Generated(_)),
            "{decision:?}"
        );
        // Two v4 UUIDs, hex, no separators.
        assert_eq!(decision.token().len(), 64);
        assert!(decision.token().chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// A hand-edited `token = ""` must not authenticate every caller.
    #[test]
    fn an_empty_token_counts_as_missing() {
        assert!(matches!(
            token_decision(Some("")),
            TokenDecision::Generated(_)
        ));
    }

    #[test]
    fn generated_tokens_do_not_repeat() {
        assert_ne!(
            token_decision(None).into_token(),
            token_decision(None).into_token()
        );
    }

    #[test]
    fn url_renders_a_dialable_host() {
        let port = 7878;
        assert_eq!(
            server_url(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)),
            "http://127.0.0.1:7878"
        );
        assert_eq!(
            server_url(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
                port
            )),
            "http://192.168.1.10:7878"
        );
        // An unspecified bind is not a host a client can dial.
        assert_eq!(
            server_url(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)),
            "http://localhost:7878"
        );
        assert_eq!(
            server_url(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port)),
            "http://localhost:7878"
        );
        // IPv6 keeps the brackets a URL needs.
        assert_eq!(
            server_url(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port)),
            "http://[::1]:7878"
        );
    }

    /// The no-auth guard runs before the listener is bound, so an
    /// unauthenticated routable bind never reaches the network even for an
    /// instant.
    #[tokio::test]
    async fn start_refuses_to_serve_unauthenticated_off_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let cfg = ServerConfig {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 0,
            ..Default::default()
        };

        let err = start(
            state.service.clone(),
            &cfg,
            AuthConfig::Disabled,
            &McpConfig::default(),
        )
        .await
        .expect_err("0.0.0.0 with auth disabled must be refused");
        assert!(matches!(err, StartError::UnauthenticatedBind(_)), "{err:?}");
    }

    /// Port 0 must be resolved to the port actually bound — a client cannot be
    /// pointed at port 0.
    #[tokio::test]
    async fn start_reports_the_port_it_actually_bound() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let cfg = ServerConfig {
            port: 0,
            ..Default::default()
        };

        let server = start(
            state.service.clone(),
            &cfg,
            AuthConfig::Disabled,
            &McpConfig::default(),
        )
        .await
        .expect("loopback bind on an ephemeral port");
        assert_ne!(server.addr().port(), 0);
        assert_eq!(
            server.url(),
            format!("http://127.0.0.1:{}", server.addr().port())
        );
    }

    /// End to end over a real socket: the embedded server enforces its bearer
    /// token. This is the property the TUI's `--serve` rests on — the port is
    /// reachable by anything else on the machine, so an unauthenticated request
    /// must be refused.
    #[tokio::test]
    async fn a_served_request_needs_the_token() {
        let dir = tempfile::tempdir().unwrap();
        // The auth under test is the one handed to `start`; the fixture's own
        // `AppState` is discarded, since `start` builds its own.
        let state = crate::handlers::test_support::test_state(&dir);
        let cfg = ServerConfig {
            port: 0,
            ..Default::default()
        };
        let server = start(
            state.service.clone(),
            &cfg,
            AuthConfig::Token("sekret".into()),
            &McpConfig::default(),
        )
        .await
        .expect("loopback bind");
        let url = format!("{}/api/config", server.url());

        let client = reqwest::Client::new();
        let anon = client.get(&url).send().await.expect("request sent");
        assert_eq!(
            anon.status(),
            401,
            "an unauthenticated request must be refused"
        );

        let authed = client
            .get(&url)
            .bearer_auth("sekret")
            .send()
            .await
            .expect("request sent");
        assert_eq!(authed.status(), 200);
    }

    /// Dropping the handle must stop the server and free the port.
    ///
    /// Not *instantly*, though: `JoinHandle::abort` requests cancellation and the
    /// listener is only closed once the runtime drops the task, so this polls
    /// rather than asserting an immediate rebind. In production the teardown path
    /// is process exit, where the OS closes the socket regardless — the guarantee
    /// under test here is that the listener is released at all rather than leaked
    /// for the life of the runtime.
    #[tokio::test]
    async fn dropping_the_handle_releases_the_port() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let cfg = ServerConfig {
            port: 0,
            ..Default::default()
        };

        let first = start(
            state.service.clone(),
            &cfg,
            AuthConfig::Disabled,
            &McpConfig::default(),
        )
        .await
        .expect("first bind");
        let port = first.addr().port();
        drop(first);

        // Re-binding the same port is the observable proof the listener is gone.
        let mut last = None;
        for _ in 0..100 {
            tokio::task::yield_now().await;
            match start(
                state.service.clone(),
                &ServerConfig {
                    port,
                    ..Default::default()
                },
                AuthConfig::Disabled,
                &McpConfig::default(),
            )
            .await
            {
                Ok(_) => return,
                Err(e) => last = Some(e),
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("port {port} was never released: {last:?}");
    }

    /// A taken port must surface as `Bind`, not a panic: the TUI treats it as
    /// "a server is already running" and carries on without one.
    #[tokio::test]
    async fn start_reports_a_taken_port() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);

        let first = start(
            state.service.clone(),
            &ServerConfig {
                port: 0,
                ..Default::default()
            },
            AuthConfig::Disabled,
            &McpConfig::default(),
        )
        .await
        .expect("first bind");

        let err = start(
            state.service.clone(),
            &ServerConfig {
                port: first.addr().port(),
                ..Default::default()
            },
            AuthConfig::Disabled,
            &McpConfig::default(),
        )
        .await
        .expect_err("the port is already held by `first`");
        assert!(matches!(err, StartError::Bind { .. }), "{err:?}");
        assert!(err.to_string().contains("could not bind"), "{err}");
    }

    // --- MCP listener -----------------------------------------------------

    #[cfg(feature = "mcp")]
    const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;

    fn mcp_cfg(token: &str) -> McpConfig {
        McpConfig {
            enabled: true,
            port: 0,
            token: Some(token.into()),
            ..Default::default()
        }
    }

    fn api_cfg() -> ServerConfig {
        ServerConfig {
            port: 0,
            ..Default::default()
        }
    }

    /// POST a JSON-RPC body to `url` the way an MCP client does.
    #[cfg(feature = "mcp")]
    fn mcp_post(
        client: &reqwest::Client,
        url: &str,
        body: &'static str,
    ) -> reqwest::RequestBuilder {
        client
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(body)
    }

    #[tokio::test]
    async fn mcp_does_not_listen_unless_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let mut mcp = mcp_cfg("mcp-token");
        mcp.enabled = false;
        let server = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp,
        )
        .await
        .unwrap();
        assert!(server.mcp_addr().is_none());
        assert!(server.mcp_url().is_none());
    }

    /// The MCP port answers only to the MCP token: not to nothing, and not to
    /// the admin token, which unlocks the full API and must never be what a
    /// third-party connector holds.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn mcp_requires_its_own_token_and_not_the_admin_one() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let server = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp_cfg("mcp-token"),
        )
        .await
        .unwrap();
        let url = server.mcp_url().expect("enabled MCP listens");
        assert_ne!(server.mcp_addr().unwrap().port(), server.addr().port());
        let client = reqwest::Client::new();

        let anon = mcp_post(&client, &url, INIT).send().await.unwrap();
        assert_eq!(anon.status(), 401);
        let admin = mcp_post(&client, &url, INIT)
            .bearer_auth("admin")
            .send()
            .await
            .unwrap();
        assert_eq!(admin.status(), 401, "the admin token must not open MCP");
        let ok = mcp_post(&client, &url, INIT)
            .bearer_auth("mcp-token")
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);

        // And the converse: the MCP token opens nothing on the API.
        let api = client
            .get(format!("{}/api/config", server.url()))
            .bearer_auth("mcp-token")
            .send()
            .await
            .unwrap();
        assert_eq!(api.status(), 401);
    }

    /// Only `/mcp` is routed on the MCP port, so a tunnel pointed at it cannot
    /// reach the API or the web UI.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn the_mcp_port_serves_nothing_but_mcp() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let server = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp_cfg("mcp-token"),
        )
        .await
        .unwrap();
        let base = server_url(server.mcp_addr().unwrap());
        let client = reqwest::Client::new();
        for path in ["/api/workspace", "/api/config", "/", "/ws/attach"] {
            let resp = client
                .get(format!("{base}{path}"))
                .bearer_auth("mcp-token")
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                404,
                "{path} must not be served on the MCP port"
            );
            // Without the token every path is the same 401, so a probe learns
            // nothing about what is listening.
            let anon = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(anon.status(), 401, "{path}");
        }
    }

    /// DNS-rebinding protection: a `Host` outside the allow-list is refused even
    /// with the right token, and a hostname added to `allowed_hosts` (what a
    /// tunnel forwards) is accepted.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn mcp_checks_the_host_header() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let mut mcp = mcp_cfg("mcp-token");
        mcp.allowed_hosts.push("cc.example.com".into());
        let server = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp,
        )
        .await
        .unwrap();
        let url = server.mcp_url().unwrap();
        let client = reqwest::Client::new();

        let evil = mcp_post(&client, &url, INIT)
            .bearer_auth("mcp-token")
            .header("Host", "evil.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(evil.status(), 403);

        let tunnel = mcp_post(&client, &url, INIT)
            .bearer_auth("mcp-token")
            .header("Host", "cc.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(tunnel.status(), 200);
    }

    /// There is no unauthenticated MCP: even when the API runs with auth
    /// disabled on loopback, the MCP listener demands its token — so a
    /// non-loopback MCP bind can never be open.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn mcp_needs_its_token_even_when_the_api_has_no_auth() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let server = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Disabled,
            &mcp_cfg("mcp-token"),
        )
        .await
        .unwrap();
        let anon = mcp_post(&reqwest::Client::new(), &server.mcp_url().unwrap(), INIT)
            .send()
            .await
            .unwrap();
        assert_eq!(anon.status(), 401);
    }

    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn an_mcp_token_equal_to_the_admin_token_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let err = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("same".into()),
            &mcp_cfg("same"),
        )
        .await
        .expect_err("a shared token must be refused");
        assert!(
            matches!(err, StartError::McpTokenReusesAdminToken),
            "{err:?}"
        );
    }

    /// A taken MCP port fails the whole start rather than leaving the API up
    /// without the MCP listener the operator enabled.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn a_taken_mcp_port_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let blocker = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut mcp = mcp_cfg("mcp-token");
        mcp.port = blocker.local_addr().unwrap().port();
        let err = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp,
        )
        .await
        .expect_err("the MCP port is taken");
        match err {
            StartError::Bind { addr, .. } => assert_eq!(addr.port(), mcp.port),
            other => panic!("{other:?}"),
        }
    }

    /// End to end over real HTTP, as a client would: initialize, then call the
    /// `overview` tool and read its text answer.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn initialize_then_call_overview_over_http() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let server = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp_cfg("mcp-token"),
        )
        .await
        .unwrap();
        let url = server.mcp_url().unwrap();
        let client = reqwest::Client::new();

        let init: serde_json::Value = mcp_post(&client, &url, INIT)
            .bearer_auth("mcp-token")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "claude-commander");
        assert!(
            init["result"]["instructions"]
                .as_str()
                .is_some_and(|i| i.contains("overview")),
            "{init}"
        );

        let call = mcp_post(
            &client,
            &url,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"overview","arguments":{}}}"#,
        )
        .bearer_auth("mcp-token")
        .send()
        .await
        .unwrap();
        assert_eq!(call.status(), 200);
        let call: serde_json::Value = call.json().await.unwrap();
        assert_eq!(
            call["result"]["content"][0]["text"], "There are no sessions.",
            "{call}"
        );
    }

    /// Off loopback, the MCP port is reachable by the whole LAN (the tunnel's
    /// hop is plain HTTP from another machine), so its token is the only gate:
    /// a routable bind with no token must refuse to start, and say why.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn a_routable_mcp_bind_without_a_token_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let mcp = McpConfig {
            enabled: true,
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 0,
            token: None,
            ..Default::default()
        };
        let err = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp,
        )
        .await
        .expect_err("no token on a routable bind");
        assert!(
            matches!(err, StartError::McpUnauthenticatedBind(_)),
            "{err:?}"
        );
        let msg = err.to_string();
        assert!(msg.contains("[mcp] token"), "{msg}");
        assert!(msg.contains("0.0.0.0"), "{msg}");
    }

    /// `start` never invents an MCP token: settling one is `settle_mcp_token`'s
    /// job, so even a loopback `[mcp]` that reaches `start` without one is
    /// refused rather than served behind a secret nobody was shown.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn start_refuses_an_mcp_listener_without_a_token_even_on_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        for token in [None, Some(String::new())] {
            let mcp = McpConfig {
                enabled: true,
                port: 0,
                token,
                ..Default::default()
            };
            let err = start(
                state.service.clone(),
                &api_cfg(),
                AuthConfig::Token("admin".into()),
                &mcp,
            )
            .await
            .expect_err("no token, no MCP listener");
            assert!(
                matches!(err, StartError::McpUnauthenticatedBind(_)),
                "{err:?}"
            );
        }
    }

    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn a_routable_mcp_bind_with_a_token_serves() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let mut mcp = mcp_cfg("mcp-token");
        mcp.bind = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        let server = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp,
        )
        .await
        .unwrap();
        let port = server.mcp_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/mcp");
        let client = reqwest::Client::new();
        let anon = mcp_post(&client, &url, INIT).send().await.unwrap();
        assert_eq!(anon.status(), 401);
        let ok = mcp_post(&client, &url, INIT)
            .bearer_auth("mcp-token")
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);
    }

    /// Every method on `/mcp` — not just POST — is refused before rmcp sees
    /// it, since anyone on the LAN can reach the port directly.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn every_mcp_method_needs_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let server = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp_cfg("mcp-token"),
        )
        .await
        .unwrap();
        let url = server.mcp_url().unwrap();
        let client = reqwest::Client::new();
        for method in [
            reqwest::Method::GET,
            reqwest::Method::POST,
            reqwest::Method::DELETE,
            reqwest::Method::PUT,
            reqwest::Method::OPTIONS,
        ] {
            let resp = client
                .request(method.clone(), &url)
                .header("Accept", "application/json, text/event-stream")
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), 401, "{method} /mcp without a token");
            let wrong = client
                .request(method.clone(), &url)
                .bearer_auth("admin")
                .send()
                .await
                .unwrap();
            assert_eq!(wrong.status(), 401, "{method} /mcp with the admin token");
        }
    }

    /// A build without the `mcp` feature never listens, whatever the config says.
    #[cfg(not(feature = "mcp"))]
    #[tokio::test]
    async fn without_the_feature_enabled_mcp_does_not_listen() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::handlers::test_support::test_state(&dir);
        let server = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp_cfg("mcp-token"),
        )
        .await
        .unwrap();
        assert!(server.mcp_addr().is_none());
    }

    // --- settle_mcp_token -------------------------------------------------

    #[test]
    fn settling_a_disabled_mcp_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "branch_prefix = \"wt/\"\n").unwrap();
        let mut mcp = McpConfig::default();
        assert!(matches!(
            settle_mcp_token(&mut mcp, &path),
            McpTokenOutcome::Unchanged
        ));
        assert!(mcp.token.is_none());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "branch_prefix = \"wt/\"\n"
        );
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn settling_generates_persists_and_mirrors_a_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[mcp]\nenabled = true\n").unwrap();
        let mut mcp = McpConfig {
            enabled: true,
            ..Default::default()
        };
        assert!(matches!(
            settle_mcp_token(&mut mcp, &path),
            McpTokenOutcome::Persisted
        ));
        let token = mcp.token.clone().expect("mirrored into the config");
        assert_eq!(token.len(), 64);
        let on_disk = claude_commander_core::Config::load_from_path(&path).unwrap();
        assert_eq!(on_disk.mcp.token.as_deref(), Some(token.as_str()));
        assert!(on_disk.mcp.enabled);
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn settling_leaves_an_existing_token_and_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "[mcp]\nenabled = true\ntoken = \"configured\"\n";
        std::fs::write(&path, original).unwrap();
        let mut mcp = mcp_cfg("configured");
        assert!(matches!(
            settle_mcp_token(&mut mcp, &path),
            McpTokenOutcome::Unchanged
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[cfg(feature = "mcp")]
    #[test]
    fn an_unsaveable_token_still_works_for_this_run() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, "").unwrap();
        let mut mcp = McpConfig {
            enabled: true,
            ..Default::default()
        };
        assert!(matches!(
            settle_mcp_token(&mut mcp, &blocker.join("config.toml")),
            McpTokenOutcome::Unsaved(_)
        ));
        assert!(mcp.token.is_some());
    }

    /// Off loopback a token that could not be saved is one nobody can read, so
    /// it must not be kept: left unset, `start` refuses and says why, instead
    /// of guarding a LAN-reachable port with an invisible secret.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn an_unsaveable_token_on_a_routable_bind_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, "").unwrap();
        let mut mcp = McpConfig {
            enabled: true,
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 0,
            ..Default::default()
        };
        assert!(matches!(
            settle_mcp_token(&mut mcp, &blocker.join("config.toml")),
            McpTokenOutcome::Unsaved(_)
        ));
        assert!(mcp.token.is_none(), "an unseen token must not be kept");

        let state = crate::handlers::test_support::test_state(&dir);
        let err = start(
            state.service.clone(),
            &api_cfg(),
            AuthConfig::Token("admin".into()),
            &mcp,
        )
        .await
        .expect_err("no usable token on a routable bind");
        assert!(
            matches!(err, StartError::McpUnauthenticatedBind(_)),
            "{err:?}"
        );
    }

    /// A build that cannot serve MCP must not generate or write a token for it.
    #[cfg(not(feature = "mcp"))]
    #[test]
    fn without_the_feature_settling_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[mcp]\nenabled = true\n").unwrap();
        let mut mcp = McpConfig {
            enabled: true,
            ..Default::default()
        };
        assert!(matches!(
            settle_mcp_token(&mut mcp, &path),
            McpTokenOutcome::Unchanged
        ));
        assert!(mcp.token.is_none());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[mcp]\nenabled = true\n"
        );
    }

    /// The standalone binary serves by `join`ing; if the MCP listener dies,
    /// `join` must return rather than leave a server that silently stopped
    /// serving what the operator enabled.
    #[tokio::test]
    async fn join_returns_when_the_mcp_listener_stops() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let server = EmbeddedServer {
            addr,
            task: Some(tokio::spawn(std::future::pending())),
            mcp: Some(Listener {
                addr,
                task: tokio::spawn(async {}),
            }),
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), server.join())
            .await
            .expect("join must return once the MCP listener has stopped");
    }
}
