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
//! Every resolved component path must stay inside the package: a symlink /
//! junction at a marker, manifest, or component directory is refused. The
//! installer's copy step separately refuses links nested inside a skill.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::model::{PluginError, PluginUnsupportedComponent, PluginUnsupportedKind};
use crate::skills::registry::is_linked;

/// The Claude plugin manifest directory.
const CLAUDE_MANIFEST_DIR: &str = ".claude-plugin";
/// The manifest file name in both layouts.
const MANIFEST_FILE: &str = "plugin.json";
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
    /// The directory whose immediate child directories are skills. `None` when
    /// a manifest layout declares no skills directory -- the scan then yields
    /// no rows and the install refuses with `NoSkills`.
    pub skills_dir: Option<PathBuf>,
    /// The manifest name (the default display name / slug seed), when present.
    pub name: Option<String>,
    /// The manifest version (the record version), when present.
    pub version: Option<String>,
    /// Components the source declares that this build does not import.
    pub unsupported: Vec<PluginUnsupportedComponent>,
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
        skills_dir: Some(source.to_path_buf()),
        name: None,
        version: None,
        unsupported: Vec::new(),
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
    let manifest = read_manifest(manifest_path)?;
    let name = manifest_string(&manifest, "name", manifest_path)?;
    let version = validate_version(
        manifest_string(&manifest, "version", manifest_path)?,
        manifest_path,
    )?;
    let skills_dir = match resolve_dir(source, "skills")? {
        Some(dir) => Some(dir),
        None => resolve_dir(source, ".claude/skills")?,
    };
    Ok(DetectedSource {
        format: SourceFormat::ClaudePlugin,
        skills_dir,
        name,
        version,
        unsupported: claude_unsupported(source)?,
    })
}

fn detect_agent(source: &Path, manifest_path: &Path) -> Result<DetectedSource, PluginError> {
    let manifest = read_manifest(manifest_path)?;
    let schema = manifest
        .get("$schema")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !schema.contains(AGENT_PLUGINS_SCHEMA_MARKER) {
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
        skills_dir: resolve_dir(source, "skills")?,
        name,
        version,
        unsupported: Vec::new(),
    })
}

/// Read a manifest, refusing a linked file: the package must be self-contained
/// (ADR-0161 Decision 3), so a manifest that escapes the source root is an
/// error rather than content pulled in from outside.
fn read_manifest(path: &Path) -> Result<serde_json::Value, PluginError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| invalid_manifest(format!("cannot stat `{}`: {e}", path.display())))?;
    if is_linked(&meta) {
        return Err(invalid_manifest(format!(
            "`{}` is a symlink / junction; plugin manifests must resolve inside \
             the package",
            path.display()
        )));
    }
    let text = fs::read_to_string(path)
        .map_err(|e| invalid_manifest(format!("cannot read `{}`: {e}", path.display())))?;
    serde_json::from_str(&text)
        .map_err(|e| invalid_manifest(format!("`{}` is not valid JSON: {e}", path.display())))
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
    let plain = version != "."
        && version != ".."
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'));
    if !plain {
        return Err(invalid_manifest(format!(
            "`{}` field `version` must be a plain version string (letters, digits, \
             `.`, `-`, `_`, `+`), got `{version}`",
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
        Ok(meta) if meta.is_dir() => Ok(Some(path)),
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
        Ok(meta) if meta.is_file() => out.push(PluginUnsupportedComponent {
            kind: PluginUnsupportedKind::Hook,
            name: "hooks.json".to_string(),
        }),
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
    }

    #[test]
    fn a_plain_directory_falls_back_to_pure_skills() {
        let source = manifest_source(&[("skills/sql/SKILL.md", "---\nname: sql\n---\nBody.\n")]);
        let detected = detect(source.path()).unwrap();
        assert_eq!(detected.format, SourceFormat::PureSkills);
        assert_eq!(detected.skills_dir.as_deref(), Some(source.path()));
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
}
