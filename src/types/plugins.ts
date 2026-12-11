// Plugin package-layer wire types (ADR-0161, issues #1754/#1755). Mirrors the
// Rust crate::plugins::model shapes. A plugin is a distributable capability
// bundle installed as one unit from a local source (pure-skills directory or
// either manifest layout); the install record
// (`<app_data>/plugins/installed.json`) is the single source of truth, and
// plugin skills enter the runtime as `plugin-slug:skill-name`.

import type { McpServerConfig, McpTransport } from "./mcp";

// One installed skill component: its spec name + description.
export interface PluginSkillComponent {
  name: string;
  description: string;
  // SHA-256 of the installed skill directory's contents (issue #1759), the
  // per-component half of the update diff.
  digest: string;
}

// One MCP server declaration as parsed from the package, placeholders intact
// (issue #1759 retains it in the record so an update can diff and re-consent).
export interface PluginMcpDeclaration {
  name: string;
  transport: McpTransport;
  env: Record<string, string>;
}

// One installed MCP server owned by a plugin: the declared name in the
// package's MCP map plus the stable registry id the install minted. The owner
// lives in the plugin record, never on McpServerConfig (ADR-0161 Decision 6).
export interface PluginMcpComponent {
  declared_name: string;
  server_id: string;
  // The raw declaration, retained for update diffing / re-consent (#1759).
  declaration: PluginMcpDeclaration | null;
  // The resolved config this version persisted, retained so a rollback can
  // re-point the server at the previous version directory.
  resolved: McpServerConfig | null;
}

// The components an install materialized (skills + MCP servers, #1757).
export interface PluginComponents {
  skills: PluginSkillComponent[];
  mcp_servers: PluginMcpComponent[];
}

// The face a `${VAR}` config request sits on: an env value, a request header,
// or a persisted transport field (command / args / cwd / url).
export type PluginMcpConfigFace = "env" | "header" | "field";

// One `${VAR}` config request in the consent dialog's "needs configuration"
// group. Nothing is read from the host environment unless the user opts in.
export interface PluginMcpConfigRequest {
  // The declaring server's map name.
  server: string;
  face: PluginMcpConfigFace;
  // The env key or header name carrying the placeholder.
  key: string;
  // The placeholder variable name (without `${` / `}`).
  var: string;
  // Whether the target key name looks like a credential (its value then goes
  // to the keychain, never the config).
  secret: boolean;
}

// One config request the user opted into reading from the host environment at
// install time.
export interface PluginMcpHostRead {
  server: string;
  face: PluginMcpConfigFace;
  key: string;
  var: string;
}

// The consent preview's transport summary for one declared server.
export type PluginPreviewMcpTransport =
  | { kind: "stdio"; command: string; args: string[]; cwd: string | null }
  | { kind: "remote"; url: string };

// One MCP server row in the consent preview.
export interface PluginPreviewMcpServer {
  name: string;
  transport: PluginPreviewMcpTransport;
  config: PluginMcpConfigRequest[];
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
  // SHA-256 of the materialized package content (ADR-0161 Decision 11); empty
  // for records written before the update path existed.
  content_digest: string;
  // The retained previous version; null until the first update.
  previous: PluginVersionSnapshot | null;
}

// One retained plugin version (ADR-0161 Decision 11): the display version, the
// version directory name, the content digest, and that version's components.
export interface PluginVersionSnapshot {
  version: string;
  dir: string;
  content_digest: string;
  components: PluginComponents;
}

// The record-file-level state (issue #1761): typed so the page can word
// "corrupt", "unsupported version", and "missing record" differently and offer
// the matching repair action.
export type PluginRecordError =
  | { kind: "Corrupt"; detail: string }
  | { kind: "UnsupportedVersion"; detail: string }
  | { kind: "Missing"; detail: string }
  | { kind: "Unreadable"; detail: string };

// What diverged for one record-owned MCP server (issue #1761).
export type PluginDriftKind =
  | "missing"
  | "display_name_changed"
  | "transport_changed";

export interface PluginOwnershipDrift {
  declared_name: string;
  kind: PluginDriftKind;
}

// One plugin row's diagnoses (issue #1761). `version_unreadable` is the
// record's active version / skills directory failing to load;
// `ownership_drift` names the record-owned MCP servers whose live config is
// missing or diverged. Both can be present at once.
export interface PluginAnomaly {
  version_unreadable: string | null;
  ownership_drift: PluginOwnershipDrift[];
}

// One listing row: the record plus its typed load-time diagnosis.
export interface PluginEntry {
  plugin: PluginRecord;
  // A healthy row carries no anomaly.
  anomaly: PluginAnomaly | null;
}

// The plugin page's listing. `error` is the record-file-level state; a
// missing file with no plugin directories is the valid empty install.
export interface PluginListing {
  plugins: PluginEntry[];
  error: PluginRecordError | null;
}

// One MCP server row in the uninstall impact list (issue #1760): its declared
// name plus the env / header keychain account names the uninstall clears.
// Account names only -- keychain values never cross IPC.
export interface PluginUninstallServerImpact {
  declared_name: string;
  env_keys: string[];
  header_keys: string[];
}

// The uninstall confirmation face (issue #1760): what the hard delete removes.
export interface PluginUninstallImpact {
  plugin_id: string;
  display_name: string;
  // Qualified runtime ids (`slug:skill-name`) of the skills that disappear.
  skills: string[];
  mcp_servers: PluginUninstallServerImpact[];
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
  // MCP servers the package declares: rendered under "will install" with
  // their transport, plus the "needs configuration" group for `${VAR}`.
  mcp_servers: PluginPreviewMcpServer[];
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

// The component-level difference between the installed record and a fetched
// candidate (issue #1759). Names are the stable keys (skill `name`, MCP
// `declared_name`); `changed` means the key is unchanged but its content is
// not.
export interface PluginDiff {
  skills_added: string[];
  skills_removed: string[];
  skills_changed: string[];
  mcp_added: string[];
  mcp_removed: string[];
  mcp_changed: string[];
}

// The manual update check's result (ADR-0161 Decision 11). Version strings are
// compared for equality only; the digest decides whether content changed.
export interface PluginUpdateCheck {
  plugin_id: string;
  current_version: string;
  new_version: string;
  available: boolean;
  requires_consent: boolean;
  // The candidate's digest; apply pins it so a moved source is re-checked.
  digest: string;
  diff: PluginDiff;
  // Added / changed servers: the re-consent face's rows.
  consent_servers: PluginPreviewMcpServer[];
}

// The apply outcome; a moved source or a missing consent surfaces the fresh
// check instead of switching the active version.
export type PluginUpdateOutcome =
  | { outcome: "applied"; plugin: PluginRecord }
  | { outcome: "no_update" }
  | { outcome: "source_changed"; check: PluginUpdateCheck }
  | { outcome: "consent_required"; check: PluginUpdateCheck };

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
  | { kind: "RecordUnsupportedVersion"; data: string }
  | { kind: "RecordChanged"; data: string }
  | { kind: "FileFailure"; data: string }
  | { kind: "InvalidGithubSource"; data: string }
  | { kind: "GithubUnreachable"; data: string }
  | { kind: "RefNotFound"; data: string }
  | { kind: "ArchiveInvalid"; data: string }
  | { kind: "DownloadTooLarge"; data: string }
  // A secret-named env / header carries a literal value; credentials belong
  // in the keychain (ADR-0161 Decision 10).
  | { kind: "SecretLiteral"; data: string }
  // A `${VAR}` request the user did not opt into (embedded), or a selected
  // host variable that is unset.
  | { kind: "McpConfigRequired"; data: string }
  // The requested plugin id is no longer in the install record (#1759).
  | { kind: "PluginNotFound"; data: string }
  // Rollback was requested without a usable retained previous version.
  | { kind: "RollbackUnavailable"; data: string }
  // A keychain account could not be cleared during uninstall (#1760); the
  // record is kept so a retry can finish.
  | { kind: "CredentialClear"; data: string };
