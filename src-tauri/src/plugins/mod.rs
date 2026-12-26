//! Plugin package layer (ADR-0161): the install record, the local-directory
//! installer, and the plugin side of the skills registry scan.
//!
//! Submodules:
//! - [`model`]: the persisted record + the IPC listing / preview / error types.
//! - [`store`]: `installed.json` atomic read / write.
//! - [`format`]: source-format detection + manifest adaptation (Claude plugin,
//!   Agent Plugins 1.0, pure-skills directory).
//! - [`install`]: scan / preview / install over a detected source, and the
//!   record-driven skill scan with qualified runtime ids.
//! - [`placeholder`]: the `${VAR}` vocabulary + grammar -- the builtin
//!   roster and the one scan loop every value walks (#1805).
//! - [`github`]: the public-repository source (#1756) -- URL parsing, archive
//!   fetch, and extraction into a temporary directory before the shared
//!   install path runs.
//! - [`secrets`]: the one face-to-keychain dispatch (env / header / field)
//!   every secret read, write, and clear routes through (#1807).

pub mod format;
pub mod github;
pub mod install;
pub mod model;
pub mod placeholder;
pub mod repair;
pub mod secrets;
pub mod store;
pub mod uninstall;
pub mod update;

pub use github::{install_github, parse_source, preview_github, GithubSpec};
pub use install::{
    install_local_dir, list_plugin_skills, plugin_load_error, preview_local_dir, PluginSkillScan,
};
pub use model::{
    InstallReport, InstalledPlugins, PluginAnomaly, PluginComponents, PluginDiff, PluginDriftKind,
    PluginEntry, PluginError, PluginGithubSource, PluginListing, PluginMcpComponent,
    PluginMcpConfigFace, PluginMcpConfigRequest, PluginMcpHostRead, PluginMcpServer,
    PluginOwnershipDrift, PluginPreview, PluginPreviewMcpServer, PluginPreviewMcpTransport,
    PluginPreviewSkill, PluginRecord, PluginRecordError, PluginSkillComponent, PluginSource,
    PluginUnsupportedComponent, PluginUnsupportedKind, PluginUpdateCheck, PluginUpdateOutcome,
    PluginVersionSnapshot, PluginsRoot, SkippedPluginSkill, INITIAL_VERSION, INSTALLED_FILE_NAME,
    INSTALLED_FORMAT_VERSION, PLUGINS_DIR_NAME, PLUGIN_SLUG_MAX,
};
pub use repair::{reinstall_github, reinstall_local_dir, repair_plugin, reset_record};
pub use store::{installed_path, read_installed, write_installed};
pub use uninstall::uninstall_plugin;
pub use update::{check_update, rollback_plugin, update_plugin};

/// The plugin page's listing: every installed record plus the record-file and
/// per-plugin diagnosis the page renders (issue #1761). The live config is
/// read only to diagnose ownership drift -- the record stays the authority.
pub fn list_plugins(
    root: &std::path::Path,
    live: &crate::provider::live_config::LiveProviderConfig,
) -> model::PluginListing {
    match read_installed(root) {
        Ok(file) => {
            // A missing record file with plugin directories still on disk is
            // the ADR-0161 Decision 7 "record missing" state: the record is
            // authority, so nothing loads -- but the page must say why the
            // installed plugins disappeared instead of claiming a clean
            // install. Never inferred as plugins (no directory reverse
            // engineering); the check only raises the diagnostic.
            let error = (!installed_path(root).exists() && has_plugin_dirs(root)).then(|| {
                model::PluginRecordError::Missing(format!(
                    "the install record `{}` is missing while plugin directories exist; \
                     reinstall the affected plugins",
                    installed_path(root).display()
                ))
            });
            // A degraded live-config read must not diagnose every record-owned
            // server as missing (issue #1761): an unreadable MCP registry keeps
            // the drift list silent; only the version probe still reports.
            let live_servers: Option<
                std::collections::BTreeMap<String, crate::mcp::config::McpServerConfig>,
            > = match live.try_mcp_servers() {
                Ok(servers) => Some(
                    servers
                        .into_iter()
                        .map(|server| (server.id.as_str().to_string(), server))
                        .collect(),
                ),
                Err(e) => {
                    log::warn!(
                        target: "plugins",
                        "skipping the ownership-drift diagnosis, \
                         the live MCP config is unreadable: {e}"
                    );
                    None
                }
            };
            model::PluginListing {
                plugins: file
                    .plugins
                    .into_iter()
                    .map(|plugin| model::PluginEntry {
                        anomaly: plugin_anomaly(root, &plugin, live_servers.as_ref()),
                        plugin,
                    })
                    .collect(),
                error,
            }
        }
        Err(e) => model::PluginListing {
            plugins: Vec::new(),
            error: Some(match e {
                PluginError::RecordCorrupt(detail) => model::PluginRecordError::Corrupt(detail),
                PluginError::RecordUnsupportedVersion(detail) => {
                    model::PluginRecordError::UnsupportedVersion(detail)
                }
                PluginError::FileFailure(detail) => model::PluginRecordError::Unreadable(detail),
                other => model::PluginRecordError::Corrupt(other.to_string()),
            }),
        },
    }
}

/// Diagnose one record against the installed files and the live MCP config
/// (#1761). `version_unreadable` reuses the existing load probe; the drift
/// list names every record-owned server whose live entry is missing or no
/// longer matches the record's retained `resolved` config. `live` is `None`
/// when the live config itself is unreadable -- drift stays undiagnosed
/// rather than reported from a degraded snapshot.
fn plugin_anomaly(
    root: &std::path::Path,
    record: &model::PluginRecord,
    live: Option<&std::collections::BTreeMap<String, crate::mcp::config::McpServerConfig>>,
) -> Option<model::PluginAnomaly> {
    let version_unreadable = plugin_load_error(root, record);
    let ownership_drift = live
        .map(|live| {
            record
                .components
                .mcp_servers
                .iter()
                .filter_map(|component| {
                    component_drift(component, live).map(|kind| model::PluginOwnershipDrift {
                        declared_name: component.declared_name.clone(),
                        kind,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let anomaly = model::PluginAnomaly {
        version_unreadable,
        ownership_drift,
    };
    (!anomaly.is_empty()).then_some(anomaly)
}

/// What diverged for one record-owned MCP server, if anything. The single
/// drift rule shared by the listing diagnosis and the repair reconciliation
/// (issue #1761) -- changing one without the other would make the page offer a
/// repair that no-ops, or repair what the page never diagnosed.
pub(crate) fn component_drift(
    component: &model::PluginMcpComponent,
    live: &std::collections::BTreeMap<String, crate::mcp::config::McpServerConfig>,
) -> Option<model::PluginDriftKind> {
    let server = match live.get(component.server_id.as_str()) {
        Some(server) => server,
        None => return Some(model::PluginDriftKind::Missing),
    };
    // A legacy component carries no retained config, so there is no baseline
    // to compare the live entry against; only absence is diagnosable.
    let resolved = component.resolved.as_ref()?;
    if server.display_name != resolved.display_name {
        Some(model::PluginDriftKind::DisplayNameChanged)
    } else if server.transport != resolved.transport {
        Some(model::PluginDriftKind::TransportChanged)
    } else {
        None
    }
}

/// Whether the plugins root holds any non-hidden directory entry (a version
/// directory's parent). Used only to raise the missing-record diagnostic --
/// never to reconstruct plugin rows.
fn has_plugin_dirs(root: &std::path::Path) -> bool {
    std::fs::read_dir(root)
        .map(|entries| {
            entries.filter_map(Result::ok).any(|entry| {
                !entry.file_name().to_string_lossy().starts_with('.') && entry.path().is_dir()
            })
        })
        .unwrap_or(false)
}

/// Flip one plugin's master switch (ADR-0161 Decision 13) and return the
/// fresh listing. The component-level state is untouched: re-enabling a
/// plugin restores exactly the components the user had left on.
pub fn set_plugin_enabled(
    root: &std::path::Path,
    id: &str,
    enabled: bool,
    live: &crate::provider::live_config::LiveProviderConfig,
) -> Result<model::PluginListing, PluginError> {
    store::set_plugin_enabled(root, id, enabled)?;
    Ok(list_plugins(root, live))
}

/// The runtime identity of one plugin skill (ADR-0161 Decision 5): the
/// `plugin-slug:skill-name` composite every consumer addresses. One
/// constructor so the separator can never drift between the scan, the gate,
/// and the installer's skip labels.
pub(crate) fn qualified_skill_id(plugin_slug: &str, skill_name: &str) -> String {
    format!("{plugin_slug}:{skill_name}")
}

/// Read the install record for a per-turn gate. A corrupt record degrades to
/// the caller's own axis alone (the plugin page owns the repair): losing
/// every plugin's contribution because the record is unreadable would be the
/// worse failure.
fn read_record_or_warn(root: &std::path::Path, gate: &str) -> Option<model::InstalledPlugins> {
    match store::read_installed(root) {
        Ok(file) => Some(file),
        Err(e) => {
            log::warn!(
                target: "plugins",
                "{gate} unavailable, keeping the config axis alone: {e}"
            );
            None
        }
    }
}

/// The qualified runtime ids of every skill component owned by a disabled
/// plugin (ADR-0161 Decision 13). The invocation gate folds these into its
/// disabled axis: the discovery snapshot already omits them at session start,
/// but an id the model knows from history must not stay invocable after the
/// plugin is switched off mid-session.
pub fn disabled_plugin_skill_ids(root: &std::path::Path) -> Vec<String> {
    let Some(installed) = read_record_or_warn(root, "plugin skill gate") else {
        return Vec::new();
    };
    installed
        .plugins
        .iter()
        .filter(|plugin| !plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .components
                .skills
                .iter()
                .map(|skill| qualified_skill_id(&plugin.slug, &skill.name))
        })
        .collect()
}

/// Drop the MCP servers owned by a disabled plugin from a turn's effective
/// set (ADR-0161 Decision 13: the plugin master switch is absolute). Applied
/// at the command boundary beside the skills enablement overlay -- the config
/// axis (`McpServerConfig::enabled`) still subtracts first, and a component
/// disabled on its own stays off even when its plugin is enabled.
///
/// A record that cannot be read degrades to the config axis alone: the
/// plugin page owns the repair path, and breaking every unrelated server
/// because the plugin record is corrupt would be the worse failure.
pub fn filter_plugin_disabled_servers(
    root: &std::path::Path,
    servers: Vec<crate::mcp::config::McpServerConfig>,
) -> Vec<crate::mcp::config::McpServerConfig> {
    let Some(installed) = read_record_or_warn(root, "MCP plugin gate") else {
        return servers;
    };
    let disabled: std::collections::HashSet<&str> = installed
        .plugins
        .iter()
        .filter(|plugin| !plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .components
                .mcp_servers
                .iter()
                .map(|server| server.server_id.as_str())
        })
        .collect();
    if disabled.is_empty() {
        return servers;
    }
    servers
        .into_iter()
        .filter(|server| !disabled.contains(server.id.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_live(root: &std::path::Path) -> crate::provider::live_config::LiveProviderConfig {
        crate::provider::keychain::pin_mock_keyring();
        crate::provider::live_config::LiveProviderConfig::new(
            crate::provider::keychain::KeychainStore::new(),
            root.join("app-config.json"),
        )
    }

    #[test]
    fn a_missing_record_with_no_plugin_dirs_is_the_clean_install() {
        let tmp = tempfile::tempdir().unwrap();
        let listing = list_plugins(tmp.path(), &test_live(tmp.path()));
        assert!(listing.plugins.is_empty());
        assert!(listing.error.is_none());
    }

    #[test]
    fn a_missing_record_with_version_dirs_raises_the_diagnostic() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("some-id").join("versions")).unwrap();
        let listing = list_plugins(tmp.path(), &test_live(tmp.path()));
        assert!(listing.plugins.is_empty(), "the record stays the authority");
        match listing.error.expect("missing-record diagnostic") {
            model::PluginRecordError::Missing(detail) => {
                assert!(detail.contains("is missing"), "got: {detail}");
            }
            other => panic!("expected Missing, got {other:?}"),
        }
    }

    #[test]
    fn an_unreadable_record_file_is_diagnosed_as_unreadable_not_corrupt() {
        let tmp = tempfile::tempdir().unwrap();
        let live = test_live(tmp.path());
        // A directory where the record file should be makes every read fail
        // with a non-NotFound error -- the permissions / sharing-violation
        // face. The page must word it as unreadable, not offer a reset.
        std::fs::create_dir_all(installed_path(tmp.path())).unwrap();
        match list_plugins(tmp.path(), &live)
            .error
            .expect("unreadable diagnostic")
        {
            model::PluginRecordError::Unreadable(detail) => {
                assert!(detail.contains("cannot read"), "got: {detail}");
            }
            other => panic!("expected Unreadable, got {other:?}"),
        }
    }

    fn server(id: &str) -> crate::mcp::config::McpServerConfig {
        crate::mcp::config::McpServerConfig {
            id: crate::mcp::config::McpServerId(id.into()),
            display_name: id.into(),
            transport: crate::mcp::config::McpTransport::stdio("/bin/srv", Vec::new()),
            env: std::collections::BTreeMap::new(),
            keychain_env_keys: Vec::new(),
            keychain_header_keys: Vec::new(),
            timeout_ms: None,
            enabled: true,
        }
    }

    fn plugin(id: &str, enabled: bool, server_ids: &[&str]) -> model::PluginRecord {
        model::PluginRecord {
            id: id.into(),
            slug: id.into(),
            display_name: id.into(),
            source: model::PluginSource::Local("/tmp/src".into()),
            version: "0.1.0".into(),
            active_version: "0.1.0".into(),
            components: model::PluginComponents {
                skills: Vec::new(),
                mcp_servers: server_ids
                    .iter()
                    .map(|name| model::PluginMcpComponent {
                        declared_name: (*name).into(),
                        server_id: crate::mcp::config::McpServerId((*name).into()),
                        declaration: None,
                        resolved: None,
                    })
                    .collect(),
            },
            enabled,
            content_digest: String::new(),
            previous: None,
        }
    }

    fn write_plugins(root: &std::path::Path, records: Vec<model::PluginRecord>) {
        let mut file = model::InstalledPlugins::empty();
        file.plugins = records;
        store::write_installed(root, &file).expect("write record");
    }

    #[test]
    fn a_disabled_plugin_drops_only_its_own_servers_from_the_effective_set() {
        // ADR-0161 Decision 13: the master switch is absolute for the owned
        // servers, and component-level independence stays intact -- the
        // enabled plugin's server and the unowned server both survive.
        let tmp = tempfile::tempdir().unwrap();
        write_plugins(
            tmp.path(),
            vec![
                plugin("off", false, &["owned-off"]),
                plugin("on", true, &["owned-on"]),
            ],
        );
        let kept = filter_plugin_disabled_servers(
            tmp.path(),
            vec![server("owned-off"), server("owned-on"), server("loose")],
        );
        let ids: Vec<&str> = kept.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["owned-on", "loose"]);
    }

    #[test]
    fn an_enabled_plugin_does_not_gate_its_component_own_switch() {
        // The two layers are independent: the plugin axis only subtracts
        // owned servers of DISABLED plugins. The component's own config flag
        // was already applied by the caller (`enabled_mcp_servers`).
        let tmp = tempfile::tempdir().unwrap();
        write_plugins(tmp.path(), vec![plugin("on", true, &["owned"])]);
        let kept = filter_plugin_disabled_servers(tmp.path(), vec![server("owned")]);
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn a_disabled_plugin_contributes_its_qualified_skill_ids_to_the_gate() {
        // ADR-0161 Decision 13: the invocation gate must refuse a known id
        // mid-session, not only omit it from the next session's seed.
        let tmp = tempfile::tempdir().unwrap();
        let mut off = plugin("off", false, &[]);
        off.components.skills = vec![model::PluginSkillComponent {
            name: "sql-coach".into(),
            description: "Coach SQL.".into(),
            digest: String::new(),
        }];
        let mut on = plugin("on", true, &[]);
        on.components.skills = vec![model::PluginSkillComponent {
            name: "pdf-tools".into(),
            description: "PDF.".into(),
            digest: String::new(),
        }];
        write_plugins(tmp.path(), vec![off, on]);
        assert_eq!(disabled_plugin_skill_ids(tmp.path()), ["off:sql-coach"]);
    }

    #[test]
    fn an_unreadable_record_degrades_to_the_config_axis_alone() {
        // The plugin page owns the corrupt-record repair; the turn must not
        // lose every server because the plugin record is unreadable.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(installed_path(tmp.path()), "{ not json").unwrap();
        let kept = filter_plugin_disabled_servers(tmp.path(), vec![server("shared")]);
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn an_unreadable_mcp_registry_keeps_the_ownership_drift_silent() {
        // ADR-0166: a corrupt registry must not diagnose every record-owned
        // server as missing (issue #1761) -- the drift list stays silent,
        // while the version probe still reports on its own axis.
        let tmp = tempfile::tempdir().unwrap();
        let live = test_live(tmp.path());
        std::fs::write(live.mcp_path(), "not json {").expect("seed corrupt mcp.json");
        write_plugins(
            tmp.path(),
            vec![plugin("owned-plugin", true, &["owned-server"])],
        );
        let listing = list_plugins(tmp.path(), &live);
        let anomaly = listing.plugins[0]
            .anomaly
            .as_ref()
            .expect("the version probe still reports");
        assert!(
            anomaly.ownership_drift.is_empty(),
            "a degraded registry read must not report drift: {:?}",
            anomaly.ownership_drift
        );
        assert!(
            anomaly.version_unreadable.is_some(),
            "the version probe is unaffected by the registry read"
        );
    }
}
