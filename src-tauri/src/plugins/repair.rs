//! Anomaly repair and replacement paths (ADR-0161 Decisions 3/7/11, issue
//! #1761): reconcile a plugin's record-owned MCP servers, re-materialize a
//! broken active version from the recorded source, replace a plugin from a
//! new source in place, and reset an unusable install record.
//!
//! Repair and reinstall share the update apply core (`apply_candidate`): the
//! record write stays the commit point, and the record's id / slug / display
//! name / enable state / component switches are preserved.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::mcp::config::McpServerConfig;
use crate::provider::live_config::LiveProviderConfig;

use super::github::{fetch_to, parse_source};
use super::install::{plugin_load_error, prepare_source, PreparedSource};
use super::list_plugins;
use super::model::{
    InstallReport, InstalledPlugins, PluginError, PluginGithubSource, PluginListing, PluginRecord,
    PluginSource, INSTALLED_FILE_NAME,
};
use super::store::{installed_path, lock_install_record, read_installed, write_installed};
use super::update::{
    apply_candidate, kept_version, load_candidate, refreshed_source, PreviousVersion,
};

/// Repair one plugin (issue #1761). Two failure modes share one entry:
///
/// 1. Ownership drift: a record-owned MCP server is missing from the live
///    config or no longer matches the record's retained config. Rebuild it
///    from the record -- no network, no source needed.
/// 2. Unreadable active version: the record is intact but its directory is
///    gone / unreadable. Re-fetch the recorded source and materialize it into
///    the same plugin record.
///
/// A source that cannot be reached surfaces as the usual typed error; the page
/// then offers the reinstall-from-a-new-source path.
pub fn repair_plugin(
    plugins_root: &Path,
    id: &str,
    live: &LiveProviderConfig,
) -> Result<PluginListing, PluginError> {
    let initial = read_installed(plugins_root)?;
    let record = initial
        .plugins
        .iter()
        .find(|plugin| plugin.id == id)
        .cloned()
        .ok_or_else(|| PluginError::PluginNotFound(id.to_string()))?;

    // A degraded live-config read would diagnose every owned server as
    // missing and "repair" them from a snapshot that never existed; refuse
    // up front instead (the listing stays silent for the same condition).
    let live_servers: BTreeMap<String, McpServerConfig> = live
        .try_mcp_servers()
        .map_err(|e| {
            PluginError::FileFailure(format!(
                "cannot read the live MCP configuration to diagnose drift: {e}"
            ))
        })?
        .into_iter()
        .map(|server| (server.id.as_str().to_string(), server))
        .collect();
    let version_unreadable = plugin_load_error(plugins_root, &record).is_some();
    // A drifted server with no retained config cannot be rebuilt from the
    // record -- only a fresh materialization can restore it.
    let unresolved_drift = record.components.mcp_servers.iter().any(|component| {
        component.resolved.is_none() && super::component_drift(component, &live_servers).is_some()
    });

    if !version_unreadable && !unresolved_drift {
        reconcile_mcp(&record, &live_servers, live)?;
        return Ok(list_plugins(plugins_root, live));
    }

    // Fetch outside the record lock (a GitHub fetch can be slow), then re-read
    // the record under it -- the same ordering the update path uses.
    let candidate = load_candidate(&record)?;
    let _guard = lock_install_record();
    let mut installed = read_installed(plugins_root)?;
    let index = installed
        .plugins
        .iter()
        .position(|plugin| plugin.id == id)
        .ok_or_else(|| PluginError::PluginNotFound(id.to_string()))?;
    let old = installed.plugins[index].clone();
    // The candidate was fetched against the pre-lock snapshot. Update
    // re-checks under the lock (build_check against the fresh record);
    // repair must too, or a concurrent update / reinstall / rollback that
    // landed during the fetch gets silently rolled back by the stale one.
    if record_moved_since(&record, &old) {
        return Err(PluginError::RecordChanged(format!(
            "plugin `{id}` changed while its repair source was being fetched; try again"
        )));
    }
    let new_version = kept_version(&candidate.prepared.detected.version, &old.version);
    let source = refreshed_source(&old.source, candidate.commit.as_deref());
    apply_candidate(
        plugins_root,
        &mut installed,
        index,
        &candidate.prepared,
        &new_version,
        &candidate.prepared.content_digest,
        source,
        PreviousVersion::KeepExisting,
        &[],
        live,
    )?;
    Ok(list_plugins(plugins_root, live))
}

/// Whether the locked re-read moved past the pre-lock snapshot the candidate
/// was fetched against: a changed content digest, active version, or source
/// means a concurrent update / reinstall / rollback already landed. The
/// enable switch is deliberately excluded -- toggling it mid-repair must not
/// refuse the repair (the apply preserves the fresh flag).
fn record_moved_since(pre_lock: &PluginRecord, locked: &PluginRecord) -> bool {
    locked.content_digest != pre_lock.content_digest
        || locked.active_version != pre_lock.active_version
        || locked.source != pre_lock.source
}

/// Restore every record-owned server whose live entry is missing or diverged
/// to the record's retained `resolved` config. A live entry that still exists
/// keeps its component-level switch; a restored one uses the recorded flag.
fn reconcile_mcp(
    record: &PluginRecord,
    live_servers: &BTreeMap<String, McpServerConfig>,
    live: &LiveProviderConfig,
) -> Result<(), PluginError> {
    let mut restore = Vec::new();
    for component in &record.components.mcp_servers {
        if super::component_drift(component, live_servers).is_none() {
            continue;
        }
        let Some(mut resolved) = component.resolved.clone() else {
            continue;
        };
        if let Some(existing) = live_servers.get(component.server_id.as_str()) {
            resolved.enabled = existing.enabled;
        }
        restore.push(resolved);
    }
    if restore.is_empty() {
        return Ok(());
    }
    live.upsert_mcp_servers(restore)
        .map_err(|e| PluginError::FileFailure(format!("restore plugin MCP servers failed: {e}")))
}

/// Replace an installed plugin from a local folder (issue #1761). The record's
/// identity and switches survive; the new source's components and MCP servers
/// replace the old ones.
pub fn reinstall_local_dir(
    plugins_root: &Path,
    id: &str,
    source: &Path,
    live: &LiveProviderConfig,
    env_reads: &[super::model::PluginMcpHostRead],
) -> Result<InstallReport, PluginError> {
    let prepared = prepare_source(source)?;
    replace_plugin(
        plugins_root,
        id,
        &prepared,
        PluginSource::Local(source.to_string_lossy().into_owned()),
        env_reads,
        live,
    )
}

/// Replace an installed plugin from a public GitHub repository (issue #1761).
pub fn reinstall_github(
    plugins_root: &Path,
    id: &str,
    url: &str,
    git_ref: &str,
    subdir: &str,
    live: &LiveProviderConfig,
    env_reads: &[super::model::PluginMcpHostRead],
) -> Result<InstallReport, PluginError> {
    let spec = parse_source(url, git_ref, subdir)?;
    let temp = tempfile::tempdir().map_err(|e| {
        PluginError::FileFailure(format!("cannot create a temporary directory: {e}"))
    })?;
    let (root, commit) = fetch_to(&spec, temp.path())?;
    let prepared = prepare_source(&root)?;
    let origin = PluginSource::Github(PluginGithubSource {
        owner: spec.owner.clone(),
        repo: spec.repo.clone(),
        git_ref: spec.git_ref.clone(),
        subdir: spec.subdir.clone(),
        commit,
    });
    replace_plugin(plugins_root, id, &prepared, origin, env_reads, live)
}

fn replace_plugin(
    plugins_root: &Path,
    id: &str,
    prepared: &PreparedSource,
    source: PluginSource,
    env_reads: &[super::model::PluginMcpHostRead],
    live: &LiveProviderConfig,
) -> Result<InstallReport, PluginError> {
    let _guard = lock_install_record();
    let mut installed = read_installed(plugins_root)?;
    let index = installed
        .plugins
        .iter()
        .position(|plugin| plugin.id == id)
        .ok_or_else(|| PluginError::PluginNotFound(id.to_string()))?;
    let version = kept_version(
        &prepared.detected.version,
        &installed.plugins[index].version,
    );
    let record = apply_candidate(
        plugins_root,
        &mut installed,
        index,
        prepared,
        &version,
        &prepared.content_digest,
        source,
        PreviousVersion::KeepExisting,
        env_reads,
        live,
    )?;
    Ok(InstallReport {
        plugin: record,
        skipped: prepared.skipped.clone(),
    })
}

/// Reset an unusable install record (issue #1761): back it up to
/// `installed.json.bak`, then write the empty record. The plugin directories,
/// the plugin-owned MCP entries, and their keychain credentials cannot be
/// attributed once the record is gone -- the page states that the user must
/// clean them up on their own.
pub fn reset_record(
    plugins_root: &Path,
    live: &LiveProviderConfig,
) -> Result<PluginListing, PluginError> {
    let _guard = lock_install_record();
    let path = installed_path(plugins_root);
    // Reset is only for an unusable record. A readable record reached through
    // a direct IPC call must not be thrown away by accident.
    if path.exists() && read_installed(plugins_root).is_ok() {
        return Err(PluginError::FileFailure(
            "the plugin install record is readable; reset is only for an unusable record"
                .to_string(),
        ));
    }
    if path.exists() {
        let backup = plugins_root.join(format!("{INSTALLED_FILE_NAME}.bak"));
        if let Err(e) = fs::remove_file(&backup) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    target: "plugins",
                    "removing the previous record backup failed: {e}"
                );
            }
        }
        fs::rename(&path, &backup).map_err(|e| {
            PluginError::FileFailure(format!(
                "back up plugin record `{}` failed: {e}",
                path.display()
            ))
        })?;
    }
    write_installed(plugins_root, &InstalledPlugins::empty())?;
    Ok(list_plugins(plugins_root, live))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::keychain::{pin_mock_keyring, KeychainStore};
    use crate::provider::live_config::LiveProviderConfig;
    use std::path::Path;

    pub(super) fn test_live(root: &Path) -> LiveProviderConfig {
        pin_mock_keyring();
        LiveProviderConfig::new(KeychainStore::new(), root.join("app-config.json"))
    }

    fn put_file(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    pub(super) fn put_skill(root: &Path, dir: &str, name: &str, body: &str) {
        put_file(
            root,
            &format!("{dir}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: Skill {name}.\n---\n{body}"),
        );
    }

    pub(super) fn install(
        source: &Path,
        plugins: &Path,
        live: &LiveProviderConfig,
    ) -> PluginRecord {
        super::super::install::install_local_dir(plugins, source, None, live, &[])
            .expect("install")
            .plugin
    }

    #[test]
    fn repair_restores_a_missing_owned_mcp_server_from_the_record() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Data Tools","version":"1.0.0"}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"run"}}"#,
        );
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        let component = record.components.mcp_servers[0].clone();

        live.remove_mcp_servers(std::slice::from_ref(&component.server_id))
            .unwrap();
        let listing = list_plugins(plugins.path(), &live);
        let anomaly = listing.plugins[0].anomaly.as_ref().expect("drift");
        assert_eq!(
            anomaly.ownership_drift.len(),
            1,
            "the missing server is named"
        );

        let repaired = repair_plugin(plugins.path(), &record.id, &live).expect("repair");
        assert!(repaired.plugins[0].anomaly.is_none());
        let restored = live
            .mcp_servers()
            .into_iter()
            .find(|server| server.id == component.server_id)
            .expect("server restored");
        assert_eq!(restored.display_name, "Data Tools / srv");
    }

    #[test]
    fn repair_names_a_display_name_drift_and_keeps_the_live_switch() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Data Tools","version":"1.0.0"}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"run"}}"#,
        );
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        let component = record.components.mcp_servers[0].clone();

        let mut drifted = live
            .mcp_servers()
            .into_iter()
            .find(|server| server.id == component.server_id)
            .unwrap();
        let recorded = drifted.clone();
        drifted.display_name = "Renamed".into();
        drifted.enabled = false;
        live.upsert_mcp_servers(vec![drifted]).unwrap();

        let listing = list_plugins(plugins.path(), &live);
        let anomaly = listing.plugins[0].anomaly.as_ref().expect("drift");
        assert_eq!(anomaly.ownership_drift.len(), 1);
        assert_eq!(
            anomaly.ownership_drift[0].kind,
            crate::plugins::model::PluginDriftKind::DisplayNameChanged
        );

        let repaired = repair_plugin(plugins.path(), &record.id, &live).expect("repair");
        assert!(repaired.plugins[0].anomaly.is_none());
        let restored = live
            .mcp_servers()
            .into_iter()
            .find(|server| server.id == component.server_id)
            .unwrap();
        assert_eq!(restored.display_name, recorded.display_name);
        assert!(
            !restored.enabled,
            "a live entry keeps its switch across the reconcile"
        );
    }

    #[test]
    fn repair_names_a_transport_drift_and_restores_it() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Data Tools","version":"1.0.0"}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"run"}}"#,
        );
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        let component = record.components.mcp_servers[0].clone();

        let mut drifted = live
            .mcp_servers()
            .into_iter()
            .find(|server| server.id == component.server_id)
            .unwrap();
        match &mut drifted.transport {
            crate::mcp::config::McpTransport::Stdio { command, .. } => {
                *command = "tampered".into();
            }
            other => panic!("expected a stdio transport, got {other:?}"),
        }
        live.upsert_mcp_servers(vec![drifted]).unwrap();

        let listing = list_plugins(plugins.path(), &live);
        let anomaly = listing.plugins[0].anomaly.as_ref().expect("drift");
        assert_eq!(
            anomaly.ownership_drift[0].kind,
            crate::plugins::model::PluginDriftKind::TransportChanged
        );

        let repaired = repair_plugin(plugins.path(), &record.id, &live).expect("repair");
        assert!(repaired.plugins[0].anomaly.is_none());
        let restored = live
            .mcp_servers()
            .into_iter()
            .find(|server| server.id == component.server_id)
            .unwrap();
        match &restored.transport {
            crate::mcp::config::McpTransport::Stdio { command, .. } => {
                assert_eq!(command, "run");
            }
            other => panic!("expected a stdio transport, got {other:?}"),
        }
    }

    #[test]
    fn repair_rematerializes_a_missing_active_version_from_the_recorded_source() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "sql-src", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        crate::plugins::store::set_plugin_enabled(plugins.path(), &record.id, false).unwrap();

        std::fs::remove_dir_all(plugins.path().join(&record.id)).unwrap();
        let listing = list_plugins(plugins.path(), &live);
        assert!(
            listing.plugins[0]
                .anomaly
                .as_ref()
                .unwrap()
                .version_unreadable
                .is_some(),
            "the missing version directory is diagnosed"
        );

        let repaired = repair_plugin(plugins.path(), &record.id, &live).expect("repair");
        let entry = &repaired.plugins[0];
        assert!(entry.anomaly.is_none(), "repaired row is healthy");
        assert!(
            !entry.plugin.enabled,
            "the master switch survives the repair"
        );
        assert!(plugins
            .path()
            .join(&entry.plugin.id)
            .join("versions")
            .join(&entry.plugin.active_version)
            .join("skills")
            .join("sql-coach")
            .join("SKILL.md")
            .exists());
    }

    #[test]
    fn repair_reports_an_unreachable_source() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "sql-src", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        std::fs::remove_dir_all(plugins.path().join(&record.id)).unwrap();
        std::fs::remove_dir_all(source.path()).unwrap();
        let err = repair_plugin(plugins.path(), &record.id, &live).unwrap_err();
        assert!(
            matches!(err, PluginError::SourceUnreadable(_)),
            "got: {err}"
        );
    }

    #[test]
    fn repair_keeps_the_recorded_version_when_the_source_drops_it() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Data Tools","version":"1.0.0"}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        assert_eq!(record.version, "1.0.0");

        // The version directory goes missing (the repair trigger) while the
        // source also drops its version field: the record's version must
        // survive the rebuild instead of resetting to the placeholder.
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Data Tools"}"#,
        );
        std::fs::remove_dir_all(plugins.path().join(&record.id)).unwrap();
        assert!(list_plugins(plugins.path(), &live).plugins[0]
            .anomaly
            .as_ref()
            .unwrap()
            .version_unreadable
            .is_some());

        let repaired = repair_plugin(plugins.path(), &record.id, &live).expect("repair");
        assert_eq!(repaired.plugins[0].plugin.version, "1.0.0");
    }

    #[test]
    fn reinstall_keeps_the_recorded_version_when_the_source_drops_it() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Data Tools","version":"1.0.0"}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        assert_eq!(record.version, "1.0.0");

        // The replacement source carries no version field: the record's
        // version must survive instead of resetting to the placeholder.
        let replacement = tempfile::tempdir().unwrap();
        put_file(
            replacement.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Data Tools"}"#,
        );
        put_skill(
            replacement.path(),
            "skills/sql",
            "sql-coach",
            "Coach SQL v2.\n",
        );

        let report =
            reinstall_local_dir(plugins.path(), &record.id, replacement.path(), &live, &[])
                .expect("reinstall");
        assert_eq!(report.plugin.version, "1.0.0");
        // Same version with different content: the directory keeps the
        // version and gains a digest suffix (the placeholder is not used).
        assert!(report.plugin.active_version.starts_with("1.0.0"));
    }

    #[test]
    fn reinstall_replaces_the_same_record_and_preserves_identity_and_switches() {
        let source = tempfile::tempdir().unwrap();
        put_file(
            source.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Data Tools","version":"1.0.0"}"#,
        );
        put_skill(source.path(), "skills/sql", "sql-coach", "Coach SQL.\n");
        put_file(
            source.path(),
            ".mcp.json",
            r#"{"srv":{"type":"stdio","command":"run"}}"#,
        );
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);
        crate::plugins::store::set_plugin_enabled(plugins.path(), &record.id, false).unwrap();

        let replacement = tempfile::tempdir().unwrap();
        put_file(
            replacement.path(),
            ".claude-plugin/plugin.json",
            r#"{"name":"Other Name","version":"2.0.0"}"#,
        );
        put_skill(replacement.path(), "skills/pdf", "pdf-tools", "PDF.\n");

        let report =
            reinstall_local_dir(plugins.path(), &record.id, replacement.path(), &live, &[])
                .expect("reinstall");
        let listing = list_plugins(plugins.path(), &live);
        assert_eq!(listing.plugins.len(), 1, "no second record");
        let new = &listing.plugins[0].plugin;
        assert_eq!(new.id, report.plugin.id);
        assert_eq!(new.id, record.id);
        assert_eq!(new.slug, record.slug, "slug is immutable");
        assert_eq!(new.display_name, record.display_name);
        assert!(!new.enabled, "the master switch survives");
        assert_eq!(new.version, "2.0.0");
        assert!(new
            .components
            .skills
            .iter()
            .any(|skill| skill.name == "pdf-tools"));
        assert!(new
            .components
            .skills
            .iter()
            .all(|skill| skill.name != "sql-coach"));
        assert!(new.components.mcp_servers.is_empty());
        assert!(
            live.mcp_servers().is_empty(),
            "the dropped server is removed"
        );
    }

    #[test]
    fn reset_backs_up_the_record_and_writes_an_empty_one() {
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        std::fs::write(installed_path(plugins.path()), "{ not json").unwrap();

        let listing = reset_record(plugins.path(), &live).expect("reset");
        assert!(listing.plugins.is_empty());
        assert!(listing.error.is_none(), "the page reads a clean install");
        assert_eq!(
            std::fs::read_to_string(plugins.path().join("installed.json.bak")).unwrap(),
            "{ not json"
        );
        assert!(read_installed(plugins.path()).unwrap().plugins.is_empty());
    }
}

#[cfg(test)]
mod review_tests {
    use super::tests::{install, put_skill, test_live};
    use super::*;
    use crate::plugins::model::{PluginComponents, PluginVersionSnapshot};

    #[test]
    fn reinstall_keeps_the_existing_previous_snapshot() {
        let source = tempfile::tempdir().unwrap();
        put_skill(source.path(), "sql-src", "sql-coach", "Coach SQL.\n");
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let record = install(source.path(), plugins.path(), &live);

        let mut file = read_installed(plugins.path()).unwrap();
        file.plugins[0].previous = Some(PluginVersionSnapshot {
            version: "0.0.9".into(),
            dir: "0.0.9".into(),
            content_digest: "older".into(),
            components: PluginComponents {
                skills: vec![],
                mcp_servers: vec![],
            },
        });
        write_installed(plugins.path(), &file).unwrap();

        let replacement = tempfile::tempdir().unwrap();
        put_skill(replacement.path(), "pdf-src", "pdf-tools", "PDF.\n");
        let report =
            reinstall_local_dir(plugins.path(), &record.id, replacement.path(), &live, &[])
                .expect("reinstall");
        let previous = report.plugin.previous.expect("previous kept");
        assert_eq!(previous.dir, "0.0.9");
    }

    #[test]
    fn reset_refuses_a_readable_record() {
        let plugins = tempfile::tempdir().unwrap();
        let live = test_live(plugins.path());
        let file = InstalledPlugins::empty();
        write_installed(plugins.path(), &file).unwrap();

        let err = reset_record(plugins.path(), &live).unwrap_err();
        assert!(matches!(err, PluginError::FileFailure(_)), "got: {err}");
        assert_eq!(read_installed(plugins.path()).unwrap(), file);
    }

    #[test]
    fn record_moved_since_ignores_only_the_enable_switch() {
        fn sample(enabled: bool, digest: &str, active: &str) -> PluginRecord {
            PluginRecord {
                id: "p".into(),
                slug: "data-tools".into(),
                display_name: "Data Tools".into(),
                source: PluginSource::Local("/tmp/x".into()),
                version: "1.0.0".into(),
                active_version: active.into(),
                components: PluginComponents {
                    skills: vec![],
                    mcp_servers: vec![],
                },
                enabled,
                content_digest: digest.into(),
                previous: None,
            }
        }

        // A mid-repair enable toggle must not refuse the repair.
        assert!(!record_moved_since(
            &sample(true, "d", "v"),
            &sample(false, "d", "v")
        ));
        assert!(record_moved_since(
            &sample(true, "d", "v"),
            &sample(true, "d2", "v")
        ));
        assert!(record_moved_since(
            &sample(true, "d", "v"),
            &sample(true, "d", "v2")
        ));
        let mut github = sample(true, "d", "v");
        github.source = PluginSource::Github(PluginGithubSource {
            owner: "o".into(),
            repo: "r".into(),
            git_ref: Some("main".into()),
            subdir: Some(String::new()),
            commit: String::new(),
        });
        assert!(record_moved_since(&sample(true, "d", "v"), &github));
    }
}
