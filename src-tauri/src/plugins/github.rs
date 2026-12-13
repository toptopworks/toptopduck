//! GitHub public-repository source (issue #1756, ADR-0161 Decision 3): URL
//! parsing, archive fetch, and extraction into a temporary directory.
//!
//! The extracted tree is just another local source: format detection, the
//! skill scan, and the whole-package copy all run through [`super::install`],
//! so every source shares one materialization path. The temporary directory
//! lives only for the command's scope -- the record stores the repository
//! coordinates, never the temporary path.
//!
//! Network posture rides the shared egress client ([`crate::egress`]): the
//! same proxy overlay and redirect-off policy as every other outbound face.
//! Resolution is two requests: the commits API (`Accept:
//! application/vnd.github.sha`) pins the ref to a commit SHA, then codeload
//! serves the tarball for that SHA, so the materialized files always match the
//! recorded commit. No login is involved; GitHub's anonymous quota applies to
//! the resolution call only.
//!
//! Archive extraction is the trust boundary: absolute paths, `..` components,
//! symlinks / hard links, unknown entry types, and oversized payloads are all
//! refused before anything lands under the temporary root (ADR-0161
//! Decision 3).

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use super::install::{install_materialized, preview_materialized};
use super::model::{InstallReport, PluginError, PluginGithubSource, PluginPreview, PluginSource};

/// The GitHub REST base for commit resolution.
const API_BASE: &str = "https://api.github.com";
/// The archive host (no API rate limit, no login).
const CODELOAD_BASE: &str = "https://codeload.github.com";
/// GitHub requires a non-empty User-Agent on API requests.
const USER_AGENT: &str = concat!("toptopduck/", env!("CARGO_PKG_VERSION"));
/// Total timeout for a resolution request.
const API_TIMEOUT: Duration = Duration::from_secs(60);
/// Total timeout for the archive download (covers slow networks).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// Ceiling for the downloaded `.tar.gz` payload.
const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
/// Ceiling for the extracted byte total (decompression-bomb guard).
const MAX_EXTRACTED_BYTES: u64 = 256 * 1024 * 1024;
/// The ref used when the user leaves the field empty: GitHub resolves `HEAD`
/// to the repository's default branch.
const DEFAULT_REF: &str = "HEAD";

/// A parsed GitHub source: repository coordinates plus the optional ref and
/// subdirectory. Construct through [`parse_source`] -- it validates every
/// part before any request is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubSpec {
    pub owner: String,
    pub repo: String,
    pub git_ref: Option<String>,
    pub subdir: Option<String>,
}

/// Parse the user's install input into a validated spec. The URL must be
/// `https://github.com/<owner>/<repo>` (an optional trailing slash / `.git`
/// and the `www.` host are accepted). A copied `/tree/<ref>/<subdir>` URL is
/// accepted too and supplies the ref / subdirectory when those inputs are
/// empty. The split is the first segment after `tree/` for the ref; a ref
/// that itself contains slashes must use the separate inputs.
pub fn parse_source(url: &str, git_ref: &str, subdir: &str) -> Result<GithubSpec, PluginError> {
    let parsed = parse_repo_url(url)?;
    let git_ref = {
        let trimmed = git_ref.trim();
        if trimmed.is_empty() {
            parsed.git_ref
        } else {
            Some(trimmed.to_string())
        }
    };
    let subdir = {
        let trimmed = subdir.trim().trim_matches('/');
        if trimmed.is_empty() {
            parsed.subdir
        } else {
            Some(trimmed.to_string())
        }
    };
    if let Some(ref git_ref) = git_ref {
        validate_ref(git_ref)?;
    }
    if let Some(ref subdir) = subdir {
        validate_subdir(subdir)?;
    }
    Ok(GithubSpec {
        owner: parsed.owner,
        repo: parsed.repo,
        git_ref,
        subdir,
    })
}

struct ParsedRepoUrl {
    owner: String,
    repo: String,
    git_ref: Option<String>,
    subdir: Option<String>,
}

fn parse_repo_url(raw: &str) -> Result<ParsedRepoUrl, PluginError> {
    let raw = raw.trim();
    let rest = raw
        .strip_prefix("https://github.com/")
        .or_else(|| raw.strip_prefix("https://www.github.com/"))
        .ok_or_else(|| invalid_url(raw, "expected https://github.com/<owner>/<repo>"))?;
    let rest = rest.trim_end_matches('/');
    let mut parts = rest.split('/');
    let owner = parts.next().unwrap_or_default();
    let repo = parts.next().unwrap_or_default();
    let mut path = parts.collect::<Vec<_>>();
    let mut git_ref = None;
    let mut subdir = None;
    if !path.is_empty() {
        if path[0] != "tree" || path.len() < 2 {
            return Err(invalid_url(
                raw,
                "expected <owner>/<repo> or <owner>/<repo>/tree/<ref>/<subdir>",
            ));
        }
        git_ref = Some(path[1].to_string());
        path.drain(..2);
        if !path.is_empty() {
            subdir = Some(path.join("/"));
        }
    }
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if owner.is_empty() || repo.is_empty() {
        return Err(invalid_url(
            raw,
            "expected <owner>/<repo> (or <owner>/<repo>/tree/<ref>/<subdir>)",
        ));
    }
    validate_name(owner, raw, "owner")?;
    validate_name(repo, raw, "repository")?;
    Ok(ParsedRepoUrl {
        owner: owner.to_string(),
        repo: repo.to_string(),
        git_ref,
        subdir,
    })
}

fn validate_name(name: &str, raw: &str, label: &str) -> Result<(), PluginError> {
    let valid = !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if valid {
        Ok(())
    } else {
        Err(invalid_url(
            raw,
            &format!("the {label} name is not a valid GitHub name"),
        ))
    }
}

fn validate_ref(git_ref: &str) -> Result<(), PluginError> {
    if git_ref.len() > 255
        || git_ref
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        || git_ref
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '?' | '#' | '%'))
    {
        return Err(PluginError::InvalidGithubSource(format!(
            "`{git_ref}` is not a usable branch, tag, or commit"
        )));
    }
    Ok(())
}

fn validate_subdir(subdir: &str) -> Result<(), PluginError> {
    if subdir
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        || subdir
            .chars()
            .any(|c| c.is_control() || matches!(c, '\\' | ':' | '?' | '#'))
    {
        return Err(PluginError::InvalidGithubSource(format!(
            "`{subdir}` is not a usable subdirectory"
        )));
    }
    Ok(())
}

fn invalid_url(raw: &str, detail: &str) -> PluginError {
    PluginError::InvalidGithubSource(format!("`{raw}`: {detail}"))
}

/// Preview a GitHub source: fetch to a temporary directory, then run the
/// same preview the local-directory path runs. The repository name seeds the
/// default display name (the extraction directory is `repo-<sha>`).
pub fn preview_github(
    url: &str,
    git_ref: &str,
    subdir: &str,
) -> Result<PluginPreview, PluginError> {
    let spec = parse_source(url, git_ref, subdir)?;
    let temp = tempfile::tempdir().map_err(|e| {
        PluginError::FileFailure(format!("cannot create a temporary directory: {e}"))
    })?;
    let (root, _commit) = fetch_to(&spec, temp.path())?;
    preview_materialized(&root, Some(&spec.repo))
}

/// Install a GitHub source as one plugin. The record carries the repository
/// coordinates plus the resolved commit SHA; the temporary extraction tree is
/// gone once the copy completes.
pub fn install_github(
    plugins_root: &Path,
    url: &str,
    git_ref: &str,
    subdir: &str,
    name: Option<&str>,
    live: &crate::provider::live_config::LiveProviderConfig,
    env_reads: &[crate::plugins::model::PluginMcpHostRead],
) -> Result<InstallReport, PluginError> {
    let spec = parse_source(url, git_ref, subdir)?;
    let temp = tempfile::tempdir().map_err(|e| {
        PluginError::FileFailure(format!("cannot create a temporary directory: {e}"))
    })?;
    let (root, commit) = fetch_to(&spec, temp.path())?;
    let origin = PluginSource::Github(PluginGithubSource {
        owner: spec.owner.clone(),
        repo: spec.repo.clone(),
        git_ref: spec.git_ref.clone(),
        subdir: spec.subdir.clone(),
        commit,
    });
    install_materialized(
        plugins_root,
        &root,
        origin,
        Some(&spec.repo),
        name,
        live,
        env_reads,
    )
}

/// Fetch the spec into `dest` and return the plugin root (the single extracted
/// top directory, narrowed by the subdirectory) plus the resolved commit SHA.
pub(crate) fn fetch_to(spec: &GithubSpec, dest: &Path) -> Result<(PathBuf, String), PluginError> {
    let client = crate::egress::blocking_client().map_err(|e| {
        PluginError::GithubUnreachable(format!("cannot build the HTTP client: {e}"))
    })?;
    let commit = resolve_commit(&client, spec, API_BASE)?;
    let bytes = download_archive(&client, &spec.owner, &spec.repo, &commit, CODELOAD_BASE)?;
    let root = extract_archive(&bytes, dest)?;
    let root = resolve_subdir(&root, spec.subdir.as_deref())?;
    Ok((root, commit))
}

/// Resolve the requested ref to a commit SHA through the commits API. A 404
/// conflates "missing repository" and "missing ref" (and private repos, which
/// anonymous requests cannot see), so the error path probes the repository
/// once to pick the honest kind.
fn resolve_commit(
    client: &reqwest::blocking::Client,
    spec: &GithubSpec,
    api_base: &str,
) -> Result<String, PluginError> {
    let git_ref = spec.git_ref.as_deref().unwrap_or(DEFAULT_REF);
    let url = commits_url(api_base, &spec.owner, &spec.repo, git_ref)?;
    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::ACCEPT, "application/vnd.github.sha")
        .timeout(API_TIMEOUT)
        .send()
        .map_err(|e| PluginError::GithubUnreachable(format!("request to GitHub failed: {e}")))?;
    let status = response.status();
    if status.is_success() {
        let body = response.text().map_err(|e| {
            PluginError::GithubUnreachable(format!("cannot read GitHub's reply: {e}"))
        })?;
        return validate_sha(body.trim());
    }
    if status.as_u16() == 404 {
        if spec.git_ref.is_some() && repo_exists(client, &spec.owner, &spec.repo, api_base)? {
            return Err(PluginError::RefNotFound(git_ref.to_string()));
        }
        return Err(PluginError::GithubUnreachable(format!(
            "repository `{}/{}` was not found or is not public",
            spec.owner, spec.repo
        )));
    }
    if status.as_u16() == 422 && spec.git_ref.is_some() {
        // GitHub answers an unknown branch / tag / commit with 422 ("No commit
        // found for SHA"), not 404; the repository itself resolved, so the ref
        // is the missing piece.
        return Err(PluginError::RefNotFound(git_ref.to_string()));
    }
    if status.as_u16() == 403 || status.as_u16() == 429 {
        return Err(PluginError::GithubUnreachable(
            "GitHub's anonymous API limit was reached; try again later".into(),
        ));
    }
    Err(PluginError::GithubUnreachable(format!(
        "GitHub returned HTTP {status}"
    )))
}

/// Build the commits URL, pushing the ref as path segments so slashes in
/// branch names survive and every segment is percent-encoded.
fn commits_url(
    api_base: &str,
    owner: &str,
    repo: &str,
    git_ref: &str,
) -> Result<reqwest::Url, PluginError> {
    let mut url = reqwest::Url::parse(&format!("{api_base}/repos/{owner}/{repo}/commits"))
        .map_err(|e| {
            PluginError::InvalidGithubSource(format!("cannot build the GitHub API URL: {e}"))
        })?;
    {
        let mut segments = url.path_segments_mut().map_err(|_| {
            PluginError::InvalidGithubSource("cannot build the GitHub API URL".into())
        })?;
        for segment in git_ref.split('/') {
            segments.push(segment);
        }
    }
    Ok(url)
}

fn repo_exists(
    client: &reqwest::blocking::Client,
    owner: &str,
    repo: &str,
    api_base: &str,
) -> Result<bool, PluginError> {
    let url = format!("{api_base}/repos/{owner}/{repo}");
    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .timeout(API_TIMEOUT)
        .send()
        .map_err(|e| PluginError::GithubUnreachable(format!("request to GitHub failed: {e}")))?;
    let status = response.status();
    if status.is_success() {
        Ok(true)
    } else if status.as_u16() == 404 {
        Ok(false)
    } else {
        Err(PluginError::GithubUnreachable(format!(
            "GitHub returned HTTP {status}"
        )))
    }
}

fn validate_sha(raw: &str) -> Result<String, PluginError> {
    if raw.len() == 40 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(raw.to_ascii_lowercase())
    } else {
        Err(PluginError::GithubUnreachable(
            "GitHub returned an unexpected commit reply".into(),
        ))
    }
}

fn download_archive(
    client: &reqwest::blocking::Client,
    owner: &str,
    repo: &str,
    commit: &str,
    codeload_base: &str,
) -> Result<Vec<u8>, PluginError> {
    let url = format!("{codeload_base}/{owner}/{repo}/tar.gz/{commit}");
    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .map_err(|e| PluginError::GithubUnreachable(format!("archive download failed: {e}")))?;
    let status = response.status();
    if !status.is_success() {
        return Err(PluginError::GithubUnreachable(format!(
            "archive download returned HTTP {status}"
        )));
    }
    read_capped(response, MAX_ARCHIVE_BYTES)
}

/// Read a reader to the end, refusing anything past `cap` bytes.
fn read_capped<R: Read>(reader: R, cap: u64) -> Result<Vec<u8>, PluginError> {
    let mut bytes = Vec::new();
    reader
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| PluginError::GithubUnreachable(format!("archive download failed: {e}")))?;
    if bytes.len() as u64 > cap {
        return Err(PluginError::DownloadTooLarge(format!(
            "the archive exceeds {cap} bytes"
        )));
    }
    Ok(bytes)
}

/// Extract a `.tar.gz` into `dest`, refusing traversal, links, unknown entry
/// types, and oversized payloads. Returns the single top-level directory
/// (codeload names it `repo-<ref|sha>`; the name is irrelevant to us).
fn extract_archive(bytes: &[u8], dest: &Path) -> Result<PathBuf, PluginError> {
    // The download cap bounds the compressed payload only; a decompression
    // bomb expands past it. The capped reader bounds the actual decompressed
    // byte stream, and the per-entry total below additionally bounds the
    // declared payload sizes.
    let decoder = flate2::read::GzDecoder::new(bytes);
    let capped = CappedReader {
        inner: decoder,
        read: 0,
        cap: MAX_EXTRACTED_BYTES,
    };
    let mut archive = tar::Archive::new(capped);
    let mut extracted: u64 = 0;
    {
        let entries = archive.entries().map_err(archive_invalid)?;
        for entry in entries {
            let mut entry = entry.map_err(archive_invalid)?;
            let entry_type = entry.header().entry_type();
            // `git archive` (what codeload serves) prefixes the tarball with a
            // pax global header carrying the commit id; the tar crate consumes
            // pax *local* / GNU long-name metadata entries but not this one,
            // and it names no filesystem path -- skip it.
            if entry_type.is_pax_global_extensions() {
                continue;
            }
            // Symlinks / hard links would let an entry resolve outside the
            // extraction root, so anything but a plain file or directory here
            // is a refusal.
            if !(entry_type.is_file() || entry_type.is_dir()) {
                return Err(PluginError::ArchiveInvalid(format!(
                    "archive entry has an unsupported type: {entry_type:?}"
                )));
            }
            // Owned so the mutable `unpack_in` call below does not overlap
            // the entry borrow the Cow would otherwise hold.
            let path = entry.path().map_err(archive_invalid)?.into_owned();
            validate_archive_path(&path)?;
            extracted = extracted.saturating_add(entry.size());
            if extracted > MAX_EXTRACTED_BYTES {
                return Err(PluginError::ArchiveInvalid(format!(
                    "the extracted archive exceeds {MAX_EXTRACTED_BYTES} bytes"
                )));
            }
            let unpacked = entry.unpack_in(dest).map_err(archive_invalid)?;
            if !unpacked {
                return Err(PluginError::ArchiveInvalid(format!(
                    "archive entry escapes the extraction root: `{}`",
                    path.display()
                )));
            }
        }
    }
    single_root_dir(dest)
}

fn archive_invalid(error: std::io::Error) -> PluginError {
    PluginError::ArchiveInvalid(format!("cannot read the archive: {error}"))
}

/// A reader that refuses once the stream has yielded more than `cap` bytes --
/// the decompression-bomb bound the compressed-size check cannot provide.
struct CappedReader<R> {
    inner: R,
    read: u64,
    cap: u64,
}

impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read = self.read.saturating_add(n as u64);
        if self.read > self.cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the archive expands past the size cap",
            ));
        }
        Ok(n)
    }
}

/// Only plain relative components survive: absolute paths, drive prefixes,
/// and `..` are the escapes ADR-0161 Decision 3 refuses.
fn validate_archive_path(path: &Path) -> Result<(), PluginError> {
    let mut saw_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => saw_normal = true,
            _ => {
                return Err(PluginError::ArchiveInvalid(format!(
                    "archive entry has an unsafe path: `{}`",
                    path.display()
                )))
            }
        }
    }
    if saw_normal {
        Ok(())
    } else {
        Err(PluginError::ArchiveInvalid(
            "archive entry has an empty path".into(),
        ))
    }
}

fn single_root_dir(dest: &Path) -> Result<PathBuf, PluginError> {
    let mut roots = fs::read_dir(dest)
        .map_err(|e| {
            PluginError::ArchiveInvalid(format!("cannot read the extracted archive: {e}"))
        })?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    if roots.len() != 1 || !roots[0].is_dir() {
        return Err(PluginError::ArchiveInvalid(
            "the archive does not contain exactly one top-level directory".into(),
        ));
    }
    Ok(roots.remove(0))
}

/// Narrow the extracted root to the requested subdirectory. Segments were
/// validated at parse time; the checks repeat here so a hand-built spec can
/// never escape either.
fn resolve_subdir(root: &Path, subdir: Option<&str>) -> Result<PathBuf, PluginError> {
    let Some(subdir) = subdir else {
        return Ok(root.to_path_buf());
    };
    let mut path = root.to_path_buf();
    for segment in subdir.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(PluginError::InvalidGithubSource(format!(
                "`{subdir}` is not a usable subdirectory"
            )));
        }
        path.push(segment);
    }
    if !path.is_dir() {
        return Err(PluginError::InvalidGithubSource(format!(
            "`{subdir}` is not a directory in the repository"
        )));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (path, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, *bytes).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn parses_the_supported_repository_urls() {
        let spec = parse_source("https://github.com/octocat/Hello-World", "", "").unwrap();
        assert_eq!(spec.owner, "octocat");
        assert_eq!(spec.repo, "Hello-World");
        assert_eq!(spec.git_ref, None);
        assert_eq!(spec.subdir, None);

        let spec = parse_source("https://github.com/octocat/Hello-World/", "", "").unwrap();
        assert_eq!(spec.repo, "Hello-World");

        let spec = parse_source("https://www.github.com/octocat/Hello-World.git", "", "").unwrap();
        assert_eq!(spec.repo, "Hello-World");

        // A copied browser address carries the ref and subdirectory.
        let spec = parse_source(
            "https://github.com/obsidianmd/obsidian-skills/tree/main/plugins/obsidian",
            "",
            "",
        )
        .unwrap();
        assert_eq!(spec.owner, "obsidianmd");
        assert_eq!(spec.repo, "obsidian-skills");
        assert_eq!(spec.git_ref.as_deref(), Some("main"));
        assert_eq!(spec.subdir.as_deref(), Some("plugins/obsidian"));

        let spec =
            parse_source("https://github.com/octocat/Hello-World/tree/main", "", "").unwrap();
        assert_eq!(spec.git_ref.as_deref(), Some("main"));
        assert_eq!(spec.subdir, None);

        // A trailing slash on either shape is trimmed before the tree split,
        // never read as an empty subdirectory segment.
        let spec =
            parse_source("https://github.com/octocat/Hello-World/tree/main/", "", "").unwrap();
        assert_eq!(spec.git_ref.as_deref(), Some("main"));
        assert_eq!(spec.subdir, None);
        let spec = parse_source(
            "https://github.com/obsidianmd/obsidian-skills/tree/main/plugins/obsidian/",
            "",
            "",
        )
        .unwrap();
        assert_eq!(spec.subdir.as_deref(), Some("plugins/obsidian"));
    }

    #[test]
    fn explicit_ref_and_subdir_override_the_tree_url() {
        let spec = parse_source(
            "https://github.com/octocat/Hello-World/tree/main/plugins/demo",
            "dev",
            "skills/other",
        )
        .unwrap();
        assert_eq!(spec.git_ref.as_deref(), Some("dev"));
        assert_eq!(spec.subdir.as_deref(), Some("skills/other"));

        // One explicit input leaves the URL-derived other in place.
        let spec = parse_source(
            "https://github.com/octocat/Hello-World/tree/main/plugins/demo",
            "dev",
            "",
        )
        .unwrap();
        assert_eq!(spec.git_ref.as_deref(), Some("dev"));
        assert_eq!(spec.subdir.as_deref(), Some("plugins/demo"));
        let spec = parse_source(
            "https://github.com/octocat/Hello-World/tree/main/plugins/demo",
            "",
            "skills/other",
        )
        .unwrap();
        assert_eq!(spec.git_ref.as_deref(), Some("main"));
        assert_eq!(spec.subdir.as_deref(), Some("skills/other"));

        // A URL-derived value is validated the same way as a typed one.
        assert!(matches!(
            parse_source(
                "https://github.com/octocat/Hello-World/tree/a//b/plugins/demo",
                "",
                ""
            ),
            Err(PluginError::InvalidGithubSource(_))
        ));
    }

    #[test]
    fn refuses_urls_outside_the_public_repository_form() {
        for raw in [
            "http://github.com/octocat/Hello-World",
            "https://gitlab.com/octocat/Hello-World",
            "https://github.com/octocat",
            "https://github.com/octocat/Hello-World/tree",
            "https://github.com/octocat/Hello-World/blob/main/README.md",
            "https://github.com/octocat/Hello-World/tree/main/plugins/demo?tab=readme",
            "https://github.com/octocat/Hello-World/tree/main/plugins/demo#readme",
            "https://github.com/octocat/Hello-World?x=1",
            "https://github.com//Hello-World",
            "octocat/Hello-World",
        ] {
            assert!(
                matches!(
                    parse_source(raw, "", ""),
                    Err(PluginError::InvalidGithubSource(_))
                ),
                "`{raw}` must be refused"
            );
        }
    }

    #[test]
    fn validates_ref_and_subdirectory_inputs() {
        let spec = parse_source(
            "https://github.com/octocat/Hello-World",
            "refs/heads/feature/x",
            "plugins/demo",
        )
        .unwrap();
        assert_eq!(spec.git_ref.as_deref(), Some("refs/heads/feature/x"));
        assert_eq!(spec.subdir.as_deref(), Some("plugins/demo"));

        for bad_ref in ["..", "a//b", "bad ref", "a?b"] {
            assert!(matches!(
                parse_source("https://github.com/o/r", bad_ref, ""),
                Err(PluginError::InvalidGithubSource(_))
            ));
        }
        for bad_subdir in ["../x", "a/../b", "a\\b"] {
            assert!(matches!(
                parse_source("https://github.com/o/r", "", bad_subdir),
                Err(PluginError::InvalidGithubSource(_))
            ));
        }
    }

    #[test]
    fn extracts_a_single_root_archive() {
        let bytes = gz(&[
            ("repo-sha/SKILL.md", b"---\nname: s\n---\n"),
            ("repo-sha/sub/file.txt", b"body"),
        ]);
        let dest = tempfile::tempdir().unwrap();
        let root = extract_archive(&bytes, dest.path()).unwrap();
        assert_eq!(root.file_name().unwrap(), "repo-sha");
        assert!(root.join("SKILL.md").is_file());
        assert!(root.join("sub").join("file.txt").is_file());
    }

    #[test]
    fn refuses_archives_without_exactly_one_root() {
        let bytes = gz(&[("a/one.txt", b"1"), ("b/two.txt", b"2")]);
        let dest = tempfile::tempdir().unwrap();
        assert!(matches!(
            extract_archive(&bytes, dest.path()),
            Err(PluginError::ArchiveInvalid(_))
        ));
    }

    #[test]
    fn skips_the_git_archive_pax_global_header() {
        // `git archive` (codeload) prefixes every tarball with a pax global
        // header; it carries metadata, not a file, and must not refuse the
        // archive.
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let body = b"52:comment=deadbeef\n";
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::XGlobalHeader);
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "pax_global_header", &body[..])
            .unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "repo-sha/SKILL.md", &b""[..])
            .unwrap();
        let bytes = builder.into_inner().unwrap().finish().unwrap();

        let dest = tempfile::tempdir().unwrap();
        let root = extract_archive(&bytes, dest.path()).unwrap();
        assert_eq!(root.file_name().unwrap(), "repo-sha");
        assert!(root.join("SKILL.md").is_file());
    }

    #[test]
    fn refuses_symlink_entries() {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name("../../outside").unwrap();
        header.set_cksum();
        builder
            .append_data(&mut header, "repo-sha/link", std::io::empty())
            .unwrap();
        let bytes = builder.into_inner().unwrap().finish().unwrap();

        let dest = tempfile::tempdir().unwrap();
        assert!(matches!(
            extract_archive(&bytes, dest.path()),
            Err(PluginError::ArchiveInvalid(_))
        ));
        assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
    }

    #[test]
    fn archive_paths_must_stay_relative_and_plain() {
        assert!(validate_archive_path(Path::new("repo-sha/skills/a/SKILL.md")).is_ok());
        for raw in ["../evil", "/abs/evil", "repo-sha/../../evil"] {
            assert!(
                matches!(
                    validate_archive_path(Path::new(raw)),
                    Err(PluginError::ArchiveInvalid(_))
                ),
                "`{raw}` must be refused"
            );
        }
    }

    #[test]
    fn the_extraction_stream_is_capped() {
        let mut reader = CappedReader {
            inner: &b"12345"[..],
            read: 0,
            cap: 4,
        };
        let mut out = Vec::new();
        assert!(reader.read_to_end(&mut out).is_err());
    }

    #[test]
    fn the_download_cap_refuses_oversized_payloads() {
        assert_eq!(read_capped(&b"1234"[..], 4).unwrap(), b"1234");
        assert!(matches!(
            read_capped(&b"12345"[..], 4),
            Err(PluginError::DownloadTooLarge(_))
        ));
    }

    #[test]
    fn resolves_the_subdirectory_inside_the_root() {
        let dest = tempfile::tempdir().unwrap();
        let root = dest.path().join("repo-sha");
        fs::create_dir_all(root.join("plugins").join("demo")).unwrap();
        let resolved = resolve_subdir(&root, Some("plugins/demo")).unwrap();
        assert_eq!(resolved, root.join("plugins").join("demo"));

        assert!(matches!(
            resolve_subdir(&root, Some("plugins/missing")),
            Err(PluginError::InvalidGithubSource(_))
        ));
        assert!(matches!(
            resolve_subdir(&root, Some("../escape")),
            Err(PluginError::InvalidGithubSource(_))
        ));
    }

    #[test]
    fn validates_and_normalizes_the_commit_sha() {
        assert_eq!(
            validate_sha("7FD1A60B01F91B314F59955A4E4D4E80D8EDF11D").unwrap(),
            "7fd1a60b01f91b314f59955a4e4d4e80d8edf11d"
        );
        for bad in ["short", &"a".repeat(39), &"a".repeat(41), &"z".repeat(40)] {
            assert!(matches!(
                validate_sha(bad),
                Err(PluginError::GithubUnreachable(_))
            ));
        }
    }

    #[test]
    fn commits_url_encodes_each_ref_segment() {
        let url = commits_url("https://api.github.com", "o", "r", "feat/x y").unwrap();
        assert_eq!(
            url.as_str(),
            "https://api.github.com/repos/o/r/commits/feat/x%20y"
        );
    }

    #[test]
    fn resolve_commit_sorts_the_status_arms() {
        // Each ref rides its own path so one mock server serves every arm.
        // The client must disable proxies outright: on Windows the system
        // proxy registry settings capture loopback requests too, which
        // would reroute the mock calls away from the server.
        let mut server = mockito::Server::new();
        let base = server.url();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        let sha = "7fd1a60b01f91b314f59955a4e4d4e80d8edf11d";

        server
            .mock("GET", "/repos/o/r/commits/ok")
            .with_status(200)
            .with_body(sha)
            .create();
        server
            .mock("GET", "/repos/o/r/commits/garbage")
            .with_status(200)
            .with_body("not-a-sha")
            .create();
        server
            .mock("GET", "/repos/o/r/commits/missing")
            .with_status(422)
            .create();
        server
            .mock("GET", "/repos/o/r/commits/limited")
            .with_status(403)
            .create();
        server
            .mock("GET", "/repos/o/r/commits/flooded")
            .with_status(429)
            .create();
        server
            .mock("GET", "/repos/o/r/commits/broken")
            .with_status(500)
            .create();
        server
            .mock("GET", "/repos/o/r/commits/gone")
            .with_status(404)
            .create();
        server
            .mock("GET", "/repos/o/r")
            .with_status(200)
            .with_header("content-type", "application/json")
            .with_body("{}")
            .create();
        server
            .mock("GET", "/repos/vanished-owner/r/commits/main")
            .with_status(404)
            .create();
        server
            .mock("GET", "/repos/vanished-owner/r")
            .with_status(404)
            .create();

        fn with_ref(r: &str) -> GithubSpec {
            GithubSpec {
                owner: "o".into(),
                repo: "r".into(),
                git_ref: Some(r.into()),
                subdir: None,
            }
        }
        let vanished = GithubSpec {
            owner: "vanished-owner".into(),
            repo: "r".into(),
            git_ref: Some("main".into()),
            subdir: None,
        };

        assert_eq!(
            resolve_commit(&client, &with_ref("ok"), &base).unwrap(),
            sha
        );
        assert!(matches!(
            resolve_commit(&client, &with_ref("garbage"), &base),
            Err(PluginError::GithubUnreachable(_))
        ));
        assert!(matches!(
            resolve_commit(&client, &with_ref("missing"), &base),
            Err(PluginError::RefNotFound(_))
        ));
        for limited in ["limited", "flooded"] {
            match resolve_commit(&client, &with_ref(limited), &base) {
                Err(PluginError::GithubUnreachable(detail)) => {
                    assert!(detail.contains("anonymous API limit"), "{detail}");
                }
                other => panic!("expected the rate-limit message, got {other:?}"),
            }
        }
        assert!(matches!(
            resolve_commit(&client, &with_ref("broken"), &base),
            Err(PluginError::GithubUnreachable(_))
        ));
        // A 404 with the repository probe succeeding: the ref is missing.
        assert!(matches!(
            resolve_commit(&client, &with_ref("gone"), &base),
            Err(PluginError::RefNotFound(_))
        ));
        // A 404 with the probe 404 too: the repository is missing / private.
        match resolve_commit(&client, &vanished, &base) {
            Err(PluginError::GithubUnreachable(detail)) => {
                assert!(
                    detail.contains("was not found or is not public"),
                    "{detail}"
                );
            }
            other => panic!("expected the missing-repository message, got {other:?}"),
        }
    }

    #[test]
    fn download_archive_reads_the_body_and_reports_the_status() {
        let mut server = mockito::Server::new();
        let base = server.url();
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap();
        server
            .mock("GET", "/o/r/tar.gz/abc")
            .with_status(200)
            .with_body("tarball-bytes")
            .create();
        server
            .mock("GET", "/o/r/tar.gz/def")
            .with_status(500)
            .create();
        assert_eq!(
            download_archive(&client, "o", "r", "abc", &base).unwrap(),
            b"tarball-bytes".to_vec()
        );
        assert!(matches!(
            download_archive(&client, "o", "r", "def", &base),
            Err(PluginError::GithubUnreachable(_))
        ));
    }
}
