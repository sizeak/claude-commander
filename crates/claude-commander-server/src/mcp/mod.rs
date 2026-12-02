//! The MCP listener: Commander's sessions as tools for an MCP client.
//!
//! The primary client is Claude (the app, including voice) through a custom
//! connector, usually behind an MCP portal and a tunnel — see `docs/mcp.md`.
//! Claude Code over HTTP works too.
//!
//! Deliberately a **separate listener** from the API, serving nothing but
//! `/mcp`: a tunnel routed to this port cannot reach `/api`, `/ws/attach` or the
//! web UI however its paths are rewritten. It has its own bearer token (`[mcp]
//! token`, never the admin one), checked by the same constant-time middleware as
//! `/api` ([`crate::auth::require_bearer`]) in front of the rmcp service.
//!
//! The transport is rmcp's Streamable HTTP in stateless JSON mode: no session
//! ids, no SSE keep-alive, one JSON response per POST. That survives a proxy's
//! idle-connection cut (Cloudflare's is ~100 s) and needs no sticky routing.
//!
//! Started and stopped by [`crate::embed::start`] alongside the API, never on
//! its own: with no server running, nothing listens.

pub mod format;
pub mod resolve;
pub mod tools;

use std::sync::Arc;

use axum::{Router, middleware::from_fn_with_state};
use claude_commander_core::api::CommanderService;
use claude_commander_core::config::McpConfig;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};

use crate::auth::{AuthConfig, require_bearer};
use crate::embed::MCP_PATH;
use tools::CommanderMcp;

/// Build the MCP listener's router: `/mcp` behind bearer auth, nothing else.
///
/// `Router::layer` (not `route_layer`) on purpose, so an unauthenticated probe
/// of any other path gets the same 401 as `/mcp` rather than a 404 that
/// confirms what is listening.
pub fn router(service: CommanderService, cfg: &McpConfig, auth: AuthConfig) -> Router {
    let handler = CommanderMcp::new(service);
    let transport = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_allowed_hosts(cfg.effective_allowed_hosts());
    let mcp = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(NeverSessionManager::default()),
        transport,
    );
    Router::new()
        .route_service(MCP_PATH, mcp)
        .layer(from_fn_with_state(Arc::new(auth), require_bearer))
}
