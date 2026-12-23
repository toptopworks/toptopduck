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
