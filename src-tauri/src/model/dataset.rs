//! Dataset, ingest, and row-read domain types. The descriptor is the central
//! artifact: the source-of-truth shared with the UI and the LLM payload window.

use serde::{Deserialize, Serialize};

/// One column's canonical schema (ADR-0032): the DuckDB physical type verbatim,
/// under a single canonical name (no alias mixing). Nested STRUCT/LIST/MAP
/// expansion arrives with JSON in slice 2; slice 1 (CSV) is flat types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnSchema {
    pub name: String,
    pub canonical_type: String,
}

/// One Excel sheet's user-chosen rectify decisions (ADR-0042): only the user's
/// explicit choices enter the recipe; the deterministic auto-tidy algorithm
/// itself never does -- resume re-runs the current version. Recorded on the
/// descriptor so a future recipe (ADR-0034) can persist it. CSV / Parquet /
/// JSON sheets carry `NotApplicable`; a committed Excel sheet always carries
/// an explicit `User` choice (ADR-0148) -- the pre-flip auto-tidied variant is
/// legacy, kept only so old descriptors still deserialize.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetRectify {
    /// 1-based index of the row whose cells become the column header. Rows
    /// above it (titles, blanks) are skipped. `1` = the first row is the
    /// header (the plain single-header shape).
    pub header_row: u32,
    /// 1-based absolute row indices *below* the header row to drop when
    /// materializing (separator / sub-header / footer rows). Data rows are
    /// every non-header, non-skipped row from the header down to the last
    /// non-empty row. Empty by default (skip nothing).
    pub skip_rows: Vec<u32>,
}

/// Provenance of a dataset's rectify state (ADR-0042): turns the rule "only the
/// user's explicit choices are recorded; the deterministic auto-tidy algorithm
/// is never persisted" into a type-level invariant instead of a convention. A
/// future recipe re-derives the materialized table from this provenance.
///
/// - [`RectifyProvenance::NotApplicable`]: the format has no rectify step
///   (CSV / Parquet / JSON).
/// - [`RectifyProvenance::Auto`]: LEGACY -- no longer produced (every Excel
///   commit is user-confirmed since ADR-0148, so the variant would lie). Kept
///   only so persisted descriptors from before the flip still deserialize.
/// - [`RectifyProvenance::User`]: the user supplied explicit header/skip choices
///   via the guided path; the params ride the descriptor so a future recipe can
///   persist them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum RectifyProvenance {
    NotApplicable,
    Auto,
    User(SheetRectify),
}

impl Default for RectifyProvenance {
    /// `NotApplicable` -- the common case for the non-Excel formats, and the
    /// safe fallback when a deserialized descriptor omits the field.
    fn default() -> Self {
        Self::NotApplicable
    }
}

/// Per-dataset privacy controls (ADR-0011, issue #9 slice 5): govern what of a
/// source Dataset may leave the local trust boundary in the LLM payload. The
/// config rides the descriptor (the single source of truth shared with the UI),
/// so it persists in the working-set metadata across UI resize, active-dataset
/// switch, and source replace. The actual payload **pruning** happens in the
/// query-loop window assembler (PRD #1) -- this slice only stores + reads the
/// config, keeping a clear cross-PRD contract: #1 reads `privacy` off the same
/// descriptor it already reads schema/sample from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetPrivacy {
    /// Whether any sample rows of this dataset may be sent off-machine
    /// (ADR-0011). Defaults to true: real samples measurably improve SQL
    /// quality on dirty data, which is the product's lifeblood. When false,
    /// PRD #1 will ensure no cell values of this dataset enter the LLM payload.
    #[serde(default = "default_send_samples")]
    pub send_samples: bool,
    /// Column names marked "type only" (ADR-0011). Stored by column name (a
    /// column has no separate display name in v1). Treated as a set at read
    /// time, so stale entries after a schema-changing replace are simply
    /// ignored. PRD #1 will use this to exclude the column's values and name
    /// from the LLM payload, sending only the DuckDB type.
    #[serde(default)]
    pub type_only_columns: Vec<String>,
}

/// Serde default for [`DatasetPrivacy::send_samples`]: true (ADR-0011 default --
/// real samples sent, user-controlled, honestly disclosed).
fn default_send_samples() -> bool {
    true
}

impl Default for DatasetPrivacy {
    /// Samples on, no type-only columns -- the ADR-0011 default. Used when a
    /// deserialized descriptor omits `privacy` (backward compat with older
    /// recipes), and as the initial state of every freshly loaded Dataset.
    fn default() -> Self {
        Self {
            send_samples: true,
            type_only_columns: Vec::new(),
        }
    }
}

/// One entry of the delete-impact preview (issue #1063): a live result that a
/// source removal would mark stale. Carries the display label so the delete-
/// confirm dialogs render human names without a second lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteImpactEntry {
    /// Reference name of the result that would go stale (`result_N`).
    pub reference_name: String,
    /// Display label, as shown in the confirm dialog's impact list.
    pub display_name: String,
    /// Whether the entry is a conservative inference rather than a known
    /// dependency (ADR-0159 D3): a parse-failed result is sensitive to any
    /// source event, so the dialog labels it as such instead of presenting
    /// it as certain.
    pub conservative: bool,
}

/// The discard-confirm dialog's preview (issue #1712): the downstream results
/// a discard would invalidate plus the table that would become the default
/// target afterwards. Read-only and lenient like [`DeleteImpactEntry`]'s
/// preview: an unknown name yields an empty downstream list and the current
/// default (the discard path itself reports the typed refusal).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardImpactPreview {
    /// Live downstream results the discard would mark stale, ascending
    /// `result_N` order (the discarded result itself is not listed).
    pub downstream: Vec<DeleteImpactEntry>,
    /// The result the next question would default to after the discard --
    /// resolved by the same rule as `resolve_active` with the discard closure
    /// excluded. `None` means no default target remains.
    pub next_active: Option<DeleteImpactEntry>,
}

/// How a result's lineage edge was determined (ADR-0159 D1/D3). `Precise`
/// means the producing SQL parsed and the edge lists the names it actually
/// read; `Conservative` means the SQL could not be parsed, so the result is
/// treated as sensitive to any source event instead of pretending to know
/// its members.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineagePrecision {
    Precise,
    Conservative,
}

/// The role of one node in the read-only upstream lineage view (ADR-0159 D6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageKind {
    /// A materialized result; expandable into its upstream edges.
    Result,
    /// A live source; always a leaf.
    Source,
    /// A dependency whose descriptor is gone; rendered read-only.
    Ghost,
    /// The terminal marker under a conservative result: the view cannot name
    /// the dependencies, so expansion stops here (ADR-0159 D3).
    ConservativeSentinel,
}

/// One node of the upstream lineage closure (ADR-0159 D6). Nodes are
/// read-only: the UI renders them as plain text, never as navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageNode {
    /// Reference name; empty for the conservative sentinel.
    pub reference_name: String,
    /// Display label; empty for the conservative sentinel.
    pub display_name: String,
    /// This node's own dependency precision (sources are precise).
    pub precision: LineagePrecision,
    pub kind: LineageKind,
    /// Direct upstream dependencies. Empty for sources, ghosts, and the
    /// sentinel; a conservative result carries exactly the sentinel.
    pub upstream: Vec<LineageNode>,
    /// The invalidating event that made this node stale, if any. The UI
    /// renders it as a read-only ghost line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalidated_by: Option<StaleAnchor>,
}

/// The read-only upstream lineage view for one materialized result (ADR-0159
/// D6). Derived at read time from the runtime graph; no persisted fact. The
/// root is identified by the caller's request; its stale anchor renders in
/// the result view's stale disclosure and is not repeated here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageView {
    pub precision: LineagePrecision,
    /// Direct dependencies; each recursive node carries its own upstream.
    pub upstream: Vec<LineageNode>,
}

/// One source Dataset's portable reference (ADR-0034/0036/0042). Paths use
/// the **hybrid representation** ADR-0036 §4 mandates: `source_path` is always
/// absolute (the fallback resolver); `relative_path` is set when the source
/// lives inside the `recipe.json` file's directory subtree (the primary resolver --
/// it survives "move the folder" portability). Cross-volume / outside-subtree
/// sources carry `relative_path = None`, and resume falls back to
/// `source_path`. Both forms undergo fingerprint verification (ADR-0035).
///
/// The rectify choices are the user's explicit decisions (CSV/JSON/Parquet =
/// N/A; Excel carries the user header/skip decisions, never the auto-tidy
/// algorithm), and the fingerprint is the v2 source hash -- the hash of the
/// file copy-in reads plus the reader fn spelling (issue #1507; resumed
/// read-only, fixed by re-upload; a pre-v2 bare hash resumes through the
/// algorithm-upgrade allow). The display label rides
/// along so a user rename survives resume (ADR-0037 display-layer only -- the
/// reference name is the stable identity SQL / the chain
/// use).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRef {
    pub reference_name: String,
    pub display_name: String,
    /// Absolute filesystem path -- the always-present fallback resolver
    /// (ADR-0036 §4). Older v1 recipes written before hybrid paths land here
    /// and resume treats them as absolute-only.
    pub source_path: String,
    /// Path relative to the `recipe.json` file's directory, when the source lives in
    /// that subtree (ADR-0036 §4). `None` when the source is outside the
    /// subtree or on a different volume (where a relative path is not
    /// expressible). Resume tries this first, then `source_path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    #[serde(default)]
    pub rectify: RectifyProvenance,
    pub fingerprint: String,
    /// The copy-in reader the registration-time SQL function named
    /// (ADR-0137 D4): the normalized tabular spelling (`read_json_auto` /
    /// `read_csv_auto` / `read_parquet`) for a programmatically registered
    /// source, `None` for manual-ingest sources and legacy recipes. A
    /// watermark-miss replay consults this BEFORE extension dispatch so a
    /// function-name / extension mismatch re-reads with the reader that
    /// produced the snapshot. The one corner that names no SQL fn: a
    /// non-tabular call on a tool_output original records the staged
    /// file's extension-dispatched reader (the #433 fallback posture).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
    /// The static source-form axis (ADR-0156 D1): a copy-in file source vs
    /// a reference-form directory dataset. Decides the resume split -- a
    /// directory source rebuilds its view instead of re-reading a snapshot,
    /// and probes skip the tree-snapshot check (no snapshot exists).
    /// `#[serde(default)]` keeps older recipes deserializing to the copy-in
    /// form.
    #[serde(default)]
    pub source_kind: SourceKind,
}

/// The descriptor of a loaded source Dataset: the artifact registered in the
/// working set and surfaced to the UI (and, later, the LLM payload).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetDescriptor {
    /// Reference name (ADR-0037): machine name, fixed at creation. Used by SQL,
    /// the recipe chain, and the active-dataset pointer.
    pub reference_name: String,
    /// Display label (ADR-0037): user-renamable; defaults to the original
    /// filename/sheet stem, falling back to the reference name when no stem can
    /// be extracted.
    pub display_name: String,
    /// Absolute source path (the original file -- never modified, ADR-0004).
    pub source_path: String,
    /// Per-column canonical DuckDB types (ADR-0032).
    pub columns: Vec<ColumnSchema>,
    /// Total row count of the frozen snapshot.
    pub row_count: u64,
    /// First 3 rows frozen at copy-in (ADR-0026), each a vector of rendered cells.
    pub sample: Vec<Vec<String>>,
    /// Content identity (ADR-0042): on the private face the v2 source hash --
    /// `v2:` + the streaming SHA256 of the file copy-in reads + the reader fn
    /// spelling; on the shared face the store's content key (a bare SHA256
    /// hex). Rectify choices still partition it (they change what copy-in
    /// reads). Resume compares it against the recipe's record; a materialized
    /// result_N ships it empty (identity = the reference name).
    pub fingerprint: String,
    /// The snapshot file's byte size (issue #1485): the data body's on-disk
    /// size, stat'ed off the store file at landing (the source file may have
    /// moved; the store file IS the data). `#[serde(default)]` keeps older
    /// manifests and recipes deserializing to 0 -- the detail pane renders no
    /// size line for 0, never a fake value.
    #[serde(default)]
    pub size_bytes: u64,
    /// Rectify provenance (ADR-0042): how the dataset's header/skip state was
    /// determined -- format N/A, Excel auto-tidy (not recorded), or the user's
    /// explicit guided choices (carried so a future recipe can persist them).
    #[serde(default)]
    pub rectify: RectifyProvenance,
    /// Privacy controls (ADR-0011, issue #9 slice 5): what of this dataset may
    /// leave the local trust boundary in the LLM payload. Defaults to "samples
    /// on, no type-only columns"; `#[serde(default)]` keeps older descriptors
    /// (and recipes) deserializing to that default.
    #[serde(default)]
    pub privacy: DatasetPrivacy,
    /// Stale-state anchor (issue #40/#41, ADR-0013): `None` for an active
    /// dataset; `Some` for a stale result_N whose upstream source was removed
    /// or replaced, naming the source lifecycle event that invalidated it
    /// (traceability, ADR-0040). A
    /// stale result stays visible (read_rows / thread) but is excluded from the
    /// LLM working set and refused as a new SQL reference. `#[serde(default)]`
    /// keeps older descriptors (and recipes) deserializing to active -- a result
    /// is fresh unless explicitly marked stale by the cascade. Omitted on the
    /// wire when active (`skip_serializing_if`), so a fresh descriptor's JSON is
    /// byte-identical to pre-#40 (an active result never carried the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<StaleAnchor>,
    /// The static source-form axis (ADR-0156 D1): a copy-in file source (the
    /// every-existing kind) vs a reference-form directory dataset (the
    /// directory glob is the definition; no copy, no freeze). Known at
    /// ingest time and never drifts -- the static twin of the runtime
    /// provenance derivation, which carries its own reference-form arm.
    /// `#[serde(default)]` keeps older manifests and recipes deserializing
    /// to the copy-in form.
    #[serde(default)]
    pub source_kind: SourceKind,
}

/// The dataset's source form (ADR-0156 D1): how the data body relates to
/// its origin. A copy-in source freezes content into a session-tree
/// snapshot at ingest; a directory view references the directory's current
/// parquet files by glob -- every query reads the directory as it stands
/// now (live-source semantics, ADR-0156 D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// A copy-in source: the data body is a frozen snapshot (uploaded,
    /// derived, or shared-store attached).
    #[default]
    File,
    /// A reference-form directory dataset: the definition is the directory
    /// root plus the fixed recursive parquet glob; the view binds the glob.
    /// Liveness is proactively gated at ingest and at the resume rebuild,
    /// while the per-turn sandbox re-bind surfaces a directory vanishing
    /// between those gates as an honest query-time IO error.
    DirectoryView,
}

/// Why a result_N went stale (issue #40/#41/#1712, ADR-0013/0040/0041/0158).
/// Independent of [`SourceLifecycleKind`](crate::model::SourceLifecycleKind):
/// a result can also be invalidated by its own discard, which is not a source
/// event and appends no lifecycle event. The UI renders each variant
/// distinctly in the stale badge: `Deleted` -> "因源已删除而失效";
/// `Replaced` -> "因源已更新而失效"; `Discarded` -> "已弃用" on the discarded
/// result itself and "因「X」已弃用而失效" on a downstream result.
// `Default` -> `Deleted` is intentional: a StaleAnchor deserialized from a
// pre-#41 recipe carries no `reason` field, and Deleted was the only stale
// cause that existed before #41's replace-cascade, so defaulting to Deleted
// preserves the prior semantics byte-for-byte (an older session's stale
// results were all delete-cascaded).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StaleReason {
    /// The source was removed (issue #38/#40): the reference name is gone from
    /// the shared namespace and its data is truly unreachable.
    #[default]
    Deleted,
    /// The source was re-uploaded under the same reference name (ADR-0025,
    /// issue #41): the name still resolves (now to a new snapshot), but v1
    /// treats the cascade as a dead turn (ADR-0041) -- the old derivation is
    /// never revived, the user re-asks against the new data.
    Replaced,
    /// The result was discarded by the user (issue #1712, ADR-0158): a soft
    /// invalidation of the result itself and its transitive dependents. Not a
    /// source event -- the descriptor, the visible history row, and the
    /// physical table all stay; only tool references and the LLM window drop
    /// it, and GC may reclaim it later (ADR-0013).
    Discarded,
}

/// Why a result_N is stale (issue #40/#41/#1712, ADR-0013/0040): a snapshot
/// of the invalidating event's identity, captured on the affected result when
/// the cascade marks it. For a source event the reference name is the source's
/// stable identity and the display label is carried verbatim so the UI can
/// render "因「Orders」已删除而失效" / "因「Orders」已更新而失效" after the
/// source itself is gone or swapped. For a discard (issue #1712) the anchor
/// points at the discarded result itself, so the discarded row reads "已弃用"
/// and its downstream rows read "因「result_N」已弃用而失效". Each stale result
/// traces back to exactly one invalidating event (ADR-0040 traceability
/// anchor); [`StaleReason`] says which kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleAnchor {
    /// Reference name of the invalidating event's subject -- the source for a
    /// delete/replace, or the discarded result itself for a discard.
    pub reference_name: String,
    /// Display label of that subject at event time, so the thread still names
    /// what was removed/replaced/discarded after the descriptor changes or the
    /// source is gone.
    pub display_name: String,
    /// Which kind of event invalidated this result (issue #41).
    /// `#[serde(default)]` -> [`StaleReason::Deleted`] keeps pre-#41 recipes
    /// loading (reason was the only stale cause before the replace-cascade).
    #[serde(default)]
    pub reason: StaleReason,
    /// The `seq` of the invalidating transcript event (ADR-0163 D3/D8): the
    /// source lifecycle event for a delete/replace cascade, or the `Discard`
    /// event for a user discard. Lets a future branch rebuild decide whether a
    /// stale happened before or after the branch point. `None` on every anchor
    /// written before ADR-0163 and on non-event invalidations (e.g. a
    /// workspace shared-entry miss at resume); honest degradation, omitted on
    /// the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_seq: Option<u64>,
}

/// Where a working-set entry came from (issue #1597): the read-face derivation
/// over the runtime truth -- the working set's results set (a materialized
/// turn result, ADR-0024) and the session's shared-attach table (a workspace
/// manifest entry under its sticky alias, ADR-0141) -- everything else is a
/// session-private upload. Derivation, not persistence: the origin is
/// reconstructible at every read (resume restores the attach records before
/// replay and replay re-registers the results), so no stored copy exists to
/// drift (ADR-0141 D8's derived-read-face posture). Every assignment face
/// keeps the three apart -- the attach resolver de-conflicts against every
/// held name (results included) and each private registration yields to the
/// shared vocabulary -- so within a live session one name is never both an
/// alias and a result. The single exception is mint-side and pre-existing:
/// a manifest entry literally named `result_N` (the result mint scans only
/// the results set), and the derivation reads such a name as a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DatasetProvenance {
    /// A session-private upload (the private ingest's registered source).
    Uploaded,
    /// A workspace manifest entry attached under its (possibly de-conflicted)
    /// session alias; `WorkingSetRow::shared_entry_name` names the manifest
    /// entry. Sticky: a retired alias keeps the origin (the record survives
    /// the gone entry, D7).
    Shared,
    /// A materialized turn result (`result_N`, main-DB physical table).
    Materialized,
    /// A reference-form directory dataset (ADR-0156 D1): the descriptor's
    /// static source-kind axis says the entry is a live view over an
    /// external parquet directory, not a copy-in snapshot.
    DirectoryView,
}

/// One row of the session working-set list face (issue #1597): the descriptor
/// flattened verbatim plus the derived origin. A read-face wrapper only --
/// `DatasetDescriptor` itself stays clean so recipes never carry a redundant
/// provenance copy.
#[derive(Debug, Clone, Serialize)]
pub struct WorkingSetRow {
    /// The row's descriptor, flattened (the JSON stays one object; the
    /// frontend reads it as the same descriptor shape it already knows).
    #[serde(flatten)]
    pub descriptor: DatasetDescriptor,
    /// The derived origin (see [`DatasetProvenance`]).
    pub provenance: DatasetProvenance,
    /// For a shared row: the manifest entry name behind the (possibly
    /// de-conflicted) session alias. Omitted on the wire otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared_entry_name: Option<String>,
}

/// One candidate row of the composer's `@` dataset picker (ADR-0160 D3): the
/// reference name the insertion writes plus the display label, origin, and
/// liveness a row renders. Shared rows carry the session-side authoritative
/// name -- the pre-assigned alias when private history forced a de-conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MentionDatasetRow {
    /// The name the `@` token spells: the working-set reference name, or the
    /// shared entry's session-side alias.
    pub reference_name: String,
    /// The row's display label (ADR-0037).
    pub display_name: String,
    /// Derived origin, same derivation as [`WorkingSetRow::provenance`].
    pub provenance: DatasetProvenance,
    /// True for the dataset the next question would default to.
    pub is_active: bool,
    /// Shared rows only: the manifest's store file is gone (ADR-0141 D8 --
    /// kept and flagged, never hidden).
    pub file_missing: bool,
}

/// Why auto-tidy couldn't confidently rectify one sheet (issue #750). The
/// variants mirror `auto_tidy`'s [`NeedsGuidance`](crate::ingest::tidy::TidyOutcome)
/// discrimination points one for one, so the guided-load dialog can name under
/// each sheet heading what the user should be looking at instead of leaving
/// them to guess (ADR-0042 -- an informed explicit decision). Crosses IPC as a
/// plain string (unit variants), mirrored in `src/types/dataset.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuidanceReason {
    /// Every row is blank -- the sheet carries no content to anchor on.
    EmptySheet,
    /// Two or more header-like rows above the first data row: a multi-row
    /// header the auto algorithm won't guess how to splice.
    MultipleHeaderRows,
    /// The first non-blank row already carries data -- no header zone above
    /// it to anchor on.
    NoHeaderRow,
    /// Several non-header-like rows sit above the first data row -- the auto
    /// algorithm can't tell which (if any) is the header.
    AmbiguousHeaderZone,
}

/// One sheet's state on the guided-load wire (issues #750/#751): auto-tidy
/// resolved it confidently -- then the detected header row rides the request
/// as the dialog's pre-fill guess -- or it deferred to the user, and the
/// failure reason rides instead. The tagged union keeps guess and reason
/// mutually exclusive at the type level (`RectifyProvenance` precedent); the
/// pre-#751 `reason: Option<...>` could name the failure but couldn't carry
/// the resolved sheets' guess. Crosses IPC adjacently tagged, mirrored in
/// `src/types/dataset.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum GuidanceSheetState {
    /// Auto-tidy succeeded (issue #751): every workbook parks on the
    /// confirmation dialog regardless of the tidy outcome (ADR-0148), so a
    /// full-green workbook's sheets all land here too. Carries the detected
    /// header row -- 1-based absolute, [`SheetRectify::header_row`]
    /// semantics -- as the dialog's pre-fill guess, which never commits
    /// without the user's tick.
    AutoTidied { header_row: u32 },
    /// Auto-tidy gave up on this sheet (issue #750); carries WHY, so the
    /// dialog can surface it under the sheet heading.
    NeedsGuidance { reason: GuidanceReason },
}

/// One visible Excel sheet's raw preview for the guided-load dialog: enough rows
/// (rendered as strings) for the user to locate the header row and mark skips.
/// Pre-rectify, so merged cells appear as their top-left value with blanks below
/// -- exactly what the user sees in Excel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuidanceSheet {
    pub name: String,
    /// The FIRST preview window's raw cell rows as rendered strings (ADR-0026
    /// rendering) -- inlined so the initial dialog render needs no extra round
    /// trip (issue #750). Later windows ride the `guidance_window` command.
    pub preview: Vec<Vec<String>>,
    /// Total row count of the sheet (issue #750): drives the pager's position
    /// indicator, its next-page disable, and its visibility (a sheet that fits
    /// one window shows no pager).
    pub total_rows: usize,
    /// This sheet's two-state (issue #750/#751): auto-resolved with a header
    /// pre-fill guess, or deferred to the user with the failure reason.
    pub state: GuidanceSheetState,
}

/// Every Excel workbook's confirmation request (ADR-0148; supersedes the
/// ADR-0015 failure-only trigger): no sheet is loaded -- the working set is
/// untouched (AC6/AC7) -- and the user's per-sheet choices re-enter via
/// [`LoadOutcome`] -> guided ingest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuidanceRequest {
    pub source_path: String,
    /// Readable workbook stem (display label, ADR-0037).
    pub workbook_name: String,
    /// One preview per visible, non-blank sheet, in workbook order.
    pub sheets: Vec<GuidanceSheet>,
}

/// One sheet's guided-load answer: the sheet name plus the user's rectify
/// choices. A guided ingest takes one per sheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SheetGuidance {
    pub name: String,
    pub rectify: SheetRectify,
}

/// Why an ingest failed. Surfaced to the UI; a failed load leaves the working
/// set unchanged (a bad file never pollutes the session -- PRD AC7). Crosses IPC
/// inside `LoadOutcome::Error` as this serde struct; the frontend renders each
/// kind through the locale catalog (issue #121), so the hand-written `Display`
/// below is Rust-log-only -- it is NOT the IPC contract and carries no user
/// wording (the Chinese lives once, in the locale files).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum LoadError {
    UnsupportedFormat {
        requested: String,
    },
    /// Legacy `.xls` (BIFF8) is rejected in v1 -- the excel toolchain only
    /// handles `.xlsx`, and bundling a converter is out of scope (YAGNI). The
    /// user must re-save as `.xlsx` (ADR-0015). Surfaced distinctly from a
    /// generic unsupported format so the UI can show the actionable hint.
    LegacyExcel,
    Parse {
        detail: String,
    },
    Io {
        detail: String,
    },
    /// A replace targeted a reference name no dataset carries (issue #131).
    /// Surfaced distinctly from `Other` so the frontend renders the shared
    /// `error.dataset.notFound` catalog id instead of flattening a backend
    /// free-text detail into the primary message.
    UnknownDataset {
        reference_name: String,
    },
    /// The picked directory holds no parquet files (ADR-0156 D2:
    /// parquet-only in v1). Surfaced distinctly so the UI can name the
    /// format constraint and the user can self-correct by picking a
    /// directory that has parquet files.
    DirectoryNoParquet,
    /// The directory's parquet files disagree on the column schema
    /// (ADR-0156 D2: `union_by_name` is off, a mismatch fails ingest).
    /// The detail names the odd file and its difference -- English
    /// technical text for the frontend's folded details region.
    DirectorySchemaMismatch {
        detail: String,
    },
    /// The picked directory's path holds glob metacharacters (ADR-0156
    /// D2): the recursive glob is spliced with the raw path, so a name
    /// like `Reports[old]` reads as a character class and a starred name
    /// silently sweeps sibling directories past the picked root. Refused
    /// up front so the glob always means the directory the user picked.
    DirectoryGlobEscape,
    Other {
        detail: String,
    },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // Rust-log-only (issue #121): the IPC contract is the serde struct above
        // and the user wording lives in the frontend locale catalog, so these
        // English identifiers never reach the UI.
        match self {
            Self::UnsupportedFormat { requested } => {
                write!(f, "unsupported format: {requested}")
            }
            Self::LegacyExcel => write!(f, "legacy .xls not supported (re-save as .xlsx)"),
            Self::Parse { detail } => write!(f, "parse failed: {detail}"),
            Self::Io { detail } => write!(f, "read failed: {detail}"),
            Self::UnknownDataset { reference_name } => {
                write!(f, "dataset not found: {reference_name}")
            }
            Self::DirectoryNoParquet => {
                write!(f, "directory holds no parquet files (parquet-only in v1)")
            }
            Self::DirectorySchemaMismatch { detail } => {
                write!(f, "directory schema mismatch: {detail}")
            }
            Self::DirectoryGlobEscape => {
                write!(f, "directory path holds glob metacharacters")
            }
            Self::Other { detail } => write!(f, "load failed: {detail}"),
        }
    }
}
impl std::error::Error for LoadError {}

/// Outcome of an ingest attempt at the command boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
// The size_bytes field (issue #1485) tips the Loaded variant over clippy's
// variant-size heuristic; the enum crosses IPC whole, so boxing the descriptor
// would tax every construction and match site for no allocation saved where
// it matters.
#[allow(clippy::large_enum_variant)]
pub enum LoadOutcome {
    Loaded(DatasetDescriptor),
    /// An Excel workbook parked on the confirmation dialog (ADR-0148): the
    /// load is *not* an error -- the UI gathers per-sheet acceptance (checked
    /// sheets + header/skip choices, ADR-0042 user decisions) and commits via
    /// the guided path. The working set is unchanged.
    NeedsGuidance(GuidanceRequest),
    Error(LoadError),
}

/// Why a display-label rename was rejected (ADR-0037). A rename only ever touches
/// the display name -- never the reference name -- so a rejection leaves the
/// working set and every existing reference (SQL FROM, recipe chain, active
/// pointer) unchanged. Crosses IPC as this serde struct, wrapped in
/// [`SessionError::RenameDataset`](crate::session::store::SessionError) (issue
/// #121); the frontend narrows on `kind` and renders a locale message, so the
/// hand-written `Display` below is Rust-log-only -- NOT the IPC contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum RenameError {
    /// No dataset carries the given reference name.
    NotFound(String),
    /// The requested display label is already shown by another dataset (display-
    /// layer uniqueness, ADR-0037). The user must pick a different label; a
    /// rename is an explicit user action, so silent de-conflict would surprise.
    DisplayTaken(String),
    /// The requested display label is empty or whitespace-only (ADR-0037). A
    /// display label must be visible, so blanks are rejected; the user must
    /// supply a non-blank label.
    InvalidLabel,
}

impl std::fmt::Display for RenameError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // Rust-log-only (issue #121): the IPC contract is the serde struct above
        // and the user wording lives in the frontend locale catalog, so these
        // English identifiers never reach the UI.
        match self {
            Self::NotFound(name) => write!(f, "dataset not found: {name}"),
            Self::DisplayTaken(label) => write!(f, "display label already taken: {label}"),
            Self::InvalidLabel => write!(f, "invalid display label (empty or whitespace)"),
        }
    }
}
impl std::error::Error for RenameError {}

/// Why a row read failed. A turn no longer fails across this type -- turn
/// failures are [`TurnOutcome::Failed`] (ADR-0028), so a turn always produces an
/// outcome. This type remains only for [`crate::session::Session::read_rows`]: a
/// row read is not a turn, and its failures cross IPC as this serde struct,
/// wrapped in [`SessionError::RowRead`](crate::session::store::SessionError) (issue
/// #121); the frontend narrows on `kind` and renders a locale message. The
/// hand-written `Display` below is Rust-log-only -- NOT the IPC contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum RowReadError {
    /// A row read targeted a reference name that is not in the working set.
    UnknownDataset(String),
    /// The row-page query failed in the engine (a read-side DuckDB error while
    /// counting or paging rows), or the session engine failed to materialize.
    /// Distinct from a turn's SQL failing, which is now a [`TurnOutcome::Failed`].
    Execute(String),
    /// A full-result pull (export / copy, issue #779) exceeded the confirm
    /// threshold and the caller did not pass `confirmed`. Carries the actual
    /// row count and the threshold so the confirm prompt can quote real
    /// numbers; resending with `confirmed: true` proceeds past the gate.
    TooLarge { row_count: u64, limit: u64 },
    /// A full-result pull (export / copy, issue #779) observed the session's
    /// cancel token mid-scan and stopped. The flag is only read here -- the
    /// next turn's `begin_turn` clears it, exactly like a turn cancel.
    Cancelled,
}

impl std::fmt::Display for RowReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // Rust-log-only (issue #121/#125): the IPC contract is the serde struct
        // above and the authoritative user wording lives in the frontend locale
        // catalog. All variants are English log identifiers; Execute no longer
        // shares a Chinese prefix with TurnOutcome::Failed -- that outcome now
        // carries a typed TurnFailure whose wording also lives in the catalog.
        match self {
            Self::UnknownDataset(name) => write!(f, "unknown dataset: {name}"),
            Self::Execute(detail) => write!(f, "row read failed: {detail}"),
            Self::TooLarge { row_count, limit } => {
                write!(f, "full pull too large: {row_count} rows over {limit}")
            }
            Self::Cancelled => write!(f, "full pull cancelled"),
        }
    }
}
impl std::error::Error for RowReadError {}

/// Which destination-file operation failed during a full-result CSV export
/// (issue #769): opening the temp file, a buffered write, the closing flush,
/// or the final rename that places the temp file at the user-chosen path
/// (issue #779 review -- the export writes a temp sibling and renames on
/// success, so a stopped or failed export never touches a pre-existing
/// destination). Crosses IPC as a bare string inside [`ExportRowsError::Io`]'s
/// payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportIoStep {
    Create,
    Write,
    Flush,
    Rename,
}

/// Why a full-result CSV export failed (issue #769). The data-source half
/// reuses [`RowReadError`] 1:1 with the paged read; a destination-file failure
/// (create / write / flush / rename) carries the step, the path, and the
/// underlying detail. The whole type crosses IPC wrapped in
/// [`SessionError::Export`](crate::session::store::SessionError) -- the
/// frontend recurses `Export.data.kind` and renders the export-domain locale
/// message (the destination half previously rode `SessionError::Engine` and
/// rendered the generic internal-error wording). The hand-written `Display`
/// below is Rust-log-only -- NOT the IPC contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum ExportRowsError {
    RowRead(RowReadError),
    Io {
        step: ExportIoStep,
        path: String,
        detail: String,
    },
}

impl From<RowReadError> for ExportRowsError {
    fn from(e: RowReadError) -> Self {
        Self::RowRead(e)
    }
}

impl std::fmt::Display for ExportRowsError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // Rust-log-only (the RowReadError precedent): the IPC contract is the
        // serde struct above and the authoritative user wording lives in the
        // frontend locale catalog.
        match self {
            Self::RowRead(r) => write!(f, "{r}"),
            Self::Io { step, path, detail } => {
                write!(f, "export {step:?} on {path} failed: {detail}")
            }
        }
    }
}
impl std::error::Error for ExportRowsError {}

/// One page of a dataset rows (ADR-0024 windowed display). Cells are CAST to
/// VARCHAR (NULL renders as the empty string) so the frontend renders uniform
/// strings. `total` is the full row count -- the frontend shows it alongside
/// the page so a truncated view never masquerades as complete (ADR-0030).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowPage {
    pub columns: Vec<ColumnSchema>,
    pub rows: Vec<Vec<String>>,
    pub total: u64,
    pub offset: u64,
    pub limit: u64,
}
