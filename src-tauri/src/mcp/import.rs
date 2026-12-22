//! MCP server import from external tool configs (issue #390, ADR-0076).
//!
//! Each external source (Claude Desktop, Codex) has its own parser that
//! discovers the config file (platform-specific path) and maps the external
//! format into [`DiscoveredServer`] entries. The parsers are independent and
//! extensible -- a new source adds a parser function + a match arm in
//! [`discover`], with no changes to existing parsers.
//!
//! ## Secrets handling
//!
//! External configs (especially Claude Desktop) often carry secret env values
//! inline (e.g. `API_KEY`, `AUTH_TOKEN`). The import path uses a more aggressive
//! scan ([`is_secret_env_key`]) than the app-config read-time backstop
//! ([`is_secret_name`]) because on the import path env values are about to be
//! persisted to `app-config.json` -- the scan IS the primary defense, so
//! false-positive cost (user re-enters a value) is preferred over false-negative
//! cost (plaintext leak). Keys caught by the scan are routed to
//! [`DiscoveredServer::keychain_env_keys`] (name only -- the value is dropped;
//! the user re-enters it after import). Non-secret env values stay in the env
//! map and ride the normal config write.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::app_config::io::is_secret_name;
use crate::mcp::config::McpTransport;

/// The external source to import MCP servers from (issue #390). Serialized as
/// a plain string over IPC (`"claude_desktop"` / `"codex"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImportSource {
    #[serde(rename = "claude_desktop")]
    ClaudeDesktop,
    #[serde(rename = "codex")]
    Codex,
}

/// One server discovered in an external config (issue #390). A subset of
/// [`crate::mcp::config::McpServerConfig`] without the `id` (empty -- Rust
/// mints a uuid v4 on upsert), `timeout_ms` (defaults to `None` -- the
/// gateway default applies), or `enabled` (the import lands enabled,
/// ADR-0106 Decision 4 -- enablement is machine-level state, never
/// discovered). The frontend renders these in a checklist, then
/// batch-upserts the selected entries via `upsert_mcp_server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredServer {
    /// The server name from the external config (used as the display label).
    pub display_name: String,
    /// How the gateway connects to the server.
    pub transport: McpTransport,
    /// NON-SECRET env values from the external config.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Env key names whose VALUES matched the secret scan and were routed to
    /// the keychain (values dropped during import -- the user re-enters them).
    #[serde(default)]
    pub keychain_env_keys: Vec<String>,
    /// Header names whose values live in the OS keychain (issue #901). Always
    /// EMPTY here: the external-config sources (Claude Desktop / Codex) only
    /// describe stdio servers, whose transports carry no headers. The field
    /// exists so the IPC wire shape matches the frontend's `DiscoveredServer`
    /// type (a missing field would leave `undefined` on the JS side -- the
    /// import checklist spreads it into the upsert payload).
    #[serde(default)]
    pub keychain_header_keys: Vec<String>,
}

/// Result of discovering MCP servers from an external config (issue #390).
/// Includes the resolved config file path so the frontend can display it
/// alongside the source label.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryResult {
    /// Parsed server entries (empty if the config file was not found).
    pub servers: Vec<DiscoveredServer>,
    /// The config file path that was scanned (display string). `None` on
    /// unsupported platforms where no path can be resolved.
    #[serde(default)]
    pub config_path: Option<String>,
}

/// Discover MCP servers from an external config (issue #390). Returns the
/// parsed server list + the config file path, or empty servers if the config
/// file is not found (this is NOT an error; the frontend hides a source only
/// when it has neither servers nor a discovery error).
///
/// Parse errors (malformed JSON / TOML) return an error string so the frontend
/// can tell the user the file exists but could not be read.
///
/// # Errors
///
/// Returns `Err` when the config file exists but cannot be read (permissions,
/// size limit exceeded) or when parsing fails (malformed JSON / TOML). The
/// frontend shows the error string to the user.
pub fn discover(source: ImportSource) -> Result<DiscoveryResult, String> {
    match source {
        ImportSource::ClaudeDesktop => discover_claude_desktop(),
        ImportSource::Codex => discover_codex(),
    }
}

// ---------------------------------------------------------------------------
// Config file I/O (shared)
// ---------------------------------------------------------------------------

/// Maximum external config file size read by the import wizard (8 MiB -- far
/// beyond any real MCP config). Prevents OOM when a malformed or hostile file
/// is encountered (review M4).
const MAX_CONFIG_SIZE: u64 = 8 * 1024 * 1024;

/// Read a config file, returning `None` when not found (intentionally not an
/// error -- a source whose config is absent simply stays hidden). Files
/// exceeding [`MAX_CONFIG_SIZE`] are rejected before reading to avoid OOM.
fn read_config(path: &Path) -> Result<Option<String>, String> {
    if let Ok(metadata) = std::fs::metadata(path) {
        if metadata.len() > MAX_CONFIG_SIZE {
            return Err(format!(
                "config file too large ({} bytes; limit {}): {}",
                metadata.len(),
                MAX_CONFIG_SIZE,
                path.display()
            ));
        }
    }
    match std::fs::read_to_string(path) {
        Ok(content) => Ok(Some(content)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("failed to read {}: {e}", path.display())),
    }
}

// ---------------------------------------------------------------------------
// Claude Desktop
// ---------------------------------------------------------------------------

/// Locate the Claude Desktop config file on this platform.
///
/// - Windows: `%APPDATA%\Claude\claude_desktop_config.json`
/// - macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`
/// - Linux: `~/.config/Claude/claude_desktop_config.json`
fn claude_desktop_config_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        // %APPDATA% is the Roaming app-data dir on Windows; Claude Desktop
        // stores its config there.
        let appdata = std::env::var("APPDATA").ok()?;
        Some(
            PathBuf::from(appdata)
                .join("Claude")
                .join("claude_desktop_config.json"),
        )
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").ok()?;
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Claude")
                .join("claude_desktop_config.json"),
        )
    }
    #[cfg(target_os = "linux")]
    {
        // XDG_CONFIG_HOME or ~/.config
        let config_dir = std::env::var("XDG_CONFIG_HOME").map(PathBuf::from).ok();
        let base = match config_dir {
            Some(dir) => dir,
            None => {
                let home = std::env::var("HOME").ok()?;
                PathBuf::from(home).join(".config")
            }
        };
        Some(base.join("Claude").join("claude_desktop_config.json"))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

/// Claude Desktop config JSON shape (only the `mcpServers` object is read).
#[derive(Deserialize)]
struct ClaudeDesktopConfig {
    #[serde(default, rename = "mcpServers")]
    mcp_servers: BTreeMap<String, ClaudeDesktopServer>,
}

/// One Claude Desktop MCP server entry.
#[derive(Deserialize)]
struct ClaudeDesktopServer {
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn discover_claude_desktop() -> Result<DiscoveryResult, String> {
    let path = match claude_desktop_config_path() {
        Some(p) => p,
        None => {
            return Ok(DiscoveryResult {
                servers: Vec::new(),
                config_path: None,
            })
        }
    };
    let config_path = path.display().to_string();
    match read_config(&path)? {
        None => Ok(DiscoveryResult {
            servers: Vec::new(),
            config_path: Some(config_path),
        }),
        Some(content) => parse_claude_desktop_config(&content)
            .map(|servers| DiscoveryResult {
                servers,
                config_path: Some(config_path),
            })
            .map_err(|e| format!("failed to parse {}: {e}", path.display())),
    }
}

/// Pure parse of a Claude Desktop config JSON string (testable without touching
/// the filesystem). Extracted from [`discover_claude_desktop`] so unit tests can
/// exercise the parse + mapping logic + malformed-input rejection.
///
/// Non-stdio entries (remote servers with `url` instead of `command`) have an empty
/// `command` after serde default-fills and are skipped -- the import wizard
/// only supports stdio servers in v1 (review M1).
fn parse_claude_desktop_config(content: &str) -> Result<Vec<DiscoveredServer>, String> {
    let config: ClaudeDesktopConfig = serde_json::from_str(content).map_err(|e| e.to_string())?;
    Ok(config
        .mcp_servers
        .into_iter()
        .filter(|(_, server)| !server.command.is_empty())
        .map(|(name, server)| parse_external_server(&name, server.command, server.args, server.env))
        .collect())
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

/// Locate the Codex CLI config file. Codex stores its config at
/// `~/.codex/config.toml`.
fn codex_config_path() -> Option<PathBuf> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()?;
    Some(PathBuf::from(home).join(".codex").join("config.toml"))
}

/// Codex config TOML shape (only the `[mcp_servers.*]` tables are read).
///
/// Each `[mcp_servers.NAME]` table has `command`, `args`, and optionally an
/// `[mcp_servers.NAME.env]` subtable:
///
/// ```toml
/// [mcp_servers.my-server]
/// command = "npx"
/// args = ["-y", "@modelcontextprotocol/server-filesystem"]
///
/// [mcp_servers.my-server.env]
/// LOG_LEVEL = "debug"
/// ```
#[derive(Deserialize)]
struct CodexConfig {
    #[serde(default, rename = "mcp_servers")]
    mcp_servers: BTreeMap<String, CodexMcpServer>,
}

#[derive(Deserialize)]
struct CodexMcpServer {
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

fn discover_codex() -> Result<DiscoveryResult, String> {
    let path = match codex_config_path() {
        Some(p) => p,
        None => {
            return Ok(DiscoveryResult {
                servers: Vec::new(),
                config_path: None,
            })
        }
    };
    let config_path = path.display().to_string();
    match read_config(&path)? {
        None => Ok(DiscoveryResult {
            servers: Vec::new(),
            config_path: Some(config_path),
        }),
        Some(content) => parse_codex_config(&content)
            .map(|servers| DiscoveryResult {
                servers,
                config_path: Some(config_path),
            })
            .map_err(|e| format!("failed to parse {}: {e}", path.display())),
    }
}

/// Pure parse of a Codex config TOML string (testable without touching the
/// filesystem). Extracted from [`discover_codex`] so unit tests can exercise
/// the parse + mapping logic + malformed-input rejection.
///
/// Non-stdio entries (remote servers with `url` instead of `command`) have an empty
/// `command` after serde default-fills and are skipped -- the import wizard
/// only supports stdio servers in v1 (review M1).
fn parse_codex_config(content: &str) -> Result<Vec<DiscoveredServer>, String> {
    let config: CodexConfig = toml::from_str(content).map_err(|e| e.to_string())?;
    Ok(config
        .mcp_servers
        .into_iter()
        .filter(|(_, server)| !server.command.is_empty())
        .map(|(name, server)| parse_external_server(&name, server.command, server.args, server.env))
        .collect())
}

// ---------------------------------------------------------------------------
// Shared mapping
// ---------------------------------------------------------------------------

/// Additional secret-name substrings checked only on the import path (see
/// [`is_secret_env_key`]). Kept narrow to avoid false positives on legitimate
/// env keys like `LOG_LEVEL` or `NODE_PATH`. A deliberate SUBSET of the
/// read-time header scan's additions ([`crate::app_config::io`]'s
/// `HEADER_SECRET_SUBSTRINGS`) -- `authorization` / `cookie` / `session` are
/// header-face names the stdio-only import path never sees; the subset
/// relation is pinned in the io.rs drift test (issue #904).
pub(crate) const IMPORT_SECRET_SUBSTRINGS: &[&str] = &["token", "bearer", "jwt", "privatekey"];

/// Check whether an env key from an external config likely holds a secret.
///
/// More aggressive than [`is_secret_name`] (the app-config read-time scan)
/// because on the import path the scan is the primary defense -- env values
/// are about to be persisted to `app-config.json`, with no structural backstop.
/// False-positive cost (user re-enters a value) is far lower than false-negative
/// cost (plaintext leak). In addition to the [`is_secret_name`] patterns, this
/// catches `token` / `bearer` / `jwt` / `private_key` substrings (review H2).
pub(crate) fn is_secret_env_key(name: &str) -> bool {
    if is_secret_name(name) {
        return true;
    }
    let collapsed: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    IMPORT_SECRET_SUBSTRINGS
        .iter()
        .any(|s| collapsed.contains(s))
}

/// Map one external server entry (common stdio shape across both sources) into
/// a [`DiscoveredServer`], splitting env values into non-secret vs keychain.
///
/// Env keys matching the import-specific secret scan ([`is_secret_env_key`])
/// are routed to `keychain_env_keys` (name only -- the value is dropped; the
/// user re-enters it after import). Non-secret values stay in the env map.
fn parse_external_server(
    name: &str,
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
) -> DiscoveredServer {
    let mut safe_env = BTreeMap::new();
    let mut keychain_env_keys = Vec::new();
    for (key, value) in env {
        if is_secret_env_key(&key) {
            keychain_env_keys.push(key);
        } else {
            safe_env.insert(key, value);
        }
    }
    DiscoveredServer {
        display_name: name.to_string(),
        transport: McpTransport::Stdio {
            command,
            args,
            cwd: None,
        },
        env: safe_env,
        keychain_env_keys,
        keychain_header_keys: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::McpTransport;

    #[test]
    fn claude_desktop_parses_stdio_servers() {
        let json = r#"{
            "mcpServers": {
                "filesystem": {
                    "command": "npx",
                    "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"],
                    "env": { "LOG_LEVEL": "debug" }
                },
                "github": {
                    "command": "node",
                    "args": ["github-server.js"]
                }
            }
        }"#;
        let config: ClaudeDesktopConfig = serde_json::from_str(json).unwrap();
        let servers: Vec<DiscoveredServer> = config
            .mcp_servers
            .into_iter()
            .map(|(name, s)| parse_external_server(&name, s.command, s.args, s.env))
            .collect();
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].display_name, "filesystem");
        assert!(matches!(
            &servers[0].transport,
            McpTransport::Stdio { command, args, .. } if command == "npx" && args.len() == 3
        ));
        assert_eq!(servers[0].env.get("LOG_LEVEL").unwrap(), "debug");
        assert!(servers[0].keychain_env_keys.is_empty());

        assert_eq!(servers[1].display_name, "github");
        assert!(servers[1].env.is_empty());
    }

    #[test]
    fn claude_desktop_empty_mcp_servers_is_empty_vec() {
        let json = r#"{"mcpServers": {}}"#;
        let config: ClaudeDesktopConfig = serde_json::from_str(json).unwrap();
        assert!(config.mcp_servers.is_empty());
    }

    #[test]
    fn claude_desktop_missing_mcp_servers_defaults_empty() {
        let json = r#"{"otherKey": 42}"#;
        let config: ClaudeDesktopConfig = serde_json::from_str(json).unwrap();
        assert!(config.mcp_servers.is_empty());
    }

    #[test]
    fn codex_parses_stdio_servers() {
        let toml = r#"
[mcp_servers.filesystem]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]

[mcp_servers.filesystem.env]
LOG_LEVEL = "debug"
"#;
        let config: CodexConfig = toml::from_str(toml).unwrap();
        let servers: Vec<DiscoveredServer> = config
            .mcp_servers
            .into_iter()
            .map(|(name, s)| parse_external_server(&name, s.command, s.args, s.env))
            .collect();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].display_name, "filesystem");
        assert!(matches!(
            &servers[0].transport,
            McpTransport::Stdio { command, args, .. } if command == "npx" && args.len() == 3
        ));
        assert_eq!(servers[0].env.get("LOG_LEVEL").unwrap(), "debug");
    }

    #[test]
    fn codex_empty_mcp_servers_is_empty_vec() {
        let toml = r#"model = "o4-mini""#;
        let config: CodexConfig = toml::from_str(toml).unwrap();
        assert!(config.mcp_servers.is_empty());
    }

    #[test]
    fn secret_env_keys_routed_to_keychain() {
        let mut env = BTreeMap::new();
        env.insert("LOG_LEVEL".to_string(), "debug".to_string());
        env.insert("API_KEY".to_string(), "sk-xxx".to_string());
        env.insert("DATABASE_PASSWORD".to_string(), "hunter2".to_string());

        let server = parse_external_server("test", "cmd".into(), Vec::new(), env);

        assert_eq!(server.env.len(), 1);
        assert_eq!(server.env.get("LOG_LEVEL").unwrap(), "debug");
        assert_eq!(server.keychain_env_keys.len(), 2);
        assert!(server.keychain_env_keys.contains(&"API_KEY".to_string()));
        assert!(server
            .keychain_env_keys
            .contains(&"DATABASE_PASSWORD".to_string()));
    }

    #[test]
    fn import_specific_secret_patterns_routed_to_keychain() {
        // Patterns caught by the import-specific scan but NOT by the base
        // is_secret_name scan (review H2): token / bearer / jwt / private_key.
        let mut env = BTreeMap::new();
        env.insert("LOG_LEVEL".to_string(), "debug".to_string());
        env.insert("AUTH_TOKEN".to_string(), "ghp_xxx".to_string());
        env.insert("GH_TOKEN".to_string(), "ghp_yyy".to_string());
        env.insert("PRIVATE_KEY".to_string(), "-----BEGIN".to_string());
        env.insert("BEARER".to_string(), "Bearer zzz".to_string());
        env.insert("JWT_SECRET".to_string(), "jwt_www".to_string());

        let server = parse_external_server("test", "cmd".into(), Vec::new(), env);

        // LOG_LEVEL is the only non-secret.
        assert_eq!(server.env.len(), 1);
        assert_eq!(server.env.get("LOG_LEVEL").unwrap(), "debug");
        // All token/bearer/jwt/private_key patterns caught.
        assert_eq!(server.keychain_env_keys.len(), 5);
        for key in &[
            "AUTH_TOKEN",
            "GH_TOKEN",
            "PRIVATE_KEY",
            "BEARER",
            "JWT_SECRET",
        ] {
            assert!(
                server.keychain_env_keys.contains(&key.to_string()),
                "{key} should be routed to keychain"
            );
        }
    }

    #[test]
    fn parse_claude_desktop_malformed_json_returns_err() {
        let result = parse_claude_desktop_config("{ not valid json");
        assert!(result.is_err(), "malformed JSON must return Err");
    }

    #[test]
    fn parse_codex_malformed_toml_returns_err() {
        let result = parse_codex_config("not = valid = toml = =");
        assert!(result.is_err(), "malformed TOML must return Err");
    }

    #[test]
    fn parse_claude_desktop_extracts_servers_via_pure_function() {
        // Directly test the pure parse function (no filesystem dependency).
        let json = r#"{
            "mcpServers": {
                "fetch": {
                    "command": "uvx",
                    "args": ["mcp-server-fetch"],
                    "env": { "LOG_LEVEL": "info" }
                }
            }
        }"#;
        let servers = parse_claude_desktop_config(json).unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].display_name, "fetch");
        assert!(matches!(
            &servers[0].transport,
            McpTransport::Stdio { command, .. } if command == "uvx"
        ));
    }

    #[test]
    fn parse_codex_extracts_servers_via_pure_function() {
        let toml = r#"
[mcp_servers.fetch]
command = "uvx"
args = ["mcp-server-fetch"]
"#;
        let servers = parse_codex_config(toml).unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].display_name, "fetch");
        assert!(matches!(
            &servers[0].transport,
            McpTransport::Stdio { command, .. } if command == "uvx"
        ));
    }

    #[test]
    fn import_source_serializes_as_snake_case_string() {
        let json = serde_json::to_string(&ImportSource::ClaudeDesktop).unwrap();
        assert_eq!(json, r#""claude_desktop""#);
        let json = serde_json::to_string(&ImportSource::Codex).unwrap();
        assert_eq!(json, r#""codex""#);

        let back: ImportSource = serde_json::from_str(r#""claude_desktop""#).unwrap();
        assert_eq!(back, ImportSource::ClaudeDesktop);
        let back: ImportSource = serde_json::from_str(r#""codex""#).unwrap();
        assert_eq!(back, ImportSource::Codex);
    }

    #[test]
    fn discovered_server_serializes_with_transport_tag() {
        let server = DiscoveredServer {
            display_name: "test".into(),
            transport: McpTransport::stdio("npx", vec!["-y".into(), "server".into()]),
            env: BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
        };
        // The wire shape carries the header-key face too (issue #901): the
        // frontend type declares it non-optional, so the serialized entry
        // must always include it (empty here -- the sources are stdio-only).
        let json = serde_json::to_value(&server).unwrap();
        assert_eq!(json["keychain_header_keys"], serde_json::json!([]));
        assert_eq!(json["display_name"], "test");
        assert_eq!(json["transport"]["type"], "stdio");
        assert_eq!(json["transport"]["command"], "npx");
    }

    #[test]
    fn empty_command_entries_skipped_in_claude_desktop() {
        // Non-stdio entries (remote servers with `url` instead of `command`) have an
        // empty `command` after serde default-fills -- they are skipped because
        // the import wizard only supports stdio (review M1).
        let json = r#"{
            "mcpServers": {
                "stdio-server": {
                    "command": "npx",
                    "args": ["-y", "server"]
                },
                "sse-server": {
                    "url": "https://example.com/sse",
                    "type": "sse"
                }
            }
        }"#;
        let servers = parse_claude_desktop_config(json).unwrap();
        assert_eq!(servers.len(), 1, "non-stdio entries should be skipped");
        assert_eq!(servers[0].display_name, "stdio-server");
    }

    #[test]
    fn empty_command_entries_skipped_in_codex() {
        let toml = r#"
[mcp_servers.stdio-server]
command = "npx"
args = ["-y", "server"]

[mcp_servers.sse-server]
url = "https://example.com/sse"
"#;
        let servers = parse_codex_config(toml).unwrap();
        assert_eq!(servers.len(), 1, "non-stdio entries should be skipped");
        assert_eq!(servers[0].display_name, "stdio-server");
    }
}
