// Session-domain types split from the single-file src/types.ts (issue #197).
// Mirrors the Rust model types (serde adjacently-/externally-tagged enums that
// cross IPC). Three cohesive concerns live here: typed command errors
// (SessionError tree + StoreCommandError), resume/turn progress side-channel
// events, and persisted session sidebar metadata.

import type { OperationKind } from "./approval";
import type {
  OccupancySnapshot,
  ThinkingTrace,
  TokenUsage,
  TraceEntry,
  TurnStats,
} from "./thread";

// --- Session-scoped command errors ---------------------------------------

// Typed session-scoped command errors (issue #119). Mirrors the Rust
// `SessionError` -- serde adjacently-tagged (`#[serde(tag = "kind", content =
// "data")]`), the same shape the rest of the wire contract uses. Session-scoped
// commands reject with this structured value (NOT a bare string), so the
// frontend narrows on `kind` and renders a locale message instead of string-
// matching backend Chinese. `Resume` wraps the typed `ResumeError` (issue #120);
// `RemoveSource` / `RenameDataset` / `RenameSession` / `Turn` wrap their typed
// source-management sub-errors (issue #121), recursed by the frontend the same
// way; `Engine` is the catch-all for internal failures and carries a free-text
// detail under `data` (technical, never an API key per ADR-0029).
export type SessionError =
  | { kind: "InvalidId" }
  | { kind: "NotFound" }
  | { kind: "Resuming" }
  | { kind: "InFlight" }
  | { kind: "Resume"; data: ResumeError }
  | { kind: "RemoveSource"; data: RemoveSourceError }
  | { kind: "DiscardResult"; data: DiscardResultError }
  | { kind: "RenameDataset"; data: RenameError }
  | { kind: "RenameSession"; data: RenameSessionError }
  | { kind: "Turn"; data: RowReadError }
  | { kind: "Export"; data: ExportRowsError }
  | { kind: "Engine"; data: string };

// Why a source removal was rejected (issue #38/#1712, ADR-0040). Mirrors the
// Rust `RemoveSourceError` (serde adjacently-tagged, issue #121). Rides
// SessionError::RemoveSource from `remove_source`; NotFound carries the
// unknown reference name, Materialized refuses the source-removal path for a
// result (results are discarded, not removed -- issue #1712).
export type RemoveSourceError =
  | { kind: "NotFound"; data: string }
  | { kind: "Materialized"; data: string };

// Why a result discard was rejected (issue #1712). Mirrors the Rust
// `DiscardResultError`. Rides SessionError::DiscardResult from
// `discard_result`; NotFound carries the unknown reference name,
// NotMaterialized refuses a source name (sources are removed, not discarded).
export type DiscardResultError =
  | { kind: "NotFound"; data: string }
  | { kind: "NotMaterialized"; data: string };

// Why a dataset display-label rename was rejected (ADR-0037). Mirrors the Rust
// `RenameError` (serde adjacently-tagged, issue #121). Rides
// SessionError::RenameDataset from `rename_dataset`; NotFound / DisplayTaken
// carry the name/label under data, InvalidLabel is a unit variant.
export type RenameError =
  | { kind: "NotFound"; data: string }
  | { kind: "DisplayTaken"; data: string }
  | { kind: "InvalidLabel" };

// Why a session rename was rejected (ADR-0060, issue #81). Mirrors the Rust
// `RenameSessionError` (serde adjacently-tagged, issue #121). Rides
// SessionError::RenameSession from `rename_session`. The single refusal is a
// blank name; a persist write failure rides take_persist_error instead.
export type RenameSessionError = { kind: "EmptyName" };

// Why a row read failed (read_rows). Mirrors the Rust `RowReadError` (serde
// adjacently-tagged, issue #121). Rides SessionError::Turn; UnknownDataset
// carries the reference name, Execute carries the engine detail (technical,
// never an API key per ADR-0029). Turn failures are TurnOutcome::Failed
// (ADR-0028), NOT this type. TooLarge / Cancelled are the full-pull
// guardrails (issue #779): the confirm gate's refusal carries the real row
// count + threshold, the mid-scan cancel observation is a unit variant (the
// serde data half is null).
export type RowReadError =
  | { kind: "UnknownDataset"; data: string }
  | { kind: "Execute"; data: string }
  | { kind: "TooLarge"; data: { row_count: number; limit: number } }
  | { kind: "Cancelled" };

// Why a full-result CSV export failed (issue #769). Mirrors the Rust
// `ExportRowsError` (serde adjacently-tagged). Rides SessionError::Export;
// the data-source half reuses RowReadError 1:1, the destination half carries
// which step failed (create / write / flush), at which path, with the
// underlying io detail (technical, never an API key per ADR-0029).
export type ExportRowsError =
  | { kind: "RowRead"; data: RowReadError }
  | {
    kind: "Io";
    data: { step: "Create" | "Write" | "Flush" | "Rename"; path: string; detail: string };
  };

// Why a forward migration step failed (issue #120). Rides RecipeLoadError::
// Migration inside ResumeError::Load. Mirrors the Rust `MigrationError` (serde
// adjacently-tagged). `Field` carries the missing/ill-typed field detail;
// `NoTransform` names a gap in the migration chain (no registered step for the
// source version).
export type MigrationError =
  | { kind: "NoTransform"; data: { from: number; supported: number } }
  | { kind: "Field"; data: string };

// The recipe.json load error (persistence::io::LoadError, issue #120) -- DISTINCT
// from the ingest `LoadError` above. The Rust crate root re-exports the enum
// under this same name (`RecipeLoadError`) to keep the two LoadErrors apart;
// only the wire `kind` strings cross IPC. Nests MigrationError. Crosses IPC inside
// ResumeError::Load (the open_recipe reject); the frontend recurses
// ResumeError::Load.data.kind to render the version-mismatch "please upgrade"
// hint or the io/parse/migration detail.
export type RecipeLoadError =
  | { kind: "Io"; data: string }
  | { kind: "Parse"; data: string }
  | { kind: "VersionMismatch"; data: { found: number; supported: number } }
  | { kind: "Migration"; data: MigrationError };

// Why a resume failed (issue #120). The `open_recipe` command wraps this in
// `SessionError::Resume`. Mirrors
// the Rust `ResumeError` (serde adjacently-tagged). `Load` recurses into
// RecipeLoadError; `Restore` names the snapshot whose in-tree read-only ATTACH
// failed on the watermark-hit path (ADR-0136 D3) -- the recipe.json itself read
// fine, so this is NOT a file-unreadable message; `AlreadyOpen` carries the
// canonical recipe.json path (PathBuf ->
// string). Command-boundary internal failures (mutex poison / join panic) stay
// on `SessionError::Engine` -- they are not resume-domain, so they do not ride
// this enum.
export type ResumeError =
  | { kind: "Load"; data: RecipeLoadError }
  | {
    kind: "SourceMissing";
    data: { reference_name: string; path: string; detail: string };
  }
  | { kind: "Replay"; data: { reference_name: string; detail: string } }
  | { kind: "Restore"; data: { reference_name: string; detail: string } }
  | { kind: "Cancelled" }
  | { kind: "Aborted" }
  | { kind: "AlreadyOpen"; data: string };

// Why a save failed (issue #120). Returned by `take_persist_error` as
// `SaveError | null` (a value, not a reject). Mirrors the Rust `SaveError`
// (serde adjacently-tagged). `AlreadyOpen` carries the canonical recipe.json path;
// the Serialize/Io/Rename data strings ride the technical-details fold.
export type SaveError =
  | { kind: "Serialize"; data: string }
  | { kind: "Io"; data: string }
  | { kind: "Rename"; data: string }
  | { kind: "AlreadyOpen"; data: string };

// An ADR-0035 external-change conflict that suspended the auto-write
// (issue #1715): the bound recipe.json's on-disk hash diverged from the
// session's post-write baseline, so every further auto-write is withheld
// until the user decides (reload / keep mine / save as new). Mirrors the
// Rust `PendingConflict`. Polled via the NON-consuming `peek` channel -- a
// consuming read would leave the UI blind between the take and the next
// settle's re-arm, so the poll stays idempotent instead.
export interface PendingConflict {
  /** The bound recipe.json path whose on-disk content diverged. */
  path: string;
  /** What the session believes the disk file should look like (its last
   *  successful write's hash). */
  expected_hash: string;
  /** What the session just computed from the file on disk -- the evidence
   *  of the external edit. */
  found_hash: string;
}

// Why a session-agnostic cold-store command failed (issue #130). Mirrors the
// Rust `StoreCommandError` (serde adjacently-tagged). Rejects from
// delete_session / rename_persisted_session (a cross-session recipe.json file),
// set_api_key / clear_api_key (the OS keychain), and set_provider_config /
// set_app_config (an app-config write). BlankName wraps RenameSessionError so
// the blank-name refusal matches rename_session's (one shape, one catalog id);
// the three failure variants carry the English technical detail under data for
// the fold. The top-level kind set is disjoint from SessionError / SaveError,
// so fmtError's kind dispatch is unambiguous.
export type StoreCommandError =
  | { kind: "OpenConflict" }
  | { kind: "BlankName"; data: RenameSessionError }
  | { kind: "IoFailure"; data: string }
  | { kind: "KeychainFailure"; data: string }
  | { kind: "ConfigWriteFailure"; data: string }
  | { kind: "NoActiveProfile" }
  | { kind: "UnknownAdapter"; data: string }
  | { kind: "InvalidCliTool"; data: string }
  | { kind: "McpRegistryUnreadable"; data: string }
  | { kind: "McpOAuthFailed"; data: string };

// A non-blocking source status notice from the resume watermark hit path
// (ADR-0136): the hit opens even when a source file was moved/deleted/changed
// since settle -- the working set is the ingest-time snapshot -- and this
// notice is the honest "the file no longer backs the loaded data" signal.
// Mirrors the Rust `SourceNotice` (serde adjacently-tagged). Drained once per
// open via takeSourceNotices; empty on every replay-path resume.
export type SourceNotice =
  | { kind: "Missing"; data: { reference_name: string } }
  | { kind: "Changed"; data: { reference_name: string } };

// --- Progress side-channel events ----------------------------------------

// One resume-progress event (issue #48, ADR-0034 visible progress). Mirrors
// the Rust `ResumeEvent` (serde externally-tagged: `"Source"` / `"Replay"` as
// the variant key). Emitted by the backend `open_recipe` command via a Tauri
// event per source verification and per replayed productive turn.
export type ResumeEvent =
  | {
    Source: {
      index: number;
      total: number;
      reference_name: string;
    };
  }
  | {
    Replay: {
      index: number;
      total: number;
      reference_name: string;
    };
  };

// A `resume-progress` side-channel event addressed by sessionId (ADR-0059,
// issue #76). Wraps a ResumeEvent with the addressing id so a multi-session
// frontend filters the global Tauri event broadcast to the one SessionPane that
// owns the resume. v1 emitted a bare ResumeEvent -- a single-session legacy.
// Mirrors the Rust `ResumeProgress`. `session_id` is the runtime id (UUID
// string) the open_recipe command received.
export interface ResumeProgress {
  session_id: string;
  event: ResumeEvent;
}

// One discrete turn-progress event (ADR-0059, calibrated by ADR-0078,
// issue #297). The ask call is blocking with no intrinsic continuous progress,
// so the honest granularity is a discrete event at each boundary (no fabricated
// percentages, ADR-0017). The original Thinking / Querying phase pair evolved
// into the TOOL-CALL EVENT STREAM -- the trace is the stream's persisted form,
// so the rail renders the in-flight turn's trace from the very events that
// later land on TurnRecord.trace: Thinking brackets each provider round-trip
// (`attempt` is the 1-based STEP, rising across round-trips), and the
// ToolCallStarted / ToolCallCompleted pair wraps each dispatch (a gate-denied
// call fires only the completion, success: false). ADR-0126 extends the same
// stream with real-payload fragments: TextDelta streams each prose piece the
// moment it arrives (the terminal answer included), alongside the per-round
// ThinkingCompleted block (ADR-0103, unchanged here). Mirrors the Rust
// `TurnPhase` (serde externally-tagged, like ResumeEvent); ToolCallCompleted
// wraps a TraceEntry verbatim (a newtype variant serializes to the same flat
// object), so the frontend appends the payload as its live trace entry.
export type TurnPhase =
  | { Thinking: { attempt: number } }
  | {
    ToolCallStarted: {
      // The call's id, present only on a delegation row (ADR-0135
      // Decision 2): pairs the started row with its completion and its
      // forwarded sub-events. Absent on an ordinary call.
      id?: string;
      name: string;
      operation_kind: OperationKind;
      summary: string;
      // The full text behind a cut summary (issue #1636), carried at the
      // started event so a live row expands to the same text its
      // completion persists. Absent for an uncut argument.
      summary_detail?: string;
      // The delegation task's full text (ADR-0135 Decision 3), present
      // only on a delegation row -- live-only, never persisted.
      task?: string;
    };
  }
  | { ToolCallCompleted: TraceEntry }
  // ADR-0126: one streamed prose delta, fired the moment the fragment
  // arrives -- belongs to the current round (the round's Thinking wait has
  // already arrived, so the live step is known); and the round's completed
  // thinking block (ADR-0103 issue #608, duration + raw text), fired only
  // when the runtime exposes a thinking data source.
  | { TextDelta: { delta: string } }
  // One streamed thinking delta (issue #1658): a pure increment of the
  // round's reasoning text, the thinking counterpart of TextDelta --
  // appended to the current round's live thinking stream; the round's
  // ThinkingCompleted then overwrites it with the full block (idempotent
  // settle). Only source-bearing runtimes fire it.
  | { ThinkingDelta: { delta: string } }
  // Wraps the trace's own ThinkingTrace verbatim (the same reuse
  // ToolCallCompleted makes of TraceEntry): the live state stores the block
  // as-is and the round's fold renders it unchanged.
  | { ThinkingCompleted: ThinkingTrace }
  // ADR-0135: one forwarded sub-event of a running delegation -- the inner
  // phase the sub-agent's fold produced, tagged with the owning
  // delegation's call id so the frontend routes it into that delegation's
  // live buffer (same-name parallels included). Only the non-delta
  // variants ever ride here; TextDelta and ThinkingDelta are filtered at
  // the Rust sink.
  | { DelegationSubEvent: { delegation_id: string; phase: TurnPhase } }
  // ADR-0164 Decision 7 (issue #1836): the in-flight turn's boundary
  // snapshot -- the current turn's complete accumulated stats plus the
  // latest optional usage / occupancy. Fired ONLY at round-trip settlement
  // and each tool result settling (never per delta); the frontend overlays
  // this whole value and the turn-end refetch converges to the record.
  | { StatsSnapshot: StatsSnapshotPayload };

// The `StatsSnapshot` phase payload (ADR-0164 Decision 7). Mirrors the Rust
// TurnPhase::StatsSnapshot variant; absent optionals omit the key.
export interface StatsSnapshotPayload {
  stats: TurnStats;
  usage?: TokenUsage;
  occupancy?: OccupancySnapshot;
}

// A `turn-progress` side-channel event addressed by sessionId (ADR-0059,
// issue #76). Mirrors the Rust `TurnProgress`. The phase never enters the
// TurnOutcome contract; it is observer feedback only.
export interface TurnProgress {
  session_id: string;
  phase: TurnPhase;
}

// A `session-named` side-channel event (ADR-0089 Decision 4, calibrated by
// issue #1353): the turn-start auto-name push. Fired exactly once when a
// session's first question is accepted -- ahead of the turn's terminal
// state -- so the sidebar row + session header show the new name without
// waiting for the first turn to settle. Mirrors the Rust
// `SessionNamedPayload`.
export interface SessionNamedPayload {
  session_id: string;
  name: string;
}

// --- Persisted session metadata ------------------------------------------

// The working-set summary rendered as a sidebar entry's sub-line (ADR-0060:
// first source name + source count). Mirrors the Rust `SourceSummary`. All
// derived from the recipe -- no new persisted fields.
export interface SourceSummary {
  // The first source's display label, or null when the working set is empty.
  first_source_name: string | null;
  source_count: number;
}

// One persisted session's sidebar metadata (ADR-0060/0061, issue #76). Mirrors
// the Rust `SessionMetadata`. `recipe_path` is the `recipe.json` file path -- the
// stable identity of a persisted session (the runtime UUID is not persisted);
// pass it back to openRecipe to resume. Every other field is derived from the
// recipe + the file mtime (zero new persistence). Renamed from `session_id` in
// issue #462 to disambiguate from the runtime UUID that addresses live IPC.
export interface SessionMetadata {
  recipe_path: string;
  display_name: string;
  // File mtime, milliseconds since the Unix epoch.
  last_modified_at: number;
  source_summary: SourceSummary;
  format_version: number;
  // Shell-layer organization flag joined from the sidecar (ADR-0127): when
  // true the sidebar floats the row into the pinned section (sidecar array
  // order, MRU head-insert). Disjoint from `archived` by backend construction.
  pinned: boolean;
  // True when the session is archived (ADR-0127): the row is absent from the
  // default list_sessions response and surfaces only under includeArchived
  // -- the shell's scan is unconditional since #1403, so the client
  // partitions these rows out of the unarchived list. An archived session
  // never carries a runtime sid.
  archived: boolean;
  // The session's bound workspace directory, canonical path (ADR-0137, issue
  // #1381): where agent-authored processes worked. null for a session that
  // never reached a disk-need moment (pure chat) and for recipes persisted
  // before the field.
  workspace: string | null;
}
