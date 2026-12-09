//! Recipe model (ADR-0034/0036/0042): the durable, portable description of a
//! Session's current working set. A `recipe.json` file is this recipe serialized as
//! text (JSON). The recipe holds only what resume needs to rebuild the working
//! set -- never the materialized result data (re-derived by eager replay),
//! never the LLM viz state (regenerated on demand, ADR-0033/0036), never any
//! execution metadata (token / row-count / timing, ADR-0036), and never any
//! secret (ADR-0036 secrets-never -- the BYOK key rides the OS keychain).
//!
//! The conversation timeline mirrors [`crate::model::ThreadEntry`] but trims
//! every field resume re-derives: a Materialized turn carries the result
//! reference name, the display label, the verbatim SQL, the terminal-text
//! body, and the optional assumption note -- but NOT the columns / sample /
//! row-count / fingerprint / viz (all rebuilt by replay). Source lifecycle
//! events pass through verbatim (ADR-0040). The productive replay chain is
//! derived from this history at resume time, so the recipe has one source of
//! truth, not two.

use std::collections::HashSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::approval::OperationKind;
use crate::contracts::loop_contract::{reduced_trace, LoopRound, TraceEntry};
use crate::model::ThinkingTrace;
use crate::model::{
    CancelledReason, RectifyProvenance, SkillLifecycleEvent, SkillLifecycleKind, SkillProvenance,
    SourceKind, SourceLifecycleEvent, SourceLifecycleKind, StaleAnchor, TextKind, TurnFailure,
};

/// Recipe format version (ADR-0036). Opening routes on this value: equal
/// -> normal; lower -> forward-migrate; higher -> honest refuse. v1's
/// `RecipeOutcome::Failed` carries the typed [`TurnFailure`] (issue #125) so
/// the failure kind survives save/resume and renders via the frontend locale.
/// The app is unreleased, so widening the Failed shape in place under v1 needed
/// no migration transform.
///
/// v2 (ADR-0082, issue #296) adds the persisted execution trace + turn
/// provenance to the display part ([`RecipeTurn::trace`] /
/// [`RecipeTurn::provenance`]), and reframes the reconstructable part as the
/// materialized promotion chain (each productive SQL is one promotion entry --
/// the chain is still derived from `history` at resume time, replay semantics
/// unchanged, ADR-0035). The v1->v2 mapping is lossless and trivial: a v1
/// Materialized turn becomes one promotion entry and gains a synthetic
/// single-call trace; older clients reading a v2 file hit the existing
/// higher-version honest-refuse path (ADR-0036).
///
/// v3 (ADR-0084) makes the result turn's promotion chain explicit in the
/// reconstructable part: `RecipeOutcome::Materialized` carries an ordered
/// `promotions` list (each a [`RecipePromotion`] with its own stale anchor)
/// instead of a single flattened reference, so a multi-promotion turn persists
/// EVERY result_N and resume replays the full chain. The v2->v3 mapping is
/// lossless: a v2 Materialized turn (single reference) wraps into a
/// one-element promotions list; older clients reading a v3 file hit the
/// existing higher-version honest-refuse path (ADR-0036).
///
/// v4 (ADR-0086, issue #363) adds skill lifecycle to the timeline + sharpens
/// turn provenance: a new [`RecipeEntry::Skill`] variant (isomorphic to
/// [`RecipeEntry::Source`]) records each Mount / Unmount, and
/// [`TurnProvenance::skills`] changes from `Vec<String>` to
/// `Vec<`[`SkillProvenance`]`>` (each carrying its `content_hash` at assembly
/// time). The legacy active skill set was never a stored snapshot -- it was
/// folded from the timeline's Mount/Unmount sequence; ADR-0119 retired the
/// folds (the write path no longer produces the events, the assembly reads
/// the discovery snapshot). The
/// v3->v4 mapping is lossless for every real recipe: a v3 turn's `skills`
/// array of bare names rewrites to `{name, content_hash: ""}` objects (empty
/// hash = no baseline, never trips the stale-degrade check); older clients
/// reading a v4 file hit the existing higher-version honest-refuse path
/// (ADR-0036).
///
/// v5 (ADR-0103, issue #608) groups the persisted trace by provider round and
/// adds turn timestamps: [`RecipeTurn::trace`] becomes a list of
/// [`RecipeTraceRound`]s (each an optional thinking block + optional
/// connective prose + that round's tool calls), and [`RecipeTurn`] gains
/// optional `asked_at` / `settled_at` (Unix epoch ms). The v4->v5 mapping is
/// lossless for the call trajectory: a v4 turn's flat entry array wraps into
/// one round carrying the same calls (no prose, no thinking -- a v4 file
/// recorded neither); the timestamps are absent for migrated turns (the
/// honest degrade: rendered without a timestamp, never a synthetic one).
/// Older clients reading a v5 file hit the existing higher-version
/// honest-refuse path (ADR-0036).
///
/// v6 (ADR-0110, issue #698) adds the third skill lifecycle state:
/// [`SkillLifecycleEvent`] gains the `Activate` variant and an actor mark
/// (`actor`, present iff `Activate`). The v5->v6 mapping is a no-op for every
/// production recipe -- no v5 file can carry an `Activate` event, and the
/// actor field deserializes as None when absent (`serde(default)`), so a v5
/// shape IS a valid v6 shape. Older clients reading a v6 file hit the
/// existing higher-version honest-refuse path (ADR-0036).
///
/// Still v6 (#847): `RecipeOutcome::Materialized` gains the optional
/// terminal-text `body` with no version bump -- it rides `serde(default)`,
/// so an existing v6 shape (no `body` key) deserializes as `None`. This is
/// the same no-op-widening posture as v6's actor field; turns persisted
/// before #847 keep their terminal text in `assumption` (displayed as-is,
/// not migrated).
///
/// Still v6 (#883): `RecipeOutcome::Cancelled` widens the same no-op way --
/// a newtype over an optional [`CancelledReason`]. A key-less v6 `Cancelled`
/// shape (written before the reason existed) deserializes as `None` via
/// serde's missing-newtype-content path, so every existing file loads
/// unchanged, and a resumed watchdog kill still presents the timeout.
///
/// Still v7 (#1087): [`RecipeTurn`] gains the artifact manifest
/// (`artifacts`, ADR-0124 -- the turn's settle-frozen dual-channel
/// deliverable list) with no version bump: the field rides
/// `serde(default)` + `skip_serializing_if`, so an existing v7 shape (no
/// `artifacts` key) deserializes as the empty manifest -- the same
/// no-op-widening posture as #847's `body` and #883's `Cancelled` reason.
///
/// Still v7 (#1090, recalibrated by ADR-0137 Decision 6 / #1383): the
/// manifest entry drops the stored `primary` flag (the primary is
/// derived as the first entry; a pre-#1090 file's `primary` key is an
/// ignored unknown field) and later dropped `durable` (survival rides
/// the session binding, not a per-entry fact; a between-#1090-and-#1383
/// file's `durable` key is an ignored unknown field, same
/// no-op-widening posture).
/// Files written after #1090 no longer carry `primary`, which a
/// pre-#1090 reader rejects at deserialize -- the unreleased-app posture
/// the v1 `Failed` widening used, so no migration.
///
/// Still v7 (#1473): [`RecipeEntry`] gains the `SharedAttach` variant (a
/// workspace shared-dataset attach riding the history, ADR-0141 D9). A
/// pre-#1473 reader rejects the new variant at deserialize -- the same
/// unreleased-app posture as #1090 above, so no version bump and no
/// migration.
///
/// v7 (ADR-0119, issue #983) retires persistent skill activation for
/// turn-scoped invocation: [`RecipeTurn`] gains `invocations` (the turn's
/// invocation records -- runtime `id` + body + actor + `content_hash`, turn
/// input isomorphic to the question; the field was written as `name` before
/// ADR-0161 Decision 5 and reads through a serde alias -- no version bump),
/// the header gains the explicit
/// `discovery_snapshot` (the creation-time enabled set, immutable within the
/// session), and the new semantics stop WRITING skill lifecycle events (the
/// legacy channels keep writing through the coexistence period; the fold
/// readers stay). The v6->v7 migration passes the events through,
/// materializes the Mount/Unmount fold as the snapshot, and retires the
/// activated set silently (its bodies never entered persisted history).
/// Older clients reading a v7 file hit the higher-version honest-refuse
/// path (ADR-0036).
pub const RECIPE_FORMAT_VERSION: u32 = 7;

/// The recipe file name every new write uses (ADR-0136 D5). One constant for
/// the writer (session creation) and the scanner -- a write-side rename the
/// scan never hears about would silently drop new sessions from the list.
pub const RECIPE_FILE_NAME: &str = "recipe.json";
/// The pre-0136 recipe file name, accepted by the scan forever (no in-place
/// migration, ADR-0136 D5).
pub const LEGACY_RECIPE_FILE_NAME: &str = "session.duck";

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

/// One productive turn in the replayable chain (ADR-0034): the `result_N`
/// reference name (stable identity), the user-facing display label (so a
/// rename survives resume, ADR-0037), the verbatim SQL (re-executed on resume
/// to re-materialize `result_N`, ADR-0009). The viz spec is deliberately
/// absent -- viz is not persisted (ADR-0036), so a reopened chart renders as a
/// table until the user re-requests one (ADR-0033).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductiveTurn {
    pub reference_name: String,
    pub display_name: String,
    pub sql: String,
}

/// The recipe's conversation timeline (ADR-0028/0039/0040/0086): every turn,
/// every source lifecycle event, and every skill lifecycle event -- always
/// visible, in order. A trimmed mirror of [`crate::model::ThreadEntry`]: a
/// Turn entry drops materialized descriptor fields resume re-derives; a Source
/// entry passes through verbatim (ADR-0040 first-class timeline slot, never
/// enters the LLM window); a Skill entry passes through verbatim too
/// (ADR-0086, isomorphic to Source -- kept so pre-v7 files open; ADR-0119
/// retired the event's writer and its fold).
/// Adjacently-tagged so a future reader narrows on `entry` uniformly, mirroring
/// the IPC `ThreadEntry` shape.
// The turn variant dwarfs the lifecycle events (the ADR-0129 usage
// aggregate widened it past clippy's threshold); the recipe is a
// load/parse-time structure, not a hot loop, so the size rides -- the
// same posture ThreadEntry takes.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "entry", content = "data")]
pub enum RecipeEntry {
    Turn(RecipeTurn),
    Source(SourceLifecycleEvent),
    /// A skill lifecycle event (ADR-0086, issue #363; ADR-0110, issue
    /// #698). Isomorphic to [`Self::Source`]: first-class timeline slot,
    /// never a turn (never enters the LLM window, never advances
    /// `result_N`). v7 files carry none (ADR-0119 Decision 2 -- invocation
    /// records ride the turn); the variant stays so a migrated pre-v7 file
    /// opens -- the legacy events persist in the timeline data verbatim,
    /// and the frontend renders no row for them (ADR-0119 Decision 2: the
    /// timeline's visual species are turns and source events only).
    Skill(SkillLifecycleEvent),
    /// A workspace shared-dataset attach (ADR-0141 D9): the 挂名 / entry
    /// name / fingerprint triple resume restores the attaches from, BEFORE
    /// replay.
    /// Isomorphic to [`Self::Skill`]'s persistence posture -- a first-class
    /// history slot, never a turn, no rendered thread row.
    SharedAttach(crate::model::SharedAttachEvent),
}

/// One entry in a turn's persisted execution trace (ADR-0078). The trace is a
/// persisted, collapsible substructure of the turn; the far window carries only
/// a summary (call count + failure summary), never the full trace verbatim. This
/// is the recipe form of the agent loop's in-memory trace entry minus the
/// ephemeral `tool_use_id` (a per-provider-call id that does not survive the
/// turn, let alone a save/resume).
///
/// A live agent-loop turn persists the loop's recorded multi-call trace
/// (issue #319): every call the turn made, in call order, each mapped from
/// the in-memory entry. v1-era turns predate the agent loop and carry no
/// recorded trajectory; the v1->v2 migration synthesizes a single-call trace
/// for each Materialized turn (one `materialize` entry from the verbatim SQL,
/// see [`synthetic_materialize_trace`]), so a reopened v1 session shows the
/// same one-step trajectory the single-SQL contract produced live.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeTraceEntry {
    /// Tool name -- a built-in (`explore` / `materialize` / `describe` /
    /// `sample`) or an external MCP server's tool name.
    pub name: String,
    /// Operation badge (ADR-0083 read/write/execute/network) -- presentation
    /// only. Reuses the approval-gateway classification so a reopened turn
    /// renders the same badge the live approval card did.
    pub operation_kind: OperationKind,
    /// Short argument summary (the SQL or reference_name), NOT the full args.
    pub summary: String,
    /// The FULL text behind a cut summary (issue #1636): the model's original
    /// argument (the SQL verbatim from `call.input`, not the executed
    /// transform), carried ONLY when the summary cap actually cut it -- the
    /// audit face that survives the session. Bounded at the summary-detail
    /// cap (same 4KB scale as the failure-detail budget) with the shared
    /// truncation marker. Absent when the summary was not cut (short
    /// arguments duplicate nothing), on the fallback arm, and on pre-#1636
    /// sessions (serde degrade, zero migration) -- the render falls back to
    /// `summary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_detail: Option<String>,
    /// Whether the call succeeded. A tool-level error routes back to the agent
    /// (ADR-0077); the trace records the failure for audit + cross-turn
    /// debugging.
    pub success: bool,
    /// Bounded excerpt of a FAILED call's result (the error / denial message)
    /// -- the cross-turn failure retrospection anchor (ADR-0078): the trace
    /// exists so a reopened session can answer "which call failed, and why".
    /// Both construction sites guard the inverse invariant (issue #316): a
    /// failed entry never persists an empty excerpt (`debug_assert!` in the
    /// migration's synthetic trace helper + the live trace mapping).
    /// Empty for a successful call (the capped delegation report's
    /// truncation notice excepted, issue #1047 -- a status fact, kept): its
    /// dispatch content is a data-bearing
    /// descriptor / shape JSON the recipe.json should not carry (ADR-0036 contents
    /// boundary -- though the excerpt is already bounded at capture, the
    /// success payload is rebuilt on resume anyway), so persisting it would
    /// add noise without value.
    pub result_excerpt: String,
    /// The model-visible error text of a FAILED call (issue #1610), bounded
    /// at the failure-detail cap (same 4KB scale as the approval surface's
    /// param-value budget): the durable audit record that upgrades the
    /// ADR-0078 failure anchor from its bounded head to the full text the
    /// model self-corrected from. Absent on every success entry and on every
    /// arm that produced no real text; absent on pre-#1610 sessions (serde
    /// degrade, zero migration) -- the resumed render falls back to
    /// `result_excerpt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_detail: Option<String>,
    /// The landed line counts of a successful built-in write/edit (issue
    /// #1621): added = the lines the call wrote (`write`: the whole
    /// `content`; `edit`: `new_string`), removed = the displaced
    /// `old_string` lines (`None` on a `write` -- an overwrite's `+N`
    /// names the lines landed, not a diff). Absent on every failed /
    /// denied entry, every non-write call, and pre-#1621 sessions (serde
    /// degrade, zero migration) -- the resumed row renders no badge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_added: Option<u64>,
    /// The removed-line half of the landed counts -- see
    /// [`Self::lines_added`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_removed: Option<u64>,
    /// The edit's replacement count (issue #1621): how many sites
    /// `old_string` replaced (a count beyond 1 implies `replace_all`).
    /// Absent on a `write` and every non-write arm; the expanded-block
    /// line renders from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacements: Option<u64>,
    /// The delegation entry's nested sub-trace (ADR-0117 Decision 6, issue
    /// #934): the sub-agent's rounds persisted under the SAME slim projection
    /// the main rounds take (a successful sub-call's excerpt empties, a
    /// failed one keeps its bounded message) -- no full-tool-result channel
    /// opens for the sub-trace (the recipe.json stays a bounded-text recipe).
    /// Absent for every ordinary call and for pre-#934 sessions (serde
    /// default). The nesting is physically depth 1 (the sub-face excludes
    /// every delegation tool), so a nested entry never itself carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_rounds: Option<Vec<RecipeTraceRound>>,
}

/// One round of a turn's persisted execution trace (ADR-0078, grouped per
/// provider round-trip by ADR-0103, issue #608): the round's optional
/// thinking block + optional connective prose + its tool-call batch. The
/// persisted counterpart of the model's `TraceRound` -- field-for-field the
/// same shape (there is no lossy projection between them; the per-call
/// reduction already happened in `RecipeTraceEntry::from_live_trace`). A
/// v4-era migrated turn's flat trace wraps into one round carrying only its
/// calls; the optional members deserialize as absent for it (honest degrade).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeTraceRound {
    /// The round's thinking block (duration + raw reasoning text,
    /// ADR-0103). Absent when the runtime offered no thinking data source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingTrace>,
    /// The round's connective prose: text the model emitted alongside its
    /// tool-call batch. Absent when the reply carried tool calls and no text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The round's tool calls, dispatch order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<RecipeTraceEntry>,
}

impl RecipeTraceRound {
    /// Map a live in-memory [`LoopRound`] to its persisted recipe form
    /// (ADR-0103, issue #608): the thinking block + connective prose carry
    /// verbatim (no lossy projection -- neither has a `tool_use_id` to drop
    /// or a success payload to empty), and each call maps through
    /// [`RecipeTraceEntry::from_live_trace`]. Named (not `From`) to match
    /// `from_live_trace`'s explicit-lossy-projection convention. Takes the
    /// round by value: the audit is the rounds' last consumer, so the
    /// unbounded thinking/prose texts move instead of cloning (issue #617).
    pub(crate) fn from_live_round(round: LoopRound) -> Self {
        Self {
            thinking: round.thinking,
            text: round.text,
            calls: round
                .calls
                .into_iter()
                .map(|entry| RecipeTraceEntry::from_live_trace(&entry))
                .collect(),
        }
    }
}

impl RecipeTraceEntry {
    /// Map a live in-memory [`TraceEntry`] to its persisted recipe form
    /// (ADR-0078, issue #319): the reduced projection (drop the in-memory
    /// `tool_use_id`, empty a success call's excerpt -- the cap-stamped
    /// delegation entry excepted, issue #1047 -- and keep a failure's message)
    /// is the persisted shape verbatim -- the surviving strings stay bounded at
    /// capture time (`summarize_field` / `TRACE_EXCERPT_MAX`), so no
    /// re-truncation. Named (not `From`) to make the lossy + conditional
    /// projection explicit at the call site (issue #325).
    pub(crate) fn from_live_trace(entry: &TraceEntry) -> Self {
        let v = reduced_trace(entry);
        Self {
            name: v.name,
            operation_kind: v.operation_kind,
            summary: v.summary,
            summary_detail: v.summary_detail,
            success: v.success,
            result_excerpt: v.result_excerpt,
            failure_detail: v.failure_detail,
            lines_added: v.lines_added,
            lines_removed: v.lines_removed,
            replacements: v.replacements,
            // The nested sub-trace persists under the same slim projection
            // the main rounds take (ADR-0117 Decision 6): each sub-round maps
            // through `RecipeTraceRound::from_live_round`, so a successful
            // sub-call's excerpt empties and a failed one keeps its bounded
            // message. `from_live_round` takes the round by value (it is the
            // rounds' last consumer), so the borrowed sub-rounds clone once
            // here -- the persisted form never re-visits them.
            sub_rounds: entry.sub_trace.as_ref().map(|rounds| {
                rounds
                    .iter()
                    .map(|round| RecipeTraceRound::from_live_round(round.clone()))
                    .collect()
            }),
        }
    }
}

/// The turn's wall-clock pair (ADR-0103, issue #608). A named struct
/// instead of two trailing `Option<u64>` params on [`RecipeTurn::with_audit`],
/// so the pair travels as one unit and a construction site fills it by
/// field name (issue #617; the `PosturePair` precedent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TurnTimestamps {
    /// The ask stamp: when the turn's question was accepted.
    pub asked_at: Option<u64>,
    /// The settle stamp: when the outcome was recorded, clamped onto the
    /// ask so the pair stays monotonic.
    pub settled_at: Option<u64>,
}

/// Which runtime drove a turn (ADR-0078/0081). Recorded on each turn's
/// [`TurnProvenance`] so the thread can surface "this answer came from the
/// built-in loop / an external CLI agent" -- the audit anchor for how a result
/// was produced.
///
/// The legacy single-SQL `TurnRunner` predates runtime tracking and writes
/// `None` (see [`TurnProvenance`]); only the agent-loop runtimes get a typed
/// value here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeKind {
    /// The app's own Rust-native agent loop (ADR-0081), driven by the active
    /// BYOK profile. Key never leaves the process.
    BuiltIn,
    /// A third-party CLI agent process the app launched (ADR-0081), using its
    /// own auth -- the app's BYOK key is never injected.
    External,
}

/// Which runtime the session's last effective segment header names
/// (ADR-0102 Decision 1): the recipe-header fact resume restores the runtime
/// choice from (segment continuation -- the execution-plane selections
/// survive a resume, unlike the approval / MCP posture). Adjacently tagged
/// with the same `kind` / `data` shape as the IPC `SessionRuntimeChoice`, so
/// the persisted fact and the wire fact are the same disjunction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
#[serde(rename_all = "snake_case")]
pub enum LastRuntime {
    /// The app's own Rust-native agent loop (ADR-0081).
    BuiltIn,
    /// The named external CLI adapter (its stable `AdapterId` string).
    External(String),
}

/// Provenance of a turn's execution context (ADR-0078): which runtime produced
/// it and which skills were invoked on the turn (ADR-0119). The persisted
/// audit anchor for "how was this answer produced".
///
/// A live turn driven by the built-in agent loop records
/// [`RuntimeKind::BuiltIn`] (issue #319); skills stay empty until skill
/// tracking lands (the skill surface itself is defined by ADR-0079).
/// v1-era migrated turns carry no runtime or skill provenance and round-trip
/// the default (omitted from the recipe.json).
/// `#[serde(default)]` keeps older v2 recipes (and the migration output)
/// deserializing cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TurnProvenance {
    /// The runtime that drove this turn (ADR-0081), or `None` for turns created
    /// before runtime tracking (v1 migrated, or live turns predating #319).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeKind>,
    /// Which external CLI adapter drove this turn (ADR-0101): the stable
    /// `AdapterId` string, carried ONLY on `RuntimeKind::External` turns (a
    /// BuiltIn turn never sets it). `None` on External turns persisted before
    /// the field existed (`#[serde(default)]`, no migration -- the thread
    /// renders the honest "External (unrecorded)" degradation for them).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<String>,
    /// The adapter's display name snapshotted at the turn's stamp time
    /// (issue #1351): the tombstone the attribution line falls back to when
    /// the adapter row no longer resolves (deleted or disabled). `None` on
    /// External turns persisted before the field existed (`#[serde(default)]`,
    /// no migration -- the live registry then resolves the current name, or
    /// the raw id renders, the honest floor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_display_name: Option<String>,
    /// The skills INVOKED on this turn (ADR-0119, issue #983): one row per
    /// name in first-invocation order, each carrying the `content_hash`
    /// pinned at the name's last invocation of the turn so the frontend can
    /// drift-compare against the registry's current hash and surface a
    /// "modified" badge when a skill changed after this turn. Empty when no
    /// skill was invoked (default-omitted while empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillProvenance>,
}

impl TurnProvenance {
    /// Whether this provenance carries no information (no runtime, no skills).
    /// Used by `skip_serializing_if` so a v2 recipe omits the field for turns
    /// with no recorded provenance, keeping the `recipe.json` file lean.
    fn is_empty(&self) -> bool {
        self.runtime.is_none() && self.skills.is_empty()
    }
}

/// Maximum length of a trace entry's argument summary (ADR-0078). The single
/// source for the trace-summary truncation cap: both the migration's synthetic
/// single-call trace ([`synthetic_materialize_trace`]) and the agent loop's
/// live call summary (`summarize_field`) reuse it, so a reopened v1 turn and a
/// fresh live turn persist the same truncation shape. The bound is 512,
/// aligned with `approval::SUMMARY_MAX_CHARS` (issue #826): the rail row's
/// fold recovers a meaningful head of a long SQL/args digest while the
/// persisted trace stays bounded.
const TRACE_SUMMARY_MAX: usize = 512;

/// Maximum length of a cut summary's persisted full text (issue #1636): the
/// summary-detail budget, sharing the 4KB scale of the failure-detail cap
/// (`TRACE_FAILURE_DETAIL_MAX`) -- two constants, one scale: kinship, not a
/// contract (either budget may drift if its face ever needs its own). An
/// argument longer than this still cuts -- honestly marked, same as the
/// summary head.
const TRACE_SUMMARY_DETAIL_MAX: usize = 4 * 1024;

/// Synthesize the single-call execution trace for a Materialized turn's SQL
/// (ADR-0078). v1-era turns ran exactly one productive SQL under the single-SQL
/// contract, so their trajectory is one `materialize` call -- the v1->v2
/// migration uses this helper so a reopened v1 session shows the same one-step
/// trajectory it produced live. Live agent-loop turns persist the loop's
/// recorded multi-call trace instead (issue #319), so this helper's sole
/// remaining caller is the migration path. The summary is the verbatim SQL
/// truncated to [`TRACE_SUMMARY_MAX`]; a cut summary carries the full text in
/// [`RecipeTraceEntry::summary_detail`] (issue #1636), same predicate as the
/// live classification.
pub(crate) fn synthetic_materialize_trace(sql: &str) -> Vec<RecipeTraceEntry> {
    let entry = RecipeTraceEntry {
        name: crate::analysis_tools::definitions::TOOL_MATERIALIZE.to_string(),
        operation_kind: OperationKind::Write,
        summary: truncate_trace_summary(sql),
        summary_detail: summary_detail_for(sql),
        success: true,
        result_excerpt: String::new(),
        failure_detail: None,
        lines_added: None,
        lines_removed: None,
        replacements: None,
        sub_rounds: None,
    };
    // Failure-message guard (issue #316): shared with the live trace mapping
    // (`RecipeTraceEntry::from_live_trace`) -- a failed entry must carry
    // its result message (ADR-0078 failure anchor). Trivially satisfied here
    // (the synthesized entry is always a success); kept so both construction
    // sites pin the same invariant.
    debug_assert!(
        entry.success || !entry.result_excerpt.is_empty(),
        "a failed trace entry persists its result message (ADR-0078 failure anchor)"
    );
    vec![entry]
}

/// Truncate a trace-entry summary string to [`TRACE_SUMMARY_MAX`] chars,
/// appending an ellipsis when cut. Shared by [`synthetic_materialize_trace`]
/// and the agent loop's live `materialize` summary (`summarize_field`) so a
/// persisted trace never bloats the `recipe.json` file while staying recognizable.
pub(crate) fn truncate_trace_summary(s: &str) -> String {
    crate::util::truncate_chars_with_ellipsis(s, TRACE_SUMMARY_MAX)
}

/// The full text behind a cut summary (issue #1636): `Some` only when the
/// argument actually exceeded [`TRACE_SUMMARY_MAX`] (the cut predicate
/// mirrors the approval surface's on-cut param-value rule), bounded at
/// [`TRACE_SUMMARY_DETAIL_MAX`] with the shared truncation marker -- an
/// uncut argument duplicates nothing, so the detail stays honestly absent.
/// Shared by [`synthetic_materialize_trace`] and the live classification's
/// `summarize_field` so both construction sites land the same predicate.
pub(crate) fn summary_detail_for(s: &str) -> Option<String> {
    if s.chars().count() > TRACE_SUMMARY_MAX {
        Some(crate::util::truncate_chars_with_ellipsis(
            s,
            TRACE_SUMMARY_DETAIL_MAX,
        ))
    } else {
        None
    }
}

/// One turn in the recipe timeline (ADR-0028): the verbatim question paired
/// with a trimmed outcome. Every turn is recorded regardless of outcome --
/// "no result" is itself a typed outcome, never a silent gap (ADR-0028
/// always-visible).
///
/// v2 (ADR-0078/0082) adds two persisted substructures: the execution
/// [`trace`](Self::trace) (collapsible; the far window carries only its summary)
/// and the [`provenance`](Self::provenance) (runtime + active skills). Both
/// default empty for v1-era turns; see their own docs for the v1->v2 mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeTurn {
    pub question: String,
    pub outcome: RecipeOutcome,
    /// The persisted execution trace (ADR-0078): every tool call the turn made
    /// (explore / materialize / external), each with its operation badge,
    /// argument summary, success flag, and a bounded result excerpt. Collapsible
    /// in the thread rail; never enters the far window verbatim. A live
    /// agent-loop turn carries the loop's recorded round-grouped trace
    /// (issue #608, ADR-0103): one round per provider round-trip; a v1-era
    /// migrated turn carries the migration's synthetic single-call trace
    /// (wrapped into one round by the v4->v5 step, see
    /// [`synthetic_materialize_trace`]); empty for no-tool turns (a textual
    /// answer with no exploration).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trace: Vec<RecipeTraceRound>,
    /// The turn's runtime + skill provenance (ADR-0078). A live built-in loop
    /// turn records [`RuntimeKind::BuiltIn`] (issue #319); default (no runtime,
    /// no skills) for v1-era migrated turns.
    #[serde(default, skip_serializing_if = "TurnProvenance::is_empty")]
    pub provenance: TurnProvenance,
    /// When the user submitted the question (Unix epoch ms, ADR-0103).
    /// Absent for turns recorded before v5 -- resumed without a timestamp
    /// rather than a synthetic one (honest degrade).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_at: Option<u64>,
    /// When the turn settled (Unix epoch ms, ADR-0103). Same honest-degrade
    /// rule as [`Self::asked_at`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<u64>,
    /// The turn's skill invocation records (ADR-0119, issue #983): each
    /// skill invoked this turn -- by the user (submit-time materialization)
    /// or by the agent (the `invoke_skill` meta-tool) -- with the body
    /// pinned at invocation time. Turn input, isomorphic to the question:
    /// the window replays the bodies ahead of the question and a summary
    /// (far-window) turn wears them away with the same expiry semantics.
    /// Empty for turns that invoked no skill and for pre-v7 turns
    /// (serde default).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invocations: Vec<crate::model::SkillInvocation>,
    /// The turn's token usage (ADR-0129, issue #1270): the five-field
    /// normalized aggregate (+ the built-in sub-agent subtotals). Absent for
    /// turns recorded before the field and for fail-closed turns (serde
    /// default -- strictly additive, no format_version bump, the same
    /// precedent as `invocations`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::model::TurnUsage>,
    /// The turn's context-occupancy reading (ADR-0130): the last
    /// round-trip's context size (+ the window when the ACP channel
    /// reported one). Absent for turns recorded before the field and for
    /// turns with no occupancy evidence (serde default -- strictly
    /// additive, no format_version bump, the same precedent as `usage`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupancy: Option<crate::model::OccupancySnapshot>,
    /// The turn's delivered-artifact manifest (ADR-0124, issue #1087):
    /// absolute paths + file names, merged from the
    /// dual channels at settle and frozen here. Empty for turns that
    /// delivered nothing; absent-on-disk for turns recorded before the
    /// field (serde default -- strictly additive, no format_version bump,
    /// the same precedent as `last_runtime`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<crate::model::TurnArtifact>,
}

impl RecipeTurn {
    /// Construct a turn with an empty trace and default provenance -- the shape
    /// a no-tool turn persists with and the shape the v1->v2 migration emits
    /// (v1 turns carry no recorded trajectory or runtime). The live path
    /// (`Session::build_recipe`) routes through [`Self::with_audit`] instead,
    /// pairing each turn with its recorded audit (the loop's real trace +
    /// runtime provenance, ADR-0078).
    pub fn without_audit(question: impl Into<String>, outcome: RecipeOutcome) -> Self {
        Self {
            question: question.into(),
            outcome,
            trace: Vec::new(),
            provenance: TurnProvenance::default(),
            asked_at: None,
            settled_at: None,
            invocations: Vec::new(),
            usage: None,
            occupancy: None,
            artifacts: Vec::new(),
        }
    }

    /// Construct a turn paired with its recorded execution audit (ADR-0078,
    /// issue #316) -- the live path's shape. `Session::build_recipe` routes
    /// every persisted turn through here, pairing each turn with the trace
    /// and runtime/skill provenance recorded as it ran (the loop's real
    /// multi-call trajectory for a live turn; the recipe's values harvested
    /// on resume). [`Self::without_audit`] stays the empty-trace / default-provenance
    /// shape (a no-tool turn, or a v1-era migrated turn).
    pub fn with_audit(
        question: impl Into<String>,
        outcome: RecipeOutcome,
        trace: Vec<RecipeTraceRound>,
        provenance: TurnProvenance,
        timestamps: TurnTimestamps,
    ) -> Self {
        Self {
            question: question.into(),
            outcome,
            trace,
            provenance,
            asked_at: timestamps.asked_at,
            settled_at: timestamps.settled_at,
            invocations: Vec::new(),
            usage: None,
            occupancy: None,
            artifacts: Vec::new(),
        }
    }
}

/// One persisted promotion within a result turn (ADR-0084): the trimmed form of
/// a live [`crate::model::Promotion`]. The recipe carries only the stable
/// identity (reference name), the display label, the verbatim SQL, and the
/// per-promotion stale anchor -- everything else (columns / sample / row-count)
/// is rebuilt by eager replay (ADR-0034). Replayed on resume to re-materialize
/// its `result_N` (reusing the same number, ADR-0022) UNLESS its own `stale` is
/// set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipePromotion {
    pub reference_name: String,
    pub display_name: String,
    pub sql: String,
    /// ADR-0041 stale marker (issue #52), per promotion. `None` = live,
    /// replayed on resume. `Some(anchor)` = the result_N was cascade-
    /// invalidated by a source replace/remove -- a dead result: kept in the
    /// timeline for display and the LLM window (ADR-0041 point 2 -- the
    /// verbatim SQL stays visible so the user / model can reference the prior
    /// logic), but excluded from [`Recipe::productive_chain`] so resume never
    /// re-executes it. The anchor carries the invalidating source event's
    /// identity + reason (ADR-0040 traceability), so the stale badge renders
    /// the same way after resume as it did live. `#[serde(default)]` so a
    /// pre-#52 recipe (whose stale turns were dropped at write time under the
    /// old contract) deserializes as live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<StaleAnchor>,
}

/// A trimmed turn outcome (ADR-0028 four-way classification). The live
/// [`crate::model::TurnOutcome::Materialized`] carries the full dataset
/// descriptors (columns / sample / row-count / fingerprint) plus the viz spec;
/// the recipe form carries, per promotion, only the stable identity (reference
/// name), the display label, and the verbatim SQL -- everything else is rebuilt
/// by eager replay (ADR-0034) or dropped because not persisted (ADR-0036 viz /
/// execution metadata).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum RecipeOutcome {
    /// Outcome A -- a result turn (ADR-0077 "one or more promotions";
    /// representation ADR-0084). Carries the full promotion chain in promotion
    /// order; [`Recipe::productive_chain`] flattens every turn's chain into the
    /// flat replay list. The chain tail is the turn's primary result -- the
    /// answer the question produced (derived, never stored).
    Materialized {
        /// The turn's promotions in promotion order (ADR-0022 monotonic
        /// numbering: result_1, result_2, ...). Non-empty for a result turn.
        promotions: Vec<RecipePromotion>,
        /// #847: the agent loop's terminal text -- the turn's prose answer,
        /// restored verbatim into the rebuilt timeline's `body`. Absent on
        /// turns persisted before #847.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assumption: Option<String>,
    },
    /// Outcome B -- a textual turn (ADR-0017 refuse / ADR-0018 clarify).
    /// Statically rendered on resume; the disambiguation choice is already
    /// in the body, so the user is never re-asked (ADR-0034).
    Textual {
        text_kind: TextKind,
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assumption: Option<String>,
    },
    /// Outcome C -- a failed turn (ADR-0028). Statically rendered via the typed
    /// [`TurnFailure`] kind (issue #125); the turn is NOT re-executed. The kind
    /// round-trips so a resumed failure renders with the same locale message it
    /// had live, not a flattened backend string.
    Failed(TurnFailure),
    /// Outcome D -- a cancelled turn (ADR-0021/0028). Statically rendered.
    /// The cancel reason (#883) round-trips so a resumed watchdog kill still
    /// presents the timeout; `None` -- and the key-less pre-#883 `Cancelled`
    /// form, which serde's missing-newtype-content path deserializes as
    /// `None` -- is a manual cancel.
    Cancelled(Option<CancelledReason>),
}

/// The recipe (ADR-0034): the current working set as a portable text
/// document. Organized by current state, not as a historical ledger -- a
/// removed source is absent from `sources`, and a stale (cascade-invalidated)
/// result_N's turn stays in `history` marked stale (ADR-0041 point 2: kept
/// for display + the LLM window, never replayed) rather than being silently
/// dropped. Every no-result turn and every source lifecycle event is always
/// visible (ADR-0040).
///
/// **Construction invariant:** a `Recipe` is built
/// only through [`Recipe::build`] on the write path ([`Session::build_recipe`])
/// or deserialized via [`crate::persistence::io::read_recipe`] (which routes on
/// `format_version` and deduplicates source names). `format_version` is the
/// one PRIVATE field: it is always [`RECIPE_FORMAT_VERSION`] (pinned by
/// `build`, never caller-settable), so a struct-literal construction from
/// outside this module is impossible (Rust requires every field reachable for
/// a literal) -- external code MUST go through `build` (validated) or serde
/// (reader-checked). The other fields stay `pub` for read access (mirroring
/// `SourceRef` / `RecipeEntry`, whose fields are `pub`); the strong guarantee
/// -- "no illegal state reaches disk" -- is carried by the private
/// `format_version` + `build`'s validation, not by field-level encapsulation.
/// Serde still (de)serializes `format_version` because the derive lives in
/// this module -- the field rides the `recipe.json` file for version routing
/// (ADR-0036), even though the Rust value is the constant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    /// Format version (ADR-0036). v1 today; opening refuses a higher version
    /// honestly so a newer-made file is never silently mis-parsed. Private --
    /// always [`RECIPE_FORMAT_VERSION`], pinned by [`Recipe::build`].
    format_version: u32,
    pub session_name: String,
    /// The currently-loaded source Datasets (ADR-0034 current source set):
    /// each is re-read on resume and its fingerprint verified (ADR-0035/0042;
    /// a pre-v2 bare hash resumes through the algorithm-upgrade allow). A
    /// removed source is absent; a replaced one keeps the name with the new
    /// fingerprint.
    pub sources: Vec<SourceRef>,
    /// The full conversation timeline (ADR-0028/0039/0040): every turn +
    /// every source lifecycle event, always visible, pure-append. The
    /// productive replay chain is derived from this at resume time
    /// ([`Self::productive_chain`]).
    pub history: Vec<RecipeEntry>,
    /// The session-level external-runtime model choice (ADR-0095 Decision 6).
    /// NOT a replay input -- the model shapes HOW a turn is answered, not the
    /// deterministic data chain, so it lives in the header beside the other
    /// session-level assembly facts, never in a turn entry. Optional: an old
    /// recipe without the field deserializes as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The session-level external-runtime thought-level choice (ADR-0095
    /// Decision 6). Same header-level + optional semantics as `model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_level: Option<String>,
    /// The last ACP turn's discovered model / thought-level catalog
    /// (ADR-0095 Decision 6): a small snapshot so a resumed session renders
    /// the selector immediately instead of waiting for the next turn's
    /// handshake re-discovery. Optional for old-recipe compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_discovered: Option<crate::contracts::loop_contract::DiscoveredRuntime>,
    /// The runtime the session's last effective segment header names
    /// (ADR-0102 Decision 1): stamped at the segment's two effective points
    /// -- turn end, from the turn's attribution snapshot, and a posture
    /// set's persist-now write -- layered onto the header in the same batch as the
    /// posture pair and `cached_discovered`, so a resume restores the
    /// session's own runtime instead of falling back to the machine-level
    /// default. NOT a replay input. Optional: a recipe persisted before the
    /// field deserializes as `None` (resume then applies the pre-ADR-0102
    /// default-runtime resolution). No format_version bump -- strictly
    /// additive with a serde default, the same precedent as `adapter_id` on
    /// the fields above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_runtime: Option<LastRuntime>,
    /// The endpoint identity the posture pair was selected under
    /// (ADR-0154): the scope half of the session's posture, so a resume
    /// restores it and the built-in turn's scope gate reads the restored
    /// value. `None` for an external runtime's pair and for recipes
    /// persisted before the field (such a pair carries no provenance).
    /// NOT a replay input. No format_version bump -- strictly additive with
    /// a serde default, the `last_runtime` precedent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posture_endpoint: Option<String>,
    /// The session's discovery snapshot (ADR-0119 Decision 3, issue #983):
    /// the enabled set at session creation, immutable within the session.
    /// The metadata index lists it wholesale every turn; skills enabled
    /// after creation are reachable through the user invocation channel but
    /// carry no index row (a new session sees them). Empty for a pre-v7
    /// recipe migrated with an empty mount fold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovery_snapshot: Vec<String>,
    /// The session's bound workspace directory (ADR-0137, issue #1381):
    /// the canonical path agent-authored processes work in -- the external
    /// runtime's `session/new` cwd and the built-in CLI tools' spawn cwd.
    /// Fixed at creation (user-selected) or at the first disk-need moment
    /// (the lazily-minted default workspace), immutable afterwards. `None`
    /// for a session that never reached a disk-need moment (pure chat /
    /// read-only queries) and for recipes persisted before the field; a
    /// resume restores it verbatim. NOT a replay input. No format_version
    /// bump -- strictly additive with a serde default, the `last_runtime`
    /// precedent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
}

/// Why [`Recipe::build`] rejected a proposed recipe.
/// Each variant names the offending field so the caller (today only
/// [`crate::session::Session::build_recipe`], the single write point) surfaces
/// a precise invariant violation rather than a generic "invalid recipe" --
/// the violations are unreachable on the live write path (the working set's
/// own invariants already guarantee these), so reaching a variant signals a
/// logic bug or a hand-edited recipe fed back through the constructor.
#[derive(Debug)]
pub enum RecipeError {
    /// Two `Materialized` turns in `history` share a `reference_name`.
    /// `result_N` numbering is never-reused (ADR-0022), so a duplicate is
    /// always corrupt and must not silently reach the replay chain (one turn
    /// would shadow the other on resume).
    DuplicateResultReference { reference_name: String },
    /// A source-lifecycle event in `history` carries an empty `reference_name`
    /// -- minimal reference-name validation. Full lifecycle consistency
    /// (Added-before-Deleted ordering, etc.) is enforced by the live write
    /// path and deferred here; an empty name is the unambiguous corruption
    /// signal. Carries the offending event's history `index` and `kind` so a
    /// hand-edited recipe's corruption can be pinpointed without re-scanning
    /// the timeline.
    EmptySourceEventReference {
        index: usize,
        kind: SourceLifecycleKind,
    },
    /// A skill-lifecycle event in `history` carries an empty `name` (ADR-0086,
    /// issue #363). Mirrors [`Self::EmptySourceEventReference`]: an empty
    /// skill name is unambiguous corruption (the spec requires a non-empty
    /// kebab-case name equal to the directory), full Mount/Unmount ordering
    /// consistency stays the write path's job. Carries the offending event's
    /// history `index` and `kind` so a hand-edited recipe's corruption can be
    /// pinpointed.
    EmptySkillEventName {
        index: usize,
        kind: SkillLifecycleKind,
    },
}

impl std::fmt::Display for RecipeError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::DuplicateResultReference { reference_name } => write!(
                f,
                "history 中存在重复的 Materialized 引用名「{reference_name}」（result_N 不可复用）"
            ),
            Self::EmptySourceEventReference { index, kind } => write!(
                f,
                "history 第 {index} 个条目是引用名为空的源生命周期事件（{kind:?}）"
            ),
            Self::EmptySkillEventName { index, kind } => write!(
                f,
                "history 第 {index} 个条目是名字为空的技能生命周期事件（{kind:?}）"
            ),
        }
    }
}
impl std::error::Error for RecipeError {}

impl Recipe {
    /// Construct a recipe with the cross-field invariants validated. This is
    /// the SINGLE write point -- [`Session::build_recipe`]
    /// calls it, and no other production path constructs a `Recipe` (the open
    /// path goes through serde deserialize, which `read_recipe`'s version routing
    /// and duplicate-source check guards). The constructor is the Rust-side
    /// mirror of the parse-time checks in `read_recipe`: it makes the illegal
    /// states unrepresentable from the write side too, so a future internal
    /// caller cannot persist a recipe the reader would reject.
    ///
    /// `format_version` is NOT a parameter -- it is always pinned to
    /// [`RECIPE_FORMAT_VERSION`] (ADR-0036); the caller has no business
    /// choosing it, and pinning it here removes the last field a struct
    /// literal could otherwise mis-set.
    ///
    /// Validated:
    /// - Every `Materialized` turn's `reference_name` is unique in `history`
    ///   (ADR-0022 result_N never-reused).
    /// - Every source-lifecycle event in `history` carries a non-empty
    ///   `reference_name` (minimal reference-name check; full lifecycle ordering is
    ///   the write path's responsibility).
    /// - Every skill-lifecycle event in `history` carries a non-empty `name`
    ///   (ADR-0086; full Mount/Unmount ordering is the write path's job).
    pub fn build(
        session_name: String,
        sources: Vec<SourceRef>,
        history: Vec<RecipeEntry>,
    ) -> Result<Recipe, RecipeError> {
        let mut seen_results: HashSet<String> = HashSet::new();
        for (index, entry) in history.iter().enumerate() {
            match entry {
                RecipeEntry::Turn(turn) => {
                    if let RecipeOutcome::Materialized { promotions, .. } = &turn.outcome {
                        for promotion in promotions {
                            if !seen_results.insert(promotion.reference_name.clone()) {
                                return Err(RecipeError::DuplicateResultReference {
                                    reference_name: promotion.reference_name.clone(),
                                });
                            }
                        }
                    }
                }
                RecipeEntry::Source(ev) => {
                    if ev.reference_name.is_empty() {
                        return Err(RecipeError::EmptySourceEventReference {
                            index,
                            kind: ev.kind,
                        });
                    }
                }
                RecipeEntry::Skill(ev) => {
                    if ev.name.is_empty() {
                        return Err(RecipeError::EmptySkillEventName {
                            index,
                            kind: ev.kind,
                        });
                    }
                }
                // ADR-0141 D9: a shared attach carries its own integrity (a
                // non-empty triple) but nothing build-gated depends on it --
                // accept as-is, preserving the resume-restore input verbatim.
                RecipeEntry::SharedAttach(_) => {}
            }
        }
        Ok(Recipe {
            format_version: RECIPE_FORMAT_VERSION,
            discovery_snapshot: Vec::new(),
            session_name,
            sources,
            history,
            // ADR-0095/0102 header facts: Recipe::build constructs the replay
            // projection; the caller (RecipePersister::build_recipe) layers
            // the session-level facts on top via
            // [`Recipe::with_session_runtime_facts`].
            model: None,
            thought_level: None,
            cached_discovered: None,
            last_runtime: None,
            posture_endpoint: None,
            workspace: None,
        })
    }

    /// Layer the session-level runtime facts onto the recipe header
    /// (ADR-0095 Decision 6, extended by ADR-0102 Decision 1 with
    /// `last_runtime`). Builder-style: `Recipe::build` produces the replay
    /// projection, then the persister layers the session-level facts so the
    /// persisted file carries them.
    pub fn with_session_runtime_facts(
        mut self,
        model: Option<String>,
        thought_level: Option<String>,
        cached_discovered: Option<crate::contracts::loop_contract::DiscoveredRuntime>,
        last_runtime: Option<LastRuntime>,
    ) -> Recipe {
        self.model = model;
        self.thought_level = thought_level;
        self.cached_discovered = cached_discovered;
        self.last_runtime = last_runtime;
        self
    }

    /// Layer the session's discovery snapshot onto the recipe header
    /// (ADR-0119 Decision 3, issue #983). The same layering posture as
    /// [`Self::with_session_runtime_facts`]: `Recipe::build` produces the
    /// replay projection, then the persister layers the session-level fact
    /// so the persisted file carries it.
    pub fn with_discovery_snapshot(mut self, names: Vec<String>) -> Recipe {
        self.discovery_snapshot = names;
        self
    }

    /// Layer the session's workspace binding onto the recipe header
    /// (ADR-0137, issue #1381). The same layering posture as
    /// [`Self::with_discovery_snapshot`]: the session holds the single
    /// truth, and the persister layers it at build time so a lazily-minted
    /// binding reaches the next persist without a second storage to drift.
    pub fn with_workspace(mut self, workspace: Option<PathBuf>) -> Recipe {
        self.workspace = workspace;
        self
    }

    /// Layer the posture pair's endpoint scope onto the recipe header
    /// (ADR-0154): the same layering posture as [`Self::with_workspace`] --
    /// the session holds the single truth (its runtime facts), and the
    /// persister layers it at build time.
    pub fn with_posture_endpoint(mut self, posture_endpoint: Option<String>) -> Recipe {
        self.posture_endpoint = posture_endpoint;
        self
    }

    /// The format version this recipe carries (ADR-0036). Always
    /// [`RECIPE_FORMAT_VERSION`] for a recipe built via [`Recipe::build`] or
    /// read through [`crate::persistence::io::read_recipe`] (which routes on the
    /// file's version before deserializing). Exposed as an accessor because
    /// the field is private (caller-settable versions are illegal).
    pub fn format_version(&self) -> u32 {
        self.format_version
    }

    /// The still-valid productive chain (ADR-0034/0041): the LIVE Materialized
    /// turns in timeline order -- stale ones (`stale: Some`) are dead turns
    /// (ADR-0041 point 1) and never replayed. This is what resume re-executes:
    /// one SQL per entry, reusing the `result_N` numbering (ADR-0022). Stale
    /// turns remain in `history` for display + the LLM window (point 2) but are
    /// absent here, so the replay chain is exactly the live derivations.
    pub fn productive_chain(&self) -> Vec<ProductiveTurn> {
        self.history
            .iter()
            .flat_map(|entry| match entry {
                RecipeEntry::Turn(turn) => match &turn.outcome {
                    // ADR-0084: flatten the turn's promotion chain into the flat
                    // replay list, in promotion order. Each live promotion
                    // (stale: None) re-materializes its result_N; stale ones
                    // (ADR-0041 dead results) are skipped. Replay re-executes
                    // SQL only (LLM-free resume) -- the turn-level prose and
                    // side note ride the timeline rebuild, not this chain (#847
                    // retired the assumption slot here; nothing read it).
                    RecipeOutcome::Materialized { promotions, .. } => promotions
                        .iter()
                        .filter(|p| p.stale.is_none())
                        .map(|p| ProductiveTurn {
                            reference_name: p.reference_name.clone(),
                            display_name: p.display_name.clone(),
                            sql: p.sql.clone(),
                        })
                        .collect::<Vec<_>>(),
                    _ => Vec::new(),
                },
                RecipeEntry::Source(_) | RecipeEntry::Skill(_) | RecipeEntry::SharedAttach(_) => {
                    Vec::new()
                }
            })
            .collect()
    }

    /// The session-invoked skill names, folded from the timeline's turn
    /// invocation records (ADR-0119 Decision 4, issue #983): a derived view
    /// that only ever grows -- invocation is a turn-input fact, nothing can
    /// un-invoke a past turn. First-invocation insertion order; the
    /// `read_skill_file` gate's eligibility base (its turn-start snapshot)
    /// reads through this fold (a live session memoizes it).
    pub fn invoked_skills(&self) -> Vec<String> {
        let mut invoked: Vec<String> = Vec::new();
        for entry in &self.history {
            if let RecipeEntry::Turn(turn) = entry {
                for invocation in &turn.invocations {
                    crate::util::push_unique(&mut invoked, &invocation.id);
                }
            }
        }
        invoked
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        SkillLifecycleActor, SourceLifecycleEvent, SourceLifecycleKind, StaleAnchor, StaleReason,
        TraceEntryView,
    };

    fn csv_source(name: &str, fp: &str) -> SourceRef {
        SourceRef {
            reference_name: name.to_string(),
            display_name: name.to_string(),
            source_path: format!("/data/{name}.csv"),
            relative_path: None,
            rectify: RectifyProvenance::NotApplicable,
            fingerprint: fp.to_string(),
            reader: None,
            source_kind: SourceKind::File,
        }
    }

    fn build_recipe() -> Recipe {
        // Two sources, one productive result turn, one textual no-result
        // turn, and an Added source event -- the minimal shape the tracer
        // bullet's black-box test drives.
        Recipe {
            format_version: RECIPE_FORMAT_VERSION,
            discovery_snapshot: Vec::new(),
            session_name: "分析 A".to_string(),
            sources: vec![csv_source("people", "fp-people")],
            history: vec![
                RecipeEntry::Source(SourceLifecycleEvent {
                    kind: SourceLifecycleKind::Added,
                    reference_name: "people".into(),
                    display_name: "people".into(),
                }),
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "多少人",
                    RecipeOutcome::Materialized {
                        promotions: vec![RecipePromotion {
                            reference_name: "result_1".into(),
                            display_name: "result_1".into(),
                            sql: "SELECT COUNT(*) AS n FROM \"people\".data".into(),
                            stale: None,
                        }],
                        body: None,
                        assumption: None,
                    },
                )),
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "哪种名字",
                    RecipeOutcome::Textual {
                        text_kind: TextKind::Clarify,
                        body: "按姓还是名？".into(),
                        assumption: None,
                    },
                )),
            ],
            model: None,
            thought_level: None,
            cached_discovered: None,
            last_runtime: None,
            posture_endpoint: None,
            workspace: None,
        }
    }

    #[test]
    fn recipe_round_trips_through_json() {
        // The recipe survives a serialize -> deserialize cycle byte-for-byte
        // (equality), so the recipe.json file written on save reads back identically
        // on resume -- the foundation of the persistence contract.
        let recipe = build_recipe();
        let json = serde_json::to_string(&recipe).expect("serialize");
        let back: Recipe = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, recipe);
    }

    #[test]
    fn recipe_format_version_is_seven() {
        // ADR-0119 (issue #983): v7 carries format_version = 7 (the turn
        // invocation records + the explicit discovery snapshot; the v6->v7
        // migration materializes the mount fold into the snapshot). Pin the
        // constant so the open-path version check stays in sync with what
        // save writes.
        assert_eq!(RECIPE_FORMAT_VERSION, 7);
        assert_eq!(build_recipe().format_version, 7);
    }

    #[test]
    fn prose_only_trace_round_round_trips_with_calls_omitted() {
        // Issue #617 seed: a prose-only round (connective prose, no thinking,
        // no calls) is the shape a multi-round turn's middle rounds take when
        // the model narrated between tool batches -- the loop's outcome
        // retention deliberately keeps them. The wire form is the minimal
        // `{"text": ...}` (thinking skips when absent, calls when empty) and
        // that exact shape round-trips, so a recipe.json carrying it reads back
        // with neither a ghost round nor dropped prose.
        let round = RecipeTraceRound {
            thinking: None,
            text: Some("先看一眼数据。".into()),
            calls: Vec::new(),
        };
        let value = serde_json::to_value(&round).expect("serialize");
        assert_eq!(
            value,
            serde_json::json!({ "text": "先看一眼数据。" }),
            "the wire form omits absent thinking and empty calls",
        );
        let back: RecipeTraceRound = serde_json::from_value(value).expect("deserialize");
        assert_eq!(back, round);
    }

    #[test]
    fn trace_entry_landed_stats_round_trip_with_pre_1621_degrade() {
        // Issue #1621: a write/edit entry's landed stats ride the wire as
        // flat optional keys and survive a serialize -> deserialize cycle;
        // a pre-#1621 entry (none of the three keys) degrades to absent --
        // zero migration, the resumed row simply renders no badge.
        let entry = RecipeTraceEntry {
            summary_detail: None,
            name: "edit".into(),
            operation_kind: OperationKind::Write,
            summary: "s.py".into(),
            success: true,
            result_excerpt: String::new(),
            failure_detail: None,
            lines_added: Some(3),
            lines_removed: Some(1),
            replacements: Some(2),
            sub_rounds: None,
        };
        let value = serde_json::to_value(&entry).expect("serialize");
        assert_eq!(
            value,
            serde_json::json!({
                "name": "edit", "operation_kind": "write", "summary": "s.py",
                "success": true, "result_excerpt": "",
                "lines_added": 3, "lines_removed": 1, "replacements": 2,
            }),
        );
        let back: RecipeTraceEntry = serde_json::from_value(value).expect("deserialize");
        assert_eq!(back, entry);
        let old: RecipeTraceEntry = serde_json::from_value(serde_json::json!({
            "name": "edit", "operation_kind": "write", "summary": "s.py",
            "success": true, "result_excerpt": "",
        }))
        .expect("deserialize pre-#1621 form");
        assert_eq!(
            (old.lines_added, old.lines_removed, old.replacements),
            (None, None, None),
            "a pre-#1621 entry degrades to absent stats"
        );
    }

    #[test]
    fn trace_entry_summary_detail_round_trips_with_pre_1636_degrade() {
        // Issue #1636: a cut summary's full text rides the wire as an
        // optional key and survives a serialize -> deserialize cycle; a
        // pre-#1636 entry (no key) degrades to absent -- zero migration,
        // the render falls back to `summary`.
        let entry = RecipeTraceEntry {
            name: "explore".into(),
            operation_kind: OperationKind::Read,
            summary: "SELECT …".into(),
            summary_detail: Some("SELECT * FROM people".into()),
            success: true,
            result_excerpt: String::new(),
            failure_detail: None,
            lines_added: None,
            lines_removed: None,
            replacements: None,
            sub_rounds: None,
        };
        let value = serde_json::to_value(&entry).expect("serialize");
        assert_eq!(
            value,
            serde_json::json!({
                "name": "explore", "operation_kind": "read", "summary": "SELECT …",
                "summary_detail": "SELECT * FROM people",
                "success": true, "result_excerpt": "",
            }),
        );
        let back: RecipeTraceEntry = serde_json::from_value(value).expect("deserialize");
        assert_eq!(back, entry);
        let old: RecipeTraceEntry = serde_json::from_value(serde_json::json!({
            "name": "explore", "operation_kind": "read", "summary": "SELECT …",
            "success": true, "result_excerpt": "",
        }))
        .expect("deserialize pre-#1636 form");
        assert_eq!(
            old.summary_detail, None,
            "a pre-#1636 entry degrades to absent detail"
        );
    }

    #[test]
    fn productive_chain_lists_materialized_turns_in_order() {
        // ADR-0034: the replayable chain is the Materialized turns, in
        // timeline order. Source events and no-result turns are absent --
        // they are display-only, never re-executed (ADR-0034).
        let recipe = build_recipe();
        let chain = recipe.productive_chain();
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].reference_name, "result_1");
        assert_eq!(chain[0].sql, "SELECT COUNT(*) AS n FROM \"people\".data");
    }

    #[test]
    fn productive_chain_preserves_order_across_multiple_results() {
        // Two productive turns replay in timeline order so the second can
        // FROM the first's result_N (chained derivation, ADR-0003).
        let recipe = Recipe {
            format_version: RECIPE_FORMAT_VERSION,
            discovery_snapshot: Vec::new(),
            session_name: "s".into(),
            sources: vec![csv_source("people", "fp")],
            history: vec![
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "q1",
                    RecipeOutcome::Materialized {
                        promotions: vec![RecipePromotion {
                            reference_name: "result_1".into(),
                            display_name: "result_1".into(),
                            sql: "SELECT 1".into(),
                            stale: None,
                        }],
                        body: None,
                        assumption: None,
                    },
                )),
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "q2",
                    RecipeOutcome::Materialized {
                        promotions: vec![RecipePromotion {
                            reference_name: "result_2".into(),
                            display_name: "result_2".into(),
                            sql: "SELECT * FROM \"result_1\"".into(),
                            stale: None,
                        }],
                        body: None,
                        assumption: None,
                    },
                )),
            ],
            model: None,
            thought_level: None,
            cached_discovered: None,
            last_runtime: None,
            posture_endpoint: None,
            workspace: None,
        };
        let chain = recipe.productive_chain();
        assert_eq!(
            chain
                .iter()
                .map(|t| t.reference_name.clone())
                .collect::<Vec<_>>(),
            vec!["result_1".to_string(), "result_2".to_string()]
        );
    }

    #[test]
    fn serialized_recipe_carries_no_secrets_or_materialized_data() {
        // ADR-0036 secrets-never + contents boundary: the recipe.json text must
        // never carry an API key, a materialized result's columns / sample /
        // row-count / fingerprint, or a viz spec. The recipe type prevents
        // these structurally (no such fields exist), but this test pins that
        // invariant at the serialization boundary -- a future field added to
        // ProductiveTurn / RecipeOutcome::Materialized must not leak these.
        let recipe = build_recipe();
        let json = serde_json::to_string(&recipe).expect("serialize");
        // Secret-like tokens that must never appear.
        assert!(!json.contains("api_key"), "no api_key field");
        assert!(!json.contains("sk-"), "no key-like token");
        // Materialized-data fields of a result_N descriptor -- resume re-
        // derives these, so they must not persist.
        assert!(!json.contains("columns"), "no columns field");
        assert!(!json.contains("sample"), "no sample field");
        assert!(!json.contains("row_count"), "no row_count field");
        // viz is not persisted (ADR-0036); only the assumption note is.
        assert!(!json.contains("viz"), "no viz field");
    }

    #[test]
    fn recipe_accepts_empty_working_set() {
        // ADR-0035: the last source can be removed to an empty working set,
        // and that state must persist + resume. Empty sources + empty history
        // is a valid recipe.
        let recipe = Recipe {
            format_version: RECIPE_FORMAT_VERSION,
            discovery_snapshot: Vec::new(),
            session_name: "空".into(),
            sources: Vec::new(),
            history: Vec::new(),
            model: None,
            thought_level: None,
            cached_discovered: None,
            last_runtime: None,
            posture_endpoint: None,
            workspace: None,
        };
        let json = serde_json::to_string(&recipe).expect("serialize");
        let back: Recipe = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, recipe);
    }

    /// Helper: a Materialized outcome with an explicit stale anchor (the shape
    /// `build_recipe` writes for a cascade-invalidated result_N, issue #52).
    fn stale_materialized(
        reference_name: &str,
        sql: &str,
        anchor_ref: &str,
        reason: StaleReason,
    ) -> RecipeOutcome {
        RecipeOutcome::Materialized {
            promotions: vec![RecipePromotion {
                reference_name: reference_name.into(),
                display_name: reference_name.into(),
                sql: sql.into(),
                stale: Some(StaleAnchor {
                    reference_name: anchor_ref.into(),
                    display_name: anchor_ref.into(),
                    reason,
                }),
            }],
            body: None,
            assumption: None,
        }
    }

    #[test]
    fn productive_chain_excludes_stale_materialized_turns() {
        // ADR-0041 point 1 (issue #52): a stale result_N is a dead turn --
        // kept in history (point 2) but NEVER replayed. With one live and one
        // stale Materialized turn, productive_chain returns only the live one.
        let recipe = Recipe {
            format_version: RECIPE_FORMAT_VERSION,
            discovery_snapshot: Vec::new(),
            session_name: "stale-chain".into(),
            sources: vec![csv_source("people", "fp")],
            history: vec![
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "live",
                    RecipeOutcome::Materialized {
                        promotions: vec![RecipePromotion {
                            reference_name: "result_1".into(),
                            display_name: "result_1".into(),
                            sql: "SELECT 1".into(),
                            stale: None,
                        }],
                        body: None,
                        assumption: None,
                    },
                )),
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "stale",
                    stale_materialized(
                        "result_2",
                        "SELECT * FROM \"people\".data",
                        "people",
                        StaleReason::Replaced,
                    ),
                )),
            ],
            model: None,
            thought_level: None,
            cached_discovered: None,
            last_runtime: None,
            posture_endpoint: None,
            workspace: None,
        };
        let chain = recipe.productive_chain();
        assert_eq!(
            chain
                .iter()
                .map(|t| t.reference_name.clone())
                .collect::<Vec<_>>(),
            vec!["result_1".to_string()],
            "stale turn excluded from the replay chain"
        );
    }

    #[test]
    fn stale_materialized_turn_round_trips_with_anchor() {
        // ADR-0041 point 2 (issue #52): the stale turn (with its anchor) must
        // survive serialize -> deserialize so resume can rebuild the timeline
        // AND mark the result_N stale in the working set. A dropped or
        // truncated anchor would silently lose the stale badge after reopen.
        let turn = RecipeTurn::without_audit(
            "stale",
            stale_materialized(
                "result_2",
                "SELECT COUNT(*) FROM \"orders\".data",
                "orders",
                StaleReason::Deleted,
            ),
        );
        let json = serde_json::to_string(&turn).expect("serialize");
        let back: RecipeTurn = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, turn);
        // The anchor's reason is preserved (not defaulted back to Deleted).
        match &back.outcome {
            RecipeOutcome::Materialized { promotions, .. } => {
                let anchor = promotions[0]
                    .stale
                    .as_ref()
                    .expect("stale anchor survives the round trip");
                assert_eq!(anchor.reason, StaleReason::Deleted);
                assert_eq!(anchor.reference_name, "orders");
            }
            other => panic!("expected stale Materialized, got {other:?}"),
        }
    }

    /// Pre-#52 forward-compat (issue #52): a v1 recipe written before the
    /// `stale` field existed omits it on disk. `#[serde(default)]` must
    /// deserialize such a turn as live (`stale: None`) -- removing the default
    /// would break reopening every pre-#52 recipe.json file with a cryptic
    /// "missing field `stale`" error. Pins the load-bearing serde attribute.
    #[test]
    fn materialized_outcome_without_stale_field_deserializes_as_live() {
        let json = r#"{"kind":"Materialized","data":{"promotions":[{"reference_name":"result_1","display_name":"result_1","sql":"SELECT 1"}]}}"#;
        let back: RecipeOutcome = serde_json::from_str(json).expect("deserialize pre-#52 form");
        match back {
            RecipeOutcome::Materialized { promotions, .. } => {
                assert_eq!(promotions.len(), 1);
                assert!(
                    promotions[0].stale.is_none(),
                    "a promotion without a stale field deserializes as live"
                );
            }
            other => panic!("expected live Materialized (stale: None), got {other:?}"),
        }
    }

    /// #883 round-trip: a watchdog-killed turn's no-progress reason survives
    /// persistence, so a resumed thread still presents the timeout; and a
    /// pre-#883 recipe (`Cancelled` with no `data` key) loads as a manual
    /// cancel -- the same missing-field posture the pre-#52 pin above locks.
    #[test]
    fn cancelled_outcome_reason_round_trips_and_pre_883_form_loads() {
        let json = r#"{"kind":"Cancelled","data":"NoProgress"}"#;
        let back: RecipeOutcome = serde_json::from_str(json).expect("deserialize reason form");
        assert_eq!(
            back,
            RecipeOutcome::Cancelled(Some(CancelledReason::NoProgress))
        );
        assert_eq!(
            serde_json::to_string(&back).expect("serialize"),
            json,
            "reason round-trips losslessly"
        );

        let old: RecipeOutcome =
            serde_json::from_str(r#"{"kind":"Cancelled"}"#).expect("deserialize pre-#883 form");
        assert_eq!(
            old,
            RecipeOutcome::Cancelled(None),
            "the key-less pre-#883 Cancelled form loads as a manual cancel"
        );
    }

    /// ADR-0041 ordering invariant (issue #52): an interleaved chain
    /// (live, stale, live) keeps both live turns in timeline order and drops
    /// only the stale middle one. Single-stale coverage above does not
    /// generalize to the interleaved case without this test.
    #[test]
    fn productive_chain_keeps_interleaved_live_stale_live_in_order() {
        let recipe = Recipe {
            format_version: RECIPE_FORMAT_VERSION,
            discovery_snapshot: Vec::new(),
            session_name: "interleaved".into(),
            sources: vec![csv_source("people", "fp")],
            history: vec![
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "first live",
                    RecipeOutcome::Materialized {
                        promotions: vec![RecipePromotion {
                            reference_name: "result_1".into(),
                            display_name: "result_1".into(),
                            sql: "SELECT 1".into(),
                            stale: None,
                        }],
                        body: None,
                        assumption: None,
                    },
                )),
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "stale middle",
                    stale_materialized(
                        "result_2",
                        "SELECT * FROM \"people\".data",
                        "people",
                        StaleReason::Replaced,
                    ),
                )),
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "live after gap",
                    RecipeOutcome::Materialized {
                        promotions: vec![RecipePromotion {
                            reference_name: "result_3".into(),
                            display_name: "result_3".into(),
                            sql: "SELECT 3".into(),
                            stale: None,
                        }],
                        body: None,
                        assumption: None,
                    },
                )),
            ],
            model: None,
            thought_level: None,
            cached_discovered: None,
            last_runtime: None,
            posture_endpoint: None,
            workspace: None,
        };
        let chain = recipe.productive_chain();
        assert_eq!(
            chain
                .iter()
                .map(|t| t.reference_name.clone())
                .collect::<Vec<_>>(),
            vec!["result_1".to_string(), "result_3".to_string()],
            "interleaved chain keeps live turns in order, skips the stale middle",
        );
    }

    // --- Recipe::build invariant constructor ------------------------------------
    //
    // The constructor makes the cross-field illegal states unrepresentable from
    // the write side. The happy path is covered implicitly by every other test
    // above (they construct via struct literal in-module, but Session's live
    // write path goes through build); these tests pin the rejection branches so
    // a future loosening of build() fails loudly here rather than silently
    // persisting a recipe read_recipe would later reject.

    #[test]
    fn build_accepts_a_valid_recipe_and_pins_format_version() {
        // The minimal valid shape: one source + one productive turn.
        // format_version comes from the constant -- the caller does not pass it.
        let recipe = Recipe::build(
            "valid".into(),
            vec![csv_source("people", "fp")],
            vec![RecipeEntry::Turn(RecipeTurn::without_audit(
                "多少人",
                RecipeOutcome::Materialized {
                    promotions: vec![RecipePromotion {
                        reference_name: "result_1".into(),
                        display_name: "result_1".into(),
                        sql: "SELECT 1".into(),
                        stale: None,
                    }],
                    body: None,
                    assumption: None,
                },
            ))],
        )
        .expect("valid recipe builds");
        assert_eq!(recipe.format_version(), RECIPE_FORMAT_VERSION);
    }

    #[test]
    fn a_legacy_recipe_with_an_active_key_still_deserializes() {
        // ADR-0158: the field is gone, but old files still carry it. The
        // struct has no deny_unknown_fields, so serde ignores the key --
        // old recipes open without a migration or format_version bump.
        let json = serde_json::json!({
            "format_version": RECIPE_FORMAT_VERSION,
            "session_name": "legacy",
            "sources": [],
            "history": [],
            "active": "people",
        });
        let recipe: Recipe = serde_json::from_value(json).expect("legacy recipe reads");
        assert_eq!(recipe.session_name, "legacy");
        assert!(recipe.sources.is_empty());
        // New writes carry no `active` key.
        let fresh = Recipe::build("new".into(), Vec::new(), Vec::new()).expect("build");
        let wire = serde_json::to_value(&fresh).expect("serialize");
        assert!(wire.get("active").is_none());
    }

    #[test]
    fn build_accepts_an_empty_working_set() {
        // Empty sources is a valid recipe (the last source was removed).
        // build must not reject it.
        let recipe =
            Recipe::build("空".into(), Vec::new(), Vec::new()).expect("empty working set builds");
        assert!(recipe.sources.is_empty());
    }

    #[test]
    fn build_rejects_a_duplicate_materialized_reference_name() {
        // ADR-0022 result_N is never reused. Two Materialized turns sharing a
        // name would shadow one another on the replay chain; build refuses.
        let dup_turn = RecipeTurn::without_audit(
            "q",
            RecipeOutcome::Materialized {
                promotions: vec![RecipePromotion {
                    reference_name: "result_1".into(),
                    display_name: "result_1".into(),
                    sql: "SELECT 1".into(),
                    stale: None,
                }],
                body: None,
                assumption: None,
            },
        );
        let err = Recipe::build(
            "dup".into(),
            vec![csv_source("people", "fp")],
            vec![
                RecipeEntry::Turn(dup_turn.clone()),
                RecipeEntry::Turn(dup_turn),
            ],
        )
        .unwrap_err();
        match err {
            RecipeError::DuplicateResultReference { reference_name } => {
                assert_eq!(reference_name, "result_1");
            }
            other => panic!("expected DuplicateResultReference, got {other:?}"),
        }
    }

    #[test]
    fn build_rejects_an_empty_source_event_reference_name() {
        // A source-lifecycle event with an empty reference_name is unambiguous
        // corruption (a hand edit or a logic bug); build surfaces it rather
        // than persisting a recipe whose timeline cannot name what it refers
        // to. Full lifecycle ordering (Added-before-Deleted) stays the write
        // path's job -- this is the minimal reference-name check.
        use crate::model::SourceLifecycleKind;
        let err = Recipe::build(
            "empty-ev".into(),
            vec![csv_source("people", "fp")],
            vec![RecipeEntry::Source(SourceLifecycleEvent {
                kind: SourceLifecycleKind::Added,
                reference_name: String::new(),
                display_name: "people".into(),
            })],
        )
        .unwrap_err();
        // The event is history[0]; its kind is the Added constructed above.
        // The payload pinpoints the corruption rather than just the variant.
        assert!(
            matches!(
                err,
                RecipeError::EmptySourceEventReference {
                    index: 0,
                    kind: SourceLifecycleKind::Added,
                }
            ),
            "expected EmptySourceEventReference {{ index: 0, kind: Added }}, got {err:?}",
        );
    }

    /// The accessor returns the same value the field holds -- pins that build
    /// routes through the constant (not, say, defaulting to 0). A regression
    /// that left format_version at its `u32::default()` would fail here.
    #[test]
    fn build_format_version_is_the_current_constant_not_default() {
        let recipe = Recipe::build("v".into(), Vec::new(), Vec::new()).expect("build");
        assert_eq!(recipe.format_version(), RECIPE_FORMAT_VERSION);
        assert_ne!(
            RECIPE_FORMAT_VERSION, 0,
            "test precondition: constant is non-zero"
        );
    }

    // --- v2 trace + provenance (ADR-0078/0082, issue #296) -------------------

    #[test]
    fn synthetic_materialize_trace_produces_one_successful_write_call() {
        // ADR-0082: a v1-era Materialized turn ran exactly one productive SQL,
        // so its synthetic trajectory is one `materialize` call classified as a
        // write, marked successful, with the verbatim SQL as the summary.
        let trace = synthetic_materialize_trace("SELECT COUNT(*) FROM \"people\".data");
        assert_eq!(trace.len(), 1);
        let entry = &trace[0];
        assert_eq!(entry.name, "materialize");
        assert_eq!(entry.operation_kind, OperationKind::Write);
        assert!(entry.success);
        assert_eq!(entry.summary, "SELECT COUNT(*) FROM \"people\".data");
        assert!(entry.result_excerpt.is_empty());
    }

    #[test]
    fn synthetic_materialize_trace_truncates_a_long_sql_summary() {
        // A trace summary is bounded (ADR-0078) so a huge SQL does not bloat
        // the persisted trace. A SQL over the cap is cut with an ellipsis;
        // the helper matches what the live agent loop records. The boundary
        // is pinned with literals (not the constant) so an accidental revert
        // of the issue #826 raise fails here: 512 chars pass through uncut,
        // 513 cut back to 512.
        let fits = "y".repeat(512);
        let trace = synthetic_materialize_trace(&fits);
        assert_eq!(trace[0].summary.chars().count(), 512);
        assert!(!trace[0].summary.ends_with('…'), "uncut at the bound");
        assert_eq!(trace[0].summary_detail, None, "uncut carries no detail");
        let long_sql = "x".repeat(513);
        let trace = synthetic_materialize_trace(&long_sql);
        assert_eq!(trace[0].summary.chars().count(), 512);
        assert!(trace[0].summary.ends_with('…'), "cut with ellipsis");
        // Issue #1636: a cut summary carries the full text as the detail --
        // the audit face survives the session, same predicate as the live
        // classification.
        assert_eq!(
            trace[0].summary_detail.as_deref(),
            Some(long_sql.as_str()),
            "a 513-char SQL fits the detail budget uncut"
        );
    }

    /// The summary-detail predicate (issue #1636): `Some` only past the
    /// summary cap, bounded at the detail budget with the shared marker --
    /// an uncut argument duplicates nothing.
    #[test]
    fn summary_detail_for_cut_predicate_and_detail_cap() {
        assert_eq!(summary_detail_for("SELECT 1"), None, "uncut stays absent");
        assert_eq!(
            summary_detail_for(&"y".repeat(512)),
            None,
            "exactly at the cap is not cut"
        );
        let cut = summary_detail_for(&"x".repeat(513)).expect("513 is cut");
        assert_eq!(cut.chars().count(), 513, "past the cap, under the budget");
        let huge = summary_detail_for(&"z".repeat(4 * 1024 + 100)).expect("over-cap still lands");
        assert_eq!(
            huge.chars().count(),
            4 * 1024,
            "capped at the detail budget"
        );
        assert!(huge.ends_with('…'), "cut carries the shared marker");
    }

    #[test]
    fn recipe_turn_omits_empty_trace_and_default_provenance_from_json() {
        // ADR-0078: the trace + provenance are persisted substructures, but a
        // turn with no tool trajectory and untracked provenance omits BOTH
        // fields (skip_serializing_if), keeping the recipe.json lean. A v1-era
        // Textual turn serializes to the same shape v1 carried (no trace /
        // provenance keys) -- the round trip is byte-stable.
        let turn = RecipeTurn::without_audit(
            "哪种名字",
            RecipeOutcome::Textual {
                text_kind: TextKind::Clarify,
                body: "按姓还是名？".into(),
                assumption: None,
            },
        );
        let json = serde_json::to_string(&turn).expect("serialize");
        assert!(!json.contains("trace"), "empty trace omitted");
        assert!(!json.contains("provenance"), "default provenance omitted");
        let back: RecipeTurn = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, turn);
    }

    #[test]
    fn usage_round_trips_and_old_recipes_open_without_it() {
        // ADR-0129 (issue #1270): a usage-bearing turn round-trips the
        // aggregate + the built-in sub-agent subtotals verbatim; a turn
        // without usage omits the key (lean recipe.json); and a turn persisted
        // BEFORE the field (no usage key on disk) deserializes with `None`
        // -- the old-recipe.json zero-migration rule (Decision 4: serde default,
        // no format_version bump).
        let mut turn = RecipeTurn::without_audit(
            "问一句",
            RecipeOutcome::Textual {
                text_kind: TextKind::Agent,
                body: "答一句".into(),
                assumption: None,
            },
        );
        turn.usage = Some(crate::model::TurnUsage {
            total: crate::model::TokenUsage {
                input_tokens: 150,
                cache_read_tokens: 30,
                cache_write_tokens: 20,
                output_tokens: 50,
                reasoning_tokens: None,
            },
            subagents: vec![crate::model::SubagentUsage {
                name: "analyst".into(),
                usage: crate::model::TokenUsage {
                    input_tokens: 40,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    output_tokens: 10,
                    reasoning_tokens: None,
                },
            }],
        });
        let json = serde_json::to_string(&turn).expect("serialize");
        let back: RecipeTurn = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.usage, turn.usage, "the aggregate round-trips verbatim");
        // A pre-field turn (usage key absent) opens with None.
        let mut legacy_value: serde_json::Value = serde_json::from_str(&json).expect("valid json");
        legacy_value
            .as_object_mut()
            .expect("a turn serializes to an object")
            .remove("usage");
        let legacy = serde_json::to_string(&legacy_value).expect("re-serialize");
        assert_ne!(legacy, json, "the legacy form actually dropped the key");
        let old: RecipeTurn = serde_json::from_str(&legacy).expect("old recipe.json opens");
        assert!(old.usage.is_none(), "the old turn degrades to no usage");
        // A no-usage turn omits the key entirely.
        let bare = RecipeTurn::without_audit(
            "哪种名字",
            RecipeOutcome::Textual {
                text_kind: TextKind::Clarify,
                body: "按姓还是名？".into(),
                assumption: None,
            },
        );
        let bare_json = serde_json::to_string(&bare).expect("serialize");
        assert!(
            !bare_json.contains("usage"),
            "no usage key on a fail-closed turn"
        );
    }

    #[test]
    fn occupancy_round_trips_and_old_recipes_open_without_it() {
        // ADR-0130: an occupancy-bearing turn round-trips the reading
        // verbatim (numerator + the ACP-reported window); a turn with no
        // reading omits the key; and a turn persisted BEFORE the field
        // deserializes with `None` -- the same old-recipe.json zero-migration
        // rule `usage` rides (serde default, no format_version bump).
        let mut turn = RecipeTurn::without_audit(
            "问一句",
            RecipeOutcome::Textual {
                text_kind: TextKind::Agent,
                body: "答一句".into(),
                assumption: None,
            },
        );
        turn.occupancy = Some(crate::model::OccupancySnapshot {
            tokens: 9_000,
            limit: Some(200_000),
        });
        let json = serde_json::to_string(&turn).expect("serialize");
        assert!(json.contains("\"occupancy\""), "the reading persists");
        let back: RecipeTurn = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.occupancy, turn.occupancy, "round-trips verbatim");
        // A pre-field turn (occupancy key absent) opens with None.
        let mut legacy_value: serde_json::Value = serde_json::from_str(&json).expect("json");
        legacy_value
            .as_object_mut()
            .expect("object")
            .remove("occupancy");
        let legacy: RecipeTurn = serde_json::from_value(legacy_value).expect("legacy opens");
        assert_eq!(legacy.occupancy, None, "honest hollow, no backfill");
        // No reading -> lean key-less shape.
        turn.occupancy = None;
        let json = serde_json::to_string(&turn).expect("serialize");
        assert!(!json.contains("occupancy"), "absent reading omits the key");
    }

    #[test]
    fn external_provenance_round_trips_adapter_id() {
        // ADR-0101: an External turn persists the adapter id alongside the
        // runtime kind, so a mixed thread's reader can tell WHICH external CLI
        // produced each turn. The pair survives the serialize -> deserialize
        // cycle -- the recipe.json written on save reads back identically on resume.
        let provenance = TurnProvenance {
            runtime: Some(RuntimeKind::External),
            adapter_id: Some("gemini-cli".into()),
            adapter_display_name: None,
            skills: Vec::new(),
        };
        let json = serde_json::to_string(&provenance).expect("serialize");
        assert_eq!(json, r#"{"runtime":"External","adapter_id":"gemini-cli"}"#);
        let back: TurnProvenance = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, provenance);
    }

    #[test]
    fn external_provenance_round_trips_adapter_display_name() {
        // Issue #1351: an External turn persists the adapter's display name
        // alongside the id -- the tombstone that keeps the attribution line
        // readable after the adapter row is deleted or disabled. The name
        // survives the serialize -> deserialize cycle verbatim; absent, the
        // key omits (the strictly-additive serde-default degrade).
        let provenance = TurnProvenance {
            runtime: Some(RuntimeKind::External),
            adapter_id: Some("user:ba3b2de2".into()),
            adapter_display_name: Some("My local CLI".into()),
            skills: Vec::new(),
        };
        let json = serde_json::to_string(&provenance).expect("serialize");
        assert_eq!(
            json,
            r#"{"runtime":"External","adapter_id":"user:ba3b2de2","adapter_display_name":"My local CLI"}"#
        );
        let back: TurnProvenance = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, provenance);
    }

    #[test]
    fn pre_attribution_external_turn_deserializes_without_adapter_id() {
        // serde default (ADR-0101): an External turn persisted before the
        // adapter-id extension carries only the runtime kind. It reads back
        // with `adapter_id: None` -- the thread then renders the honest
        // "External (unrecorded)" degradation, never a fabricated id.
        let legacy = r#"{"runtime":"External"}"#;
        let back: TurnProvenance = serde_json::from_str(legacy).expect("deserialize");
        assert_eq!(back.runtime, Some(RuntimeKind::External));
        assert_eq!(back.adapter_id, None, "missing adapter id degrades to None");
        assert_eq!(
            back.adapter_display_name, None,
            "missing name degrades to None"
        );
    }

    #[test]
    fn builtin_provenance_omits_adapter_id_from_json() {
        // ADR-0101: a BuiltIn turn never carries the adapter id -- the field
        // is the external identity, meaningless for the app's own loop. The
        // serialization stays byte-identical to the pre-extension form.
        let provenance = TurnProvenance {
            runtime: Some(RuntimeKind::BuiltIn),
            adapter_id: None,
            adapter_display_name: None,
            skills: Vec::new(),
        };
        let json = serde_json::to_string(&provenance).expect("serialize");
        assert_eq!(json, r#"{"runtime":"BuiltIn"}"#);
    }

    #[test]
    fn recipe_turn_artifacts_round_trip_and_absent_key_degrades_to_empty() {
        // ADR-0124 (issue #1087): the artifact manifest rides the turn and
        // round-trips verbatim; a persisted turn WITHOUT the key (recorded
        // before the field) deserializes to the empty manifest -- the
        // strictly-additive serde-default degrade, no format_version bump.
        let turn = RecipeTurn::without_audit(
            "报告",
            RecipeOutcome::Textual {
                text_kind: TextKind::Agent,
                body: "见 report.pdf".into(),
                assumption: None,
            },
        );
        let mut with_artifacts = turn.clone();
        with_artifacts.artifacts = vec![crate::model::TurnArtifact {
            path: "/sessions/abc/artifacts/report.pdf".into(),
            file_name: "report.pdf".into(),
        }];
        let json = serde_json::to_string(&with_artifacts).expect("serialize");
        assert!(json.contains("\"artifacts\""), "artifacts key present");
        let back: RecipeTurn = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, with_artifacts);
        // The degrade: strip the key entirely (the pre-field shape) --
        // structurally, off the parsed value, not a serialized-literal
        // replace (#1090).
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("json");
        value
            .as_object_mut()
            .expect("a turn serializes to an object")
            .remove("artifacts");
        let stripped = value.to_string();
        let old: RecipeTurn = serde_json::from_str(&stripped).expect("old shape loads");
        assert!(old.artifacts.is_empty(), "absent key degrades to empty");
        // And the field omits the key when empty (skip_serializing_if).
        let empty_json = serde_json::to_string(&turn).expect("serialize");
        assert!(!empty_json.contains("artifacts"), "empty omits the key");
    }

    #[test]
    fn recipe_turn_round_trips_a_synthetic_trace_through_json() {
        // A Materialized turn's synthesized single-call trace survives a
        // serialize -> deserialize cycle, so the recipe.json written on save reads
        // back identically on resume -- the foundation for the v2 display-part
        // contract (ADR-0078/0082).
        let turn = RecipeTurn {
            usage: None,
            occupancy: None,
            question: "多少人".into(),
            outcome: RecipeOutcome::Materialized {
                promotions: vec![RecipePromotion {
                    reference_name: "result_1".into(),
                    display_name: "result_1".into(),
                    sql: "SELECT COUNT(*) AS n FROM \"people\".data".into(),
                    stale: None,
                }],
                body: None,
                assumption: None,
            },
            trace: vec![RecipeTraceRound {
                thinking: None,
                text: None,
                calls: synthetic_materialize_trace("SELECT COUNT(*) AS n FROM \"people\".data"),
            }],
            provenance: TurnProvenance::default(),
            asked_at: None,
            settled_at: None,
            invocations: Vec::new(),
            artifacts: Vec::new(),
        };
        let json = serde_json::to_string(&turn).expect("serialize");
        assert!(json.contains("\"trace\""), "trace key present");
        let back: RecipeTurn = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, turn);
        assert_eq!(back.trace.len(), 1);
        assert_eq!(back.trace[0].calls[0].name, "materialize");
    }

    #[test]
    fn with_audit_pairs_the_turn_with_its_recorded_trace_and_provenance() {
        // The live path's constructor (issue #316): `Session::build_recipe`
        // pairs each turn with its recorded audit (ADR-0078) -- the loop's
        // real multi-call trace + runtime/skill provenance -- through this
        // constructor instead of a bare struct literal.
        let trace = vec![RecipeTraceRound {
            thinking: None,
            text: None,
            calls: synthetic_materialize_trace("SELECT COUNT(*) AS n FROM \"people\".data"),
        }];
        let provenance = TurnProvenance {
            runtime: Some(RuntimeKind::BuiltIn),
            adapter_id: None,
            adapter_display_name: None,
            skills: vec![SkillProvenance {
                id: "sql-coach".into(),
                content_hash: "abc123".into(),
            }],
        };
        let turn = RecipeTurn::with_audit(
            "多少人",
            RecipeOutcome::Materialized {
                promotions: vec![RecipePromotion {
                    reference_name: "result_1".into(),
                    display_name: "result_1".into(),
                    sql: "SELECT COUNT(*) AS n FROM \"people\".data".into(),
                    stale: None,
                }],
                body: None,
                assumption: None,
            },
            trace.clone(),
            provenance.clone(),
            TurnTimestamps::default(),
        );
        assert_eq!(turn.question, "多少人");
        assert_eq!(turn.trace, trace, "the recorded trace rides verbatim");
        assert_eq!(turn.provenance, provenance, "as does the provenance");
    }

    #[test]
    fn provenance_round_trips_with_runtime_and_skills() {
        // A live agent-loop turn's provenance (ADR-0078/0081, issue #319)
        // carries a typed runtime + the active skill provenance (each with its
        // content_hash, ADR-0086 issue #363). The shape round-trips so resume
        // reproduces the audit anchor "how was this produced" after reopen.
        let provenance = TurnProvenance {
            runtime: Some(RuntimeKind::BuiltIn),
            adapter_id: None,
            adapter_display_name: None,
            skills: vec![
                SkillProvenance {
                    id: "sql-coach".into(),
                    content_hash: "abc123".into(),
                },
                SkillProvenance {
                    id: "chart-helper".into(),
                    content_hash: String::new(),
                },
            ],
        };
        let json = serde_json::to_string(&provenance).expect("serialize");
        let back: TurnProvenance = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, provenance);
        assert_eq!(back.runtime, Some(RuntimeKind::BuiltIn));
        assert_eq!(back.skills.len(), 2);
        assert_eq!(back.skills[0].id, "sql-coach");
        assert_eq!(back.skills[0].content_hash, "abc123");
        // An empty content_hash (the v3->v4 migration output) round-trips
        // verbatim -- never silently dropped or replaced with a sentinel.
        assert_eq!(back.skills[1].content_hash, "");
    }

    #[test]
    fn provenance_is_empty_when_default() {
        // The skip_serializing_if predicate: a default provenance (no runtime,
        // no skills) reports empty so the field is omitted from the recipe.json.
        assert!(TurnProvenance::default().is_empty());
        assert!(
            !TurnProvenance {
                runtime: Some(RuntimeKind::External),
                adapter_id: None,
                adapter_display_name: None,
                skills: Vec::new(),
            }
            .is_empty(),
            "a typed runtime is non-empty",
        );
        assert!(
            !TurnProvenance {
                runtime: None,
                adapter_id: None,
                adapter_display_name: None,
                skills: vec![SkillProvenance {
                    id: "s".into(),
                    content_hash: String::new(),
                }],
            }
            .is_empty(),
            "a skill list is non-empty",
        );
    }

    // --- v4 skill lifecycle (ADR-0086, issue #363) --------------------------

    #[test]
    fn recipe_round_trips_with_a_skill_lifecycle_event() {
        // ADR-0086: a Skill entry rides the timeline isomorphic to a Source
        // entry (always visible, never a turn) and survives a serialize ->
        // deserialize cycle byte-for-byte so the active set folds identically
        // after reopen.
        let recipe = Recipe {
            format_version: RECIPE_FORMAT_VERSION,
            discovery_snapshot: Vec::new(),
            session_name: "skills".into(),
            sources: Vec::new(),
            history: vec![
                RecipeEntry::Skill(SkillLifecycleEvent {
                    kind: SkillLifecycleKind::Mount,
                    name: "sql-coach".into(),
                    actor: None,
                }),
                RecipeEntry::Skill(SkillLifecycleEvent {
                    kind: SkillLifecycleKind::Unmount,
                    name: "sql-coach".into(),
                    actor: None,
                }),
            ],
            model: None,
            thought_level: None,
            cached_discovered: None,
            last_runtime: None,
            posture_endpoint: None,
            workspace: None,
        };
        let json = serde_json::to_string(&recipe).expect("serialize");
        let back: Recipe = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, recipe);
    }

    #[test]
    fn v5_skill_events_without_actor_deserialize_as_none() {
        // ADR-0110 (issue #698): a v5 recipe's Skill entries carry no `actor`
        // key (recorded before the field existed). `serde(default)` keeps the
        // old shape deserializing through the full adjacently-tagged
        // RecipeEntry envelope -- None is the honest value, and the migrated
        // save re-stamps it as explicit null under v6.
        let v5_json = serde_json::json!({
            "entry": "Skill",
            "data": { "kind": "Mount", "name": "sql-coach" },
        });
        let entry: RecipeEntry = serde_json::from_value(v5_json).expect("v5 shape parses");
        match entry {
            RecipeEntry::Skill(ev) => {
                assert_eq!(ev.kind, SkillLifecycleKind::Mount);
                assert_eq!(ev.name, "sql-coach");
                assert_eq!(ev.actor, None);
            }
            other => panic!("expected Skill entry, got {other:?}"),
        }
    }

    #[test]
    fn recipe_round_trips_an_activate_event_with_actor() {
        // ADR-0110 (issue #698): an Activate event carrying the user actor
        // survives a serialize -> deserialize cycle byte-for-byte so the
        // activated set folds identically after reopen; Mount / Unmount
        // events serialize their actor as explicit null (the no-skip
        // convention).
        let recipe = Recipe {
            format_version: RECIPE_FORMAT_VERSION,
            discovery_snapshot: Vec::new(),
            session_name: "activate-rt".into(),
            sources: Vec::new(),
            history: vec![
                RecipeEntry::Skill(SkillLifecycleEvent {
                    kind: SkillLifecycleKind::Mount,
                    name: "sql-coach".into(),
                    actor: None,
                }),
                RecipeEntry::Skill(SkillLifecycleEvent {
                    kind: SkillLifecycleKind::Activate,
                    name: "sql-coach".into(),
                    actor: Some(SkillLifecycleActor::User),
                }),
            ],
            model: None,
            thought_level: None,
            cached_discovered: None,
            last_runtime: None,
            posture_endpoint: None,
            workspace: None,
        };
        let json = serde_json::to_string(&recipe).expect("serialize");
        assert!(
            json.contains(r#""actor":"User""#),
            "the Activate actor serializes inline: {json}",
        );
        assert!(
            json.contains(r#""actor":null"#),
            "Mount/Unmount serialize explicit null: {json}",
        );
        let back: Recipe = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, recipe);
    }

    #[test]
    fn build_rejects_an_empty_skill_event_name() {
        // ADR-0086: a skill lifecycle event with an empty name is unambiguous
        // corruption (the spec requires a non-empty kebab-case name); build
        // surfaces it rather than persisting a recipe the fold cannot resolve.
        // Mirrors the Source-name refusal.
        let err = Recipe::build(
            "empty-skill".into(),
            Vec::new(),
            vec![RecipeEntry::Skill(SkillLifecycleEvent {
                kind: SkillLifecycleKind::Mount,
                name: String::new(),
                actor: None,
            })],
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                RecipeError::EmptySkillEventName {
                    index: 0,
                    kind: SkillLifecycleKind::Mount,
                }
            ),
            "expected EmptySkillEventName {{ index: 0, kind: Mount }}, got {err:?}",
        );
    }

    #[test]
    fn productive_chain_skips_skill_lifecycle_entries() {
        // ADR-0086: a Skill entry is never a productive turn -- the replay
        // chain ignores it (only Materialized turns re-materialize). A skill
        // event interleaved with a result turn does not pollute the chain.
        let recipe = Recipe {
            format_version: RECIPE_FORMAT_VERSION,
            discovery_snapshot: Vec::new(),
            session_name: "skip-skill".into(),
            sources: vec![csv_source("people", "fp")],
            history: vec![
                RecipeEntry::Skill(SkillLifecycleEvent {
                    kind: SkillLifecycleKind::Mount,
                    name: "sql-coach".into(),
                    actor: None,
                }),
                RecipeEntry::Turn(RecipeTurn::without_audit(
                    "q",
                    RecipeOutcome::Materialized {
                        promotions: vec![RecipePromotion {
                            reference_name: "result_1".into(),
                            display_name: "result_1".into(),
                            sql: "SELECT 1".into(),
                            stale: None,
                        }],
                        body: None,
                        assumption: None,
                    },
                )),
            ],
            model: None,
            thought_level: None,
            cached_discovered: None,
            last_runtime: None,
            posture_endpoint: None,
            workspace: None,
        };
        let chain = recipe.productive_chain();
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].reference_name, "result_1");
    }

    /// ADR-0095 (AC): an old recipe file without the model / thought_level /
    /// cached_discovered header fields deserializes with all three as `None`
    /// (serde default), and the fields round-trip through serialization when
    /// set.
    #[test]
    fn recipe_model_config_defaults_none_and_round_trips() {
        let old = serde_json::json!({
            "format_version": 1,
            "session_name": "s",
            "sources": [],
            "history": [],
        });
        let recipe: Recipe = serde_json::from_value(old).expect("old recipe parses");
        assert_eq!(recipe.model, None);
        assert_eq!(recipe.thought_level, None);
        assert_eq!(recipe.cached_discovered, None);

        let layered = recipe.with_session_runtime_facts(
            Some("fake-opus".into()),
            Some("high".into()),
            Some(crate::contracts::loop_contract::DiscoveredRuntime {
                models: vec!["fake-opus".into()],
                current_model: Some("fake-opus".into()),
                thought_levels: vec!["low".into(), "high".into()],
                current_thought_level: Some("high".into()),
                model_config_id: Some("model".into()),
                thought_level_config_id: Some("thought".into()),
                adapter_id: Some("gemini-cli".into()),
            }),
            Some(LastRuntime::External("gemini-cli".into())),
        );
        let v = serde_json::to_value(&layered).expect("serialize");
        assert_eq!(v["model"], "fake-opus");
        assert_eq!(v["thought_level"], "high");
        assert_eq!(
            v["cached_discovered"]["models"],
            serde_json::json!(["fake-opus"])
        );
        let back: Recipe = serde_json::from_value(v).expect("round-trip");
        assert_eq!(back.model.as_deref(), Some("fake-opus"));
        assert_eq!(back.cached_discovered, layered.cached_discovered);
        assert_eq!(
            back.cached_discovered.and_then(|d| d.adapter_id),
            Some("gemini-cli".to_string())
        );
    }

    /// ADR-0102 (issue #589): `last_runtime` rides the header like the posture
    /// pair -- absent on pre-#589 recipes (serde default `None`, so resume
    /// applies the old default-runtime semantics), and both variants
    /// round-trip through the layering builder with the same `kind` / `data`
    /// shape as the IPC `SessionRuntimeChoice`.
    #[test]
    fn recipe_last_runtime_defaults_none_and_round_trips() {
        let old = serde_json::json!({
            "format_version": 1,
            "session_name": "s",
            "sources": [],
            "history": [],
            "model": "fake-opus",
        });
        let recipe: Recipe = serde_json::from_value(old).expect("pre-#589 recipe parses");
        assert_eq!(recipe.last_runtime, None);

        let stamped = recipe.with_session_runtime_facts(
            None,
            None,
            None,
            Some(LastRuntime::External("gemini-cli".into())),
        );
        let v = serde_json::to_value(&stamped).expect("serialize");
        assert_eq!(
            v["last_runtime"],
            serde_json::json!({"kind": "external", "data": "gemini-cli"})
        );
        let back: Recipe = serde_json::from_value(v).expect("round-trip");
        assert_eq!(
            back.last_runtime,
            Some(LastRuntime::External("gemini-cli".into()))
        );

        // The built-in variant serializes contentless, same as the wire form.
        let v = serde_json::to_value(LastRuntime::BuiltIn).expect("serialize");
        assert_eq!(v, serde_json::json!({"kind": "built_in"}));
    }

    /// ADR-0154: the posture pair's endpoint scope rides the header like
    /// the pair itself -- a recipe persisted before the field deserializes
    /// with `None`, and a scoped value round-trips verbatim (the key is
    /// absent while None, so a stored scope is unmistakable).
    #[test]
    fn recipe_posture_endpoint_defaults_none_and_round_trips() {
        let mut recipe = build_recipe();
        assert_eq!(recipe.posture_endpoint, None);
        let unscoped = serde_json::to_value(&recipe).expect("serialize");
        assert!(
            unscoped.get("posture_endpoint").is_none(),
            "an absent scope leaves no key: {unscoped}"
        );
        recipe.posture_endpoint = Some("builtin:anthropic|https://gateway.example.test".into());
        let back: Recipe =
            serde_json::from_value(serde_json::to_value(&recipe).expect("serialize"))
                .expect("deserialize");
        assert_eq!(
            back.posture_endpoint,
            Some("builtin:anthropic|https://gateway.example.test".into())
        );
    }

    /// Issue #529: a recipe persisted before the adapter-id stamp carries no
    /// `adapter_id` inside `cached_discovered` -- it must deserialize as
    /// `None` (old-recipe compatibility), and the stamp round-trips when set.
    #[test]
    fn recipe_cached_discovered_adapter_id_defaults_none() {
        let old_catalog = serde_json::json!({
            "format_version": 1,
            "session_name": "s",
            "sources": [],
            "history": [],
            "model": "fake-opus",
            "cached_discovered": {
                "models": ["fake-opus"],
                "current_model": "fake-opus",
                "thought_levels": ["low"],
                "current_thought_level": null
            }
        });
        let recipe: Recipe = serde_json::from_value(old_catalog).expect("pre-stamp recipe parses");
        let cached = recipe.cached_discovered.expect("catalog present");
        assert_eq!(cached.models, vec!["fake-opus".to_string()]);
        assert_eq!(cached.adapter_id, None);
    }

    /// The persisted-trace mapping (ADR-0078, issue #319): the success
    /// payload is dropped (emptied excerpt), the failure message rides
    /// verbatim -- the excerpt is the cross-turn failure anchor.
    #[test]
    fn persisted_trace_mapping_empties_success_and_carries_failure_messages() {
        let base = |success: bool, excerpt: &str| TraceEntry {
            summary_detail: None,
            tool_use_id: "tu_1".into(),
            name: "materialize".into(),
            operation_kind: OperationKind::Write,
            summary: "SELECT 1".into(),
            success,
            output_truncated: false,
            result_excerpt: excerpt.into(),
            failure_detail: None,
            lines_added: None,
            lines_removed: None,
            replacements: None,
            sub_trace: None,
        };
        let ok = RecipeTraceEntry::from_live_trace(&base(true, "42 rows"));
        assert!(ok.success);
        assert!(ok.result_excerpt.is_empty(), "success payload dropped");
        let failed = RecipeTraceEntry::from_live_trace(&base(false, "no such table"));
        assert!(!failed.success);
        assert_eq!(
            failed.result_excerpt, "no such table",
            "the failure message rides verbatim"
        );
    }

    /// The write/edit landed stats (issue #1621) ride the projections on a
    /// success and clear on a failure: the persisted recipe, the display
    /// view, and the live event carry the same Some/None the resolver
    /// computed, and a failed entry never carries counts (the projections'
    /// defensive clearing, the failure-detail clearing's mirror).
    #[test]
    fn write_stats_ride_the_projections_success_only() {
        let ok = TraceEntry::succeeded("tu_1", "write", OperationKind::Write, "notes.txt", "")
            .with_write_stats(Some(3), None, None);
        let persisted = RecipeTraceEntry::from_live_trace(&ok);
        assert_eq!(persisted.lines_added, Some(3));
        assert_eq!(persisted.lines_removed, None);
        assert_eq!(persisted.replacements, None);
        let view = TraceEntryView::from(&ok);
        assert_eq!(view.lines_added, Some(3));
        assert_eq!(view.lines_removed, None);
        assert_eq!(view.replacements, None);

        // A failed entry clears the stats even when a construction site
        // handed them in.
        let failed = TraceEntry::failed(
            "tu_1",
            "write",
            OperationKind::Write,
            "notes.txt",
            "io error",
        )
        .with_write_stats(Some(3), Some(1), Some(1));
        let persisted = RecipeTraceEntry::from_live_trace(&failed);
        assert_eq!(persisted.lines_added, None);
        assert_eq!(persisted.lines_removed, None);
        assert_eq!(persisted.replacements, None);
        let view = TraceEntryView::from(&failed);
        assert_eq!(view.lines_added, None);
        assert_eq!(view.lines_removed, None);
        assert_eq!(view.replacements, None);
    }

    /// The capped-report exception (issue #1047): a delegation entry whose
    /// successful outcome the cap cut short keeps its marker-bearing excerpt
    /// through BOTH reduced projections -- the truncation notice is a status
    /// fact every trace surface must render, not the data-bearing payload
    /// the success-emptying exists to drop. An unflagged success still
    /// empties (the persisted-mapping test above and the display-mapping
    /// test in loop_contract pin that arm).
    #[test]
    fn a_capped_success_keeps_its_excerpt_through_both_reduced_projections() {
        // The marker's wording pinned literally (the wording-pin convention
        // for unit tests; the wiring pins reference the const): the
        // projection keeps the excerpt verbatim, marker and all.
        let excerpt = "report head…\n\n[output truncated at the token cap]".to_string();
        let mut entry = TraceEntry::succeeded(
            "tu_1",
            "analyst",
            OperationKind::Execute,
            "count the rows",
            excerpt.clone(),
        );
        entry.output_truncated = true;
        assert_eq!(
            TraceEntryView::from(&entry).result_excerpt,
            excerpt,
            "the display mapping keeps the capped report's notice"
        );
        assert_eq!(
            RecipeTraceEntry::from_live_trace(&entry).result_excerpt,
            excerpt,
            "the persisted mapping keeps the capped report's notice"
        );
    }

    /// The persisted half of the same exception (issue #1047): the recipe
    /// form carries no flag, so a capped success's non-empty excerpt IS the
    /// notice -- the resume projection copies it verbatim. This pins that
    /// convention where a future rehydration through the in-memory form
    /// (flag defaulting false) would otherwise silently empty it.
    #[test]
    fn a_persisted_capped_row_keeps_its_excerpt_through_the_resume_projection() {
        let excerpt = "report head…\n\n[output truncated at the token cap]".to_string();
        let mut entry = TraceEntry::succeeded(
            "tu_1",
            "analyst",
            OperationKind::Execute,
            "count the rows",
            excerpt.clone(),
        );
        entry.output_truncated = true;
        let persisted = RecipeTraceEntry::from_live_trace(&entry);
        assert_eq!(
            TraceEntryView::from(&persisted).result_excerpt,
            excerpt,
            "the resumed mapping keeps the persisted notice verbatim"
        );
    }

    /// The failure-message guard (issue #316): the persisted excerpt is the
    /// cross-turn failure retrospection anchor (ADR-0078), so a failed call
    /// with no message panics in debug builds rather than persisting an
    /// empty anchor.
    #[test]
    #[should_panic(expected = "a failed trace entry keeps its result message")]
    fn persisted_trace_mapping_rejects_a_silent_failure() {
        let entry = TraceEntry {
            summary_detail: None,
            tool_use_id: "tu_1".into(),
            name: "explore".into(),
            operation_kind: OperationKind::Read,
            summary: "SELECT 1".into(),
            success: false,
            output_truncated: false,
            result_excerpt: String::new(),
            failure_detail: None,
            lines_added: None,
            lines_removed: None,
            replacements: None,
            sub_trace: None,
        };
        let _ = RecipeTraceEntry::from_live_trace(&entry);
    }

    /// The detail is failure-only through BOTH reduced projections (issue
    /// #1610): a failed entry's detail rides the persisted recipe + the wire
    /// view verbatim, while a success entry -- even one a construction site
    /// mistakenly stamped -- projects the field away, same as the success
    /// excerpt empties.
    #[test]
    fn failure_detail_rides_both_reduced_projections_failure_only() {
        let failed = TraceEntry::failed(
            "tu_1",
            "explore",
            OperationKind::Read,
            "SELECT 1",
            "no such table",
        )
        .with_failure_detail("boom: relation not found");
        let persisted = RecipeTraceEntry::from_live_trace(&failed);
        assert_eq!(
            persisted.failure_detail.as_deref(),
            Some("boom: relation not found"),
            "the persisted form carries the full text"
        );
        let view = TraceEntryView::from(&failed);
        assert_eq!(
            view.failure_detail.as_deref(),
            Some("boom: relation not found"),
            "the wire form carries the full text"
        );
        // The success-side clearing: a detail stamped on a success entry (a
        // construction-site mistake the projections must survive) never
        // reaches the persisted or wire shape.
        let mut ok = TraceEntry::succeeded(
            "tu_2",
            "explore",
            OperationKind::Read,
            "SELECT 2",
            "42 rows",
        );
        ok.failure_detail = Some("leaky".into());
        assert_eq!(
            RecipeTraceEntry::from_live_trace(&ok).failure_detail,
            None,
            "success persists no detail"
        );
        assert_eq!(
            TraceEntryView::from(&ok).failure_detail,
            None,
            "success wires no detail"
        );
    }

    /// The summary detail rides BOTH outcome arms (issue #1636) -- the
    /// argument text belongs to the call, not to its outcome, the mirror
    /// image of the failure detail's success-side clearing above.
    #[test]
    fn summary_detail_rides_both_reduced_projections_on_both_arms() {
        let full = "SELECT * FROM people";
        for entry in [
            TraceEntry::succeeded(
                "tu_1",
                "explore",
                OperationKind::Read,
                "SELECT …",
                "42 rows",
            ),
            TraceEntry::failed(
                "tu_2",
                "explore",
                OperationKind::Read,
                "SELECT …",
                "no such table",
            ),
        ] {
            let entry = entry.with_summary_detail(Some(full.to_string()));
            assert_eq!(
                RecipeTraceEntry::from_live_trace(&entry)
                    .summary_detail
                    .as_deref(),
                Some(full),
                "the persisted form carries the full text on both arms"
            );
            assert_eq!(
                TraceEntryView::from(&entry).summary_detail.as_deref(),
                Some(full),
                "the wire form carries the full text on both arms"
            );
        }
    }

    /// Pre-#1610 records carry no `failure_detail` key (issue #1610): the
    /// field degrades to absent on deserialize -- zero migration -- and the
    /// key is absent on the wire when unset, so old recipe.json files stay
    /// byte-compatible.
    #[test]
    fn failure_detail_degrades_absent_on_pre_1610_records() {
        let legacy = serde_json::json!({
            "name": "explore",
            "operation_kind": "read",
            "summary": "SELECT 1",
            "success": false,
            "result_excerpt": "no such table"
        });
        let entry: RecipeTraceEntry =
            serde_json::from_value(legacy).expect("a pre-#1610 record deserializes");
        assert_eq!(entry.failure_detail, None, "absent key degrades to None");
        let wire = serde_json::to_value(&entry).expect("re-serializes");
        assert!(
            wire.get("failure_detail").is_none(),
            "the unset field stays off the wire"
        );
    }

    /// The nested sub-trace projection (ADR-0117 Decision 6, issue #934): a
    /// delegation entry's sub-rounds ride BOTH reductions under the SAME slim
    /// projection the main rounds take -- a successful sub-call's excerpt is
    /// emptied, a failed sub-call keeps its bounded message -- so the
    /// persisted recipe, the IPC view, and the live event carry the sub-trace
    /// identically. An entry with no sub-trace projects it as absent (None,
    /// never an empty placeholder -- the round convention).
    #[test]
    fn sub_trace_projects_through_both_reductions() {
        let sub_round = LoopRound {
            thinking: Some(ThinkingTrace {
                duration_ms: 12,
                text: "child thinking".into(),
            }),
            text: Some("child prose".into()),
            calls: vec![
                TraceEntry::succeeded(
                    "tu_c1",
                    "explore",
                    OperationKind::Read,
                    "SELECT 2",
                    "leaky payload",
                ),
                TraceEntry::failed(
                    "tu_c2",
                    "materialize",
                    OperationKind::Write,
                    "SELECT 3",
                    "no such table",
                ),
            ],
        };
        let delegation = TraceEntry {
            summary_detail: None,
            tool_use_id: "tu_d".into(),
            name: "analyst".into(),
            operation_kind: OperationKind::Execute,
            summary: "clean the sheet".into(),
            success: true,
            output_truncated: false,
            result_excerpt: "done".into(),
            failure_detail: None,
            lines_added: None,
            lines_removed: None,
            replacements: None,
            sub_trace: Some(vec![sub_round]),
        };

        let persisted = RecipeTraceEntry::from_live_trace(&delegation);
        let rounds = persisted.sub_rounds.expect("sub-rounds persist");
        assert_eq!(rounds.len(), 1);
        let round = &rounds[0];
        assert_eq!(round.text.as_deref(), Some("child prose"));
        assert!(
            round.calls[0].success && round.calls[0].result_excerpt.is_empty(),
            "a successful sub-call's payload drops (the main-round slim projection)"
        );
        assert!(!round.calls[1].success);
        assert_eq!(round.calls[1].result_excerpt, "no such table");

        let view = TraceEntryView::from(&delegation);
        let v_rounds = view.sub_rounds.expect("sub-rounds cross IPC");
        assert_eq!(v_rounds.len(), 1);
        assert_eq!(v_rounds[0].calls[1].result_excerpt, "no such table");

        // No sub-trace -> absent on both projections.
        let plain = TraceEntry::succeeded("tu_p", "explore", OperationKind::Read, "SELECT 1", "x");
        assert!(RecipeTraceEntry::from_live_trace(&plain)
            .sub_rounds
            .is_none());
        assert!(TraceEntryView::from(&plain).sub_rounds.is_none());
    }
}
