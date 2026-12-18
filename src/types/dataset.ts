// Dataset / source / row types split from the single-file src/types.ts (issue
// #197). Mirrors the Rust model types (serde adjacently-tagged enums that cross
// IPC). Covers column schemas, ingest guidance + outcomes, dataset descriptors
// with privacy controls and stale anchors, and windowed row pages.

export interface ColumnSchema {
  name: string;
  canonical_type: string;
}

// Per-dataset privacy controls (ADR-0011, issue #9 slice 5): mirror of the Rust
// `DatasetPrivacy`. The config rides the descriptor (single source of truth),
// persists in the working set, and is readable by the (future, PRD #1) window
// assembler -- this slice only stores + reads the config; PRD #1 will apply the
// actual pruning based on these fields.
export interface DatasetPrivacy {
  // Whether any sample rows may be sent off-machine. Default true. When false,
  // PRD #1 will ensure no cell values enter the LLM payload.
  send_samples: boolean;
  // Column names marked "type only": stored by column name; treated as a set
  // at read time, so stale entries after a schema-changing replace are ignored.
  // PRD #1 will use this to send only the DuckDB type for these columns.
  type_only_columns: string[];
}

// One Excel sheet's user-chosen rectify decisions (ADR-0042): only the user's
// explicit choices enter the recipe; the auto-tidy algorithm never does.
export interface SheetRectify {
  // 1-based row whose cells become the column header; rows above are skipped.
  header_row: number;
  // 1-based absolute rows below the header to drop (separators/sub-headers).
  skip_rows: number[];
}

// Provenance of a dataset's rectify state (ADR-0042): mirrors the Rust enum
// (serde adjacently-tagged). The type makes "only user choices are recorded,
// never the auto algorithm" explicit.
// - "NotApplicable": CSV/Parquet/JSON (no rectify step).
// - "Auto": legacy (pre-ADR-0148) -- no longer produced; kept only so old
//   persisted descriptors still deserialize.
// - { User: SheetRectify }: the user supplied explicit header/skip choices.
export type RectifyProvenance =
  | { kind: "NotApplicable" }
  | { kind: "Auto" }
  | { kind: "User"; data: SheetRectify };

export interface DatasetDescriptor {
  reference_name: string;
  display_name: string;
  source_path: string;
  columns: ColumnSchema[];
  row_count: number;
  sample: string[][];
  fingerprint: string;
  // The store file's byte size (issue #1485): the data body's on-disk size;
  // 0 = unknown (an old manifest row or a stat failure) -- the detail pane
  // renders no size line for 0, never a fake figure.
  size_bytes: number;
  // Rectify provenance (ADR-0042): how the header/skip state was determined --
  // format N/A, Excel auto-tidy (not recorded), or the user's explicit choices.
  rectify: RectifyProvenance;
  // Privacy controls (ADR-0011, issue #9 slice 5): what of this dataset may
  // leave the local trust boundary. Defaults to samples on, no type-only cols.
  privacy: DatasetPrivacy;
  // Stale-state anchor (issue #40, ADR-0013): absent on an active dataset;
  // present when this result_N was invalidated by a source removal (stale-
  // cascade). A stale result stays visible (history / read_rows) but is excluded
  // from the LLM working set and refused as a new SQL reference. Mirrors the
  // Rust `Option<StaleAnchor>` -- `skip_serializing_if` omits it on the wire
  // when active, so it is optional and never `null`.
  stale?: StaleAnchor;
  // The static source-form axis (ADR-0156 D1, mirrors the Rust SourceKind):
  // a copy-in file source vs a reference-form directory dataset. Known at
  // ingest time and never drifts; the runtime provenance derivation carries
  // its own reference-form arm off this axis. Required on the wire (the
  // backend always serializes it; `#[serde(default)]` only heals older
  // persisted recipes backend-side).
  source_kind: SourceKind;
}

// The dataset's source form (ADR-0156 D1, mirrors the Rust SourceKind): how
// the data body relates to its origin -- a frozen copy-in snapshot vs a live
// reference to an external parquet directory.
export type SourceKind = "file" | "directory_view";

// Where a working-set entry came from (issue #1597, mirrors the Rust
// DatasetProvenance): derived at the read face over the runtime truth (the
// backend's results set + shared-attach table), never persisted. The
// assignment faces keep the three apart (the attach resolver de-conflicts
// against every held name and private registration yields to the shared
// vocabulary); the one mint-side corner -- a manifest entry literally named
// result_N -- derives as a materialized result. The reference-form arm
// (ADR-0156) derives off the descriptor's static source-kind axis, ahead of
// the shared lookup.
export type DatasetProvenance = "uploaded" | "shared" | "materialized" | "directory_view";

// One row of the session working-set list face (issue #1597): the descriptor
// plus the derived origin. The two extra fields are optional so a plain
// descriptor (the workspace management face's manifest rows) stays assignable
// -- those rows carry no origin and render no provenance badge. `shared_entry_name`
// exists only on a "shared" row: the manifest entry name behind the (possibly
// de-conflicted) session alias.
export type WorkingSetRow = DatasetDescriptor & {
  provenance?: DatasetProvenance;
  shared_entry_name?: string;
};

// One candidate row of the composer's "@" dataset picker (ADR-0160 D3): the
// reference name the insertion writes (a shared row carries its session-side
// authoritative alias) plus the display label, origin, and liveness a row
// renders. Mirrors the Rust `MentionDatasetRow`.
export interface MentionDatasetRow {
  reference_name: string;
  display_name: string;
  provenance: DatasetProvenance;
  is_active: boolean;
  // Shared rows only: the manifest's store file is gone (kept and flagged,
  // never hidden -- ADR-0141 D8).
  file_missing: boolean;
}

// Why a result_N went stale (issue #40/#41/#1712, mirrors the Rust
// StaleReason). Independent of SourceLifecycleKind: a result can also be
// invalidated by its own discard, which is not a source event (it appends a
// non-rendered Discard transcript event, ADR-0163 D3/D8). The UI renders each
// variant distinctly: "Deleted" -> "已删除"; "Replaced" -> "已更新";
// "Discarded" -> "已弃用" on the discarded result itself and "因「X」已弃用
// 而失效" downstream.
export type StaleReason = "Deleted" | "Replaced" | "Discarded";

// Why a result_N is stale (issue #40/#41/#1712): a snapshot of the
// invalidating event's identity -- the ADR-0040 traceability anchor (the
// soft-invalidate mechanism itself is ADR-0013), captured when the cascade
// marked this result stale. Mirrors the Rust StaleAnchor. For a source event
// the reference name is the source's; for a discard it is the discarded
// result itself, so the discarded row reads "已弃用" while its downstream rows
// read "因「result_N」已弃用而失效".
export interface StaleAnchor {
  // Reference name of the invalidating event's subject (the source for a
  // delete/replace; the discarded result itself for a discard).
  reference_name: string;
  // Display label of that subject at event time (rendered in the stale badge).
  display_name: string;
  // Which kind of event invalidated this result (issue #41). Mirrors the Rust
  // #[serde(default)] -> Deleted, but the field is required on the wire: the
  // backend always serializes it, and older payloads predate #40 entirely
  // (stale was absent), so there is no "missing reason" shape to deserialize.
  reason: StaleReason;
  // The seq of the invalidating transcript event (ADR-0163 D3/D8): optional --
  // absent on anchors written before the split and on non-event invalidations
  // (omitted on the wire via serde skip). Data prerequisite for future
  // branching; not rendered.
  at_seq?: number;
}

// Discriminated union (serde adjacently-tagged: `#[serde(tag="kind", content="data")]`).
// Every variant carries `kind`; only the struct/newtype variants carry `data`.
export type LoadError =
  | { kind: "LegacyExcel" }
  | { kind: "UnsupportedFormat"; data: { requested: string } }
  | { kind: "Parse"; data: { detail: string } }
  | { kind: "Io"; data: { detail: string } }
  | { kind: "UnknownDataset"; data: { reference_name: string } }
  | { kind: "DirectoryGlobEscape" }
  | { kind: "DirectoryNoParquet" }
  | { kind: "DirectorySchemaMismatch"; data: { detail: string } }
  | { kind: "Other"; data: { detail: string } };

// Why auto-tidy couldn't confidently rectify a sheet (issue #750): mirrors
// the Rust GuidanceReason (plain-string unit variants on the wire). The dialog
// renders one reason line under each failing sheet's heading so the user sees
// WHAT to look for instead of guessing (ADR-0042 informed decisions).
export type GuidanceReason =
  | "EmptySheet"
  | "MultipleHeaderRows"
  | "NoHeaderRow"
  | "AmbiguousHeaderZone";

// One sheet's two-state on the guidance wire (issues #750/#751), mirroring
// the Rust GuidanceSheetState (serde adjacently tagged): auto-tidy resolved
// the sheet (the detected header row rides as the dialog's pre-fill guess)
// or deferred to the user (the failure reason rides instead). Guess and
// reason are mutually exclusive at the type level.
export type GuidanceSheetState =
  | { kind: "AutoTidied"; data: { header_row: number } }
  | { kind: "NeedsGuidance"; data: { reason: GuidanceReason } };

export interface GuidanceSheet {
  name: string;
  // The FIRST preview window's raw rows (rendered strings), inlined so the
  // initial render needs no round trip (issue #750). Later windows ride
  // guidanceWindow.
  preview: string[][];
  // Total row count of the sheet (issue #750): drives the pager's position
  // indicator, next-page disable, and visibility (fits-one-window -> hidden).
  total_rows: number;
  // This sheet's two-state (issue #750/#751): auto-resolved with a header
  // pre-fill guess, or deferred to the user with the failure reason.
  state: GuidanceSheetState;
}

export interface GuidanceRequest {
  source_path: string;
  workbook_name: string;
  sheets: GuidanceSheet[];
}

export interface SheetGuidance {
  name: string;
  rectify: SheetRectify;
}

export type LoadOutcome =
  | { kind: "Loaded"; data: DatasetDescriptor }
  | { kind: "NeedsGuidance"; data: GuidanceRequest }
  | { kind: "Error"; data: LoadError };

// One page of a dataset rows (ADR-0024 windowed display). Cells are CAST to
// VARCHAR (NULL renders as "") server-side. `total` is the full row count so a
// truncated page never masquerades as complete (ADR-0030).
export interface RowPage {
  columns: ColumnSchema[];
  rows: string[][];
  total: number;
  offset: number;
  limit: number;
}

// One entry of the delete-impact preview (issue #1063): a live result that a
// source removal would mark stale. The delete-confirm dialogs render the
// display label verbatim. Mirrors the Rust `DeleteImpactEntry`.
export interface DeleteImpactEntry {
  reference_name: string;
  display_name: string;
  // ADR-0159 D3: a conservative result has no named dependencies and is
  // invalidated by any source event, so the impact list labels it as an
  // inference instead of a certain dependency.
  conservative: boolean;
}

// How a result's lineage edge was determined (ADR-0159 D1/D3). Mirrors the
// Rust LineagePrecision (snake_case on the wire, same as LineageKind).
export type LineagePrecision = "precise" | "conservative";

// The role of one node in the read-only upstream view (ADR-0159 D6). Mirrors
// the Rust LineageKind (snake_case on the wire).
export type LineageKind = "result" | "source" | "ghost" | "conservative_sentinel";

// One node of the upstream lineage closure. Read-only data: the view renders
// sources and ghosts as plain text, while live result nodes are navigation
// targets (the lineage face opens their result tab).
export interface LineageNode {
  reference_name: string;
  display_name: string;
  precision: LineagePrecision;
  kind: LineageKind;
  upstream: LineageNode[];
  // The invalidating event that made this node stale; rendered as a ghost.
  invalidated_by?: StaleAnchor;
}

// The read-only upstream lineage view for one result (ADR-0159 D6). Derived
// at read time; no persisted fact. The root is identified by the caller's
// request; its stale anchor renders in the result view's stale disclosure.
export interface LineageView {
  precision: LineagePrecision;
  upstream: LineageNode[];
}

// The discard-confirm dialog's preview (issue #1712): the downstream results a
// discard would invalidate plus the table that would become the next
// question's default. Mirrors the Rust DiscardImpactPreview. Read-only and
// lenient like the delete-impact preview -- the commit path reports the typed
// refusal itself.
export interface DiscardImpactPreview {
  downstream: DeleteImpactEntry[];
  next_active: DeleteImpactEntry | null;
}
