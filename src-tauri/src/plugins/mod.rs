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
//! - [`github`]: the public-repository source (#1756) -- URL parsing, archive
//!   fetch, and extraction into a temporary directory before the shared
//!   install path runs.

pub mod format;
pub mod github;
pub mod install;
pub mod model;
pub mod store;
pub mod uninstall;
pub mod update;

pub use github::{install_github, parse_source, preview_github, GithubSpec};
pub use install::{
    install_local_dir, list_plugin_skills, plugin_load_error, preview_local_dir, PluginSkillScan,
};
pub use model::{
    InstallReport, InstalledPlugins, PluginComponents, PluginDiff, PluginEntry, PluginError,
    PluginGithubSource, PluginListing, PluginMcpComponent, PluginMcpConfigFace,
    PluginMcpConfigRequest, PluginMcpHostRead, PluginMcpServer, PluginPreview,
    PluginPreviewMcpServer, PluginPreviewMcpTransport, PluginPreviewSkill, PluginRecord,
    PluginSkillComponent, PluginSource, PluginUninstallImpact, PluginUninstallServerImpact,
    PluginUnsupportedComponent, PluginUnsupportedKind, PluginUpdateCheck, PluginUpdateOutcome,
    PluginVersionSnapshot, PluginsRoot, SkippedPluginSkill, INITIAL_VERSION, INSTALLED_FILE_NAME,
    INSTALLED_FORMAT_VERSION, PLUGINS_DIR_NAME, PLUGIN_SLUG_MAX,
};
pub use store::{installed_path, read_installed, write_installed};
pub use uninstall::{preview_uninstall, uninstall_plugin};
pub use update::{check_update, rollback_plugin, update_plugin};

/// The plugin page's listing: every installed record plus the record-file and
/// per-plugin load diagnosis the page renders.
pub fn list_plugins(root: &std::path::Path) -> model::PluginListing {
    match read_installed(root) {
        Ok(file) => {
            // A missing record file with plugin directories still on disk is
            // the ADR-0161 Decision 7 "record missing" state: the record is
            // authority, so nothing loads -- but the page must say why the
            // installed plugins disappeared instead of claiming a clean
            // install. Never inferred as plugins (no directory reverse
            // engineering); the check only raises the diagnostic.
            let error = (!installed_path(root).exists() && has_plugin_dirs(root)).then(|| {
                format!(
                    "the install record `{}` is missing while plugin directories exist; \
                     reinstall the affected plugins",
                    installed_path(root).display()
                )
            });
            model::PluginListing {
                plugins: file
                    .plugins
                    .into_iter()
                    .map(|plugin| model::PluginEntry {
                        load_error: plugin_load_error(root, &plugin),
                        plugin,
                    })
                    .collect(),
                error,
            }
        }
        Err(e) => model::PluginListing {
            plugins: Vec::new(),
            error: Some(e.to_string()),
        },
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
) -> Result<model::PluginListing, PluginError> {
    store::set_plugin_enabled(root, id, enabled)?;
    Ok(list_plugins(root))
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

    #[test]
    fn a_missing_record_with_no_plugin_dirs_is_the_clean_install() {
        let tmp = tempfile::tempdir().unwrap();
        let listing = list_plugins(tmp.path());
        assert!(listing.plugins.is_empty());
        assert!(listing.error.is_none());
    }

    #[test]
    fn a_missing_record_with_version_dirs_raises_the_diagnostic() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("some-id").join("versions")).unwrap();
        let listing = list_plugins(tmp.path());
        assert!(listing.plugins.is_empty(), "the record stays the authority");
        let error = listing.error.expect("missing-record diagnostic");
        assert!(error.contains("is missing"), "got: {error}");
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
}
