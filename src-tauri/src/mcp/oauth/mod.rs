//! Remote MCP OAuth authorization (ADR-0166 Decision 4/5, issue #1868).
//!
//! The SDK (`rmcp` auth feature) owns the OAuth 2.1 state machine: RFC 9728
//! protected resource metadata discovery, RFC 8414/OIDC authorization server
//! discovery, dynamic client registration, PKCE S256, RFC 8707 `resource`,
//! scope selection, token exchange and automatic refresh. This module owns
//! the app-side pieces the SDK deliberately leaves out:
//! - the single keychain record per server (`mcp-<id>-oauth`) and its
//!   `CredentialStore` adapter,
//! - the explicit loopback sign-in flow ([`flow`]),
//! - the typed status classification the settings pane renders, and
//! - the lifecycle rules (sign-out keeps client registration; URL change
//!   invalidates the grant; delete clears the account).
//!
//! Secret handling: tokens only ever exist in the keychain record. The record
//! type redacts its credentials in `Debug`, and every error surfaced from
//! this module is a fixed category or a sanitized phrase.

mod binding;
pub mod flow;
mod http;
mod record;

use std::sync::Arc;

use rmcp::transport::auth::{
    AuthError, AuthorizationManager, InMemoryStateStore, OAuthClientConfig, WWWAuthenticateParams,
};
use url::Url;

pub use binding::{OAuthAccount, OAuthBinding};
pub use flow::{
    cancel_sign_in, sign_in, BrowserOpener, OAuthFlowError, SignInOptions, SystemBrowser,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use record::MemorySecretStore;
pub use record::{
    load_record, write_record, McpAuthStatus, McpOAuthRecord, SecretStore, StoredOAuthClient,
};

use crate::mcp::config::{McpServerConfig, McpTransport};
use crate::mcp::oauth::http::EgressOAuthHttpClient;

/// A fixed/sanitized phrase for one SDK auth error. Deliberately drops the
/// variant's inner text (server bodies / provider detail could be echoed);
/// the server-supplied `required_scope` in the InsufficientScope arm is the
/// one deliberate exception. Credentials never appear here.
pub(crate) fn sanitize_auth_error(error: &AuthError) -> String {
    match error {
        AuthError::AuthorizationRequired => "authorization required".to_string(),
        AuthError::AuthorizationFailed(_) => "authorization failed".to_string(),
        AuthError::TokenExchangeFailed(_) => "token exchange failed".to_string(),
        AuthError::TokenRefreshFailed(_) => "token refresh failed".to_string(),
        AuthError::TokenRefreshRejected(_) => "refresh token rejected".to_string(),
        AuthError::CredentialStoreError(_) => "credential store failed".to_string(),
        AuthError::PkceUnsupported => "authorization server does not support PKCE S256".to_string(),
        AuthError::AuthorizationServerMismatch { .. }
        | AuthError::AuthorizationServerMissingIssuer { .. } => {
            "authorization server issuer mismatch".to_string()
        }
        AuthError::InsufficientScope { required_scope, .. } => {
            format!("insufficient permissions ({required_scope})")
        }
        AuthError::NoAuthorizationSupport => "no authorization support detected".to_string(),
        AuthError::RegistrationFailed(_) => "client registration failed".to_string(),
        AuthError::MetadataError(_) => "authorization metadata error".to_string(),
        AuthError::DiscoveryRequestFailed { .. } => "metadata discovery failed".to_string(),
        AuthError::ProtectedResourceMetadataInvalid { .. } => {
            "protected resource metadata unusable".to_string()
        }
        AuthError::AuthorizationServersUnavailable { .. } => {
            "authorization server metadata unavailable".to_string()
        }
        AuthError::HttpError(_) => "OAuth HTTP request failed".to_string(),
        _ => "OAuth request failed".to_string(),
    }
}

/// The authorization posture of one configured server (ADR-0166 Decision 4).
/// Matching on this enum is the single way consumers branch: the `Oauth`
/// variant carries the URL, so the stdio / static / OAuth trichotomy and the
/// URL extraction cannot drift apart at a call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum McpAuthMode<'a> {
    /// stdio transport: no HTTP endpoint, no authorization handshake.
    NotApplicable,
    /// A static `Authorization` header is configured on either face (plain
    /// headers or keychain header names). Static auth and OAuth are mutually
    /// exclusive, so the static face wins and OAuth is never attempted.
    Static,
    /// A Streamable HTTP server without a static `Authorization` header:
    /// OAuth applies, carrying the server URL.
    Oauth(&'a str),
}

impl<'a> McpAuthMode<'a> {
    pub(crate) fn of(server: &'a McpServerConfig) -> Self {
        match &server.transport {
            McpTransport::Stdio { .. } => McpAuthMode::NotApplicable,
            McpTransport::Http { url, headers } => {
                let static_header = headers
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case("authorization"))
                    || server
                        .keychain_header_keys
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case("authorization"));
                if static_header {
                    McpAuthMode::Static
                } else {
                    McpAuthMode::Oauth(url)
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Authorization manager + failure classification
// ---------------------------------------------------------------------------

fn configure_client_from_record(
    manager: &mut AuthorizationManager,
    record: &McpOAuthRecord,
    base_url: &str,
) -> Result<(), AuthError> {
    let client_id = record
        .client
        .as_ref()
        .map(|client| client.client_id.clone())
        .or_else(|| {
            record
                .credentials
                .as_ref()
                .map(|credentials| credentials.client_id.clone())
        });
    let Some(client_id) = client_id else {
        return Ok(());
    };
    let (redirect_uri, client_secret) = match &record.client {
        Some(client) => (client.redirect_uri.clone(), client.client_secret.clone()),
        None => (base_url.to_string(), None),
    };
    let mut config = OAuthClientConfig::new(client_id, redirect_uri);
    config.client_secret = client_secret;
    manager.configure_client(config)
}

/// Build the `AuthorizationManager` used to connect/probe one server:
/// cached metadata first, SDK discovery when metadata is missing or unusable,
/// and the keychain-backed credential store. When no record exists this does
/// no network I/O (the request goes out unauthenticated and a 401 drives the
/// explicit sign-in path).
pub(crate) async fn build_authorization_manager(
    binding: &OAuthBinding,
) -> Result<AuthorizationManager, AuthError> {
    let base_url = Url::parse(binding.server_url())?;
    let http_client = Arc::new(EgressOAuthHttpClient::new(&base_url)?);
    let mut manager =
        AuthorizationManager::new_with_oauth_http_client(base_url, http_client).await?;
    manager.set_credential_store(binding.credential_store());
    manager.set_state_store(InMemoryStateStore::new());

    let record = binding
        .bound_record()
        .map_err(AuthError::CredentialStoreError)?;
    let Some(record) = record else {
        return Ok(manager);
    };
    let has_credentials = record.credentials.is_some();

    if let Some(metadata) = record.metadata.clone() {
        manager.set_metadata(metadata);
        if configure_client_from_record(&mut manager, &record, binding.server_url()).is_ok() {
            return Ok(manager);
        }
        log::warn!(
            target: "toptopduck::mcp",
            "MCP server {} cached OAuth metadata is unusable; rediscovering",
            binding.id()
        );
    } else if !has_credentials {
        return Ok(manager);
    }

    // Missing or unusable cached metadata (or credentials without metadata):
    // fall back to SDK discovery. Without credentials a discovery failure
    // leaves the manager unconfigured; the unauthenticated request still
    // surfaces the 401 challenge.
    match manager.resolve_metadata_from_challenge(None).await {
        Ok(resolution) => {
            manager.set_metadata(resolution.metadata.clone());
            binding.cache_metadata(resolution.metadata);
            if let Err(error) =
                configure_client_from_record(&mut manager, &record, binding.server_url())
            {
                log::warn!(
                    target: "toptopduck::mcp",
                    "MCP server {} OAuth client restore failed after discovery: {}",
                    binding.id(),
                    sanitize_auth_error(&error)
                );
            }
        }
        Err(error) => {
            log::warn!(
                target: "toptopduck::mcp",
                "MCP server {} OAuth metadata discovery failed: {}",
                binding.id(),
                sanitize_auth_error(&error)
            );
        }
    }
    Ok(manager)
}

// ---------------------------------------------------------------------------
// Failure classification
// ---------------------------------------------------------------------------

/// How an OAuth-related connection failure should surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuthFailure {
    /// Authorization is needed: the typed reason drives the settings row.
    Required(McpAuthStatus),
    /// A non-authorization OAuth fault (sanitized message).
    Other(String),
}

fn is_bearer_challenge(challenge: &str) -> bool {
    let trimmed = challenge.trim_start();
    trimmed
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer"))
}

/// The status a 401-driven failure should surface: a token that looked
/// unexpired but was rejected reads as `Rejected`; no/expired/rejected state
/// keeps its stored classification; no record at all records a needs-auth
/// marker and reads `Unauthorized`.
fn status_after_401(binding: &OAuthBinding) -> McpAuthStatus {
    let status = match binding.status() {
        Ok(Some(McpAuthStatus::Authorized)) => McpAuthStatus::Rejected,
        Ok(Some(status)) => status,
        Ok(None) => McpAuthStatus::Unauthorized,
        Err(e) => {
            // A keychain fault is not "no record": keep the unauthorized
            // verdict (the server did answer 401) but leave a trace.
            log::warn!(
                target: "toptopduck::mcp",
                "MCP server {} OAuth status lookup failed during a 401 challenge: {e}",
                binding.id()
            );
            McpAuthStatus::Unauthorized
        }
    };
    if status == McpAuthStatus::Unauthorized {
        if let Err(e) = binding.mark_requires_auth() {
            log::warn!(
                target: "toptopduck::mcp",
                "MCP server {} failed to record the needs-auth marker: {e}",
                binding.id()
            );
        }
    }
    status
}

/// Classify the auth verdict of a failed MCP request. `challenge` is the
/// `WWW-Authenticate` header from a 401/403 (`rmcp`'s `auth_challenge()`);
/// `auth_error` is an SDK error found in the transport error chain.
pub(crate) fn classify_auth_failure(
    binding: &OAuthBinding,
    challenge: Option<&str>,
    auth_error: Option<&AuthError>,
) -> Option<AuthFailure> {
    if let Some(error) = auth_error {
        return Some(match error {
            AuthError::AuthorizationRequired => AuthFailure::Required(status_after_401(binding)),
            AuthError::TokenRefreshRejected(_) => {
                binding.mark_rejected();
                AuthFailure::Required(McpAuthStatus::Rejected)
            }
            // A transient refresh failure (network/provider) still means the
            // grant cannot be used right now: surface as expired rather than
            // crashing the connect.
            AuthError::TokenRefreshFailed(_) => AuthFailure::Required(McpAuthStatus::Expired),
            AuthError::InsufficientScope { required_scope, .. } => {
                let required_scope = if required_scope.is_empty() {
                    None
                } else {
                    Some(required_scope.clone())
                };
                AuthFailure::Required(McpAuthStatus::InsufficientScope { required_scope })
            }
            AuthError::CredentialStoreError(_) => {
                AuthFailure::Other("credential store failed".to_string())
            }
            other => AuthFailure::Other(sanitize_auth_error(other)),
        });
    }

    let challenge = challenge?;
    if !is_bearer_challenge(challenge) {
        return None;
    }
    let params = Url::parse(binding.server_url())
        .ok()
        .map(|base| WWWAuthenticateParams::parse(challenge, &base));
    if params
        .as_ref()
        .is_some_and(WWWAuthenticateParams::is_insufficient_scope)
    {
        let required_scope = params
            .and_then(|params| params.scope)
            .filter(|scope| !scope.is_empty());
        return Some(AuthFailure::Required(McpAuthStatus::InsufficientScope {
            required_scope,
        }));
    }
    Some(AuthFailure::Required(status_after_401(binding)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::{McpServerId, McpTransport};
    use crate::mcp::oauth::record::now_epoch_secs;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn http_server(id: &str, url: &str) -> McpServerConfig {
        McpServerConfig {
            id: McpServerId(id.into()),
            display_name: id.into(),
            transport: McpTransport::Http {
                url: url.into(),
                headers: BTreeMap::new(),
            },
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        }
    }

    fn credentials(
        received_at: Option<u64>,
        expires_in: u64,
    ) -> rmcp::transport::auth::StoredCredentials {
        let token: rmcp::transport::auth::OAuthTokenResponse = serde_json::from_value(json!({
            "access_token": "access-token",
            "token_type": "Bearer",
            "expires_in": expires_in,
            "refresh_token": "refresh-token"
        }))
        .unwrap();
        rmcp::transport::auth::StoredCredentials::new(
            "client-1".into(),
            Some(token),
            vec!["mcp:tools".into()],
            received_at,
        )
        .with_issuer(Some("https://auth.example.test".into()))
    }

    #[test]
    fn auth_status_wire_shape_is_adjacently_tagged() {
        assert_eq!(
            serde_json::to_value(McpAuthStatus::Authorized).unwrap(),
            json!({"kind": "authorized"})
        );
        assert_eq!(
            serde_json::to_value(McpAuthStatus::InsufficientScope {
                required_scope: Some("admin:write".into())
            })
            .unwrap(),
            json!({"kind": "insufficient_scope", "data": {"required_scope": "admin:write"}})
        );
        assert_eq!(
            serde_json::from_value::<McpAuthStatus>(json!({"kind": "expired"})).unwrap(),
            McpAuthStatus::Expired
        );
    }

    #[test]
    fn auth_mode_separates_stdio_static_and_oauth_servers() {
        let stdio = McpServerConfig {
            id: McpServerId("s".into()),
            display_name: "s".into(),
            transport: McpTransport::stdio("/bin/srv", Vec::new()),
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        };
        assert_eq!(McpAuthMode::of(&stdio), McpAuthMode::NotApplicable);

        let mut plain_headers = http_server("h1", "https://mcp.example.test/mcp");
        if let McpTransport::Http { headers, .. } = &mut plain_headers.transport {
            headers.insert("Authorization".into(), "Bearer static".into());
        }
        assert_eq!(McpAuthMode::of(&plain_headers), McpAuthMode::Static);

        let mut keychain_auth = http_server("h2", "https://mcp.example.test/mcp");
        keychain_auth.keychain_header_keys = vec!["authorization".into()];
        assert_eq!(McpAuthMode::of(&keychain_auth), McpAuthMode::Static);

        let oauth_http = http_server("h3", "https://mcp.example.test/mcp");
        assert_eq!(
            McpAuthMode::of(&oauth_http),
            McpAuthMode::Oauth("https://mcp.example.test/mcp")
        );
    }

    #[test]
    fn classify_bearer_challenge_marks_unauthorized_and_ignores_non_bearer() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-challenge".into());
        let url = "https://mcp.example.test/mcp";
        let binding = OAuthBinding::new(store.clone(), id.clone(), url.to_string());
        assert!(classify_auth_failure(&binding, Some("Basic realm=\"mcp\""), None).is_none());
        let failure = classify_auth_failure(
            &binding,
            Some("Bearer resource_metadata=\"https://mcp.example.test/.well-known/oauth-protected-resource\""),
            None,
        )
        .expect("bearer challenge");
        assert_eq!(failure, AuthFailure::Required(McpAuthStatus::Unauthorized));
        assert!(load_record(store.as_ref(), &id).unwrap().is_some());
    }

    #[test]
    fn classify_insufficient_scope_carries_required_scope() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-scope".into());
        let url = "https://mcp.example.test/mcp";
        let binding = OAuthBinding::new(store.clone(), id.clone(), url.to_string());
        let failure = classify_auth_failure(
            &binding,
            Some("Bearer error=\"insufficient_scope\", scope=\"admin:write\""),
            None,
        )
        .expect("scope challenge");
        assert_eq!(
            failure,
            AuthFailure::Required(McpAuthStatus::InsufficientScope {
                required_scope: Some("admin:write".into())
            })
        );

        let auth_failure = classify_auth_failure(
            &binding,
            None,
            Some(&AuthError::InsufficientScope {
                required_scope: "files:write".into(),
                upgrade_url: None,
            }),
        )
        .expect("sdk scope error");
        assert_eq!(
            auth_failure,
            AuthFailure::Required(McpAuthStatus::InsufficientScope {
                required_scope: Some("files:write".into())
            })
        );
    }

    #[test]
    fn classify_401_with_valid_token_reads_rejected_and_expired_reads_expired() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-state".into());
        let url = "https://mcp.example.test/mcp";
        let now = now_epoch_secs();
        let binding = OAuthBinding::new(store.clone(), id.clone(), url.to_string());

        write_record(
            store.as_ref(),
            &id,
            &McpOAuthRecord {
                credentials: Some(credentials(Some(now - 10), 2700)),
                server_url: url.into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            classify_auth_failure(&binding, Some("Bearer"), None),
            Some(AuthFailure::Required(McpAuthStatus::Rejected))
        );

        write_record(
            store.as_ref(),
            &id,
            &McpOAuthRecord {
                credentials: Some(credentials(Some(now - 10), 1)),
                server_url: url.into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            classify_auth_failure(&binding, Some("Bearer"), None),
            Some(AuthFailure::Required(McpAuthStatus::Expired))
        );
    }

    #[test]
    fn classify_refresh_errors_turns_into_required_statuses_without_raw_detail() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-refresh".into());
        let url = "https://mcp.example.test/mcp";
        let now = now_epoch_secs();
        let binding = OAuthBinding::new(store.clone(), id.clone(), url.to_string());
        write_record(
            store.as_ref(),
            &id,
            &McpOAuthRecord {
                credentials: Some(credentials(Some(now), 2700)),
                server_url: url.into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            classify_auth_failure(
                &binding,
                None,
                Some(&AuthError::TokenRefreshRejected("invalid_grant".into()))
            ),
            Some(AuthFailure::Required(McpAuthStatus::Rejected))
        );
        assert!(
            load_record(store.as_ref(), &id)
                .unwrap()
                .unwrap()
                .refresh_rejected
        );
        assert_eq!(
            classify_auth_failure(
                &binding,
                None,
                Some(&AuthError::TokenRefreshFailed("network".into()))
            ),
            Some(AuthFailure::Required(McpAuthStatus::Expired))
        );
        let other = classify_auth_failure(
            &binding,
            None,
            Some(&AuthError::TokenExchangeFailed("super-secret-token".into())),
        );
        match other {
            Some(AuthFailure::Other(message)) => {
                assert!(!message.contains("super-secret-token"));
            }
            unexpected => panic!("expected sanitized other failure, got {unexpected:?}"),
        }
    }
}
