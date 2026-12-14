//! Explicit plugin update, diff preview, and rollback (ADR-0161 Decision 11,
//! issue #1759).
//!
//! The update check re-fetches the recorded source and digests what an install
//! would materialize. Version strings are compared for EQUALITY only (semver
//! never orders); the content digest is the real change detector -- a source
//! that declares no version keeps the record's current version (only a fresh
//! install lands at [`INITIAL_VERSION`]), so its content can only be told
//! apart by the digest. The apply command pins the previewed
//! digest so a source that moved between check and apply is surfaced as
//! `SourceChanged` instead of applied unseen.
//!
//! Rollback keeps one retained version. Both version directories stay on
//! disk; the record's `previous` snapshot carries that version's display
//! version, directory name, digest, and component list (including each MCP
//! server's resolved config), so a rollback can re-point the owned servers at
//! the previous directory without re-reading the source or the host
//! environment.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::mcp::config::{McpServerConfig, McpServerId, McpTransport};
use crate::provider::live_config::LiveProviderConfig;

use super::github::{fetch_to, GithubSpec};
use super::install::{
    hash_skill_dir, prepare_source, preview_mcp_server, resolve_mcp_servers, skills_dir,
    PreparedSource,
};
use super::model::{
    InstalledPlugins, PluginComponents, PluginDiff, PluginError, PluginGithubSource,
    PluginMcpComponent, PluginMcpConfigFace, PluginMcpHostRead, PluginMcpServer, PluginRecord,
    PluginSkillComponent, PluginSource, PluginUpdateCheck, PluginUpdateOutcome,
    PluginVersionSnapshot,
};
use super::secrets::{clear_secret, read_secret, write_secret};
use super::store::{lock_install_record, read_installed, write_installed};
use super::{list_plugins, PluginListing};

/// Digest characters kept in a same-version directory suffix.
const DIGEST_SUFFIX_CHARS: usize = 12;

/// One secret the update wrote, plus its pre-update value so a later failure
/// can restore it.
struct SecretWrite {
    id: McpServerId,
    face: PluginMcpConfigFace,
    key: String,
    previous: Option<String>,
}

/// One fetched candidate source. The temporary extraction directory (GitHub)
/// stays alive for the whole check / apply call and never lands in the record.
pub(crate) struct Candidate {
    pub(crate) prepared: PreparedSource,
    pub(crate) commit: Option<String>,
    _temp: Option<tempfile::TempDir>,
}

/// Fetch the record's source and evaluate it exactly as an install would.
pub(crate) fn load_candidate(record: &PluginRecord) -> Result<Candidate, PluginError> {
    match &record.source {
        PluginSource::Local(path) => Ok(Candidate {
            prepared: prepare_source(Path::new(path))?,
            commit: None,
            _temp: None,
        }),
        PluginSource::Github(source) => {
            let spec = GithubSpec {
                owner: source.owner.clone(),
                repo: source.repo.clone(),
                git_ref: source.git_ref.clone(),
                subdir: source.subdir.clone(),
            };
            let temp = tempfile::tempdir().map_err(|e| {
                PluginError::FileFailure(format!("cannot create a temporary directory: {e}"))
            })?;
            let (root, commit) = fetch_to(&spec, temp.path())?;
            let prepared = prepare_source(&root)?;
            Ok(Candidate {
                prepared,
                commit: Some(commit),
                _temp: Some(temp),
            })
        }
    }
}

/// Re-fetch one plugin's source and report whether it differs. Read-only: no
/// writes, and an unreachable source never disturbs the active version.
pub fn check_update(plugins_root: &Path, id: &str) -> Result<PluginUpdateCheck, PluginError> {
    let installed = read_installed(plugins_root)?;
    let record = installed
        .plugins
        .iter()
        .find(|plugin| plugin.id == id)
        .ok_or_else(|| PluginError::PluginNotFound(id.to_string()))?;
    let candidate = load_candidate(record)?;
    build_check(plugins_root, record, &candidate)
}

/// The version an update / repair / reinstall lands at: the source's
/// declared version, or -- when the source declares none -- the record's
/// current version (a dropped version field is not a downgrade; only a
/// fresh install lands at the INITIAL_VERSION placeholder, at the sole
/// fresh-install site in install.rs).
pub(crate) fn kept_version(detected: &Option<String>, current: &str) -> String {
    detected.clone().unwrap_or_else(|| current.to_string())
}

fn build_check(
    plugins_root: &Path,
    record: &PluginRecord,
    candidate: &Candidate,
) -> Result<PluginUpdateCheck, PluginError> {
    let prepared = &candidate.prepared;
    let new_version = kept_version(&prepared.detected.version, &record.version);
    let digest = prepared.content_digest.clone();
    let available = new_version != record.version || digest != record.content_digest;
    let diff = compute_diff(plugins_root, record, prepared);

    // Re-consent rows: added / changed servers. Their host-environment
    // decisions must be re-confirmed; unchanged servers keep the resolved
    // config already persisted (a description-only skill edit never reopens
    // consent). A removed server changes the surface but has no row.
    let old_mcp = old_mcp_by_name(record);
    let mut consent_servers = Vec::new();
    for declaration in &prepared.detected.mcp_servers {
        let changed = old_mcp
            .get(declaration.name.as_str())
            .map(|previous| *previous != Some(declaration))
            .unwrap_or(true);
        if changed {
            consent_servers.push(preview_mcp_server(declaration)?);
        }
    }
    let requires_consent =
        !diff.mcp_added.is_empty() || !diff.mcp_changed.is_empty() || !diff.mcp_removed.is_empty();

    Ok(PluginUpdateCheck {
        plugin_id: record.id.clone(),
        current_version: record.version.clone(),
        new_version,
        available,
        requires_consent,
        digest,
        diff,
        consent_servers,
    })
}

/// The record's MCP declarations keyed on their stable declared name.
fn old_mcp_by_name(record: &PluginRecord) -> BTreeMap<&str, Option<&PluginMcpServer>> {
    record
        .components
        .mcp_servers
        .iter()
        .map(|component| {
            (
                component.declared_name.as_str(),
                component.declaration.as_ref(),
            )
        })
        .collect()
}

/// The component-level diff, keyed on stable identities (skill `name`, MCP
/// `declared_name`). A legacy record's empty digest falls back to hashing the
/// installed skill directory; a legacy MCP component (no retained declaration)
/// counts as changed, which conservatively routes it through re-consent.
fn compute_diff(
    plugins_root: &Path,
    record: &PluginRecord,
    prepared: &PreparedSource,
) -> PluginDiff {
    let mut old_skills: BTreeMap<String, Option<String>> = BTreeMap::new();
    for component in &record.components.skills {
        let digest = if component.digest.is_empty() {
            hash_skill_dir(&skills_dir(plugins_root, record).join(&component.name)).ok()
        } else {
            Some(component.digest.clone())
        };
        old_skills.insert(component.name.clone(), digest);
    }
    let new_skills: BTreeMap<&str, &str> = prepared
        .installable
        .iter()
        .map(|skill| (skill.name.as_str(), skill.digest.as_str()))
        .collect();

    let mut skills_added = Vec::new();
    let mut skills_changed = Vec::new();
    for (name, digest) in &new_skills {
        match old_skills.get(*name) {
            None => skills_added.push((*name).to_string()),
            Some(previous) if previous.as_deref() != Some(*digest) => {
                skills_changed.push((*name).to_string())
            }
            Some(_) => {}
        }
    }
    let skills_removed: Vec<String> = old_skills
        .keys()
        .filter(|name| !new_skills.contains_key(name.as_str()))
        .cloned()
        .collect();

    let new_mcp: BTreeMap<&str, &PluginMcpServer> = prepared
        .detected
        .mcp_servers
        .iter()
        .map(|declaration| (declaration.name.as_str(), declaration))
        .collect();
    let old_mcp = old_mcp_by_name(record);

    let mut mcp_added = Vec::new();
    let mut mcp_changed = Vec::new();
    for (name, declaration) in &new_mcp {
        match old_mcp.get(name) {
            None => mcp_added.push((*name).to_string()),
            Some(previous) if *previous != Some(*declaration) => {
                mcp_changed.push((*name).to_string())
            }
            Some(_) => {}
        }
    }
    let mcp_removed: Vec<String> = old_mcp
        .keys()
        .filter(|name| !new_mcp.contains_key(*name))
        .map(|name| (*name).to_string())
        .collect();

    PluginDiff {
        skills_added,
        skills_removed,
        skills_changed,
        mcp_added,
        mcp_removed,
        mcp_changed,
    }
}

/// Apply the update previewed by `expected_digest`. The record write is the
/// commit point: before it lands, a failure restores the old MCP configs and
/// secrets and removes the staged version; the active version never moves.
pub fn update_plugin(
    plugins_root: &Path,
    id: &str,
    expected_digest: &str,
    consented: bool,
    env_reads: &[PluginMcpHostRead],
    live: &LiveProviderConfig,
) -> Result<PluginUpdateOutcome, PluginError> {
    // Read the source coordinates unlocked (a GitHub fetch must not hold the
    // record lock), then re-read the record under the lock and rebuild the
    // check against it.
    let initial = read_installed(plugins_root)?;
    let initial_record = initial
        .plugins
        .iter()
        .find(|plugin| plugin.id == id)
        .ok_or_else(|| PluginError::PluginNotFound(id.to_string()))?
        .clone();
    let candidate = load_candidate(&initial_record)?;

    let _guard = lock_install_record();
    let mut installed = read_installed(plugins_root)?;
    let index = installed
        .plugins
        .iter()
        .position(|plugin| plugin.id == id)
        .ok_or_else(|| PluginError::PluginNotFound(id.to_string()))?;
    let old = installed.plugins[index].clone();
    let check = build_check(plugins_root, &old, &candidate)?;
    if !check.available {
        return Ok(PluginUpdateOutcome::NoUpdate);
    }
    if expected_digest != check.digest {
        return Ok(PluginUpdateOutcome::SourceChanged { check });
    }
    if check.requires_consent && !consented {
        return Ok(PluginUpdateOutcome::ConsentRequired { check });
    }

    let source = refreshed_source(&old.source, candidate.commit.as_deref());
    let record = apply_candidate(
        plugins_root,
        &mut installed,
        index,
        &candidate.prepared,
        &check.new_version,
        &check.digest,
        source,
        PreviousVersion::KeepOldActive,
        env_reads,
        live,
    )?;
    Ok(PluginUpdateOutcome::Applied { plugin: record })
}

/// How the applied candidate fills the record's retained `previous` slot.
pub(crate) enum PreviousVersion {
    /// An update: retain the version being replaced, with its MCP configs
    /// backfilled from the pre-apply live config.
    KeepOldActive,
    /// A repair / reinstall: keep the record's existing `previous` untouched;
    /// the version being replaced may itself be the unreadable one.
    KeepExisting,
}

/// The source to record after applying a candidate: a GitHub source refreshes
/// its display-only commit; a local source is unchanged.
pub(crate) fn refreshed_source(old: &PluginSource, commit: Option<&str>) -> PluginSource {
    match old {
        PluginSource::Local(path) => PluginSource::Local(path.clone()),
        PluginSource::Github(github) => PluginSource::Github(PluginGithubSource {
            commit: commit
                .map(str::to_string)
                .unwrap_or_else(|| github.commit.clone()),
            ..github.clone()
        }),
    }
}

/// Materialize `prepared` into `old`'s plugin directory and commit the record
/// -- the shared core of update, repair, and reinstall. The record write is
/// the commit point: before it lands, a failure restores the old MCP configs
/// and secrets and removes the staged version; the active version never moves.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_candidate(
    plugins_root: &Path,
    installed: &mut InstalledPlugins,
    index: usize,
    prepared: &PreparedSource,
    new_version: &str,
    digest: &str,
    source: PluginSource,
    previous: PreviousVersion,
    env_reads: &[PluginMcpHostRead],
    live: &LiveProviderConfig,
) -> Result<PluginRecord, PluginError> {
    let old = installed.plugins[index].clone();
    let versions_dir = plugins_root.join(&old.id).join("versions");
    let new_dir = version_dir_name(&versions_dir, new_version, &old.active_version, digest);
    let final_dir = versions_dir.join(&new_dir);
    let data_dir = plugins_root.join(&old.id).join("data");

    let existing_ids: BTreeMap<String, McpServerId> = old
        .components
        .mcp_servers
        .iter()
        .map(|component| (component.declared_name.clone(), component.server_id.clone()))
        .collect();
    let old_root = plugins_root
        .join(&old.id)
        .join("versions")
        .join(&old.active_version);

    // Unchanged declarations keep the config the record already holds
    // (re-pointed at the new version directory); only added / changed ones
    // resolve again. An unchanged `${VAR}` therefore never forces a second
    // host-environment read or a re-consent.
    let old_by_name: BTreeMap<&str, &PluginMcpComponent> = old
        .components
        .mcp_servers
        .iter()
        .map(|component| (component.declared_name.as_str(), component))
        .collect();
    let mut reused_configs: BTreeMap<&str, McpServerConfig> = BTreeMap::new();
    let mut to_resolve = Vec::new();
    for declaration in &prepared.detected.mcp_servers {
        let unchanged = old_by_name
            .get(declaration.name.as_str())
            .filter(|component| component.declaration.as_ref() == Some(declaration));
        match unchanged.and_then(|component| component.resolved.clone()) {
            Some(config) => {
                reused_configs.insert(
                    declaration.name.as_str(),
                    repoint_version_dir(config, &old_root, &final_dir),
                );
            }
            None => to_resolve.push(declaration.clone()),
        }
    }
    let resolved_mcp = resolve_mcp_servers(
        &to_resolve,
        &old.display_name,
        &final_dir,
        &data_dir,
        env_reads,
        &existing_ids,
    )?;
    let resolved_by_name: BTreeMap<&str, &super::install::ResolvedMcp> = resolved_mcp
        .iter()
        .map(|resolved| (resolved.declared_name.as_str(), resolved))
        .collect();

    // Preserve each server's component-level on/off switch; a newly declared
    // server defaults to enabled.
    let old_configs: BTreeMap<String, McpServerConfig> = live
        .mcp_servers()
        .into_iter()
        .map(|config| (config.id.as_str().to_string(), config))
        .collect();
    let mut mcp_components = Vec::with_capacity(prepared.detected.mcp_servers.len());
    for declaration in &prepared.detected.mcp_servers {
        let mut config = match reused_configs.remove(declaration.name.as_str()) {
            Some(config) => config,
            None => resolved_by_name
                .get(declaration.name.as_str())
                .expect("every unresolved declaration carries a resolved config")
                .config
                .clone(),
        };
        if let Some(previous) = old_configs.get(config.id.as_str()) {
            config.enabled = previous.enabled;
        }
        mcp_components.push(PluginMcpComponent {
            declared_name: declaration.name.clone(),
            server_id: config.id.clone(),
            declaration: Some(declaration.clone()),
            resolved: Some(config),
        });
    }
    let effective_configs: Vec<McpServerConfig> = mcp_components
        .iter()
        .filter_map(|component| component.resolved.clone())
        .collect();
    let old_ids: BTreeSet<String> = old
        .components
        .mcp_servers
        .iter()
        .map(|component| component.server_id.as_str().to_string())
        .collect();
    let new_ids: BTreeSet<String> = effective_configs
        .iter()
        .map(|config| config.id.as_str().to_string())
        .collect();
    let removed_ids: Vec<McpServerId> = old_ids
        .difference(&new_ids)
        .map(|id| McpServerId(id.clone()))
        .collect();

    // Materialize the candidate through the one staging dance the install
    // runs ([`super::install::stage_plugin_version`]); the plugin dir
    // already houses the active version, so a failure cleans only the
    // staged copy.
    let staging = plugins_root.join(format!(".staging-{}-update", old.id));
    super::install::stage_plugin_version(
        prepared,
        &staging,
        &versions_dir,
        &final_dir,
        &data_dir,
        None,
    )?;

    // Persist the new MCP configs, then the newly opted-in secrets. Every
    // write here is undone if a later step fails.
    if !effective_configs.is_empty() {
        if let Err(e) = live.upsert_mcp_servers(effective_configs.clone()) {
            let _ = fs::remove_dir_all(&final_dir);
            return Err(PluginError::FileFailure(format!(
                "persist plugin MCP servers failed: {e}"
            )));
        }
    }
    let mut undo = UpdateUndo {
        old: &old,
        old_configs: &old_configs,
        old_ids: &old_ids,
        new_ids: &new_ids,
        written: Vec::new(),
        final_dir: &final_dir,
    };
    for resolved in &resolved_mcp {
        for secret in &resolved.secrets {
            let id = &resolved.config.id;
            let previous = match read_secret(live, id, secret.face, &secret.key) {
                Ok(previous) => previous,
                Err(e) => {
                    undo.run(live);
                    return Err(PluginError::FileFailure(format!(
                        "read plugin MCP secret failed: {e}"
                    )));
                }
            };
            if let Err(e) = write_secret(live, id, secret.face, &secret.key, &secret.value) {
                undo.run(live);
                return Err(PluginError::FileFailure(format!(
                    "write plugin MCP secret failed: {e}"
                )));
            }
            undo.written.push(SecretWrite {
                id: id.clone(),
                face: secret.face,
                key: secret.key.clone(),
                previous,
            });
        }
    }

    // Remove the dropped servers before the record lands: the removal is part
    // of what the user consented to, so its failure must abort (and undo) the
    // update rather than leave a live server the record no longer lists.
    if !removed_ids.is_empty() {
        if let Err(e) = live.remove_mcp_servers(&removed_ids) {
            undo.run(live);
            return Err(PluginError::FileFailure(format!(
                "remove dropped plugin MCP servers failed: {e}"
            )));
        }
    }

    let new_components = PluginComponents {
        skills: prepared
            .installable
            .iter()
            .map(|skill| PluginSkillComponent {
                name: skill.name.clone(),
                description: skill.description.clone(),
                digest: skill.digest.clone(),
            })
            .collect(),
        mcp_servers: mcp_components,
    };
    let previous = match previous {
        PreviousVersion::KeepOldActive => {
            // A legacy component (written before the resolved field existed)
            // carries no config; the pre-apply live config is exactly that
            // version directory's authoritative config, so backfill it -- a
            // rollback that silently dropped its servers would leave them
            // running the new version.
            let retained_components = PluginComponents {
                skills: old.components.skills.clone(),
                mcp_servers: old
                    .components
                    .mcp_servers
                    .iter()
                    .cloned()
                    .map(|mut component| {
                        if component.resolved.is_none() {
                            component.resolved =
                                old_configs.get(component.server_id.as_str()).cloned();
                        }
                        component
                    })
                    .collect(),
            };
            Some(PluginVersionSnapshot {
                version: old.version.clone(),
                dir: old.active_version.clone(),
                content_digest: old.content_digest.clone(),
                components: retained_components,
            })
        }
        PreviousVersion::KeepExisting => old.previous.clone(),
    };
    // Post-commit cleanup is best-effort: the record already points at the
    // new version, so a stale directory is inert. Keep the retained previous
    // version (a repair may keep an older one than the replaced active dir).
    let mut keep: Vec<String> = vec![new_dir.clone(), old.active_version.clone()];
    if let Some(previous) = &previous {
        keep.push(previous.dir.clone());
    }
    let record = PluginRecord {
        id: old.id.clone(),
        slug: old.slug.clone(),
        display_name: old.display_name.clone(),
        source,
        version: new_version.to_string(),
        active_version: new_dir.clone(),
        components: new_components,
        enabled: old.enabled,
        content_digest: digest.to_string(),
        previous,
    };
    installed.plugins[index] = record.clone();
    if let Err(e) = write_installed(plugins_root, installed) {
        undo.run(live);
        return Err(e);
    }

    let keep_refs: Vec<&str> = keep.iter().map(String::as_str).collect();
    prune_versions(&versions_dir, &keep_refs);
    Ok(record)
}

/// The version directory name for an update. A same-version candidate (the
/// pure-skills case) cannot reuse the active directory, so it gets a digest
/// suffix; the display `version` stays unchanged.
fn version_dir_name(versions: &Path, version: &str, old_active: &str, digest: &str) -> String {
    if version != old_active && !versions.join(version).exists() {
        return version.to_string();
    }
    let short: String = digest.chars().take(DIGEST_SUFFIX_CHARS).collect();
    let candidate = format!("{version}+{short}");
    if versions.join(&candidate).exists() {
        format!("{version}+{digest}")
    } else {
        candidate
    }
}

/// Re-point a retained server config at the new version directory. Only the
/// built-in placeholders embed that path; every other value round-trips
/// unchanged.
fn repoint_version_dir(
    mut config: McpServerConfig,
    old_root: &Path,
    new_root: &Path,
) -> McpServerConfig {
    let old = old_root.to_string_lossy().into_owned();
    let new = new_root.to_string_lossy().into_owned();
    if old.is_empty() || old == new {
        return config;
    }
    let repoint = |value: &str| value.replace(&old, &new);
    config.transport = match config.transport {
        McpTransport::Stdio { command, args, cwd } => McpTransport::Stdio {
            command: repoint(&command),
            args: args.iter().map(|arg| repoint(arg)).collect(),
            cwd: cwd.map(|cwd| repoint(&cwd)),
        },
        McpTransport::Sse { url, headers } => McpTransport::Sse {
            url: repoint(&url),
            headers: headers
                .into_iter()
                .map(|(key, value)| (key, repoint(&value)))
                .collect(),
        },
        McpTransport::Http { url, headers } => McpTransport::Http {
            url: repoint(&url),
            headers: headers
                .into_iter()
                .map(|(key, value)| (key, repoint(&value)))
                .collect(),
        },
    };
    config.env = config
        .env
        .into_iter()
        .map(|(key, value)| (key, repoint(&value)))
        .collect();
    config
}

/// Best-effort undo of a config swap that must not stand: restore a batch
/// of pre-swap configs and drop the ids the failed operation re-added
/// (`restore` and `readded` are the caller's own derivation -- only the
/// source of the batches and the log tag differ between the three undo
/// sites). Failures only warn; the operation's own error is the
/// operator-facing one.
fn undo_config_swap(
    live: &LiveProviderConfig,
    restore: &[McpServerConfig],
    readded: &[McpServerId],
    log_tag: &str,
) {
    if !restore.is_empty() {
        if let Err(e) = live.upsert_mcp_servers(restore.to_vec()) {
            log::warn!(target: "plugins", "{log_tag}: restoring MCP configs failed: {e}");
        }
    }
    if !readded.is_empty() {
        if let Err(e) = live.remove_mcp_servers(readded) {
            log::warn!(
                target: "plugins",
                "{log_tag}: removing re-added MCP servers failed: {e}"
            );
        }
    }
}

/// Everything a post-staging failure in `apply_candidate` must restore,
/// collected once: the pre-update record and configs (the restore targets),
/// the old and new id sets (the re-add derivation), the ledger of secrets
/// the apply already wrote, and the staged version dir to drop. A failure
/// path `run`s the undo and surfaces its own error -- restore failures only
/// warn (the operation's error is the operator-facing one).
struct UpdateUndo<'a> {
    old: &'a PluginRecord,
    old_configs: &'a BTreeMap<String, McpServerConfig>,
    old_ids: &'a BTreeSet<String>,
    new_ids: &'a BTreeSet<String>,
    written: Vec<SecretWrite>,
    final_dir: &'a Path,
}

impl UpdateUndo<'_> {
    /// Undo every write the update made before its record landed: restore
    /// the overwritten secrets, re-upsert the pre-update configs, remove
    /// the servers the update newly added, and drop the staged version.
    fn run(&self, live: &LiveProviderConfig) {
        for write in &self.written {
            let result = match &write.previous {
                Some(value) => write_secret(live, &write.id, write.face, &write.key, value),
                None => clear_secret(live, &write.id, write.face, &write.key),
            };
            if let Err(e) = result {
                log::warn!(
                    target: "plugins",
                    "plugin update rollback: restoring a keychain entry failed: {e}"
                );
            }
        }
        let restored: Vec<McpServerConfig> = self
            .old
            .components
            .mcp_servers
            .iter()
            .filter_map(|component| self.old_configs.get(component.server_id.as_str()).cloned())
            .collect();
        let readded: Vec<McpServerId> = self
            .new_ids
            .difference(self.old_ids)
            .map(|id| McpServerId(id.clone()))
            .collect();
        undo_config_swap(live, &restored, &readded, "plugin update rollback");
        let _ = fs::remove_dir_all(self.final_dir);
    }
}

/// Drop version directories other than the active version and the retained
/// previous one (ADR-0161 Decision 11 keeps exactly one previous version).
fn prune_versions(versions: &Path, keep: &[&str]) {
    let Ok(entries) = fs::read_dir(versions) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if keep.contains(&name.as_str()) || !entry.path().is_dir() {
            continue;
        }
        if let Err(e) = fs::remove_dir_all(entry.path()) {
            log::warn!(target: "plugins", "pruning version `{name}` failed: {e}");
        }
    }
}

/// Switch the active version back to the retained previous version, restoring
/// that version's MCP configs (with the user's current component switches
/// preserved). The `previous` slot then holds the version rolled away from,
/// so the same command can roll forward again.
pub fn rollback_plugin(
    plugins_root: &Path,
    id: &str,
    live: &LiveProviderConfig,
) -> Result<PluginListing, PluginError> {
    let _guard = lock_install_record();
    let mut installed = read_installed(plugins_root)?;
    let index = installed
        .plugins
        .iter()
        .position(|plugin| plugin.id == id)
        .ok_or_else(|| PluginError::PluginNotFound(id.to_string()))?;
    let mut record = installed.plugins[index].clone();
    let previous = record.previous.clone().ok_or_else(|| {
        PluginError::RollbackUnavailable("no retained previous version".to_string())
    })?;
    let previous_dir = plugins_root
        .join(&record.id)
        .join("versions")
        .join(&previous.dir);
    if !previous_dir.is_dir() {
        return Err(PluginError::RollbackUnavailable(format!(
            "the retained version directory `{}` is missing",
            previous.dir
        )));
    }

    let current_configs: BTreeMap<String, McpServerConfig> = live
        .mcp_servers()
        .into_iter()
        .map(|config| (config.id.as_str().to_string(), config))
        .collect();
    let current_ids: BTreeSet<String> = record
        .components
        .mcp_servers
        .iter()
        .map(|component| component.server_id.as_str().to_string())
        .collect();
    let target_ids: BTreeSet<String> = previous
        .components
        .mcp_servers
        .iter()
        .map(|component| component.server_id.as_str().to_string())
        .collect();
    let target_configs: Vec<McpServerConfig> = previous
        .components
        .mcp_servers
        .iter()
        .filter_map(|component| {
            let mut config = component.resolved.clone()?;
            if let Some(current) = current_configs.get(config.id.as_str()) {
                config.enabled = current.enabled;
            }
            Some(config)
        })
        .collect();
    let remove_ids: Vec<McpServerId> = current_ids
        .difference(&target_ids)
        .map(|id| McpServerId(id.clone()))
        .collect();

    if !target_configs.is_empty() {
        live.upsert_mcp_servers(target_configs).map_err(|e| {
            PluginError::FileFailure(format!("restore retained MCP servers failed: {e}"))
        })?;
    }
    if !remove_ids.is_empty() {
        if let Err(e) = live.remove_mcp_servers(&remove_ids) {
            // A partial rollback must not write the record: put the
            // pre-rollback configs back and drop any server the rollback
            // re-added.
            let restore: Vec<McpServerConfig> = current_configs.values().cloned().collect();
            let readded: Vec<McpServerId> = target_ids
                .difference(&current_ids)
                .map(|id| McpServerId(id.clone()))
                .collect();
            undo_config_swap(live, &restore, &readded, "plugin rollback undo");
            return Err(PluginError::FileFailure(format!(
                "removing newer MCP servers failed: {e}"
            )));
        }
    }

    let before = record.clone();
    record.previous = Some(PluginVersionSnapshot {
        version: before.version.clone(),
        dir: before.active_version.clone(),
        content_digest: before.content_digest.clone(),
        components: before.components.clone(),
    });
    record.version = previous.version;
    record.active_version = previous.dir;
    record.content_digest = previous.content_digest;
    record.components = previous.components;
    installed.plugins[index] = record;
    if let Err(e) = write_installed(plugins_root, &installed) {
        // The record did not land: put the pre-rollback MCP configs back and
        // drop any server the rollback re-added.
        let restore: Vec<McpServerConfig> = before
            .components
            .mcp_servers
            .iter()
            .filter_map(|component| component.resolved.clone())
            .collect();
        let readded: Vec<McpServerId> = target_ids
            .difference(&current_ids)
            .map(|id| McpServerId(id.clone()))
            .collect();
        undo_config_swap(live, &restore, &readded, "plugin rollback undo");
        return Err(e);
    }

    Ok(list_plugins(plugins_root, live))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::McpTransport;
    use crate::plugins::install::install_local_dir;
    use crate::plugins::model::INITIAL_VERSION;
    use crate::plugins::read_installed;

    fn test_live(root: &Path) -> LiveProviderConfig {
        crate::provider::keychain::pin_mock_keyring();
        LiveProviderConfig::new(
            crate::provider::keychain::KeychainStore::new(),
            root.join("app-config.json"),
        )
    }

    fn put_file(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn put_skill(root: &Path, dir: &str, name: &str, body: &str) {
        put_file(
            root,
            &format!("{dir}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: Skill {name}.\n---\n{body}"),
        );
    }

    const CLAUDE_MANIFEST_V1: &str = r#"{"name":"Data Tools","version":"1.0.0"}"#;
    const CLAUDE_MANIFEST_V2: &str = r#"{"name":"Data Tools","version":"1.1.0"}"#;
    const MCP_V1: &str = r#"{"srv":{"type":"stdio","command":"${PLUGIN_ROOT}/bin/srv"}}"#;

    fn install(source: &Path, plugins: &Path, live: &LiveProviderConfig) -> PluginRecord {
        install_local_dir(plugins, source, Some("Data Tools"), live, &[])
            .expect("install")
            .plugin
    }

    fn only_record(plugins: &Path) -> PluginRecord {
        read_installed(plugins)
            .expect("record")
            .plugins
            .into_iter()
            .next()
            .expect("one plugin")
    }

    fn stdio_command(live: &LiveProviderConfig) -> String {
        match &live.mcp_servers()[0].transport {
            McpTransport::Stdio { command, .. } => command.clone(),
            other => panic!("expected a stdio server, got {other:?}"),
        }
    }

    #[test]
    fn same_content_is_up_to_date_and_an_edit_is_available() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(!check.available, "an unmodified source is up to date");
        assert_eq!(check.digest, record.content_digest);

        put_skill(
            source.path(),
            "skills/sql",
            "sql-coach",
            "Coach SQL better.\n",
        );
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);
        assert_eq!(check.diff.skills_changed, ["sql-coach"]);
        assert!(
            !check.requires_consent,
            "a text-only skill change keeps consent"
        );
    }

    #[test]
    fn a_dropped_manifest_version_keeps_the_recorded_version() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        assert_eq!(record.version, "1.0.0");

        // The upstream drops its version field. That is not a downgrade to
        // the placeholder: the version stays put and the digest decides.
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Data Tools"}"#,
        );
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert_eq!(check.new_version, "1.0.0");
        assert!(
            !check.available,
            "the digest decides, not a phantom version"
        );
    }

    #[test]
    fn a_same_version_content_change_gets_a_distinct_version_directory() {
        // Pure-skills sources carry no version metadata, so the digest is the
        // only change detector and the version directory must be renamed.
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "sql-src", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        put_skill(source.path(), "sql-src", "sql-coach", "Coach SQL v2.\n");
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);
        let outcome = update_plugin(plugins.path(), &record.id, &check.digest, false, &[], &live)
            .expect("apply");
        let PluginUpdateOutcome::Applied { plugin } = outcome else {
            panic!("expected an applied update");
        };
        assert_eq!(
            plugin.version, INITIAL_VERSION,
            "the display version is unchanged"
        );
        assert!(plugin
            .active_version
            .starts_with(&format!("{INITIAL_VERSION}+")));
        assert_eq!(plugin.previous.as_ref().unwrap().dir, INITIAL_VERSION);
    }

    #[test]
    fn a_stale_previewed_digest_refuses_the_moved_source() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        // Preview at the first edit, then move the source again before apply.
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL v2.\n");
        let previewed = check_update(plugins.path(), &record.id).unwrap();
        assert!(previewed.available);
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL v3.\n");

        let outcome = update_plugin(
            plugins.path(),
            &record.id,
            &previewed.digest,
            false,
            &[],
            &live,
        )
        .expect("apply with a stale digest");
        let PluginUpdateOutcome::SourceChanged { check } = outcome else {
            panic!("expected a source-changed refusal");
        };
        assert_ne!(check.digest, previewed.digest);
        assert_eq!(
            only_record(plugins.path()).active_version,
            "1.0.0",
            "the active version must not move on a stale pin"
        );

        // An empty expected digest is a stale pin too, never a bypass.
        let outcome = update_plugin(plugins.path(), &record.id, "", false, &[], &live)
            .expect("apply with an empty digest");
        assert!(matches!(outcome, PluginUpdateOutcome::SourceChanged { .. }));
    }

    #[test]
    fn a_changed_same_name_server_requires_consent_and_re_resolves() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_file(source.path(), ".mcp.json", MCP_V1);
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        let server_id = record.components.mcp_servers[0].server_id.clone();

        // Same declared name, different command: the surface changed under a
        // stable key, so consent reopens and the apply re-resolves.
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"${PLUGIN_ROOT}/bin/srv2"}}"#,
        );
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);
        assert!(check.requires_consent, "a changed server reopens consent");
        assert_eq!(check.diff.mcp_changed, ["srv"]);
        assert_eq!(check.consent_servers.len(), 1);

        let outcome = update_plugin(plugins.path(), &record.id, &check.digest, false, &[], &live)
            .expect("apply without consent");
        assert!(matches!(
            outcome,
            PluginUpdateOutcome::ConsentRequired { .. }
        ));

        let outcome = update_plugin(plugins.path(), &record.id, &check.digest, true, &[], &live)
            .expect("apply with consent");
        let PluginUpdateOutcome::Applied { plugin } = outcome else {
            panic!("expected an applied update");
        };
        assert_eq!(
            plugin.components.mcp_servers[0].server_id, server_id,
            "a same-name server keeps its stable id across the re-resolve"
        );
        assert!(
            stdio_command(&live).contains("srv2"),
            "the changed command is re-resolved"
        );
    }

    #[test]
    fn a_legacy_snapshot_without_resolved_configs_is_healed_on_update() {
        // A pre-#1759 record carries no retained declaration or resolved
        // config; the snapshot the update writes must backfill resolved from
        // the live pre-apply configs so a rollback re-points the server
        // honestly instead of silently leaving it on the new directory.
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_file(source.path(), ".mcp.json", MCP_V1);
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        // Degrade the record to the pre-#1759 shape (no retained MCP state).
        let mut installed = read_installed(plugins.path()).unwrap();
        for component in &mut installed.plugins[0].components.mcp_servers {
            component.declaration = None;
            component.resolved = None;
        }
        crate::plugins::write_installed(plugins.path(), &installed).unwrap();

        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V2,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL v2.\n");
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);
        let outcome = update_plugin(plugins.path(), &record.id, &check.digest, true, &[], &live)
            .expect("apply");
        let PluginUpdateOutcome::Applied { plugin } = outcome else {
            panic!("expected an applied update");
        };
        let snapshot = plugin.previous.as_ref().unwrap();
        assert!(
            snapshot.components.mcp_servers[0].resolved.is_some(),
            "the snapshot backfills the retained config for a legacy record"
        );

        let listing = rollback_plugin(plugins.path(), &record.id, &live).expect("rollback");
        let restored = &listing.plugins[0].plugin;
        assert_eq!(restored.active_version, "1.0.0");
        assert!(
            stdio_command(&live).contains("1.0.0"),
            "rollback re-points the server at the previous directory"
        );
    }

    #[test]
    fn a_failed_data_dir_creation_aborts_the_update_cleanly() {
        // The install posture: a new version referencing `${PLUGIN_DATA}`
        // must not land pointing at a directory that could not be created.
        // The failure aborts before any write -- staging gone, record
        // untouched, no version-slot residue.
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"srv","env":{"DATA_DIR":"${PLUGIN_DATA}"}}}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V2,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL v2.\n");
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);

        // Occupy the data dir path with a regular file so the update's
        // `create_dir_all` fails.
        let data_dir = plugins.path().join(&record.id).join("data");
        fs::remove_dir_all(&data_dir).unwrap();
        fs::write(&data_dir, "blocked").unwrap();

        let err = update_plugin(plugins.path(), &record.id, &check.digest, true, &[], &live)
            .expect_err("data dir creation fails");
        assert!(
            err.to_string().contains("create plugin data dir"),
            "got: {err}"
        );
        assert_eq!(
            only_record(plugins.path()).version,
            "1.0.0",
            "the record is untouched"
        );
        let staging: Vec<String> = fs::read_dir(plugins.path())
            .unwrap()
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().into_string().ok()?;
                name.starts_with(".staging-").then_some(name)
            })
            .collect();
        assert!(staging.is_empty(), "no staging residue: {staging:?}");
        let versions: Vec<String> = fs::read_dir(plugins.path().join(&record.id).join("versions"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(versions, ["1.0.0"], "no new version slot landed");
    }

    #[test]
    fn an_update_reroutes_a_changed_declaration_s_secret_through_the_dispatch() {
        // An unchanged declaration keeps its recorded config (no second host
        // read); a changed one re-resolves, and its opted-in secret walks the
        // update-side dispatch: the previous value is read back first, then
        // the new one replaces it in the keychain.
        const VAR: &str = "TTD_PLUGIN_TEST_TOKEN_1808";
        std::env::set_var(VAR, "first");
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"srv","env":{"GITHUB_TOKEN":"${TTD_PLUGIN_TEST_TOKEN_1808}"}}}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let reads = vec![PluginMcpHostRead {
            server: "srv".into(),
            face: PluginMcpConfigFace::Env,
            key: "GITHUB_TOKEN".into(),
            var: VAR.into(),
        }];
        let record = install_local_dir(
            plugins.path(),
            source.path(),
            Some("Data Tools"),
            &live,
            &reads,
        )
        .expect("install")
        .plugin;
        let server = &live.mcp_servers()[0];
        assert_eq!(server.keychain_env_keys, vec!["GITHUB_TOKEN"]);

        // The added static env key changes the declaration, forcing the
        // re-resolve the secret dispatch rides on: the update reads the
        // previous value (the mock keyring reports none -- keyring's mock
        // persists only inside one entry, and the store mints an entry per
        // call), then writes the new one.
        std::env::set_var(VAR, "second");
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V2,
        );
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"srv","env":{"GITHUB_TOKEN":"${TTD_PLUGIN_TEST_TOKEN_1808}","EXTRA":"static"}}}"#,
        );
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);
        let outcome = update_plugin(
            plugins.path(),
            &record.id,
            &check.digest,
            true,
            &reads,
            &live,
        )
        .unwrap();
        std::env::remove_var(VAR);
        assert!(matches!(outcome, PluginUpdateOutcome::Applied { .. }));
        let server = &live.mcp_servers()[0];
        assert_eq!(
            server.env,
            BTreeMap::from([("EXTRA".to_string(), "static".to_string())]),
            "the secret value stays out of the config"
        );
        assert_eq!(
            server.keychain_env_keys,
            vec!["GITHUB_TOKEN"],
            "the opted-in key stays declared for the keychain"
        );
        assert_eq!(only_record(plugins.path()).version, "1.1.0");
    }

    #[test]
    fn a_failed_record_write_clears_a_freshly_written_secret() {
        // A secret the update itself introduced has no previous value to
        // restore -- the undo must clear it, or a leftover keychain entry
        // would outlive the update that wrote it.
        use crate::plugins::INSTALLED_FILE_NAME;
        const VAR: &str = "TTD_PLUGIN_TEST_FRESH_1808";
        std::env::set_var(VAR, "fresh");
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"srv","env":{"STATIC":"x"}}}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V2,
        );
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"srv","env":{"STATIC":"x","GITHUB_TOKEN":"${TTD_PLUGIN_TEST_FRESH_1808}"}}}"#,
        );
        let reads = vec![PluginMcpHostRead {
            server: "srv".into(),
            face: PluginMcpConfigFace::Env,
            key: "GITHUB_TOKEN".into(),
            var: VAR.into(),
        }];
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);
        fs::create_dir_all(plugins.path().join(format!("{INSTALLED_FILE_NAME}.tmp"))).unwrap();
        let err = update_plugin(
            plugins.path(),
            &record.id,
            &check.digest,
            true,
            &reads,
            &live,
        )
        .expect_err("the record write must fail");
        std::env::remove_var(VAR);
        assert!(
            err.to_string().contains("write plugin record failed"),
            "got: {err}"
        );
        // The mock keyring cannot surface the cleared entry (it persists
        // only inside one entry; the store mints one per call), so the undo
        // pins through the config it restores alongside the clear.
        let servers = live.mcp_servers();
        assert_eq!(servers.len(), 1, "the server is not re-added");
        assert_eq!(
            servers[0].env,
            BTreeMap::from([("STATIC".to_string(), "x".to_string())]),
            "the pre-update config is restored"
        );
        assert!(
            servers[0].keychain_env_keys.is_empty(),
            "the keychain declaration the update added is gone"
        );
        let versions: Vec<String> = fs::read_dir(plugins.path().join(&record.id).join("versions"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(versions, ["1.0.0"], "the staged version is dropped");
        assert_eq!(
            only_record(plugins.path()).version,
            "1.0.0",
            "the record is untouched"
        );
    }

    #[test]
    fn apply_switches_version_preserves_the_server_id_and_switch_and_rollback_restores() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_file(source.path(), ".mcp.json", MCP_V1);
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let old = install(source.path(), plugins.path(), &live);
        let old_server_id = old.components.mcp_servers[0].server_id.clone();

        // Component-level state that must survive the update.
        let mut disabled = live.mcp_servers().remove(0);
        disabled.enabled = false;
        live.upsert_mcp_servers(vec![disabled]).unwrap();
        live.set_skill_enabled("data-tools:sql-coach", false)
            .unwrap();

        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V2,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL v2.\n");
        let check = check_update(plugins.path(), &old.id).unwrap();
        assert!(check.available);
        assert!(
            !check.requires_consent,
            "the capability surface is unchanged"
        );

        let outcome = update_plugin(plugins.path(), &old.id, &check.digest, false, &[], &live)
            .expect("apply");
        let PluginUpdateOutcome::Applied { plugin } = outcome else {
            panic!("expected an applied update");
        };
        assert_eq!(plugin.version, "1.1.0");
        assert_eq!(plugin.active_version, "1.1.0");
        assert_eq!(plugin.previous.as_ref().unwrap().dir, "1.0.0");
        assert_eq!(
            plugin.components.mcp_servers[0].server_id, old_server_id,
            "a same-name server keeps its stable id"
        );
        assert!(
            !live.mcp_servers()[0].enabled,
            "the component switch is inherited"
        );
        assert!(stdio_command(&live).contains("1.1.0"));
        assert!(
            live.load().disabled_skills.contains("data-tools:sql-coach"),
            "the skill disable key is stable across the update"
        );

        let listing = rollback_plugin(plugins.path(), &old.id, &live).expect("rollback");
        let restored = &listing.plugins[0].plugin;
        assert_eq!(restored.version, "1.0.0");
        assert_eq!(restored.active_version, "1.0.0");
        assert_eq!(restored.previous.as_ref().unwrap().dir, "1.1.0");
        assert!(stdio_command(&live).contains("1.0.0"));
        assert!(!live.mcp_servers()[0].enabled);
    }

    #[test]
    fn a_new_mcp_server_requires_consent_before_the_switch() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        put_file(source.path(), ".mcp.json", MCP_V1);
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);
        assert!(check.requires_consent, "a new server changes the surface");
        assert_eq!(check.diff.mcp_added, ["srv"]);
        assert_eq!(check.consent_servers.len(), 1);

        let outcome = update_plugin(plugins.path(), &record.id, &check.digest, false, &[], &live)
            .expect("apply without consent");
        assert!(matches!(
            outcome,
            PluginUpdateOutcome::ConsentRequired { .. }
        ));
        assert_eq!(
            only_record(plugins.path()).active_version,
            "1.0.0",
            "the active version must not move without consent"
        );
        assert!(live.mcp_servers().is_empty());

        let outcome = update_plugin(plugins.path(), &record.id, &check.digest, true, &[], &live)
            .expect("apply with consent");
        assert!(matches!(outcome, PluginUpdateOutcome::Applied { .. }));
        assert_eq!(live.mcp_servers().len(), 1);
    }

    #[test]
    fn removing_an_mcp_server_requires_consent() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_file(source.path(), ".mcp.json", MCP_V1);
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        fs::remove_file(source.path().join(".mcp.json")).unwrap();
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);
        assert!(
            check.requires_consent,
            "a removed server changes the surface"
        );
        assert_eq!(check.diff.mcp_removed, ["srv"]);
        assert!(check.consent_servers.is_empty());

        let outcome = update_plugin(plugins.path(), &record.id, &check.digest, false, &[], &live)
            .expect("apply without consent");
        assert!(matches!(
            outcome,
            PluginUpdateOutcome::ConsentRequired { .. }
        ));
        assert_eq!(only_record(plugins.path()).active_version, "1.0.0");
        assert_eq!(live.mcp_servers().len(), 1);

        let outcome = update_plugin(plugins.path(), &record.id, &check.digest, true, &[], &live)
            .expect("apply with consent");
        assert!(matches!(outcome, PluginUpdateOutcome::Applied { .. }));
        assert!(
            live.mcp_servers().is_empty(),
            "the dropped server is removed"
        );
    }

    #[test]
    fn an_unchanged_mcp_server_does_not_reopen_consent() {
        // A server whose declaration does not move keeps its persisted config:
        // a description-only skill edit must not ask for the `${VAR}` decision
        // again (ADR-0161 Decision 11 / #1759 locked boundary).
        const VAR: &str = "TTD_PLUGIN_TEST_UPDATE_UNSET_1759";
        std::env::remove_var(VAR);
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            CLAUDE_MANIFEST_V1,
        );
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"npx","env":{"TOKEN":"${TTD_PLUGIN_TEST_UPDATE_UNSET_1759}"}}}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        let server_id = record.components.mcp_servers[0].server_id.clone();

        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL v2.\n");
        let check = check_update(plugins.path(), &record.id).unwrap();
        assert!(check.available);
        assert!(!check.requires_consent, "the MCP surface did not change");
        assert!(check.consent_servers.is_empty());

        let outcome = update_plugin(plugins.path(), &record.id, &check.digest, false, &[], &live)
            .expect("apply");
        assert!(matches!(outcome, PluginUpdateOutcome::Applied { .. }));
        assert_eq!(live.mcp_servers()[0].id, server_id);
    }

    #[test]
    fn an_unreachable_source_keeps_the_active_version() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "sql-src", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        fs::remove_dir_all(source.path()).unwrap();
        let err = check_update(plugins.path(), &record.id).unwrap_err();
        assert!(matches!(err, PluginError::SourceUnreadable(_)));
        assert_eq!(only_record(plugins.path()).active_version, INITIAL_VERSION);
    }

    #[test]
    fn a_rollback_without_a_previous_version_is_refused() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "sql-src", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        let err = rollback_plugin(plugins.path(), &record.id, &live).unwrap_err();
        assert!(matches!(err, PluginError::RollbackUnavailable(_)));
    }

    #[test]
    fn an_unknown_plugin_id_is_a_typed_refusal() {
        let plugins = tempfile::tempdir().unwrap();
        let err = check_update(plugins.path(), "missing").unwrap_err();
        assert!(matches!(err, PluginError::PluginNotFound(_)));
    }
}
