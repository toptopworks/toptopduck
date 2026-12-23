import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { UnlistenFn } from "@tauri-apps/api/event";
import type { AgentEntry, AgentListing, AgentUpdate } from "./types/agents";
import type { AppConfig, DefaultRuntime, ModelPosture } from "./types/app-config";
import type { BuiltinScanResult, CliToolConfig } from "./types/cli-tool";
import type {
  DatasetDescriptor,
  DatasetPrivacy,
  DeleteImpactEntry,
  DiscardImpactPreview,
  GuidanceRequest,
  LineageView,
  LoadOutcome,
  MentionDatasetRow,
  RowPage,
  SheetGuidance,
  WorkingSetRow,
} from "./types/dataset";
import type {
  DiscoveryResult,
  ImportSource,
  McpAuthStatus,
  McpProbeResult,
  McpServerConfig,
} from "./types/mcp";
import type {
  ImportItem,
  ImportMode,
  ImportOutcome,
  SkillListing,
  SkillSource,
} from "./types/skills";
import type {
  InstallReport,
  PluginListing,
  PluginMcpHostRead,
  PluginPreview,
  PluginUpdateCheck,
  PluginUpdateOutcome,
} from "./types/plugins";
import type {
  ListedWorkspaceDataset,
  WorkspaceDatasetEntry,
} from "./types/workspace-datasets";
import type { WorkspaceReferenceRow } from "./types/workspace-reference";
import type {
  ExtractionStatus,
  ListedMemorySection,
  MemoryType,
} from "./types/workspace-memory";
import type {
  PendingConflict,
  ResumeProgress,
  SaveError,
  SessionMetadata,
  SessionNamedPayload,
  SourceNotice,
  TurnProgress,
} from "./types/session";
import type {
  ProfileKeyStatus,
  ProfileTestOutcome,
  ProviderConfig,
  ProviderConfigView,
  Protocol,
} from "./types/provider";
import type { ThreadEntry, TurnOutcome } from "./types/thread";
import type {
  ApprovalAbandonedPayload,
  ApprovalRequestPayload,
  ApprovalResolvedPayload,
  ApprovalResponse,
  AuthMode,
  ParamValue,
  ToolKey,
} from "./types/approval";
import type {
  AdapterCatalogs,
  AdapterEntry,
  UserAdapterRow,
  BuiltinPostureCatalog,
  ProbeOk,
  SessionModelConfig,
  SessionRuntimeChoice,
} from "./types/runtime";

// Multi-session addressing (ADR-0056): every session-scoped function takes
// `sessionId` as its first parameter -- the backend looks up the target
// session by id. Session-AGNOSTIC functions (api key / provider config / app
// config / sessions dir) take no sessionId. The frontend tracks the ids
// itself (createSession mints one); this single-session shell holds one until
// the multi-tab UI lands in a later PRD.

/** The wire reply from `create_session` (ADR-0089): the runtime session id +
 *  the bound `recipe.json` path. Every session is persisted from creation. */
export interface CreateSessionReply {
  session_id: string;
  recipe_path: string;
}

// One recent-workspace row from the registry's LRU view (ADR-0138, issue
// #1384): the canonical path (the create_session binding value) + the
// display label (the record's title, defaulting to the directory tail -- a
// full path is never the display face). `explicit` gates the three
// user-facing surfaces that list registry records -- the sidebar's
// workspace section, the tray suffix, and the session-creation picker
// (issue #1392); `exists` lets the selector keep its existence filter on
// the now-unfiltered listing. Mirrors `commands::RecentWorkspace`.
export interface RecentWorkspace {
  path: string;
  label: string;
  explicit: boolean;
  exists: boolean;
}

// The workspace registry's LRU view (ADR-0138, issue #1384): EVERY record,
// most recently used first -- dangling directories included, so the
// sidebar's workspace section can keep a missing-directory group with a
// state hint (issue #1392). The selector filters on `exists` and slices its
// top 10; older workspaces resurface through the folder browse. Tolerant --
// an unreadable registry lists empty, and `degraded` (issue #1481) is the
// only way to tell that fallback from a genuinely empty registry.
// Mirrors `commands::WorkspaceListing`.
export interface WorkspaceListing {
  workspaces: RecentWorkspace[];
  degraded: boolean;
}

export async function listWorkspaces(): Promise<WorkspaceListing> {
  return invoke<WorkspaceListing>("list_workspaces");
}

// Rename a workspace record (issue #1392): the display title only -- the
// directory and its path never rewrite, duplicate titles allowed.
export async function renameWorkspace(path: string, title: string): Promise<void> {
  return invoke<void>("rename_workspace", { path, title });
}

// Remove a workspace record (issue #1392): a ledger edit, not a filesystem
// delete -- the directory stays and the bound sessions fall back to the
// sidebar's recent list.
export async function removeWorkspace(path: string): Promise<void> {
  return invoke<void>("remove_workspace", { path });
}

// Mint a named workspace (issue #1393): the backend re-validates the name
// (trim, 1-64 chars, no path-illegal characters) as the trust boundary,
// creates `{workspaces root}/<name>/`, and records it titled. An existing
// same-name directory comes back as-is with its existing label -- the
// "select the existing one" ruling.
export async function createWorkspace(name: string): Promise<RecentWorkspace> {
  return invoke<RecentWorkspace>("create_workspace", { name });
}

// The register-an-existing-directory reply (issue #1477): the listing
// projection plus the honest idempotency marker -- `record_existed` true
// means the directory already carried a registry record (the LRU bump +
// one-way explicit upgrade; the title kept). Mirrors
// `commands::RegisteredWorkspace`; the snake_case field follows the wire
// projection convention (the datasets faces' `reference_name` et al.).
export interface RegisteredWorkspace extends RecentWorkspace {
  record_existed: boolean;
}

// Register an existing directory as a workspace (issue #1477): the
// no-session registration path behind the sidebar create modal's
// source-folder branch. The backend validates strictly (exists + is_dir;
// the canonicalize expands 8.3 spellings) and re-validates a non-blank
// title as the trust boundary; a null title falls back to the directory
// tail. Idempotent on an already-recorded directory.
export async function registerWorkspaceDirectory(
  path: string,
  title: string | null,
): Promise<RegisteredWorkspace> {
  return invoke<RegisteredWorkspace>("register_workspace_directory", {
    path,
    title,
  });
}

// --- Workspace shared datasets (ADR-0141) ----------------------------------

// The panel's list face: every manifest entry, flagged (not hidden) when its
// store file is missing. `workspace` is the canonical path the sidebar's
// listing projection carries.
export async function listWorkspaceDatasets(
  workspace: string,
): Promise<ListedWorkspaceDataset[]> {
  return invoke<ListedWorkspaceDataset[]>("list_workspace_datasets", { workspace });
}

// Add a source file to the workspace store (content-keyed; a repeated
// content hits the store and skips conversion). Runs the copy-in off the UI
// thread server-side.
export async function addWorkspaceDataset(
  workspace: string,
  path: string,
): Promise<WorkspaceDatasetEntry> {
  return invoke<WorkspaceDatasetEntry>("add_workspace_dataset", { workspace, path });
}

// Read an .xlsx workbook for the shared face's guided import (issue #1552):
// every visible non-blank sheet's two-state + previews, and the full parse parks
// server-side keyed by (workspace, path) so the dialog's paging never
// re-reads the file. A superseding preview replaces the park.
export async function previewWorkspaceDataset(
  workspace: string,
  path: string,
): Promise<GuidanceRequest> {
  return invoke<GuidanceRequest>("preview_workspace_dataset", { workspace, path });
}

// Add a workbook's checked sheets as shared datasets, after a preview round
// trip gathered the per-sheet rectify choices. One entry lands per checked
// sheet.
export async function addWorkspaceDatasetGuided(
  workspace: string,
  path: string,
  guidance: SheetGuidance[],
): Promise<WorkspaceDatasetEntry[]> {
  return invoke<WorkspaceDatasetEntry[]>("add_workspace_dataset_guided", {
    workspace,
    path,
    guidance,
  });
}

// Fetch one preview window for a sheet parked by previewWorkspaceDataset:
// rows [offset, offset + limit) rendered as strings, served from the parked
// parse. Rejects when the (workspace, path, sheet) triple no longer matches
// (committed / discarded / superseded).
export async function workspaceDatasetPreviewWindow(
  workspace: string,
  path: string,
  sheetName: string,
  offset: number,
  limit: number,
): Promise<string[][]> {
  return invoke<string[][]>("workspace_dataset_preview_window", {
    workspace,
    path,
    sheetName,
    offset,
    limit,
  });
}

// Drop a parked preview parse (the dialog-cancel path). Idempotent; a
// reject leaks nothing (the park dies with the process), so callers treat
// it best-effort.
export async function discardWorkspaceDatasetPreview(
  workspace: string,
  path: string,
): Promise<void> {
  await invoke<void>("discard_workspace_dataset_preview", { workspace, path });
}

// Remove a shared dataset: the manifest drops the name immediately; bound
// sessions keep their hard links until they end.
export async function removeWorkspaceDataset(
  workspace: string,
  referenceName: string,
): Promise<void> {
  return invoke<void>("remove_workspace_dataset", { workspace, referenceName });
}

// Replace a shared dataset's content under the stable name.
export async function replaceWorkspaceDataset(
  workspace: string,
  referenceName: string,
  path: string,
): Promise<WorkspaceDatasetEntry> {
  return invoke<WorkspaceDatasetEntry>("replace_workspace_dataset", {
    workspace,
    referenceName,
    path,
  });
}

// Rename a shared dataset's display label (ADR-0037's dual-name scheme on
// the shared face): the reference name and the resume triple are untouched.
export async function renameWorkspaceDataset(
  workspace: string,
  referenceName: string,
  newDisplay: string,
): Promise<WorkspaceDatasetEntry> {
  return invoke<WorkspaceDatasetEntry>("rename_workspace_dataset", {
    workspace,
    referenceName,
    newDisplay,
  });
}

// Update a shared dataset's privacy -- a workspace-level asset attribute,
// effective for every bound session on its next turn.
export async function setWorkspaceDatasetPrivacy(
  workspace: string,
  referenceName: string,
  privacy: DatasetPrivacy,
): Promise<WorkspaceDatasetEntry> {
  return invoke<WorkspaceDatasetEntry>("set_workspace_dataset_privacy", {
    workspace,
    referenceName,
    privacy,
  });
}

// List a workspace's memory entries (issue #1529, calibrated by #1530):
// the read-only panel's face -- rows carry the reveal target path, plus
// the index usage percentage the color scale renders. A workspace without
// a memory directory lists empty (the zero-footprint fresh workspace).
export async function listWorkspaceMemory(
  workspace: string,
): Promise<ListedMemorySection> {
  return invoke<ListedMemorySection>("list_workspace_memory", { workspace });
}

// List the USER-level memory entries (issue #1531): the app-domain layer
// shared across workspaces. Read-only -- the layer is hand-written files
// only (no create form), so this and the folder open are its whole panel
// surface.
export async function listUserMemory(): Promise<ListedMemorySection> {
  return invoke<ListedMemorySection>("list_user_memory");
}

// Read a workspace's memory toggle (issue #1529): on unless the record
// opted out (the default-on posture).
export async function getWorkspaceMemoryEnabled(
  workspace: string,
): Promise<boolean> {
  return invoke<boolean>("get_workspace_memory_enabled", { workspace });
}

// Write a workspace's memory toggle (issue #1529): off stops the built-in
// engine's memory injection and deactivates the panel's list.
export async function setWorkspaceMemoryEnabled(
  workspace: string,
  enabled: boolean,
): Promise<void> {
  return invoke<void>("set_workspace_memory_enabled", { workspace, enabled });
}

// Read a workspace's extraction toggle (issue #1530): off unless the
// record opted in (the write path's own gate).
export async function getWorkspaceAutoExtraction(
  workspace: string,
): Promise<boolean> {
  return invoke<boolean>("get_workspace_auto_extraction", { workspace });
}

// Write a workspace's extraction toggle (issue #1530).
export async function setWorkspaceAutoExtraction(
  workspace: string,
  enabled: boolean,
): Promise<void> {
  return invoke<void>("set_workspace_auto_extraction", { workspace, enabled });
}

// Read a workspace's latest extraction status (issue #1530): the panel's
// three-state face. Null = no extraction ever ran for this workspace.
export async function getWorkspaceExtractionStatus(
  workspace: string,
): Promise<ExtractionStatus | null> {
  return invoke<ExtractionStatus | null>(
    "get_workspace_extraction_status",
    { workspace },
  );
}

// Create a memory from the panel's form (issue #1538): the host stamps
// `source: manual` + today's date; the type is the four-category string.
export async function createWorkspaceMemory(
  workspace: string,
  memory: { title: string; description: string; type: MemoryType },
): Promise<void> {
  return invoke<void>("create_workspace_memory", {
    workspace,
    title: memory.title,
    description: memory.description,
    memoryType: memory.type,
  });
}

// Delete a workspace memory from the panel's row action (issue #1591):
// the backend guards the file name and the index self-heals on the next
// read. Workspace-layer only -- the user layer has no delete.
export async function deleteWorkspaceMemory(
  workspace: string,
  file: string,
): Promise<void> {
  return invoke<void>("delete_workspace_memory", { workspace, file });
}

// Open the workspace's memory directory (issue #1538): the backend creates
// the directory family on demand (the zero-footprint fresh workspace
// included) and returns the absolute path for the opener.
export async function openWorkspaceMemoryDir(
  workspace: string,
): Promise<string> {
  return invoke<string>("open_workspace_memory_dir", { workspace });
}

// Open the user-level memory directory (issue #1531): the app-domain
// `memory/` root, created on demand -- the hand-write entry point.
export async function openUserMemoryDir(): Promise<string> {
  return invoke<string>("open_user_memory_dir");
}

// Create a new session (ADR-0056/0089): the backend builds an independent
// in-memory DuckDB instance + per-session cancel token, binds them to a
// backend-generated id (UUID), AND immediately persists by creating a
// per-session directory + initial recipe.json. This is the `+ tab` action.
// `workspace` (ADR-0137/0138, issue #1384): the directory to bind as the
// session's workspace; null keeps the default lazy-mint behavior (the first
// disk-need moment mints a timestamped workspace).
export async function createSession(
  workspace?: string | null,
): Promise<CreateSessionReply> {
  return invoke<CreateSessionReply>("create_session", { workspace: workspace ?? null });
}

// Close a session (ADR-0055): fire cancel + mark closing + remove from the
// store. Returns immediately; an in-flight ask's post-check discards its turn.
// After this, calls targeting the id reject as unknown session.
// Returns true when ADR-0089 Decision 6 cleaned up the per-session directory
// (empty timeline); false for a normal close where the session stays on disk.
export async function closeSession(sessionId: string): Promise<boolean> {
  return invoke<boolean>("close_session", { sessionId });
}

/** One row from `list_live_sessions` (issue #842): a live backend session the
 * reloaded frontend can re-adopt. The consumer rule is close-when
 * `in_flight` is true OR `recipe_path` is null -- a null path is never
 * adoptable whatever the flag says. `recipe_path` / `session_name` are null for
 * an unbound session or when any holder occupied the session lock at sweep
 * time (an in-flight turn, a transient command, a poisoned lock). */
export interface LiveSessionEntry {
  session_id: string;
  recipe_path: string | null;
  session_name: string | null;
  in_flight: boolean;
}

// Enumerate the store's live sessions (issue #842): the frontend's startup
// re-adoption sweep after a webview reload wiped its open-session set while
// the backend sessions (and their canonical single-writer keys) stayed alive.
// Empty on a normal cold start -- no reload happened, nothing to re-adopt.
export async function listLiveSessions(): Promise<LiveSessionEntry[]> {
  return invoke<LiveSessionEntry[]>("list_live_sessions");
}

// Close a session AND wait for the canonical single-writer key to be released
// (ADR-0063). The delete path's variant: blocks (<=120s, aligned to ADR-0021
// REQUEST_TIMEOUT) until the in-flight ask's Arc clone drops and Session::Drop
// runs, so delete_session's try_acquire gate sees the key free. Resolves at
// once when no ask is in flight. The plain closeSession (above) stays
// fire-and-forget -- this is the delete-only wait variant.
export async function closeSessionAndWaitRelease(
  sessionId: string,
): Promise<void> {
  await invoke<void>("close_session_and_wait_release", { sessionId });
}

export async function ingestFile(sessionId: string, path: string): Promise<LoadOutcome> {
  return invoke<LoadOutcome>("ingest_file", { sessionId, path });
}

// Ingest an external directory as a reference-form dataset (ADR-0156):
// the user-exclusive creation face. Synchronous LoadOutcome -- no
// NeedsGuidance branch exists on the directory face.
export async function ingestDirectory(sessionId: string, path: string): Promise<LoadOutcome> {
  return invoke<LoadOutcome>("ingest_directory", { sessionId, path });
}

// Re-ingest an Excel workbook with the user's guided rectify choices
// (ADR-0015/0042), after a NeedsGuidance outcome.
export async function ingestFileGuided(
  sessionId: string,
  path: string,
  guidance: SheetGuidance[],
): Promise<LoadOutcome> {
  return invoke<LoadOutcome>("ingest_file_guided", { sessionId, path, guidance });
}

// Fetch one preview window for a sheet parked on the guided-load dialog
// (issue #750): rows [offset, offset + limit) rendered as strings, served
// from the parse the NeedsGuidance outcome retained server-side -- zero
// workbook re-parse per page. Rejects when the (path, sheet) pair no longer
// matches the retained guidance (committed / discarded / superseded).
export async function guidanceWindow(
  sessionId: string,
  path: string,
  sheetName: string,
  offset: number,
  limit: number,
): Promise<string[][]> {
  return invoke<string[][]>("guidance_window", {
    sessionId,
    path,
    sheetName,
    offset,
    limit,
  });
}

// Drop the session's retained guided-load parse (issue #750): the dialog's
// cancel path. Commit already drops it server-side; this covers cancel. The
// caller fires it best-effort (a reject means nothing leaks -- the retention
// is session-ephemeral).
export async function discardGuidedRetention(sessionId: string): Promise<void> {
  await invoke<void>("discard_guided_retention", { sessionId });
}

// Each row rides its derived origin (issue #1597): uploaded / shared / the
// materialized result_N, read from the backend's runtime truth at list time.
export async function listWorkingSet(sessionId: string): Promise<WorkingSetRow[]> {
  return invoke<WorkingSetRow[]>("list_working_set", { sessionId });
}

// The composer "@" picker's candidate list (ADR-0160 D3). Pre-assigns the
// unmounted shared entries' session aliases (dead-card reservation) -- the
// call is read-plus-reserve, not pure read.
export async function listMentionDatasets(sessionId: string): Promise<MentionDatasetRow[]> {
  return invoke<MentionDatasetRow[]>("list_mention_datasets", { sessionId });
}

// Composer "@" file-reference candidates (ADR-0160 D4): non-data files and
// directories inside a workspace. `root` is the workspace root; an empty
// `query` lists the root's direct children. The backend ranks and caps.
export async function searchWorkspaceReferences(
  root: string,
  query: string,
  limit: number,
): Promise<WorkspaceReferenceRow[]> {
  return invoke<WorkspaceReferenceRow[]>("search_workspace_references", {
    root,
    query,
    limit,
  });
}

export async function activeDataset(sessionId: string): Promise<DatasetDescriptor | null> {
  return invoke<DatasetDescriptor | null>("active_dataset", { sessionId });
}

// Rename a dataset's display label (ADR-0037, issue #8): display-only -- the
// reference name is untouched, so SQL / recipe / active references stay valid.
// Rejects an unknown reference or a label already shown by another dataset; the
// backend rejects with the typed `SessionError::RenameDataset` (issue #121).
export async function renameDataset(
  sessionId: string,
  referenceName: string,
  newDisplay: string,
): Promise<DatasetDescriptor> {
  return invoke<DatasetDescriptor>("rename_dataset", { sessionId, referenceName, newDisplay });
}

// Re-upload onto an existing dataset's reference name (ADR-0042, issue #11): a
// fresh snapshot takes over the name; the old one is discarded. Distinct from
// ingestFile (add) -- the reference name to take over is explicit.
export async function replaceSource(
  sessionId: string,
  referenceName: string,
  path: string,
): Promise<LoadOutcome> {
  return invoke<LoadOutcome>("replace_source", { sessionId, referenceName, path });
}

// Remove a source dataset from the working set (issue #38/#39, ADR-0040).
export async function removeSource(sessionId: string, referenceName: string): Promise<void> {
  await invoke<void>("remove_source", { sessionId, referenceName });
}

// Discard a materialized result (issue #1712, ADR-0158): soft-invalidate the
// result and its transitive downstream results. Rows and physical tables stay;
// tool references and the LLM window drop it. Rejects with the typed
// `SessionError::DiscardResult` (NotFound / NotMaterialized).
export async function discardResult(
  sessionId: string,
  referenceName: string,
): Promise<void> {
  await invoke<void>("discard_result", { sessionId, referenceName });
}

// Preview the discard impact of one result (issue #1712): the downstream
// results it would invalidate plus the table that would become the next
// question's default. Read-only and lenient; the discard never depends on it.
export async function previewDiscardImpact(
  sessionId: string,
  referenceName: string,
): Promise<DiscardImpactPreview> {
  return invoke<DiscardImpactPreview>("preview_discard_impact", {
    sessionId,
    referenceName,
  });
}

// The read-only upstream lineage view for one result (ADR-0159): direct and
// transitive dependencies with precision, conservative sentinels, and the
// invalidating event for a stale node. Derived backend-side; no mutation.
export async function resultLineage(
  sessionId: string,
  referenceName: string,
): Promise<LineageView> {
  return invoke<LineageView>("result_lineage", { sessionId, referenceName });
}

// Preview the delete impact of one source (issue #1063): the live results a
// removal would mark stale, resolved to display labels in ascending result
// order. Read-only and lenient (an unknown reference yields an empty list),
// so the confirm dialogs render it while the delete itself never depends on
// it.
export async function previewDeleteImpact(
  sessionId: string,
  referenceName: string,
): Promise<DeleteImpactEntry[]> {
  return invoke<DeleteImpactEntry[]>("preview_delete_impact", { sessionId, referenceName });
}

// Set a dataset's privacy controls (ADR-0011, issue #9 slice 5).
export async function setDatasetPrivacy(
  sessionId: string,
  referenceName: string,
  privacy: DatasetPrivacy,
): Promise<DatasetDescriptor> {
  return invoke<DatasetDescriptor>("set_dataset_privacy", { sessionId, referenceName, privacy });
}

// Ask one question (PRD #1) against the named session: run one turn and return
// its ADR-0028 outcome (result / textual / failed / cancelled). The staged
// skill names (ADR-0112 picker channel, calibrated by ADR-0119) are
// materialized at submit as the turn's user invocations. Empty and absent are
// equivalent -- the Rust command entry normalizes both through one Option
// fold, the single rule; callers pass the array unconditionally (issue #992).
export async function askQuestion(
  sessionId: string,
  question: string,
  skillInvocations: string[],
): Promise<TurnOutcome> {
  return invoke<TurnOutcome>("ask", { sessionId, question, skillInvocations });
}

// Cancel the named session's in-flight turn (ADR-0021, issue #28). Fires THAT
// session's cancel token (per-session, ADR-0056).
export async function cancelQuery(sessionId: string): Promise<void> {
  await invoke<void>("cancel", { sessionId });
}

// Read the named session's conversation thread (ADR-0028/0039/0040).
export async function conversation(sessionId: string): Promise<ThreadEntry[]> {
  return invoke<ThreadEntry[]>("conversation", { sessionId });
}

// Read one page of a dataset's rows from the named session (ADR-0024).
export async function readRows(
  sessionId: string,
  referenceName: string,
  offset: number,
  limit: number,
): Promise<RowPage> {
  return invoke<RowPage>("read_rows", { sessionId, referenceName, offset, limit });
}

// Read every row of a dataset from the named session as TSV text (header row
// leading, tab/CR/LF sanitized) -- the full-result clipboard payload, not
// clamped by the display page cap and never stitched from pages (issue #769).
// `confirmed` clears the full-pull confirm gate (issue #779): a result over
// the backend threshold refuses with RowReadError::TooLarge until re-sent
// with true; a cancel observed mid-scan rejects with RowReadError::Cancelled.
export async function readRowsTsv(
  sessionId: string,
  referenceName: string,
  confirmed: boolean,
): Promise<string> {
  return invoke<string>("read_rows_tsv", { sessionId, referenceName, confirmed });
}

// Export every row of a dataset as UTF-8 CSV (BOM + header row) to a
// user-chosen path. The native save dialog runs before this call, so a cancel
// never reaches the backend (issue #769). `confirmed` clears the full-pull
// confirm gate (issue #779) -- same TooLarge / Cancelled contract as
// readRowsTsv.
export async function exportRowsCsv(
  sessionId: string,
  referenceName: string,
  path: string,
  confirmed: boolean,
): Promise<void> {
  return invoke<void>("export_rows_csv", { sessionId, referenceName, path, confirmed });
}

// Write one export payload (the chart PNG / SVG, issue #1093) to the path the
// native save dialog returned. Same contract as exportRowsCsv: the picker runs
// before this call, so a cancel never reaches the backend. Bytes ride IPC as a
// JSON number array (invoke's default body) -- chart payloads are tens of KB,
// far under any frame concern.
export async function writeExportFile(path: string, bytes: Uint8Array): Promise<void> {
  await invoke<void>("write_export_file", { path, bytes: Array.from(bytes) });
}

// --- LLM provider key + config (issue #29, ADR-0007/0019/0029) -------------
//
// Session-AGNOSTIC (ADR-0056): no sessionId. The API key crosses IPC exactly
// once (here, into Rust), is stored in the OS keychain, and thereafter the
// frontend learns only a boolean. The webview holds no key and makes no HTTP
// egress -- all LLM calls are placed by the Rust core (ADR-0029).

export async function setApiKey(key: string): Promise<void> {
  await invoke<void>("set_api_key", { key });
}

export async function clearApiKey(): Promise<void> {
  await invoke<void>("clear_api_key");
}

export async function getProviderConfig(): Promise<ProviderConfigView> {
  return invoke<ProviderConfigView>("get_provider_config");
}

export async function setProviderConfig(config: ProviderConfig): Promise<ProviderConfigView> {
  return invoke<ProviderConfigView>("set_provider_config", { config });
}

// Per-profile key management (issue #153, ADR-0064/0029). The Profiles UI edits
// keys for ANY profile, not just the active one. Each profile's key lives in its
// own keychain slot `key-<profile_id>`; the frontend learns only booleans,
// never the key (ADR-0029 invariant 3). The active-profile STATUS rides
// getProviderConfig (above) -- its keychain_fault drives the header indicator.

// One entry per profile currently in app-config: the profile id plus whether its
// keychain slot holds a key. Profile RECORDS stay single-sourced from
// app-config; this overlays only the key status. Read-only -- cannot refuse.
export async function listProviderProfiles(): Promise<ProfileKeyStatus[]> {
  return invoke<ProfileKeyStatus[]>("list_provider_profiles");
}

// Store the key for the named profile (ADR-0029 one-shot transfer; the key
// never returns across IPC). Returns the NEW has_key so the UI updates its
// overlay without a re-fetch. `profileId` is the opaque profile id; it need not
// match a saved profile yet (a freshly-minted id before Save is a valid target).
export async function setProfileKey(profileId: string, key: string): Promise<boolean> {
  return invoke<boolean>("set_profile_key", { profileId, key });
}

// Remove the key for the named profile (idempotent). Returns the NEW has_key
// (false on success). A keychain error rejects with StoreCommandError so the UI
// can tell the user the key did not come out (ADR-0029 trust root).
export async function clearProfileKey(profileId: string): Promise<boolean> {
  return invoke<boolean>("clear_profile_key", { profileId });
}

// Run a connection preflight against the named profile (issue #236, ADR-0070).
// The backend reads the profile's stored key from the OS keychain by profileId
// (ADR-0029 -- the key never crosses IPC) and probes the caller-supplied
// endpoint (the edit form's CURRENT protocol/base_url/model values, so a user
// who edits base_url and re-tests does not have to save first -- ADR-0070 Why
// 3). Returns the six-state ProfileTestOutcome classification; the listed
// models feed the model dropdown (NOT persisted -- ADR-0038).
export async function testProfile(
  profileId: string,
  protocol: Protocol,
  baseUrl: string,
  model: string | null,
  // One-shot add-mode override (issue #735, ADR-0070 calibration): the draft
  // key the add form buffers before the profile (and its keychain entry)
  // exists. Passed explicitly as null when absent so Rust's Option<String>
  // sees None regardless of how Tauri treats a missing field.
  key?: string,
): Promise<ProfileTestOutcome> {
  return invoke<ProfileTestOutcome>("test_profile", {
    profileId,
    protocol,
    baseUrl,
    model,
    key: key ?? null,
  });
}

// --- Cross-session persistence (issue #48, ADR-0034/0036) -----------------

// Open a recipe.json and resume the named session WITHIN THE SAME session_id
// (ADR-0056: open reuses the id; it does NOT create a new session). Runs off
// the UI thread; a `resume-progress` event fires per source / replayed turn.
export async function openRecipe(sessionId: string, path: string): Promise<void> {
  await invoke<void>("open_recipe", { sessionId, path });
}

// Subscribe to resume-progress events (ADR-0034/0059 visible progress, issue
// #76). Each event carries the addressing sessionId so a multi-session frontend
// filters the global broadcast; a single-session shell reads `.event` directly.
export async function onResumeProgress(
  cb: (ev: ResumeProgress) => void,
): Promise<UnlistenFn> {
  return listen<ResumeProgress>("resume-progress", (e) => cb(e.payload));
}

// Subscribe to turn-progress events (ADR-0059 discrete feedback, calibrated
// to the tool-call event stream by ADR-0078, issue #297). Each event carries
// the addressing sessionId + a TurnPhase event: Thinking (with the 1-based
// step) or the ToolCallStarted / ToolCallCompleted pair around each dispatch.
// The events never enter the TurnOutcome contract; they are observer
// feedback only.
export async function onTurnProgress(
  cb: (ev: TurnProgress) => void,
): Promise<UnlistenFn> {
  return listen<TurnProgress>("turn-progress", (e) => cb(e.payload));
}

// Subscribe to session-named events (issue #1353, calibrating ADR-0089
// Decision 4). Fired exactly once when a session's first question is
// accepted -- before the turn settles -- carrying the addressing sessionId
// (ADR-0056) and the landed name. The shell patches the open-set entry so
// the sidebar + session header show the name immediately; the
// terminal-state chain still corrects the persisted display_name after.
export async function onSessionNamed(
  cb: (ev: SessionNamedPayload) => void,
): Promise<UnlistenFn> {
  return listen<SessionNamedPayload>("session-named", (e) => cb(e.payload));
}

// List every persisted recipe.json session's metadata for the cold-start sidebar
// (ADR-0060/0061, issue #76). The backend scans the managed sessions directory
// (ADR-0089) and derives each entry from its recipe + mtime; unreadable paths
// are skipped. recipe_path is the recipe.json path -- pass it back to openRecipe to
// resume. `includeArchived` (ADR-0127; #1403) appends the archived rows
// (mtime desc) after the pinned block + unarchived mtime-desc block. The
// shell's only caller always passes it since #1403 (the search modal's
// archived partition); the default response still excludes them, and the
// tray consumes only the unarchived partition.
export async function listSessions(
  opts?: { includeArchived?: boolean },
): Promise<SessionMetadata[]> {
  return invoke<SessionMetadata[]>("list_sessions", {
    includeArchived: opts?.includeArchived ?? false,
  });
}

// Pin or unpin a persisted session (ADR-0127, issue #1174). Organization
// state lives in the sessions-root sidecar keyed by the session-directory
// uuid -- the recipe.json is never rewritten. Unknown paths are idempotent no-ops
// backend-side; pinning an archived session is a no-op (mutual exclusion).
// `path` is the recipe.json file path (SessionMetadata.recipe_path).
export async function setSessionPinned(path: string, pinned: boolean): Promise<void> {
  await invoke<void>("set_session_pinned", { path, pinned });
}

// Archive or restore a persisted session (ADR-0127, issue #1174). Archiving
// removes the session from `pinned` and adds it to `archived` in the SAME
// atomic sidecar write, so an archived-but-pinned intermediate is never
// observable. Same path-guard + idempotence posture as setSessionPinned.
export async function setSessionArchived(
  path: string,
  archived: boolean,
): Promise<void> {
  await invoke<void>("set_session_archived", { path, archived });
}

// Delete a persisted recipe.json file (ADR-0060, issue #81). The frontend closes the
// session first when it is open, then calls this. The backend removes the
// per-session directory; a missing file is idempotent success.
// `path` is the recipe.json file path (the SessionMetadata.recipe_path from listSessions).
export async function deleteSession(path: string): Promise<void> {
  await invoke<void>("delete_session", { path });
}

// Rename the OPEN session bound to `sessionId` (ADR-0060, issue #81). Sets the
// recipe header name and rewrites the bound recipe.json; the bound path is untouched.
// For a never-saved session the name is held in memory until save-as.
export async function renameSession(
  sessionId: string,
  newName: string,
): Promise<string> {
  return invoke<string>("rename_session", { sessionId, newName });
}

// Read the OPEN session's current display name (ADR-0089 Decision 4). After the
// first terminal turn auto-names the session, the frontend calls this to sync
// the sidebar entry + session header with the backend's auto-generated name.
export async function getSessionName(sessionId: string): Promise<string> {
  return invoke<string>("get_session_name", { sessionId });
}

// Rename a CLOSED recipe.json recipe's session_name in place (ADR-0060, issue #81).
// `path` is the recipe.json file path (SessionMetadata.recipe_path). The backend reads
// the recipe, rewrites the header, atomic-saves -- no DuckDB instance is built.
// Refuses a path currently held open (rename those via renameSession by id).
export async function renamePersistedSession(
  path: string,
  newName: string,
): Promise<void> {
  await invoke<void>("rename_persisted_session", { path, newName });
}

// Read + clear the named session's most recent per-turn persistence failure
// (ADR-0034/0035 honest signal). Returns the typed SaveError (issue #120) so
// the banner renders the failure kind via the locale catalog instead of
// matching a backend Display string; null after a clean save.
export async function takePersistError(sessionId: string): Promise<SaveError | null> {
  return invoke<SaveError | null>("take_persist_error", { sessionId });
}

// NON-consuming snapshot of the named session's pending external-change
// conflict (issue #1715): the poll channel for the conflict decision face.
// Consuming here would drop the signal between polls: while the conflict is
// pending the suspended write never re-runs the external-change check, so a
// taken-and-lost value leaves the UI reading auto-saved until the NEXT
// settle's auto-write re-arms the conflict -- the poll loses its idempotency
// (the clobber itself stays unreachable; the re-armed write withholds).
export async function peekPendingConflict(
  sessionId: string,
): Promise<PendingConflict | null> {
  return invoke<PendingConflict | null>("peek_pending_conflict", { sessionId });
}

// Resolve a pending conflict with "Keep Mine" (ADR-0035 D3 / issue #1715):
// force-write the in-memory recipe over the externally-edited file and
// resume auto-writes. The write outcome rides the payload like
// `takePersistError`: null = resolved, a SaveError = the resolution write
// itself failed (the conflict stays pending).
export async function conflictKeepMine(
  sessionId: string,
): Promise<SaveError | null> {
  return invoke<SaveError | null>("conflict_keep_mine", { sessionId });
}

// Resolve a pending conflict with "Save As New" (ADR-0035 D3 / issue #1715):
// write the in-memory recipe to the user-picked `newPath`, re-bind, and
// release the old single-writer key. Payload semantics mirror
// `conflictKeepMine`.
export async function conflictSaveAsNew(
  sessionId: string,
  newPath: string,
): Promise<SaveError | null> {
  return invoke<SaveError | null>("conflict_save_as_new", { sessionId, newPath });
}

// Read + clear the named session's resume-hit source status notices
// (ADR-0136): a watermark-hit open succeeded even though a source file is
// missing or changed since settle. Drained once after an open; later calls
// return an empty list.
export async function takeSourceNotices(sessionId: string): Promise<SourceNotice[]> {
  return invoke<SourceNotice[]>("take_source_notices", { sessionId });
}

// --- App-level config (issue #53, ADR-0038) --------------------------------
//
// Session-AGNOSTIC (ADR-0056): no sessionId.

export async function getAppConfig(): Promise<AppConfig> {
  return invoke<AppConfig>("get_app_config");
}

export async function setAppConfig(config: AppConfig): Promise<AppConfig> {
  return invoke<AppConfig>("set_app_config", { config });
}

// --- Managed sessions directory (issue #452, ADR-0089 Decision 2) ----------
//
// Session-AGNOSTIC (ADR-0056): no sessionId. The dedicated IPC validates the
// path (exists + writable) + persists to app-config + updates the in-memory
// SessionsRoot live, returning the updated AppConfig. Unlike set_app_config,
// this carries the SessionsRoot side-effect (no restart needed).

// Set the managed sessions directory. Validates + persists + updates the live
// root. Returns the updated AppConfig so the frontend syncs state without a
// re-fetch. The sidebar (list_sessions) re-scans the new directory on the
// caller's next refresh.
export async function setSessionsDir(path: string | null): Promise<AppConfig> {
  return invoke<AppConfig>("set_sessions_dir", { path });
}

// Set the default runtime new sessions start on (ADR-0098 Decision 2, issue
// #569; a resume continues the session's own last runtime since ADR-0102 --
// the default stays the fallback for a pre-#589 recipe without the field).
// Returns the updated AppConfig so the caller syncs state without a re-fetch.
// An external id must name a `listAdapters` adapter (unknown ids reject --
// UnknownAdapter); the adapter does NOT need to be detected: the preference
// persists and startup resolution degrades per-start (ADR-0098 Decision 3).
export async function setDefaultRuntime(runtime: DefaultRuntime): Promise<AppConfig> {
  return invoke<AppConfig>("set_default_runtime", { runtime });
}

// --- Startup model posture backfill (ADR-0100, issue #581) ------------------
//
// Session-AGNOSTIC (ADR-0056): keyed by adapter id, not sessionId. The
// composer bar reads the backfill entry via getLastModelPosture and clears
// it via clearLastModelPosture.

// Read one adapter's backfill posture: the model + thought-level a NEW session
// on that adapter starts with (selected + injected). Never refuses -- no entry
// (never chosen) and a cleared entry both read as the empty posture
// (null/null), i.e. an unselected "default (recommended)" start.
export async function getLastModelPosture(adapterId: string): Promise<ModelPosture> {
  return invoke<ModelPosture>("get_last_model_posture", { adapterId });
}

// Clear one adapter's backfill posture (ADR-0100 Decision 3): the posture
// cascade's "default (recommended)" row -- the next new session on that
// adapter starts unselected again, so the backfill never makes an explicit
// clear pointless. The id must name a `listAdapters` adapter (the same
// table-membership contract as setDefaultRuntime; detection not required).
// Returns the updated AppConfig so the caller syncs state without a re-fetch.
export async function clearLastModelPosture(adapterId: string): Promise<AppConfig> {
  return invoke<AppConfig>("clear_last_model_posture", { adapterId });
}

// Read the built-in runtime's startup posture (ADR-0154): the model +
// thought-level a NEW built-in session on the active endpoint starts with.
// No arguments by design -- the backend derives the entry from the active
// profile's endpoint, so the frontend carries no key knowledge and the read
// can never target another endpoint's entry. Never refuses: no entry reads
// as the empty posture (null/null).
export async function getBuiltinLastModelPosture(): Promise<ModelPosture> {
  return invoke<ModelPosture>("get_builtin_last_model_posture");
}

// Read the current sessions directory's resolved path string. Used for the
// settings display + revealItemInDir target + the directory-picker defaultPath.
export async function getSessionsDir(): Promise<string> {
  return invoke<string>("get_sessions_dir");
}

// --- User-configured external MCP servers (ADR-0076, issue #301) ---------
//
// CRUD over a user's external MCP servers + per-secret keychain storage.
// The server config + its NON-SECRET env values live in the independent
// versioned `<app_data>/mcp.json` registry (ADR-0166 Decision 1), read and
// written through the dedicated IPC commands below; a SECRET env value lives
// in the OS keychain under mcp-<id>-<env_key> and crosses IPC exactly once
// here (into Rust), never back out (ADR-0029 invariant 3).

// List every configured MCP server. A missing registry file is the empty
// list; a corrupt / unknown-version file rejects with the typed
// StoreCommandError::McpRegistryUnreadable so the settings pane can surface
// the error + reset entry without affecting other preferences.
export async function listMcpServers(): Promise<McpServerConfig[]> {
  return invoke<McpServerConfig[]>("list_mcp_servers");
}

// Upsert one MCP server. Send an empty `id` for a new server (Rust mints a uuid
// v4); send the existing id to edit. Rust fills `display_name` from the id when
// empty. Returns the finalized config (with the stable id) so the UI can address
// the server in subsequent secret calls.
export async function upsertMcpServer(server: McpServerConfig): Promise<McpServerConfig> {
  return invoke<McpServerConfig>("upsert_mcp_server", { server });
}

// Delete one MCP server by id (idempotent). Returns the updated full list so
// the settings pane syncs without a re-fetch.
export async function deleteMcpServer(id: string): Promise<McpServerConfig[]> {
  return invoke<McpServerConfig[]>("delete_mcp_server", { id });
}

// Reset the MCP registry to the empty document (the corrupt-read recovery
// entry). Overwrites a corrupt / unknown-version file atomically; returns the
// empty list.
export async function resetMcpRegistry(): Promise<McpServerConfig[]> {
  return invoke<McpServerConfig[]>("reset_mcp_registry");
}

// --- Registered CLI tools (issue #671, ADR-0108/0109) -----------------------

// Upsert one CLI tool registration. The backend validates (kebab-case name,
// reserved-name collisions, argv-template/param-table consistency) then
// read-modify-writes the app-config registry. Returns the updated FULL
// app-config (ADR-0109 Decision 9 -- the frontend syncs its snapshot from
// the return value, no re-fetch).
export async function upsertCliTool(tool: CliToolConfig): Promise<AppConfig> {
  return invoke<AppConfig>("upsert_cli_tool", { tool });
}

// Remove one CLI tool registration by name (idempotent; a builtin entry is
// refused -- disabling is the single shutdown axis). Returns the updated
// full app-config.
export async function removeCliTool(name: string): Promise<AppConfig> {
  return invoke<AppConfig>("remove_cli_tool", { name });
}

// Restore one builtin CLI registration to the shipped definition (issue
// #676, ADR-0109 Decision 2): the tracked fields return to the baseline and
// the entry follows it again; the executable and enable state stay. Returns
// the updated full app-config.
export async function restoreBuiltinCliTool(name: string): Promise<AppConfig> {
  return invoke<AppConfig>("restore_builtin_cli_tool", { name });
}

// The manual rescan (issue #675): detect the shipped builtin definitions'
// executables on PATH and auto-register the hits (also the conflict
// catch-up point after the user disposes of a name-clashing entry).
// Returns the updated full config plus the detection snapshot.
export async function rescanBuiltinCliTools(): Promise<BuiltinScanResult> {
  return invoke<BuiltinScanResult>("rescan_builtin_cli_tools");
}

// Store one MCP server secret in the OS keychain under mcp-<id>-<env_key>
// (ADR-0029 one-shot transfer; the value never returns across IPC).
export async function setMcpServerSecret(
  id: string,
  envKey: string,
  value: string,
): Promise<void> {
  await invoke<void>("set_mcp_server_secret", { id, envKey, value });
}

// Remove one MCP server secret (idempotent). A keychain error rejects so the UI
// can tell the user the secret did not come out (ADR-0029 trust root).
export async function clearMcpServerSecret(id: string, envKey: string): Promise<void> {
  await invoke<void>("clear_mcp_server_secret", { id, envKey });
}

// Store one MCP server request-header secret in the OS keychain under
// `mcp-<id>-header-<name>` (issue #901; the header- infix keeps the account
// distinct from the same-named env key's). Same one-shot ADR-0029 contract.
export async function setMcpServerHeaderSecret(
  id: string,
  headerName: string,
  value: string,
): Promise<void> {
  await invoke<void>("set_mcp_server_header_secret", { id, headerName, value });
}

// Remove one MCP server request-header secret (idempotent; issue #901).
export async function clearMcpServerHeaderSecret(
  id: string,
  headerName: string,
): Promise<void> {
  await invoke<void>("clear_mcp_server_header_secret", { id, headerName });
}

// Probe one MCP server's connectivity (issue #387). Global (not session-
// scoped): the settings page calls this to test a server independently of any
// agent turn. The backend spawns the server, initializes, lists tools, then
// tears down. v1 supports stdio only; other transports return connected:false
// with an unsupported-transport error.
export async function probeMcpServer(server: McpServerConfig): Promise<McpProbeResult> {
  return invoke<McpProbeResult>("probe_mcp_server", { server });
}

// Typed OAuth authorization state for every configured server (issue #1868).
// stdio / static-Authorization servers report `not_required`; OAuth-capable
// servers report their stored record's status (or `not_required` before any
// state exists).
export async function listMcpOAuthStatuses(): Promise<Record<string, McpAuthStatus>> {
  return invoke<Record<string, McpAuthStatus>>("list_mcp_oauth_statuses");
}

// Run the explicit OAuth sign-in flow for one server (opens the system
// browser, waits for the loopback callback up to 10 minutes) and reconnect-
// probe it. Resolves with the probe result (tools listed + typed auth_status).
export async function signInMcpOAuth(id: string): Promise<McpProbeResult> {
  return invoke<McpProbeResult>("mcp_oauth_sign_in", { id });
}

// Cancel an in-flight sign-in attempt for one server (closes its loopback
// listener). Idempotent.
export async function cancelMcpOAuth(id: string): Promise<void> {
  await invoke<void>("cancel_mcp_oauth", { id });
}

// Sign out of one server's OAuth grant: clears credentials only, keeping the
// client registration and cached metadata. Returns the resulting status.
export async function signOutMcpOAuth(id: string): Promise<McpAuthStatus> {
  return invoke<McpAuthStatus>("mcp_oauth_sign_out", { id });
}

// Discover MCP servers from an external tool's config (issue #390). The backend
// reads the source's local config file (Claude Desktop / Codex), parses server
// definitions, and returns a DiscoveryResult (servers + config file path) for
// the import checklist. Returns empty servers when the config file is not found
// (NOT an error).
export async function discoverMcpServers(
  source: ImportSource,
): Promise<DiscoveryResult> {
  return invoke<DiscoveryResult>("discover_mcp_servers", { source });
}

// --- Skills registry (issue #362, ADR-0086) --------------------------------
//
// CRUD over the Agent Skills registry under <app_data_dir>/skills.
// Session-AGNOSTIC: the registry is process-global (one root shared by every
// session). The directory scan IS the registry (no sidecar, no app-config
// entry). Rejects are the typed SkillError (adjacently tagged like every other
// typed IPC error) so the settings page renders each refusal through the locale
// catalog (ADR-0052). The composer "+" panel reads the registry through the
// same IPC (issue #365); the per-session mount model lives in the block below
// (issue #363).

// List every spec-valid skill in the registry PLUS the directories the scan
// skipped (acquired derived by the loader). Directories that fail the spec
// are surfaced in `ignored` with the English technical reason so the settings
// UI can show WHY a directory disappeared; the spec-valid `skills` list keeps
// its sorted semantics. A never-created registry lists empty (both fields
// `[]`). Read-only -- never refuses.
export async function listSkills(): Promise<SkillListing> {
  return invoke<SkillListing>("list_skills");
}

// Flip one skill's machine-level enablement (issue #961, ADR-0118 Decision
// 2): the app-config disabled-name set is the single axis. Disabled =
// dormant (out of the new-session seed; the directory stays). Returns the
// updated FULL app-config (the frontend-sync contract).
export async function setSkillEnabled(
  id: string,
  enabled: boolean,
): Promise<AppConfig> {
  return invoke<AppConfig>("set_skill_enabled", { id, enabled });
}

// The skills registry root as an absolute path (<app_data_dir>/skills), for
// the detail dialog's SKILL.md path bar (issue #1033): a `local` row's bar
// shows `<root>/<name>/SKILL.md`. Always non-null when it resolves -- the
// root is resolved at setup (the get_agents_dir posture); a rejection never
// turns into a null resolve, the pane carries it as the failed phase
// (issue #1039).
export async function getSkillsDir(): Promise<string> {
  return invoke<string>("get_skills_dir");
}

// Delete a skill. A local skill's directory is removed with all its contents;
// a linked skill's LINK is removed without touching the external source.
export async function deleteSkill(id: string): Promise<void> {
  await invoke<void>("delete_skill", { id });
}

// --- Agent definitions (issue #932, ADR-0117) --------------------------------
//
// Session-AGNOSTIC: the registry is process-global (one root shared by every
// session), the same posture as the skills registry.

// List every spec-valid agent definition PLUS the files the scan skipped.
// The listing merges the machine-level enablement set + the builtin
// materialization mark + the backtick skill-mark partition, so each entry
// carries its source posture, enabled state, and the two warning surfaces.
// A never-created registry lists empty. Read-only -- never refuses.
export async function listAgents(): Promise<AgentListing> {
  return invoke<AgentListing>("list_agents");
}

// The registry root as an absolute path (<app_data_dir>/agents), for the
// settings pane's reveal-in-folder affordance. Always non-null -- the root
// is resolved at setup (the sessions_dir posture).
export async function getAgentsDir(): Promise<string> {
  return invoke<string>("get_agents_dir");
}

// Mint a new user agent definition: <root>/<name>.md with the given
// declaration (description + preamble). The name must be kebab-case (<= 64),
// free, and outside the reserved tool-name set. A fresh mint lands enabled
// (the explicit create is explicit intent). Returns the entry read back from
// disk.
export async function createAgent(
  name: string,
  description: string,
  preamble: string,
): Promise<AgentEntry> {
  return invoke<AgentEntry>("create_agent", { name, description, preamble });
}

// Rewrite one user/builtin definition atomically. `name` addresses the
// current file; `update.name` is the identity to write -- a different value
// renames the file. Refuses a linked definition (read-only), a materialized
// builtin rename, a taken rename target, and a reserved name. Present
// community `tools` / `model` axes survive the edit verbatim.
export async function updateAgent(name: string, update: AgentUpdate): Promise<AgentEntry> {
  return invoke<AgentEntry>("update_agent", { name, update });
}

// Delete one definition file. A user file is removed; a linked definition's
// LINK is removed; a materialized builtin is refused. Returns the updated
// FULL app-config (the ADR-0109 Decision 9 sync contract -- the stale
// enablement entry drops server-side).
export async function deleteAgent(name: string): Promise<AppConfig> {
  return invoke<AppConfig>("delete_agent", { name });
}

// Set one definition's machine-level enablement (the single axis): enabled =
// listed into the built-in runtime's every-turn tool face (#933); disabled =
// hidden. Returns the updated FULL app-config.
export async function setAgentEnabled(name: string, enabled: boolean): Promise<AppConfig> {
  return invoke<AppConfig>("set_agent_enabled", { name, enabled });
}

// --- Skill import (issue #367, ADR-0086) -------------------------------------
//
// The import dialog discovers external agent skill libraries (Claude Code
// ~/.claude/skills, Codex CLI ~/.codex/skills + user-added custom paths) and
// imports each selected skill as a link (acquired: linked) or a copy
// (acquired: local). Session-AGNOSTIC + read-only discovery; the import
// command re-validates + re-checks the registry at commit time.

// Discover external skill sources for the import dialog (issue #367). The
// backend resolves the standard agent libraries off the home dir + appends
// each `customPaths` entry (absolute OS paths the dialog collected via the
// directory picker). A source that does not exist is dropped silently (the
// "show only if it exists" rule). Each surviving source's skills are
// classified importable / already_exists / invalid against the CURRENT
// registry name set. Read-only -- never refuses.
export async function listSkillSources(customPaths: string[]): Promise<SkillSource[]> {
  return invoke<SkillSource[]>("list_skill_sources", { customPaths });
}

// Import a batch of skills into the registry (issue #367). Each item is an
// absolute source directory; `mode` is shared across the batch (the dialog's
// bottom dropdown). The result parallels the input so a per-item failure never
// aborts the rest -- the caller folds each `failed` through fmtError. Each
// item is re-validated + name-re-checked at commit time.
export async function importSkills(
  items: ImportItem[],
  mode: ImportMode,
): Promise<ImportOutcome[]> {
  return invoke<ImportOutcome[]>("import_skills", { items, mode });
}

// --- Plugins (ADR-0161, issue #1754) ----------------------------------------
//
// The install record is the source of truth: the page lists records, previews
// a local pure-skills directory before committing, then installs it. All
// three commands are read-or-commit; the typed PluginError reject rides the
// shared fmtError fold.

/** List installed plugins plus the record-file / per-plugin load diagnosis. */
export async function listPlugins(): Promise<PluginListing> {
  return invoke<PluginListing>("list_plugins");
}

/** Flip one plugin's master switch (ADR-0161 Decision 13): a disabled plugin's
 *  skills and MCP servers go dormant; component-level state is preserved.
 *  Returns the fresh listing. */
export async function setPluginEnabled(
  id: string,
  enabled: boolean,
): Promise<PluginListing> {
  return invoke<PluginListing>("set_plugin_enabled", { id, enabled });
}

/** Preview a local plugin source (pure-skills directory or either manifest
 *  layout) before installing: skills that will install, those skipped (with
 *  the reason), declared-but-unsupported components, and same-name conflicts. */
export async function previewPluginLocalDir(
  sourceDir: string,
): Promise<PluginPreview> {
  return invoke<PluginPreview>("preview_plugin_local_dir", { sourceDir });
}

/** Install a local plugin source as one plugin. `name` seeds the slug; a slug
 *  conflict, invalid name, or malformed manifest is a typed refusal the dialog
 *  renders for a rename/repair. */
export async function installPluginLocalDir(
  sourceDir: string,
  name: string,
  envReads: PluginMcpHostRead[] = [],
): Promise<InstallReport> {
  return invoke<InstallReport>("install_plugin_local_dir", {
    sourceDir,
    name,
    envReads,
  });
}

/** Preview a public GitHub repository source (issue #1756): the repository,
 *  or a subdirectory / ref inside it, is fetched to a temporary directory and
 *  scanned through the same consent pipeline as a local folder. */
export async function previewPluginGithub(
  url: string,
  gitRef: string,
  subdir: string,
): Promise<PluginPreview> {
  return invoke<PluginPreview>("preview_plugin_github", { url, gitRef, subdir });
}

/** Install a public GitHub repository source as one plugin; the record stores
 *  the repository coordinates plus the resolved commit SHA, never the
 *  temporary extraction path. */
export async function installPluginGithub(
  url: string,
  gitRef: string,
  subdir: string,
  name: string,
  envReads: PluginMcpHostRead[] = [],
): Promise<InstallReport> {
  return invoke<InstallReport>("install_plugin_github", {
    url,
    gitRef,
    subdir,
    name,
    envReads,
  });
}

/** Re-fetch one installed plugin's source and report whether it changed
 *  (ADR-0161 Decision 11, issue #1759). Read-only: an unreachable source
 *  rejects while the active version keeps working. */
export async function checkPluginUpdate(id: string): Promise<PluginUpdateCheck> {
  return invoke<PluginUpdateCheck>("check_plugin_update", { id });
}

/** Apply a previewed update. `expectedDigest` pins the previewed candidate so
 *  a moved source surfaces as `source_changed`; `consented` records the user's
 *  review of the capability-surface diff. */
export async function updatePlugin(
  id: string,
  expectedDigest: string,
  consented: boolean,
  envReads: PluginMcpHostRead[] = [],
): Promise<PluginUpdateOutcome> {
  return invoke<PluginUpdateOutcome>("update_plugin", {
    id,
    expectedDigest,
    consented,
    envReads,
  });
}

/** Switch one plugin back to its retained previous version (issue #1759).
 *  Returns the fresh listing. */
export async function rollbackPlugin(id: string): Promise<PluginListing> {
  return invoke<PluginListing>("rollback_plugin", { id });
}

/** Hard-delete one plugin (ADR-0161 Decision 12, issue #1760): its files,
 *  its MCP entries, and their keychain credentials. The record entry is
 *  removed last, so a failure leaves the plugin listed and a retry resumes.
 *  Returns the fresh listing. */
export async function uninstallPlugin(id: string): Promise<PluginListing> {
  return invoke<PluginListing>("uninstall_plugin", { id });
}

// --- Tiered tool approval (ADR-0080, issue #294) -------------------------
//
// The IPC contract for the in-flow approval card (ADR-0083) + the
// session-level authorization-mode / trust controls. The frontend rendering
// (pending/resolved trace entries, three-button card, unanswered badge) lands
// in #297 / #298; the auth-mode selector UI lands in #302. These functions
// own the wire surface only.

// Answer the session's in-flight approval request (ADR-0083 three-button
// card). `requestId` is the one carried by the `approval-request` event; the
// response escalates to session trust on `always_allow` (resume resets it).
// A respond that lands after the turn was cancelled, or a duplicate answer,
// rejects -- the frontend reconciles via `onApprovalResolved` rather than
// branching on the error.
export async function respondToolApproval(
  sessionId: string,
  requestId: string,
  response: ApprovalResponse,
): Promise<void> {
  await invoke<void>("respond_tool_approval", { sessionId, requestId, response });
}

// Fetch the full (pre-truncation) delivered param values for the session's
// in-flight approval request (issue #1009, ADR-0109 Decision 8): the
// `approval-request` broadcast caps each param value (a budget, not a content
// boundary); this command serves the uncut originals while the turn is
// suspended on the gate. Rejects once the request is answered or cancelled
// -- callers fall back to the capped broadcast snapshot.
export async function getApprovalParamValues(
  sessionId: string,
  requestId: string,
): Promise<ParamValue[]> {
  return invoke<ParamValue[]>("get_approval_param_values", { sessionId, requestId });
}

// Read the session's authorization posture (ADR-0080 Decision 4): `per_call`
// (default) or `no_confirmation`. Session-level; resumes as `per_call`.
export async function getAuthorizationMode(sessionId: string): Promise<AuthMode> {
  return invoke<AuthMode>("get_authorization_mode", { sessionId });
}

// Switch the session's authorization posture (ADR-0080 Decision 4). Only
// `per_call` <-> `no_confirmation` is accepted; both resume to `per_call`.
export async function setAuthorizationMode(
  sessionId: string,
  mode: AuthMode,
): Promise<void> {
  await invoke<void>("set_authorization_mode", { sessionId, mode });
}

// Snapshot the session's "always allow" trust set (ADR-0080 Decision 3),
// keyed by `server::tool`. Resumes empty.
export async function listSessionTrust(sessionId: string): Promise<ToolKey[]> {
  return invoke<ToolKey[]>("list_session_trust", { sessionId });
}

// Revoke one tool's session-level trust (ADR-0080 Decision 3). The next call
// to that tool re-enters per-call confirmation.
export async function revokeSessionTrust(
  sessionId: string,
  server: string,
  tool: string,
): Promise<void> {
  await invoke<void>("revoke_session_trust", { sessionId, server, tool });
}

// Subscribe to approval-request events (ADR-0083). Each event carries the
// addressing sessionId so a multi-session frontend filters the global
// broadcast to the one pane that owns the suspended turn (ADR-0056).
export async function onApprovalRequest(
  cb: (ev: ApprovalRequestPayload) => void,
): Promise<UnlistenFn> {
  return listen<ApprovalRequestPayload>("approval-request", (e) => cb(e.payload));
}

// Subscribe to approval-resolved events (ADR-0083). The frontend flips the
// pending card to its resolved state in place; a cancel/close resolves to
// `deny` so no stale pending entry lingers.
export async function onApprovalResolved(
  cb: (ev: ApprovalResolvedPayload) => void,
): Promise<UnlistenFn> {
  return listen<ApprovalResolvedPayload>("approval-resolved", (e) => cb(e.payload));
}

// Subscribe to approval-abandoned events (issue #1267). The external caller
// dropped the call with no answer; the frontend flips the pending card to
// its abandoned terminal state in place.
export async function onApprovalAbandoned(
  cb: (ev: ApprovalAbandonedPayload) => void,
): Promise<UnlistenFn> {
  return listen<ApprovalAbandonedPayload>("approval-abandoned", (e) => cb(e.payload));
}

// --- Runtime selector (issue #353, ADR-0076/0081/0083) ---------------------
//
// Session-AGNOSTIC adapter table (list / rescan) + per-session runtime choice
// (get / set). The composer runtime picker reads the table + the choice and
// writes a switch back; the next turn dispatches on the selection at the turn
// boundary (built-in BYOK loop vs external ACP engine).

// List every v1 adapter with its live PATH-scan detection state. The picker
// renders this verbatim -- adding a CLI upstream grows the list with zero
// frontend change. Read-only; never refuses.
export async function listAdapters(): Promise<AdapterEntry[]> {
  return invoke<AdapterEntry[]>("list_adapters");
}

// Re-run the adapter PATH scan on demand (the picker's ↻ entry). Same
// projection as listAdapters -- detection is uncached -- but its own command
// so a user-driven re-detect is an explicit wire action.
export async function rescanAdapters(): Promise<AdapterEntry[]> {
  return invoke<AdapterEntry[]>("rescan_adapters");
}

// Run the adapter diagnostic probe (ADR-0096, issues #534/#535): one-shot
// spawn of the detected CLI in protocol mode + per-format catalog query (ACP
// initialize/session/new handshake, or codex app-server `model/list`) +
// process terminated. Display-only in this slice (no cache); the rejection
// is the structured ProbeError (kind-dispatched by the UI). Long-running
// (CLI cold start can take tens of seconds; backend wall clock 45s) --
// callers own the in-flight UI state.
export async function probeAdapter(adapterId: string): Promise<ProbeOk> {
  return invoke<ProbeOk>("probe_adapter", { adapterId });
}

// Read the adapter catalog cache (ADR-0096 D5/D6, issue #536): every
// adapter's last explicitly-tested catalog + timestamp, from the app-data
// sidecar. Lock-light server-side (a plain file read, no session lock), so
// it is safe during an in-flight turn. Honest-degrade server-side too -- a
// missing or corrupt file reads as an empty map; the command never rejects.
export async function getAdapterCatalogs(): Promise<AdapterCatalogs> {
  return invoke<AdapterCatalogs>("get_adapter_catalogs");
}

// Read the session's runtime choice. Returns `built_in` for a fresh session
// (the honest default, ADR-0081); a resumed session returns the restored
// last runtime (ADR-0102 segment continuation) -- degraded to the built-in
// start when the recorded adapter is not detected, or the resolved default
// when the recipe predates the field. Lock-light server-side -- safe to
// call while a turn is in flight.
export async function getSessionRuntime(
  sessionId: string,
): Promise<SessionRuntimeChoice> {
  return invoke<SessionRuntimeChoice>("get_session_runtime", { sessionId });
}

// Set the session's runtime choice. Takes effect at the next turn boundary
// (the in-flight turn, if any, finishes on the runtime it started on). The
// switch opens a new segment, so the server also re-seeds the posture slot
// from the target adapter's backfill entry -- external := that entry (absent
// = unselected), built-in := cleared (ADR-0102 Decision 3); callers
// refetch the model config to pick the seeded pair up. An
// unknown adapter id rejects -- the picker only offers `listAdapters` ids, so
// a reject is a stale / buggy client; the chip resyncs off the reject.
export async function setSessionRuntime(
  sessionId: string,
  runtime: SessionRuntimeChoice,
): Promise<void> {
  await invoke<void>("set_session_runtime", { sessionId, runtime });
}

// Read the session's external-runtime model config (ADR-0095, issue #527): the
// model + thought-level selections and the cached discovery catalog. Lock-light
// server-side -- safe to call while a turn is in flight.
export async function getSessionModelConfig(
  sessionId: string,
): Promise<SessionModelConfig> {
  return invoke<SessionModelConfig>("get_session_model_config", { sessionId });
}

// The persist-now verdict a successful set command carries back (issue
// #529): read in-process in the same critical section as the set, so the
// selection's own persist outcome cannot be mis-attributed or swallowed by
// the shared banner channel. `persist_error` = the typed SaveError of a
// failed write; `persist_suspended` = true when the write was withheld on a
// pending ADR-0035 conflict (externally modified recipe.json). Both null/false =
// the write landed (or the session is unbound, nothing to persist).
export interface SetPosturePersistOutcome {
  persist_error: SaveError | null;
  persist_suspended: boolean;
}

// Set the session's model + thought-level selections for the next
// external-runtime turn (ADR-0095). The wire IS the complete posture
// (issue #603): every field is an explicit intent value -- `null` clears
// (the CLI's own default) and an untouched field arrives as its current
// value -- so the backend never derives off its held slot. The object
// crosses as ONE argument with keys verbatim -- no translation (issue
// #606); the wire shape is pinned Rust-side. Takes effect at the next
// turn boundary; rejected while resuming or while a turn is in flight.
export async function setSessionPosture(
  sessionId: string,
  posture: ModelPosture,
): Promise<SetPosturePersistOutcome> {
  return invoke<SetPosturePersistOutcome>("set_session_posture", {
    sessionId,
    posture,
  });
}

// The built-in runtime's posture catalog (issue #1639, ADR-0153): the active
// profile endpoint's first-hand model list merged with the model catalog's
// metadata. No arguments -- the backend resolves the active profile itself so
// the probe always carries that profile's key to that profile's own base_url.
// An empty list is the menu's fallback shape (the probe is silent by
// contract). Call it ONLY on posture-menu open (the lazy-probe contract): the
// backend's in-process cache absorbs later calls, but nothing before the
// first open may egress. No probe outcome rejects -- only a panicking
// blocking task surfaces, as a rejected invoke.
export async function getBuiltinPostureCatalog(): Promise<BuiltinPostureCatalog> {
  return invoke<BuiltinPostureCatalog>("get_builtin_posture_catalog");
}

// Whether a manifest entry's file still exists (ADR-0124 Decision 2, issue
// #1087): existence is a render-time fact -- a deleted / moved file degrades
// the artifact surfaces to not-openable, and the manifest is never rewritten.
// Plain boolean: a missing file is an answer, not an error.
export async function artifactExists(path: string): Promise<boolean> {
  return invoke<boolean>("artifact_exists", { path });
}

// One markdown artifact's text for inline rendering (ADR-0124 Decision 4,
// issue #1087): extension-pinned server-side (md only) and size-capped (a
// bounded inline report, not an arbitrary file read) -- a refusal crosses as
// a rejection the render degrades on.
export async function readArtifactText(path: string): Promise<string> {
  return invoke<string>("read_artifact_text", { path });
}

// Copy one artifact file to the path the native save dialog returned (issue
// #1317): the save-as lane behind the stage header's more menu. Same contract
// as writeExportFile -- the picker runs first, so a cancel never reaches the
// backend; the source is the manifest entry the stage already renders.
export async function copyArtifactFile(src: string, dest: string): Promise<void> {
  await invoke<void>("copy_artifact_file", { src, dest });
}

// --- System tray (issue #1140, ADR-0125) --------------------------------------
//
// Session-AGNOSTIC: no sessionId. The backend emits these when the user acts
// on the resident tray menu; the window reveal itself is handled on the Rust
// side at click time (the webview may be mid-load), so the frontend only
// carries the session-level consequence.

// The `tray://open-session` payload: the `recipe.json` path alone (the stable
// session identity, ADR-0089). The display name for the open action is
// resolved from the persisted-session list -- same source, no duplicate wire
// field.
export interface TrayOpenSession {
  recipe_path: string;
}

// Subscribe to tray menu "open session" clicks (ADR-0125 Decision 5). The
// sidebar-parity rule (Decision 5): the action is exactly what a sidebar
// click on the same session does -- an already-open session is only
// activated (idempotent), a closed one resumes through the same openRecipe
// path.
export async function onTrayOpenSession(
  cb: (ev: TrayOpenSession) => void,
): Promise<UnlistenFn> {
  return listen<TrayOpenSession>("tray://open-session", (e) => cb(e.payload));
}

// Subscribe to tray menu "new session" clicks (ADR-0125 Decision 5). No
// payload: the action is the sidebar "+" (ADR-0092 empty-state navigation) --
// zero new session semantics originate on the tray side.
export async function onTrayNewSession(cb: () => void): Promise<UnlistenFn> {
  return listen("tray://new-session", () => cb());
}

// The tray-ready handshake (issue #1142): tell the backend the two tray
// listeners above are registered. Session actions clicked before this
// point (cold start, or a webview reload before re-registration) were
// buffered on the Rust side and replay on this call; the steady path
// never invokes it -- one shot per page load.
export async function trayReady(): Promise<void> {
  return invoke("tray_ready");
}

// --- User-defined adapter registry (issue #1341) -----------------------------

// The create/update payload: the editable fields only. The id is minted
// server-side at create; `enabled` flips through its own command.
export interface UserAdapterDraft {
  name: string;
  command: string;
  args: string[];
  env: Record<string, string>;
}

// The management-face list: every user row, disabled ones included, in the
// same alphabetical order the picker projects. A corrupt registry REJECTS
// here (the settings tab surfaces the error; the picker face stays
// refusal-free server-side).
export async function listUserAdapters(): Promise<UserAdapterRow[]> {
  return invoke<UserAdapterRow[]>("list_user_adapters");
}

export async function createUserAdapter(
  draft: UserAdapterDraft,
): Promise<UserAdapterRow> {
  return invoke<UserAdapterRow>("create_user_adapter", { draft });
}

export async function updateUserAdapter(
  adapterId: string,
  draft: UserAdapterDraft,
): Promise<UserAdapterRow> {
  return invoke<UserAdapterRow>("update_user_adapter", { adapterId, draft });
}

// Deleting also drops the row's catalog-cache entry server-side. A
// `default_runtime` naming the row degrades per-start to built-in (the
// config field is never rewritten).
export async function deleteUserAdapter(adapterId: string): Promise<void> {
  return invoke<void>("delete_user_adapter", { adapterId });
}

export async function setUserAdapterEnabled(
  adapterId: string,
  enabled: boolean,
): Promise<void> {
  return invoke<void>("set_user_adapter_enabled", { adapterId, enabled });
}

// --- App updater (ADR-0143, issue #1509) -------------------------------------

/** A discovered update (camelCase from the Rust `UpdateInfo`): the target
 *  version, its release notes, and the running version. `null` from a check
 *  means up to date. */
export interface UpdateInfo {
  version: string;
  notes: string | null;
  currentVersion: string;
}

/** The `update-download-progress` event payload: bytes downloaded and, when
 *  the server advertises it, the total content length. Percent-step
 *  throttled on the Rust side. */
export interface UpdateDownloadProgress {
  downloaded: number;
  contentLength: number | null;
}

/** Manual / startup update check. Always fresh on the Rust side (the plugin
 *  check never reuses a prior result). */
export function checkForUpdates(): Promise<UpdateInfo | null> {
  return invoke<UpdateInfo | null>("check_for_updates");
}

/** The one-shot atomic install: fresh check -> download (progress events
 *  below) -> cleanup -> install -> relaunch. Never resolves in the success
 *  path -- the process is replaced by the installer (Windows) or the
 *  relaunch (macOS/Linux); only the error path resolves. */
export function installUpdate(): Promise<void> {
  return invoke<void>("install_update");
}

/** Subscribe to download progress during `installUpdate`. */
export async function onUpdateDownloadProgress(
  cb: (p: UpdateDownloadProgress) => void,
): Promise<UnlistenFn> {
  return listen<UpdateDownloadProgress>("update-download-progress", (e) =>
    cb(e.payload),
  );
}

/** Repair one plugin (issue #1761): rebuild a drifted record-owned MCP server
 *  from its retained config, and re-materialize the recorded source when the
 *  active version directory is unreadable. Returns the fresh listing. */
export async function repairPlugin(id: string): Promise<PluginListing> {
  return invoke<PluginListing>("repair_plugin", { id });
}

/** Back up `installed.json` and write an empty record (issue #1761). Plugin
 *  directories and MCP entries / credentials cannot be attributed afterwards;
 *  the settings page states that. Returns the fresh listing. */
export async function resetPluginRecord(): Promise<PluginListing> {
  return invoke<PluginListing>("reset_plugin_record");
}

/** Replace an installed plugin from a local folder (issue #1761): same record
 *  identity and switches, new components. */
export async function reinstallPluginLocalDir(
  id: string,
  sourceDir: string,
  envReads: PluginMcpHostRead[] = [],
): Promise<InstallReport> {
  return invoke<InstallReport>("reinstall_plugin_local_dir", {
    id,
    sourceDir,
    envReads,
  });
}

/** Replace an installed plugin from a public GitHub repository (issue #1761). */
export async function reinstallPluginGithub(
  id: string,
  url: string,
  gitRef: string,
  subdir: string,
  envReads: PluginMcpHostRead[] = [],
): Promise<InstallReport> {
  return invoke<InstallReport>("reinstall_plugin_github", {
    id,
    url,
    gitRef,
    subdir,
    envReads,
  });
}
