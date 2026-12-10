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

pub use github::{install_github, parse_source, preview_github, GithubSpec};
pub use install::{
    install_local_dir, list_plugin_skills, plugin_load_error, preview_local_dir, PluginSkillScan,
};
pub use model::{
    InstallReport, InstalledPlugins, PluginComponents, PluginEntry, PluginError,
    PluginGithubSource, PluginListing, PluginMcpComponent, PluginMcpConfigFace,
    PluginMcpConfigRequest, PluginMcpHostRead, PluginMcpServer, PluginPreview,
    PluginPreviewMcpServer, PluginPreviewMcpTransport, PluginPreviewSkill, PluginRecord,
    PluginSkillComponent, PluginSource, PluginUnsupportedComponent, PluginUnsupportedKind,
    PluginsRoot, SkippedPluginSkill, INITIAL_VERSION, INSTALLED_FILE_NAME,
    INSTALLED_FORMAT_VERSION, PLUGINS_DIR_NAME, PLUGIN_SLUG_MAX,
};
pub use store::{installed_path, read_installed, write_installed};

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
}
