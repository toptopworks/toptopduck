//! The OAuth record lifecycle bound to one server URL (ADR-0166 Decision 5,
//! issue #1874).
//!
//! A server's keychain record (`mcp-<id>-oauth`) is that server's state only
//! while it is bound to the server's current URL. [`OAuthBinding`] carries
//! `(store, id, server_url)` per server so every lifecycle transfer applies
//! the same binding rule instead of repeating a string comparison at each
//! call site.
//!
//! The rule: a record bound to another URL reads as an invalidated grant
//! (no status, no grant; rejection/metadata writes are ignored; a needs-auth
//! marker overwrites it). `sign_out` and `clear` are account-level transfers
//! and deliberately ignore the URL.

use std::sync::Arc;

use rmcp::transport::auth::AuthorizationMetadata;

use crate::mcp::config::McpServerId;
use crate::mcp::oauth::record::{
    load_record, now_epoch_secs, update_record, write_record, KeychainCredentialStore,
    McpAuthStatus, McpOAuthRecord, SecretStore, StoredOAuthClient,
};
use crate::mcp::secrets::mcp_oauth_account;

/// The single binding rule: a record is this server's state only when it is
/// bound to the server's current URL.
pub(crate) fn is_bound_to(record: &McpOAuthRecord, server_url: &str) -> bool {
    record.server_url == server_url
}

/// One server's OAuth record handle: the keychain store, the server id and
/// the server's current URL. Constructed at the call edge.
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

    /// A handle for account-level transfers (`sign_out`, `clear`) that ignore
    /// the URL binding.
    pub(crate) fn account(store: Arc<dyn SecretStore>, id: McpServerId) -> Self {
        Self {
            store,
            id,
            server_url: String::new(),
        }
    }

    /// The URL every URL-bound transfer resolves against. Panics in debug
    /// builds when called on an account-level handle (empty-URL sentinel):
    /// account handles are only valid for `sign_out` and `clear`.
    fn bound_url(&self) -> &str {
        debug_assert!(
            !self.server_url.is_empty(),
            "account-level OAuthBinding used for a URL-bound transfer"
        );
        &self.server_url
    }

    /// Apply `apply` to the record only when it is bound to this server's URL.
    fn update_bound(&self, apply: impl FnOnce(&mut McpOAuthRecord)) -> Result<(), String> {
        let url = self.bound_url().to_string();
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

    /// The URL this binding resolves against (debug-asserted non-account).
    pub(crate) fn server_url(&self) -> &str {
        self.bound_url()
    }

    /// The stored status for this binding's server: `None` when no record
    /// exists; a record bound to another URL reads as `Unauthorized`.
    pub fn status(&self) -> Result<Option<McpAuthStatus>, String> {
        let Some(record) = load_record(self.store.as_ref(), &self.id)? else {
            return Ok(None);
        };
        if !is_bound_to(&record, self.bound_url()) {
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
            .filter(|record| is_bound_to(record, self.bound_url())))
    }

    /// Record that the server demanded authorization (creates a minimal
    /// record bound to the server URL when none exists, overwrites a record
    /// bound to another URL) and return the resulting status.
    pub(crate) fn mark_requires_auth(&self) -> Result<McpAuthStatus, String> {
        if let Some(record) = load_record(self.store.as_ref(), &self.id)? {
            if is_bound_to(&record, self.bound_url()) {
                return Ok(record.status(now_epoch_secs()));
            }
        }
        write_record(
            self.store.as_ref(),
            &self.id,
            &McpOAuthRecord {
                server_url: self.bound_url().to_string(),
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
    /// Decision 5). Account-level: ignores the URL binding.
    pub fn sign_out(&self) -> Result<(), String> {
        update_record(self.store.as_ref(), &self.id, |current| {
            current.map(|mut record| {
                record.credentials = None;
                record.refresh_rejected = false;
                record
            })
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
                server_url: self.bound_url().to_string(),
                ..Default::default()
            },
        )
    }

    /// Delete the whole OAuth account for the server (server deletion).
    /// Account-level: ignores the URL binding.
    pub(crate) fn clear(&self) -> Result<(), String> {
        self.store.clear(&mcp_oauth_account(&self.id))
    }

    /// Persist the discovery/registration binding for this server URL after a
    /// successful sign-in.
    pub(crate) fn persist_binding(
        &self,
        metadata: &AuthorizationMetadata,
        client: StoredOAuthClient,
    ) -> Result<(), String> {
        let url = self.bound_url().to_string();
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
        KeychainCredentialStore::new(
            self.store.clone(),
            self.id.clone(),
            self.bound_url().to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::oauth::record::{MemorySecretStore, StoredOAuthClient};
    use serde_json::json;

    fn binding(store: &Arc<MemorySecretStore>, id: &McpServerId, url: &str) -> OAuthBinding {
        OAuthBinding::new(store.clone(), id.clone(), url.to_string())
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

    fn metadata_with_endpoint(endpoint: &str) -> AuthorizationMetadata {
        let mut metadata = AuthorizationMetadata::default();
        metadata.authorization_endpoint = endpoint.into();
        metadata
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
        let other = binding(&store, &id, "https://other.example.test/mcp");
        other.sign_out().unwrap();
        assert!(load_record(store.as_ref(), &id)
            .unwrap()
            .unwrap()
            .credentials
            .is_none());
        other.clear().unwrap();
        assert!(load_record(store.as_ref(), &id).unwrap().is_none());
    }
}
