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

pub mod flow;
mod http;
mod record;

use std::sync::Arc;

use rmcp::transport::auth::{
    AuthError, AuthorizationManager, InMemoryStateStore, OAuthClientConfig, WWWAuthenticateParams,
};
use url::Url;

pub use flow::{
    cancel_sign_in, sign_in, BrowserOpener, OAuthFlowError, SignInOptions, SystemBrowser,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use record::MemorySecretStore;
pub use record::{
    load_record, write_record, McpAuthStatus, McpOAuthRecord, SecretStore, StoredOAuthClient,
};

use crate::mcp::config::{McpServerConfig, McpServerId, McpTransport};
use crate::mcp::oauth::http::EgressOAuthHttpClient;
use crate::mcp::oauth::record::{now_epoch_secs, update_record, KeychainCredentialStore};
use crate::mcp::secrets::mcp_oauth_account;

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
// Status + lifecycle
// ---------------------------------------------------------------------------

/// The stored OAuth status for a server: `None` when no record exists (the
/// server has never asked for authorization); a record bound to another URL
/// reads as `Unauthorized` (the grant was invalidated).
pub fn stored_status(
    store: &dyn SecretStore,
    id: &McpServerId,
    server_url: &str,
) -> Result<Option<McpAuthStatus>, String> {
    let Some(record) = load_record(store, id)? else {
        return Ok(None);
    };
    if record.server_url != server_url {
        return Ok(Some(McpAuthStatus::Unauthorized));
    }
    Ok(Some(record.status(now_epoch_secs())))
}

/// The auth status reported alongside a successful probe/connect: only a
/// matching record with a valid grant counts.
pub(crate) fn success_auth_status(
    store: &dyn SecretStore,
    id: &McpServerId,
    server_url: &str,
) -> Result<Option<McpAuthStatus>, String> {
    Ok(stored_status(store, id, server_url)?.filter(|status| *status == McpAuthStatus::Authorized))
}

/// Whether the server holds any stored OAuth credentials (used by the
/// static-Authorization exclusivity save check).
pub(crate) fn has_stored_grant(store: &dyn SecretStore, id: &McpServerId) -> Result<bool, String> {
    Ok(load_record(store, id)?
        .and_then(|record| record.credentials)
        .is_some_and(|credentials| credentials.token_response.is_some()))
}

/// Record that the server demanded authorization (creates a minimal record
/// bound to `server_url` when none exists) and return the resulting status.
pub(crate) fn mark_requires_auth(
    store: &dyn SecretStore,
    id: &McpServerId,
    server_url: &str,
) -> Result<McpAuthStatus, String> {
    if let Some(record) = load_record(store, id)? {
        if record.server_url == server_url {
            return Ok(record.status(now_epoch_secs()));
        }
        // A record bound to another URL belongs to an invalidated grant.
        write_record(
            store,
            id,
            &McpOAuthRecord {
                server_url: server_url.to_string(),
                ..Default::default()
            },
        )?;
        return Ok(McpAuthStatus::Unauthorized);
    }
    write_record(
        store,
        id,
        &McpOAuthRecord {
            server_url: server_url.to_string(),
            ..Default::default()
        },
    )?;
    Ok(McpAuthStatus::Unauthorized)
}

/// Sign out: clear the stored credentials only; keep the client registration
/// and cached metadata for the next sign-in (ADR-0166 Decision 5).
pub fn sign_out(store: &dyn SecretStore, id: &McpServerId) -> Result<(), String> {
    update_record(store, id, |current| {
        current.map(|mut record| {
            record.credentials = None;
            record.refresh_rejected = false;
            record
        })
    })
}

/// Delete the whole OAuth account for a server (server deletion).
pub(crate) fn clear_account(store: &dyn SecretStore, id: &McpServerId) -> Result<(), String> {
    store.clear(&mcp_oauth_account(id))
}

/// A server URL change invalidates the old grant and marks the server as
/// needing authorization (ADR-0166 Decision 5): the record is reset to a
/// fresh binding at the new URL when one existed.
pub(crate) fn invalidate_for_url_change(
    store: &dyn SecretStore,
    id: &McpServerId,
    new_url: &str,
) -> Result<(), String> {
    if load_record(store, id)?.is_none() {
        return Ok(());
    }
    write_record(
        store,
        id,
        &McpOAuthRecord {
            server_url: new_url.to_string(),
            ..Default::default()
        },
    )
}

/// Persist `metadata` discovered while loading credentials that were stored
/// without usable metadata (best effort; never creates a new binding).
fn cache_discovered_metadata(
    store: &dyn SecretStore,
    id: &McpServerId,
    server_url: &str,
    metadata: rmcp::transport::auth::AuthorizationMetadata,
) {
    let url = server_url.to_string();
    let result = update_record(store, id, move |current| {
        current.map(|mut record| {
            if record.server_url == url {
                record.metadata = Some(metadata);
            }
            record
        })
    });
    if let Err(e) = result {
        log::warn!(
            target: "toptopduck::mcp",
            "MCP server {} failed to cache discovered OAuth metadata: {e}",
            id
        );
    }
}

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
    store: Arc<dyn SecretStore>,
    id: McpServerId,
    server_url: String,
) -> Result<AuthorizationManager, AuthError> {
    let base_url = Url::parse(&server_url)?;
    let http_client = Arc::new(EgressOAuthHttpClient::new(&base_url)?);
    let mut manager =
        AuthorizationManager::new_with_oauth_http_client(base_url, http_client).await?;
    manager.set_credential_store(KeychainCredentialStore::new(
        store.clone(),
        id.clone(),
        server_url.clone(),
    ));
    manager.set_state_store(InMemoryStateStore::new());

    let record = load_record(store.as_ref(), &id)
        .map_err(AuthError::CredentialStoreError)?
        .filter(|record| record.server_url == server_url);
    let Some(record) = record else {
        return Ok(manager);
    };
    let has_credentials = record.credentials.is_some();

    if let Some(metadata) = record.metadata.clone() {
        manager.set_metadata(metadata);
        if configure_client_from_record(&mut manager, &record, &server_url).is_ok() {
            return Ok(manager);
        }
        log::warn!(
            target: "toptopduck::mcp",
            "MCP server {} cached OAuth metadata is unusable; rediscovering",
            id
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
            cache_discovered_metadata(store.as_ref(), &id, &server_url, resolution.metadata);
            if let Err(error) = configure_client_from_record(&mut manager, &record, &server_url) {
                log::warn!(
                    target: "toptopduck::mcp",
                    "MCP server {} OAuth client restore failed after discovery: {}",
                    id,
                    sanitize_auth_error(&error)
                );
            }
        }
        Err(error) => {
            log::warn!(
                target: "toptopduck::mcp",
                "MCP server {} OAuth metadata discovery failed: {}",
                id,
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

fn mark_rejected(store: &dyn SecretStore, id: &McpServerId, server_url: &str) {
    let url = server_url.to_string();
    let result = update_record(store, id, move |current| {
        current.map(|mut record| {
            if record.server_url == url {
                record.refresh_rejected = true;
            }
            record
        })
    });
    if let Err(e) = result {
        log::warn!(
            target: "toptopduck::mcp",
            "MCP server {} failed to record rejected OAuth grant: {e}",
            id
        );
    }
}

/// The status a 401-driven failure should surface: a token that looked
/// unexpired but was rejected reads as `Rejected`; no/expired/rejected state
/// keeps its stored classification; no record at all records a needs-auth
/// marker and reads `Unauthorized`.
fn status_after_401(store: &dyn SecretStore, id: &McpServerId, server_url: &str) -> McpAuthStatus {
    let status = match stored_status(store, id, server_url) {
        Ok(Some(McpAuthStatus::Authorized)) => McpAuthStatus::Rejected,
        Ok(Some(status)) => status,
        Ok(None) => McpAuthStatus::Unauthorized,
        Err(e) => {
            // A keychain fault is not "no record": keep the unauthorized
            // verdict (the server did answer 401) but leave a trace.
            log::warn!(
                target: "toptopduck::mcp",
                "MCP server {} OAuth status lookup failed during a 401 challenge: {e}",
                id
            );
            McpAuthStatus::Unauthorized
        }
    };
    if status == McpAuthStatus::Unauthorized {
        if let Err(e) = mark_requires_auth(store, id, server_url) {
            log::warn!(
                target: "toptopduck::mcp",
                "MCP server {} failed to record the needs-auth marker: {e}",
                id
            );
        }
    }
    status
}

/// Classify the auth verdict of a failed MCP request. `challenge` is the
/// `WWW-Authenticate` header from a 401/403 (`rmcp`'s `auth_challenge()`);
/// `auth_error` is an SDK error found in the transport error chain.
pub(crate) fn classify_auth_failure(
    store: &dyn SecretStore,
    id: &McpServerId,
    server_url: &str,
    challenge: Option<&str>,
    auth_error: Option<&AuthError>,
) -> Option<AuthFailure> {
    if let Some(error) = auth_error {
        return Some(match error {
            AuthError::AuthorizationRequired => {
                AuthFailure::Required(status_after_401(store, id, server_url))
            }
            AuthError::TokenRefreshRejected(_) => {
                mark_rejected(store, id, server_url);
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
    let params = Url::parse(server_url)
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
    Some(AuthFailure::Required(status_after_401(
        store, id, server_url,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::McpTransport;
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
    fn mark_requires_auth_creates_a_minimal_record_and_keeps_existing_status() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-mark".into());
        let url = "https://mcp.example.test/mcp";
        assert_eq!(stored_status(&store, &id, url).unwrap(), None);
        assert_eq!(
            mark_requires_auth(&store, &id, url).unwrap(),
            McpAuthStatus::Unauthorized
        );
        let record = load_record(&store, &id).unwrap().unwrap();
        assert_eq!(record.server_url, url);
        assert!(record.credentials.is_none());
        assert_eq!(
            stored_status(&store, &id, url).unwrap(),
            Some(McpAuthStatus::Unauthorized)
        );
    }

    #[test]
    fn url_change_invalidates_the_grant_and_marks_unauthorized() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-url".into());
        let old_url = "https://old.example.test/mcp";
        let new_url = "https://new.example.test/mcp";
        let now = now_epoch_secs();
        write_record(
            &store,
            &id,
            &McpOAuthRecord {
                credentials: Some(credentials(Some(now), 2700)),
                metadata: Some(rmcp::transport::auth::AuthorizationMetadata::default()),
                client: Some(StoredOAuthClient {
                    client_id: "client-1".into(),
                    client_secret: None,
                    redirect_uri: "http://127.0.0.1:47821/oauth/callback".into(),
                }),
                server_url: old_url.into(),
                refresh_rejected: false,
            },
        )
        .unwrap();
        assert_eq!(
            stored_status(&store, &id, old_url).unwrap(),
            Some(McpAuthStatus::Authorized)
        );
        // Binding mismatch alone already reads as unauthorized.
        assert_eq!(
            stored_status(&store, &id, new_url).unwrap(),
            Some(McpAuthStatus::Unauthorized)
        );

        invalidate_for_url_change(&store, &id, new_url).unwrap();
        let record = load_record(&store, &id).unwrap().unwrap();
        assert_eq!(record.server_url, new_url);
        assert!(record.credentials.is_none());
        assert!(record.metadata.is_none());
        assert!(record.client.is_none());
        assert_eq!(
            stored_status(&store, &id, new_url).unwrap(),
            Some(McpAuthStatus::Unauthorized)
        );
    }

    #[test]
    fn sign_out_clears_only_credentials_and_clear_account_removes_everything() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-out".into());
        let url = "https://mcp.example.test/mcp";
        let now = now_epoch_secs();
        write_record(
            &store,
            &id,
            &McpOAuthRecord {
                credentials: Some(credentials(Some(now), 2700)),
                metadata: Some(rmcp::transport::auth::AuthorizationMetadata::default()),
                client: Some(StoredOAuthClient {
                    client_id: "client-1".into(),
                    client_secret: None,
                    redirect_uri: "http://127.0.0.1:47821/oauth/callback".into(),
                }),
                server_url: url.into(),
                refresh_rejected: false,
            },
        )
        .unwrap();
        sign_out(&store, &id).unwrap();
        let record = load_record(&store, &id).unwrap().unwrap();
        assert!(record.credentials.is_none());
        assert!(record.client.is_some());
        assert!(record.metadata.is_some());
        assert_eq!(
            stored_status(&store, &id, url).unwrap(),
            Some(McpAuthStatus::Unauthorized)
        );

        clear_account(&store, &id).unwrap();
        assert!(load_record(&store, &id).unwrap().is_none());
    }

    #[test]
    fn classify_bearer_challenge_marks_unauthorized_and_ignores_non_bearer() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-challenge".into());
        let url = "https://mcp.example.test/mcp";
        assert!(
            classify_auth_failure(&store, &id, url, Some("Basic realm=\"mcp\""), None).is_none()
        );
        let failure = classify_auth_failure(
            &store,
            &id,
            url,
            Some("Bearer resource_metadata=\"https://mcp.example.test/.well-known/oauth-protected-resource\""),
            None,
        )
        .expect("bearer challenge");
        assert_eq!(failure, AuthFailure::Required(McpAuthStatus::Unauthorized));
        assert!(load_record(&store, &id).unwrap().is_some());
    }

    #[test]
    fn classify_insufficient_scope_carries_required_scope() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-scope".into());
        let url = "https://mcp.example.test/mcp";
        let failure = classify_auth_failure(
            &store,
            &id,
            url,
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
            &store,
            &id,
            url,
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
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-state".into());
        let url = "https://mcp.example.test/mcp";
        let now = now_epoch_secs();

        write_record(
            &store,
            &id,
            &McpOAuthRecord {
                credentials: Some(credentials(Some(now - 10), 2700)),
                server_url: url.into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            classify_auth_failure(&store, &id, url, Some("Bearer"), None),
            Some(AuthFailure::Required(McpAuthStatus::Rejected))
        );

        write_record(
            &store,
            &id,
            &McpOAuthRecord {
                credentials: Some(credentials(Some(now - 10), 1)),
                server_url: url.into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            classify_auth_failure(&store, &id, url, Some("Bearer"), None),
            Some(AuthFailure::Required(McpAuthStatus::Expired))
        );
    }

    #[test]
    fn classify_refresh_errors_turns_into_required_statuses_without_raw_detail() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-refresh".into());
        let url = "https://mcp.example.test/mcp";
        let now = now_epoch_secs();
        write_record(
            &store,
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
                &store,
                &id,
                url,
                None,
                Some(&AuthError::TokenRefreshRejected("invalid_grant".into()))
            ),
            Some(AuthFailure::Required(McpAuthStatus::Rejected))
        );
        assert!(load_record(&store, &id).unwrap().unwrap().refresh_rejected);
        assert_eq!(
            classify_auth_failure(
                &store,
                &id,
                url,
                None,
                Some(&AuthError::TokenRefreshFailed("network".into()))
            ),
            Some(AuthFailure::Required(McpAuthStatus::Expired))
        );
        let other = classify_auth_failure(
            &store,
            &id,
            url,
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
