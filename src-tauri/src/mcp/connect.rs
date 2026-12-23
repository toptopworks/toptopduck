//! One MCP server connect: request preparation, bounded connect, and probe
//! result orchestration (issue #1880).
//!
//! The turn gateway ([`crate::mcp::aggregator`]) and the settings probe both
//! connect one configured server the same way -- resolve keychain secret env /
//! header values, assemble a [`ConnectRequest`], run the bounded connect
//! under a deadline, and project the tool list. This module owns that single
//! path so neither caller hand-assembles the request or its own timeout
//! policy; [`crate::mcp::client::connect_bounded`] stays the transport-level
//! building block.
//!
//! Two deadlines share the same per-call override
//! ([`McpServerConfig::timeout_ms`]) with different defaults: the turn's
//! [`turn_deadline`] (120 s) and the probe's [`probe_deadline`] (30 s).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::mcp::client::{
    connect_bounded, merged_headers, ClientError, ConnectRequest, KillSlot, TransportClient,
};
use crate::mcp::config::{McpServerConfig, McpTransport};
use crate::mcp::oauth::{McpAuthMode, McpAuthStatus, OAuthBinding, SecretStore};
use crate::mcp::secrets::{collect_header_secrets, collect_secrets};
use crate::provider::keychain::KeychainStore;

/// The gateway's default per-call timeout (issue #889): the connect phase
/// (initialize handshake + tools/list) shares ONE budget per server, and
/// each `tools/call` gets its own, unless [`McpServerConfig::timeout_ms`]
/// overrides either. Same order as the whole-turn wall clock ADR-0115
/// retired -- under the freeze semantics this bounds ONE phase or call, not
/// the turn: a call that outlives its budget is killed and the server is
/// unavailable for the rest of the turn (a minutes-long single call does
/// NOT fit under the default cap).
pub(crate) const DEFAULT_MCP_TIMEOUT_MS: u32 = 120_000;

/// Default probe deadline when [`McpServerConfig::timeout_ms`] is `None`
/// (issue #392). Generous enough for a well-behaved stdio server's spawn +
/// initialize + tools/list cycle on a cold start.
const PROBE_DEFAULT_TIMEOUT_MS: u32 = 30_000;

/// Everything one connect needs besides the server config (issue #1880).
pub struct ConnectDeps<'a> {
    /// OS keychain holding the server's secret env / header values.
    pub keychain: &'a KeychainStore,
    /// Optional OAuth secret store: Streamable HTTP servers without a static
    /// `Authorization` header connect through the SDK's `AuthClient`
    /// (ADR-0166 Decision 4). `None` keeps the plain static path.
    pub oauth_store: Option<Arc<dyn SecretStore>>,
}

/// Per-call knobs for [`connect_server`] (issue #1880): the caller owns the
/// deadline, kill slot (the aggregator pre-registers it with its cancel
/// watcher), and session tool-output dir.
pub(crate) struct ConnectOptions {
    pub deadline: Duration,
    pub kill_slot: Option<KillSlot>,
    pub tool_output_dir: Option<String>,
}

/// Resolve a server's per-call deadline (issue #889):
/// [`McpServerConfig::timeout_ms`] overrides the gateway default; `None`
/// (or a config written before the field existed) falls back to
/// [`DEFAULT_MCP_TIMEOUT_MS`]. The value is NOT validated here -- a 0
/// surfaces as an immediate gateway fault at call time (a 0 ms budget
/// expires at once), while a huge value simply removes the cap; neither is
/// a config reject.
pub(crate) fn turn_deadline(config: &McpServerConfig) -> Duration {
    Duration::from_millis(config.timeout_ms.unwrap_or(DEFAULT_MCP_TIMEOUT_MS) as u64)
}

/// Resolve a server's probe deadline (issue #392): same override rule as
/// [`turn_deadline`], with the probe's shorter 30 s default.
fn probe_deadline(config: &McpServerConfig) -> Duration {
    Duration::from_millis(config.timeout_ms.unwrap_or(PROBE_DEFAULT_TIMEOUT_MS) as u64)
}

/// The single connect entry for a configured MCP server (issue #1880):
/// resolves secret env / header values from the keychain, assembles the
/// [`ConnectRequest`], and runs [`connect_bounded`] under `options.deadline`.
pub(crate) fn connect_server(
    config: &McpServerConfig,
    deps: &ConnectDeps,
    options: ConnectOptions,
) -> Result<(TransportClient, Vec<Value>), ClientError> {
    let request = ConnectRequest {
        secrets: collect_secrets(deps.keychain, config),
        header_secrets: collect_header_secrets(deps.keychain, config),
        tool_output_dir: options.tool_output_dir,
        kill_slot: options.kill_slot,
        oauth_store: deps.oauth_store.clone(),
    };
    connect_bounded(config, request, options.deadline)
}

/// The merged static + keychain-secret request headers for an HTTP transport
/// (issue #1880), used by the OAuth sign-in flow; the connect path reaches
/// the same merge through [`crate::mcp::client::merged_headers`]. Stdio
/// transports carry no request headers (empty map).
pub(crate) fn http_headers(
    config: &McpServerConfig,
    keychain: &KeychainStore,
) -> BTreeMap<String, String> {
    match &config.transport {
        McpTransport::Http { headers, .. } => {
            let header_secrets = collect_header_secrets(keychain, config);
            merged_headers(headers, &header_secrets)
        }
        McpTransport::Stdio { .. } => BTreeMap::new(),
    }
}

/// One tool entry a connected server advertised, projected to just the fields
/// the UI needs (issue #387). The full `{name, description, inputSchema}` entry
/// stays in [`crate::mcp::aggregator::AggregatedServer`] for gateway routing;
/// this is the lean view for `probe_mcp_server` + the aggregator's connect
/// outcomes.
#[derive(Debug, Clone, serde::Serialize)]
pub struct McpToolInfo {
    /// The server-native tool name (no `mcp__<slug>__` prefix -- the raw name
    /// the server reported at `tools/list`).
    pub name: String,
    /// The human-readable description the server reported (`""` when the server
    /// omitted it).
    pub description: String,
}

/// Project a raw `tools/list` entry's `{name, description}` into
/// [`McpToolInfo`]. Missing `name` skips the entry (malformed); missing
/// `description` degrades to empty string (the server may legitimately omit it).
pub(crate) fn extract_tool_info(tools: &[Value]) -> Vec<McpToolInfo> {
    tools
        .iter()
        .filter_map(|t| {
            let name = t.get("name")?.as_str()?.to_string();
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some(McpToolInfo { name, description })
        })
        .collect()
}

/// The result of a manual connection probe (issue #387). The settings page's
/// per-row Test button triggers this: spawn the server, initialize, list tools,
/// teardown, and return the outcome so the status dot + expandable tool list
/// update without a full turn. Mirrors the shape the per-turn aggregator
/// produces but is a standalone global IPC (not session-scoped).
#[derive(Debug, Clone, serde::Serialize)]
pub struct McpProbeResult {
    /// Whether the spawn + initialize + tools/list cycle succeeded.
    pub connected: bool,
    /// The tools the server advertised (name + description only; empty when not
    /// connected).
    pub tools: Vec<McpToolInfo>,
    /// The error message when `connected: false` (`None` on success).
    pub error: Option<String>,
    /// Typed OAuth authorization state (issue #1868): present only when the
    /// server takes part in OAuth (omitted from the wire when absent, so
    /// static/stdio probe payloads keep their existing shape).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_status: Option<McpAuthStatus>,
}

/// Probe one configured server end to end (issue #1880): bounded connect
/// under [`probe_deadline`], projected to [`McpProbeResult`], then OAuth
/// auth-status enrichment. Failure and timeout both land as
/// `connected: false` (never an `Err`).
pub fn probe(config: &McpServerConfig, deps: &ConnectDeps) -> McpProbeResult {
    let options = ConnectOptions {
        deadline: probe_deadline(config),
        kill_slot: None,
        tool_output_dir: None,
    };
    let outcome = connect_server(config, deps, options).map(|(_client, tools)| tools);
    let mut result = probe_result_from_outcome(outcome, config.id.as_str());
    enrich_auth_status(&mut result, config, deps.oauth_store.as_ref());
    result
}

/// Layer the OAuth-aware auth-status enrichment onto a probe result (issue
/// #1868 / #1880): an `AuthorizationRequired` error already carries its typed
/// status; a connected OAuth server reports its success status; a failed
/// OAuth server falls back to the stored status.
fn enrich_auth_status(
    result: &mut McpProbeResult,
    config: &McpServerConfig,
    oauth_store: Option<&Arc<dyn SecretStore>>,
) {
    if result.auth_status.is_some() {
        return;
    }
    result.auth_status = if result.connected {
        match (McpAuthMode::of(config), oauth_store) {
            (McpAuthMode::Oauth(url), Some(store)) => {
                OAuthBinding::new(Arc::clone(store), config.id.clone(), url.to_string())
                    .success_status()
                    .ok()
                    .flatten()
            }
            _ => None,
        }
    } else {
        oauth_store.and_then(|store| probe_stored_status(Arc::clone(store), config))
    };
}

/// Map a panic / join failure from the probe's blocking thread to the
/// disconnected result shape (the `spawn_blocking` boundary in `commands`),
/// running the same auth-status enrichment as [`probe`]'s failure path.
pub(crate) fn probe_join_error(
    config: &McpServerConfig,
    deps: &ConnectDeps,
    error: impl std::fmt::Display,
) -> McpProbeResult {
    let mut result = probe_result_from_outcome(
        Err(ClientError::Transport(error.to_string())),
        config.id.as_str(),
    );
    enrich_auth_status(&mut result, config, deps.oauth_store.as_ref());
    result
}

/// Map a bounded probe outcome to an [`McpProbeResult`]. `connect_bounded`
/// returns tools on success or a typed error (timeout included); this helper
/// maps the three outcomes (success / timeout / error) to the probe shape and
/// the OAuth-aware callers layer the stored-status enrichment on top.
fn probe_result_from_outcome(
    outcome: Result<Vec<Value>, ClientError>,
    server_id: &str,
) -> McpProbeResult {
    match outcome {
        Ok(tools) => McpProbeResult {
            connected: true,
            tools: extract_tool_info(&tools),
            error: None,
            auth_status: None,
        },
        Err(ClientError::Timeout { timeout_ms, .. }) => {
            log::warn!(
                target: "toptopduck::mcp",
                "probe for server {server_id} timed out after {timeout_ms} ms"
            );
            McpProbeResult {
                connected: false,
                tools: Vec::new(),
                error: Some(format!("probe timed out after {timeout_ms} ms")),
                auth_status: None,
            }
        }
        Err(e) => {
            let auth_status = match &e {
                ClientError::AuthorizationRequired { status } => Some(status.clone()),
                _ => None,
            };
            log::warn!(target: "toptopduck::mcp", "probe for server {server_id} failed: {e}");
            McpProbeResult {
                connected: false,
                tools: Vec::new(),
                error: Some(e.to_string()),
                auth_status,
            }
        }
    }
}

fn probe_stored_status(
    store: Arc<dyn SecretStore>,
    server: &McpServerConfig,
) -> Option<McpAuthStatus> {
    let url = match McpAuthMode::of(server) {
        McpAuthMode::Oauth(url) => url,
        _ => return None,
    };
    let binding = OAuthBinding::new(store, server.id.clone(), url.to_string());
    match binding.status() {
        Ok(status) => status,
        Err(e) => {
            log::warn!(
                target: "toptopduck::mcp",
                "probe status read for server {} failed: {e}",
                server.id
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::McpServerId;
    use serde_json::json;

    // --- turn_deadline / probe_deadline (issue #889 / #392 / #1880) -----------

    fn timeout_config(timeout_ms: Option<u32>) -> McpServerConfig {
        McpServerConfig {
            id: McpServerId("t".into()),
            display_name: "T".into(),
            transport: McpTransport::stdio("unused", Vec::new()),
            env: Default::default(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms,
            enabled: true,
        }
    }

    /// `None` (unset / pre-field legacy config) falls back to the gateway
    /// default; `Some` overrides verbatim -- a 0 surfaces as an immediate
    /// gateway fault at call time (a 0 ms budget expires at once) and a
    /// huge value simply removes the cap; neither is a config reject, so
    /// 0 resolves to a 0 ms budget unparsed.
    #[test]
    fn turn_deadline_none_defaults_some_overrides_verbatim() {
        assert_eq!(
            turn_deadline(&timeout_config(None)),
            Duration::from_millis(DEFAULT_MCP_TIMEOUT_MS as u64),
            "None -> the 120s gateway default"
        );
        assert_eq!(
            turn_deadline(&timeout_config(Some(500))),
            Duration::from_millis(500),
            "Some overrides verbatim"
        );
        assert_eq!(
            turn_deadline(&timeout_config(Some(0))),
            Duration::from_millis(0),
            "0 passes through as the gateway-fault budget (no config-layer reject)"
        );
    }

    #[test]
    fn probe_deadline_none_defaults_some_overrides_verbatim() {
        assert_eq!(
            probe_deadline(&timeout_config(None)),
            Duration::from_millis(PROBE_DEFAULT_TIMEOUT_MS as u64),
            "None -> the 30s probe default"
        );
        assert_eq!(
            probe_deadline(&timeout_config(Some(500))),
            Duration::from_millis(500),
            "Some overrides verbatim"
        );
        assert_eq!(
            probe_deadline(&timeout_config(Some(0))),
            Duration::from_millis(0),
            "0 passes through (no config-layer reject)"
        );
    }

    // --- http_headers (issue #1880) -------------------------------------------

    /// `http_headers` passes the configured static headers through (and a
    /// declared but unset keychain header contributes nothing). The merge /
    /// override rule itself lives in the shared `merged_headers` helper, pinned
    /// directly below: the keyring mock cannot persist a value for a later
    /// read, so the secret side is injected as resolved pairs.
    #[test]
    fn http_headers_keeps_static_headers_and_skips_missing_secrets() {
        let store = KeychainStore::new();
        let mut config = timeout_config(None);
        config.id = McpServerId("http-headers-test".into());
        config.transport = McpTransport::Http {
            url: "https://example.test/mcp".into(),
            headers: BTreeMap::from([
                ("X-Client".into(), "static".into()),
                ("Authorization".into(), "Bearer static".into()),
            ]),
        };
        config.keychain_header_keys = vec!["X-Missing".into()];

        let headers = http_headers(&config, &store);
        assert_eq!(headers.get("X-Client").map(String::as_str), Some("static"));
        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("Bearer static")
        );
        assert!(
            !headers.contains_key("X-Missing"),
            "an unset keychain header contributes nothing"
        );
    }

    #[test]
    fn http_headers_for_stdio_is_empty() {
        let store = KeychainStore::new();
        let config = timeout_config(None);
        assert!(http_headers(&config, &store).is_empty());
    }

    // --- probe_result_from_outcome (issue #392) ------------------------------

    #[test]
    fn probe_outcome_success_maps_to_connected_with_tools() {
        let tools = vec![json!({"name": "echo", "description": "d"})];
        let result = probe_result_from_outcome(Ok(tools), "srv");
        assert!(result.connected);
        assert!(result.error.is_none());
        assert_eq!(result.tools.len(), 1);
    }

    #[test]
    fn probe_outcome_error_maps_to_disconnected_with_message() {
        let result = probe_result_from_outcome(
            Err(ClientError::Transport("handshake failed".to_string())),
            "srv",
        );
        assert!(!result.connected);
        assert!(result.tools.is_empty());
        assert_eq!(
            result.error.as_deref(),
            Some("MCP transport error: handshake failed")
        );
    }

    #[test]
    fn probe_outcome_timeout_maps_to_disconnected_with_deadline() {
        let result = probe_result_from_outcome(
            Err(ClientError::Timeout {
                server: "srv".to_string(),
                call: "connect (initialize/tools/list)".to_string(),
                timeout_ms: 5000,
            }),
            "srv",
        );
        assert!(!result.connected);
        assert!(result.tools.is_empty());
        let error = result.error.expect("timeout produces an error");
        assert!(
            error.contains("5000 ms"),
            "error should include the deadline, got: {error}"
        );
    }

    #[test]
    fn probe_outcome_authorization_required_carries_auth_status() {
        let result = probe_result_from_outcome(
            Err(ClientError::AuthorizationRequired {
                status: McpAuthStatus::Expired,
            }),
            "srv",
        );
        assert!(!result.connected);
        assert!(result.tools.is_empty());
        assert_eq!(
            result.auth_status,
            Some(McpAuthStatus::Expired),
            "the typed reason rides the probe result"
        );
        let error = result.error.expect("auth failure produces an error");
        assert!(
            error.contains("authorization required") && error.contains("Sign in"),
            "error points at the Settings sign-in entry, got: {error}"
        );
    }

    // --- extract_tool_info (issue #387) -------------------------------------

    #[test]
    fn extract_tool_info_projects_name_and_description() {
        let tools = vec![
            json!({"name": "search", "description": "Search the web"}),
            json!({"name": "fetch", "description": "Fetch a URL"}),
        ];
        let infos = extract_tool_info(&tools);
        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].name, "search");
        assert_eq!(infos[0].description, "Search the web");
        assert_eq!(infos[1].name, "fetch");
        assert_eq!(infos[1].description, "Fetch a URL");
    }

    #[test]
    fn extract_tool_info_degrades_missing_description_to_empty() {
        // A server may legitimately omit description; it degrades to "".
        let tools = vec![json!({"name": "ping"})];
        let infos = extract_tool_info(&tools);
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].name, "ping");
        assert_eq!(infos[0].description, "");
    }

    #[test]
    fn extract_tool_info_skips_entries_missing_name() {
        // A malformed entry without a string name is skipped, not paniced.
        let tools = vec![
            json!({"description": "no name here"}),
            json!({"name": 42, "description": "non-string name"}),
            json!({"name": "valid", "description": "ok"}),
        ];
        let infos = extract_tool_info(&tools);
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].name, "valid");
    }

    #[test]
    fn extract_tool_info_empty_input_returns_empty() {
        let infos: Vec<McpToolInfo> = extract_tool_info(&[]);
        assert!(infos.is_empty());
    }
}
