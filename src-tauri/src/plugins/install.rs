//! Local-directory install + the plugin side of the skills scan (ADR-0161
//! Decisions 3, 5, 7, 8; source layouts from issue #1755).
//!
//! A source is first normalized by [`super::format::detect`] into a skills
//! directory: a pure-skills directory (its immediate children are Agent Skills
//! spec directories) or one of the two manifest layouts, whose skills live in
//! a `skills/` directory. From there the scan is identical: a child is
//! materialized under its frontmatter `name` (renamed when the source
//! directory name differs), an invalid `name` is skipped and reported, and two
//! children sharing a `name` fail the WHOLE install with the conflict list.
//! Nothing is linked: every install is a whole-package copy into
//! `<plugins_root>/<plugin-id>/versions/<version>/skills/<name>`.
//!
//! The install record is written LAST; before it lands nothing references
//! the staged directory, and a record-write failure removes the directory --
//! so a half-installed plugin cannot exist.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use super::format::{
    detect, user_placeholder_tokens, user_placeholders, DetectedSource, SourceFormat,
};
use super::model::{
    normalize_slug, validate_slug, InstallReport, PluginComponents, PluginError,
    PluginMcpComponent, PluginMcpConfigFace, PluginMcpConfigRequest, PluginMcpHostRead,
    PluginMcpServer, PluginPreview, PluginPreviewMcpServer, PluginPreviewMcpTransport,
    PluginPreviewSkill, PluginRecord, PluginSkillComponent, PluginSource, SkippedPluginSkill,
    INITIAL_VERSION,
};
use super::store::{lock_install_record, read_installed, write_installed};
use crate::app_config::io::is_secret_header_name;
use crate::mcp::config::{McpServerConfig, McpServerId, McpTransport};
use crate::mcp::import::is_secret_env_key;
use crate::provider::live_config::LiveProviderConfig;
use crate::skills::model::{
    validate_body, validate_description, validate_skill_name, Acquired, SkillEntry, SkillPluginRef,
    SkippedSkill,
};
use crate::skills::registry::is_linked;
use sha2::{Digest, Sha256};

use crate::skills::{frontmatter, registry};

/// Recursion depth cap for the package copy; a runaway tree fails instead of
/// overflowing the stack.
const COPY_DEPTH_CAP: usize = 32;

/// One evaluated child directory: either a materializable skill or the
/// English reason it is skipped.
struct ScanChild {
    /// The source directory's file name (the preview / report label).
    dir: String,
    /// The child's resolved directory (the copy source).
    path: PathBuf,
    skill: Result<ScannedSkill, String>,
}

/// One materializable child skill (validated, not yet copied).
struct ScannedSkill {
    name: String,
    description: String,
}

/// One installable skill with its content digest (#1759).
pub(crate) struct PreparedSkill {
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) digest: String,
}

/// A source scanned and digested but not yet materialized. Install, update
/// check, and update apply all share this one evaluation (ADR-0161 Decision
/// 11: the digest must be computed from the same content the install copies).
pub(crate) struct PreparedSource {
    /// The materializable root (the local source or the GitHub extraction).
    pub(crate) root: PathBuf,
    pub(crate) detected: DetectedSource,
    pub(crate) installable: Vec<PreparedSkill>,
    pub(crate) skipped: Vec<SkippedPluginSkill>,
    pub(crate) content_digest: String,
}

/// Evaluate a source: detect the layout, scan its skills, and digest the
/// installable content. Refusals match the install path (duplicate names,
/// no supported components).
pub(crate) fn prepare_source(source: &Path) -> Result<PreparedSource, PluginError> {
    let detected = detect(source)?;
    let children = scan_detected(&detected)?;

    let duplicates = duplicate_names(&children);
    if !duplicates.is_empty() {
        return Err(PluginError::DuplicateSkillNames(duplicates.join(", ")));
    }

    let mut installable = Vec::new();
    let mut skipped = Vec::new();
    for child in children {
        match child.skill {
            Ok(skill) => {
                let digest = hash_skill_dir(&child.path)?;
                installable.push(PreparedSkill {
                    path: child.path,
                    name: skill.name,
                    description: skill.description,
                    digest,
                });
            }
            Err(reason) => skipped.push(SkippedPluginSkill {
                dir: child.dir,
                reason,
            }),
        }
    }
    if installable.is_empty() && detected.mcp_servers.is_empty() {
        let detail = if skipped.is_empty() {
            "no skill directories or MCP servers were found in the plugin source".to_string()
        } else {
            skipped
                .iter()
                .map(|s| format!("{}: {}", s.dir, s.reason))
                .collect::<Vec<_>>()
                .join("; ")
        };
        return Err(PluginError::NoSkills(detail));
    }

    let content_digest = compute_content_digest(&detected, source, &installable)?;
    Ok(PreparedSource {
        root: source.to_path_buf(),
        detected,
        installable,
        skipped,
        content_digest,
    })
}

/// SHA-256 of everything the install materializes: every skill directory, the
/// manifest layout's package content, and the raw MCP declarations. Canonical
/// bytes -- sorted entries, length-prefixed file bodies -- so identical
/// content digests identically across sources (local folder vs GitHub
/// archive).
fn compute_content_digest(
    detected: &DetectedSource,
    source: &Path,
    installable: &[PreparedSkill],
) -> Result<String, PluginError> {
    let mut hasher = Sha256::new();
    hasher.update(b"toptopduck-plugin-v1\0");
    hasher.update(format!("{:?}", detected.format).as_bytes());
    hasher.update([0]);

    let mut skills: Vec<&PreparedSkill> = installable.iter().collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    for skill in skills {
        hasher.update(b"S\0");
        hasher.update(skill.name.as_bytes());
        hasher.update([0]);
        hasher.update(skill.digest.as_bytes());
        hasher.update([0]);
    }

    if detected.format != SourceFormat::PureSkills {
        hasher.update(b"P\0");
        hash_package_content(source, &mut hasher)?;
    }

    let mut declarations: Vec<&PluginMcpServer> = detected.mcp_servers.iter().collect();
    declarations.sort_by(|a, b| a.name.cmp(&b.name));
    let bytes = serde_json::to_vec(&declarations)
        .map_err(|e| PluginError::FileFailure(format!("serialize MCP declarations failed: {e}")))?;
    hasher.update(b"M\0");
    hasher.update(bytes);

    Ok(finish_hex(hasher))
}

fn finish_hex(hasher: Sha256) -> String {
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// SHA-256 of one skill directory's relative paths + file bodies.
pub(crate) fn hash_skill_dir(dir: &Path) -> Result<String, PluginError> {
    let mut hasher = Sha256::new();
    hash_tree(dir, dir, 0, &mut hasher)?;
    Ok(finish_hex(hasher))
}

/// Walk a tree in sorted order, feeding the relative path and body of every
/// file. Linked entries are skipped here (the copy step refuses them, so a
/// link-bearing source fails honestly at apply time).
fn hash_tree(
    root: &Path,
    dir: &Path,
    depth: usize,
    hasher: &mut Sha256,
) -> Result<(), PluginError> {
    if depth >= COPY_DEPTH_CAP {
        return Err(PluginError::FileFailure(format!(
            "hash recursion depth cap ({COPY_DEPTH_CAP}) exceeded at `{}`",
            dir.display()
        )));
    }
    let mut entries = fs::read_dir(dir)
        .map_err(|e| fs_failure("read a plugin directory for hashing", dir, e))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| PluginError::FileFailure(format!("read `{}` failed: {e}", dir.display())))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_linked(&meta) {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if meta.is_dir() {
            hasher.update(b"D\0");
            hasher.update(rel.as_bytes());
            hasher.update([0]);
            hash_tree(root, &path, depth + 1, hasher)?;
        } else if meta.is_file() {
            let bytes = fs::read(&path)
                .map_err(|e| fs_failure("read a plugin file for hashing", &path, e))?;
            hasher.update(b"F\0");
            hasher.update(rel.as_bytes());
            hasher.update([0]);
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
        }
    }
    Ok(())
}

/// Hash the manifest layout's non-skill package content with the same
/// inclusion rules the copy uses (hidden entries and the excluded component
/// directories are not materialized).
fn hash_package_content(source: &Path, hasher: &mut Sha256) -> Result<(), PluginError> {
    let mut entries = fs::read_dir(source)
        .map_err(|e| fs_failure("read the plugin package for hashing", source, e))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            PluginError::FileFailure(format!("read `{}` failed: {e}", source.display()))
        })?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || PACKAGE_COPY_EXCLUDED.contains(&name.as_ref()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_linked(&meta) {
            continue;
        }
        if meta.is_dir() {
            hasher.update(b"PD\0");
            hasher.update(name.as_bytes());
            hasher.update([0]);
            hash_tree(&path, &path, 0, hasher)?;
        } else if meta.is_file() {
            let bytes = fs::read(&path)
                .map_err(|e| fs_failure("read a package file for hashing", &path, e))?;
            hasher.update(b"PF\0");
            hasher.update(name.as_bytes());
            hasher.update([0]);
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
        }
    }
    Ok(())
}

/// Scan every skills directory the detected layout declares (no rows when a
/// manifest layout declares none). A manifest layout treats a linked child as
/// an escape and refuses the whole source; the pure-skills layout keeps the
/// #1754 behavior of reporting it as a skip.
fn scan_detected(detected: &DetectedSource) -> Result<Vec<ScanChild>, PluginError> {
    let strict_links = detected.format != SourceFormat::PureSkills;
    let mut children = Vec::new();
    for dir in &detected.skills_dirs {
        children.extend(scan_source(dir, strict_links)?);
    }
    Ok(children)
}

/// Scan the immediate child directories of a skills directory. Hidden
/// children are skipped (internal layout noise); a non-directory entry is not
/// a skill. A child that fails validation is returned as a skip reason so the
/// preview / report can explain it -- one bad skill never hides the rest.
fn scan_source(source: &Path, strict_links: bool) -> Result<Vec<ScanChild>, PluginError> {
    let entries = fs::read_dir(source).map_err(|e| {
        PluginError::SourceUnreadable(format!("cannot read `{}`: {e}", source.display()))
    })?;
    let mut children = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            PluginError::SourceUnreadable(format!(
                "cannot read an entry under `{}`: {e}",
                source.display()
            ))
        })?;
        let path = entry.path();
        // Own metadata, never the link's target: a symlink / junction child
        // is refused for the same reason the manifest formats refuse one
        // (ADR-0161 Decision 3 -- the package must be self-contained), so it
        // is skipped with the reason instead of being followed out of the
        // source tree.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_linked(&meta) {
            let Some(dir) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if dir.starts_with('.') {
                continue;
            }
            if strict_links {
                return Err(PluginError::InvalidManifest(format!(
                    "`{}` is a symlink / junction; plugin sources must be \
                     self-contained",
                    path.display()
                )));
            }
            children.push(ScanChild {
                dir: dir.to_string(),
                path,
                skill: Err(
                    "is a symlink / junction; plugin sources must be self-contained".to_string(),
                ),
            });
            continue;
        }
        if !meta.is_dir() {
            continue;
        }
        let Some(dir) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if dir.starts_with('.') {
            continue;
        }
        let skill = load_child_skill(&path);
        children.push(ScanChild {
            dir: dir.to_string(),
            path,
            skill,
        });
    }
    Ok(children)
}

/// Validate one child skill directory: frontmatter `name` / `description` +
/// a non-blank body. A read / parse failure is the skip reason.
fn load_child_skill(dir: &Path) -> Result<ScannedSkill, String> {
    let md_path = dir.join("SKILL.md");
    let bytes =
        fs::read(&md_path).map_err(|e| format!("cannot read `{}`: {e}", md_path.display()))?;
    let raw = String::from_utf8_lossy(&bytes);
    let parsed = frontmatter::parse_skill_md(&raw)?;
    let name = frontmatter::get_string(&parsed.frontmatter, "name")
        .ok_or_else(|| "frontmatter is missing a `name` string".to_string())?;
    validate_skill_name(&name).map_err(|e| e.to_string())?;
    let description = frontmatter::get_string(&parsed.frontmatter, "description")
        .ok_or_else(|| "frontmatter is missing a `description` string".to_string())?;
    validate_description(&description).map_err(|e| e.to_string())?;
    validate_body(&parsed.body).map_err(|e| e.to_string())?;
    Ok(ScannedSkill { name, description })
}

/// The frontmatter `name`s installed by more than one child -- the
/// whole-install conflict list (ADR-0161 Decision 8).
fn duplicate_names(children: &[ScanChild]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut dupes = BTreeSet::new();
    for child in children {
        if let Ok(skill) = &child.skill {
            if !seen.insert(skill.name.clone()) {
                dupes.insert(skill.name.clone());
            }
        }
    }
    dupes.into_iter().collect()
}

/// The default display name: the manifest `name`, else the caller's
/// repository-level fallback (GitHub sources name the repository, never the
/// `repo-<sha>` extraction directory), else the source directory name, else a
/// literal fallback.
fn fallback_display_name(
    source: &Path,
    detected: &DetectedSource,
    explicit: Option<&str>,
) -> String {
    detected
        .name
        .clone()
        .or_else(|| explicit.map(str::to_string))
        .unwrap_or_else(|| {
            source
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("plugin")
                .to_string()
        })
}

/// The preview the consent dialog renders before install (ADR-0161 Decision
/// 9): every child row, the declared-but-unsupported components, the default
/// name / slug (manifest `name` when present), and any conflict. No
/// filesystem writes.
pub fn preview_local_dir(source: &Path) -> Result<PluginPreview, PluginError> {
    preview_materialized(source, None)
}

/// Preview an already-materialized source (a local directory or an extracted
/// GitHub archive). `fallback_name` supplies the non-manifest default name
/// (the repository name for GitHub sources).
pub fn preview_materialized(
    source: &Path,
    fallback_name: Option<&str>,
) -> Result<PluginPreview, PluginError> {
    let detected = detect(source)?;
    let children = scan_detected(&detected)?;
    let suggested_name = fallback_display_name(source, &detected, fallback_name);
    let slug = normalize_slug(&suggested_name);
    let slug_error = validate_slug(&slug).err().map(|e| e.to_string());
    let skills = children
        .iter()
        .map(|child| match &child.skill {
            Ok(skill) => PluginPreviewSkill {
                dir: child.dir.clone(),
                name: Some(skill.name.clone()),
                description: Some(skill.description.clone()),
                skip_reason: None,
            },
            Err(reason) => PluginPreviewSkill {
                dir: child.dir.clone(),
                name: None,
                description: None,
                skip_reason: Some(reason.clone()),
            },
        })
        .collect();
    Ok(PluginPreview {
        suggested_name,
        slug,
        slug_error,
        skills,
        mcp_servers: preview_mcp_servers(&detected.mcp_servers)?,
        unsupported: detected.unsupported,
        conflicts: duplicate_names(&children),
    })
}

// ---------------------------------------------------------------------------
// MCP components (#1757)
// ---------------------------------------------------------------------------

/// One resolved MCP server plus the keychain values its install must write.
pub(crate) struct ResolvedMcp {
    pub(crate) declared_name: String,
    pub(crate) config: McpServerConfig,
    pub(crate) secrets: Vec<ResolvedSecret>,
}

pub(crate) struct ResolvedSecret {
    pub(crate) face: PluginMcpConfigFace,
    pub(crate) key: String,
    pub(crate) value: String,
}

/// The values one face (env or headers) contributes to the installed config:
/// the plain (non-secret) values, the keychain-declared names, and the
/// resolved secret values to write after the config lands.
#[derive(Default)]
struct ProcessedValues {
    plain: BTreeMap<String, String>,
    keychain_keys: Vec<String>,
    secrets: Vec<ResolvedSecret>,
}

/// The consent preview rows for every declared MCP server. Secret-named
/// literal values refuse the preview too, so the dialog never presents an
/// install that would be refused.
fn preview_mcp_servers(
    declarations: &[PluginMcpServer],
) -> Result<Vec<PluginPreviewMcpServer>, PluginError> {
    let mut out = Vec::new();
    for declaration in declarations {
        out.push(preview_mcp_server(declaration)?);
    }
    Ok(out)
}

/// The consent preview row for one declaration (#1759 reuses this for the
/// update dialog's re-consent face).
pub(crate) fn preview_mcp_server(
    declaration: &PluginMcpServer,
) -> Result<PluginPreviewMcpServer, PluginError> {
    refuse_secret_literals(declaration)?;
    refuse_secret_placeholders(declaration)?;
    let transport = match &declaration.transport {
        McpTransport::Stdio { command, args, cwd } => PluginPreviewMcpTransport::Stdio {
            command: command.clone(),
            args: args.clone(),
            cwd: cwd.clone(),
        },
        McpTransport::Sse { url, .. } | McpTransport::Http { url, .. } => {
            PluginPreviewMcpTransport::Remote { url: url.clone() }
        }
    };
    Ok(PluginPreviewMcpServer {
        name: declaration.name.clone(),
        transport,
        config: mcp_config_requests(declaration),
    })
}

/// Every `${VAR}` request a declaration raises, one row per (face, key, var).
pub(crate) fn mcp_config_requests(declaration: &PluginMcpServer) -> Vec<PluginMcpConfigRequest> {
    let mut requests = Vec::new();
    for (key, value) in &declaration.env {
        push_requests(
            &mut requests,
            &declaration.name,
            PluginMcpConfigFace::Env,
            key,
            value,
            is_secret_env_key(key),
        );
    }
    match &declaration.transport {
        McpTransport::Stdio { command, args, cwd } => {
            push_requests(
                &mut requests,
                &declaration.name,
                PluginMcpConfigFace::Field,
                "command",
                command,
                false,
            );
            for arg in args {
                push_requests(
                    &mut requests,
                    &declaration.name,
                    PluginMcpConfigFace::Field,
                    "args",
                    arg,
                    false,
                );
            }
            if let Some(cwd) = cwd {
                push_requests(
                    &mut requests,
                    &declaration.name,
                    PluginMcpConfigFace::Field,
                    "cwd",
                    cwd,
                    false,
                );
            }
        }
        McpTransport::Sse { url, headers } | McpTransport::Http { url, headers } => {
            push_requests(
                &mut requests,
                &declaration.name,
                PluginMcpConfigFace::Field,
                "url",
                url,
                false,
            );
            for (key, value) in headers {
                push_requests(
                    &mut requests,
                    &declaration.name,
                    PluginMcpConfigFace::Header,
                    key,
                    value,
                    is_secret_header_name(key),
                );
            }
        }
    }
    requests
}

fn push_requests(
    requests: &mut Vec<PluginMcpConfigRequest>,
    server: &str,
    face: PluginMcpConfigFace,
    key: &str,
    value: &str,
    secret: bool,
) {
    // Tokens (not the name-only list) so each row carries the declared `:-`
    // default; the consent face shows it because it silently applies when a
    // non-secret row is left unchecked (#1791; a secret key routes to the
    // keychain and ignores its default). The dedup key stays (face, key,
    // var): a re-declared same-name variable keeps the first-seen default.
    // Install-time substitution is per occurrence, not per row: every token
    // falls back to its own declared default, so this row's default is just
    // the first occurrence's. The parse refuses a re-declaration whose
    // defaults differ (#1793), so the two never disagree.
    for placeholder in user_placeholder_tokens(value) {
        let var = placeholder.name.to_string();
        let duplicate = requests
            .iter()
            .any(|r| r.face == face && r.key == key && r.var == var);
        if !duplicate {
            requests.push(PluginMcpConfigRequest {
                server: server.to_string(),
                face,
                key: key.to_string(),
                default: placeholder.default.map(str::to_string),
                var,
                secret,
            });
        }
    }
}

/// A credential-shaped `${VAR}` (one whose NAME matches the secret scan) must
/// resolve into a keychain-backed key: under a non-secret env / header key, or
/// inside a persisted field (command / args / cwd / url), it would be written
/// to app-config in plaintext. Refuse both shapes up front.
fn refuse_secret_placeholders(declaration: &PluginMcpServer) -> Result<(), PluginError> {
    let check = |face: PluginMcpConfigFace, key: &str, value: &str| -> Result<(), PluginError> {
        for var in user_placeholders(value) {
            if is_secret_env_key(&var) {
                return Err(PluginError::SecretLiteral(format!(
                    "`{}` {face} `{key}` reads `${{{var}}}`, a credential-shaped \
                     variable; declare it under a keychain-backed env / header key",
                    declaration.name
                )));
            }
        }
        Ok(())
    };
    for (key, value) in &declaration.env {
        if !is_secret_env_key(key) {
            check(PluginMcpConfigFace::Env, key, value)?;
        }
    }
    match &declaration.transport {
        McpTransport::Stdio { command, args, cwd } => {
            check(PluginMcpConfigFace::Field, "command", command)?;
            for arg in args {
                check(PluginMcpConfigFace::Field, "args", arg)?;
            }
            if let Some(cwd) = cwd {
                check(PluginMcpConfigFace::Field, "cwd", cwd)?;
            }
        }
        McpTransport::Sse { url, headers } | McpTransport::Http { url, headers } => {
            check(PluginMcpConfigFace::Field, "url", url)?;
            for (key, value) in headers {
                if !is_secret_header_name(key) {
                    check(PluginMcpConfigFace::Header, key, value)?;
                }
            }
        }
    }
    Ok(())
}

/// ADR-0161 Decision 10: a secret-named env / header carrying a LITERAL value
/// (no `${VAR}` placeholder) refuses the install -- credential values belong
/// in the keychain and are supplied after install, never persisted plaintext.
fn refuse_secret_literals(declaration: &PluginMcpServer) -> Result<(), PluginError> {
    for (key, value) in &declaration.env {
        if is_secret_env_key(key) && user_placeholders(value).is_empty() {
            return Err(secret_literal_error(
                &declaration.name,
                PluginMcpConfigFace::Env,
                key,
            ));
        }
    }
    if let Some(headers) = header_map(&declaration.transport) {
        for (key, value) in headers {
            if is_secret_header_name(key) && user_placeholders(value).is_empty() {
                return Err(secret_literal_error(
                    &declaration.name,
                    PluginMcpConfigFace::Header,
                    key,
                ));
            }
        }
    }
    Ok(())
}

/// The one refusal shape both the preview-time scan and the install-time value
/// processing use (they must not drift apart).
fn secret_literal_error(server: &str, face: PluginMcpConfigFace, key: &str) -> PluginError {
    PluginError::SecretLiteral(format!(
        "`{server}` {face} `{key}` carries a literal value; credentials are configured after install"
    ))
}

/// The header map of a remote transport (`None` for stdio, which has no HTTP
/// headers).
fn header_map(transport: &McpTransport) -> Option<&BTreeMap<String, String>> {
    match transport {
        McpTransport::Stdio { .. } => None,
        McpTransport::Sse { headers, .. } | McpTransport::Http { headers, .. } => Some(headers),
    }
}

/// Resolve every declaration into a ready-to-persist `McpServerConfig` plus
/// its keychain values. Runs BEFORE the package copy, so a refusal (secret
/// literal, unresolved placeholder, unset host variable) writes nothing.
pub(crate) fn resolve_mcp_servers(
    declarations: &[PluginMcpServer],
    plugin_display_name: &str,
    root: &Path,
    data: &Path,
    env_reads: &[PluginMcpHostRead],
    existing_ids: &BTreeMap<String, McpServerId>,
) -> Result<Vec<ResolvedMcp>, PluginError> {
    let mut out = Vec::with_capacity(declarations.len());
    for declaration in declarations {
        refuse_secret_literals(declaration)?;
        refuse_secret_placeholders(declaration)?;
        let env = process_values(
            &declaration.name,
            PluginMcpConfigFace::Env,
            &declaration.env,
            is_secret_env_key,
            env_reads,
            root,
            data,
        )?;
        let (transport, header_values) = match &declaration.transport {
            McpTransport::Stdio { command, args, cwd } => {
                let command =
                    resolve_field(&declaration.name, "command", command, env_reads, root, data)?;
                let args = args
                    .iter()
                    .map(|arg| resolve_field(&declaration.name, "args", arg, env_reads, root, data))
                    .collect::<Result<Vec<_>, PluginError>>()?;
                let cwd = cwd
                    .as_deref()
                    .map(|cwd| resolve_field(&declaration.name, "cwd", cwd, env_reads, root, data))
                    .transpose()?
                    .map(|cwd| resolve_cwd(&cwd, root, data))
                    .transpose()?;
                (
                    McpTransport::Stdio { command, args, cwd },
                    ProcessedValues::default(),
                )
            }
            McpTransport::Sse { url, headers } | McpTransport::Http { url, headers } => {
                let url = resolve_field(&declaration.name, "url", url, env_reads, root, data)?;
                let processed = process_values(
                    &declaration.name,
                    PluginMcpConfigFace::Header,
                    headers,
                    is_secret_header_name,
                    env_reads,
                    root,
                    data,
                )?;
                let headers = processed.plain.clone();
                let transport = if matches!(declaration.transport, McpTransport::Sse { .. }) {
                    McpTransport::Sse { url, headers }
                } else {
                    McpTransport::Http { url, headers }
                };
                (transport, processed)
            }
        };
        let mut secrets = env.secrets;
        secrets.extend(header_values.secrets);
        out.push(ResolvedMcp {
            declared_name: declaration.name.clone(),
            config: McpServerConfig {
                id: existing_ids
                    .get(&declaration.name)
                    .cloned()
                    .unwrap_or_else(|| McpServerId(uuid::Uuid::new_v4().simple().to_string())),
                display_name: format!("{plugin_display_name} / {}", declaration.name),
                transport,
                env: env.plain,
                keychain_env_keys: env.keychain_keys,
                keychain_header_keys: header_values.keychain_keys,
                timeout_ms: None,
                enabled: true,
            },
            secrets,
        });
    }
    Ok(out)
}

/// Process one face's declared values against the user's opt-ins. A value
/// with no `${VAR}` is a plain value (or a refused secret literal); a value
/// that is exactly one unresolved placeholder is omitted (a secret-named key
/// stays declared so the user can fill it after install); a fully resolved
/// secret value becomes a keychain write; an embedded unresolved placeholder
/// refuses the install with an actionable message -- unless the key is
/// secret-named, which stays declared in the keychain whatever the
/// placeholder shape (its declared value is never persisted; the user
/// supplies the real one after install).
fn process_values(
    server_name: &str,
    face: PluginMcpConfigFace,
    values: &BTreeMap<String, String>,
    secret_named: fn(&str) -> bool,
    env_reads: &[PluginMcpHostRead],
    root: &Path,
    data: &Path,
) -> Result<ProcessedValues, PluginError> {
    let mut out = ProcessedValues::default();
    for (key, raw) in values {
        let value = expand_builtins(raw, root, data);
        let placeholders = user_placeholder_tokens(&value);
        if placeholders.is_empty() {
            if secret_named(key) {
                return Err(secret_literal_error(server_name, face, key));
            }
            out.plain.insert(key.clone(), value);
            continue;
        }
        let mut resolved_value = value.clone();
        let mut unresolved = Vec::new();
        for placeholder in &placeholders {
            let var = placeholder.name;
            let opted_in = env_reads.iter().any(|r| {
                r.server == server_name && r.face == face && r.key == *key && r.var == var
            });
            // A `:-` default never supplies a secret-named value: the key is
            // declared in the keychain instead, with the user filling the
            // real value after install.
            let fallback = if secret_named(key) {
                None
            } else {
                placeholder.default
            };
            match placeholder_replacement(var, fallback, opted_in) {
                Some(text) => resolved_value = resolved_value.replace(placeholder.token, &text),
                None if opted_in => {
                    return Err(PluginError::McpConfigRequired(format!(
                        "`{server_name}` {face} `{key}` reads `${{{var}}}`, but that \
                         environment variable is not set"
                    )));
                }
                None => unresolved.push(var.to_string()),
            }
        }
        if !unresolved.is_empty() {
            // An unset value is representable only when the WHOLE value is a
            // placeholder; a secret-named key skips that constraint and is
            // declared in the keychain either way -- its declared value is
            // never persisted, so the placeholder shape does not matter (the
            // user supplies the value after install).
            if secret_named(key)
                || (unresolved.len() == 1
                    && exact_placeholder(&value) == Some(unresolved[0].as_str()))
            {
                if secret_named(key) {
                    out.keychain_keys.push(key.clone());
                }
                continue;
            }
            return Err(PluginError::McpConfigRequired(format!(
                "`{server_name}` {face} `{key}` embeds `${{{}}}`; enable \
                 \"read from the environment\" for it, or remove the placeholder",
                unresolved[0]
            )));
        }
        if secret_named(key) {
            out.keychain_keys.push(key.clone());
            out.secrets.push(ResolvedSecret {
                face,
                key: key.clone(),
                value: resolved_value,
            });
        } else {
            out.plain.insert(key.clone(), resolved_value);
        }
    }
    Ok(out)
}

/// Expand the install-time built-ins (ADR-0161 Decision 10). Paths are
/// absolute by construction (the plugins root resolves through app-data). The
/// Claude spellings are accepted as aliases so Claude-format packages resolve
/// their own root/data the same way.
fn expand_builtins(value: &str, root: &Path, data: &Path) -> String {
    let root = root.to_string_lossy();
    let data = data.to_string_lossy();
    value
        .replace("${PLUGIN_ROOT}", &root)
        .replace("${CLAUDE_PLUGIN_ROOT}", &root)
        .replace("${PLUGIN_DATA}", &data)
        .replace("${CLAUDE_PLUGIN_DATA}", &data)
}

/// The replacement text for one placeholder occurrence: the host value when
/// the user opted in and the variable is set, else the declared `:-`
/// default. `None` leaves the token unresolved -- the caller refuses or
/// queues the keychain fill.
fn placeholder_replacement(var: &str, default: Option<&str>, opted_in: bool) -> Option<String> {
    if opted_in {
        std::env::var(var)
            .ok()
            .or_else(|| default.map(str::to_string))
    } else {
        default.map(str::to_string)
    }
}

/// Resolve one persisted transport field (`command` / `args` / `cwd` / `url`):
/// expand the built-ins, then substitute every user `${VAR}` the consent
/// dialog opted into. A placeholder without a `:-` default cannot be omitted
/// (it would change the command), so an unselected one refuses with an
/// actionable message; a declared default fills it instead.
fn resolve_field(
    server: &str,
    field: &str,
    raw: &str,
    env_reads: &[PluginMcpHostRead],
    root: &Path,
    data: &Path,
) -> Result<String, PluginError> {
    let value = expand_builtins(raw, root, data);
    let mut resolved = value.clone();
    for placeholder in user_placeholder_tokens(&value) {
        let var = placeholder.name;
        let opted_in = env_reads.iter().any(|read| {
            read.server == server
                && read.face == PluginMcpConfigFace::Field
                && read.key == field
                && read.var == var
        });
        // A `:-` default makes the variable optional: an unselected (or
        // unset) host value falls back to the declared default.
        match placeholder_replacement(var, placeholder.default, opted_in) {
            Some(text) => resolved = resolved.replace(placeholder.token, &text),
            None if opted_in => {
                return Err(PluginError::McpConfigRequired(format!(
                    "`{server}` field `{field}` reads `${{{var}}}`, but that \
                     environment variable is not set"
                )));
            }
            None => {
                return Err(PluginError::McpConfigRequired(format!(
                    "`{server}` field `{field}` requires `${{{var}}}`; enable \
                     \"read from the environment\" for it"
                )));
            }
        }
    }
    Ok(resolved)
}

/// The variable name when the WHOLE value is one non-built-in `${NAME}`.
fn exact_placeholder(value: &str) -> Option<&str> {
    let inner = value.strip_prefix("${")?.strip_suffix('}')?;
    if inner.is_empty()
        || inner.contains(['{', '}', '$'])
        || matches!(
            inner,
            "PLUGIN_ROOT" | "PLUGIN_DATA" | "CLAUDE_PLUGIN_ROOT" | "CLAUDE_PLUGIN_DATA"
        )
    {
        return None;
    }
    Some(inner)
}

/// Resolve a stdio `cwd` to an absolute path inside the installed package or
/// its data directory (ADR-0161 Decision 10 / the Agent Plugins schema). Any
/// parent component or resolved escape is refused.
fn resolve_cwd(raw: &str, root: &Path, data: &Path) -> Result<String, PluginError> {
    let expanded = expand_builtins(raw, root, data);
    let path = if expanded == "." {
        root.to_path_buf()
    } else if let Some(relative) = expanded.strip_prefix("./") {
        root.join(relative)
    } else {
        PathBuf::from(expanded)
    };
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(PluginError::InvalidManifest(format!(
            "MCP `cwd` `{raw}` escapes the plugin package"
        )));
    }
    if !path.starts_with(root) && !path.starts_with(data) {
        return Err(PluginError::InvalidManifest(format!(
            "MCP `cwd` `{raw}` resolves outside the plugin package"
        )));
    }
    Ok(path.to_string_lossy().into_owned())
}

/// Undo the MCP side of a failed install: clear the secrets already written,
/// then remove the registry entries. Best-effort -- an orphaned keychain
/// entry keyed by a minted uuid id is inert (the settings delete path's
/// existing precedent).
fn rollback_mcp(
    live: &LiveProviderConfig,
    ids: &[McpServerId],
    written: &[(McpServerId, PluginMcpConfigFace, String)],
) {
    for (id, face, key) in written {
        let _ = match face {
            PluginMcpConfigFace::Env => live.clear_mcp_secret(id, key),
            PluginMcpConfigFace::Header => live.clear_mcp_header_secret(id, key),
            // Field placeholders never route to the keychain: a credential-
            // shaped variable there is refused before the install starts.
            PluginMcpConfigFace::Field => continue,
        };
    }
    if !ids.is_empty() {
        if let Err(e) = live.remove_mcp_servers(ids) {
            log::warn!(target: "plugins", "plugin MCP rollback failed: {e}");
        }
    }
}

/// Install a detected source as one plugin (pure-skills directory or either
/// manifest layout). The caller supplies the user-confirmed name (`None` /
/// blank falls back to the manifest `name`, then the source directory's file
/// name); the slug is normalized from it. The manifest `version` becomes the
/// record version. The record write is the commit point.
pub fn install_local_dir(
    plugins_root: &Path,
    source: &Path,
    name: Option<&str>,
    live: &LiveProviderConfig,
    env_reads: &[PluginMcpHostRead],
) -> Result<InstallReport, PluginError> {
    install_materialized(
        plugins_root,
        source,
        PluginSource::Local(source.to_string_lossy().into_owned()),
        None,
        name,
        live,
        env_reads,
    )
}

/// Install an already-materialized source (local directory or extracted
/// GitHub archive) under `origin`. Every source shares this one scan / copy /
/// record path; only the recorded origin and the fallback display name differ.
pub fn install_materialized(
    plugins_root: &Path,
    source: &Path,
    origin: PluginSource,
    fallback_name: Option<&str>,
    name: Option<&str>,
    live: &LiveProviderConfig,
    env_reads: &[PluginMcpHostRead],
) -> Result<InstallReport, PluginError> {
    let _install_guard = lock_install_record();
    let PreparedSource {
        detected,
        installable,
        skipped,
        content_digest,
        ..
    } = prepare_source(source)?;

    let fallback = fallback_display_name(source, &detected, fallback_name);
    let display_name = name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(&fallback)
        .to_string();
    let slug = normalize_slug(&display_name);
    validate_slug(&slug)?;
    let version = detected
        .version
        .clone()
        .unwrap_or_else(|| INITIAL_VERSION.to_string());

    // The record is authority: a corrupt record refuses the install rather
    // than overwriting records that could not be read.
    let mut installed = read_installed(plugins_root)?;
    if installed.plugins.iter().any(|p| p.slug == slug) {
        return Err(PluginError::SlugConflict(slug));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let plugin_dir = plugins_root.join(&id);
    let versions_dir = plugin_dir.join("versions");
    let final_dir = versions_dir.join(&version);
    let data_dir = plugin_dir.join("data");

    // Resolve the MCP declarations BEFORE the copy: a secret literal, an
    // unresolved embedded placeholder, or a missing selected environment
    // variable refuses with nothing written.
    let resolved_mcp = resolve_mcp_servers(
        &detected.mcp_servers,
        &display_name,
        &final_dir,
        &data_dir,
        env_reads,
        &BTreeMap::new(),
    )?;
    let mcp_ids: Vec<McpServerId> = resolved_mcp
        .iter()
        .map(|resolved| resolved.config.id.clone())
        .collect();
    // Only mint the data directory when the package actually references it.
    let uses_data = uses_plugin_data(&detected.mcp_servers);

    // Stage a sibling directory, then rename it into the version slot. The
    // rename is the only "switch"; a failure removes the staged copy.
    let staging = plugins_root.join(format!(".staging-{id}"));
    let staging_skills = staging.join("skills");
    if let Err(e) = fs::create_dir_all(&staging_skills) {
        let _ = fs::remove_dir_all(&staging);
        return Err(fs_failure("create plugin staging dir", &staging, e));
    }
    // A manifest layout's non-skill package content (a `bin/` server, a
    // `./work` directory, assets) is materialized too: `${PLUGIN_ROOT}` and a
    // relative `cwd` must resolve to real files (ADR-0161 Decision 3). The
    // skills / manifest / unsupported-component directories are excluded --
    // skills are materialized under their spec names below.
    if detected.format != SourceFormat::PureSkills {
        if let Err(e) = copy_package_content(source, &staging) {
            let _ = fs::remove_dir_all(&staging);
            return Err(PluginError::FileFailure(format!(
                "copy plugin package content failed: {e}"
            )));
        }
    }
    for skill in &installable {
        let target = staging_skills.join(&skill.name);
        if let Err(e) = copy_dir_rejecting_links(&skill.path, &target, 0) {
            let _ = fs::remove_dir_all(&staging);
            return Err(PluginError::FileFailure(format!(
                "copy skill `{}` failed: {e}",
                skill.name
            )));
        }
    }

    if let Err(e) = fs::create_dir_all(&versions_dir) {
        let _ = fs::remove_dir_all(&staging);
        return Err(fs_failure("create plugin versions dir", &versions_dir, e));
    }
    if uses_data {
        if let Err(e) = fs::create_dir_all(&data_dir) {
            let _ = fs::remove_dir_all(&staging);
            let _ = fs::remove_dir_all(&plugin_dir);
            return Err(fs_failure("create plugin data dir", &data_dir, e));
        }
    }
    if let Err(e) = fs::rename(&staging, &final_dir) {
        let _ = fs::remove_dir_all(&staging);
        let _ = fs::remove_dir_all(&plugin_dir);
        return Err(fs_failure(
            "move plugin staging into its version slot",
            &final_dir,
            e,
        ));
    }

    // Persist the MCP servers BEFORE the record (the commit point): a config
    // write failure leaves no plugin row. A later failure (keychain or
    // record) rolls the servers and any written secrets back.
    if !resolved_mcp.is_empty() {
        let configs: Vec<McpServerConfig> = resolved_mcp
            .iter()
            .map(|resolved| resolved.config.clone())
            .collect();
        if let Err(e) = live.upsert_mcp_servers(configs) {
            let _ = fs::remove_dir_all(&plugin_dir);
            return Err(PluginError::FileFailure(format!(
                "persist plugin MCP servers failed: {e}"
            )));
        }
    }
    let mut written_secrets: Vec<(McpServerId, PluginMcpConfigFace, String)> = Vec::new();
    for resolved in &resolved_mcp {
        for secret in &resolved.secrets {
            let result = match secret.face {
                PluginMcpConfigFace::Env => {
                    live.set_mcp_secret(&resolved.config.id, &secret.key, &secret.value)
                }
                PluginMcpConfigFace::Header => {
                    live.set_mcp_header_secret(&resolved.config.id, &secret.key, &secret.value)
                }
                // Unreachable by construction (`refuse_secret_placeholders`
                // refuses credential-shaped field variables); keep the arm
                // rather than a wildcard so a future face must decide.
                PluginMcpConfigFace::Field => continue,
            };
            if let Err(e) = result {
                rollback_mcp(live, &mcp_ids, &written_secrets);
                let _ = fs::remove_dir_all(&plugin_dir);
                return Err(PluginError::FileFailure(format!(
                    "write plugin MCP secret failed: {e}"
                )));
            }
            written_secrets.push((resolved.config.id.clone(), secret.face, secret.key.clone()));
        }
    }

    let record = PluginRecord {
        id,
        slug,
        display_name,
        source: origin,
        version: version.clone(),
        active_version: version,
        components: PluginComponents {
            skills: installable
                .iter()
                .map(|skill| PluginSkillComponent {
                    name: skill.name.clone(),
                    description: skill.description.clone(),
                    digest: skill.digest.clone(),
                })
                .collect(),
            mcp_servers: resolved_mcp
                .iter()
                .map(|resolved| PluginMcpComponent {
                    declared_name: resolved.declared_name.clone(),
                    server_id: resolved.config.id.clone(),
                    declaration: detected
                        .mcp_servers
                        .iter()
                        .find(|declaration| declaration.name == resolved.declared_name)
                        .cloned(),
                    resolved: Some(resolved.config.clone()),
                })
                .collect(),
        },
        enabled: true,
        content_digest,
        previous: None,
    };
    installed.plugins.push(record.clone());
    if let Err(e) = write_installed(plugins_root, &installed) {
        // The record did not land: neither the version directory nor the MCP
        // entries / secrets may survive.
        rollback_mcp(live, &mcp_ids, &written_secrets);
        let _ = fs::remove_dir_all(&plugin_dir);
        return Err(e);
    }

    Ok(InstallReport {
        plugin: record,
        skipped,
    })
}

/// The plugins root's skill contribution to the registry listing: one row per
/// recorded component, keyed on the qualified runtime id. Record-driven --
/// a directory that is not in the record never loads. A plugin whose version
/// directory is missing yields an ignored row, so the settings pane explains
/// the disappearance instead of silently dropping the plugin.
pub struct PluginSkillScan {
    pub skills: Vec<SkillEntry>,
    pub ignored: Vec<SkippedSkill>,
    /// The record-file-level failure (corrupt / unreadable record). When set,
    /// no plugin skills load; the plugin page renders the repair path.
    pub error: Option<String>,
}

/// Resolve a record's skills directory.
pub(crate) fn skills_dir(plugins_root: &Path, record: &PluginRecord) -> std::path::PathBuf {
    plugins_root
        .join(&record.id)
        .join("versions")
        .join(&record.active_version)
        .join("skills")
}

/// Scan the records into skill rows with qualified ids + the plugin badge
/// reference. The record is authority: only declared components load.
pub fn list_plugin_skills(plugins_root: &Path) -> PluginSkillScan {
    let installed = match read_installed(plugins_root) {
        Ok(file) => file,
        Err(e) => {
            log::warn!(target: "plugins", "plugin install record unusable: {e}");
            return PluginSkillScan {
                skills: Vec::new(),
                ignored: Vec::new(),
                error: Some(e.to_string()),
            };
        }
    };
    let mut skills = Vec::new();
    let mut ignored = Vec::new();
    for record in &installed.plugins {
        let dir = skills_dir(plugins_root, record);
        for component in &record.components.skills {
            let skill_dir = dir.join(&component.name);
            match registry::load_skill(&skill_dir) {
                Ok(mut entry) => {
                    entry.id = super::qualified_skill_id(&record.slug, &component.name);
                    entry.acquired = Acquired::Plugin;
                    entry.link_target = Some(skill_dir.to_string_lossy().into_owned());
                    entry.plugin = Some(SkillPluginRef {
                        id: record.id.clone(),
                        slug: record.slug.clone(),
                        display_name: record.display_name.clone(),
                        // The master switch as its own field (ADR-0161
                        // Decision 13): the row's `enabled` is the AND of
                        // both layers, so the settings row needs the plugin
                        // half to explain a locked-off switch.
                        enabled: record.enabled,
                    });
                    // The plugin-level master switch (ADR-0161 Decision 13):
                    // `apply_enablement` keeps this AND-ed with the
                    // machine-level disabled set.
                    entry.enabled = record.enabled;
                    entry.covers_builtin = false;
                    skills.push(entry);
                }
                Err(e) => {
                    log::warn!(
                        target: "plugins",
                        "plugin `{}` skill `{}` failed to load: {e}",
                        record.slug,
                        component.name
                    );
                    ignored.push(SkippedSkill {
                        dir: super::qualified_skill_id(&record.slug, &component.name),
                        reason: e.to_string(),
                    });
                }
            }
        }
    }
    skills.sort_by(|a, b| a.id.cmp(&b.id));
    ignored.sort_by(|a, b| a.dir.cmp(&b.dir));
    PluginSkillScan {
        skills,
        ignored,
        error: None,
    }
}

/// The listing's per-plugin load diagnosis: `None` when the record's active
/// version directory is readable.
pub fn plugin_load_error(plugins_root: &Path, record: &PluginRecord) -> Option<String> {
    let dir = skills_dir(plugins_root, record);
    match fs::read_dir(&dir) {
        Ok(_) => None,
        Err(e) => Some(format!(
            "skills directory `{}` is unreadable: {e}",
            dir.display()
        )),
    }
}

/// Whether any declaration references `${PLUGIN_DATA}` (including the Claude
/// alias) anywhere -- the only case that needs a minted data directory.
pub(crate) fn uses_plugin_data(declarations: &[PluginMcpServer]) -> bool {
    fn references(value: &str) -> bool {
        value.contains("${PLUGIN_DATA}") || value.contains("${CLAUDE_PLUGIN_DATA}")
    }
    declarations.iter().any(|declaration| {
        declaration.env.values().any(|value| references(value))
            || match &declaration.transport {
                McpTransport::Stdio { command, args, cwd } => {
                    references(command)
                        || args.iter().any(|arg| references(arg))
                        || cwd.as_deref().is_some_and(references)
                }
                McpTransport::Sse { url, headers } | McpTransport::Http { url, headers } => {
                    references(url) || headers.values().any(|value| references(value))
                }
            }
    })
}

/// Top-level package entries the plain copy skips: skills (materialized under
/// their spec names instead), the manifest / MCP files (install metadata),
/// and the component directories this build does not import.
const PACKAGE_COPY_EXCLUDED: &[&str] = &[
    "skills",
    "commands",
    "agents",
    "hooks",
    "plugin.json",
    "mcp.json",
];

/// Copy a manifest layout's non-skill package content into the version
/// directory, preserving relative paths so `${PLUGIN_ROOT}` / a relative
/// `cwd` resolve inside the materialized package. Hidden entries carry the
/// manifests (`.claude-plugin`, `.mcp.json`, `.claude`) and are skipped.
pub(crate) fn copy_package_content(source: &Path, staging: &Path) -> Result<(), String> {
    let entries =
        fs::read_dir(source).map_err(|e| format!("read `{}` failed: {e}", source.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("read an entry under `{}` failed: {e}", source.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || PACKAGE_COPY_EXCLUDED.contains(&name.as_ref()) {
            continue;
        }
        let src = entry.path();
        let meta = fs::symlink_metadata(&src)
            .map_err(|e| format!("stat `{}` failed: {e}", src.display()))?;
        if is_linked(&meta) {
            return Err(format!(
                "`{}` is a symlink / junction; plugin sources must be self-contained",
                src.display()
            ));
        }
        let dst = staging.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_rejecting_links(&src, &dst, 0)?;
        } else if meta.is_file() {
            fs::copy(&src, &dst).map_err(|e| format!("copy `{}` failed: {e}", src.display()))?;
        }
    }
    Ok(())
}

/// Recursively copy a skill directory into the staging tree, REFUSING any
/// symlink / junction (ADR-0161 Decision 3: every component file must resolve
/// inside the plugin root). Unlike the loose-import copy, which follows links
/// by design, a package source must be self-contained -- following a link
/// would pull content from outside the picked folder into app data.
pub(crate) fn copy_dir_rejecting_links(src: &Path, dst: &Path, depth: usize) -> Result<(), String> {
    if depth >= COPY_DEPTH_CAP {
        return Err(format!(
            "copy recursion depth cap ({COPY_DEPTH_CAP}) exceeded at `{}`",
            src.display()
        ));
    }
    fs::create_dir_all(dst).map_err(|e| format!("create `{}` failed: {e}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|e| format!("read `{}` failed: {e}", src.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("read an entry under `{}` failed: {e}", src.display()))?;
        let src_path = entry.path();
        let meta = fs::symlink_metadata(&src_path)
            .map_err(|e| format!("stat `{}` failed: {e}", src_path.display()))?;
        if is_linked(&meta) {
            return Err(format!(
                "`{}` is a symlink / junction; plugin sources must be self-contained",
                src_path.display()
            ));
        }
        let dst_path = dst.join(entry.file_name());
        if meta.is_dir() {
            copy_dir_rejecting_links(&src_path, &dst_path, depth + 1)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path)
                .map_err(|e| format!("copy `{}` failed: {e}", src_path.display()))?;
        }
    }
    Ok(())
}

fn fs_failure(op: &str, path: &Path, e: std::io::Error) -> PluginError {
    PluginError::FileFailure(format!("{op} failed for `{}`: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A live config backed by a temp app-config file and the in-memory
    /// keychain mock, so unit tests never touch the OS credential store.
    fn test_live(root: &Path) -> LiveProviderConfig {
        crate::provider::keychain::pin_mock_keyring();
        LiveProviderConfig::new(
            crate::provider::keychain::KeychainStore::new(),
            root.join("app-config.json"),
        )
    }

    /// The pre-#1757 install call shape: a fresh live target and no host-env
    /// opt-ins.
    fn install_local(
        plugins: &Path,
        source: &Path,
        name: Option<&str>,
    ) -> Result<InstallReport, PluginError> {
        let live = test_live(plugins);
        install_local_dir(plugins, source, name, &live, &[])
    }

    fn put_skill(root: &Path, dir: &str, name: &str, body: &str) -> std::path::PathBuf {
        let d = root.join(dir);
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Skill {name}.\n---\n{body}"),
        )
        .unwrap();
        d
    }

    #[test]
    fn install_materializes_skills_and_writes_the_record() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "sql-src", "sql-coach", "Coach SQL.\n");
        put_skill(source.path(), "pdf-src", "pdf-tools", "Work with PDFs.\n");
        let plugins = tempfile::tempdir().unwrap();

        let report =
            install_local(plugins.path(), source.path(), Some("Data Tools")).expect("install");
        assert_eq!(report.plugin.slug, "data-tools");
        assert_eq!(report.plugin.display_name, "Data Tools");
        assert_eq!(report.plugin.components.skills.len(), 2);
        assert!(report.skipped.is_empty());

        let version_dir = plugins
            .path()
            .join(&report.plugin.id)
            .join("versions")
            .join(INITIAL_VERSION)
            .join("skills");
        assert!(version_dir.join("sql-coach").join("SKILL.md").is_file());
        assert!(version_dir.join("pdf-tools").join("SKILL.md").is_file());
        assert!(
            !version_dir.join("sql-src").exists(),
            "children materialize under the frontmatter name"
        );

        let installed = read_installed(plugins.path()).unwrap();
        assert_eq!(installed.plugins.len(), 1);
        assert_eq!(installed.plugins[0].slug, "data-tools");
    }

    #[test]
    fn a_materialized_github_source_records_the_origin_and_repo_fallback_name() {
        use crate::plugins::model::PluginGithubSource;

        // The extraction directory is named `repo-<sha>`; the GitHub path
        // overrides the fallback with the repository name and records the
        // coordinates -- never the temporary path.
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "s", "sql-coach", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();
        let origin = PluginSource::Github(PluginGithubSource {
            owner: "octocat".into(),
            repo: "hello-world".into(),
            git_ref: None,
            subdir: None,
            commit: "7fd1a60b01f91b314f59955a4e4d4e80d8edf11d".into(),
        });

        let report = install_materialized(
            plugins.path(),
            source.path(),
            origin.clone(),
            Some("hello-world"),
            None,
            &test_live(plugins.path()),
            &[],
        )
        .expect("install");
        assert_eq!(report.plugin.slug, "hello-world");
        assert_eq!(report.plugin.source, origin);
    }

    #[test]
    fn invalid_child_is_skipped_and_reported() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "good", "good-skill", "Body.\n");
        put_skill(source.path(), "bad", "Bad Name", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();

        let report = install_local(plugins.path(), source.path(), Some("tools")).expect("install");
        assert_eq!(report.plugin.components.skills.len(), 1);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].dir, "bad");
    }

    #[test]
    fn duplicate_names_fail_the_whole_install() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "one", "same-name", "Body.\n");
        put_skill(source.path(), "two", "same-name", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();

        match install_local(plugins.path(), source.path(), Some("tools")) {
            Err(PluginError::DuplicateSkillNames(names)) => assert_eq!(names, "same-name"),
            other => panic!("expected duplicate refusal, got {other:?}"),
        }
        assert!(read_installed(plugins.path()).unwrap().plugins.is_empty());
    }

    #[test]
    fn slug_conflict_and_invalid_slug_are_refused() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "s", "s-skill", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();
        install_local(plugins.path(), source.path(), Some("tools")).expect("first install");

        assert!(matches!(
            install_local(plugins.path(), source.path(), Some("Tools")),
            Err(PluginError::SlugConflict(slug)) if slug == "tools"
        ));
        assert!(matches!(
            install_local(plugins.path(), source.path(), Some("技能")),
            Err(PluginError::InvalidSlug(_))
        ));
    }

    #[test]
    fn empty_source_is_refused() {
        let source = tempfile::tempdir().unwrap();
        let plugins = tempfile::tempdir().unwrap();
        assert!(matches!(
            install_local(plugins.path(), source.path(), Some("tools")),
            Err(PluginError::NoSkills(_))
        ));
    }

    #[test]
    fn a_corrupt_record_refuses_the_install_without_overwriting() {
        // The record is authority: a corrupt installed.json refuses the
        // install instead of being overwritten (the wipe a tolerance change
        // would silently cause).
        use crate::plugins::INSTALLED_FILE_NAME;
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "s", "s-skill", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();
        let corrupt = b"{ not valid plugin json";
        fs::write(plugins.path().join(INSTALLED_FILE_NAME), corrupt).unwrap();

        match install_local(plugins.path(), source.path(), Some("tools")) {
            Err(PluginError::RecordCorrupt(_)) => {}
            other => panic!("expected record refusal, got {other:?}"),
        }
        assert_eq!(
            fs::read(plugins.path().join(INSTALLED_FILE_NAME)).unwrap(),
            &corrupt[..],
            "the corrupt record is left byte-for-byte untouched"
        );
    }

    #[test]
    fn preview_lists_children_and_conflicts_without_writing() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "a", "alpha", "Body.\n");
        put_skill(source.path(), "b", "Bad Name", "Body.\n");
        let preview = preview_local_dir(source.path()).expect("preview");
        assert_eq!(preview.skills.len(), 2);
        assert!(preview
            .skills
            .iter()
            .any(|s| s.name.as_deref() == Some("alpha")));
        assert!(preview
            .skills
            .iter()
            .any(|s| s.skip_reason.is_some() && s.dir == "b"));
        assert!(preview.conflicts.is_empty());
    }

    /// Create a directory link for the escape tests: a unix symlink, or a
    /// Windows junction (no elevation needed). Returns false when the
    /// platform refused, so the test skips instead of flaking.
    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .map(|out| out.status.success())
                .unwrap_or(false)
        }
    }

    #[test]
    fn a_symlinked_child_is_skipped_not_followed() {
        // ADR-0161 Decision 3: the package must be self-contained -- a child
        // link is reported as skipped, never copied from outside the source.
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "good", "good-skill", "Body.\n");
        let target = tempfile::tempdir().unwrap();
        if !link_dir(target.path(), &source.path().join("linked")) {
            return;
        }
        let plugins = tempfile::tempdir().unwrap();

        let report = install_local(plugins.path(), source.path(), Some("tools")).expect("install");
        assert_eq!(report.plugin.components.skills.len(), 1);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].dir, "linked");
        assert!(report.skipped[0].reason.contains("symlink"));
    }

    #[test]
    fn a_nested_link_fails_the_whole_install_without_a_record() {
        let source = tempfile::tempdir().unwrap();
        let child = put_skill(source.path(), "s", "s-skill", "Body.\n");
        let target = tempfile::tempdir().unwrap();
        if !link_dir(target.path(), &child.join("references")) {
            return;
        }
        let plugins = tempfile::tempdir().unwrap();

        let result = install_local(plugins.path(), source.path(), Some("tools"));
        assert!(matches!(result, Err(PluginError::FileFailure(_))));
        assert!(read_installed(plugins.path()).unwrap().plugins.is_empty());
        assert!(
            fs::read_dir(plugins.path()).unwrap().count() == 0,
            "the staged tree is removed when the copy fails"
        );
    }

    #[test]
    fn plugin_skills_scan_keys_rows_on_the_qualified_id_and_badge() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "s", "sql-coach", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();
        let report =
            install_local(plugins.path(), source.path(), Some("data-tools")).expect("install");

        let scan = list_plugin_skills(plugins.path());
        assert!(scan.error.is_none());
        assert_eq!(scan.skills.len(), 1);
        let row = &scan.skills[0];
        assert_eq!(row.id, "data-tools:sql-coach");
        assert_eq!(row.name, "sql-coach");
        assert_eq!(row.acquired, Acquired::Plugin);
        assert!(row.enabled);
        let badge = row.plugin.as_ref().expect("badge ref");
        assert_eq!(badge.slug, "data-tools");
        assert_eq!(badge.id, report.plugin.id);
    }

    #[test]
    fn a_disabled_plugin_loads_its_skills_disabled() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "s", "sql-coach", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();
        install_local(plugins.path(), source.path(), Some("data-tools")).expect("install");
        let mut installed = read_installed(plugins.path()).unwrap();
        installed.plugins[0].enabled = false;
        write_installed(plugins.path(), &installed).unwrap();

        let scan = list_plugin_skills(plugins.path());
        assert!(!scan.skills[0].enabled);
        let badge = scan.skills[0].plugin.as_ref().expect("badge ref");
        assert!(
            !badge.enabled,
            "the badge carries the master switch so the row can explain the gate"
        );
    }

    fn put_manifest(source: &Path, rel: &str, body: &str) {
        let path = source.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
    }

    const CLAUDE_MANIFEST: &str = r#"{"name":"Data Tools","version":"1.2.3"}"#;
    const AGENT_MANIFEST: &str = r#"{"$schema":"https://agent-plugins.org/spec/1.0.0/plugin.schema.json","name":"Agent Bundle","version":"0.9.0"}"#;

    #[test]
    fn claude_plugin_source_materializes_skills_and_manifest_metadata() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();

        let preview = preview_local_dir(source.path()).expect("preview");
        assert_eq!(preview.suggested_name, "Data Tools");
        assert_eq!(preview.slug, "data-tools");
        assert_eq!(preview.skills.len(), 1);

        let report = install_local(plugins.path(), source.path(), None).expect("install");
        assert_eq!(report.plugin.slug, "data-tools");
        assert_eq!(report.plugin.display_name, "Data Tools");
        assert_eq!(report.plugin.version, "1.2.3");
        assert_eq!(report.plugin.active_version, "1.2.3");
        let skill_md = plugins
            .path()
            .join(&report.plugin.id)
            .join("versions")
            .join("1.2.3")
            .join("skills")
            .join("sql-coach")
            .join("SKILL.md");
        assert!(skill_md.is_file());
    }

    #[test]
    fn the_user_confirmed_name_wins_over_the_manifest_name() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();

        let report =
            install_local(plugins.path(), source.path(), Some("My Tools")).expect("install");
        assert_eq!(report.plugin.display_name, "My Tools");
        assert_eq!(report.plugin.slug, "my-tools");
    }

    #[test]
    fn claude_plugin_accepts_the_dot_claude_skills_location() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        put_skill(
            source.path(),
            ".claude/skills/s",
            "hidden-layout",
            "Body.\n",
        );
        let preview = preview_local_dir(source.path()).expect("preview");
        assert_eq!(preview.skills.len(), 1);
        assert_eq!(preview.skills[0].name.as_deref(), Some("hidden-layout"));
    }

    #[test]
    fn agent_plugins_source_uses_the_root_manifest_and_skills_dir() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), "plugin.json", AGENT_MANIFEST);
        put_skill(source.path(), "skills/a", "alpha", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();

        let preview = preview_local_dir(source.path()).expect("preview");
        assert_eq!(preview.suggested_name, "Agent Bundle");
        assert!(preview.unsupported.is_empty());

        let report = install_local(plugins.path(), source.path(), None).expect("install");
        assert_eq!(report.plugin.slug, "agent-bundle");
        assert_eq!(report.plugin.version, "0.9.0");
    }

    #[test]
    fn both_manifests_present_prefers_the_claude_layout() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        put_manifest(
            source.path(),
            "plugin.json",
            r#"{"$schema":"https://agent-plugins.org/spec/1.0.0/plugin.schema.json","name":"Agent One","version":"9.9.9"}"#,
        );
        put_skill(source.path(), "skills/s", "s-skill", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();

        assert_eq!(
            preview_local_dir(source.path()).unwrap().suggested_name,
            "Data Tools"
        );
        let report = install_local(plugins.path(), source.path(), None).expect("install");
        assert_eq!(report.plugin.version, "1.2.3");
    }

    #[test]
    fn claude_layout_reports_unsupported_components_in_the_preview() {
        use crate::plugins::model::{PluginUnsupportedComponent, PluginUnsupportedKind};

        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        put_skill(source.path(), "skills/s", "s-skill", "Body.\n");
        put_manifest(source.path(), "commands/review.md", "command");
        put_manifest(source.path(), ".claude/agents/helper.md", "agent");
        put_manifest(source.path(), "hooks/hooks.json", "{}");

        let preview = preview_local_dir(source.path()).expect("preview");
        assert_eq!(
            preview.unsupported,
            vec![
                PluginUnsupportedComponent {
                    kind: PluginUnsupportedKind::Agent,
                    name: "helper".into(),
                },
                PluginUnsupportedComponent {
                    kind: PluginUnsupportedKind::Command,
                    name: "review".into(),
                },
                PluginUnsupportedComponent {
                    kind: PluginUnsupportedKind::Hook,
                    name: "hooks.json".into(),
                },
            ]
        );
    }

    #[test]
    fn an_invalid_manifest_never_falls_back_to_a_skills_scan() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", "{ not json");
        // A pure-skills fallback WOULD install this child; the refusal proves
        // the recognized marker turns the malformed manifest into a hard error.
        put_skill(source.path(), "loose", "loose-skill", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();

        assert!(matches!(
            install_local(plugins.path(), source.path(), Some("tools")),
            Err(PluginError::InvalidManifest(_))
        ));
        assert!(read_installed(plugins.path()).unwrap().plugins.is_empty());
        assert_eq!(fs::read_dir(plugins.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_linked_skills_directory_is_refused_as_an_escape() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        let outside = tempfile::tempdir().unwrap();
        put_skill(outside.path(), "s", "outside-skill", "Body.\n");
        if !link_dir(outside.path(), &source.path().join("skills")) {
            return;
        }
        let plugins = tempfile::tempdir().unwrap();

        assert!(matches!(
            install_local(plugins.path(), source.path(), Some("tools")),
            Err(PluginError::InvalidManifest(_))
        ));
        assert!(read_installed(plugins.path()).unwrap().plugins.is_empty());
    }

    #[test]
    fn a_manifest_without_a_skills_directory_is_refused() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        let plugins = tempfile::tempdir().unwrap();

        match install_local(plugins.path(), source.path(), Some("tools")) {
            Err(PluginError::NoSkills(detail)) => {
                assert!(detail.contains("no skill directories"), "got: {detail}")
            }
            other => panic!("expected a no-skills refusal, got {other:?}"),
        }
    }

    #[test]
    fn both_claude_skills_locations_are_scanned() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        put_skill(source.path(), "skills/a", "alpha", "Body.\n");
        put_skill(source.path(), ".claude/skills/b", "beta", "Body.\n");
        let plugins = tempfile::tempdir().unwrap();

        let preview = preview_local_dir(source.path()).expect("preview");
        let names: Vec<&str> = preview
            .skills
            .iter()
            .filter_map(|s| s.name.as_deref())
            .collect();
        assert!(names.contains(&"alpha") && names.contains(&"beta"));

        let report = install_local(plugins.path(), source.path(), None).expect("install");
        assert_eq!(report.plugin.components.skills.len(), 2);
    }

    #[test]
    fn an_intermediate_linked_directory_never_escapes_the_package() {
        // `.claude` is the intermediate component directory here; its final
        // child (`skills`) is a real directory, so only a canonical
        // containment check can catch the escape.
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        let outside = tempfile::tempdir().unwrap();
        put_skill(outside.path(), "skills/s", "outside-skill", "Body.\n");
        if !link_dir(outside.path(), &source.path().join(".claude")) {
            return;
        }
        let plugins = tempfile::tempdir().unwrap();

        assert!(matches!(
            preview_local_dir(source.path()),
            Err(PluginError::InvalidManifest(_))
        ));
        assert!(matches!(
            install_local(plugins.path(), source.path(), Some("tools")),
            Err(PluginError::InvalidManifest(_))
        ));
        assert_eq!(fs::read_dir(plugins.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_linked_hooks_directory_is_refused() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        put_skill(source.path(), "skills/s", "s-skill", "Body.\n");
        let outside = tempfile::tempdir().unwrap();
        put_manifest(outside.path(), "hooks.json", "{}");
        if !link_dir(outside.path(), &source.path().join("hooks")) {
            return;
        }

        assert!(matches!(
            preview_local_dir(source.path()),
            Err(PluginError::InvalidManifest(_))
        ));
    }

    #[test]
    fn a_linked_child_in_a_manifest_layout_refuses_the_install() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        put_skill(source.path(), "skills/good", "good-skill", "Body.\n");
        let outside = tempfile::tempdir().unwrap();
        put_skill(outside.path(), "s", "outside-skill", "Body.\n");
        if !link_dir(outside.path(), &source.path().join("skills/linked")) {
            return;
        }
        let plugins = tempfile::tempdir().unwrap();

        assert!(matches!(
            install_local(plugins.path(), source.path(), Some("tools")),
            Err(PluginError::InvalidManifest(_))
        ));
        assert!(read_installed(plugins.path()).unwrap().plugins.is_empty());
        assert_eq!(fs::read_dir(plugins.path()).unwrap().count(), 0);
    }

    // --- MCP components (#1757) ------------------------------------------

    fn mcp_source(files: &[(&str, &str)]) -> tempfile::TempDir {
        let source = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            put_manifest(source.path(), rel, body);
        }
        source
    }

    fn install_with(
        plugins: &Path,
        source: &Path,
        live: &LiveProviderConfig,
        reads: &[PluginMcpHostRead],
    ) -> Result<InstallReport, PluginError> {
        install_local_dir(plugins, source, Some("Data Tools"), live, reads)
    }

    #[test]
    fn mcp_only_plugin_installs_and_records_ownership() {
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"github":{"type":"stdio","command":"npx","args":["-y","gh"]}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());

        let report =
            install_with(plugins.path(), source.path(), &live, &[]).expect("mcp-only install");
        assert!(report.plugin.components.skills.is_empty());
        assert_eq!(report.plugin.components.mcp_servers.len(), 1);
        let component = &report.plugin.components.mcp_servers[0];
        assert_eq!(component.declared_name, "github");

        let servers = live.mcp_servers();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].id, component.server_id);
        assert_eq!(servers[0].display_name, "Data Tools / github");
        match &servers[0].transport {
            McpTransport::Stdio { command, .. } => assert_eq!(command, "npx"),
            other => panic!("expected stdio, got {other:?}"),
        }
    }

    #[test]
    fn plugin_root_and_data_expand_and_cwd_is_honored() {
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"${PLUGIN_ROOT}/bin/srv","args":["--data=${PLUGIN_DATA}"],"cwd":"./work","env":{"CACHE":"${PLUGIN_DATA}/cache"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let report = install_with(plugins.path(), source.path(), &live, &[]).expect("install");

        let root = plugins
            .path()
            .join(&report.plugin.id)
            .join("versions")
            .join(&report.plugin.active_version);
        let data = plugins.path().join(&report.plugin.id).join("data");
        assert!(data.is_dir(), "the plugin data directory is minted");

        let server = &live.mcp_servers()[0];
        match &server.transport {
            McpTransport::Stdio { command, args, cwd } => {
                assert_eq!(Path::new(command), root.join("bin").join("srv"));
                assert!(args[0].starts_with(&format!("--data={}", data.display())));
                assert_eq!(
                    cwd.as_deref().map(Path::new),
                    Some(root.join("work").as_path())
                );
            }
            other => panic!("expected stdio, got {other:?}"),
        }
        assert_eq!(
            server.env.get("CACHE"),
            Some(&format!("{}/cache", data.display()))
        );
    }

    #[test]
    fn a_secret_literal_refuses_the_install_without_writes() {
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","env":{"GITHUB_TOKEN":"literal-secret"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());

        assert!(matches!(
            install_with(plugins.path(), source.path(), &live, &[]),
            Err(PluginError::SecretLiteral(_))
        ));
        assert!(read_installed(plugins.path()).unwrap().plugins.is_empty());
        assert!(live.mcp_servers().is_empty());
        assert_eq!(
            fs::read_dir(plugins.path()).unwrap().count(),
            0,
            "a refusal writes no plugin directory"
        );

        let header = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"http","url":"https://x.test/mcp","headers":{"Authorization":"Bearer literal"}}}"#,
            ),
        ]);
        assert!(matches!(
            preview_local_dir(header.path()),
            Err(PluginError::SecretLiteral(_))
        ));
    }

    #[test]
    fn an_unselected_placeholder_stays_unset_and_declares_the_secret_key() {
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","env":{"GITHUB_TOKEN":"${GITHUB_TOKEN}"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        install_with(plugins.path(), source.path(), &live, &[]).expect("install");

        let server = &live.mcp_servers()[0];
        assert!(
            server.env.is_empty(),
            "an unset placeholder is not persisted"
        );
        assert_eq!(server.keychain_env_keys, vec!["GITHUB_TOKEN"]);
    }

    #[test]
    fn an_opted_in_env_read_writes_the_secret_to_the_keychain() {
        const VAR: &str = "TTD_PLUGIN_TEST_TOKEN_1757";
        std::env::set_var(VAR, "s3cret");
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","env":{"GITHUB_TOKEN":"${TTD_PLUGIN_TEST_TOKEN_1757}"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let reads = vec![PluginMcpHostRead {
            server: "srv".into(),
            face: PluginMcpConfigFace::Env,
            key: "GITHUB_TOKEN".into(),
            var: VAR.into(),
        }];
        install_with(plugins.path(), source.path(), &live, &reads).expect("install");
        std::env::remove_var(VAR);

        let server = &live.mcp_servers()[0];
        assert!(server.env.is_empty(), "the secret never enters the config");
        assert_eq!(server.keychain_env_keys, vec!["GITHUB_TOKEN"]);
    }

    #[test]
    fn a_cwd_parent_dir_escape_is_refused_at_install() {
        // `./a/../../x` passes the parse-time grammar (the `./` prefix is
        // legal) and the built-in escape scan (no built-in reference): the
        // install-side parent-component check in `resolve_cwd` is the only
        // rejection point for this shape, so pin it end to end.
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","cwd":"./a/../../x"}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());

        let err = install_with(plugins.path(), source.path(), &live, &[])
            .expect_err("the escape must be refused");
        assert!(
            err.to_string().contains("escapes the plugin package"),
            "got: {err}"
        );
        assert!(live.mcp_servers().is_empty(), "nothing is persisted");
        // The refusal happens at resolve, before any copy: the plugins root
        // holds no materialized content.
        let entries: Vec<_> = fs::read_dir(plugins.path()).unwrap().collect();
        assert!(entries.is_empty(), "no staged content survives");
    }

    #[test]
    fn a_record_write_failure_rolls_back_the_mcp_install() {
        // A directory at the record's atomic-write temp path makes the
        // record write fail AFTER the registry entry and keychain value are
        // already persisted -- the late-failure rollback tier no other test
        // reaches. Everything the install wrote must be undone.
        use crate::plugins::INSTALLED_FILE_NAME;
        const VAR: &str = "TTD_PLUGIN_TEST_ROLLBACK_1757";
        std::env::set_var(VAR, "s3cret");
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","env":{"GITHUB_TOKEN":"${TTD_PLUGIN_TEST_ROLLBACK_1757}"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        // write_str_atomic creates `<record>.tmp` before renaming; a
        // directory there makes the create fail, so the record write fails
        // while the registry and keychain already hold the install's writes.
        fs::create_dir_all(plugins.path().join(format!("{INSTALLED_FILE_NAME}.tmp"))).unwrap();
        let reads = vec![PluginMcpHostRead {
            server: "srv".into(),
            face: PluginMcpConfigFace::Env,
            key: "GITHUB_TOKEN".into(),
            var: VAR.into(),
        }];

        let err = install_with(plugins.path(), source.path(), &live, &reads)
            .expect_err("the record write must fail");
        std::env::remove_var(VAR);
        assert!(
            err.to_string().contains("write plugin record failed"),
            "got: {err}"
        );

        // The rollback removed the registry entry and the materialized
        // directory; the plugins root holds only the live config fixture
        // and the blocking temp dir (no record was ever renamed into place).
        assert!(live.mcp_servers().is_empty());
        let mut entries: Vec<String> = fs::read_dir(plugins.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                "app-config.json".to_string(),
                format!("{INSTALLED_FILE_NAME}.tmp")
            ]
        );
    }

    #[test]
    fn an_opted_in_env_read_of_a_missing_variable_refuses_the_install() {
        const VAR: &str = "TTD_PLUGIN_TEST_MISSING_1757";
        std::env::remove_var(VAR);
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","env":{"TOKEN":"${TTD_PLUGIN_TEST_MISSING_1757}"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let reads = vec![PluginMcpHostRead {
            server: "srv".into(),
            face: PluginMcpConfigFace::Env,
            key: "TOKEN".into(),
            var: VAR.into(),
        }];
        assert!(matches!(
            install_with(plugins.path(), source.path(), &live, &reads),
            Err(PluginError::McpConfigRequired(_))
        ));
        assert!(live.mcp_servers().is_empty());
    }

    #[test]
    fn an_embedded_unselected_placeholder_refuses_the_install() {
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","env":{"MODE":"mode-${MODE}"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        assert!(matches!(
            install_with(plugins.path(), source.path(), &live, &[]),
            Err(PluginError::McpConfigRequired(_))
        ));
    }

    #[test]
    fn package_content_is_materialized_for_plugin_root_references() {
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"${PLUGIN_ROOT}/bin/srv","cwd":"./work"}}"#,
            ),
            ("bin/srv", "#!/bin/sh\n"),
            ("work/.keep", ""),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let report = install_with(plugins.path(), source.path(), &live, &[]).expect("install");

        let root = plugins
            .path()
            .join(&report.plugin.id)
            .join("versions")
            .join(&report.plugin.active_version);
        assert!(root.join("bin").join("srv").is_file());
        assert!(root.join("work").is_dir());
        assert!(
            !plugins.path().join(&report.plugin.id).join("data").exists(),
            "no PLUGIN_DATA reference -> no data directory"
        );
    }

    #[test]
    fn a_field_placeholder_is_read_only_when_opted_in() {
        const VAR: &str = "TTD_PLUGIN_TEST_ARG_1757";
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","args":["--port=${TTD_PLUGIN_TEST_ARG_1757}"]}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let read = PluginMcpHostRead {
            server: "srv".into(),
            face: PluginMcpConfigFace::Field,
            key: "args".into(),
            var: VAR.into(),
        };
        // Unselected: the install refuses (a command cannot omit its flag).
        assert!(matches!(
            install_with(plugins.path(), source.path(), &live, &[]),
            Err(PluginError::McpConfigRequired(_))
        ));
        assert!(live.mcp_servers().is_empty());

        std::env::set_var(VAR, "8080");
        install_with(plugins.path(), source.path(), &live, &[read]).expect("install");
        std::env::remove_var(VAR);
        let server = &live.mcp_servers()[0];
        match &server.transport {
            McpTransport::Stdio { args, .. } => assert_eq!(args, &vec!["--port=8080".to_string()]),
            other => panic!("expected stdio, got {other:?}"),
        }
    }

    #[test]
    fn config_request_rows_carry_the_declared_default() {
        // #1791: a `${VAR:-default}` row must show the default that silently
        // applies when unchecked -- the structured consent face carries it.
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","args":["--port=${PORT:-8080}","--token=${TOKEN}"]}}"#,
            ),
        ]);
        let detected = detect(source.path()).expect("detect");
        let requests = mcp_config_requests(&detected.mcp_servers[0]);
        let port = requests.iter().find(|r| r.var == "PORT").expect("PORT row");
        assert_eq!(port.default.as_deref(), Some("8080"));
        let token = requests
            .iter()
            .find(|r| r.var == "TOKEN")
            .expect("TOKEN row");
        assert_eq!(token.default, None);
    }

    #[test]
    fn a_config_request_payload_without_default_deserializes() {
        // #1791: pre-`default` IPC payloads stay compatible (serde default path).
        let request: PluginMcpConfigRequest = serde_json::from_str(
            r#"{"server":"srv","face":"env","key":"MODE","var":"MODE","secret":false}"#,
        )
        .expect("legacy payload");
        assert_eq!(request.default, None);
    }

    #[test]
    fn a_field_placeholder_default_is_used_when_unselected() {
        const VAR: &str = "TTD_PLUGIN_TEST_ARG_DEFAULT_1757";
        std::env::remove_var(VAR);
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","args":["--port=${TTD_PLUGIN_TEST_ARG_DEFAULT_1757:-8080}"]}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        // Unselected: the `:-` default fills the flag (firebase-style configs).
        install_with(plugins.path(), source.path(), &live, &[]).expect("install");
        match &live.mcp_servers()[0].transport {
            McpTransport::Stdio { args, .. } => {
                assert_eq!(args, &vec!["--port=8080".to_string()])
            }
            other => panic!("expected stdio, got {other:?}"),
        }
    }

    #[test]
    fn a_url_placeholder_default_is_used_when_unselected() {
        const VAR: &str = "TTD_PLUGIN_TEST_URL_DEFAULT_1757";
        std::env::remove_var(VAR);
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"http","url":"http://127.0.0.1:${TTD_PLUGIN_TEST_URL_DEFAULT_1757:-27182}/mcp"}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        install_with(plugins.path(), source.path(), &live, &[]).expect("install");
        match &live.mcp_servers()[0].transport {
            McpTransport::Http { url, .. } => {
                assert_eq!(url, "http://127.0.0.1:27182/mcp")
            }
            other => panic!("expected http, got {other:?}"),
        }
    }

    #[test]
    fn an_env_placeholder_default_is_persisted_as_a_plain_value() {
        const VAR: &str = "TTD_PLUGIN_TEST_ENV_DEFAULT_1757";
        std::env::remove_var(VAR);
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","env":{"MODE":"mode-${TTD_PLUGIN_TEST_ENV_DEFAULT_1757:-safe}"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        install_with(plugins.path(), source.path(), &live, &[]).expect("install");
        assert_eq!(live.mcp_servers()[0].env["MODE"], "mode-safe");
    }

    #[test]
    fn a_secret_placeholder_default_never_becomes_the_secret() {
        const VAR: &str = "TTD_PLUGIN_TEST_SECRET_DEFAULT_1757";
        std::env::remove_var(VAR);
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","env":{"GITHUB_TOKEN":"${TTD_PLUGIN_TEST_SECRET_DEFAULT_1757:-literal-default}"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        install_with(plugins.path(), source.path(), &live, &[]).expect("install");
        let server = &live.mcp_servers()[0];
        assert!(server.env.is_empty(), "the default never enters the config");
        assert_eq!(server.keychain_env_keys, vec!["GITHUB_TOKEN"]);
        // The default is not the credential: nothing is written to the keychain.
        assert_eq!(
            crate::mcp::secrets::get_mcp_secret(live.keychain(), &server.id, "GITHUB_TOKEN")
                .unwrap(),
            None
        );
    }

    #[test]
    fn an_opted_in_unset_field_placeholder_falls_back_to_the_default() {
        const VAR: &str = "TTD_PLUGIN_TEST_ARG_OPTIN_DEFAULT_1757";
        std::env::remove_var(VAR);
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","args":["--port=${TTD_PLUGIN_TEST_ARG_OPTIN_DEFAULT_1757:-8080}"]}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let read = PluginMcpHostRead {
            server: "srv".into(),
            face: PluginMcpConfigFace::Field,
            key: "args".into(),
            var: VAR.into(),
        };
        // Opted in but unset: the declared default applies.
        install_with(plugins.path(), source.path(), &live, &[read]).expect("install");
        match &live.mcp_servers()[0].transport {
            McpTransport::Stdio { args, .. } => {
                assert_eq!(args, &vec!["--port=8080".to_string()])
            }
            other => panic!("expected stdio, got {other:?}"),
        }

        // The host value outranks the default when the variable is set.
        std::env::set_var(VAR, "9999");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let read = PluginMcpHostRead {
            server: "srv".into(),
            face: PluginMcpConfigFace::Field,
            key: "args".into(),
            var: VAR.into(),
        };
        install_with(plugins.path(), source.path(), &live, &[read]).expect("install");
        std::env::remove_var(VAR);
        match &live.mcp_servers()[0].transport {
            McpTransport::Stdio { args, .. } => {
                assert_eq!(args, &vec!["--port=9999".to_string()])
            }
            other => panic!("expected stdio, got {other:?}"),
        }
    }

    #[test]
    fn an_opted_in_unset_env_placeholder_falls_back_to_the_default() {
        const VAR: &str = "TTD_PLUGIN_TEST_ENV_OPTIN_DEFAULT_1757";
        std::env::remove_var(VAR);
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","env":{"MODE":"mode-${TTD_PLUGIN_TEST_ENV_OPTIN_DEFAULT_1757:-safe}"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let read = PluginMcpHostRead {
            server: "srv".into(),
            face: PluginMcpConfigFace::Env,
            key: "MODE".into(),
            var: VAR.into(),
        };
        install_with(plugins.path(), source.path(), &live, &[read]).expect("install");
        assert_eq!(live.mcp_servers()[0].env["MODE"], "mode-safe");
    }

    #[test]
    fn a_credential_shaped_field_variable_refuses_the_install() {
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"srv":{"type":"stdio","command":"npx","args":["--token=${API_KEY}"]}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        assert!(matches!(
            install_with(plugins.path(), source.path(), &live, &[]),
            Err(PluginError::SecretLiteral(_))
        ));
    }

    #[test]
    fn a_remote_header_placeholder_becomes_a_keychain_key() {
        let source = mcp_source(&[
            (".claude-plugin/plugin.json", CLAUDE_MANIFEST),
            (
                ".mcp.json",
                r#"{"web":{"type":"http","url":"https://x.test/mcp","headers":{"Authorization":"Bearer ${WEB_TOKEN}","X-Trace":"on"}}}"#,
            ),
        ]);
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        install_with(plugins.path(), source.path(), &live, &[]).expect("install");

        let server = &live.mcp_servers()[0];
        match &server.transport {
            McpTransport::Http { headers, .. } => {
                assert_eq!(headers.get("X-Trace").map(String::as_str), Some("on"));
                assert!(
                    !headers.contains_key("Authorization"),
                    "the secret header never enters the config"
                );
            }
            other => panic!("expected http, got {other:?}"),
        }
        assert_eq!(server.keychain_header_keys, vec!["Authorization"]);
    }
}
