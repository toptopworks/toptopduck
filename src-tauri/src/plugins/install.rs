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

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::format::{detect, DetectedSource, SourceFormat};
use super::model::{
    normalize_slug, validate_slug, InstallReport, PluginComponents, PluginError, PluginPreview,
    PluginPreviewSkill, PluginRecord, PluginSkillComponent, PluginSource, SkippedPluginSkill,
    INITIAL_VERSION,
};
use super::store::{read_installed, write_installed};
use crate::skills::model::{
    validate_body, validate_description, validate_skill_name, Acquired, SkillEntry, SkillPluginRef,
    SkippedSkill,
};
use crate::skills::registry::is_linked;
use crate::skills::{frontmatter, registry};

/// Recursion depth cap for the package copy; a runaway tree fails instead of
/// overflowing the stack.
const COPY_DEPTH_CAP: usize = 32;

/// Serializes the installed-record read-modify-write. The local-dir command
/// runs on the main thread while the GitHub commands run on the blocking
/// pool, so the writers can overlap; this lock keeps one writer at a time
/// for every caller (the #1759 update path included), the same shape as
/// SAVE_ENTRY_LOCK in persistence::memory.
static INSTALL_RECORD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        unsupported: detected.unsupported,
        conflicts: duplicate_names(&children),
    })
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
) -> Result<InstallReport, PluginError> {
    install_materialized(
        plugins_root,
        source,
        PluginSource::Local(source.to_string_lossy().into_owned()),
        None,
        name,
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
) -> Result<InstallReport, PluginError> {
    let _install_guard = INSTALL_RECORD_LOCK
        .lock()
        .expect("plugins install lock poisoned");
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
            Ok(skill) => installable.push((child.path, skill)),
            Err(reason) => skipped.push(SkippedPluginSkill {
                dir: child.dir,
                reason,
            }),
        }
    }
    if installable.is_empty() {
        let detail = if skipped.is_empty() {
            "no skill directories were found in the plugin source".to_string()
        } else {
            skipped
                .iter()
                .map(|s| format!("{}: {}", s.dir, s.reason))
                .collect::<Vec<_>>()
                .join("; ")
        };
        return Err(PluginError::NoSkills(detail));
    }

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

    // Stage a sibling directory, then rename it into the version slot. The
    // rename is the only "switch"; a failure removes the staged copy.
    let id = uuid::Uuid::new_v4().to_string();
    let staging = plugins_root.join(format!(".staging-{id}"));
    let staging_skills = staging.join("skills");
    if let Err(e) = fs::create_dir_all(&staging_skills) {
        let _ = fs::remove_dir_all(&staging);
        return Err(fs_failure("create plugin staging dir", &staging, e));
    }
    for (source_skill, skill) in &installable {
        let target = staging_skills.join(&skill.name);
        if let Err(e) = copy_dir_rejecting_links(source_skill, &target, 0) {
            let _ = fs::remove_dir_all(&staging);
            return Err(PluginError::FileFailure(format!(
                "copy skill `{}` from `{}` failed: {e}",
                skill.name,
                source_skill.display()
            )));
        }
    }

    let plugin_dir = plugins_root.join(&id);
    let versions_dir = plugin_dir.join("versions");
    if let Err(e) = fs::create_dir_all(&versions_dir) {
        let _ = fs::remove_dir_all(&staging);
        return Err(fs_failure("create plugin versions dir", &versions_dir, e));
    }
    let final_dir = versions_dir.join(&version);
    if let Err(e) = fs::rename(&staging, &final_dir) {
        let _ = fs::remove_dir_all(&staging);
        let _ = fs::remove_dir_all(&plugin_dir);
        return Err(fs_failure(
            "move plugin staging into its version slot",
            &final_dir,
            e,
        ));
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
                .map(|(_, skill)| PluginSkillComponent {
                    name: skill.name.clone(),
                    description: skill.description.clone(),
                })
                .collect(),
        },
        enabled: true,
    };
    installed.plugins.push(record.clone());
    if let Err(e) = write_installed(plugins_root, &installed) {
        // The record did not land: the version directory must not either.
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
fn skills_dir(plugins_root: &Path, record: &PluginRecord) -> std::path::PathBuf {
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
                    entry.id = format!("{}:{}", record.slug, component.name);
                    entry.acquired = Acquired::Plugin;
                    entry.link_target = Some(skill_dir.to_string_lossy().into_owned());
                    entry.plugin = Some(SkillPluginRef {
                        id: record.id.clone(),
                        slug: record.slug.clone(),
                        display_name: record.display_name.clone(),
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
                        dir: format!("{}:{}", record.slug, component.name),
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

/// Recursively copy a skill directory into the staging tree, REFUSING any
/// symlink / junction (ADR-0161 Decision 3: every component file must resolve
/// inside the plugin root). Unlike the loose-import copy, which follows links
/// by design, a package source must be self-contained -- following a link
/// would pull content from outside the picked folder into app data.
fn copy_dir_rejecting_links(src: &Path, dst: &Path, depth: usize) -> Result<(), String> {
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
            install_local_dir(plugins.path(), source.path(), Some("Data Tools")).expect("install");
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

        let report =
            install_local_dir(plugins.path(), source.path(), Some("tools")).expect("install");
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

        match install_local_dir(plugins.path(), source.path(), Some("tools")) {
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
        install_local_dir(plugins.path(), source.path(), Some("tools")).expect("first install");

        assert!(matches!(
            install_local_dir(plugins.path(), source.path(), Some("Tools")),
            Err(PluginError::SlugConflict(slug)) if slug == "tools"
        ));
        assert!(matches!(
            install_local_dir(plugins.path(), source.path(), Some("技能")),
            Err(PluginError::InvalidSlug(_))
        ));
    }

    #[test]
    fn empty_source_is_refused() {
        let source = tempfile::tempdir().unwrap();
        let plugins = tempfile::tempdir().unwrap();
        assert!(matches!(
            install_local_dir(plugins.path(), source.path(), Some("tools")),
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

        match install_local_dir(plugins.path(), source.path(), Some("tools")) {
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

        let report =
            install_local_dir(plugins.path(), source.path(), Some("tools")).expect("install");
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

        let result = install_local_dir(plugins.path(), source.path(), Some("tools"));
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
            install_local_dir(plugins.path(), source.path(), Some("data-tools")).expect("install");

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
        install_local_dir(plugins.path(), source.path(), Some("data-tools")).expect("install");
        let mut installed = read_installed(plugins.path()).unwrap();
        installed.plugins[0].enabled = false;
        write_installed(plugins.path(), &installed).unwrap();

        let scan = list_plugin_skills(plugins.path());
        assert!(!scan.skills[0].enabled);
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

        let report = install_local_dir(plugins.path(), source.path(), None).expect("install");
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
            install_local_dir(plugins.path(), source.path(), Some("My Tools")).expect("install");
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

        let report = install_local_dir(plugins.path(), source.path(), None).expect("install");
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
        let report = install_local_dir(plugins.path(), source.path(), None).expect("install");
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
            install_local_dir(plugins.path(), source.path(), Some("tools")),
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
            install_local_dir(plugins.path(), source.path(), Some("tools")),
            Err(PluginError::InvalidManifest(_))
        ));
        assert!(read_installed(plugins.path()).unwrap().plugins.is_empty());
    }

    #[test]
    fn a_manifest_without_a_skills_directory_is_refused() {
        let source = tempfile::tempdir().unwrap();
        put_manifest(source.path(), ".claude-plugin/plugin.json", CLAUDE_MANIFEST);
        let plugins = tempfile::tempdir().unwrap();

        match install_local_dir(plugins.path(), source.path(), Some("tools")) {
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

        let report = install_local_dir(plugins.path(), source.path(), None).expect("install");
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
            install_local_dir(plugins.path(), source.path(), Some("tools")),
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
            install_local_dir(plugins.path(), source.path(), Some("tools")),
            Err(PluginError::InvalidManifest(_))
        ));
        assert!(read_installed(plugins.path()).unwrap().plugins.is_empty());
        assert_eq!(fs::read_dir(plugins.path()).unwrap().count(), 0);
    }
}
