//! Plugin package-layer wire model (ADR-0161)
//!
//! A plugin is a distributable capability bundle -- a set of skills (and, from
//! #1757 on, MCP server declarations) plus metadata -- installed as ONE unit.
//! The install record is the single source of truth: `<app_data>/plugins/
//! installed.json` lists every installed plugin, and the registry scan
//! overlays those records instead of inferring plugins from directory layout.
//! Each plugin owns an opaque storage `id` (a directory name) and a stable
//! `slug` (the runtime namespace: plugin skills are `slug:skill-name`).
//!
//! This file holds the persisted record, the IPC-facing listing / preview
//! types, and the slug rule. The scan + materialization live in [`super::install`];
//! the record IO lives in [`super::store`].

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::mcp::config::{McpServerConfig, McpServerId, McpTransport};

/// The install record file name under the plugins root.
pub const INSTALLED_FILE_NAME: &str = "installed.json";
/// The plugins root directory name under the app-data dir.
pub const PLUGINS_DIR_NAME: &str = "plugins";
/// The record format version this build writes / accepts.
pub const INSTALLED_FORMAT_VERSION: u32 = 1;
/// The version string a fresh local-directory install lands at. The pure
/// skills directory format carries no version metadata; explicit updates
/// (#1759) compare this string plus a content digest.
pub const INITIAL_VERSION: &str = "0.1.0";
/// Ceiling for a plugin slug (the spec-name ceiling, so the qualified runtime
/// id stays within the skill-name bounds).
pub const PLUGIN_SLUG_MAX: usize = 64;

/// The plugins registry root, managed as Tauri state. Resolved once at setup
/// to `<app_data_dir>/plugins` with the same honest temp-dir fallback the
/// skills root uses (ADR-0038 style). The directory is minted lazily on the
/// first install -- a never-installed machine lists empty.
pub struct PluginsRoot(pub PathBuf);

/// The whole install record file. `format_version` gates a future migration;
/// this build refuses a version it does not know rather than guessing.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstalledPlugins {
    pub format_version: u32,
    pub plugins: Vec<PluginRecord>,
}

impl InstalledPlugins {
    pub fn empty() -> Self {
        Self {
            format_version: INSTALLED_FORMAT_VERSION,
            plugins: Vec::new(),
        }
    }
}

/// One installed plugin. Persisted verbatim in `installed.json`; the skills
/// pane / plugin page derive everything from it (no directory inference).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginRecord {
    /// Opaque storage id: the plugin's directory name under the plugins root.
    /// Never user-visible; a uuid keeps renames of the display name / slug
    /// from moving files.
    pub id: String,
    /// Stable identity: the runtime namespace for the plugin's skills
    /// (`slug:skill-name`) and the record's logical key. Derived from the
    /// manifest `name` (the pure-skills format: the user-confirmed name),
    /// normalized to kebab-case at install; immutable afterwards.
    pub slug: String,
    /// User-facing label; editable without touching the slug (ADR-0161
    /// Decision 4).
    pub display_name: String,
    /// Where the plugin came from. #1756 adds the GitHub arm.
    pub source: PluginSource,
    /// The version the record describes.
    pub version: String,
    /// The version directory under `<id>/versions/` the runtime resolves.
    pub active_version: String,
    /// The supported components this install materialized.
    pub components: PluginComponents,
    /// Plugin-level master switch (ADR-0161 Decision 13): a disabled plugin's
    /// skills are out of the listing's enabled set and out of the new-session
    /// seed. The full two-level toggle UI lands in #1758.
    pub enabled: bool,
    /// SHA-256 of the materialized package content (ADR-0161 Decision 11,
    /// #1759). Version strings alone cannot detect a change -- a pure-skills
    /// source always lands at [`INITIAL_VERSION`] -- so the update check
    /// compares this digest too. Empty for records written before the field.
    #[serde(default)]
    pub content_digest: String,
    /// The retained previous version (`None` until the first update). The
    /// rollback / forward switch swaps this with the live fields; the version
    /// directories of both stay on disk.
    #[serde(default)]
    pub previous: Option<PluginVersionSnapshot>,
}

/// One retained plugin version (ADR-0161 Decision 11): the display version,
/// the version directory name the runtime resolves, the content digest, and
/// the component list of that version. A rollback swaps this with the live
/// record fields, so the previous version's MCP configs can be re-pointed at
/// its own directory without re-reading the source.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginVersionSnapshot {
    pub version: String,
    pub dir: String,
    pub content_digest: String,
    pub components: PluginComponents,
}

/// Where an installed plugin came from. Adjacently tagged like the other
/// typed wire enums; the `local` arm carries the user-picked absolute path,
/// the `github` arm the repository coordinates.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum PluginSource {
    /// Installed from a local directory the user picked (#1754).
    Local(String),
    /// Installed from a public GitHub repository (#1756).
    Github(PluginGithubSource),
}

/// A public GitHub repository origin (#1756). The update path (#1759)
/// re-resolves from these coordinates, so the temporary extraction directory
/// never lands in the record. `git_ref` is the user-supplied branch / tag /
/// commit (`None` = the repository's default branch); `commit` is the
/// resolved SHA -- display only, version comparison never reads it (ADR-0161
/// Decision 11).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginGithubSource {
    pub owner: String,
    pub repo: String,
    pub git_ref: Option<String>,
    pub subdir: Option<String>,
    pub commit: String,
}

/// The components an install materialized (#1754 skills, #1757 MCP servers).
/// The wire shape is additive: a record written before the MCP arm
/// deserializes with an empty server list.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct PluginComponents {
    pub skills: Vec<PluginSkillComponent>,
    #[serde(default)]
    pub mcp_servers: Vec<PluginMcpComponent>,
}

/// One installed MCP server owned by a plugin (ADR-0161 Decision 6): the
/// declared name from the package plus the stable registry id the install
/// minted. The owner lives HERE, never as a field on `McpServerConfig`; the
/// MCP settings pane resolves the other direction from this list.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginMcpComponent {
    /// The server's name inside the package's MCP map.
    pub declared_name: String,
    /// The stable `McpServerId` of the installed registry entry.
    pub server_id: McpServerId,
    /// The raw declaration (placeholders intact) as installed, retained so an
    /// update can diff the capability surface and re-derive consent without
    /// re-reading the source (#1759). `None` for earlier records.
    #[serde(default)]
    pub declaration: Option<PluginMcpServer>,
    /// The resolved config the install persisted. Retained per version so a
    /// rollback can re-point the server at the previous version directory
    /// (the resolved fields embed `${PLUGIN_ROOT}` paths) without re-reading
    /// the source or the host environment.
    #[serde(default)]
    pub resolved: Option<McpServerConfig>,
}

/// One MCP server declaration parsed from a package (never persisted in this
/// raw form -- the install materializes it into an `McpServerConfig`). Values
/// still carry their `${VAR}` / `${PLUGIN_ROOT}` placeholders. Serialized in
/// the record's component list so an update can diff and re-consent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginMcpServer {
    pub name: String,
    pub transport: McpTransport,
    /// Non-secret env values, as declared (`${VAR}` placeholders intact).
    pub env: BTreeMap<String, String>,
}

/// The face a `${VAR}` config request sits on: a stdio env value, a remote
/// request-header value, or a transport field (command / args / cwd / url).
/// Wire strings `env` / `header` / `field`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginMcpConfigFace {
    Env,
    Header,
    Field,
}

impl std::fmt::Display for PluginMcpConfigFace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Env => "env",
            Self::Header => "header",
            Self::Field => "field",
        })
    }
}

/// One `${VAR}` config request shown in the consent dialog's "needs
/// configuration" group. The user either enables "read from the host
/// environment" for it or leaves it unset; nothing is read by default.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginMcpConfigRequest {
    /// The declaring server's map name.
    pub server: String,
    pub face: PluginMcpConfigFace,
    /// The env key or header name carrying the placeholder.
    pub key: String,
    /// The placeholder variable name (without `${` / `}`).
    pub var: String,
    /// Whether the target key name looks like a credential (its resolved
    /// value then goes to the keychain, never the config).
    pub secret: bool,
}

/// The consent dialog's transport summary for one declared server.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PluginPreviewMcpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
    },
    Remote {
        url: String,
    },
}

/// One MCP server row in the consent preview: what will connect and which
/// `${VAR}` requests need the user's decision.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginPreviewMcpServer {
    pub name: String,
    pub transport: PluginPreviewMcpTransport,
    pub config: Vec<PluginMcpConfigRequest>,
}

/// One config request the user opted into reading from the host environment
/// at install time. Default is empty (nothing is read).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginMcpHostRead {
    pub server: String,
    pub face: PluginMcpConfigFace,
    pub key: String,
    pub var: String,
}

/// One installed skill component: its spec name + description, so the plugin
/// detail face can list components without re-reading the plugin's files.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginSkillComponent {
    pub name: String,
    pub description: String,
    /// SHA-256 of the installed skill directory's contents (#1759): the
    /// per-component half of the update diff.
    #[serde(default)]
    pub digest: String,
}

/// A component kind a source declares but this build does not import
/// (ADR-0161 Decision 9): commands / agents / hooks are reported on the
/// consent face, never imported or executed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginUnsupportedKind {
    Command,
    Agent,
    Hook,
}

/// One declared-but-unsupported component row in the consent preview. The
/// frontend maps `kind` to the localized reason; the backend never ships UI
/// wording.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginUnsupportedComponent {
    pub kind: PluginUnsupportedKind,
    /// The component's file / directory name (no path).
    pub name: String,
}

/// The record-file-level state (issue #1761). Typed so the page can word the
/// three situations differently and offer the matching repair action: the
/// record is unreadable (reset), written by a newer build (reset), or absent
/// while plugin directories remain (ADR-0161 Decision 7: reinstall).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "detail")]
pub enum PluginRecordError {
    /// `installed.json` is unreadable or is not valid JSON.
    Corrupt(String),
    /// `installed.json` carries a format version this build cannot read.
    UnsupportedVersion(String),
    /// The record file could not be read (permissions or a transient file
    /// error). Distinct from `Corrupt`: the page must not offer the reset
    /// action for what may be a temporary condition.
    Unreadable(String),
    /// No record file while plugin directories exist; the record is authority,
    /// so nothing loads until the record is recreated by reinstalling.
    Missing(String),
}

/// One record-owned MCP server whose live config no longer matches the record
/// (issue #1761). The kind is typed so the page words it from its own catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginDriftKind {
    /// The server id is absent from the live MCP config.
    Missing,
    /// The live entry's display name differs from the record's retained config.
    DisplayNameChanged,
    /// The live entry's transport differs from the record's retained config.
    TransportChanged,
}

/// One ownership-drift row: the package's declared server name plus what
/// diverged.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginOwnershipDrift {
    pub declared_name: String,
    pub kind: PluginDriftKind,
}

/// One plugin row's diagnoses (issue #1761). `version_unreadable` is the
/// record's active version / skills directory failing to load;
/// `ownership_drift` names the record-owned MCP servers whose live config is
/// missing or diverged. Both can be present at once. A healthy row carries no
/// anomaly at all.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginAnomaly {
    pub version_unreadable: Option<String>,
    pub ownership_drift: Vec<PluginOwnershipDrift>,
}

impl PluginAnomaly {
    /// Whether nothing is wrong -- the caller turns this into `None`.
    pub fn is_empty(&self) -> bool {
        self.version_unreadable.is_none() && self.ownership_drift.is_empty()
    }
}

/// One listing row: the record plus its typed load-time diagnosis. The plugin
/// still lists when an anomaly is present (its record is authoritative), but
/// the page shows the reason and the repair entry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginEntry {
    pub plugin: PluginRecord,
    pub anomaly: Option<PluginAnomaly>,
}

/// The plugin page's listing. `error` is the record-file-level state (corrupt
/// / unsupported-version / missing `installed.json`): when present, no plugin
/// loads and the page renders the reason with the matching repair action. A
/// missing file with no plugin directories is the valid "nothing installed"
/// state and lists empty.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginListing {
    pub plugins: Vec<PluginEntry>,
    pub error: Option<PluginRecordError>,
}

/// The uninstall confirmation face (ADR-0161 Decision 12, #1760): what the
/// hard delete will remove. Names only -- keychain values never cross IPC.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginUninstallImpact {
    pub plugin_id: String,
    pub display_name: String,
    /// Qualified runtime ids (`slug:skill-name`) of the skills that disappear.
    pub skills: Vec<String>,
    /// The plugin-owned MCP servers, each with the keychain credential names
    /// the uninstall will clear.
    pub mcp_servers: Vec<PluginUninstallServerImpact>,
}

/// One MCP server row in the uninstall impact list: its declared name plus the
/// env / header account names its keychain entries are stored under.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginUninstallServerImpact {
    pub declared_name: String,
    pub env_keys: Vec<String>,
    pub header_keys: Vec<String>,
}

/// The pre-install preview (ADR-0161 Decision 9, the consent face): the
/// confirm dialog lists what will be installed before the user commits.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginPreview {
    /// The default plugin name (the manifest `name` when present, else the
    /// source directory's file name); the dialog seeds its name input with it.
    pub suggested_name: String,
    /// The normalized slug of `suggested_name`.
    pub slug: String,
    /// Why `slug` is unusable (empty / oversized after normalization), when
    /// it is -- the user must rename before installing.
    pub slug_error: Option<String>,
    /// One row per immediate child skill directory.
    pub skills: Vec<PluginPreviewSkill>,
    /// MCP servers the package declares. Rendered under "will install" with
    /// their transport detail, plus a "needs configuration" group for the
    /// `${VAR}` requests.
    #[serde(default)]
    pub mcp_servers: Vec<PluginPreviewMcpServer>,
    /// Components the source declares that this build will not import
    /// (Claude plugin commands / agents / hooks). Rendered as the consent
    /// face's "not supported" group.
    pub unsupported: Vec<PluginUnsupportedComponent>,
    /// Names shared by more than one child (frontmatter `name` collisions):
    /// a non-empty list means the whole install will be refused.
    pub conflicts: Vec<String>,
}

/// One child directory in the preview: a skill that will install, or one that
/// will be skipped with the reason (an invalid frontmatter `name`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginPreviewSkill {
    /// The source directory's file name.
    pub dir: String,
    /// The frontmatter `name` when it parsed + validated.
    pub name: Option<String>,
    /// The frontmatter `description` when it parsed.
    pub description: Option<String>,
    /// Why this directory will be skipped; `None` means it installs.
    pub skip_reason: Option<String>,
}

/// The result of a successful install.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InstallReport {
    /// The record just written.
    pub plugin: PluginRecord,
    /// Child directories skipped for an invalid frontmatter `name`, with the
    /// English technical reason (the scan contract, like `SkippedSkill`).
    pub skipped: Vec<SkippedPluginSkill>,
}

/// One skipped child directory in an install report.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SkippedPluginSkill {
    pub dir: String,
    pub reason: String,
}

/// Typed reject for the plugin commands. Adjacently tagged (`{kind, data}`)
/// like every other typed IPC error; the kind set is DISJOINT from
/// `SkillError` / `SessionError` / `SaveError` / `StoreCommandError` so the
/// frontend's `fmtError` dispatch stays unambiguous (ADR-0069 invariant).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum PluginError {
    /// The plugin name normalizes to an empty / oversized slug -- the user
    /// must pick another name.
    #[error("invalid plugin name: {0}")]
    InvalidSlug(String),
    /// The slug is already taken by another installed plugin (ADR-0161
    /// Decision 4): the user must rename.
    #[error("plugin slug already taken: {0}")]
    SlugConflict(String),
    /// The source directory could not be read / is not a directory.
    #[error("cannot read plugin source: {0}")]
    SourceUnreadable(String),
    /// The source holds no installable skill directory.
    #[error("no installable skills in the plugin source: {0}")]
    NoSkills(String),
    /// Two child skills share a frontmatter `name`: the whole install is
    /// refused and the conflicting names are listed (ADR-0161 Decision 8).
    #[error("duplicate skill names in the plugin: {0}")]
    DuplicateSkillNames(String),
    /// The source carries a recognized plugin manifest that is unreadable /
    /// invalid / not the declared layout. A recognized marker is a hard error:
    /// the installer never falls back to scanning the source as a pure-skills
    /// directory (that would misread the format's component directories).
    #[error("invalid plugin manifest: {0}")]
    InvalidManifest(String),
    /// `installed.json` is corrupt / carries an unsupported format version.
    /// The record is authority, so the install refuses to overwrite it.
    #[error("plugin install record is unusable: {0}")]
    RecordCorrupt(String),
    /// `installed.json` was written by a newer build (an unknown format
    /// version). The record stays untouched; the plugin page offers a reset.
    #[error("plugin install record has an unsupported format version: {0}")]
    RecordUnsupportedVersion(String),
    /// The record changed between the pre-flight read and the locked apply
    /// (a concurrent update / reinstall / rollback landed in between). The
    /// stale candidate is refused rather than applied over the fresh record.
    #[error("plugin record changed during the operation: {0}")]
    RecordChanged(String),
    /// An underlying filesystem failure. Carries the English technical
    /// detail. Named `FileFailure` (not `FsFailure`) to keep the top-level
    /// kind set disjoint from `SkillError` / the other typed rejects
    /// (ADR-0069 invariant, pinned by the error-variant golden test).
    #[error("{0}")]
    FileFailure(String),
    /// The supplied GitHub source is not usable (#1756): the URL is not a
    /// public repository URL, or the ref / subdirectory is malformed.
    #[error("invalid GitHub source: {0}")]
    InvalidGithubSource(String),
    /// The repository could not be reached -- missing, private, rate-limited,
    /// the network failed, or the reply was unusable. Unauthenticated GitHub
    /// cannot tell a private repository from a missing one, so the kinds
    /// share this variant.
    #[error("cannot reach the GitHub repository: {0}")]
    GithubUnreachable(String),
    /// The repository exists but the requested branch / tag / commit does not.
    #[error("GitHub ref not found: {0}")]
    RefNotFound(String),
    /// The downloaded archive is not a readable single-root tar.gz, or an
    /// entry would escape the extraction root (absolute / `..` / link).
    #[error("invalid GitHub repository archive: {0}")]
    ArchiveInvalid(String),
    /// The downloaded archive exceeds the install size ceiling.
    #[error("GitHub repository archive is too large: {0}")]
    DownloadTooLarge(String),
    /// A secret-named env / header carries a literal value (ADR-0161
    /// Decision 10): credential values live in the OS keychain, so the whole
    /// install is refused rather than persisting a plaintext secret.
    #[error("plugin MCP declaration carries a secret literal: {0}")]
    SecretLiteral(String),
    /// A `${VAR}` config request could not be resolved: the user did not
    /// enable host-environment reading for it (and it is embedded in a
    /// larger value), or the selected variable is unset.
    #[error("plugin MCP configuration is incomplete: {0}")]
    McpConfigRequired(String),
    /// The requested plugin id is not in the install record (a stale listing
    /// from another window). Carries the id.
    #[error("plugin not installed: {0}")]
    PluginNotFound(String),
    /// Rollback was requested but no retained previous version exists, or its
    /// version directory is gone. Carries the reason.
    #[error("plugin rollback unavailable: {0}")]
    RollbackUnavailable(String),
    /// A keychain account could not be cleared during uninstall (#1760). The
    /// record is kept so a retry can finish; the carried detail names the
    /// account and the keychain error.
    #[error("plugin credential cleanup failed: {0}")]
    CredentialClear(String),
}

/// The component-level difference between the installed record and a fetched
/// candidate (#1759). Names are the stable keys (`name` for skills,
/// `declared_name` for MCP servers); `changed` means the stable key is
/// unchanged but its content differs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginDiff {
    pub skills_added: Vec<String>,
    pub skills_removed: Vec<String>,
    pub skills_changed: Vec<String>,
    pub mcp_added: Vec<String>,
    pub mcp_removed: Vec<String>,
    pub mcp_changed: Vec<String>,
}

/// The manual update check's result for one plugin (ADR-0161 Decision 11).
/// `available` compares the version string's equality AND the content digest
/// (semver never orders); `requires_consent` is true when the capability
/// surface changed or a server still needs `${VAR}` decisions.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PluginUpdateCheck {
    pub plugin_id: String,
    pub current_version: String,
    pub new_version: String,
    pub available: bool,
    pub requires_consent: bool,
    /// The candidate's content digest; the apply command pins it so a source
    /// that moved between check and apply is refused, not applied unseen.
    pub digest: String,
    pub diff: PluginDiff,
    /// Added / changed MCP servers -- the re-consent face's rows.
    pub consent_servers: Vec<PluginPreviewMcpServer>,
}

/// The apply command's outcome (#1759). Non-errors are explicit states: an
/// apply that races a moved source or a consent change must surface the fresh
/// check instead of switching the version.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PluginUpdateOutcome {
    /// The new version is active and the record is written.
    Applied { plugin: PluginRecord },
    /// Same version string and same digest -- nothing to switch.
    NoUpdate,
    /// The source changed since the previewed check; re-check and re-consent.
    SourceChanged { check: PluginUpdateCheck },
    /// The capability surface changed and the caller did not consent.
    ConsentRequired { check: PluginUpdateCheck },
}

/// Normalize a raw plugin name into its slug (ADR-0161 Decision 4): lowercase
/// ASCII alphanumerics, every other run collapsed to one `-`, no leading /
/// trailing hyphen. Non-ASCII characters are dropped (the directory-name
/// grammar of the runtime id is ASCII).
pub(crate) fn normalize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(lower);
        } else {
            pending_dash = true;
        }
    }
    out
}

/// The slug rule: non-empty kebab-case, at most [`PLUGIN_SLUG_MAX`] chars.
fn is_valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.chars().count() <= PLUGIN_SLUG_MAX
        && slug.split('-').all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

/// Validate a slug, refusing with the reason detail on failure.
pub(crate) fn validate_slug(slug: &str) -> Result<(), PluginError> {
    if is_valid_slug(slug) {
        return Ok(());
    }
    Err(PluginError::InvalidSlug(format!(
        "`{slug}` must be kebab-case (lowercase a-z / 0-9 separated by single \
         hyphens) and at most {PLUGIN_SLUG_MAX} chars"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_slug_kebab_cases() {
        assert_eq!(normalize_slug("My Plugin"), "my-plugin");
        assert_eq!(normalize_slug("  Data__Tools!! "), "data-tools");
        assert_eq!(normalize_slug("UPPER"), "upper");
        assert_eq!(normalize_slug("a---b"), "a-b");
        assert_eq!(normalize_slug("pdf-tools"), "pdf-tools");
        assert_eq!(normalize_slug("技能"), "");
        assert_eq!(normalize_slug(""), "");
    }

    #[test]
    fn slug_rule_accepts_and_rejects() {
        assert!(is_valid_slug("data-tools"));
        assert!(is_valid_slug("a"));
        assert!(!is_valid_slug(""));
        assert!(!is_valid_slug("Data_Tools"));
        let too_long = "a".repeat(PLUGIN_SLUG_MAX + 1);
        assert!(!is_valid_slug(&too_long));
        assert!(matches!(
            validate_slug("Bad Slug"),
            Err(PluginError::InvalidSlug(_))
        ));
    }

    #[test]
    fn records_round_trip_with_the_tagged_source() {
        let plugins = InstalledPlugins {
            format_version: INSTALLED_FORMAT_VERSION,
            plugins: vec![PluginRecord {
                id: "opaque".into(),
                slug: "data-tools".into(),
                display_name: "Data Tools".into(),
                source: PluginSource::Local("/tmp/data-tools".into()),
                version: INITIAL_VERSION.into(),
                active_version: INITIAL_VERSION.into(),
                components: PluginComponents {
                    skills: vec![PluginSkillComponent {
                        name: "sql-coach".into(),
                        description: "Coach SQL.".into(),
                        digest: "skill-digest".into(),
                    }],
                    mcp_servers: vec![PluginMcpComponent {
                        declared_name: "github".into(),
                        server_id: McpServerId("abc".into()),
                        declaration: None,
                        resolved: None,
                    }],
                },
                enabled: true,
                content_digest: "package-digest".into(),
                previous: None,
            }],
        };
        let json = serde_json::to_value(&plugins).unwrap();
        assert_eq!(json["plugins"][0]["source"]["kind"], "local");
        assert_eq!(json["plugins"][0]["source"]["data"], "/tmp/data-tools");
        let back: InstalledPlugins = serde_json::from_value(json).unwrap();
        assert_eq!(back, plugins);
    }

    #[test]
    fn github_source_round_trips_with_the_tagged_record() {
        let source = PluginSource::Github(PluginGithubSource {
            owner: "octocat".into(),
            repo: "hello-world".into(),
            git_ref: Some("main".into()),
            subdir: Some("plugins/demo".into()),
            commit: "7fd1a60b01f91b314f59955a4e4d4e80d8edf11d".into(),
        });
        let json = serde_json::to_value(&source).unwrap();
        assert_eq!(json["kind"], "github");
        assert_eq!(json["data"]["owner"], "octocat");
        assert_eq!(json["data"]["git_ref"], "main");
        let back: PluginSource = serde_json::from_value(json).unwrap();
        assert_eq!(back, source);
    }

    #[test]
    fn error_kinds_serialize_adjacently_tagged() {
        let json = serde_json::to_value(PluginError::SlugConflict("taken".into())).unwrap();
        assert_eq!(json["kind"], "SlugConflict");
        assert_eq!(json["data"], "taken");
    }
}
