//! Shared helpers for the integration-test binaries. A file under tests/ is
//! its own test binary; a subdirectory file like this one is NOT, so it is
//! only compiled where a suite declares `mod common;`.

use toptopduck_lib::provider::keychain::KeychainStore;

/// Keychain factory for the blackbox suites (issue #730). On Linux, pins the
/// keyring default to the in-memory mock before the first construction: CI's
/// ubuntu runners have no Secret Service daemon, and the suites were written
/// against the pre-#730 mock baseline. Windows/macOS keep the real OS
/// keychain (their CI baseline). Every test that builds a keychain goes
/// through here, so the pin lands before that test's first OS entry access
/// (one deliberate exception: keychain_degrade_linux.rs bypasses the factory
/// to keep the real backend).
#[cfg(target_os = "linux")]
pub fn keychain() -> KeychainStore {
    toptopduck_lib::provider::keychain::pin_mock_keyring();
    KeychainStore::new()
}

/// Non-Linux twin: no pin, the real platform keychain stays the baseline.
#[cfg(not(target_os = "linux"))]
pub fn keychain() -> KeychainStore {
    KeychainStore::new()
}

/// Block a future on the client's shared runtime. Calls that carry live IO
/// (SSE streams above all) must have every poll on that one runtime -- a
/// throwaway current-thread runtime per call leaves the carried IO's wakers
/// bound to a dead runtime and the next call dies mid-body ("error decoding
/// response body").
// Only the MCP suites that share this module drive futures; the other
// blackbox binaries pulling `mod common` do not, and dead_code would fire
// per-binary.
#[allow(dead_code)]
pub fn drive<F: std::future::Future>(fut: F) -> F::Output {
    toptopduck_lib::mcp::client::block_on(fut)
}

/// In-process persistent keychain for tests that WRITE a secret and then
/// connect through the aggregator / probe. `keyring`'s built-in mock keeps its
/// password inside a single `Entry` (`EntryOnly`), so a value written via
/// `set_mcp_secret` never reads back through the next `Entry::new`. This
/// builder shares one process-local map instead (installed once, after the
/// Linux CI mock pin so this builder is always the last writer of the
/// process-global default -- reads of absent keys still answer `NoEntry`).
#[allow(dead_code)]
pub fn persistent_keychain() -> KeychainStore {
    use std::any::Any;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    use keyring::credential::{
        Credential, CredentialApi, CredentialBuilderApi, CredentialPersistence,
    };

    static STORE: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();
    fn store() -> &'static Mutex<HashMap<String, Vec<u8>>> {
        STORE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    #[derive(Debug)]
    struct SharedCredential {
        key: String,
    }

    impl CredentialApi for SharedCredential {
        fn set_secret(&self, secret: &[u8]) -> keyring::Result<()> {
            store()
                .lock()
                .expect("shared keychain poisoned")
                .insert(self.key.clone(), secret.to_vec());
            Ok(())
        }

        fn get_secret(&self) -> keyring::Result<Vec<u8>> {
            store()
                .lock()
                .expect("shared keychain poisoned")
                .get(&self.key)
                .cloned()
                .ok_or(keyring::Error::NoEntry)
        }

        fn delete_credential(&self) -> keyring::Result<()> {
            match store()
                .lock()
                .expect("shared keychain poisoned")
                .remove(&self.key)
            {
                Some(_) => Ok(()),
                None => Err(keyring::Error::NoEntry),
            }
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[derive(Debug)]
    struct SharedCredentialBuilder;

    impl CredentialBuilderApi for SharedCredentialBuilder {
        fn build(
            &self,
            _target: Option<&str>,
            service: &str,
            user: &str,
        ) -> keyring::Result<Box<Credential>> {
            Ok(Box::new(SharedCredential {
                key: format!("{service}:{user}"),
            }))
        }

        fn as_any(&self) -> &dyn Any {
            self
        }

        fn persistence(&self) -> CredentialPersistence {
            CredentialPersistence::ProcessOnly
        }
    }

    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        // Land the Linux mock pin BEFORE installing the shared builder:
        // keyring's default builder is last-writer-wins, so a `common::keychain()`
        // mock flip landing after this point would strand writes in the
        // EntryOnly mock. Pinning first makes the shared builder the final
        // writer under every dispatch ordering.
        #[cfg(target_os = "linux")]
        toptopduck_lib::provider::keychain::pin_mock_keyring();
        keyring::set_default_credential_builder(Box::new(SharedCredentialBuilder));
    });
    KeychainStore::new()
}
