//! Key isolation (ADR-0029 invariant 3): the decrypted API key lives only in
//! the Rust core process. The frontend never holds it -- it sends the key once
//! via IPC to be stored, and thereafter learns only "is one set?" (a bool). The
//! provider fetches the key per turn from the OS keychain and attaches it to the
//! LLM HTTP call (which the Rust core, not the webview, places).
//!
//! As of ADR-0038 / issue #53, [`KeychainStore`] is **key-only**. The non-secret
//! provider config (`{base_url, model}`) moved to the app-config file -- the
//! keychain is no longer its home. A legacy `provider-config` keychain entry
//! from an older build is surfaced via [`KeychainStore::fetch_legacy_provider_blob`]
//! so [`crate::provider::LiveProviderConfig`] can seed app-config on first launch
//! (one-time migration), then cleared via [`KeychainStore::clear_legacy_provider_config`].
//! The key itself NEVER enters app-config (ADR-0038 secrets-never, enforced
//! structurally -- the app-config model has no key field -- plus a read-time
//! secret scan).
//!
//! [`KeychainStore`] is stateless -- each call opens the OS entry fresh, so the
//! provider and the IPC commands always see the live key without caching (a user
//! who clears the key sees the next turn refuse, not a stale copy).

use keyring::Entry;

use super::prompt::ResponseLocale;
use crate::model::{ProfileId, Protocol};

/// Read-only provider configuration + key access. The provider depends on this
/// abstraction so its unit tests inject fixed values ([`StaticConfig`]) instead
/// of touching the OS keychain; production wires
/// [`crate::provider::LiveProviderConfig`] (key from this keychain + baseURL/model
/// from app-config, ADR-0038).
pub trait ProviderConfigSource: Send + Sync {
    /// The decrypted API key, or `None` when none is stored (the provider then
    /// refuses the turn as not-wired -- ADR-0028 `NotWired`).
    fn api_key(&self) -> Option<String>;
    /// The Anthropic-protocol endpoint base URL (ADR-0019: configurable
    /// `baseURL`, default Anthropic direct).
    fn base_url(&self) -> String;
    /// The active profile's pinned model id, or `None` when it pins none
    /// (ADR-0154): the turn then runs on the session's posture selection, or
    /// refuses as `NoModel` when nothing is selected.
    fn model(&self) -> Option<String>;
    /// The resolved response locale (ADR-0052, issue #78). Drives ONLY the
    /// locale directive appended to the system prompt -- never enters
    /// [`super::ProviderRequest`] and never crosses IPC from the frontend. The
    /// source resolves the "system" preference to a concrete locale itself
    /// (reading the OS locale), so the provider stays free of that concern.
    fn locale(&self) -> ResponseLocale;
    /// The active profile's wire protocol (ADR-0064, issue #152). Drives the
    /// per-turn facts reads in [`crate::provider::LiveProvider`] -- read
    /// fresh each turn so a protocol switch on the active profile lands the
    /// next turn on the new adapter.
    fn protocol(&self) -> Protocol;
    /// The active profile's display label for the turn's usage attribution
    /// (#1862; read per turn, same freshness as the model/protocol reads).
    /// `None` when no profile is active or the label is blank -- the built-in
    /// turn's attribution then omits the provider half rather than inventing
    /// one.
    fn provider_label(&self) -> Option<String> {
        None
    }
}

/// Service/account coordinates for the keychain entries. The API-key account is
/// PER-PROFILE (ADR-0064): `key-<profile_id>`, so each profile's key is isolated
/// in its own OS entry. The pre-#150 single-slot `anthropic-api-key` entry is
/// NOT migrated and NOT cleaned up (ADR-0064: orphan is harmless; dev machines
/// re-set their key under the new account). The provider-config account is a
/// LEGACY migration source only (ADR-0038 moved its contents to app-config); it
/// is read once on first launch and best-effort cleared.
const SERVICE: &str = "toptopduck";
const KEY_ACCOUNT_PREFIX: &str = "key-";
const CONFIG_ACCOUNT: &str = "provider-config";

/// The keychain account for a profile's API key (ADR-0064): `key-<profile_id>`.
fn key_account(profile_id: &ProfileId) -> String {
    format!("{KEY_ACCOUNT_PREFIX}{profile_id}")
}

/// Production keychain-backed store (ADR-0029 invariant 3). Key-only as of
/// ADR-0038: the non-secret provider config moved to app-config. Stateless and
/// cheap to clone (no fields); managed as Tauri state (inside
/// [`crate::provider::LiveProviderConfig`]) for the IPC commands, and the real
/// provider fetches the key per turn via the [`ProviderConfigSource`] impl on
/// [`crate::provider::LiveProviderConfig`].
#[derive(Clone)]
pub struct KeychainStore;

// Hand-written instead of derived so `default()` shares `new()`'s path --
// including the cfg(test) mock pin. A derived Default would bypass it and
// hand unit tests the real backend on daemon-less CI.
impl Default for KeychainStore {
    fn default() -> Self {
        Self::new()
    }
}

impl KeychainStore {
    pub fn new() -> Self {
        // Unit tests run in this crate's own process, so this cfg(test) hook
        // pins the CI mock for them (issue #730; see pin_mock_keyring).
        // Integration-test binaries link the lib as an external crate, where
        // cfg(test) is inert -- they pin via tests/common::keychain instead.
        #[cfg(all(test, target_os = "linux"))]
        pin_mock_keyring();
        Self
    }

    // --- Generic secret accessors -------------------------------------------
    //
    // Thin wrappers over the `keyring` crate's `Entry` API for an arbitrary
    // account string under this app's single SERVICE. The provider's per-profile
    // key slots (`key-<id>`) and the MCP server secret slots (`mcp-<id>-<env_key>`,
    // issue #301) both build on top of these -- the account-format helpers live
    // in their respective domains, the keychain mechanics live here (DRY).

    /// Store `value` under `account` (ADR-0029 frontend-to-Rust one-shot).
    /// Thereafter the value never crosses IPC back out.
    pub fn set_secret(&self, account: &str, value: &str) -> Result<(), String> {
        let entry = Entry::new(SERVICE, account).map_err(keychain_err)?;
        entry.set_password(value).map_err(keychain_err)?;
        Ok(())
    }

    /// Read the value under `account`: `Ok(None)` when nothing is stored, `Err`
    /// when the OS keychain read failed (ADR-0029 trust root -- a failed read
    /// surfaces rather than diagnosing as "nothing stored", issue #243).
    pub fn get_secret(&self, account: &str) -> Result<Option<String>, String> {
        let entry = Entry::new(SERVICE, account).map_err(keychain_err)?;
        match entry.get_password() {
            Ok(value) => Ok(Some(value)),
            // No entry is not a failure: "nothing stored" is a legitimate state.
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(keychain_err(e)),
        }
    }

    /// Remove the value under `account`. Idempotent: a missing entry is success.
    /// Any other keychain error surfaces (ADR-0029 trust root -- a failed delete
    /// must not read as "removed" while the value still sits in the keyring).
    pub fn clear_secret(&self, account: &str) -> Result<(), String> {
        let entry = Entry::new(SERVICE, account).map_err(keychain_err)?;
        match entry.delete_credential() {
            Ok(()) => Ok(()),
            // Idempotent: clearing when nothing is stored is a no-op success.
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keychain_err(e)),
        }
    }

    /// Whether an API key is stored for the given profile (ADR-0064 per-profile
    /// slot `key-<profile_id>`), or the keychain read failure when the OS
    /// keychain itself could not be read. The `get_provider_config` +
    /// `list_provider_profiles` IPCs route here, propagating the fault to the
    /// frontend (issue #275) so the status surface renders "keychain
    /// unavailable" instead of misreading as "no key configured" -- the
    /// pre-#275 bool honest-degrade hid the fault behind a `false`. Three
    /// results: `Ok(true)` (key stored), `Ok(false)` (nothing stored -- a
    /// legitimate no-key state), `Err(detail)` (the read failed -- locked,
    /// service down, permission revoked, corrupt entry). The failure is logged
    /// here so a fault leaves a trail even when a caller honest-degrades it
    /// away; each call site logs independently, so a single outage surfaces
    /// once per read (not once globally).
    pub fn has_key_for(&self, profile_id: &ProfileId) -> Result<bool, String> {
        match self.fetch_key_for(profile_id) {
            Ok(Some(_)) => Ok(true),
            Ok(None) => Ok(false),
            Err(e) => {
                log::warn!("keychain has-key read failed for {profile_id}: {e}");
                Err(e)
            }
        }
    }

    /// Store the API key for the given profile under `key-<profile_id>`
    /// (ADR-0029 frontend-to-Rust one-shot; ADR-0064 per-profile slot).
    /// Thereafter the frontend never receives it back.
    pub fn set_key_for(&self, profile_id: &ProfileId, key: &str) -> Result<(), String> {
        self.set_secret(&key_account(profile_id), key)
    }

    /// Remove the stored key for the given profile. Idempotent: a missing entry
    /// is success. Any other keychain error is surfaced rather than swallowed --
    /// the OS keychain is the trust root for the key (ADR-0029), so a failed
    /// delete must not silently read as "key removed" while the key still sits
    /// in the keyring.
    pub fn clear_key_for(&self, profile_id: &ProfileId) -> Result<(), String> {
        self.clear_secret(&key_account(profile_id))
    }

    /// The stored API key for the given profile: `Ok(None)` when nothing is
    /// stored, `Err` when the OS keychain read failed (locked, service down,
    /// permission revoked, corrupt entry). Mirrors [`Self::clear_key_for`]'s
    /// trust-root handling (ADR-0029): the OS keychain is the trust root for
    /// the key, so a read failure is surfaced rather than swallowed into
    /// "nothing stored" -- a failed read must not diagnose as a missing / bad
    /// key (issue #243). The provider reads this per turn (stateless: each call
    /// opens the OS entry fresh) for the active profile.
    pub fn fetch_key_for(&self, profile_id: &ProfileId) -> Result<Option<String>, String> {
        self.get_secret(&key_account(profile_id))
    }

    /// Read the LEGACY provider-config blob (`{base_url, model}` JSON) that older
    /// builds stored in the keychain, or `None` when none is stored. ADR-0038
    /// moved this to app-config; this accessor exists ONLY for the one-time
    /// first-launch migration in [`crate::provider::LiveProviderConfig`]. A
    /// corrupt / unparseable blob yields `None` (the migration then falls back to
    /// app-config defaults) -- a corrupt legacy entry never bricks the app.
    pub fn fetch_legacy_provider_blob(&self) -> Option<String> {
        let entry = Entry::new(SERVICE, CONFIG_ACCOUNT).ok()?;
        entry.get_password().ok()
    }

    /// Best-effort delete of the legacy provider-config entry. Called after the
    /// migration seeds app-config so the stale non-secret blob does not linger.
    /// Idempotent and never fails the caller: a missing entry or a keychain error
    /// is swallowed (the migration already succeeded; cleanup is best-effort).
    pub fn clear_legacy_provider_config(&self) {
        let Ok(entry) = Entry::new(SERVICE, CONFIG_ACCOUNT) else {
            return;
        };
        let _ = entry.delete_credential();
    }
}

/// Map a keyring error to an English technical detail. Rides
/// [`StoreCommandError::KeychainFailure`](crate::commands::StoreCommandError)
/// (issue #130) into the frontend's technical-details fold; the user-facing
/// wording lives in the catalog, not here. No key is leaked (ADR-0029).
fn keychain_err(e: keyring::Error) -> String {
    format!("keychain access failed: {e}")
}

/// Pin keyring's default credential builder to the in-memory mock, once per
/// process (idempotent). Issue #730 turned Linux's default backend into the
/// real Secret Service, but CI's ubuntu runners have no daemon to serve it --
/// every read/write there would fault into the `Err` channel. The suites were
/// written against the pre-#730 in-memory mock (whose per-`Entry::new`
/// throwaway semantics the blackbox read paths tolerate), so tests pin the
/// mock to keep that baseline on CI. This is a TEST-ONLY seam: a real desktop
/// with a missing daemon must surface the fault (issue #243 honest degrade),
/// never silently degrade to a store whose writes vanish -- that is exactly
/// the write-and-forget bug #730 exists to fix.
#[doc(hidden)]
pub fn pin_mock_keyring() {
    static PINNED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    PINNED.get_or_init(|| {
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    });
}

/// Test double for [`ProviderConfigSource`]: fixed key + base URL + model +
/// locale + protocol, no OS access. Lets the real provider's HTTP/auth/parse
/// path run against a mockito server without any keychain (the orchestrator
/// integration test uses it too). Not used in production, where
/// [`crate::provider::LiveProviderConfig`] is wired.
pub struct StaticConfig {
    pub key: Option<String>,
    pub base_url: String,
    pub model: String,
    pub locale: ResponseLocale,
    /// The wire protocol the double reports (issue #152). Anthropic-adapter /
    /// pre-#152 mockito tests set [`Protocol::Anthropic`]; openai-adapter and
    /// routing tests set [`Protocol::Openai`].
    pub protocol: Protocol,
}

impl ProviderConfigSource for StaticConfig {
    fn api_key(&self) -> Option<String> {
        self.key.clone()
    }
    fn base_url(&self) -> String {
        self.base_url.clone()
    }
    fn model(&self) -> Option<String> {
        // The double always carries a model: the unpinned-profile refusal is
        // the live source's state (ADR-0154), pinned at the wiring seam's
        // facts gate, not something a fixed-value test double represents.
        Some(self.model.clone())
    }
    fn locale(&self) -> ResponseLocale {
        self.locale
    }
    fn protocol(&self) -> Protocol {
        self.protocol
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DEFAULT_PROVIDER_BASE_URL;

    #[test]
    fn key_account_is_profile_prefixed() {
        // ADR-0064: the per-profile keychain account is `key-<profile_id>`, so
        // each profile's key is isolated in its own OS entry. The pre-#150
        // single-slot `anthropic-api-key` account is NOT produced here.
        assert_eq!(key_account(&ProfileId("default".into())), "key-default");
        assert_eq!(key_account(&ProfileId("abc-123".into())), "key-abc-123");
    }

    #[test]
    fn static_config_returns_fixed_values() {
        let cfg = StaticConfig {
            key: Some("sk-test".into()),
            base_url: "https://example.test".into(),
            model: "claude-test".into(),
            locale: ResponseLocale::EnUS,
            protocol: Protocol::Anthropic,
        };
        assert_eq!(cfg.api_key().as_deref(), Some("sk-test"));
        assert_eq!(cfg.base_url(), "https://example.test");
        assert_eq!(cfg.model().as_deref(), Some("claude-test"));
        assert_eq!(cfg.locale(), ResponseLocale::EnUS);
        assert_eq!(cfg.protocol(), Protocol::Anthropic);
    }

    #[test]
    fn static_config_with_no_key_reports_none() {
        // The provider maps None -> NotWired; pin that the double carries it.
        let cfg = StaticConfig {
            key: None,
            base_url: DEFAULT_PROVIDER_BASE_URL.into(),
            model: "m".into(),
            locale: ResponseLocale::EnUS,
            protocol: Protocol::Anthropic,
        };
        assert!(cfg.api_key().is_none());
    }

    /// `default()` must share `new()`'s path, including the cfg(test) mock
    /// pin (issue #730): a regression to a derived Default bypasses the pin,
    /// and on a daemon-less Linux CI runner the real backend faults this read
    /// with `Err` while the pinned mock answers `Ok(None)`. Windows/macOS
    /// apply no pin either way, so the probe stays green there.
    #[cfg(target_os = "linux")]
    // Walking `default()` itself is the test -- clippy's suggested
    // `KeychainStore` literal would sidestep the exact path under test.
    #[allow(clippy::default_constructed_unit_structs)]
    #[test]
    fn default_shares_the_mock_pin_with_new() {
        assert!(
            KeychainStore::default()
                .get_secret("default-pin-probe")
                .is_ok(),
            "default() read faulted -- it no longer shares new()'s mock pin"
        );
    }
}
