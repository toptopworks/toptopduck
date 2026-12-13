//! Source-format detection + manifest adaptation (ADR-0161 Decision 2, issue
//! #1755): Claude plugin, Agent Plugins 1.0, and pure-skills directory sources
//! all normalize into the internal model the installer materializes.
//!
//! Only two manifest fields are read -- `name` (the default display name /
//! slug seed) and `version` (the record version); no other external field
//! reaches the runtime. Marker presence decides the format, and a malformed
//! marker is a typed refusal: falling through to the pure-skills scan would
//! read the format's component directories as skill directories.
//!
//! Component locations (the public layouts):
//! - Claude plugin: `.claude-plugin/plugin.json`; skills in `skills/` or
//!   `.claude/skills/`; `commands/` + `.claude/commands/`, `agents/` +
//!   `.claude/agents/`, and `hooks/hooks.json` are declared but not imported.
//! - Agent Plugins 1.0: root `plugin.json` whose `$schema` names
//!   `agent-plugins.org` (never fetched -- string match only); skills in
//!   `skills/`; the format declares no commands / agents / hooks.
//!
//! MCP entry points (#1757, ADR-0161 Decisions 6 / 9 / 10): Claude's root
//! `.mcp.json` is a top-level server map; Agent Plugins' root `mcp.json`
//! wraps the map in `mcpServers`. Both normalize into [`PluginMcpServer`]
//! with the internal [`McpTransport`] (Agent Plugins' `streamable-http` maps
//! to `http`), keeping every `${VAR}` / `${PLUGIN_ROOT}` / `${PLUGIN_DATA}`
//! placeholder intact for the install-time decision.
//!
//! Every resolved component path must stay inside the package: a symlink /
//! junction at a marker, manifest, or component directory (including an
//! intermediate `.claude/` or `hooks/`) is refused. The installer's copy step
//! separately refuses links nested inside a skill.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::model::{
    PluginError, PluginMcpConfigFace, PluginMcpServer, PluginUnsupportedComponent,
    PluginUnsupportedKind,
};
use crate::mcp::config::McpTransport;
use crate::skills::registry::is_linked;

/// The Claude plugin manifest directory.
const CLAUDE_MANIFEST_DIR: &str = ".claude-plugin";
/// The manifest file name in both layouts.
const MANIFEST_FILE: &str = "plugin.json";
/// Claude's MCP entry point (top-level server map).
const CLAUDE_MCP_FILE: &str = ".mcp.json";
/// Agent Plugins' MCP entry point (`mcpServers` wrapper per its schema).
const AGENT_MCP_FILE: &str = "mcp.json";
/// Agent Plugins manifests point `$schema` at this domain (ADR-0161).
const AGENT_PLUGINS_SCHEMA_MARKER: &str = "agent-plugins.org";
/// Windows reports a path through a non-directory as ERROR_DIRECTORY.
#[cfg(windows)]
const NOT_A_DIRECTORY_OS_ERROR: i32 = 267;
/// Unix reports it as ENOTDIR.
#[cfg(unix)]
const NOT_A_DIRECTORY_OS_ERROR: i32 = 20;

/// The three source layouts this build recognizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    ClaudePlugin,
    AgentPlugins,
    PureSkills,
}

/// One detected source, normalized before any scan / install work.
pub struct DetectedSource {
    pub format: SourceFormat,
    /// Every directory whose immediate child directories are skills (Claude
    /// layouts may carry both `skills/` and `.claude/skills/`; both are
    /// scanned so neither is silently dropped). Empty when a manifest layout
    /// declares none -- the install then refuses with `NoSkills`.
    pub skills_dirs: Vec<PathBuf>,
    /// The manifest name (the default display name / slug seed), when present.
    pub name: Option<String>,
    /// The manifest version (the record version), when present.
    pub version: Option<String>,
    /// Components the source declares that this build does not import.
    pub unsupported: Vec<PluginUnsupportedComponent>,
    /// MCP servers the package declares (#1757), placeholders intact.
    pub mcp_servers: Vec<PluginMcpServer>,
}

/// Detect a source's layout. Claude plugin wins when both manifests exist (the
/// Claude tooling itself ignores a root `plugin.json`), and a recognized marker
/// makes a malformed manifest a hard error -- never a silent fallback.
pub fn detect(source: &Path) -> Result<DetectedSource, PluginError> {
    let claude_manifest = source.join(CLAUDE_MANIFEST_DIR).join(MANIFEST_FILE);
    if marker_exists(&claude_manifest)? {
        return detect_claude(source, &claude_manifest);
    }
    let agent_manifest = source.join(MANIFEST_FILE);
    if marker_exists(&agent_manifest)? {
        return detect_agent(source, &agent_manifest);
    }
    Ok(DetectedSource {
        format: SourceFormat::PureSkills,
        skills_dirs: vec![source.to_path_buf()],
        name: None,
        version: None,
        unsupported: Vec::new(),
        mcp_servers: Vec::new(),
    })
}

/// Whether a marker file exists. A path through a non-directory (a file picked
/// as the source) is "no marker"; the skills scan reports the source error.
fn marker_exists(path: &Path) -> Result<bool, PluginError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                || e.raw_os_error() == Some(NOT_A_DIRECTORY_OS_ERROR) =>
        {
            Ok(false)
        }
        Err(e) => Err(PluginError::SourceUnreadable(format!(
            "cannot stat `{}`: {e}",
            path.display()
        ))),
    }
}

fn detect_claude(source: &Path, manifest_path: &Path) -> Result<DetectedSource, PluginError> {
    reject_linked_dir(&source.join(CLAUDE_MANIFEST_DIR))?;
    let manifest = read_manifest(source, manifest_path)?;
    let name = manifest_string(&manifest, "name", manifest_path)?;
    let version = validate_version(
        manifest_string(&manifest, "version", manifest_path)?,
        manifest_path,
    )?;
    // Both supported skill locations are scanned: a layout using both must
    // not silently lose the `.claude/skills/` half.
    let mut skills_dirs = Vec::new();
    if let Some(dir) = resolve_dir(source, "skills")? {
        skills_dirs.push(dir);
    }
    if let Some(dir) = resolve_dir(source, ".claude/skills")? {
        skills_dirs.push(dir);
    }
    Ok(DetectedSource {
        format: SourceFormat::ClaudePlugin,
        skills_dirs,
        name,
        version,
        unsupported: claude_unsupported(source)?,
        mcp_servers: read_claude_mcp(source)?,
    })
}

fn detect_agent(source: &Path, manifest_path: &Path) -> Result<DetectedSource, PluginError> {
    let manifest = read_manifest(source, manifest_path)?;
    let schema = manifest
        .get("$schema")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !schema_is_agent_plugins(schema) {
        return Err(invalid_manifest(format!(
            "`{}` is not an Agent Plugins manifest: `$schema` must point at \
             {AGENT_PLUGINS_SCHEMA_MARKER}",
            manifest_path.display()
        )));
    }
    let name = manifest_string(&manifest, "name", manifest_path)?;
    let version = validate_version(
        manifest_string(&manifest, "version", manifest_path)?,
        manifest_path,
    )?;
    Ok(DetectedSource {
        format: SourceFormat::AgentPlugins,
        skills_dirs: resolve_dir(source, "skills")?.into_iter().collect(),
        name,
        version,
        unsupported: Vec::new(),
        mcp_servers: read_agent_mcp(source)?,
    })
}

/// Whether `$schema` names the Agent Plugins domain. Matched by host, not by
/// substring: `https://evil.example/agent-plugins.org/...` is not the spec.
fn schema_is_agent_plugins(schema: &str) -> bool {
    let rest = schema
        .strip_prefix("https://")
        .or_else(|| schema.strip_prefix("http://"))
        .unwrap_or(schema);
    rest == AGENT_PLUGINS_SCHEMA_MARKER
        || rest.starts_with(&format!("{AGENT_PLUGINS_SCHEMA_MARKER}/"))
}

/// Read a manifest, refusing a linked file: the package must be self-contained
/// (ADR-0161 Decision 3), so a manifest that escapes the source root is an
/// error rather than content pulled in from outside.
fn read_manifest(root: &Path, path: &Path) -> Result<serde_json::Value, PluginError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| invalid_manifest(format!("cannot stat `{}`: {e}", path.display())))?;
    if is_linked(&meta) {
        return Err(invalid_manifest(format!(
            "`{}` is a symlink / junction; plugin manifests must resolve inside \
             the package",
            path.display()
        )));
    }
    ensure_inside(root, path)?;
    let text = fs::read_to_string(path)
        .map_err(|e| invalid_manifest(format!("cannot read `{}`: {e}", path.display())))?;
    serde_json::from_str(&text)
        .map_err(|e| invalid_manifest(format!("`{}` is not valid JSON: {e}", path.display())))
}

/// Refuse a path that resolves outside the package root. A check of the final
/// component alone misses a linked INTERMEDIATE directory (`.claude/...`,
/// `hooks/...`), so containment is verified on the canonical paths.
fn ensure_inside(root: &Path, path: &Path) -> Result<(), PluginError> {
    let canonical_root = fs::canonicalize(root).map_err(|e| {
        PluginError::SourceUnreadable(format!("cannot resolve `{}`: {e}", root.display()))
    })?;
    let canonical_path = fs::canonicalize(path).map_err(|e| {
        PluginError::SourceUnreadable(format!("cannot resolve `{}`: {e}", path.display()))
    })?;
    if !canonical_path.starts_with(&canonical_root) {
        return Err(invalid_manifest(format!(
            "`{}` resolves outside the plugin package",
            path.display()
        )));
    }
    Ok(())
}

/// Read an optional string manifest field; a non-string value is a manifest
/// error (the field's owner is the format, not this app's tolerance).
fn manifest_string(
    manifest: &serde_json::Value,
    field: &str,
    path: &Path,
) -> Result<Option<String>, PluginError> {
    match manifest.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(other) => Err(invalid_manifest(format!(
            "`{}` field `{field}` must be a string, got {other}",
            path.display()
        ))),
    }
}

/// The version becomes a directory name under `versions/`, so it must be a
/// single plain path segment -- a manifest-supplied `..` / separator / absolute
/// form would escape the plugin root (ADR-0161 Decision 3).
fn validate_version(
    version: Option<String>,
    manifest_path: &Path,
) -> Result<Option<String>, PluginError> {
    let Some(version) = version else {
        return Ok(None);
    };
    // ADR-0161 Decision 11 treats the version as an opaque string; only the
    // path-escape forms are refused (separators, parent segments, a Windows
    // drive / ADS colon, NUL, and an unreasonable directory-name length).
    let plain = version != "."
        && version != ".."
        && version.chars().count() <= 128
        && !version.contains(['/', '\\', '\0', ':']);
    if !plain {
        return Err(invalid_manifest(format!(
            "`{}` field `version` must be a single path segment, got `{version}`",
            manifest_path.display()
        )));
    }
    Ok(Some(version))
}

/// Resolve a component directory inside the source root: missing is fine (the
/// layout simply declares no such directory), but a link is refused and a
/// non-directory is a malformed layout.
fn resolve_dir(root: &Path, rel: &str) -> Result<Option<PathBuf>, PluginError> {
    let path = root.join(rel);
    match fs::symlink_metadata(&path) {
        Ok(meta) if is_linked(&meta) => Err(invalid_manifest(format!(
            "`{}` is a symlink / junction; plugin components must resolve \
             inside the package",
            path.display()
        ))),
        Ok(meta) if meta.is_dir() => {
            ensure_inside(root, &path)?;
            Ok(Some(path))
        }
        Ok(_) => Err(invalid_manifest(format!(
            "`{}` exists but is not a directory",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(PluginError::SourceUnreadable(format!(
            "cannot stat `{}`: {e}",
            path.display()
        ))),
    }
}

/// Refuse a linked manifest directory (the manifest file inside it would be
/// read from outside the package).
fn reject_linked_dir(path: &Path) -> Result<(), PluginError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_linked(&meta) => Err(invalid_manifest(format!(
            "`{}` is a symlink / junction; plugin manifests must resolve inside \
             the package",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// The Claude components this build does not import: commands and agents (each
/// entry, from both the root and `.claude/` locations) plus the hooks config.
fn claude_unsupported(root: &Path) -> Result<Vec<PluginUnsupportedComponent>, PluginError> {
    let mut out = Vec::new();
    collect_component_entries(root, "commands", PluginUnsupportedKind::Command, &mut out)?;
    collect_component_entries(
        root,
        ".claude/commands",
        PluginUnsupportedKind::Command,
        &mut out,
    )?;
    collect_component_entries(root, "agents", PluginUnsupportedKind::Agent, &mut out)?;
    collect_component_entries(
        root,
        ".claude/agents",
        PluginUnsupportedKind::Agent,
        &mut out,
    )?;
    let hooks = root.join("hooks").join("hooks.json");
    match fs::symlink_metadata(&hooks) {
        Ok(meta) if is_linked(&meta) => {
            return Err(invalid_manifest(format!(
                "`{}` is a symlink / junction; plugin components must resolve \
                 inside the package",
                hooks.display()
            )))
        }
        Ok(meta) if meta.is_file() => {
            ensure_inside(root, &hooks)?;
            out.push(PluginUnsupportedComponent {
                kind: PluginUnsupportedKind::Hook,
                name: "hooks.json".to_string(),
            });
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(PluginError::SourceUnreadable(format!(
                "cannot stat `{}`: {e}",
                hooks.display()
            )))
        }
    }
    out.sort_by(|a, b| {
        (kind_wire(&a.kind), a.name.as_str()).cmp(&(kind_wire(&b.kind), b.name.as_str()))
    });
    // The root and `.claude/` locations may list the same component; the
    // consent face names each component once.
    out.dedup_by(|a, b| a.kind == b.kind && a.name == b.name);
    Ok(out)
}

/// The wire label of a kind, used for a stable alphabetical listing.
fn kind_wire(kind: &PluginUnsupportedKind) -> &'static str {
    match kind {
        PluginUnsupportedKind::Command => "command",
        PluginUnsupportedKind::Agent => "agent",
        PluginUnsupportedKind::Hook => "hook",
    }
}

/// List one component directory's immediate entries (hidden entries skipped,
/// `.md` suffixes dropped the way the tooling names them) into the unsupported
/// rows. A missing directory is simply absent from the layout.
fn collect_component_entries(
    root: &Path,
    rel: &str,
    kind: PluginUnsupportedKind,
    out: &mut Vec<PluginUnsupportedComponent>,
) -> Result<(), PluginError> {
    let Some(dir) = resolve_dir(root, rel)? else {
        return Ok(());
    };
    let entries = fs::read_dir(&dir).map_err(|e| {
        PluginError::SourceUnreadable(format!("cannot read `{}`: {e}", dir.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| {
            PluginError::SourceUnreadable(format!(
                "cannot read an entry under `{}`: {e}",
                dir.display()
            ))
        })?;
        let raw = entry.file_name().to_string_lossy().into_owned();
        if raw.starts_with('.') {
            continue;
        }
        let name = raw.strip_suffix(".md").unwrap_or(&raw).to_string();
        out.push(PluginUnsupportedComponent {
            kind: kind.clone(),
            name,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// MCP declarations (#1757)
// ---------------------------------------------------------------------------

/// Read Claude's root `.mcp.json`: the server map is either the document
/// itself or the `mcpServers` wrapper Claude Code itself writes -- the
/// official plugins use both shapes. A missing file declares no servers.
fn read_claude_mcp(root: &Path) -> Result<Vec<PluginMcpServer>, PluginError> {
    let path = root.join(CLAUDE_MCP_FILE);
    if !marker_exists(&path)? {
        return Ok(Vec::new());
    }
    let doc = read_manifest(root, &path)?;
    let map = match doc.get("mcpServers") {
        Some(serde_json::Value::Object(inner)) => inner,
        Some(other) => {
            return Err(invalid_manifest(format!(
                "`{}` field `mcpServers` must be an object, got {other}",
                path.display()
            )))
        }
        None => doc.as_object().ok_or_else(|| {
            invalid_manifest(format!(
                "`{}` must be a top-level MCP server map",
                path.display()
            ))
        })?,
    };
    parse_mcp_map(map, &path)
}

/// Read Agent Plugins' root `mcp.json`: the server map sits under
/// `mcpServers` (its schema requires the wrapper). A missing file declares
/// no servers.
fn read_agent_mcp(root: &Path) -> Result<Vec<PluginMcpServer>, PluginError> {
    let path = root.join(AGENT_MCP_FILE);
    if !marker_exists(&path)? {
        return Ok(Vec::new());
    }
    let doc = read_manifest(root, &path)?;
    let map = doc
        .get("mcpServers")
        .and_then(|value| value.as_object())
        .ok_or_else(|| {
            invalid_manifest(format!(
                "`{}` must carry an `mcpServers` object",
                path.display()
            ))
        })?;
    parse_mcp_map(map, &path)
}

/// Normalize one server map. Sorted by name so the preview / record order is
/// stable regardless of the JSON object's insertion order.
fn parse_mcp_map(
    map: &serde_json::Map<String, serde_json::Value>,
    path: &Path,
) -> Result<Vec<PluginMcpServer>, PluginError> {
    let mut servers = Vec::with_capacity(map.len());
    for (name, value) in map {
        servers.push(parse_mcp_server(name, value, path)?);
    }
    servers.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(servers)
}

/// Normalize one declared server into the internal transport model. Only the
/// transport fields the runtime consumes are read; unknown keys are ignored
/// (forward compatibility with the package formats). `type` is optional the
/// way Claude Code treats it -- a missing type is inferred from the shape
/// (`command` -> stdio, `url` -> http), which most official plugins rely on.
fn parse_mcp_server(
    name: &str,
    value: &serde_json::Value,
    path: &Path,
) -> Result<PluginMcpServer, PluginError> {
    let server = value
        .as_object()
        .ok_or_else(|| invalid_mcp(path, name, "must be an object".to_string()))?;
    let declared = optional_mcp_string(server, "type", name, path)?;
    let kind = match declared.as_deref() {
        Some(kind) => kind,
        None => infer_transport(server).ok_or_else(|| {
            invalid_mcp(
                path,
                name,
                "is missing a non-empty `type` and has neither `command` nor `url` to infer it"
                    .to_string(),
            )
        })?,
    };
    let (transport, env) = match kind {
        "stdio" => {
            let command = required_mcp_string(server, "command", name, path)?;
            let args = mcp_string_list(server.get("args"), "args", name, path)?;
            let cwd = optional_mcp_string(server, "cwd", name, path)?;
            if let Some(cwd) = &cwd {
                // Grammar before the cwd shape so a malformed placeholder
                // (`${}`) names its real defect instead of only the pattern.
                validate_placeholder_grammar(cwd, "cwd", name, path)?;
                validate_cwd_pattern(cwd, name, path)?;
            }
            let env = mcp_string_map(server.get("env"), "env", name, path)?;
            (McpTransport::Stdio { command, args, cwd }, env)
        }
        "http" | "streamable-http" => {
            let url = required_mcp_string(server, "url", name, path)?;
            let headers = mcp_string_map(server.get("headers"), "headers", name, path)?;
            (McpTransport::Http { url, headers }, BTreeMap::new())
        }
        "sse" => {
            let url = required_mcp_string(server, "url", name, path)?;
            let headers = mcp_string_map(server.get("headers"), "headers", name, path)?;
            (McpTransport::Sse { url, headers }, BTreeMap::new())
        }
        other => {
            return Err(invalid_mcp(
                path,
                name,
                format!("has an unsupported transport type `{other}`"),
            ))
        }
    };
    validate_mcp_strings(name, &transport, &env, path)?;
    Ok(PluginMcpServer {
        name: name.to_string(),
        transport,
        env,
    })
}

/// The transport a `type`-less declaration implies: `command` -> stdio,
/// `url` -> http (streamable HTTP is the current default for remote servers;
/// the legacy SSE transport must still name itself). Key presence decides, so
/// a malformed `command` still routes to the stdio arm and is refused there
/// with a precise message instead of being silently ignored.
fn infer_transport(server: &serde_json::Map<String, serde_json::Value>) -> Option<&'static str> {
    if server.contains_key("command") {
        Some("stdio")
    } else if server.contains_key("url") {
        Some("http")
    } else {
        None
    }
}

/// A `${PLUGIN_ROOT}` / `${PLUGIN_DATA}` expansion must not traverse out of
/// its base (ADR-0161 Decision 10): any `..` path segment in a value that
/// references a built-in is refused at parse time, before the install expands
/// it into an absolute path.
fn validate_mcp_strings(
    server: &str,
    transport: &McpTransport,
    env: &BTreeMap<String, String>,
    path: &Path,
) -> Result<(), PluginError> {
    // One variable may repeat under the same (face, key) as long as every
    // occurrence carries the same `:-` default. Two different defaults would
    // split the consent face (which dedups by (face, key, var), keeping the
    // first) from the install (which resolves each occurrence with its own
    // default), silently persisting a value the consent face never showed
    // (#1793). An occurrence without a default is skipped: it has no value to
    // apply silently, and the install refuses it when unselected -- an
    // env/header value that is exactly the placeholder is omitted instead,
    // which also persists nothing.
    let mut seen_defaults: Vec<(PluginMcpConfigFace, String, String, String)> = Vec::new();
    let mut check = |face: PluginMcpConfigFace,
                     key: &str,
                     value: &str,
                     field: &str|
     -> Result<(), PluginError> {
        validate_no_builtin_escape(value, field, server, path)?;
        validate_placeholder_grammar(value, field, server, path)?;
        for token in user_placeholder_tokens(value) {
            let Some(default) = token.default else {
                continue;
            };
            match seen_defaults
                .iter()
                .find(|(f, k, v, _)| *f == face && *k == key && *v == token.name)
            {
                Some((_, _, _, first)) if first != default => {
                    return Err(invalid_mcp(
                        path,
                        server,
                        format!(
                            "`{key}` declares `${{{}}}` with conflicting `:-` defaults \
                             `{first}` and `{default}`; every occurrence of one variable must \
                             share one default",
                            token.name
                        ),
                    ));
                }
                Some(_) => {}
                None => seen_defaults.push((
                    face,
                    key.to_string(),
                    token.name.to_string(),
                    default.to_string(),
                )),
            }
        }
        Ok(())
    };
    match transport {
        McpTransport::Stdio { command, args, cwd } => {
            check(PluginMcpConfigFace::Field, "command", command, "command")?;
            for arg in args {
                check(PluginMcpConfigFace::Field, "args", arg, "args")?;
            }
            if let Some(cwd) = cwd {
                check(PluginMcpConfigFace::Field, "cwd", cwd, "cwd")?;
            }
        }
        McpTransport::Sse { url, headers } | McpTransport::Http { url, headers } => {
            check(PluginMcpConfigFace::Field, "url", url, "url")?;
            for (key, value) in headers {
                check(PluginMcpConfigFace::Header, key, value, "headers")?;
            }
        }
    }
    for (key, value) in env {
        check(PluginMcpConfigFace::Env, key, value, "env")?;
    }
    Ok(())
}

fn validate_no_builtin_escape(
    value: &str,
    field: &str,
    server: &str,
    path: &Path,
) -> Result<(), PluginError> {
    const BUILTINS: [&str; 4] = [
        "${PLUGIN_ROOT}",
        "${PLUGIN_DATA}",
        "${CLAUDE_PLUGIN_ROOT}",
        "${CLAUDE_PLUGIN_DATA}",
    ];
    let references_builtin = BUILTINS.iter().any(|builtin| value.contains(builtin));
    if references_builtin && value.split(['/', '\\']).any(|segment| segment == "..") {
        return Err(invalid_mcp(
            path,
            server,
            format!("`{field}` traverses out of the plugin package"),
        ));
    }
    Ok(())
}

/// One non-built-in `${NAME}` / `${NAME:-default}` occurrence.
pub(crate) struct UserPlaceholder<'a> {
    /// The variable name (never the default).
    pub name: &'a str,
    /// The `:-` fallback, when the declaration carries one.
    pub default: Option<&'a str>,
    /// The exact `${...}` text, for substitution.
    pub token: &'a str,
}

/// Malformed placeholder grammar is refused at parse time, before any
/// consent or install step. The install-time ladder substitutes `:-`
/// defaults verbatim and never rescans, so a nested placeholder in the
/// default (the tokenizer cuts at the first `}` and the install would
/// substitute the truncated fragment) or a default on a built-in variable
/// would land in the persisted config as a literal `${...}` token. An empty
/// variable name is refused with or without a default: `${}` would slip past
/// the tokenizer (which skips empty names) and persist verbatim, invisible on
/// the consent face and in the installed result.
fn validate_placeholder_grammar(
    value: &str,
    field: &str,
    server: &str,
    path: &Path,
) -> Result<(), PluginError> {
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            break;
        };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        let why = if name.is_empty() {
            Some("an empty variable name; the placeholder must name a variable")
        } else {
            match default {
                Some(d) if d.contains("${") => {
                    Some("a nested placeholder in the default; defaults must be plain text")
                }
                Some(_)
                    if matches!(
                        name,
                        "PLUGIN_ROOT" | "PLUGIN_DATA" | "CLAUDE_PLUGIN_ROOT" | "CLAUDE_PLUGIN_DATA"
                    ) =>
                {
                    Some("a default on a built-in variable; defaults must be plain text")
                }
                _ => None,
            }
        };
        if let Some(why) = why {
            return Err(invalid_mcp(
                path,
                server,
                format!("`{field}` carries `${{{inner}}}` with {why}"),
            ));
        }
        rest = &after[end + 1..];
    }
    Ok(())
}

/// Every non-built-in `${NAME}` / `${NAME:-default}` occurrence in order.
pub(crate) fn user_placeholder_tokens(value: &str) -> Vec<UserPlaceholder<'_>> {
    let mut out = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            break;
        };
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        if !name.is_empty()
            && !matches!(
                name,
                "PLUGIN_ROOT" | "PLUGIN_DATA" | "CLAUDE_PLUGIN_ROOT" | "CLAUDE_PLUGIN_DATA"
            )
        {
            out.push(UserPlaceholder {
                name,
                default,
                token: &rest[start..start + 2 + end + 1],
            });
        }
        rest = &after[end + 1..];
    }
    out
}

/// Every distinct non-built-in variable name, in first-seen order. Shared by
/// the parse-time placeholder refusal and the install-time config requests.
pub(crate) fn user_placeholders(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for placeholder in user_placeholder_tokens(value) {
        if !out.iter().any(|known| known == placeholder.name) {
            out.push(placeholder.name.to_string());
        }
    }
    out
}

/// The Agent Plugins `cwd` grammar: plugin-relative (`./…`) or rooted at
/// `${PLUGIN_ROOT}` / `${PLUGIN_DATA}`. The install separately expands and
/// containment-checks the resolved path.
fn validate_cwd_pattern(cwd: &str, server: &str, path: &Path) -> Result<(), PluginError> {
    let ok = cwd == "."
        || cwd.starts_with("./")
        || cwd == "${PLUGIN_ROOT}"
        || cwd.starts_with("${PLUGIN_ROOT}/")
        || cwd == "${PLUGIN_DATA}"
        || cwd.starts_with("${PLUGIN_DATA}/");
    if !ok {
        return Err(invalid_mcp(
            path,
            server,
            format!(
                "`cwd` must be plugin-relative (`./...`) or rooted at \
                 ${{PLUGIN_ROOT}} / ${{PLUGIN_DATA}}, got `{cwd}`"
            ),
        ));
    }
    Ok(())
}

fn optional_mcp_string(
    map: &serde_json::Map<String, serde_json::Value>,
    field: &str,
    server: &str,
    path: &Path,
) -> Result<Option<String>, PluginError> {
    match map.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(raw)) => {
            let trimmed = raw.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(other) => Err(invalid_mcp(
            path,
            server,
            format!("`{field}` must be a string, got {other}"),
        )),
    }
}

fn required_mcp_string(
    map: &serde_json::Map<String, serde_json::Value>,
    field: &str,
    server: &str,
    path: &Path,
) -> Result<String, PluginError> {
    optional_mcp_string(map, field, server, path)?
        .ok_or_else(|| invalid_mcp(path, server, format!("is missing a non-empty `{field}`")))
}

fn mcp_string_list(
    value: Option<&serde_json::Value>,
    field: &str,
    server: &str,
    path: &Path,
) -> Result<Vec<String>, PluginError> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    invalid_mcp(
                        path,
                        server,
                        format!("`{field}` must be an array of strings, got {item}"),
                    )
                })
            })
            .collect(),
        Some(other) => Err(invalid_mcp(
            path,
            server,
            format!("`{field}` must be an array of strings, got {other}"),
        )),
    }
}

fn mcp_string_map(
    value: Option<&serde_json::Value>,
    field: &str,
    server: &str,
    path: &Path,
) -> Result<BTreeMap<String, String>, PluginError> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(BTreeMap::new()),
        Some(serde_json::Value::Object(entries)) => {
            let mut map = BTreeMap::new();
            for (key, item) in entries {
                let text = item.as_str().ok_or_else(|| {
                    invalid_mcp(
                        path,
                        server,
                        format!("`{field}.{key}` must be a string, got {item}"),
                    )
                })?;
                map.insert(key.clone(), text.to_string());
            }
            Ok(map)
        }
        Some(other) => Err(invalid_mcp(
            path,
            server,
            format!("`{field}` must be an object of strings, got {other}"),
        )),
    }
}

fn invalid_mcp(path: &Path, server: &str, detail: String) -> PluginError {
    invalid_manifest(format!(
        "`{}` MCP server `{server}` {detail}",
        path.display()
    ))
}

fn invalid_manifest(detail: String) -> PluginError {
    PluginError::InvalidManifest(detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_source(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = dir.path().join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, body).unwrap();
        }
        dir
    }

    #[test]
    fn detects_the_claude_manifest_over_a_root_manifest() {
        let source = manifest_source(&[
            (".claude-plugin/plugin.json", r#"{"name":"Claude One"}"#),
            (
                "plugin.json",
                r#"{"$schema":"https://agent-plugins.org/spec/1.0.0/plugin.schema.json","name":"Agent One"}"#,
            ),
        ]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.format, SourceFormat::ClaudePlugin);
        assert_eq!(detected.name.as_deref(), Some("Claude One"));
    }

    #[test]
    fn detects_agent_plugins_only_with_the_schema_marker() {
        let source = manifest_source(&[(
            "plugin.json",
            r#"{"$schema":"https://agent-plugins.org/spec/1.0.0/plugin.schema.json","name":"Agent One","version":"0.9.0"}"#,
        )]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.format, SourceFormat::AgentPlugins);
        assert_eq!(detected.version.as_deref(), Some("0.9.0"));

        let wrong = manifest_source(&[("plugin.json", r#"{"name":"No Schema"}"#)]);
        assert!(matches!(
            detect(wrong.path()),
            Err(PluginError::InvalidManifest(_))
        ));

        // A substring in an unrelated URL is not the Agent Plugins host.
        let spoofed = manifest_source(&[(
            "plugin.json",
            r#"{"$schema":"https://evil.example/agent-plugins.org/x","name":"Spoof"}"#,
        )]);
        assert!(matches!(
            detect(spoofed.path()),
            Err(PluginError::InvalidManifest(_))
        ));
    }

    #[test]
    fn a_plain_directory_falls_back_to_pure_skills() {
        let source = manifest_source(&[("skills/sql/SKILL.md", "---\nname: sql\n---\nBody.\n")]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.format, SourceFormat::PureSkills);
        assert_eq!(detected.skills_dirs, vec![source.path().to_path_buf()]);
        assert!(detected.unsupported.is_empty());
    }

    #[test]
    fn a_version_that_escapes_the_root_is_refused() {
        let source = manifest_source(&[(
            ".claude-plugin/plugin.json",
            r#"{"name":"Tools","version":"../../escape"}"#,
        )]);
        assert!(matches!(
            detect(source.path()),
            Err(PluginError::InvalidManifest(_))
        ));

        let absolute = manifest_source(&[(
            ".claude-plugin/plugin.json",
            r#"{"name":"Tools","version":"C:\\\\evil"}"#,
        )]);
        assert!(matches!(
            detect(absolute.path()),
            Err(PluginError::InvalidManifest(_))
        ));

        // Non-semver but single-segment versions stay legal (opaque string).
        let plain = manifest_source(&[(
            ".claude-plugin/plugin.json",
            r#"{"name":"Tools","version":"1.0.0~rc1"}"#,
        )]);
        assert_eq!(
            detect(plain.path()).unwrap().version.as_deref(),
            Some("1.0.0~rc1")
        );
    }

    #[test]
    fn an_invalid_claude_manifest_is_a_hard_error() {
        let source = manifest_source(&[(".claude-plugin/plugin.json", "{ not json")]);
        assert!(matches!(
            detect(source.path()),
            Err(PluginError::InvalidManifest(_))
        ));
    }

    #[test]
    fn unsupported_components_list_commands_agents_and_hooks() {
        let source = manifest_source(&[
            (".claude-plugin/plugin.json", r#"{"name":"Tools"}"#),
            ("commands/review.md", "cmd"),
            (".claude/commands/review.md", "cmd"),
            (".claude/commands/extra.md", "cmd"),
            ("agents/helper.md", "agent"),
            ("hooks/hooks.json", "{}"),
        ]);
        let detected = detect(source.path()).unwrap();
        let got: Vec<(&str, &str)> = detected
            .unsupported
            .iter()
            .map(|c| (kind_wire(&c.kind), c.name.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("agent", "helper"),
                ("command", "extra"),
                ("command", "review"),
                ("hook", "hooks.json"),
            ]
        );
    }

    // --- MCP declarations (#1757) ----------------------------------------

    #[test]
    fn claude_mcp_reads_the_top_level_map_and_cwd() {
        let source = manifest_source(&[
            (".claude-plugin/plugin.json", r#"{"name":"Tools"}"#),
            (
                ".mcp.json",
                r#"{"gh":{"type":"stdio","command":"npx","args":["-y","gh"],"cwd":"./work"},"api":{"type":"http","url":"https://x.test/mcp"}}"#,
            ),
        ]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.mcp_servers.len(), 2);
        // Sorted by declared name: api then gh.
        assert_eq!(detected.mcp_servers[0].name, "api");
        assert!(matches!(
            detected.mcp_servers[0].transport,
            McpTransport::Http { .. }
        ));
        match &detected.mcp_servers[1].transport {
            McpTransport::Stdio { command, args, cwd } => {
                assert_eq!(command, "npx");
                assert_eq!(args, &vec!["-y".to_string(), "gh".to_string()]);
                assert_eq!(cwd.as_deref(), Some("./work"));
            }
            other => panic!("expected stdio, got {other:?}"),
        }
    }

    #[test]
    fn claude_mcp_accepts_the_mcp_servers_wrapper() {
        let source = manifest_source(&[
            (".claude-plugin/plugin.json", r#"{"name":"Tools"}"#),
            (
                ".mcp.json",
                r#"{"mcpServers":{"loc":{"command":"bun","args":["start"]}}}"#,
            ),
        ]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.mcp_servers.len(), 1);
        assert!(matches!(
            detected.mcp_servers[0].transport,
            McpTransport::Stdio { .. }
        ));
    }

    #[test]
    fn claude_mcp_infers_a_missing_type_from_the_shape() {
        // The official plugins ship `type`-less stdio entries (firebase,
        // playwright, serena, ...); a bare `url` implies streamable HTTP.
        let source = manifest_source(&[
            (".claude-plugin/plugin.json", r#"{"name":"Tools"}"#),
            (
                ".mcp.json",
                r#"{"firebase":{"command":"npx","args":["-y","firebase-tools@latest","mcp"]},"remote":{"url":"https://x.test/mcp","headers":{"Authorization":"Bearer ${TOKEN}"}}}"#,
            ),
        ]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.mcp_servers.len(), 2);
        match &detected.mcp_servers[0].transport {
            McpTransport::Stdio { command, args, .. } => {
                assert_eq!(command, "npx");
                assert_eq!(args[2], "mcp");
            }
            other => panic!("expected stdio, got {other:?}"),
        }
        match &detected.mcp_servers[1].transport {
            McpTransport::Http { url, headers } => {
                assert_eq!(url, "https://x.test/mcp");
                assert_eq!(headers["Authorization"], "Bearer ${TOKEN}");
            }
            other => panic!("expected http, got {other:?}"),
        }
    }

    #[test]
    fn agent_mcp_wraps_servers_and_maps_streamable_http() {
        let source = manifest_source(&[
            (
                "plugin.json",
                r#"{"$schema":"https://agent-plugins.org/spec/1.0.0/plugin.schema.json","name":"Agent Bundle"}"#,
            ),
            (
                "mcp.json",
                r#"{"$schema":"https://agent-plugins.org/schemas/1.0.0/mcp.schema.json","mcpServers":{"web":{"type":"streamable-http","url":"https://x.test/mcp"},"loc":{"type":"stdio","command":"srv","cwd":"${PLUGIN_DATA}/work"}}}"#,
            ),
        ]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.mcp_servers.len(), 2);
        assert!(matches!(
            detected.mcp_servers[0].transport,
            McpTransport::Stdio { .. }
        ));
        assert!(matches!(
            detected.mcp_servers[1].transport,
            McpTransport::Http { .. }
        ));
    }

    #[test]
    fn a_malformed_mcp_declaration_is_a_hard_error() {
        for body in [
            r#"{"srv":{"type":"websockets","url":"wss://x"}}"#,
            r#"{"srv":{"type":"stdio"}}"#,
            r#"{"srv":{"args":["x"]}}"#,
            // A malformed `command` implies stdio and is refused there,
            // never silently routed to the `url` arm.
            r#"{"srv":{"command":123,"url":"https://x.test/mcp"}}"#,
            r#"{"srv":{"type":"stdio","command":"${PLUGIN_ROOT}/../escape"}}"#,
            r#"{"srv":{"type":"stdio","command":"srv","cwd":"../escape"}}"#,
            // A `:-` default must be plain text: each form would persist a
            // literal `${...}` token -- the nested one via substitution.
            r#"{"srv":{"type":"stdio","command":"npx","args":["--opt=${FOO:-${BAR}}"]}}"#,
            r#"{"srv":{"type":"stdio","command":"npx","args":["--root=${PLUGIN_ROOT:-/tmp}"]}}"#,
            r#"{"srv":{"type":"stdio","command":"npx","env":{"MODE":"${:-safe}"}}}"#,
            // #1795: an empty variable name is refused with or without a `:-`
            // default; without one it previously escaped both faces.
            r#"{"srv":{"type":"stdio","command":"npx","args":["--opt=${}"]}}"#,
            // #1793: one variable cannot carry two different `:-` defaults.
            // The consent face dedups by (face, key, var) and would show only
            // the first default while the install applies each occurrence's
            // own default.
            r#"{"srv":{"type":"stdio","command":"npx","args":["--p=${V:-1}-${V:-2}"]}}"#,
        ] {
            let source = manifest_source(&[
                (".claude-plugin/plugin.json", r#"{"name":"Tools"}"#),
                (".mcp.json", body),
            ]);
            assert!(
                matches!(detect(source.path()), Err(PluginError::InvalidManifest(_))),
                "expected a hard error for {body}"
            );
        }
    }

    #[test]
    fn an_empty_variable_name_is_refused_with_its_own_attribution() {
        for body in [
            r#"{"srv":{"type":"stdio","command":"npx","env":{"MODE":"${}"}}}"#,
            r#"{"srv":{"type":"stdio","command":"npx","env":{"MODE":"${:-safe}"}}}"#,
            r#"{"srv":{"type":"stdio","command":"npx","cwd":"${}"}}"#,
        ] {
            let source = manifest_source(&[
                (".claude-plugin/plugin.json", r#"{"name":"Tools"}"#),
                (".mcp.json", body),
            ]);
            let detail = match detect(source.path()) {
                Err(PluginError::InvalidManifest(detail)) => detail,
                Err(other) => panic!("expected an invalid-manifest refusal, got {other:?}"),
                Ok(_) => panic!("expected an invalid-manifest refusal, got a parsed source"),
            };
            assert!(
                detail.contains("empty variable name"),
                "missing the empty-name attribution for {body} in: {detail}"
            );
        }
    }

    #[test]
    fn conflicting_defaults_for_one_variable_are_refused() {
        // Two declarations under the same (face, key, var) carry different
        // defaults. The consent face shows only the first; the install would
        // apply the second silently, so the parse refuses the declaration and
        // names both defaults.
        let source = manifest_source(&[
            (".claude-plugin/plugin.json", r#"{"name":"Tools"}"#),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","args":["--a=${PORT:-8080}","--b=${PORT:-9090}"]}}"#,
            ),
        ]);
        let detail = match detect(source.path()) {
            Err(PluginError::InvalidManifest(detail)) => detail,
            Err(other) => panic!("expected an invalid-manifest refusal, got {other:?}"),
            Ok(_) => panic!("expected an invalid-manifest refusal, got a parsed source"),
        };
        for needle in ["args", "PORT", "8080", "9090"] {
            assert!(detail.contains(needle), "missing `{needle}` in: {detail}");
        }
    }

    #[test]
    fn duplicate_placeholder_with_the_same_default_is_accepted() {
        // Same default on every occurrence: the single consent row and the
        // install-time substitution agree, so the declaration stays valid.
        let source = manifest_source(&[
            (".claude-plugin/plugin.json", r#"{"name":"Tools"}"#),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","args":["--a=${PORT:-8080}","--b=${PORT:-8080}"]}}"#,
            ),
        ]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.mcp_servers.len(), 1);
    }

    #[test]
    fn differing_defaults_across_keys_stay_legal() {
        // The refusal scope is one consent row -- (face, key, var) -- not the
        // variable: the same variable may carry different defaults across
        // keys, faces, or header names (each row shows its own), and two
        // variables under one key never conflict (#1793).
        let source = manifest_source(&[
            (".claude-plugin/plugin.json", r#"{"name":"Tools"}"#),
            (
                ".mcp.json",
                r#"{"stdio":{"type":"stdio","command":"${V:-1}","args":["--v=${V:-2}","--m=${X:-3}"]},"remote":{"type":"http","url":"https://x.test/mcp","headers":{"a":"${V:-4}","b":"${V:-5}-${Z:-6}"}}}"#,
            ),
        ]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.mcp_servers.len(), 2);
    }

    #[test]
    fn a_missing_mcp_file_declares_no_servers() {
        let source = manifest_source(&[(".claude-plugin/plugin.json", r#"{"name":"Tools"}"#)]);
        assert!(detect(source.path()).unwrap().mcp_servers.is_empty());
    }
}
