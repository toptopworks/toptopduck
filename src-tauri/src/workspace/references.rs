//! Workspace reference candidates for the composer "@" picker (ADR-0160 D4).
//!
//! The picker names non-data files and directories inside the bound workspace
//! as free text; the path is consumed by the workspace read tools (`read` /
//! `grep` / `glob`, ADR-0137), never ingested. The domain rules mirror the
//! discovery walk where they overlap -- hidden directories and build/VCS
//! trees are pruned, symlinks are never followed, and the 10 MB read ceiling
//! applies -- with two deliberate differences: hidden FILES are listed (the
//! user may want to name a `.env`) while hidden directories are not
//! traversed, and the binary check sniffs only the first 8 KB instead of
//! scanning the whole file.
//! Data formats stay on the composer's "+" ingest path (ADR-0157), so they
//! never appear here.

use std::path::Path;

use serde::Serialize;

use crate::session::workspace_tools::discovery::{EXCLUDED_DIRS, FILE_MAX_BYTES};

/// Data formats belong to the composer's "+" ingest channel (ADR-0157), not
/// the "@" reference channel.
const DATA_EXTENSIONS: &[&str] = &["csv", "parquet", "json", "jsonl", "ndjson", "xlsx", "xls"];

/// How many leading bytes are sniffed for a NUL to classify a file binary --
/// the same NUL criterion `grep` / `read` apply to the whole file,
/// approximated on a prefix without loading it all.
const BINARY_SNIFF_BYTES: usize = 8 * 1024;

/// Hard cap on the requested limit: the picker asks for a few dozen rows; a
/// caller cannot ask for the whole tree.
const MAX_LIMIT: usize = 200;

/// One composer "@" candidate. Paths are workspace-relative with `/`
/// separators -- the exact spelling the model-facing read tools consume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceReferenceRow {
    pub path: String,
    /// The final path segment (the picker's name column).
    pub name: String,
    pub is_dir: bool,
}

/// List reference candidates under `root`.
///
/// An empty `query` lists the root's direct children; a non-empty one walks
/// the tree and keeps every matching file and directory. Match quality ranks
/// basename-exact, basename-prefix, basename-substring, then path-substring;
/// directories break ties ahead of files, then names sort lexicographically.
pub fn search(
    root: &Path,
    query: &str,
    limit: usize,
) -> Result<Vec<WorkspaceReferenceRow>, String> {
    if !root.is_dir() {
        return Err(format!(
            "cannot read the workspace `{}`: not a directory",
            root.display()
        ));
    }
    // The root must open (the discovery walk's contract): a listing
    // failure on the root itself is an error, never an empty result that
    // reads as "no files here".
    std::fs::read_dir(root)
        .map_err(|e| format!("cannot read the workspace `{}`: {e}", root.display()))?;
    let query = query.trim().to_lowercase();
    let mut rows = Vec::new();
    // None = the empty-query face: direct children only, no recursion.
    let filter = if query.is_empty() {
        None
    } else {
        Some(query.as_str())
    };
    visit(root, "", filter, &mut rows);
    rows.sort_by(|a, b| {
        rank(a, &query)
            .cmp(&rank(b, &query))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    rows.truncate(limit.min(MAX_LIMIT));
    Ok(rows)
}

/// One traversal for both faces. `filter` is None for the empty-query face
/// (the root's direct children, no recursion) and Some(query) for the query
/// face (match the workspace-relative spelling, recurse into directories).
fn visit(dir: &Path, prefix: &str, filter: Option<&str>, out: &mut Vec<WorkspaceReferenceRow>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let matches = || filter.is_none_or(|query| matches_query(&rel, query));
        if file_type.is_dir() {
            if is_hidden(&name) || is_excluded_dir(&name) {
                continue;
            }
            if matches() {
                out.push(WorkspaceReferenceRow {
                    path: rel.clone(),
                    name: name.clone(),
                    is_dir: true,
                });
            }
            if filter.is_some() {
                visit(&entry.path(), &rel, filter, out);
            }
        } else if is_reference_file(&entry, &name) && matches() {
            out.push(WorkspaceReferenceRow {
                path: rel,
                name,
                is_dir: false,
            });
        }
    }
}

/// A file the picker may name: non-data, within the read ceiling, and
/// text-looking by the 8 KB NUL sniff. The sniff is a prefix approximation,
/// not parity -- `read` and `grep` scan the whole file, so a NUL past the
/// window is still listed here and refused there (a graceful degrade).
fn is_reference_file(entry: &std::fs::DirEntry, name: &str) -> bool {
    if is_data_file(name) {
        return false;
    }
    let Ok(metadata) = entry.metadata() else {
        return false;
    };
    if !metadata.is_file() || metadata.len() > FILE_MAX_BYTES {
        return false;
    }
    !is_binary(&entry.path())
}

fn is_data_file(name: &str) -> bool {
    name.rsplit_once('.')
        .map(|(_, ext)| DATA_EXTENSIONS.contains(&ext.to_lowercase().as_str()))
        .unwrap_or(false)
}

fn is_binary(path: &Path) -> bool {
    use std::io::Read;
    // Unreadable files are not viable candidates either.
    let Ok(mut file) = std::fs::File::open(path) else {
        return true;
    };
    let mut buf = [0u8; BINARY_SNIFF_BYTES];
    match file.read(&mut buf) {
        Ok(n) => buf[..n].contains(&0),
        Err(_) => true,
    }
}

fn matches_query(rel: &str, query: &str) -> bool {
    rel.to_lowercase().contains(query)
}

/// Match quality tier + directory weighting. Lower sorts first.
fn rank(row: &WorkspaceReferenceRow, query: &str) -> (u8, u8) {
    let name = row.name.to_lowercase();
    let tier = if query.is_empty() || name == query {
        0
    } else if name.starts_with(query) {
        1
    } else if name.contains(query) {
        2
    } else {
        3
    };
    (tier, u8::from(!row.is_dir))
}

fn is_hidden(name: &str) -> bool {
    // `.toptopduck` (the session-state tree living beside the workspace) is
    // hidden by the same rule.
    name.starts_with('.')
}

fn is_excluded_dir(name: &str) -> bool {
    EXCLUDED_DIRS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn ws() -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        (dir, root)
    }

    fn paths(rows: &[WorkspaceReferenceRow]) -> Vec<&str> {
        rows.iter().map(|row| row.path.as_str()).collect()
    }

    #[test]
    fn empty_query_lists_direct_children_with_directories_first() {
        let (_dir, root) = ws();
        std::fs::write(root.join("notes.md"), "x").unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "x").unwrap();

        let rows = search(&root, "", 50).unwrap();
        assert_eq!(paths(&rows), vec!["src", "notes.md"]);
    }

    #[test]
    fn data_formats_hidden_dirs_and_build_dirs_are_excluded_hidden_files_listed() {
        let (_dir, root) = ws();
        std::fs::write(root.join("data.csv"), "a,b").unwrap();
        std::fs::write(root.join("DATA.CSV"), "a,b").unwrap();
        std::fs::write(root.join(".env"), "x").unwrap();
        std::fs::create_dir(root.join(".hidden")).unwrap();
        std::fs::write(root.join(".hidden/inside.txt"), "x").unwrap();
        std::fs::create_dir(root.join("node_modules")).unwrap();
        std::fs::create_dir(root.join(".toptopduck")).unwrap();
        std::fs::write(root.join("keep.txt"), "x").unwrap();

        let rows = search(&root, "", 50).unwrap();
        assert_eq!(paths(&rows), vec![".env", "keep.txt"]);
    }

    #[test]
    fn recursive_query_matches_path_segments() {
        let (_dir, root) = ws();
        std::fs::create_dir_all(root.join("src/components")).unwrap();
        std::fs::write(root.join("src/components/Panel.tsx"), "x").unwrap();
        std::fs::write(root.join("src/lib.rs"), "x").unwrap();

        let rows = search(&root, "comp", 50).unwrap();
        assert_eq!(
            paths(&rows),
            vec!["src/components", "src/components/Panel.tsx"]
        );
    }

    #[test]
    fn recursive_query_applies_the_same_exclusions_as_the_direct_face() {
        let (_dir, root) = ws();
        std::fs::create_dir_all(root.join("src/node_modules")).unwrap();
        std::fs::write(root.join("src/node_modules/dep.js"), "x").unwrap();
        std::fs::create_dir(root.join("src/.git")).unwrap();
        std::fs::write(root.join("src/.git/HEAD"), "x").unwrap();
        std::fs::write(root.join("src/data.csv"), "a,b").unwrap();
        std::fs::write(root.join("src/bin.dat"), [0u8, 1]).unwrap();
        std::fs::write(root.join("src/keep.txt"), "x").unwrap();
        std::fs::write(root.join("src/.env"), "x").unwrap();

        let rows = search(&root, "src", 50).unwrap();
        assert_eq!(paths(&rows), vec!["src", "src/.env", "src/keep.txt"]);
    }

    #[test]
    fn ranking_prefers_exact_then_prefix_then_contains_and_dirs_break_ties() {
        let (_dir, root) = ws();
        std::fs::create_dir(root.join("mail")).unwrap();
        std::fs::write(root.join("mail.txt"), "x").unwrap();
        std::fs::write(root.join("mailer.txt"), "x").unwrap();
        std::fs::write(root.join("email.txt"), "x").unwrap();

        let rows = search(&root, "mail", 50).unwrap();
        assert_eq!(
            paths(&rows),
            vec!["mail", "mail.txt", "mailer.txt", "email.txt"]
        );
    }

    #[test]
    fn binary_and_oversized_files_are_skipped() {
        let (_dir, root) = ws();
        std::fs::write(root.join("bin.dat"), [0u8, 1, 2]).unwrap();
        let big = std::fs::File::create(root.join("big.txt")).unwrap();
        big.set_len(FILE_MAX_BYTES + 1).unwrap();
        std::fs::write(root.join("ok.txt"), "x").unwrap();

        let rows = search(&root, "", 50).unwrap();
        assert_eq!(paths(&rows), vec!["ok.txt"]);
    }

    #[test]
    fn limit_truncates_after_ranking() {
        let (_dir, root) = ws();
        // The exact basename wins the ranking, so the cap keeps it.
        std::fs::write(root.join("target"), "x").unwrap();
        std::fs::write(root.join("target-extra.txt"), "x").unwrap();
        std::fs::write(root.join("unrelated.txt"), "x").unwrap();

        let rows = search(&root, "target", 1).unwrap();
        assert_eq!(paths(&rows), vec!["target"]);
    }

    #[test]
    fn a_missing_root_is_an_error() {
        let err = search(
            std::path::Path::new("definitely-missing-workspace-xyz"),
            "",
            10,
        );
        assert!(err.is_err(), "a missing root must not read as empty");
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_root_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, root) = ws();
        std::fs::write(root.join("keep.txt"), "x").unwrap();
        let perm = std::fs::metadata(&root).unwrap().permissions();
        std::fs::set_permissions(&root, PermissionsExt::from_mode(0o000)).unwrap();
        let err = search(&root, "", 10);
        // Restore before the assert so TempDir cleanup can still delete.
        std::fs::set_permissions(&root, perm).unwrap();
        assert!(err.is_err(), "an unreadable root must not read as empty");
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_never_listed() {
        let (_dir, root) = ws();
        let outside = TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.txt"), root.join("link.txt"))
            .unwrap();

        let rows = search(&root, "", 50).unwrap();
        assert!(rows.is_empty(), "{rows:?}");
    }
}
