//! MCP server secret storage in the OS keychain (ADR-0029/0076, issue #301).
//!
//! A configured MCP server's NON-SECRET env values ride in
//! [`crate::mcp::config::McpServerConfig::env`]; a SECRET env value (API token,
//! password) lives in the OS keychain under `mcp-<server_id>-<env_key>` -- one
//! OS entry per server + env name, so two servers both needing `API_KEY` never
//! collide. The account-format helper pins the scheme; the set/get/clear thin
//! wrappers over [`KeychainStore`]'s generic accessors keep the keychain
//! mechanics in one place (DRY) and this module purely MCP-flavored.
//!
//! The set/clear pair is wired to IPC (issue #301 slice B); `get_mcp_secret` is
//! Rust-internal -- the gateway (later slice) reads it per spawn to inject the
//! secret into the server's env, and the value never crosses IPC back out
//! (ADR-0029 invariant 3, same one-shot contract as the provider API key).

use crate::mcp::client::SecretEnv;
use crate::mcp::config::{McpServerConfig, McpServerId};
use crate::provider::keychain::KeychainStore;

/// The keychain account prefix for an MCP server secret (issue #301). Pairs with
/// the per-profile `key-` prefix in [`crate::provider::keychain`]: both live
/// under the same SERVICE, distinguished by prefix so a server id that happens
/// to look like a profile id never collides with a provider key slot.
const MCP_ACCOUNT_PREFIX: &str = "mcp-";

/// The keychain account for one MCP server secret: `mcp-<server_id>-<env_key>`
/// (issue #301, ADR-0076). The id is opaque ([`McpServerId`]); the env_key is
/// the env variable name the gateway injects at spawn (e.g. `API_KEY`). The
/// account is a lookup key, never parsed back, so dashes in the id or env_key
/// are harmless.
pub fn mcp_account(id: &McpServerId, env_key: &str) -> String {
    format!("{MCP_ACCOUNT_PREFIX}{id}-{env_key}")
}

/// The keychain account for one MCP server request-header secret:
/// `mcp-<server_id>-header-<header_name>` (issue #901) -- the header-face
/// counterpart of [`mcp_account`]. The explicit `header-` infix keeps a
/// header named like an env key (`X-API-KEY`) from colliding with that env
/// key's own account on the same server.
pub fn mcp_header_account(id: &McpServerId, header_name: &str) -> String {
    format!("{MCP_ACCOUNT_PREFIX}{id}-{HEADER_ACCOUNT_INFIX}{header_name}")
}

/// The env-key name whose account would collide with the OAuth record
/// (ADR-0166 Decision 5): `mcp_account(id, "oauth")` is byte-identical to
/// [`mcp_oauth_account`]. The upsert boundary refuses this env key so the
/// two credential faces never overwrite each other.
pub const OAUTH_ENV_KEY: &str = "oauth";

/// The keychain account holding one MCP server's OAuth record (ADR-0166
/// Decision 5, issue #1868): `mcp-<server_id>-oauth`. The single account
/// stores credentials, cached metadata, client registration and the bound
/// server URL as one JSON document; the OAuth domain owns its shape.
pub fn mcp_oauth_account(id: &McpServerId) -> String {
    format!("{MCP_ACCOUNT_PREFIX}{id}-{OAUTH_ENV_KEY}")
}

/// The infix `mcp_header_account` embeds between the server id and the
/// header name. Rule 6 of the upsert validation refuses `keychain_env_keys`
/// names starting with this literal (config.rs, issue #904): an env key's
/// account is byte-identical to the same-suffixed header secret's, so the
/// reservation must track the account format -- one constant, both sites,
/// so the guard cannot drift from what it protects.
pub(crate) const HEADER_ACCOUNT_INFIX: &str = "header-";

/// Store one MCP server secret (ADR-0029 frontend-to-Rust one-shot). Thereafter
/// the value never crosses IPC back out; the gateway (later slice) reads it per
/// spawn via [`get_mcp_secret`].
pub fn set_mcp_secret(
    store: &KeychainStore,
    id: &McpServerId,
    env_key: &str,
    value: &str,
) -> Result<(), String> {
    store.set_secret(&mcp_account(id, env_key), value)
}

/// Read one MCP server secret: `Ok(None)` when nothing is stored, `Err` when the
/// OS keychain read failed (ADR-0029 trust root). Rust-internal -- the gateway
/// calls this at spawn; the value never crosses IPC.
pub fn get_mcp_secret(
    store: &KeychainStore,
    id: &McpServerId,
    env_key: &str,
) -> Result<Option<String>, String> {
    store.get_secret(&mcp_account(id, env_key))
}

/// Remove one MCP server secret (idempotent: a missing entry is success). The
/// trust-root rule applies (ADR-0029): a real keychain error surfaces rather
/// than reading as "removed" while the value still sits in the keyring.
pub fn clear_mcp_secret(
    store: &KeychainStore,
    id: &McpServerId,
    env_key: &str,
) -> Result<(), String> {
    store.clear_secret(&mcp_account(id, env_key))
}

/// Store one MCP server request-header secret (issue #901, the header-face
/// counterpart of [`set_mcp_secret`]). Same one-shot ADR-0029 contract: the
/// value never crosses IPC back out; the client reads it at connect time.
pub fn set_mcp_header_secret(
    store: &KeychainStore,
    id: &McpServerId,
    header_name: &str,
    value: &str,
) -> Result<(), String> {
    store.set_secret(&mcp_header_account(id, header_name), value)
}

/// Read one MCP server request-header secret (issue #901). `Ok(None)` when
/// nothing is stored, `Err` on an OS keychain read failure (ADR-0029 trust
/// root). Rust-internal: the aggregator / probe read it at connect time.
pub fn get_mcp_header_secret(
    store: &KeychainStore,
    id: &McpServerId,
    header_name: &str,
) -> Result<Option<String>, String> {
    store.get_secret(&mcp_header_account(id, header_name))
}

/// Remove one MCP server request-header secret (idempotent). Same trust-root
/// rule as [`clear_mcp_secret`]: a real keychain error surfaces.
pub fn clear_mcp_header_secret(
    store: &KeychainStore,
    id: &McpServerId,
    header_name: &str,
) -> Result<(), String> {
    store.clear_secret(&mcp_header_account(id, header_name))
}

/// Read every secret env value for one server from the keychain (ADR-0029). A
/// missing entry contributes nothing; a keychain read error for one env key is
/// logged + skipped so a single OS keychain fault does not brick the whole
/// server (the server may still operate without that secret, and bricking it
/// would let an OS keychain glitch take down the whole tool table).
pub(crate) fn collect_secrets(
    keychain: &KeychainStore,
    server: &McpServerConfig,
) -> Vec<SecretEnv> {
    server
        .keychain_env_keys
        .iter()
        .filter_map(
            |env_key| match get_mcp_secret(keychain, &server.id, env_key) {
                Ok(Some(value)) => Some((env_key.clone(), value)),
                Ok(None) => None,
                Err(e) => {
                    log::warn!(
                        target: "toptopduck::mcp",
                        "MCP server {} keychain read for {} failed, skipping secret: {e}",
                        server.id,
                        env_key
                    );
                    None
                }
            },
        )
        .collect()
}

/// Read every secret request-header value for one server from the keychain
/// (issue #901) -- the header-face counterpart of [`collect_secrets`], with
/// the same per-entry fault isolation (a missing entry contributes nothing;
/// one OS keychain fault skips that header, not the server).
pub(crate) fn collect_header_secrets(
    keychain: &KeychainStore,
    server: &McpServerConfig,
) -> Vec<SecretEnv> {
    server
        .keychain_header_keys
        .iter()
        .filter_map(
            |name| match get_mcp_header_secret(keychain, &server.id, name) {
                Ok(Some(value)) => Some((name.clone(), value)),
                Ok(None) => None,
                Err(e) => {
                    log::warn!(
                        target: "toptopduck::mcp",
                        "MCP server {} keychain read for header {} failed, skipping: {e}",
                        server.id,
                        name
                    );
                    None
                }
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_account_format_is_prefix_id_env_key() {
        // The account is `mcp-<id>-<env_key>`: prefix + server id + env name,
        // dash-separated. The id is opaque (a uuid v4 simple form at mint time,
        // but the format does not assume it); the env_key is the env var name.
        let id = McpServerId("abc123".into());
        assert_eq!(mcp_account(&id, "API_KEY"), "mcp-abc123-API_KEY");
    }

    #[test]
    fn mcp_header_account_carries_the_header_infix() {
        // The header-face account is `mcp-<id>-header-<name>`: the explicit
        // `header-` infix keeps a header named like an env key from sharing
        // that env key's account (issue #901).
        let id = McpServerId("abc123".into());
        assert_eq!(
            mcp_header_account(&id, "X-API-KEY"),
            "mcp-abc123-header-X-API-KEY"
        );
        // The collision rule 6 refuses, restated as the derived identity the
        // rule protects (issue #904): an env key literally named with the
        // infix mints the header secret's exact account.
        assert_eq!(
            mcp_account(&id, &format!("{HEADER_ACCOUNT_INFIX}X")),
            mcp_header_account(&id, "X")
        );
        assert_ne!(
            mcp_header_account(&id, "X-API-KEY"),
            mcp_account(&id, "X-API-KEY"),
            "a header name never collides with the same-named env key's account"
        );
    }

    #[test]
    fn mcp_oauth_account_is_prefix_id_oauth() {
        let id = McpServerId("abc123".into());
        assert_eq!(mcp_oauth_account(&id), "mcp-abc123-oauth");
        assert_eq!(
            mcp_oauth_account(&id),
            mcp_account(&id, OAUTH_ENV_KEY),
            "the reserved env key is the account collision the upsert rule refuses"
        );
    }

    #[test]
    fn mcp_account_distinguishes_servers_and_env_keys() {
        // Two servers both needing API_KEY get distinct accounts; one server
        // needing two secrets gets distinct accounts. The prefix keeps an MCP
        // secret out of the provider key slot (`key-<id>`).
        let s1 = McpServerId("server-one".into());
        let s2 = McpServerId("server-two".into());
        assert_ne!(
            mcp_account(&s1, "API_KEY"),
            mcp_account(&s2, "API_KEY"),
            "distinct servers -> distinct accounts"
        );
        assert_ne!(
            mcp_account(&s1, "API_KEY"),
            mcp_account(&s1, "OTHER_KEY"),
            "distinct env keys -> distinct accounts"
        );
        assert!(
            !mcp_account(&s1, "API_KEY").starts_with("key-"),
            "MCP accounts do not collide with provider key slots"
        );
    }
}
