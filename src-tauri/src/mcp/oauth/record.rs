//! OAuth record persistence for a server: the single keychain account
//! `mcp-<id>-oauth` holds one JSON document with the SDK's credentials,
//! cached authorization metadata, dynamic client registration and the bound
//! server URL (ADR-0166 Decision 5).
//!
//! The record is the trust boundary for the enterprise feature: tokens only
//! ever live here (never in `mcp.json`, logs, error strings or tool results).
//! Its `Debug` impl redacts credentials, and parse failures are reported as
//! "corrupt; ignoring" without echoing the raw value.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use oauth2::TokenResponse;
use rmcp::transport::auth::{
    AuthError, AuthorizationMetadata, CredentialRefreshGuard, CredentialStore, StoredCredentials,
};
use serde::{Deserialize, Serialize};

use crate::mcp::config::McpServerId;
use crate::mcp::secrets::mcp_oauth_account;
use crate::provider::keychain::KeychainStore;

/// Raw secret access used by the OAuth record layer. Production is the OS
/// keychain ([`KeychainStore`]); tests inject an in-memory double so the
/// record lifecycle is deterministic on every platform (the Linux keyring
/// mock is entry-local and does not persist across handles).
pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    fn clear(&self, account: &str) -> Result<(), String>;
}

impl SecretStore for KeychainStore {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        self.get_secret(account)
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        self.set_secret(account, value)
    }

    fn clear(&self, account: &str) -> Result<(), String> {
        self.clear_secret(account)
    }
}

/// In-memory secret store for tests (the Linux keyring mock does not persist
/// across handles). Available to unit tests and the test-fixtures feature.
#[cfg(any(test, feature = "test-fixtures"))]
#[derive(Clone, Default)]
pub struct MemorySecretStore {
    entries: Arc<StdMutex<HashMap<String, String>>>,
}

#[cfg(any(test, feature = "test-fixtures"))]
impl SecretStore for MemorySecretStore {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account)
            .cloned())
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(account.to_string(), value.to_string());
        Ok(())
    }

    fn clear(&self, account: &str) -> Result<(), String> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(account);
        Ok(())
    }
}

/// Typed authorization state surfaced to the settings pane, probe result and
/// row status line. The four "needs authorization" causes mirror the
/// explicit re-authorization paths (ADR-0166 Decision 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum McpAuthStatus {
    /// No OAuth state exists for the server (stdio, static Authorization
    /// header, or a remote server that has never asked for authorization).
    NotRequired,
    /// A stored grant exists and its access token has not expired.
    Authorized,
    /// No stored grant (signed out, or a 401 was observed before sign-in).
    Unauthorized,
    /// The stored grant's access token is past its expiry.
    Expired,
    /// The authorization server rejected the refresh token (or the access
    /// token before expiry).
    Rejected,
    /// The server returned 403 `insufficient_scope` / a challenge demanding
    /// a scope the current grant lacks.
    InsufficientScope { required_scope: Option<String> },
}

impl McpAuthStatus {
    /// A short stable English phrase for error messages (never includes any
    /// credential material).
    pub fn reason_label(&self) -> String {
        match self {
            Self::NotRequired => "authorization not required".to_string(),
            Self::Authorized => "authorized".to_string(),
            Self::Unauthorized => "authorization required".to_string(),
            Self::Expired => "authorization expired".to_string(),
            Self::Rejected => "authorization rejected".to_string(),
            Self::InsufficientScope { required_scope } => match required_scope {
                Some(scope) if !scope.is_empty() => {
                    format!("additional permissions required ({scope})")
                }
                _ => "additional permissions required".to_string(),
            },
        }
    }
}

impl fmt::Display for McpAuthStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason_label())
    }
}

/// Dynamic client registration details kept across sign-out (ADR-0166
/// Decision 5: Sign out clears only credentials; client registration and
/// cached metadata stay so the next sign-in can reuse the client).
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredOAuthClient {
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    pub redirect_uri: String,
}

impl fmt::Debug for StoredOAuthClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredOAuthClient")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("redirect_uri", &self.redirect_uri)
            .finish()
    }
}

/// The JSON document stored at `mcp-<id>-oauth`.
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct McpOAuthRecord {
    /// The SDK's stored credentials (`StoredCredentials`).
    #[serde(default)]
    pub credentials: Option<StoredCredentials>,
    /// Cached authorization-server metadata for offline restore.
    #[serde(default)]
    pub metadata: Option<AuthorizationMetadata>,
    /// Dynamic client registration details.
    #[serde(default)]
    pub client: Option<StoredOAuthClient>,
    /// The MCP endpoint URL this record is bound to. A changed URL
    /// invalidates the grant (ADR-0166 Decision 5).
    #[serde(default)]
    pub server_url: String,
    /// Set by `CredentialStore::on_refresh_token_rejected`: the grant is
    /// definitively dead and needs a fresh sign-in. Cleared on any new
    /// successful save/clear.
    #[serde(default)]
    pub refresh_rejected: bool,
}

impl fmt::Debug for McpOAuthRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpOAuthRecord")
            .field(
                "credentials",
                &self.credentials.as_ref().map(|_| "[REDACTED]"),
            )
            .field("metadata", &self.metadata.is_some())
            .field("client", &self.client)
            .field("server_url", &self.server_url)
            .field("refresh_rejected", &self.refresh_rejected)
            .finish()
    }
}

impl McpOAuthRecord {
    /// Classify the stored grant at `now` (epoch seconds).
    pub fn status(&self, now: u64) -> McpAuthStatus {
        if self.refresh_rejected {
            return McpAuthStatus::Rejected;
        }
        let Some(credentials) = &self.credentials else {
            return McpAuthStatus::Unauthorized;
        };
        let Some(token) = &credentials.token_response else {
            return McpAuthStatus::Unauthorized;
        };
        if let (Some(expires_in), Some(received_at)) =
            (token.expires_in(), credentials.token_received_at)
        {
            let expires_at = received_at.saturating_add(expires_in.as_secs());
            if now >= expires_at {
                return McpAuthStatus::Expired;
            }
        }
        McpAuthStatus::Authorized
    }
}

pub(crate) fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// ---------------------------------------------------------------------------
// Record locking + raw IO
// ---------------------------------------------------------------------------

/// Per-server record lock: serializes the read-modify-write around the one
/// keychain account so a credentials save and a metadata update cannot lose
/// one another's fields. Distinct from the async refresh guard below; load /
/// save inside a refresh may take this lock briefly without deadlocking.
fn record_lock(id: &McpServerId) -> Arc<StdMutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, Arc<StdMutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = map.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(id.as_str().to_string())
        .or_insert_with(|| Arc::new(StdMutex::new(())))
        .clone()
}

/// Per-server async refresh lock (ADR-0166 Decision 5: refreshes are
/// serialized per server id).
fn refresh_lock(id: &McpServerId) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let map = LOCKS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = map.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(id.as_str().to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Parse the stored document field by field so one corrupt field (notably the
/// cached `metadata`) does not discard the rest of the record: a corrupt
/// metadata field falls back to SDK discovery while credentials/client stay
/// usable. A malformed document yields an empty record bound to no URL
/// (reads as Unauthorized). Never logs the raw document or serde detail --
/// it carries tokens.
fn parse_record(raw: &str) -> McpOAuthRecord {
    let value: serde_json::Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(_) => {
            log::warn!(
                target: "toptopduck::mcp",
                "MCP OAuth record is corrupt; treating it as a needs-authorization marker"
            );
            return McpOAuthRecord::default();
        }
    };
    let Some(map) = value.as_object() else {
        log::warn!(
            target: "toptopduck::mcp",
            "MCP OAuth record is not a JSON object; treating it as a needs-authorization marker"
        );
        return McpOAuthRecord::default();
    };
    let credentials = map.get("credentials").and_then(|value| {
        if value.is_null() {
            return None;
        }
        match serde_json::from_value(value.clone()) {
            Ok(credentials) => Some(credentials),
            Err(_) => {
                log::warn!(
                    target: "toptopduck::mcp",
                    "MCP OAuth credentials field is corrupt; ignoring it"
                );
                None
            }
        }
    });
    let metadata = map.get("metadata").and_then(|value| {
        if value.is_null() {
            return None;
        }
        match serde_json::from_value(value.clone()) {
            Ok(metadata) => Some(metadata),
            Err(_) => {
                log::warn!(
                    target: "toptopduck::mcp",
                    "MCP OAuth metadata field is corrupt; falling back to SDK discovery"
                );
                None
            }
        }
    });
    let client = map.get("client").and_then(|value| {
        if value.is_null() {
            return None;
        }
        match serde_json::from_value(value.clone()) {
            Ok(client) => Some(client),
            Err(_) => {
                log::warn!(
                    target: "toptopduck::mcp",
                    "MCP OAuth client field is corrupt; ignoring it"
                );
                None
            }
        }
    });
    McpOAuthRecord {
        credentials,
        metadata,
        client,
        server_url: map
            .get("server_url")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string(),
        refresh_rejected: map
            .get("refresh_rejected")
            .and_then(|value| value.as_bool())
            .unwrap_or(false),
    }
}

/// Read the server's OAuth record. A missing entry is `Ok(None)`; a corrupt
/// document is treated as a needs-authorization marker (logs the class
/// only); a keychain read fault propagates.
pub fn load_record(
    store: &dyn SecretStore,
    id: &McpServerId,
) -> Result<Option<McpOAuthRecord>, String> {
    match store.get(&mcp_oauth_account(id))? {
        Some(raw) => Ok(Some(parse_record(&raw))),
        None => Ok(None),
    }
}

fn write_record_raw(
    store: &dyn SecretStore,
    id: &McpServerId,
    record: &McpOAuthRecord,
) -> Result<(), String> {
    let raw = serde_json::to_string(record)
        .map_err(|e| format!("serialize MCP OAuth record failed: {e}"))?;
    store.set(&mcp_oauth_account(id), &raw)
}

/// Replace the server's OAuth record wholesale under the record lock.
pub fn write_record(
    store: &dyn SecretStore,
    id: &McpServerId,
    record: &McpOAuthRecord,
) -> Result<(), String> {
    let lock = record_lock(id);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    write_record_raw(store, id, record)
}

/// Read-modify-write the record under the record lock. Returning `None`
/// deletes the account.
pub(crate) fn update_record(
    store: &dyn SecretStore,
    id: &McpServerId,
    update: impl FnOnce(Option<McpOAuthRecord>) -> Option<McpOAuthRecord>,
) -> Result<(), String> {
    let lock = record_lock(id);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let current = store
        .get(&mcp_oauth_account(id))?
        .map(|raw| parse_record(&raw));
    match update(current) {
        Some(record) => write_record_raw(store, id, &record),
        None => store.clear(&mcp_oauth_account(id)),
    }
}

// ---------------------------------------------------------------------------
// rmcp CredentialStore over the record
// ---------------------------------------------------------------------------

/// The `CredentialStore` handed to rmcp's `AuthorizationManager`: reads and
/// writes the `credentials` field of the server's single record.
#[derive(Clone)]
pub(crate) struct KeychainCredentialStore {
    store: Arc<dyn SecretStore>,
    server_id: McpServerId,
    server_url: String,
}

impl KeychainCredentialStore {
    pub fn new(store: Arc<dyn SecretStore>, server_id: McpServerId, server_url: String) -> Self {
        Self {
            store,
            server_id,
            server_url,
        }
    }
}

fn same_credentials(a: &StoredCredentials, b: &StoredCredentials) -> bool {
    let tokens_match = match (&a.token_response, &b.token_response) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            x.access_token().secret() == y.access_token().secret()
                && x.refresh_token().map(|r| r.secret().clone())
                    == y.refresh_token().map(|r| r.secret().clone())
        }
        _ => false,
    };
    tokens_match && a.client_id == b.client_id && a.issuer == b.issuer
}

#[async_trait]
impl CredentialStore for KeychainCredentialStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let record = load_record(self.store.as_ref(), &self.server_id)
            .map_err(AuthError::CredentialStoreError)?;
        Ok(record
            .filter(|r| super::binding::is_bound_to(r, &self.server_url))
            .and_then(|r| r.credentials))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let server_url = self.server_url.clone();
        update_record(self.store.as_ref(), &self.server_id, move |current| {
            let mut record = current.unwrap_or_default();
            record.server_url = server_url;
            record.credentials = Some(credentials);
            record.refresh_rejected = false;
            Some(record)
        })
        .map_err(AuthError::CredentialStoreError)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        // Sign out clears credentials only: metadata + client registration
        // stay for the next sign-in (ADR-0166 Decision 5).
        update_record(self.store.as_ref(), &self.server_id, |current| {
            current.map(|mut record| {
                record.credentials = None;
                record.refresh_rejected = false;
                record
            })
        })
        .map_err(AuthError::CredentialStoreError)
    }

    async fn on_refresh_token_rejected(
        &self,
        credentials: &StoredCredentials,
    ) -> Result<(), AuthError> {
        let observed = credentials.clone();
        update_record(self.store.as_ref(), &self.server_id, move |current| {
            let mut record = current?;
            // Only mark when the rejected credentials are still the stored
            // ones (the trait contract: never clobber a newer grant).
            let unchanged = record
                .credentials
                .as_ref()
                .is_some_and(|stored| same_credentials(stored, &observed));
            if unchanged {
                record.refresh_rejected = true;
            }
            Some(record)
        })
        .map_err(AuthError::CredentialStoreError)
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        let lock = refresh_lock(&self.server_id);
        let guard = lock.lock_owned().await;
        Ok(Some(CredentialRefreshGuard::new(guard)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn token_response(expires_in: u64) -> rmcp::transport::auth::OAuthTokenResponse {
        serde_json::from_value(json!({
            "access_token": "access-1",
            "token_type": "Bearer",
            "expires_in": expires_in,
            "refresh_token": "refresh-1"
        }))
        .expect("token response")
    }

    fn credentials(
        client_id: &str,
        received_at: Option<u64>,
        expires_in: u64,
    ) -> StoredCredentials {
        StoredCredentials::new(
            client_id.to_string(),
            Some(token_response(expires_in)),
            vec!["mcp:tools".into()],
            received_at,
        )
        .with_issuer(Some("https://auth.example.test".into()))
    }

    fn record_with(creds: Option<StoredCredentials>, url: &str) -> McpOAuthRecord {
        McpOAuthRecord {
            credentials: creds,
            metadata: None,
            client: Some(StoredOAuthClient {
                client_id: "client-1".into(),
                client_secret: None,
                redirect_uri: "http://127.0.0.1:47821/oauth/callback".into(),
            }),
            server_url: url.to_string(),
            refresh_rejected: false,
        }
    }

    #[test]
    fn status_classifies_missing_expired_rejected_and_authorized() {
        let now = 10_000;
        assert_eq!(
            McpOAuthRecord::default().status(now),
            McpAuthStatus::Unauthorized
        );
        let no_creds = record_with(None, "https://mcp.example.test/mcp");
        assert_eq!(no_creds.status(now), McpAuthStatus::Unauthorized);

        let valid = record_with(Some(credentials("client-1", Some(now - 10), 100)), "u");
        assert_eq!(valid.status(now), McpAuthStatus::Authorized);

        let expired = record_with(Some(credentials("client-1", Some(now - 200), 100)), "u");
        assert_eq!(expired.status(now), McpAuthStatus::Expired);

        let mut rejected = valid.clone();
        rejected.refresh_rejected = true;
        assert_eq!(rejected.status(now), McpAuthStatus::Rejected);
    }

    #[test]
    fn credential_store_roundtrip_preserves_metadata_client_and_url() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-1".into());
        let url = "https://mcp.example.test/mcp";
        let mut initial = record_with(None, url);
        let mut metadata = rmcp::transport::auth::AuthorizationMetadata::default();
        metadata.authorization_endpoint = "https://auth.example.test/authorize".into();
        metadata.token_endpoint = "https://auth.example.test/token".into();
        initial.metadata = Some(metadata);
        write_record(&store, &id, &initial).unwrap();

        let cs = KeychainCredentialStore::new(Arc::new(store.clone()), id.clone(), url.to_string());
        let creds = credentials("client-1", Some(1), 100);
        futures_executor_block_on(cs.save(creds.clone())).unwrap();
        let loaded = futures_executor_block_on(cs.load())
            .unwrap()
            .expect("saved");
        assert_eq!(loaded.client_id, "client-1");
        assert!(loaded.token_response.is_some());

        let after = load_record(&store, &id).unwrap().expect("record");
        assert_eq!(after.client, initial.client);
        assert_eq!(
            serde_json::to_value(&after.metadata).unwrap(),
            serde_json::to_value(&initial.metadata).unwrap()
        );
        assert_eq!(after.server_url, url);

        futures_executor_block_on(cs.clear()).unwrap();
        let after_sign_out = load_record(&store, &id).unwrap().expect("record kept");
        assert!(after_sign_out.credentials.is_none());
        assert_eq!(after_sign_out.client, initial.client);
        assert_eq!(
            serde_json::to_value(&after_sign_out.metadata).unwrap(),
            serde_json::to_value(&initial.metadata).unwrap()
        );
        assert_eq!(after_sign_out.server_url, url);
    }

    fn futures_executor_block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(fut)
    }

    #[test]
    fn credential_load_ignores_a_record_bound_to_another_url() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-url".into());
        let record = record_with(
            Some(credentials("client-1", Some(1), 100)),
            "https://old.test/mcp",
        );
        write_record(&store, &id, &record).unwrap();
        let cs = KeychainCredentialStore::new(
            Arc::new(store.clone()),
            id.clone(),
            "https://new.test/mcp".into(),
        );
        assert!(futures_executor_block_on(cs.load()).unwrap().is_none());
    }

    #[test]
    fn on_refresh_token_rejected_marks_only_the_matching_grant() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-rej".into());
        let url = "https://mcp.example.test/mcp";
        let current = credentials("client-1", Some(1), 100);
        write_record(&store, &id, &record_with(Some(current.clone()), url)).unwrap();
        let cs = KeychainCredentialStore::new(Arc::new(store.clone()), id.clone(), url.to_string());

        // A different grant's rejection does not clobber the stored one.
        let other = credentials("client-old", Some(1), 100);
        futures_executor_block_on(cs.on_refresh_token_rejected(&other)).unwrap();
        assert!(!load_record(&store, &id).unwrap().unwrap().refresh_rejected);

        futures_executor_block_on(cs.on_refresh_token_rejected(&current)).unwrap();
        let saved = load_record(&store, &id).unwrap().unwrap();
        assert!(saved.refresh_rejected);
        assert_eq!(saved.status(now_epoch_secs()), McpAuthStatus::Rejected);

        // A later successful save clears the rejected marker.
        futures_executor_block_on(cs.save(credentials("client-1", Some(now_epoch_secs()), 2700)))
            .unwrap();
        assert!(!load_record(&store, &id).unwrap().unwrap().refresh_rejected);
    }

    #[test]
    fn refresh_guard_serializes_across_store_instances_for_one_server() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-guard".into());
        let url = "https://mcp.example.test/mcp".to_string();
        let first = KeychainCredentialStore::new(store.clone(), id.clone(), url.clone());
        let second = KeychainCredentialStore::new(store.clone(), id.clone(), url);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let guard = first.acquire_refresh_guard().await.unwrap().expect("guard");
            let contended = tokio::time::timeout(
                std::time::Duration::from_millis(50),
                second.acquire_refresh_guard(),
            )
            .await;
            assert!(contended.is_err(), "second refresh waits for the first");
            drop(guard);
            let second_guard = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                second.acquire_refresh_guard(),
            )
            .await
            .expect("acquires after release")
            .unwrap();
            assert!(second_guard.is_some());
        });
    }

    #[test]
    fn corrupt_metadata_field_keeps_credentials_and_falls_back_to_discovery() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-corrupt-meta".into());
        let url = "https://mcp.example.test/mcp";
        let creds = credentials("client-1", Some(now_epoch_secs()), 2700);
        let raw = serde_json::json!({
            "credentials": serde_json::to_value(&creds).unwrap(),
            "metadata": "not-an-object",
            "client": {
                "client_id": "client-1",
                "redirect_uri": "http://127.0.0.1:47821/oauth/callback"
            },
            "server_url": url
        });
        store
            .set(&mcp_oauth_account(&id), &raw.to_string())
            .unwrap();
        let record = load_record(&store, &id).unwrap().expect("record kept");
        assert!(record.credentials.is_some(), "credentials survive");
        assert!(record.metadata.is_none(), "corrupt metadata ignored");
        assert_eq!(record.server_url, url);
        assert_eq!(record.status(now_epoch_secs()), McpAuthStatus::Authorized);

        // A wholly malformed document becomes an empty marker (needs auth),
        // never a silent "not required".
        store
            .set(&mcp_oauth_account(&id), "not json at all")
            .unwrap();
        let corrupt = load_record(&store, &id).unwrap().expect("marker");
        assert_eq!(corrupt.server_url, "");
        assert!(corrupt.credentials.is_none());
    }

    #[test]
    fn debug_redacts_tokens_and_client_secret() {
        let mut record = record_with(
            Some(credentials("client-1", Some(1), 100)),
            "https://mcp.example.test/mcp",
        );
        record.client.as_mut().unwrap().client_secret = Some("super-secret".into());
        let rendered = format!("{record:?}");
        assert!(!rendered.contains("access-1"));
        assert!(!rendered.contains("refresh-1"));
        assert!(!rendered.contains("super-secret"));
    }
}
