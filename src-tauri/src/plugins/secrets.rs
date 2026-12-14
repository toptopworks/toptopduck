//! The one keychain dispatch for MCP secret faces (ADR-0161): env and
//! header placeholders route to their keyring accounts; a `Field`
//! placeholder never routes to the keychain -- a credential-shaped field
//! variable is refused earlier by shape, so every operation here treats it
//! as a no-op.

use crate::mcp::config::McpServerId;
use crate::mcp::secrets::{get_mcp_header_secret, get_mcp_secret};
use crate::provider::live_config::LiveProviderConfig;

use super::model::PluginMcpConfigFace;

/// `Err` is a real keychain failure (ADR-0029 trust root): aborting the write
/// beats recording "no previous value", which a later undo would act on by
/// clearing a secret it never owned.
pub(crate) fn read_secret(
    live: &LiveProviderConfig,
    id: &McpServerId,
    face: PluginMcpConfigFace,
    key: &str,
) -> Result<Option<String>, String> {
    match face {
        PluginMcpConfigFace::Env => get_mcp_secret(live.keychain(), id, key),
        PluginMcpConfigFace::Header => get_mcp_header_secret(live.keychain(), id, key),
        PluginMcpConfigFace::Field => Ok(None),
    }
}

pub(crate) fn write_secret(
    live: &LiveProviderConfig,
    id: &McpServerId,
    face: PluginMcpConfigFace,
    key: &str,
    value: &str,
) -> Result<(), String> {
    match face {
        PluginMcpConfigFace::Env => live.set_mcp_secret(id, key, value),
        PluginMcpConfigFace::Header => live.set_mcp_header_secret(id, key, value),
        // Field placeholders never route to the keychain (refused earlier by
        // shape when credential-like); keep the arm rather than a wildcard
        // so a future face must decide.
        PluginMcpConfigFace::Field => Ok(()),
    }
}

pub(crate) fn clear_secret(
    live: &LiveProviderConfig,
    id: &McpServerId,
    face: PluginMcpConfigFace,
    key: &str,
) -> Result<(), String> {
    match face {
        PluginMcpConfigFace::Env => live.clear_mcp_secret(id, key),
        PluginMcpConfigFace::Header => live.clear_mcp_header_secret(id, key),
        PluginMcpConfigFace::Field => Ok(()),
    }
}
