//! Server configuration *policy*: the no-auth bind guard.
//!
//! The persisted shape — the `[server]` table of `config.toml` — is
//! [`claude_commander_core::config::ServerConfig`], not a type of this crate's.
//! It moved into core so that `ConfigStore`, which persists by re-serialising the
//! whole `Config`, stops deleting a table it does not model, and so the TUI's
//! settings UI can edit it without depending on this crate. See that type's
//! module docs for the full reasoning.
//!
//! The dependency direction is unchanged (server → core, never the reverse).
//! The `CC_SERVER_*` environment layer is core's too
//! ([`ServerConfig::with_env_overrides`]), since the TUI's settings modal must
//! check MCP conflicts against what the server will actually run with. What
//! stays here is the refusal to run unauthenticated on a routable address
//! ([`check_no_auth_bind`]).
//!
//! [`ServerConfig::with_env_overrides`]: claude_commander_core::config::ServerConfig::with_env_overrides

use std::net::IpAddr;

/// Reject the dangerous `--allow-no-auth` on a non-loopback bind.
///
/// Disabling authentication is only ever safe on a loopback interface; on any
/// routable address it would expose an unauthenticated session-control API to
/// the network. Returns `Err` with an operator-facing message when
/// `allow_no_auth` is set against a non-loopback `bind`; `Ok` otherwise
/// (loopback + no-auth, or any bind with a token).
pub fn check_no_auth_bind(bind: IpAddr, allow_no_auth: bool) -> Result<(), String> {
    if allow_no_auth && !bind.is_loopback() {
        Err(format!(
            "--allow-no-auth refuses to run on non-loopback bind {bind}: an unauthenticated \
             API would be exposed to the network. Bind to a loopback address (127.0.0.1 / ::1) \
             or configure a token instead."
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn no_auth_on_loopback_is_ok() {
        assert!(check_no_auth_bind(IpAddr::V4(Ipv4Addr::LOCALHOST), true).is_ok());
        assert!(check_no_auth_bind(IpAddr::V6(Ipv6Addr::LOCALHOST), true).is_ok());
    }

    #[test]
    fn no_auth_on_non_loopback_is_rejected() {
        let err = check_no_auth_bind(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), true)
            .expect_err("0.0.0.0 + --allow-no-auth must be rejected");
        assert!(
            err.contains("loopback"),
            "message should explain why: {err}"
        );
    }

    #[test]
    fn token_on_non_loopback_is_ok() {
        // No `--allow-no-auth` → a token is in force, so any bind is allowed.
        assert!(check_no_auth_bind(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)), false).is_ok());
    }
}
