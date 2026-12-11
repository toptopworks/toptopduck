//! The plugin install record's file IO (ADR-0161 Decision 7).
//!
//! `<app_data>/plugins/installed.json` is the single source of truth: the
//! record lists every installed plugin, and both the plugin page and the
//! skills listing read it. A missing file is the valid "nothing installed"
//! state; a corrupt / unsupported-version file is an ERROR (never silently
//! replaced) so an install cannot wipe records it failed to read. Writes use
//! the shared atomic temp-file + rename core, so a crash leaves either the
//! prior complete record or the next one.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::persistence::io::{write_str_atomic, WritePerms};

use super::model::{InstalledPlugins, PluginError, INSTALLED_FILE_NAME, INSTALLED_FORMAT_VERSION};

/// Serializes the installed-record read-modify-write. The local-dir command
/// runs on the main thread while the GitHub commands run on the blocking
/// pool, so the writers can overlap; this lock keeps one writer at a time
/// for every caller (installs, the enable toggle, and the #1759 update path),
/// the same shape as SAVE_ENTRY_LOCK in persistence::memory.
static INSTALL_RECORD_LOCK: std::sync::Mutex<()> = Mutex::new(());

/// Hold the record lock for a read-modify-write. Poisoning is treated as a
/// panic in an earlier writer -- this writer still owns the on-disk state.
pub(crate) fn lock_install_record() -> MutexGuard<'static, ()> {
    INSTALL_RECORD_LOCK
        .lock()
        .expect("plugins install lock poisoned")
}

/// The record file path under a plugins root.
pub fn installed_path(root: &Path) -> PathBuf {
    root.join(INSTALLED_FILE_NAME)
}

/// Read the install record. A missing file is the empty install; every other
/// failure (unreadable, invalid JSON, unsupported format version) is a typed
/// [`PluginError::RecordCorrupt`] the caller surfaces instead of guessing.
pub fn read_installed(root: &Path) -> Result<InstalledPlugins, PluginError> {
    // The empty-root sentinel (the `TurnInputs::empty` test posture): a
    // relative join would read the process CWD's file, so it means "no
    // plugins root" and reads as the empty install.
    if root.as_os_str().is_empty() {
        return Ok(InstalledPlugins::empty());
    }
    let path = installed_path(root);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(InstalledPlugins::empty()),
        // A read failure is not necessarily corruption (a permission problem
        // or a transient sharing violation); keep it distinct so the page does
        // not offer to reset a record it may be able to read on retry.
        Err(e) => {
            return Err(PluginError::FileFailure(format!(
                "cannot read `{}`: {e}",
                path.display()
            )))
        }
    };
    let file: InstalledPlugins = serde_json::from_str(&text).map_err(|e| {
        PluginError::RecordCorrupt(format!(
            "`{}` is not valid plugin JSON: {e}",
            path.display()
        ))
    })?;
    if file.format_version != INSTALLED_FORMAT_VERSION {
        return Err(PluginError::RecordUnsupportedVersion(format!(
            "`{}` has unsupported format_version {} (this build reads {})",
            path.display(),
            file.format_version,
            INSTALLED_FORMAT_VERSION
        )));
    }
    Ok(file)
}

/// Flip one record's master switch (ADR-0161 Decision 13). A missing id is a
/// no-op -- another window may have uninstalled the plugin between the
/// listing read and the toggle; the caller re-reads the listing either way.
/// A corrupt record stays a typed refusal: the toggle never overwrites state
/// it could not read.
pub fn set_plugin_enabled(root: &Path, id: &str, enabled: bool) -> Result<(), PluginError> {
    let _guard = lock_install_record();
    let mut file = read_installed(root)?;
    match file.plugins.iter_mut().find(|plugin| plugin.id == id) {
        Some(record) if record.enabled != enabled => {
            record.enabled = enabled;
            write_installed(root, &file)?;
        }
        Some(_) => {}
        None => log::warn!(
            target: "plugins",
            "enable toggle: no installed plugin with id `{id}`"
        ),
    }
    Ok(())
}

/// Write the install record atomically, creating the plugins root first.
pub fn write_installed(root: &Path, file: &InstalledPlugins) -> Result<(), PluginError> {
    fs::create_dir_all(root).map_err(|e| {
        PluginError::FileFailure(format!(
            "create plugins root `{}` failed: {e}",
            root.display()
        ))
    })?;
    let json = serde_json::to_string_pretty(file)
        .map_err(|e| PluginError::FileFailure(format!("serialize plugin record failed: {e}")))?;
    write_str_atomic(&installed_path(root), &json, WritePerms::Default)
        .map_err(|e| PluginError::FileFailure(format!("write plugin record failed: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_record_reads_as_the_empty_install() {
        let tmp = tempfile::tempdir().unwrap();
        let file = read_installed(tmp.path()).expect("missing is empty");
        assert!(file.plugins.is_empty());
        assert_eq!(file.format_version, INSTALLED_FORMAT_VERSION);
    }

    #[test]
    fn corrupt_record_is_a_typed_refusal_not_an_empty_install() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(installed_path(tmp.path()), "{ not json").unwrap();
        assert!(matches!(
            read_installed(tmp.path()),
            Err(PluginError::RecordCorrupt(_))
        ));
        // An unknown format version is a distinct typed refusal (issue #1761)
        // so the page can offer the reset action instead of "corrupt".
        fs::write(
            installed_path(tmp.path()),
            r#"{"format_version": 99, "plugins": []}"#,
        )
        .unwrap();
        assert!(matches!(
            read_installed(tmp.path()),
            Err(PluginError::RecordUnsupportedVersion(_))
        ));
    }

    #[test]
    fn write_then_read_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let file = InstalledPlugins::empty();
        write_installed(tmp.path(), &file).expect("write");
        assert_eq!(read_installed(tmp.path()).unwrap(), file);
    }

    /// The record shape a toggle test needs: id + the master switch, with
    /// every other field populated -- a Github source, a skill, and an MCP
    /// server -- so the round-trip pins component-field preservation, not
    /// just the switch flip over defaults.
    fn record(id: &str, enabled: bool) -> super::super::model::PluginRecord {
        super::super::model::PluginRecord {
            id: id.into(),
            slug: id.into(),
            display_name: id.into(),
            source: super::super::model::PluginSource::Github(
                super::super::model::PluginGithubSource {
                    owner: "toptopworks".into(),
                    repo: "data-tools".into(),
                    git_ref: Some("v1".into()),
                    subdir: Some("pkg".into()),
                    commit: "abc123".into(),
                },
            ),
            version: "0.1.0".into(),
            active_version: "0.1.0".into(),
            components: super::super::model::PluginComponents {
                skills: vec![super::super::model::PluginSkillComponent {
                    name: "sql-coach".into(),
                    description: "Coach SQL.".into(),
                    digest: "skill-digest".into(),
                }],
                mcp_servers: vec![super::super::model::PluginMcpComponent {
                    declared_name: "github".into(),
                    server_id: crate::mcp::config::McpServerId("srv-1".into()),
                    declaration: None,
                    resolved: None,
                }],
            },
            enabled,
            content_digest: "package-digest".into(),
            previous: None,
        }
    }

    #[test]
    fn set_plugin_enabled_flips_one_record_and_persists() {
        // ADR-0161 Decision 13: the toggle is a record write, not a runtime
        // flag -- a fresh read (the restart) sees the same state, and the
        // sibling plugin keeps its own switch. The populated fixture pins
        // preservation: a disable-then-enable cycle must return the record
        // exactly as it started, every component field included.
        let tmp = tempfile::tempdir().unwrap();
        let mut file = InstalledPlugins::empty();
        file.plugins.push(record("one", true));
        file.plugins.push(record("two", true));
        write_installed(tmp.path(), &file).unwrap();
        let before = file.plugins[0].clone();

        set_plugin_enabled(tmp.path(), "one", false).expect("disable");

        let fresh = read_installed(tmp.path()).unwrap();
        assert!(!fresh.plugins[0].enabled, "the flip survives the restart");
        assert!(fresh.plugins[1].enabled, "the sibling is untouched");

        set_plugin_enabled(tmp.path(), "one", true).expect("re-enable");
        assert_eq!(
            read_installed(tmp.path()).unwrap().plugins[0],
            before,
            "the round-trip preserves every component field"
        );
    }

    #[test]
    fn set_plugin_enabled_on_a_missing_id_is_a_no_op() {
        // A stale listing (another window uninstalled) must not error the
        // toggle or invent a record.
        let tmp = tempfile::tempdir().unwrap();
        let mut file = InstalledPlugins::empty();
        file.plugins.push(record("one", true));
        write_installed(tmp.path(), &file).unwrap();

        set_plugin_enabled(tmp.path(), "gone", false).expect("no-op");
        assert_eq!(read_installed(tmp.path()).unwrap(), file);
    }
}
