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

use crate::persistence::io::{write_str_atomic, WritePerms};

use super::model::{InstalledPlugins, PluginError, INSTALLED_FILE_NAME, INSTALLED_FORMAT_VERSION};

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
        Err(e) => {
            return Err(PluginError::RecordCorrupt(format!(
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
        return Err(PluginError::RecordCorrupt(format!(
            "`{}` has unsupported format_version {} (this build reads {})",
            path.display(),
            file.format_version,
            INSTALLED_FORMAT_VERSION
        )));
    }
    Ok(file)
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
        // An unknown format version is equally refused.
        fs::write(
            installed_path(tmp.path()),
            r#"{"format_version": 99, "plugins": []}"#,
        )
        .unwrap();
        assert!(matches!(
            read_installed(tmp.path()),
            Err(PluginError::RecordCorrupt(_))
        ));
    }

    #[test]
    fn write_then_read_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let file = InstalledPlugins::empty();
        write_installed(tmp.path(), &file).expect("write");
        assert_eq!(read_installed(tmp.path()).unwrap(), file);
    }
}
