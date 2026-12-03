//! The `[mcp]` table: how this machine exposes its sessions to an MCP client.
//!
//! The MCP listener itself lives in `claude-commander-server` (its `mcp`
//! module); this is only the persisted data, and it is in core for the same
//! reason `[server]` is (see [`super::ServerConfig`]):
//! [`ConfigStore::mutate`](super::ConfigStore::mutate) re-serialises the whole
//! [`Config`](super::Config), so a table core does not model is deleted by the
//! next settings edit — which here would mean the MCP bearer token, and with it
//! every connector configured against it.
//!
//! The MCP token is deliberately a *separate* credential from `[server] token`.
//! The admin token drives the whole HTTP API (create, delete, attach, send
//! keys); the MCP token is handed to a third party (an MCP portal, a chat
//! connector), so it must only ever unlock what the MCP listener exposes.

use std::net::{IpAddr, Ipv4Addr};

use serde::{Deserialize, Serialize};

/// The default loopback bind address.
fn default_bind() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

/// The default MCP listen port: near the API's 7878, but its own.
fn default_port() -> u16 {
    7880
}

/// The loopback `Host` values a local MCP client sends. An entry without a
/// port matches any port (rmcp-3.12.1 `host_is_allowed`,
/// `src/transport/streamable_http_server/tower.rs:1100-1113`: a `None` port
/// matches unconditionally).
pub fn default_allowed_hosts() -> Vec<String> {
    ["localhost", "127.0.0.1", "::1"]
        .into_iter()
        .map(String::from)
        .collect()
}

/// MCP settings, persisted as the `[mcp]` table of `config.toml`:
///
/// ```toml
/// [mcp]
/// enabled = true
/// bind = "127.0.0.1"
/// port = 7880
/// token = "..."
/// allowed_hosts = ["localhost", "127.0.0.1", "::1", "commander.example.com"]
/// ```
///
/// Unknown keys are ignored rather than rejected, so a config written for a
/// build with more `[mcp]` settings still loads.
///
/// `Debug` is hand-written to redact `token`, like [`super::ServerConfig`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpConfig {
    /// Run the MCP listener whenever the server runs (the TUI's `--serve` /
    /// `[server] auto_start`, or the standalone server binary). Off by default;
    /// with no server running, nothing listens regardless.
    pub enabled: bool,
    /// Interface to bind. Defaults to loopback.
    pub bind: IpAddr,
    /// Port to listen on. Defaults to `7880` — a separate port from the API, so
    /// a tunnel routed to it cannot reach `/api`, `/ws/attach` or the web UI.
    pub port: u16,
    /// Bearer token MCP clients must present. `None` means one is generated and
    /// written back here on the first run with `enabled = true`. Never the same
    /// value as `[server] token`.
    pub token: Option<String>,
    /// `Host` header values the listener accepts (DNS-rebinding protection).
    /// Defaults to loopback; a reverse proxy or tunnel that forwards its own
    /// hostname must be added here (`"commander.example.com"`, or with a port,
    /// `"commander.example.com:443"`). An empty list falls back to the loopback
    /// default rather than accepting every host.
    pub allowed_hosts: Vec<String>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_bind(),
            port: default_port(),
            token: None,
            allowed_hosts: default_allowed_hosts(),
        }
    }
}

impl McpConfig {
    /// The `Host` allow-list to enforce: the configured one, or the loopback
    /// default when it is empty. Never "allow every host", which is what an
    /// empty list means to the MCP transport (rmcp-3.12.1 `host_is_allowed`,
    /// `src/transport/streamable_http_server/tower.rs:1101-1104`, returns `true`
    /// for an empty list).
    pub fn effective_allowed_hosts(&self) -> Vec<String> {
        if self.allowed_hosts.is_empty() {
            default_allowed_hosts()
        } else {
            self.allowed_hosts.clone()
        }
    }

    /// The port this table shares with `server`, when it is enabled and asks
    /// for the API's own port. The MCP listener exists to be a separate port,
    /// one a tunnel can be pointed at without reaching the API, so the server
    /// refuses to start MCP on it and the settings modal refuses to save it.
    /// Port 0 (ephemeral) on both sides binds two different ports.
    pub fn port_conflict(&self, server: &super::ServerConfig) -> Option<u16> {
        (self.enabled && self.port != 0 && self.port == server.port).then_some(self.port)
    }

    /// Whether this table, enabled, carries `admin` — the token that unlocks
    /// the whole API — as its own. The MCP token is handed to third parties, so
    /// the server refuses to start MCP with the admin token and the settings
    /// modal refuses to save one. `admin` is the token the API actually
    /// enforces (`[server] token`, or one given on the command line); an
    /// absent or empty token on either side is no token and reuses nothing.
    pub fn reuses_admin_token(&self, admin: Option<&str>) -> bool {
        self.enabled
            && matches!(
                (self.token.as_deref(), admin),
                (Some(mcp), Some(admin)) if !mcp.is_empty() && mcp == admin
            )
    }
}

impl std::fmt::Debug for McpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConfig")
            .field("enabled", &self.enabled)
            .field("bind", &self.bind)
            .field("port", &self.port)
            .field(
                "token",
                &self.token.as_ref().map(|_| "<redacted>").unwrap_or("None"),
            )
            .field("allowed_hosts", &self.allowed_hosts)
            .finish()
    }
}

/// Write `token` into the `[mcp]` table of the `config.toml` at `config_path`,
/// preserving the rest of the file. See
/// [`persist_table_token`](super::persist_table_token).
pub fn persist_token(config_path: &std::path::Path, token: &str) -> crate::error::Result<()> {
    super::persist_table_token(config_path, "mcp", token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_off_loopback_7880() {
        let cfg = McpConfig::default();
        assert!(!cfg.enabled, "the MCP listener must be opt-in");
        assert_eq!(cfg.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(cfg.port, 7880);
        assert!(cfg.token.is_none());
        assert_eq!(cfg.allowed_hosts, ["localhost", "127.0.0.1", "::1"]);
    }

    #[test]
    fn debug_redacts_the_token() {
        let cfg = McpConfig {
            token: Some("sekret".into()),
            ..Default::default()
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("sekret"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert!(format!("{:?}", McpConfig::default()).contains("None"));
    }

    #[test]
    fn the_table_parses_with_its_documented_key_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[mcp]\nenabled = true\nbind = \"0.0.0.0\"\nport = 9001\ntoken = \"t\"\n\
             allowed_hosts = [\"cc.example.com\"]\n",
        )
        .unwrap();
        let cfg = super::super::Config::load_from_path(&path).unwrap().mcp;
        assert!(cfg.enabled);
        assert_eq!(cfg.bind.to_string(), "0.0.0.0");
        assert_eq!(cfg.port, 9001);
        assert_eq!(cfg.token.as_deref(), Some("t"));
        assert_eq!(cfg.allowed_hosts, ["cc.example.com"]);
    }

    /// `access` was briefly a key here, before anything read it; a config that
    /// still carries it (any value) must load, not fail the whole file.
    #[test]
    fn a_leftover_access_key_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for access in ["read", "create", "admin"] {
            std::fs::write(
                &path,
                format!("[mcp]\nenabled = true\naccess = \"{access}\"\n"),
            )
            .unwrap();
            let cfg = super::super::Config::load_from_path(&path).unwrap().mcp;
            assert!(cfg.enabled, "{access}");
        }
    }

    /// An empty list means "allow every Host" to the transport (rmcp-3.12.1
    /// `tower.rs:1101-1104`); ours must fail closed instead.
    #[test]
    fn an_empty_host_list_falls_back_to_loopback() {
        let cfg = McpConfig {
            allowed_hosts: Vec::new(),
            ..Default::default()
        };
        assert_eq!(cfg.effective_allowed_hosts(), default_allowed_hosts());
        let custom = McpConfig {
            allowed_hosts: vec!["cc.example.com".into()],
            ..Default::default()
        };
        assert_eq!(custom.effective_allowed_hosts(), ["cc.example.com"]);
    }

    /// The one rule the server's start-up refusal and the settings modal share:
    /// an *enabled* `[mcp]` may not take the API's port, and port 0 (an
    /// ephemeral bind on each side) never collides.
    #[test]
    fn port_conflict_is_an_enabled_mcp_on_the_server_port() {
        let server = super::super::ServerConfig {
            port: 7878,
            ..Default::default()
        };
        let mcp = |enabled, port| McpConfig {
            enabled,
            port,
            ..Default::default()
        };
        assert_eq!(mcp(true, 7878).port_conflict(&server), Some(7878));
        assert_eq!(mcp(true, 7880).port_conflict(&server), None);
        assert_eq!(
            mcp(false, 7878).port_conflict(&server),
            None,
            "a disabled [mcp] binds nothing, so it conflicts with nothing"
        );
        let ephemeral = super::super::ServerConfig {
            port: 0,
            ..Default::default()
        };
        assert_eq!(mcp(true, 0).port_conflict(&ephemeral), None);
    }

    /// The token rule the server's start-up refusal and the settings modal
    /// share: an *enabled* `[mcp]` may not carry the admin token. An empty or
    /// absent token on either side is no token, so it reuses nothing.
    #[test]
    fn reuses_admin_token_is_an_enabled_mcp_holding_the_admin_token() {
        let mcp = |enabled, token: Option<&str>| McpConfig {
            enabled,
            token: token.map(String::from),
            ..Default::default()
        };
        assert!(mcp(true, Some("t")).reuses_admin_token(Some("t")));
        assert!(!mcp(true, Some("t")).reuses_admin_token(Some("u")));
        assert!(!mcp(true, Some("t")).reuses_admin_token(None));
        assert!(!mcp(true, None).reuses_admin_token(Some("t")));
        assert!(!mcp(true, Some("")).reuses_admin_token(Some("")));
        assert!(
            !mcp(false, Some("t")).reuses_admin_token(Some("t")),
            "a disabled [mcp] serves nothing, so its token unlocks nothing"
        );
    }

    #[test]
    fn persist_token_writes_the_mcp_table_and_leaves_server_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# keep me\n[server]\ntoken = \"admin\"\n\n[mcp]\nenabled = true\n",
        )
        .unwrap();

        persist_token(&path, "mcp-token").unwrap();

        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("# keep me"), "{after}");
        let cfg = super::super::Config::load_from_path(&path).unwrap();
        assert_eq!(cfg.mcp.token.as_deref(), Some("mcp-token"));
        assert!(cfg.mcp.enabled);
        assert_eq!(cfg.server.token.as_deref(), Some("admin"));
    }
}
