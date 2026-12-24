//! The OAuth record lifecycle bound to one server URL (ADR-0166 Decision 5,
//! issue #1874).
//!
//! A server's keychain record (`mcp-<id>-oauth`) is that server's state only
//! while it is bound to the server's current URL. [`OAuthBinding`] carries
//! `(store, id, server_url)` per server so every URL-bound lifecycle transfer
//! applies the same binding rule instead of repeating a string comparison at
//! each call site. [`OAuthAccount`] carries `(store, id)` for the two
//! account-level transfers (`sign_out`, `clear`) that deliberately ignore the
//! URL binding.
//!
//! The rule: a record bound to another URL reads as an invalidated grant
//! (no status, no grant; rejection/metadata writes are ignored; a needs-auth
//! marker overwrites it).
//!
//! The rmcp `CredentialStore` adapter ([`KeychainCredentialStore`]) lives here
//! too: it is a thin async shell over a bound handle, so the credential read/
//! write/clear semantics share one body with the handles above.

use std::sync::Arc;

use async_trait::async_trait;
use oauth2::TokenResponse;
use rmcp::transport::auth::{
    AuthError, AuthorizationMetadata, CredentialRefreshGuard, CredentialStore, StoredCredentials,
};

use crate::mcp::config::{McpServerConfig, McpServerId};
use crate::mcp::oauth::record::{
    load_record, now_epoch_secs, refresh_lock, update_record, write_record, McpAuthStatus,
    McpOAuthRecord, SecretStore, StoredOAuthClient,
};
use crate::mcp::oauth::McpAuthMode;
use crate::mcp::secrets::mcp_oauth_account;

/// The single binding rule: a record is this server's state only when it is
/// bound to the server's current URL.
fn is_bound_to(record: &McpOAuthRecord, server_url: &str) -> bool {
    record.server_url == server_url
}

/// One server's URL-bound OAuth record handle: the keychain store, the server
/// id and the server's current URL. Constructed at the call edge.
#[derive(Clone)]
pub struct OAuthBinding {
    store: Arc<dyn SecretStore>,
    id: McpServerId,
    server_url: String,
}

impl OAuthBinding {
    pub fn new(store: Arc<dyn SecretStore>, id: McpServerId, server_url: String) -> Self {
        Self {
            store,
            id,
            server_url,
        }
    }

    /// The binding for a configured server: `Some` only when the server's
    /// auth mode is OAuth (Streamable HTTP without a static `Authorization`
    /// header), carrying that URL. `Static` and `NotApplicable` (stdio) return
    /// `None`.
    pub fn for_server(store: Arc<dyn SecretStore>, server: &McpServerConfig) -> Option<Self> {
        match McpAuthMode::of(server) {
            McpAuthMode::Oauth(url) => Some(Self::new(store, server.id.clone(), url.to_string())),
            McpAuthMode::Static | McpAuthMode::NotApplicable => None,
        }
    }

    /// Apply `apply` to the record only when it is bound to this server's URL.
    fn update_bound(&self, apply: impl FnOnce(&mut McpOAuthRecord)) -> Result<(), String> {
        let url = self.server_url.clone();
        update_record(self.store.as_ref(), &self.id, move |current| {
            current.map(|mut record| {
                if is_bound_to(&record, &url) {
                    apply(&mut record);
                }
                record
            })
        })
    }

    /// The bound server's id (for logs and diagnostics).
    pub(crate) fn id(&self) -> &McpServerId {
        &self.id
    }

    /// The URL this binding resolves against.
    pub(crate) fn server_url(&self) -> &str {
        &self.server_url
    }

    /// The stored status for this binding's server: `None` when no record
    /// exists; a record bound to another URL reads as `Unauthorized`.
    pub fn status(&self) -> Result<Option<McpAuthStatus>, String> {
        let Some(record) = load_record(self.store.as_ref(), &self.id)? else {
            return Ok(None);
        };
        if !is_bound_to(&record, &self.server_url) {
            return Ok(Some(McpAuthStatus::Unauthorized));
        }
        Ok(Some(record.status(now_epoch_secs())))
    }

    /// The auth status reported alongside a successful probe/connect: only a
    /// bound record with a valid grant counts.
    pub(crate) fn success_status(&self) -> Result<Option<McpAuthStatus>, String> {
        Ok(self
            .status()?
            .filter(|status| *status == McpAuthStatus::Authorized))
    }

    /// Whether this server holds a stored OAuth grant bound to its current
    /// URL (used by the static-Authorization exclusivity save check).
    pub fn has_grant(&self) -> Result<bool, String> {
        Ok(self
            .bound_record()?
            .and_then(|record| record.credentials)
            .is_some_and(|credentials| credentials.token_response.is_some()))
    }

    /// Load the record only when it is bound to this server's URL.
    pub(crate) fn bound_record(&self) -> Result<Option<McpOAuthRecord>, String> {
        Ok(load_record(self.store.as_ref(), &self.id)?
            .filter(|record| is_bound_to(record, &self.server_url)))
    }

    /// Record that the server demanded authorization (creates a minimal
    /// record bound to the server URL when none exists, overwrites a record
    /// bound to another URL) and return the resulting status.
    pub(crate) fn mark_requires_auth(&self) -> Result<McpAuthStatus, String> {
        if let Some(record) = load_record(self.store.as_ref(), &self.id)? {
            if is_bound_to(&record, &self.server_url) {
                return Ok(record.status(now_epoch_secs()));
            }
        }
        write_record(
            self.store.as_ref(),
            &self.id,
            &McpOAuthRecord {
                server_url: self.server_url.clone(),
                ..Default::default()
            },
        )?;
        Ok(McpAuthStatus::Unauthorized)
    }

    /// Mark a bound grant as refresh-rejected (no-op when the record is
    /// missing or bound to another URL).
    pub(crate) fn mark_rejected(&self) {
        if let Err(e) = self.update_bound(|record| record.refresh_rejected = true) {
            log::warn!(
                target: "toptopduck::mcp",
                "MCP server {} failed to record rejected OAuth grant: {e}",
                self.id
            );
        }
    }

    /// Cache discovered authorization metadata on the bound record (best
    /// effort; never creates a new binding; no-op for a record bound to
    /// another URL).
    pub(crate) fn cache_metadata(&self, metadata: AuthorizationMetadata) {
        if let Err(e) = self.update_bound(|record| record.metadata = Some(metadata)) {
            log::warn!(
                target: "toptopduck::mcp",
                "MCP server {} failed to cache discovered OAuth metadata: {e}",
                self.id
            );
        }
    }

    /// Sign out: clear the stored credentials only; keep the client
    /// registration and cached metadata for the next sign-in (ADR-0166
    /// Decision 5). Account-level: ignores the URL binding; delegates to
    /// [`OAuthAccount::sign_out`].
    pub fn sign_out(&self) -> Result<(), String> {
        OAuthAccount::new(self.store.clone(), self.id.clone()).sign_out()
    }

    /// Persist rmcp's credentials onto the record (used by the rmcp
    /// `CredentialStore` adapter): binds the record to this server URL and
    /// clears `refresh_rejected`.
    pub(crate) fn save_credentials(&self, credentials: StoredCredentials) -> Result<(), String> {
        let server_url = self.server_url.clone();
        update_record(self.store.as_ref(), &self.id, move |current| {
            let mut record = current.unwrap_or_default();
            record.server_url = server_url;
            record.credentials = Some(credentials);
            record.refresh_rejected = false;
            Some(record)
        })
    }

    /// A server URL change invalidates the old grant and marks the server as
    /// needing authorization (ADR-0166 Decision 5): the record is reset to a
    /// fresh binding at this binding's URL when one existed.
    pub(crate) fn invalidate_url(&self) -> Result<(), String> {
        if load_record(self.store.as_ref(), &self.id)?.is_none() {
            return Ok(());
        }
        write_record(
            self.store.as_ref(),
            &self.id,
            &McpOAuthRecord {
                server_url: self.server_url.clone(),
                ..Default::default()
            },
        )
    }

    /// Persist the discovery/registration binding for this server URL after a
    /// successful sign-in.
    pub(crate) fn persist_binding(
        &self,
        metadata: &AuthorizationMetadata,
        client: StoredOAuthClient,
    ) -> Result<(), String> {
        let url = self.server_url.clone();
        let metadata = metadata.clone();
        update_record(self.store.as_ref(), &self.id, move |current| {
            // A record bound to a different URL belongs to an old grant: reset
            // it. A matching record keeps its credentials until the new token
            // exchange replaces them, unless the client registration itself
            // changed (e.g. the fallback port forced a new DCR client): those
            // credentials belong to the old client and must not linger.
            let mut record = match current {
                Some(record) if is_bound_to(&record, &url) => record,
                _ => McpOAuthRecord::default(),
            };
            let client_changed = record
                .client
                .as_ref()
                .is_some_and(|old| old.client_id != client.client_id);
            if client_changed {
                record.credentials = None;
                record.refresh_rejected = false;
            }
            record.server_url = url;
            record.metadata = Some(metadata);
            record.client = Some(client);
            Some(record)
        })
    }

    /// The `CredentialStore` adapter handed to rmcp's `AuthorizationManager`
    /// for this server URL.
    pub(crate) fn credential_store(&self) -> KeychainCredentialStore {
        KeychainCredentialStore {
            binding: self.clone(),
        }
    }
}

/// One server's account-level OAuth record handle: `sign_out` and `clear`
/// ignore the URL binding (ADR-0166 Decision 5).
#[derive(Clone)]
pub struct OAuthAccount {
    store: Arc<dyn SecretStore>,
    id: McpServerId,
}

impl OAuthAccount {
    pub(crate) fn new(store: Arc<dyn SecretStore>, id: McpServerId) -> Self {
        Self { store, id }
    }

    /// Sign out: clear the stored credentials only; keep the client
    /// registration and cached metadata for the next sign-in (ADR-0166
    /// Decision 5).
    pub fn sign_out(&self) -> Result<(), String> {
        clear_credentials(self.store.as_ref(), &self.id)
    }

    /// Delete the whole OAuth account for the server (server deletion).
    /// Account-level: ignores the URL binding.
    pub(crate) fn clear(&self) -> Result<(), String> {
        self.store.clear(&mcp_oauth_account(&self.id))
    }
}

/// Clear only the stored credentials + rejected marker, keeping the client
/// registration and cached metadata (ADR-0166 Decision 5). Shared by
/// [`OAuthAccount::sign_out`] and the rmcp `CredentialStore::clear` adapter.
fn clear_credentials(store: &dyn SecretStore, id: &McpServerId) -> Result<(), String> {
    update_record(store, id, |current| {
        current.map(|mut record| {
            record.credentials = None;
            record.refresh_rejected = false;
            record
        })
    })
}

// ---------------------------------------------------------------------------
// rmcp CredentialStore over the bound record
// ---------------------------------------------------------------------------

/// The `CredentialStore` handed to rmcp's `AuthorizationManager`: reads and
/// writes the `credentials` field of the server's bound record.
#[derive(Clone)]
pub(crate) struct KeychainCredentialStore {
    binding: OAuthBinding,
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
        self.binding
            .bound_record()
            .map(|record| record.and_then(|record| record.credentials))
            .map_err(AuthError::CredentialStoreError)
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        self.binding
            .save_credentials(credentials)
            .map_err(AuthError::CredentialStoreError)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        // Sign out clears credentials only: metadata + client registration
        // stay for the next sign-in (ADR-0166 Decision 5).
        clear_credentials(self.binding.store.as_ref(), &self.binding.id)
            .map_err(AuthError::CredentialStoreError)
    }

    /// Marks the stored grant as refresh-rejected. Deliberately not
    /// URL-filtered, unlike the bound transfers above: rmcp observed these
    /// credentials for this server id, and a record bound to another URL
    /// reads Unauthorized regardless of the marker.
    async fn on_refresh_token_rejected(
        &self,
        credentials: &StoredCredentials,
    ) -> Result<(), AuthError> {
        let observed = credentials.clone();
        update_record(
            self.binding.store.as_ref(),
            &self.binding.id,
            move |current| {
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
            },
        )
        .map_err(AuthError::CredentialStoreError)
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        let lock = refresh_lock(&self.binding.id);
        let guard = lock.lock_owned().await;
        Ok(Some(CredentialRefreshGuard::new(guard)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::McpTransport;
    use crate::mcp::oauth::record::MemorySecretStore;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn binding(store: &Arc<MemorySecretStore>, id: &McpServerId, url: &str) -> OAuthBinding {
        OAuthBinding::new(store.clone(), id.clone(), url.to_string())
    }

    fn credentials(received_at: Option<u64>, expires_in: u64) -> StoredCredentials {
        credentials_for_client("client-1", received_at, expires_in)
    }

    fn credentials_for_client(
        client_id: &str,
        received_at: Option<u64>,
        expires_in: u64,
    ) -> StoredCredentials {
        let token: rmcp::transport::auth::OAuthTokenResponse = serde_json::from_value(json!({
            "access_token": "access-token",
            "token_type": "Bearer",
            "expires_in": expires_in,
            "refresh_token": "refresh-token"
        }))
        .unwrap();
        rmcp::transport::auth::StoredCredentials::new(
            client_id.into(),
            Some(token),
            vec!["mcp:tools".into()],
            received_at,
        )
        .with_issuer(Some("https://auth.example.test".into()))
    }

    fn metadata_with_endpoint(endpoint: &str) -> AuthorizationMetadata {
        let mut metadata = AuthorizationMetadata::default();
        metadata.authorization_endpoint = endpoint.into();
        metadata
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

    fn futures_executor_block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(fut)
    }

    #[test]
    fn mark_requires_auth_creates_a_minimal_record_and_keeps_existing_status() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-mark".into());
        let url = "https://mcp.example.test/mcp";
        let b = binding(&store, &id, url);
        assert_eq!(b.status().unwrap(), None);
        assert_eq!(b.mark_requires_auth().unwrap(), McpAuthStatus::Unauthorized);
        let record = load_record(store.as_ref(), &id).unwrap().unwrap();
        assert_eq!(record.server_url, url);
        assert!(record.credentials.is_none());
        assert_eq!(b.status().unwrap(), Some(McpAuthStatus::Unauthorized));
    }

    #[test]
    fn url_change_invalidates_the_grant_and_marks_unauthorized() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-url".into());
        let old_url = "https://old.example.test/mcp";
        let new_url = "https://new.example.test/mcp";
        let now = now_epoch_secs();
        let old_binding = binding(&store, &id, old_url);
        let new_binding = binding(&store, &id, new_url);
        write_record(
            store.as_ref(),
            &id,
            &McpOAuthRecord {
                credentials: Some(credentials(Some(now), 2700)),
                metadata: Some(metadata_with_endpoint(
                    "https://auth.example.test/authorize",
                )),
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
            old_binding.status().unwrap(),
            Some(McpAuthStatus::Authorized)
        );
        assert_eq!(
            old_binding.success_status().unwrap(),
            Some(McpAuthStatus::Authorized)
        );
        assert!(old_binding.has_grant().unwrap());
        // Binding mismatch alone already reads as unauthorized: no grant, no
        // success status, and late writes from the mismatched URL are ignored.
        assert_eq!(
            new_binding.status().unwrap(),
            Some(McpAuthStatus::Unauthorized)
        );
        assert_eq!(new_binding.success_status().unwrap(), None);
        assert!(!new_binding.has_grant().unwrap());
        new_binding.mark_rejected();
        new_binding.cache_metadata(metadata_with_endpoint(
            "https://other.example.test/authorize",
        ));
        let untouched = load_record(store.as_ref(), &id).unwrap().unwrap();
        assert!(!untouched.refresh_rejected);
        assert_eq!(
            untouched.metadata.as_ref().unwrap().authorization_endpoint,
            "https://auth.example.test/authorize"
        );

        new_binding.invalidate_url().unwrap();
        let record = load_record(store.as_ref(), &id).unwrap().unwrap();
        assert_eq!(record.server_url, new_url);
        assert!(record.credentials.is_none());
        assert!(record.metadata.is_none());
        assert!(record.client.is_none());
        assert_eq!(
            new_binding.status().unwrap(),
            Some(McpAuthStatus::Unauthorized)
        );

        // A needs-auth marker overwrites a record bound to another URL.
        write_record(
            store.as_ref(),
            &id,
            &McpOAuthRecord {
                credentials: Some(credentials(Some(now), 2700)),
                server_url: old_url.into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            new_binding.mark_requires_auth().unwrap(),
            McpAuthStatus::Unauthorized
        );
        let overwritten = load_record(store.as_ref(), &id).unwrap().unwrap();
        assert_eq!(overwritten.server_url, new_url);
        assert!(overwritten.credentials.is_none());
    }

    #[test]
    fn sign_out_clears_only_credentials_and_clear_account_removes_everything() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-out".into());
        let url = "https://mcp.example.test/mcp";
        let now = now_epoch_secs();
        let b = binding(&store, &id, url);
        let record_with_grant = McpOAuthRecord {
            credentials: Some(credentials(Some(now), 2700)),
            metadata: Some(AuthorizationMetadata::default()),
            client: Some(StoredOAuthClient {
                client_id: "client-1".into(),
                client_secret: None,
                redirect_uri: "http://127.0.0.1:47821/oauth/callback".into(),
            }),
            server_url: url.into(),
            refresh_rejected: false,
        };
        write_record(store.as_ref(), &id, &record_with_grant).unwrap();
        b.sign_out().unwrap();
        let record = load_record(store.as_ref(), &id).unwrap().unwrap();
        assert!(record.credentials.is_none());
        assert!(record.client.is_some());
        assert!(record.metadata.is_some());
        assert_eq!(b.status().unwrap(), Some(McpAuthStatus::Unauthorized));

        // Account-level transfers ignore the URL binding.
        write_record(store.as_ref(), &id, &record_with_grant).unwrap();
        let account = OAuthAccount::new(store.clone(), id.clone());
        account.sign_out().unwrap();
        assert!(load_record(store.as_ref(), &id)
            .unwrap()
            .unwrap()
            .credentials
            .is_none());
        account.clear().unwrap();
        assert!(load_record(store.as_ref(), &id).unwrap().is_none());
    }

    #[test]
    fn for_server_selects_only_oauth_capable_servers() {
        let store = Arc::new(MemorySecretStore::default());
        let stdio = McpServerConfig {
            id: McpServerId("stdio".into()),
            display_name: "stdio".into(),
            transport: McpTransport::stdio("/bin/srv", Vec::new()),
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        };
        assert!(OAuthBinding::for_server(store.clone(), &stdio).is_none());

        let mut static_auth = http_server("static", "https://mcp.example.test/mcp");
        if let McpTransport::Http { headers, .. } = &mut static_auth.transport {
            headers.insert("Authorization".into(), "Bearer static".into());
        }
        assert!(OAuthBinding::for_server(store.clone(), &static_auth).is_none());

        let url = "https://mcp.example.test/mcp";
        let plain = http_server("oauth", url);
        let binding = OAuthBinding::for_server(store, &plain).expect("oauth binding");
        assert_eq!(binding.server_url(), url);
        assert_eq!(binding.id(), &McpServerId("oauth".into()));
    }

    #[test]
    fn oauth_account_sign_out_clears_credentials_and_keeps_client_and_metadata() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-account-out".into());
        let url = "https://mcp.example.test/mcp";
        let mut record = record_with(Some(credentials(Some(1), 2700)), url);
        record.metadata = Some(metadata_with_endpoint(
            "https://auth.example.test/authorize",
        ));
        record.refresh_rejected = true;
        write_record(store.as_ref(), &id, &record).unwrap();

        OAuthAccount::new(store.clone(), id.clone())
            .sign_out()
            .unwrap();
        let after = load_record(store.as_ref(), &id).unwrap().unwrap();
        assert!(after.credentials.is_none());
        // The rejected marker resets with the credentials: `status`
        // classifies it first, so a stale marker would keep reading
        // Rejected after sign-out instead of Unauthorized.
        assert_eq!(after.status(now_epoch_secs()), McpAuthStatus::Unauthorized);
        assert_eq!(after.client, record.client);
        assert_eq!(
            after.metadata.as_ref().unwrap().authorization_endpoint,
            "https://auth.example.test/authorize"
        );
        assert_eq!(after.server_url, url);
    }

    #[test]
    fn oauth_account_clear_deletes_account_regardless_of_record_url() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-account-clear".into());
        write_record(
            store.as_ref(),
            &id,
            &record_with(
                Some(credentials(Some(1), 2700)),
                "https://stale.example.test/mcp",
            ),
        )
        .unwrap();

        OAuthAccount::new(store.clone(), id.clone())
            .clear()
            .unwrap();
        assert!(load_record(store.as_ref(), &id).unwrap().is_none());
    }

    // --- KeychainCredentialStore (rmcp CredentialStore adapter) -------------

    #[test]
    fn credential_store_roundtrip_preserves_metadata_client_and_url() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-1".into());
        let url = "https://mcp.example.test/mcp";
        let mut initial = record_with(None, url);
        let mut metadata = AuthorizationMetadata::default();
        metadata.authorization_endpoint = "https://auth.example.test/authorize".into();
        metadata.token_endpoint = "https://auth.example.test/token".into();
        initial.metadata = Some(metadata);
        write_record(&store, &id, &initial).unwrap();

        let cs = binding(&Arc::new(store.clone()), &id, url).credential_store();
        let creds = credentials(Some(1), 100);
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

    #[test]
    fn credential_load_ignores_a_record_bound_to_another_url() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-url".into());
        let record = record_with(Some(credentials(Some(1), 100)), "https://old.test/mcp");
        write_record(&store, &id, &record).unwrap();
        let cs = binding(&Arc::new(store), &id, "https://new.test/mcp").credential_store();
        assert!(futures_executor_block_on(cs.load()).unwrap().is_none());
    }

    #[test]
    fn credential_save_rebinds_a_record_bound_to_another_url() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-rebind".into());
        let stale = record_with(Some(credentials(Some(1), 100)), "https://old.test/mcp");
        write_record(&store, &id, &stale).unwrap();

        let cs = binding(
            &Arc::new(store.clone()),
            &id,
            "https://mcp.example.test/mcp",
        )
        .credential_store();
        futures_executor_block_on(cs.save(credentials(Some(2), 2700))).unwrap();

        // The save rebinds the record to the binding's URL, making the new
        // grant visible through the same bound handle.
        let after = load_record(&store, &id).unwrap().expect("record");
        assert_eq!(after.server_url, "https://mcp.example.test/mcp");
        assert!(futures_executor_block_on(cs.load()).unwrap().is_some());
    }

    #[test]
    fn on_refresh_token_rejected_marks_only_the_matching_grant() {
        let store = MemorySecretStore::default();
        let id = McpServerId("srv-rej".into());
        let url = "https://mcp.example.test/mcp";
        let current = credentials(Some(1), 100);
        write_record(&store, &id, &record_with(Some(current.clone()), url)).unwrap();
        let cs = binding(&Arc::new(store.clone()), &id, url).credential_store();

        // A different grant's rejection does not clobber the stored one.
        let other = credentials_for_client("client-old", Some(1), 100);
        futures_executor_block_on(cs.on_refresh_token_rejected(&other)).unwrap();
        assert!(!load_record(&store, &id).unwrap().unwrap().refresh_rejected);

        futures_executor_block_on(cs.on_refresh_token_rejected(&current)).unwrap();
        let saved = load_record(&store, &id).unwrap().unwrap();
        assert!(saved.refresh_rejected);
        assert_eq!(saved.status(now_epoch_secs()), McpAuthStatus::Rejected);

        // A later successful save clears the rejected marker.
        futures_executor_block_on(cs.save(credentials(Some(now_epoch_secs()), 2700))).unwrap();
        assert!(!load_record(&store, &id).unwrap().unwrap().refresh_rejected);
    }

    #[test]
    fn refresh_guard_serializes_across_store_instances_for_one_server() {
        let store = Arc::new(MemorySecretStore::default());
        let id = McpServerId("srv-guard".into());
        let url = "https://mcp.example.test/mcp";
        let first = binding(&store, &id, url).credential_store();
        let second = binding(&store, &id, url).credential_store();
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
}
