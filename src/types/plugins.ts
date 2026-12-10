// Plugin package-layer wire types (ADR-0161, issues #1754/#1755). Mirrors the
// Rust crate::plugins::model shapes. A plugin is a distributable capability
// bundle installed as one unit from a local source (pure-skills directory or
// either manifest layout); the install record
// (`<app_data>/plugins/installed.json`) is the single source of truth, and
// plugin skills enter the runtime as `plugin-slug:skill-name`.

// One installed skill component: its spec name + description.
export interface PluginSkillComponent {
  name: string;
  description: string;
}

// The components an install materialized. MCP servers join in #1757.
export interface PluginComponents {
  skills: PluginSkillComponent[];
}

// A public GitHub repository origin (#1756). `git_ref` is the user-supplied
// branch / tag / commit (null = the default branch); `commit` is the resolved
// SHA, display only.
export interface PluginGithubSource {
  owner: string;
  repo: string;
  git_ref: string | null;
  subdir: string | null;
  commit: string;
}

// Where the plugin came from: a picked local folder or a public GitHub
// repository.
export type PluginSource =
  | { kind: "local"; data: string }
  | { kind: "github"; data: PluginGithubSource };

// One installed plugin record (persisted verbatim in installed.json).
export interface PluginRecord {
  // Opaque storage id (the plugin directory name); never user-visible.
  id: string;
  // Stable identity: the runtime namespace of the plugin's skills.
  slug: string;
  // User-facing label.
  display_name: string;
  source: PluginSource;
  version: string;
  active_version: string;
  components: PluginComponents;
  // Plugin-level master switch (full two-level UI lands in #1758).
  enabled: boolean;
}

// One listing row: the record plus the load-time diagnosis.
export interface PluginEntry {
  plugin: PluginRecord;
  // Why the record's active version / skills directory is unreadable, when it
  // is -- the plugin lists but loads no skills.
  load_error: string | null;
}

// The plugin page's listing. `error` is the record-file-level failure
// (corrupt / unsupported-version installed.json); a missing file is the valid
// empty install.
export interface PluginListing {
  plugins: PluginEntry[];
  error: string | null;
}

// A component kind a source declares but this build does not import
// (ADR-0161 Decision 9). The backend sends the kind; the frontend maps it to
// the localized reason.
export type PluginUnsupportedKind = "command" | "agent" | "hook";

// One declared-but-unsupported component row in the consent preview.
export interface PluginUnsupportedComponent {
  kind: PluginUnsupportedKind;
  name: string;
}

// One child directory in the pre-install preview.
export interface PluginPreviewSkill {
  dir: string;
  // The frontmatter name when it parsed + validated; null when skipped.
  name: string | null;
  description: string | null;
  // Why this directory will be skipped; null means it installs.
  skip_reason: string | null;
}

// The consent dialog's preview: what will install, what will be skipped, the
// declared-but-unsupported components, and any same-name conflict (a non-empty
// `conflicts` refuses the whole install).
export interface PluginPreview {
  suggested_name: string;
  slug: string;
  slug_error: string | null;
  skills: PluginPreviewSkill[];
  // Components the source declares that this build will not import; the
  // dialog renders them as its "not supported" group.
  unsupported: PluginUnsupportedComponent[];
  conflicts: string[];
}

// The result of a successful install.
export interface InstallReport {
  plugin: PluginRecord;
  skipped: { dir: string; reason: string }[];
}

// Typed reject for the plugin commands. Adjacently tagged `{ kind, data }`
// like every other typed IPC error; the kind set is disjoint from the other
// top-level rejects (ADR-0069).
export type PluginError =
  | { kind: "InvalidSlug"; data: string }
  | { kind: "SlugConflict"; data: string }
  | { kind: "SourceUnreadable"; data: string }
  | { kind: "NoSkills"; data: string }
  | { kind: "DuplicateSkillNames"; data: string }
  | { kind: "InvalidManifest"; data: string }
  | { kind: "RecordCorrupt"; data: string }
  | { kind: "FileFailure"; data: string }
  | { kind: "InvalidGithubSource"; data: string }
  | { kind: "GithubUnreachable"; data: string }
  | { kind: "RefNotFound"; data: string }
  | { kind: "ArchiveInvalid"; data: string }
  | { kind: "DownloadTooLarge"; data: string };
