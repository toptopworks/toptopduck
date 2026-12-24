//! MCP registry lifecycle (ADR-0166, issue #1884): the single owner of the
//! `<app_data>/mcp.json` registry file's reads, writes and post-commit
//! lifecycle rules.
//!
//! Before this module the rules lived as hand-rolled sequences in
//! [`crate::provider::LiveProviderConfig`] (validation -> OAuth exclusivity ->
//! write lock -> parse -> mutate -> write -> release -> URL-change / OAuth
//! cleanup), mirrored for single and batch entries. [`McpRegistry`] holds one
//! transaction path both shapes share and is the only caller of the
//! byte-level [`crate::mcp::store`] functions (narrowed to `pub(super)`).
//!
//! **Load strategies are explicit**: every read-modify-write strictly parses
//! the existing file so a corrupt / unknown-version registry is refused and
//! left untouched, EXCEPT [`McpRegistry::reset`], which wide-reads the file
//! best-effort only to learn which server ids need their OAuth account
//! cleared before overwriting the registry with the empty document.
//!
//! **Validation runs outside the lock and before any file access**:
//! [`crate::mcp::config::validate_mcp_server_headers`] (the header-face
//! guard) then the static-Authorization / OAuth-grant exclusivity check.
//! A refusal never touches the file.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::mcp::config::{McpServerConfig, McpServerId, McpServerRegistry, McpTransport};
use crate::mcp::oauth::SecretStore;
use crate::mcp::store::{McpStoreReadError, McpStoreWriteError};

/// The single owner of the MCP registry file's read/write lifecycle.
///
/// Cheap to clone (a [`PathBuf`] + two `Arc`s) so the provider facade can hold
/// one and hand clones to per-turn consumers. The write lock is independent
/// of app-config writes (ADR-0166): MCP writes never contend with preferences.
#[derive(Clone)]
pub struct McpRegistry {
    path: PathBuf,
    /// Independent write lock for the MCP registry file (ADR-0166): held
    /// across the full load -> mutate -> store so a concurrent writer cannot
    /// interleave and drop an entry (a lost update would orphan its keychain
    /// anchor).
    write_lock: Arc<Mutex<()>>,
    /// OAuth record access (issue #1868): production wraps the same OS
    /// keychain; tests inject an in-memory secret store so the URL-change and
    /// exclusivity lifecycle is deterministic on every platform.
    oauth_store: Arc<dyn SecretStore>,
}

/// One replaced server's old/new configs whose URL change runs the
/// post-commit OAuth lifecycle.
struct UrlChange {
    previous: McpServerConfig,
    next: McpServerConfig,
}

/// Post-commit lifecycle work collected across a transaction's mutation plan
/// and applied only after the registry write has landed (and the lock is
/// released).
#[derive(Default)]
struct PostCommit {
    /// Replaced entries whose URL changed: invalidate the old grant / clear
    /// the OAuth account when leaving HTTP.
    url_changes: Vec<UrlChange>,
    /// Server ids whose OAuth account must be cleared (delete / reset).
    cleared_ids: Vec<McpServerId>,
}

/// How a transaction loads the existing registry.
#[derive(Clone, Copy)]
enum LoadPolicy {
    /// Parse strictly: a missing file is the empty starting value; any other
    /// read failure refuses the write and leaves the file untouched.
    Strict,
    /// Best-effort for [`McpRegistry::reset`] only: corrupt /
    /// unknown-version parses as empty, because reset exists to overwrite
    /// exactly the files the strict load refuses.
    Wide,
}

impl McpRegistry {
    /// Bind a registry to `path` (`<app_data>/mcp.json`) with an injected
    /// OAuth secret store.
    pub fn new(path: PathBuf, oauth_store: Arc<dyn SecretStore>) -> Self {
        Self {
            path,
            write_lock: Arc::new(Mutex::new(())),
            oauth_store,
        }
    }

    /// The registry file path (for tests / diagnostics).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Shared access to the OAuth record store (issue #1868).
    pub fn oauth_store(&self) -> Arc<dyn SecretStore> {
        Arc::clone(&self.oauth_store)
    }

    // --- Reads ---------------------------------------------------------------

    /// Read-only snapshot of the configured registry (issue #301 slice
    /// C-gw): every server, enabled or not (the settings list renders the
    /// disabled rows too). The turn's effective set filters `enabled`.
    /// Honest-degrades a corrupt/unknown-version file to an empty list with a
    /// warn: a broken MCP file must not block a turn.
    pub fn servers(&self) -> Vec<McpServerConfig> {
        crate::mcp::store::read_at(&self.path).servers
    }

    /// Strict read for callers that must not mistake a degraded read for an
    /// empty registry (issue #1761): a present-but-unreadable file is an
    /// error instead of the defaults, so drift diagnosis can stay silent
    /// rather than report every server as missing. An absent file keeps the
    /// empty semantics. The error carries `"{reason}: {path}"`.
    pub fn try_servers(&self) -> Result<Vec<McpServerConfig>, String> {
        Self::parse_or_empty(&self.path).map(|registry| registry.servers)
    }

    // --- Writes --------------------------------------------------------------

    /// Upsert one MCP server into the registry: mint a uuid v4 id when the
    /// incoming id is empty (a new server from the frontend), fill
    /// `display_name` from the id when empty, replace an existing entry with
    /// the same id or append. Returns the finalized config (with the stable
    /// id) so the IPC hands it back to the frontend.
    pub fn upsert(&self, server: McpServerConfig) -> Result<McpServerConfig, McpStoreWriteError> {
        self.validate_save(&server)?;
        let (stored, _written) = self.transact(LoadPolicy::Strict, |registry, effects| {
            Self::plan_upsert(registry, effects, server)
        })?;
        Ok(stored)
    }

    /// Upsert a batch of MCP servers in ONE read-modify-write. The plugin
    /// install (#1757) commits a package's servers together, so a failure
    /// part-way cannot persist a subset; each entry passes the same
    /// validation as the single-server path before the lock is taken.
    pub fn upsert_many(&self, servers: Vec<McpServerConfig>) -> Result<(), McpStoreWriteError> {
        for server in &servers {
            self.validate_save(server)?;
        }
        self.transact(LoadPolicy::Strict, move |registry, effects| {
            for server in servers {
                Self::plan_upsert(registry, effects, server);
            }
        })?;
        Ok(())
    }

    /// Remove MCP servers by id in ONE read-modify-write -- the plugin
    /// install rollback path (#1757). Idempotent: unknown ids are ignored.
    pub fn remove_many(&self, ids: &[McpServerId]) -> Result<(), McpStoreWriteError> {
        self.transact(LoadPolicy::Strict, |registry, effects| {
            registry.servers.retain(|server| !ids.contains(&server.id));
            effects.cleared_ids.extend(ids.iter().cloned());
        })?;
        Ok(())
    }

    /// Remove one MCP server by id (the settings delete IPC). Idempotent:
    /// an unknown id is ignored. Returns the updated full list so the frontend
    /// syncs without a re-fetch. Deleting a server clears its OAuth account
    /// (issue #1868).
    pub fn remove(&self, id: &McpServerId) -> Result<Vec<McpServerConfig>, McpStoreWriteError> {
        let ((), written) = self.transact(LoadPolicy::Strict, |registry, effects| {
            registry.servers.retain(|server| &server.id != id);
            effects.cleared_ids.push(id.clone());
        })?;
        Ok(written.servers)
    }

    /// Reset the MCP registry to the empty document (the settings corrupt-read
    /// reset entry). Overwrites a corrupt or unknown-version file atomically;
    /// works even when no file exists yet. The pre-overwrite read is
    /// deliberately wide (best-effort ids, failure -> empty): reset exists to
    /// heal exactly the files the strict RMW loads refuse.
    pub fn reset(&self) -> Result<Vec<McpServerConfig>, McpStoreWriteError> {
        let ((), written) = self.transact(LoadPolicy::Wide, |registry, effects| {
            effects
                .cleared_ids
                .extend(registry.servers.iter().map(|server| server.id.clone()));
            *registry = McpServerRegistry::default();
        })?;
        Ok(written.servers)
    }

    // --- Transaction core ----------------------------------------------------

    /// Run one registry read-modify-write: acquire the write lock, load the
    /// registry with the caller's strategy, let `plan` mutate it while
    /// recording post-commit effects, persist atomically, release the lock,
    /// then apply the effects. A validation failure (before this call), load
    /// failure or write failure leaves the original file untouched and never
    /// runs effects.
    fn transact<T>(
        &self,
        load: LoadPolicy,
        plan: impl FnOnce(&mut McpServerRegistry, &mut PostCommit) -> T,
    ) -> Result<(T, McpServerRegistry), McpStoreWriteError> {
        let mut effects = PostCommit::default();
        let (outcome, written) = {
            let _guard = self
                .write_lock
                .lock()
                .expect("MCP registry write_lock poisoned");
            let mut registry = match load {
                LoadPolicy::Strict => {
                    Self::parse_or_empty(&self.path).map_err(McpStoreWriteError::Read)?
                }
                LoadPolicy::Wide => crate::mcp::store::parse_at(&self.path).unwrap_or_default(),
            };
            let outcome = plan(&mut registry, &mut effects);
            let written = crate::mcp::store::write_at(&self.path, &registry)?;
            (outcome, written)
        };
        self.apply_post_commit(effects);
        Ok((outcome, written))
    }

    /// Parse the registry, treating a missing file as the empty starting
    /// value and any other read failure as `"{reason}: {path}"`. Shared by
    /// the strict read ([`Self::try_servers`]) and the strict RMW load.
    fn parse_or_empty(path: &Path) -> Result<McpServerRegistry, String> {
        match crate::mcp::store::parse_at(path) {
            Ok(reg) => Ok(reg),
            Err(McpStoreReadError::Missing) => Ok(McpServerRegistry::default()),
            Err(reason) => Err(format!("{reason}: {}", path.display())),
        }
    }

    /// Apply one upsert to the registry inside a transaction and record the
    /// URL change when an existing entry was replaced. Shared by single and
    /// batch writes.
    fn plan_upsert(
        registry: &mut McpServerRegistry,
        effects: &mut PostCommit,
        server: McpServerConfig,
    ) -> McpServerConfig {
        let previous = registry.get(&server.id).cloned();
        let stored = registry.upsert(server);
        if let Some(previous) = previous {
            effects.url_changes.push(UrlChange {
                previous,
                next: stored.clone(),
            });
        }
        stored
    }

    /// Apply post-commit lifecycle work once the registry write has landed.
    fn apply_post_commit(&self, effects: PostCommit) {
        for change in effects.url_changes {
            self.handle_mcp_url_change(&change.previous, &change.next);
        }
        self.clear_mcp_oauth_accounts(&effects.cleared_ids);
    }

    // --- Validation ----------------------------------------------------------

    /// Save-time validation shared by single and batch writes, run outside the
    /// lock so a refusal fails fast and leaves the file untouched: the
    /// header-face guard (issue #901) then the static-Authorization / stored
    /// OAuth-grant exclusivity check (issue #1868).
    fn validate_save(&self, server: &McpServerConfig) -> Result<(), McpStoreWriteError> {
        crate::mcp::config::validate_mcp_server_headers(server)
            .map_err(McpStoreWriteError::Validation)?;
        self.validate_mcp_oauth_exclusivity(server)
    }

    /// Save-time validation (issue #1868): a static `Authorization` header
    /// (plain or keychain face) and a stored OAuth grant are mutually
    /// exclusive. A save that would make them coexist is refused.
    fn validate_mcp_oauth_exclusivity(
        &self,
        server: &McpServerConfig,
    ) -> Result<(), McpStoreWriteError> {
        if server.id.as_str().is_empty()
            || !matches!(
                crate::mcp::oauth::McpAuthMode::of(server),
                crate::mcp::oauth::McpAuthMode::Static
            )
        {
            return Ok(());
        }
        let McpTransport::Http { url, .. } = &server.transport else {
            return Ok(());
        };
        let binding = crate::mcp::oauth::OAuthBinding::new(
            self.oauth_store.clone(),
            server.id.clone(),
            url.clone(),
        );
        let has_grant = binding
            .has_grant()
            .map_err(McpStoreWriteError::Validation)?;
        if has_grant {
            return Err(McpStoreWriteError::Validation(format!(
                "MCP server `{}`: a static Authorization header cannot coexist with a stored \
                 OAuth grant -- sign out OAuth first or remove the Authorization header",
                server.id
            )));
        }
        Ok(())
    }

    // --- Post-commit effects -------------------------------------------------

    /// After a successful registry write, apply the URL-change lifecycle
    /// (issue #1868): a changed endpoint invalidates the old OAuth grant and
    /// marks the server as needing authorization; leaving HTTP clears the
    /// account outright.
    fn handle_mcp_url_change(&self, previous: &McpServerConfig, next: &McpServerConfig) {
        let old_url = match &previous.transport {
            McpTransport::Http { url, .. } => Some(url.as_str()),
            McpTransport::Stdio { .. } => None,
        };
        let new_url = match &next.transport {
            McpTransport::Http { url, .. } => Some(url.as_str()),
            McpTransport::Stdio { .. } => None,
        };
        if old_url == new_url {
            return;
        }
        let result = match new_url {
            Some(url) => crate::mcp::oauth::OAuthBinding::new(
                self.oauth_store.clone(),
                next.id.clone(),
                url.to_string(),
            )
            .invalidate_url(),
            None => {
                crate::mcp::oauth::OAuthBinding::account(self.oauth_store.clone(), next.id.clone())
                    .clear()
            }
        };
        if let Err(e) = result {
            log::warn!(
                target: "toptopduck::mcp",
                "MCP server {} OAuth cleanup after URL change failed: {e}",
                next.id
            );
        }
    }

    fn clear_mcp_oauth_accounts(&self, ids: &[McpServerId]) {
        for id in ids {
            // Account-level clear: the URL binding is irrelevant.
            let binding =
                crate::mcp::oauth::OAuthBinding::account(self.oauth_store.clone(), id.clone());
            if let Err(e) = binding.clear() {
                log::warn!(
                    target: "toptopduck::mcp",
                    "MCP server {} OAuth account cleanup on delete failed: {e}",
                    id
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::{McpServerId, MCP_REGISTRY_FORMAT_VERSION};
    use crate::mcp::oauth::{
        load_record, write_record, McpOAuthRecord, MemorySecretStore, OAuthBinding,
    };
    use std::collections::BTreeMap;

    /// A registry bound to a tempdir `<dir>/mcp.json` with an in-memory OAuth
    /// secret store. The sibling `<dir>/config.json` path is never touched by
    /// MCP writes (ADR-0166 failure-domain isolation).
    fn registry() -> (tempfile::TempDir, McpRegistry) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(crate::mcp::store::MCP_STORE_FILE_NAME);
        let store = Arc::new(MemorySecretStore::default());
        (dir, McpRegistry::new(path, store))
    }

    fn config_path(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("config.json")
    }

    // --- MCP header-face write boundary (issue #901) -------------------------

    #[test]
    fn upsert_refuses_an_invalid_header_face_leaving_the_file_untouched() {
        // The deepest write boundary (issue #901): an MCP server whose header
        // face is invalid (a control-char value, or a secret-named configured
        // header that the read-time scan would nuke the whole file over at
        // the next launch) is refused BEFORE any file write -- pinning the
        // call site inside `McpRegistry::upsert`, not just the validator.
        let (dir, registry) = registry();
        let make = |headers: BTreeMap<String, String>| McpServerConfig {
            id: McpServerId("remote".into()),
            display_name: "Remote".into(),
            transport: McpTransport::Http {
                url: "https://example.test/mcp".into(),
                headers,
            },
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        };
        let mut cr_value = BTreeMap::new();
        cr_value.insert("X-Ok-Name".to_string(), "a\rb".to_string());
        let mut secret_named = BTreeMap::new();
        secret_named.insert("Authorization".to_string(), "Bearer literal".to_string());
        for server in [make(cr_value), make(secret_named)] {
            let err = registry
                .upsert(server)
                .expect_err("an invalid header face must be refused");
            assert!(
                matches!(err, McpStoreWriteError::Validation(_)),
                "the refusal is a named validation, got: {err}"
            );
        }
        // Fail-fast: the validation runs before the write, so a first launch
        // (no file yet) never materializes one (neither mcp.json nor the
        // sibling app-config file).
        assert!(
            !registry.path().exists(),
            "a refused upsert must not create the MCP registry file"
        );
        assert!(
            !config_path(&dir).exists(),
            "an MCP write never creates the app-config file"
        );
    }

    // --- RMW read strictness (issue #602, ADR-0166) --------------------------

    #[test]
    fn mcp_rmw_entries_refuse_a_corrupt_registry_and_reset_recovers() {
        // The independent MCP registry has its own strict read for writes:
        // corrupt/unknown-version bytes are never silently replaced by a
        // single write, while the explicit reset entry heals the file.
        let (dir, registry) = registry();
        let corrupt = b"{ this is not json";
        std::fs::write(registry.path(), corrupt).expect("seed corrupt mcp.json");
        let sibling_config = b"sibling app-config stays untouched";
        std::fs::write(config_path(&dir), sibling_config).expect("seed sibling config.json");
        let server = McpServerConfig {
            id: McpServerId(String::new()),
            display_name: String::new(),
            transport: McpTransport::stdio("/bin/srv", Vec::new()),
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        };
        registry
            .upsert(server)
            .expect_err("upsert refuses a corrupt registry");
        registry
            .upsert_many(Vec::new())
            .expect_err("batch upsert refuses a corrupt registry");
        registry
            .remove_many(&[McpServerId("x".into())])
            .expect_err("batch remove refuses a corrupt registry");
        registry
            .remove(&McpServerId("x".into()))
            .expect_err("remove one refuses a corrupt registry");
        assert_eq!(
            std::fs::read(registry.path()).expect("file still there"),
            corrupt,
            "no silent rewrite over the corrupt registry"
        );
        // The turn-path read degrades; the typed read reports the error.
        assert!(registry.servers().is_empty());
        assert!(registry.try_servers().is_err());
        // Failure domain: the corrupt MCP file leaves the sibling app-config
        // file byte-for-byte untouched (ADR-0166).
        assert_eq!(
            std::fs::read(config_path(&dir)).expect("sibling config still there"),
            sibling_config,
            "MCP writes never touch the app-config file"
        );

        // Reset is the explicit healing entry.
        let left = registry.reset().expect("reset overwrites");
        assert!(left.is_empty());
        let healed = std::fs::read_to_string(registry.path()).expect("healed file");
        let value: serde_json::Value = serde_json::from_str(&healed).unwrap();
        assert_eq!(value["format_version"], MCP_REGISTRY_FORMAT_VERSION);
        assert_eq!(value["servers"], serde_json::json!([]));
        assert!(registry.try_servers().is_ok());
    }

    // --- MCP server CRUD (issue #301 slice B) --------------------------------

    #[test]
    fn remove_mcp_server_deletes_by_id_returns_survivors_and_is_idempotent() {
        // ADR-0166: the settings delete IPC's happy path. The registry
        // removes by id under the write lock, RETURNS the updated full
        // list (the pane syncs without a re-fetch), the file agrees with
        // the return value, and an unknown id is a no-op leaving the
        // registry intact.
        let (_dir, registry) = registry();
        let make = |name: &str| McpServerConfig {
            id: McpServerId(String::new()),
            display_name: name.into(),
            transport: McpTransport::stdio("/bin/srv", Vec::new()),
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        };
        let a = registry.upsert(make("Alpha")).expect("upsert a");
        let b = registry.upsert(make("Beta")).expect("upsert b");

        let left = registry.remove(&a.id).expect("remove");
        assert_eq!(
            left.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec![b.id.as_str()],
            "the return value is the surviving full list"
        );
        let on_disk = registry.servers();
        assert_eq!(on_disk.len(), 1, "the file agrees with the return value");
        assert_eq!(on_disk[0].id, b.id);

        let again = registry
            .remove(&McpServerId("no-such-id".into()))
            .expect("an unknown id is a no-op");
        assert_eq!(again.len(), 1, "the intact list comes back");
    }

    #[test]
    fn upsert_mcp_server_mints_id_and_persists_across_loads() {
        // The upsert does load -> registry.upsert (mint id + fill
        // display_name) -> store. A reload sees the finalized server, proving
        // the write_lock-protected round-trip lands the new server on disk.
        let (dir, registry) = registry();
        let incoming = McpServerConfig {
            id: McpServerId(String::new()),
            display_name: String::new(),
            transport: McpTransport::stdio("/bin/github-mcp", Vec::new()),
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        };
        let stored = registry.upsert(incoming).expect("upsert");
        assert_ne!(stored.id.as_str(), "");
        assert_eq!(stored.display_name, stored.id.as_str());
        let reloaded = registry.servers();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].id, stored.id);
        // ADR-0166: the server lives only in <app_data>/mcp.json, never in
        // app-config (the app-config file may not even exist yet).
        assert!(registry.path().exists(), "mcp.json is written");
        let on_disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(registry.path()).unwrap()).unwrap();
        assert_eq!(on_disk["format_version"], MCP_REGISTRY_FORMAT_VERSION);
        assert_eq!(on_disk["servers"][0]["id"], stored.id.as_str());
        assert!(
            !config_path(&dir).exists(),
            "app-config never carries mcp_servers"
        );
    }

    #[test]
    fn upsert_mcp_server_replaces_existing_by_id() {
        // Re-upserting with the same id replaces (not appends) + persists.
        let (_dir, registry) = registry();
        let first = McpServerConfig {
            id: McpServerId("stable-id".into()),
            display_name: "Old".into(),
            transport: McpTransport::stdio("/bin/old", Vec::new()),
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        };
        registry.upsert(first).expect("first upsert");
        let updated = McpServerConfig {
            id: McpServerId("stable-id".into()),
            display_name: "New".into(),
            transport: McpTransport::stdio("/bin/new", vec!["--flag".into()]),
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        };
        registry.upsert(updated).expect("second upsert");
        let reloaded = registry.servers();
        assert_eq!(reloaded.len(), 1, "replace not append");
        assert_eq!(reloaded[0].display_name, "New");
    }

    #[test]
    fn upsert_mcp_server_concurrent_writers_do_not_lose_servers() {
        // I1 regression: upsert holds write_lock across the full
        // load -> mutate -> store (same contract as store). Multiple
        // concurrent upserts must each land their server (no lost-update) and the
        // test must complete (no deadlock). Without the full-window lock two
        // interleaved read-modify-write transactions would drop whichever wrote
        // first, orphaning its keychain anchor.
        use std::thread;

        let (_dir, registry) = registry();
        let labels: Vec<String> = (0..8).map(|i| format!("srv-{i}")).collect();
        let handles: Vec<_> = labels
            .iter()
            .map(|label| {
                let registry = registry.clone();
                let server = McpServerConfig {
                    id: McpServerId(String::new()),
                    display_name: label.clone(),
                    transport: McpTransport::stdio("/bin/srv", Vec::new()),
                    env: BTreeMap::new(),
                    keychain_env_keys: Vec::new(),
                    keychain_header_keys: Vec::new(),
                    timeout_ms: None,
                    enabled: true,
                };
                thread::spawn(move || registry.upsert(server).expect("upsert").id)
            })
            .collect();
        let ids: Vec<McpServerId> = handles
            .into_iter()
            .map(|h| h.join().expect("worker thread panicked"))
            .collect();
        // Every minted id landed -- no lost update (order is scheduler-dependent,
        // so check membership, not order).
        let servers = registry.servers();
        assert_eq!(
            servers.len(),
            labels.len(),
            "concurrent upserts lost a server"
        );
        for id in &ids {
            assert!(
                servers.iter().any(|s| &s.id == id),
                "concurrent upsert lost server {id}"
            );
        }
    }

    #[test]
    fn reset_on_a_valid_registry_clears_every_removed_account() {
        // The wide-read branch: a valid registry's ids are captured before the
        // empty document overwrites it, and each OAuth account is cleared.
        let (_dir, registry) = registry();
        let make = |id: &str| McpServerConfig {
            id: McpServerId(id.into()),
            display_name: id.into(),
            transport: McpTransport::Http {
                url: "https://example.test/mcp".into(),
                headers: BTreeMap::new(),
            },
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        };
        for id in ["a", "b"] {
            registry.upsert(make(id)).expect("seed server");
            write_record(
                registry.oauth_store().as_ref(),
                &McpServerId(id.into()),
                &McpOAuthRecord {
                    server_url: "https://example.test/mcp".into(),
                    ..Default::default()
                },
            )
            .expect("seed OAuth record");
        }
        let left = registry.reset().expect("reset");
        assert!(left.is_empty(), "reset returns the empty list");
        assert!(registry.servers().is_empty());
        for id in ["a", "b"] {
            assert!(
                load_record(registry.oauth_store().as_ref(), &McpServerId(id.into()))
                    .expect("load record")
                    .is_none(),
                "reset clears the OAuth account for {id}"
            );
        }
    }

    // --- Batch / single parity -----------------------------------------------

    #[test]
    fn batch_upsert_and_remove_match_single_call_effects() {
        // `upsert_many` / `remove_many` share `transact` with the single
        // calls, so both the registry bytes and the OAuth lifecycle effects
        // (URL-change invalidation, delete account cleanup) must be identical.
        let old_url = "https://old.example.test/mcp";
        let new_url = "https://new.example.test/mcp";
        let http = |id: &str, url: &str| McpServerConfig {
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
        };
        let seed_record = |registry: &McpRegistry, id: &str, url: &str| {
            write_record(
                registry.oauth_store().as_ref(),
                &McpServerId(id.into()),
                &McpOAuthRecord {
                    server_url: url.into(),
                    ..Default::default()
                },
            )
            .expect("seed OAuth record");
        };
        let id_a = McpServerId("a".into());
        let id_b = McpServerId("b".into());

        let (_dir_batch, batch) = registry();
        let (_dir_single, single) = registry();
        for registry in [&batch, &single] {
            registry.upsert(http("a", old_url)).expect("seed a");
            seed_record(registry, "a", old_url);
        }

        // Upsert both: `a` changes URL, `b` is new.
        batch
            .upsert_many(vec![http("a", new_url), http("b", new_url)])
            .expect("batch upsert");
        single.upsert(http("a", new_url)).expect("single upsert a");
        single.upsert(http("b", new_url)).expect("single upsert b");

        assert_eq!(batch.servers(), single.servers(), "registry parity");
        assert_eq!(
            std::fs::read(batch.path()).expect("batch file"),
            std::fs::read(single.path()).expect("single file"),
            "on-disk registry parity"
        );
        for registry in [&batch, &single] {
            let record = load_record(registry.oauth_store().as_ref(), &id_a)
                .expect("load record")
                .expect("record kept as needs-auth marker");
            assert_eq!(record.server_url, new_url, "old grant bound to the new URL");
            assert!(record.credentials.is_none(), "old grant invalidated");
            assert_eq!(
                OAuthBinding::new(registry.oauth_store(), id_a.clone(), new_url.into())
                    .status()
                    .expect("status"),
                Some(crate::mcp::oauth::McpAuthStatus::Unauthorized),
                "URL change marks the server as needing authorization"
            );
        }

        // Seed a record for each server, then remove both.
        for registry in [&batch, &single] {
            seed_record(registry, "a", new_url);
            seed_record(registry, "b", new_url);
        }
        batch
            .remove_many(&[id_a.clone(), id_b.clone()])
            .expect("batch remove");
        single.remove(&id_a).expect("single remove a");
        single.remove(&id_b).expect("single remove b");

        assert!(batch.servers().is_empty(), "batch registry cleared");
        assert!(single.servers().is_empty(), "single registry cleared");
        assert_eq!(
            std::fs::read(batch.path()).expect("batch file"),
            std::fs::read(single.path()).expect("single file"),
            "on-disk removal parity"
        );
        for registry in [&batch, &single] {
            for id in [&id_a, &id_b] {
                assert!(
                    load_record(registry.oauth_store().as_ref(), id)
                        .expect("load record")
                        .is_none(),
                    "delete clears the OAuth account for {id}"
                );
            }
        }
    }
}
