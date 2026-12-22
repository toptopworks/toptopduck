//! MCP registry file IO (ADR-0166 Decision 1): the user-configured external
//! MCP servers live in their own versioned `<app_data>/mcp.json` document,
//! shaped `{ format_version, servers }`, with an independent atomic write,
//! write lock, header validation and secret-name scan. app-config stays
//! preferences-only (ADR-0038): a broken MCP file only affects the MCP list
//! (typed read error + settings reset entry), never the user's profiles.
//!
//! **Read**: [`parse_at`] surfaces a typed error for every failure mode;
//! [`read_at`] is the honest-degrade consumer (missing/corrupt -> empty
//! registry) used by the turn path so a broken file cannot block a turn.
//!
//! **Secrets-never**: the same raw-JSON scan app-config uses
//! ([`crate::app_config::io::find_scan_hit`]) rejects a hand-edited file
//! carrying a secret-named key or header; secret values live in the OS
//! keychain, never here (ADR-0029/0036/0038).

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::app_config::io::{find_scan_hit, ScanHit};
use crate::mcp::config::{McpServerRegistry, MCP_REGISTRY_FORMAT_VERSION};
use crate::persistence::io::{write_str_atomic, AtomicWriteError, WritePerms};

/// File name of the MCP registry under the OS app-data directory.
pub const MCP_STORE_FILE_NAME: &str = "mcp.json";

/// Why a typed registry read failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpStoreReadError {
    /// File not found (first launch, or a fresh install). Not really an error
    /// for the read consumers: the empty registry is the starting state.
    Missing,
    /// IO error reading the file (permission denied, etc.).
    Io(String),
    /// File content is not valid JSON.
    Parse(String),
    /// `format_version` is missing or not a number.
    VersionMissing,
    /// `format_version` is above the app's current -- a newer app made it.
    HigherVersion { found: u32, supported: u32 },
    /// `format_version` is below current (unknown/stale shape).
    LowerVersion { found: u32, supported: u32 },
    /// A secret-named key was detected in the raw JSON.
    SecretField(String),
    /// A malformed header name or value was detected inside a `headers`
    /// object.
    InvalidHeader(String),
}

impl std::fmt::Display for McpStoreReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Missing => write!(f, "file not found"),
            Self::Io(d) => write!(f, "io error: {d}"),
            Self::Parse(d) => write!(f, "parse error: {d}"),
            Self::VersionMissing => write!(f, "format_version missing or non-numeric"),
            Self::HigherVersion { found, supported } => write!(
                f,
                "format_version {found} > supported {supported} (newer app made this file)"
            ),
            Self::LowerVersion { found, supported } => write!(
                f,
                "format_version {found} < supported {supported} (unknown registry shape)"
            ),
            Self::SecretField(name) => {
                write!(f, "secret-named field `{name}` refused (secrets-never)")
            }
            Self::InvalidHeader(name) => {
                write!(
                    f,
                    "malformed header `{name}` refused (bad token or control character)"
                )
            }
        }
    }
}

/// Why an MCP registry write failed. Mirrors [`crate::app_config::WriteError`]
/// so the same read-modify-write and validation structure holds for the
/// independent artifact.
#[derive(Debug)]
pub enum McpStoreWriteError {
    /// The read half of a read-modify-write failed (corrupt file, version
    /// mismatch, transient IO). A missing file goes through the empty-registry
    /// branch instead.
    Read(String),
    Serialize(String),
    Io(String),
    Rename(String),
    /// The write was refused before touching the file: the payload failed a
    /// domain validation (e.g. an MCP server's header face).
    Validation(String),
}

impl std::fmt::Display for McpStoreWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Read(d) => write!(f, "read MCP registry for rewrite failed: {d}"),
            Self::Serialize(d) => write!(f, "serialize MCP registry failed: {d}"),
            Self::Io(d) => write!(f, "write MCP registry temp file failed: {d}"),
            Self::Rename(d) => write!(f, "replace MCP registry failed: {d}"),
            Self::Validation(d) => write!(f, "invalid MCP server config: {d}"),
        }
    }
}
impl std::error::Error for McpStoreWriteError {}

impl From<AtomicWriteError> for McpStoreWriteError {
    fn from(e: AtomicWriteError) -> Self {
        match e {
            AtomicWriteError::Io(d) => McpStoreWriteError::Io(d),
            AtomicWriteError::Rename(d) => McpStoreWriteError::Rename(d),
        }
    }
}

/// Parse the registry file, routing on `format_version` and scanning for
/// secret fields. [`read_at`] is the honest-degrade consumer; the strict
/// `Result` feeds the read-modify-write entries and the settings list (where a
/// broken file surfaces as a typed error with a reset entry).
pub(crate) fn parse_at(path: &Path) -> Result<McpServerRegistry, McpStoreReadError> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(McpStoreReadError::Missing)
        }
        Err(e) => return Err(McpStoreReadError::Io(e.to_string())),
    };
    let value: Value =
        serde_json::from_str(&text).map_err(|e| McpStoreReadError::Parse(e.to_string()))?;

    if let Some(found) = find_scan_hit(&value) {
        return Err(match found {
            ScanHit::Secret(name) => McpStoreReadError::SecretField(name),
            ScanHit::MalformedHeader(name) => McpStoreReadError::InvalidHeader(name),
        });
    }

    let raw = value
        .get("format_version")
        .and_then(|v| v.as_u64())
        .ok_or(McpStoreReadError::VersionMissing)?;
    let version = u32::try_from(raw).map_err(|_| McpStoreReadError::VersionMissing)?;
    if version > MCP_REGISTRY_FORMAT_VERSION {
        return Err(McpStoreReadError::HigherVersion {
            found: version,
            supported: MCP_REGISTRY_FORMAT_VERSION,
        });
    }
    if version < MCP_REGISTRY_FORMAT_VERSION {
        return Err(McpStoreReadError::LowerVersion {
            found: version,
            supported: MCP_REGISTRY_FORMAT_VERSION,
        });
    }

    serde_json::from_value(value).map_err(|e| McpStoreReadError::Parse(e.to_string()))
}

/// Read the registry, honest-degrading to an empty registry on any failure.
/// A missing file is the silent first-launch state; every other failure
/// (corrupt / version mismatch / secret carrying) logs a `log::warn!`
/// naming the reason. The turn path and read-only snapshots use this so a
/// broken MCP file never blocks other preferences or a turn.
pub(crate) fn read_at(path: &Path) -> McpServerRegistry {
    match parse_at(path) {
        Ok(reg) => reg,
        Err(McpStoreReadError::Missing) => McpServerRegistry::default(),
        Err(reason) => {
            log::warn!(
                "MCP registry read degraded to empty ({reason}): {}",
                path.display()
            );
            McpServerRegistry::default()
        }
    }
}

/// Write the registry atomically: normalize (pin `format_version`, dedupe
/// ids), serialize pretty JSON, then ride the shared atomic-write core
/// (issue #1348). A crash before the rename leaves the prior complete file
/// intact. Returns the normalized registry that landed on disk.
pub(crate) fn write_at(
    target: &Path,
    registry: &McpServerRegistry,
) -> Result<McpServerRegistry, McpStoreWriteError> {
    let mut normalized = registry.clone();
    normalized.normalize();
    let json = serde_json::to_string_pretty(&normalized)
        .map_err(|e| McpStoreWriteError::Serialize(e.to_string()))?;
    write_str_atomic(target, &json, WritePerms::Default).map_err(McpStoreWriteError::from)?;
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::{McpServerConfig, McpServerId, McpTransport};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn temp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(MCP_STORE_FILE_NAME);
        (dir, path)
    }

    fn server(id: &str, name: &str) -> McpServerConfig {
        McpServerConfig {
            id: McpServerId(id.into()),
            display_name: name.into(),
            transport: McpTransport::stdio("/bin/srv", Vec::new()),
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        }
    }

    #[test]
    fn write_then_read_round_trips_the_document_shape() {
        let (_dir, path) = temp();
        let mut reg = McpServerRegistry::default();
        reg.servers.push(server("github-mcp", "GitHub"));
        write_at(&path, &reg).expect("write");
        let on_disk: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk["format_version"], MCP_REGISTRY_FORMAT_VERSION);
        assert_eq!(on_disk["servers"][0]["id"], "github-mcp");
        assert_eq!(parse_at(&path).unwrap(), reg);
    }

    #[test]
    fn missing_file_is_the_missing_error_and_degrades_to_empty() {
        let (_dir, path) = temp();
        assert_eq!(parse_at(&path), Err(McpStoreReadError::Missing));
        assert!(read_at(&path).servers.is_empty());
    }

    #[test]
    fn corrupt_json_is_a_typed_parse_error_not_a_silent_empty() {
        let (_dir, path) = temp();
        fs::write(&path, b"not json {").expect("write");
        assert!(matches!(parse_at(&path), Err(McpStoreReadError::Parse(_))));
        assert!(read_at(&path).servers.is_empty());
    }

    #[test]
    fn unknown_or_missing_versions_are_typed_errors() {
        let (_dir, path) = temp();
        fs::write(
            &path,
            format!(
                "{{\"format_version\":{},\"servers\":[]}}",
                MCP_REGISTRY_FORMAT_VERSION + 1
            ),
        )
        .expect("write");
        assert!(matches!(
            parse_at(&path),
            Err(McpStoreReadError::HigherVersion { .. })
        ));
        fs::write(&path, b"{\"format_version\":0,\"servers\":[]}").expect("write");
        assert!(matches!(
            parse_at(&path),
            Err(McpStoreReadError::LowerVersion { .. })
        ));
        fs::write(&path, b"{\"servers\":[]}").expect("write");
        assert_eq!(parse_at(&path), Err(McpStoreReadError::VersionMissing));
    }

    #[test]
    fn legacy_sse_transport_is_a_typed_parse_error_not_a_crash() {
        // ADR-0166 / issue #1867: an old registry entry carrying the retired
        // SSE transport surfaces as the typed read error (settings offer the
        // reset entry) and honest-degrades to an empty list on the turn path.
        let (_dir, path) = temp();
        let json = format!(
            "{{\"format_version\":{v},\"servers\":[{{\"id\":\"old\",\"display_name\":\"Old\",\"transport\":{{\"type\":\"sse\",\"url\":\"https://example.test/sse\"}}}}]}}",
            v = MCP_REGISTRY_FORMAT_VERSION
        );
        fs::write(&path, json).expect("write");
        assert!(matches!(parse_at(&path), Err(McpStoreReadError::Parse(_))));
        assert!(read_at(&path).servers.is_empty());
    }

    #[test]
    fn secret_named_env_key_is_refused_at_read_time() {
        let (_dir, path) = temp();
        let json = format!(
            "{{\"format_version\":{v},\"servers\":[{{\"id\":\"github-mcp\",\"display_name\":\"GitHub\",\"transport\":{{\"type\":\"stdio\",\"command\":\"/bin/srv\"}},\"env\":{{\"API_KEY\":\"sk-leak\"}}}}]}}",
            v = MCP_REGISTRY_FORMAT_VERSION
        );
        fs::write(&path, json).expect("write");
        assert_eq!(
            parse_at(&path),
            Err(McpStoreReadError::SecretField("API_KEY".into()))
        );
    }

    #[test]
    fn secret_named_header_is_refused_at_read_time() {
        for header_name in [
            "Authorization",
            "X-Api-Token",
            "X-Bearer-Id",
            "X-Jwt",
            "API_KEY",
            "Cookie",
            "X-Session-Id",
        ] {
            let (_dir, path) = temp();
            let json = format!(
                "{{\"format_version\":{v},\"servers\":[{{\"id\":\"s\",\"display_name\":\"S\",\"transport\":{{\"type\":\"http\",\"url\":\"https://e.test\",\"headers\":{{\"{header_name}\":\"sk-leak\"}}}}}}]}}",
                v = MCP_REGISTRY_FORMAT_VERSION,
            );
            fs::write(&path, json).expect("write");
            assert_eq!(
                parse_at(&path),
                Err(McpStoreReadError::SecretField(header_name.into())),
                "{header_name} must refuse the file"
            );
        }
    }

    #[test]
    fn malformed_header_is_refused_at_read_time() {
        for (name, value) in [("X Bad", "v"), ("X-Ok", "a\\rb"), ("X-Ok", "a\\nb")] {
            let (_dir, path) = temp();
            let json = format!(
                "{{\"format_version\":{v},\"servers\":[{{\"id\":\"s\",\"display_name\":\"S\",\"transport\":{{\"type\":\"http\",\"url\":\"https://e.test\",\"headers\":{{\"{name}\":\"{value}\"}}}}}}]}}",
                v = MCP_REGISTRY_FORMAT_VERSION,
            );
            fs::write(&path, json).expect("write");
            assert_eq!(
                parse_at(&path),
                Err(McpStoreReadError::InvalidHeader(name.into())),
                "{name:?}={value:?} must refuse the file as malformed"
            );
        }
    }

    #[test]
    fn non_secret_headers_and_env_read_back_faithfully() {
        let (_dir, path) = temp();
        let json = format!(
            "{{\"format_version\":{v},\"servers\":[{{\"id\":\"s\",\"display_name\":\"S\",\"transport\":{{\"type\":\"http\",\"url\":\"https://e.test\",\"headers\":{{\"X-Api-Version\":\"2024-11-05\",\"Accept-Language\":\"en\"}}}},\"env\":{{\"LOG_LEVEL\":\"info\"}}}}]}}",
            v = MCP_REGISTRY_FORMAT_VERSION,
        );
        fs::write(&path, json).expect("write");
        let reg = parse_at(&path).expect("reads back");
        assert_eq!(reg.servers.len(), 1);
        assert_eq!(
            reg.servers[0].env.get("LOG_LEVEL").map(String::as_str),
            Some("info")
        );
    }

    #[test]
    fn write_normalizes_duplicate_ids_and_pins_the_version() {
        let (_dir, path) = temp();
        let reg = McpServerRegistry {
            format_version: MCP_REGISTRY_FORMAT_VERSION - 1,
            servers: vec![
                server("dup", "First"),
                server("dup", "Second"),
                server("uniq", "U"),
            ],
        };
        write_at(&path, &reg).expect("write");
        let back = parse_at(&path).expect("read");
        assert_eq!(back.format_version, MCP_REGISTRY_FORMAT_VERSION);
        assert_eq!(back.servers.len(), 2);
        assert_eq!(back.servers[0].display_name, "First");
        assert_eq!(back.servers[1].id.as_str(), "uniq");
    }

    #[test]
    fn write_leaves_no_temp_file_behind() {
        let (_dir, path) = temp();
        write_at(&path, &McpServerRegistry::default()).expect("write");
        let tmp = crate::persistence::io::temp_path_for(&path).expect("temp path");
        assert!(!tmp.exists());
        assert!(path.exists());
    }
}
