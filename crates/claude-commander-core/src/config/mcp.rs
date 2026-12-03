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

/// What an MCP client may do.
///
/// Only [`McpAccess::Read`] has any behaviour today; `create` is accepted so a
/// config written for the session-creating tools parses, and until those tools
/// exist it grants exactly what `read` does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpAccess {
    /// Read-only tools: status, session lists, pane output, diffs.
    #[default]
    Read,
    /// Read tools plus creating/restarting/killing sessions.
    Create,
}

impl std::fmt::Display for McpAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Read => "read",
            Self::Create => "create",
        })
    }
}

impl std::str::FromStr for McpAccess {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read" => Ok(Self::Read),
            "create" => Ok(Self::Create),
            other => Err(format!("unknown MCP access level `{other}` (read, create)")),
        }
    }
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
/// access = "read"
/// ```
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
    /// Which tools are exposed. Defaults to read-only.
    pub access: McpAccess,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_bind(),
            port: default_port(),
            token: None,
            allowed_hosts: default_allowed_hosts(),
            access: McpAccess::default(),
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
            .field("access", &self.access)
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
    fn defaults_are_off_loopback_7880_read_only() {
        let cfg = McpConfig::default();
        assert!(!cfg.enabled, "the MCP listener must be opt-in");
        assert_eq!(cfg.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(cfg.port, 7880);
        assert!(cfg.token.is_none());
        assert_eq!(cfg.allowed_hosts, ["localhost", "127.0.0.1", "::1"]);
        assert_eq!(cfg.access, McpAccess::Read);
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
             allowed_hosts = [\"cc.example.com\"]\naccess = \"create\"\n",
        )
        .unwrap();
        let cfg = super::super::Config::load_from_path(&path).unwrap().mcp;
        assert!(cfg.enabled);
        assert_eq!(cfg.bind.to_string(), "0.0.0.0");
        assert_eq!(cfg.port, 9001);
        assert_eq!(cfg.token.as_deref(), Some("t"));
        assert_eq!(cfg.allowed_hosts, ["cc.example.com"]);
        assert_eq!(cfg.access, McpAccess::Create);
    }

    #[test]
    fn an_unknown_access_level_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[mcp]\naccess = \"admin\"\n").unwrap();
        assert!(super::super::Config::load_from_path(&path).is_err());
        assert!("admin".parse::<McpAccess>().is_err());
        assert_eq!(" Create ".parse::<McpAccess>(), Ok(McpAccess::Create));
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
