//! Turn / result materialization / execution-trace types (issue #22/#23, query
//! loop). The ask -> outcome loop (PRD #1): a question goes in, the agent loop
//! runs tool calls (explore / materialize) on the session DuckDB, and promoted
//! rows land as a materialized result_N physical table (ADR-0003/0024/0077). The
//! ADR-0028 four-way outcome classification + the always-visible thread are the
//! stable contract.

use serde::{Deserialize, Serialize};

use super::dataset::DatasetDescriptor;
use crate::approval::OperationKind;
use crate::SessionId;

/// Which kind of textual response a turn produced (ADR-0009 textual branch,
/// evolved by ADR-0077/0081): a plain agent answer, a disambiguation question
/// (ADR-0018), or an out-of-scope refusal (ADR-0017). The frontend renders the
/// kinds distinctly so a user can tell an answer from "answer me this" from
/// "I won't do that".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextKind {
    /// A plain agent answer (ADR-0077/0081): the runtime's terminal text reply
    /// on a turn that promoted no result. The native tool-calling contract
    /// carries no structural clarify/refuse marker -- an honest answer, a
    /// clarification question, and a default-skillset boundary refusal
    /// (ADR-0079) all ride this kind; the body text itself carries which.
    Agent,
    /// A disambiguation / clarification question (ADR-0018): the provider could
    /// not confidently infer the intent and asks back rather than guess.
    /// Emitted only by the legacy single-SQL contract (ADR-0009), whose JSON
    /// reply names the kind explicitly; the tool-calling path maps every
    /// terminal text to [`Self::Agent`].
    Clarify,
    /// An out-of-scope refusal (ADR-0017): the request is outside v1's SQL-only
    /// capability boundary; the provider refuses honestly instead of faking.
    /// Legacy single-SQL contract only, like [`Self::Clarify`].
    Refuse,
}

/// One chart kind in the v1 whitelist (ADR-0016): the closed set a provider viz
/// may target -- table / bar / line / scatter / area / pie. A kind the LLM
/// returns outside this set fails to deserialize at the contract boundary and
/// is retried like any malformed reply (ADR-0028); a Vega-Lite `mark` outside
/// this set (a whitelisted kind whose spec nonetheless draws a non-whitelisted
/// chart) degrades to a table in the frontend (ADR-0033).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartKind {
    Table,
    Bar,
    Line,
    Scatter,
    Area,
    Pie,
}

/// A provider-emitted viz spec (ADR-0016/0033): one chart kind from the v1
/// whitelist plus the Vega-Lite JSON that renders it. The frontend renders
/// `spec` via Vega-Embed; a malformed spec, a non-whitelisted mark, or a
/// rendering failure degrades to the underlying table with a disclosure
/// (ADR-0033 -- silent degradation is a silent lie). `kind` is the provider's
/// structured intent; `spec` is the opaque Vega-Lite JSON carried verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VizSpec {
    pub kind: ChartKind,
    /// Vega-Lite JSON spec, rendered by Vega-Embed in the frontend (ADR-0016).
    pub spec: String,
}

/// Why a turn failed (ADR-0028 outcome C). Replaces the former free-text
/// `reason: String`: the failure kind crosses IPC as this serde struct, nested
/// under [`TurnOutcome::Failed`], and the frontend narrows on `kind` to render a
/// locale message -- so the hand-written `Display` below is Rust-log-only and
/// feeds the LLM window payload (a text consumer), NOT the frontend IPC
/// contract (issue #125, ADR-0052 locale switching). Mirrored by `TurnFailure`
/// in src/types.ts and reused by [`crate::persistence::recipe::RecipeOutcome::Failed`]
/// so the kind survives save/resume -- a resumed failure renders with the same
/// locale message it had live, not a flattened string.
///
/// `detail` (Execute / Resource / Runtime / InvalidConfig) is a technical, engine-level
/// explanation that rides the frontend's collapsed "Technical details" fold,
/// never the primary message (ADR-0029: the detail is a DuckDB / engine
/// string, audited to carry no API key). `StaleReference` carries the dead
/// reference name so the locale template can name it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum TurnFailure {
    /// An execution-level failure (ADR-0028, calibrated by ADR-0077/0081):
    /// the agent loop's step cap exhausted without the model converging
    /// (`detail` says so), or a transient provider fault surfaced after the
    /// adapter's own HTTP retry (the transport detail rides `detail`; blind
    /// retry is abolished). Rides the technical fold.
    Execute { detail: String },
    /// The external runtime's wiring or transport failed (issue #852): the
    /// CLI binary was not on PATH, the gateway could not bind / serve, the
    /// bridge binary was missing, or the ACP protocol layer rejected or
    /// dropped the exchange (`detail` says so). Split out of
    /// [`Self::Execute`] because these failures mostly strike before any
    /// query starts executing -- the primary wording points the user at the
    /// runtime, not the SQL. Rides the technical fold like Execute.
    Runtime { detail: String },
    /// An engine-level resource cap aborted the turn (ADR-0005 L3): memory
    /// ceiling, result-row ceiling, or a blocked filesystem function. NOT
    /// retried -- the same SQL hits the same wall. `detail` is the engine's cap
    /// explanation (technical); rides the fold.
    Resource { detail: String },
    /// No LLM provider is wired (ADR-0029 invariant 3): no API key is stored,
    /// the stored key was rejected (HTTP 401/403, ADR-0044), or -- in test/dev
    /// -- no provider at all. Permanent for the turn; the user must configure a
    /// key. Carries no data -- the locale message is self-contained.
    NotWired,
    /// No model to request (ADR-0154): the active profile pins no default
    /// model and the session holds no posture selection for its endpoint.
    /// Permanent for the turn; the user picks a model (the composer posture
    /// menu, or the profile's pinned default in Settings). Refused before
    /// any client is built, so nothing reaches the wire. Carries no data --
    /// the locale message is self-contained.
    NoModel,
    /// The provider's configuration is permanently invalid (issue #277): a
    /// non-http/https base_url (file:, data:, scheme-less) or another
    /// configuration fault retrying cannot fix. NOT retried -- the same config
    /// would fail identically. `detail` is the configuration diagnosis (e.g.
    /// "scheme `file` is not http/https"); rides the technical fold, like
    /// Execute / Resource.
    InvalidConfig { detail: String },
    /// The provider SQL referenced a stale result_N (ADR-0013 invariant 2,
    /// issue #40). NOT retried -- the same SQL would reference the same stale
    /// result. `reference_name` is the dead reference, interpolated into the
    /// locale template ("result_1 is stale").
    StaleReference { reference_name: String },
}

impl std::fmt::Display for TurnFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // Rust-log-only (issue #125): the IPC contract is the serde struct
        // above and the authoritative user wording lives in the frontend locale
        // catalog. These English identifiers feed the Rust log and the LLM
        // window payload (provider::ResponsePayload::Failed, a text consumer),
        // never the frontend render path -- so they never cross the Tauri IPC
        // to the webview.
        match self {
            Self::Execute { detail } => write!(f, "turn failed (budget exhausted): {detail}"),
            Self::Runtime { detail } => write!(f, "turn failed (external runtime): {detail}"),
            Self::Resource { detail } => write!(f, "turn aborted by resource cap: {detail}"),
            Self::NotWired => write!(f, "turn failed: no LLM provider wired"),
            Self::NoModel => write!(f, "turn failed: no model selected"),
            Self::InvalidConfig { detail } => {
                write!(f, "turn failed: invalid provider configuration: {detail}")
            }
            Self::StaleReference { reference_name } => {
                write!(f, "turn failed: stale reference {reference_name}")
            }
        }
    }
}
impl std::error::Error for TurnFailure {}

/// One working-set promotion (ADR-0022/0077, representation ADR-0084): the
/// dataset descriptor a `materialize` call registered, paired with the verbatim
/// SQL that produced it. The descriptor alone does not carry its SQL, and the
/// recipe's replayable chain reads the SQL here, so the two always travel
/// together. A result turn's outcome carries these in promotion order (one or
/// more); the chain tail is the turn's primary result -- a derived property,
/// never a stored field (see [`TurnOutcome::primary_promotion`]). Crosses IPC
/// nested under [`TurnOutcome::Materialized`] and is mirrored by
/// src/types/thread.ts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Promotion {
    /// The materialized result's descriptor (a Dataset like any source,
    /// ADR-0003): reference name, display name, columns, sample, row count.
    pub dataset: DatasetDescriptor,
    /// The verbatim SQL that produced this promotion (ADR-0009/0023): the
    /// recent-turn window ships it so the provider sees its own prior SQL, and
    /// the recipe's productive chain re-executes it on resume.
    pub sql: String,
}

/// One turn outcome (ADR-0028): one exhaustive four-way classification. A turn
/// always produces exactly one, regardless of whether it materialized a result
/// -- "no result" is itself a typed outcome, never a silent gap. The four kinds
/// share three invariants (always visible, always occupy a thread slot, never
/// advance result_N except Materialized); they differ only in recoverability.
///
/// Slice #23 widens #22's single Materialized variant to the full set. The
/// adjacently-tagged wire shape (`kind`/`data`) is pinned by tests/ipc_contract
/// and mirrored by src/types.ts -- adding a variant here requires the frontend
/// match to follow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum TurnOutcome {
    /// Outcome A -- a result turn (ADR-0077 "one or more promotions";
    /// representation ADR-0084): the agent loop materialized one or more
    /// result_N this turn. Carries the full promotion chain in promotion order
    /// (each a dataset descriptor + the verbatim SQL that produced it); the
    /// chain tail is the turn's primary result -- derived via
    /// [`TurnOutcome::primary_promotion`], never a stored field. Plus the
    /// agent loop's terminal text (`body`) and the provider's optional
    /// assumption note (ADR-0009) -- the latter surfaced as a correctable
    /// side note. This is the only outcome that advances result_N numbering
    /// (one number per promotion, in promotion order, ADR-0022).
    Materialized {
        /// The turn's promotions in promotion order (ADR-0022 monotonic
        /// numbering: result_1, result_2, ...). Non-empty for a result turn;
        /// the chain tail is the primary result the terminal answer references.
        promotions: Vec<Promotion>,
        /// The provider's optional viz spec (ADR-0016/0033): the LLM-decided
        /// chart to render over the primary result, or `None` for a plain table
        /// turn (the default -- a visual intent is required to emit one,
        /// ADR-0033). Carried verbatim to the frontend, which renders it or
        /// degrades to the table with a disclosure. `#[serde(default)]` keeps
        /// older IPC peers (from before #26) deserializing to `None`.
        #[serde(default)]
        viz: Option<VizSpec>,
        /// The agent loop's terminal text (#847): the turn's prose answer --
        /// a full markdown report that rides the same rendering pipeline as
        /// the Textual body. `#[serde(default)]` keeps wire payloads from
        /// older IPC peers (no `body` key) deserializing to `None`; turns
        /// persisted before #847 carry their terminal text in `assumption`
        /// and resume as `None` here via the recipe's own default.
        #[serde(default)]
        body: Option<String>,
        /// The provider's optional assumption note (ADR-0009): a one-line
        /// side note the user can correct. No live source emits one under the
        /// agent contract (#847) -- the field stays reserved for a future
        /// provider.
        assumption: Option<String>,
    },
    /// Outcome B -- a textual turn: the provider answered with text, not SQL --
    /// a disambiguation question (ADR-0018) or an out-of-scope refusal
    /// (ADR-0017). Carries which kind, the body text, and an optional
    /// assumption note (e.g. the method name behind a refusal). Occupies a
    /// thread slot but does NOT advance result_N.
    Textual {
        text_kind: TextKind,
        body: String,
        assumption: Option<String>,
    },
    /// Outcome C -- a failed turn: the agent loop's execution cap exhausted
    /// without convergence, a provider fault (not-wired / invalid-config /
    /// transient), an external-runtime wiring / transport fault (issue
    /// #852), or a replayed-chain failure on resume (ADR-0028, calibrated
    /// by ADR-0077/0081). Tool-level errors (SQL failure / stale reference)
    /// do NOT fail the turn on the live path -- they route back to the model
    /// for self-correction (ADR-0077). Carries the typed [`TurnFailure`] kind
    /// so the frontend renders a locale message by kind, never a backend
    /// Display string (issue #125). Occupies a thread slot but does NOT
    /// advance result_N.
    Failed(TurnFailure),
    /// Outcome D -- a cancelled turn (ADR-0021/0028): the user's stop /
    /// window close, or the no-progress watchdog kill (ADR-0115). The
    /// optional-reason newtype carries the presentation split (#883) without
    /// adding a fifth outcome primitive. A `null` `data` is the manual
    /// cancel; the key-less pre-#883 form (then a bare unit variant)
    /// deserializes as `None` via serde's missing-newtype-content path.
    /// Occupies a thread slot but does NOT advance result_N.
    Cancelled(Option<CancelledReason>),
}

impl TurnOutcome {
    /// The turn's primary promotion (ADR-0084): the chain tail -- the result
    /// the terminal answer references, by the loop's termination shape (the
    /// model materializes, then writes its terminal text about the last
    /// product). Derived, never stored: routing every "which result is THE
    /// answer" read through this single call site keeps "primary == last"
    /// consistent by construction, with no stored index that could disagree
    /// with the chain. `None` for a non-Materialized outcome.
    pub fn primary_promotion(&self) -> Option<&Promotion> {
        match self {
            TurnOutcome::Materialized { promotions, .. } => promotions.last(),
            _ => None,
        }
    }
}

/// Why a turn landed cancelled (#883). The no-progress watchdog kill
/// (ADR-0115) shares the cancelled landing with the user's own stop (ADR-0021:
/// cancel = whole-turn abort), but the two demand opposite user reactions --
/// retry-or-report vs. nothing -- so the reason rides the wire payload and the
/// presentation splits on it. `None` is the manual / close cancel and the
/// pre-#883 recorded shape. Default serde naming (the variant ident) keeps the
/// wire string stable for the hand-mirrored `src/types/thread.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CancelledReason {
    /// The no-progress watchdog fired (ADR-0115): generation stayed silent
    /// past the cap, so the turn was aborted system-side.
    NoProgress,
}

/// One skill recorded on a turn's provenance (ADR-0086, issue #363/#381): the
/// spec `name` (stable identity, equal to the directory name) + the SHA-256 of
/// the skill's `SKILL.md` bytes pinned at the name's last invocation of the
/// turn (ADR-0119). The hash is the
/// stale-degrade anchor -- the frontend drift-compares it against the
/// registry's current
/// [`SkillEntry::content_hash`](crate::skills::model::SkillEntry::content_hash)
/// and surfaces a "modified" drift badge on a mismatch (issue #381); an empty hash means no
/// baseline (a v3->v4 migration product, or the skill's `SKILL.md` was
/// unreadable at turn time), so the check never trips and a migrated recipe
/// never false-positives.
///
/// This is the IPC + persistence shared type --
/// [`crate::persistence::recipe`] re-uses it for its own (wider) provenance
/// struct, so the wire shape and the `recipe.json` shape stay byte-identical
/// (issue #381 lifts it from recipe to model so the IPC [`TurnRecord`] carries
/// it without forking a parallel type).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillProvenance {
    /// The skill's runtime `id` (ADR-0161 Decision 5) -- loose skills carry
    /// the bare spec name, plugin skills `plugin-slug:skill-name`. Renamed
    /// from the pre-plugin `name` key: `#[serde(alias)]` keeps every older
    /// `recipe.json` readable (the field always carried the same value for
    /// loose skills).
    #[serde(alias = "name")]
    pub id: String,
    /// SHA-256 hex of the `SKILL.md` bytes at the id's LAST invocation
    /// of the turn (submit time for a user invocation, call time for an
    /// agent's; a mid-turn re-invocation after an edit overwrites -- the
    /// final bytes are the drift anchor, and the full per-invocation audit
    /// rides the turn's invocation records), or the empty string when no
    /// baseline exists (v3->v4 migration output, or the file was unreadable
    /// at invocation -- never trips the drift check).
    pub content_hash: String,
}

/// Which runtime drove one turn (ADR-0101): the app's built-in loop, or an
/// external CLI adapter named by its stable id. This is the wire half of the
/// persisted pair ([`crate::persistence::recipe::RuntimeKind`] +
/// `adapter_id`): the thread renders it as a per-turn attribution marker
/// (issue #818); the LLM window never reads it (ADR-0101 Decision 3 --
/// the successor runtime needs no knowledge of its predecessor).
///
/// An `External` turn with `adapter_id: None` is a pre-extension recording
/// (serde default on the persisted side, no migration) -- rendered
/// silently: no marker, never a fabricated id (issue #818).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum TurnRuntime {
    BuiltIn,
    External {
        /// The stable `AdapterId` string of the CLI that drove the turn.
        adapter_id: Option<String>,
        /// The adapter's display name snapshotted at stamp time (issue
        /// #1351): the tombstone the attribution label falls back to when
        /// the registry no longer resolves the id (deleted or disabled).
        /// `None` on turns recorded before the field (the live name then
        /// wins, or the raw id renders).
        display_name: Option<String>,
    },
}

/// One skill invocation attached to a turn (ADR-0119, issue #983): the body
/// expanded once at the call site, pinned at invocation-time bytes. The unit
/// of "which skills shaped this turn" -- a turn's input record (isomorphic to
/// the question), never a standalone timeline slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInvocation {
    /// The skill's runtime `id` (ADR-0161 Decision 5) -- loose skills carry
    /// the bare spec name, plugin skills `plugin-slug:skill-name`. Renamed
    /// from the pre-plugin `name` key: `#[serde(alias)]` keeps every older
    /// `recipe.json` readable.
    #[serde(alias = "name")]
    pub id: String,
    /// The Markdown body after the frontmatter, pinned at invocation time
    /// (the `content_hash` honestly records which bytes were seen). Empty
    /// when the `SKILL.md` was unreadable at invocation (honest degrade --
    /// the record still lands so the name stays visible), or when a
    /// user-staged name was disabled on the enable axis at submit (the
    /// attempt lands, nothing enters the context, and the read gate keeps
    /// the files closed).
    pub body: String,
    /// Who initiated the invocation: the user (composer picker
    /// materialization, ADR-0112 channel) or the agent (the `invoke_skill`
    /// meta-tool).
    pub actor: crate::model::SkillLifecycleActor,
    /// The delegating sub-agent's name when the `invoke_skill` call rode a
    /// sub-agent's tool face (issue #985): the actor stays two-valued (the
    /// invocation semantics are the main face's), the name carries the
    /// attribution -- the parent window renders these records as name-only
    /// strips (never the body; the body entered the SUB-agent's context via
    /// its own tool result). `None` for user and main-agent invocations.
    /// Optional with serde default + skip: additive, no format_version bump.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_subagent: Option<String>,
    /// SHA-256 hex of the WHOLE `SKILL.md` bytes (frontmatter + body) at
    /// invocation time. Empty string when no baseline exists (unreadable at
    /// invocation).
    pub content_hash: String,
}

/// Per-turn provenance crossing IPC (issue #381, ADR-0101; calibrated by
/// ADR-0119): the skills INVOKED this turn -- the turn's invocation records'
/// id set (the drift badge tracks the bodies the model actually saw).
/// Empty for turns that invoked no skill under v7 semantics; turns
/// recorded before v7 keep the legacy activated-subset provenance they
/// were recorded with (pre-ADR-0119 semantics, hashes included -- the
/// drift badge still applies to them).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TurnProvenance {
    pub skills: Vec<SkillProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<TurnRuntime>,
}

/// One turn's execution timing facts (ADR-0164 Decision 7): the per-turn
/// companion to [`TurnUsage`], never folded into it (duration is an execution
/// fact, usage is a billing fact -- mixing them would pollute ADR-0129's
/// five-field invariant). Field semantics follow ADR-0164 Decision 2:
/// - `steps`: closed model round-trips (a round-trip that ended, including
///   failures / cancellations / max-tokens; matches the live
///   `Thinking.attempt` numbering). A turn with `steps == 0` records no
///   `TurnStats` at all (no model call -- `NoModel` / preflight refusals).
/// - `llm_ms`: round-trip start -> final `assistant/message` (failed /
///   cancelled round-trips with no message contribute nothing).
/// - `tool_ms`: post-approval-gate dispatch start -> result settled (approval
///   wait is excluded).
/// - `ttft_ms` / `ttft_steps`: time to first token (first non-empty
///   text/reasoning delta or tool-call fragment) over the round-trips that
///   produced one; their ratio is the TTFT average.
/// - `decode_ms` / `decode_tokens`: per-round-trip decode duration and output
///   tokens over the round-trips with a first token AND a reported usage;
///   their ratio is the session-accumulated output speed.
///
/// Absent on pre-#1836 turns and on channels that cannot measure it (serde
/// default, zero migration -- strictly additive, like `usage`/`occupancy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TurnStats {
    /// Closed model round-trips (the turn's step count).
    #[serde(default)]
    pub steps: u32,
    /// Model time: round-trip start -> final assistant message.
    #[serde(default)]
    pub llm_ms: u64,
    /// Tool execution time after the approval gate.
    #[serde(default)]
    pub tool_ms: u64,
    /// Cumulative time to first token, over `ttft_steps` round-trips.
    #[serde(default)]
    pub ttft_ms: u64,
    /// Round-trips that produced a first token (the TTFT denominator).
    #[serde(default)]
    pub ttft_steps: u32,
    /// Cumulative decode time, over the round-trips in `decode_tokens`.
    #[serde(default)]
    pub decode_ms: u64,
    /// Output tokens decoded inside `decode_ms` (the TPS numerator).
    #[serde(default)]
    pub decode_tokens: u64,
}

/// One entry in the conversation thread (ADR-0028/0039): the verbatim user
/// question paired with its outcome. Every turn appends exactly one -- always
/// visible, occupying a timeline slot -- regardless of whether the outcome
/// produced a result_N. Only [`TurnOutcome::Materialized`] advances result_N
/// numbering; the others occupy a slot but consume no number. The question is
/// the entry's label in the user's own words (ADR-0039: the step label is the
/// verbatim question, never an LLM-generated title).
///
/// The [`trace`](Self::trace) is the turn's collapsible execution substructure
/// (ADR-0078, issue #297; round-grouped by ADR-0103): the display view of the
/// turn's tool calls grouped one round per provider round-trip. The rail shows
/// the question + outcome always and expands the trace on demand. This is the
/// DISPLAY view -- bounded summaries + a failed-call excerpt only, the same
/// shape the recipe persists ([`crate::persistence::recipe::RecipeTraceRound`]);
/// the full in-memory call payloads never cross IPC, and the far window still
/// carries only the trace's summary (call count + failure summary), never the
/// entries verbatim. The window assembler reads [`Self::question`] +
/// [`Self::outcome`] alone, so the trace adds no LLM tokens. Empty for v1-era
/// migrated turns and zero-call turns; a pre-v5 turn's migrated flat trace
/// folds into one round (no prose, no thinking).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnRecord {
    pub question: String,
    pub outcome: TurnOutcome,
    pub trace: Vec<TraceRound>,
    /// The turn's skill provenance (issue #381; semantics per ADR-0119,
    /// issue #983): the name set of the turn's [`SkillInvocation`] records --
    /// the skills that shaped this turn -- each with its `content_hash` for
    /// drift comparison against the registry. Derived from
    /// [`Self::invocations`] at record time; empty for turns that invoked
    /// no skill under v7 semantics (turns recorded before v7 carry the
    /// legacy activated-subset provenance they were recorded with).
    pub provenance: TurnProvenance,
    /// The turn's skill invocation records (ADR-0119, issue #983): each
    /// skill invoked this turn -- by the user (submit-time materialization,
    /// ADR-0112 channel) or by the agent (the `invoke_skill` meta-tool) --
    /// with the body pinned at invocation time. Turn input, isomorphic to
    /// the question: rides the LLM window and persists on the recipe; the
    /// window renders the bodies ahead of the question, and a far-window
    /// (summary) turn wears them away with the same expiry semantics as the
    /// question itself. Empty for turns that invoked no skill and for turns
    /// recorded before v7.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invocations: Vec<SkillInvocation>,
    /// When the user submitted the question (Unix epoch ms, ADR-0103).
    /// `None` for turns recorded before v5 -- the frontend renders no
    /// timestamp rather than a synthetic one (honest degrade).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_at: Option<u64>,
    /// When the turn settled (its outcome landed, Unix epoch ms, ADR-0103).
    /// Same honest-degrade rule as [`Self::asked_at`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<u64>,
    /// The turn's delivered artifacts (ADR-0124, issue #1087): the merged
    /// dual-channel manifest -- the `present_files` tool's declared paths
    /// plus reply-text scan hits -- computed once at settle, frozen on the
    /// record. Entries carry absolute in-place paths; the
    /// first entry is the primary (declared order for a
    /// `present_files`-shaped manifest, first-seen order for a scan-only
    /// one). Empty for turns that delivered nothing and for turns recorded
    /// before the field existed (serde default). Display-only: never
    /// enters the LLM window (like [`Self::trace`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<TurnArtifact>,
    /// The turn's token usage (ADR-0129, issue #1270): the normalized
    /// aggregate + the built-in sub-agent subtotals. `None` for fail-closed
    /// turns (the channel reported no provider evidence) and for turns
    /// recorded before the field -- the display layer renders nothing for
    /// either (honest degrade, ADR-0129 Decision 3). Display-only: never
    /// enters the LLM window (like [`Self::trace`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::model::TurnUsage>,
    /// The turn's context-occupancy reading (ADR-0130): the last
    /// round-trip's context size (+ the window when the channel reported
    /// one). `None` for turns with no occupancy evidence and for turns
    /// recorded before the field (serde default) -- the composer ring
    /// renders nothing for either (honest degrade). Display-only, its own
    /// channel: never enters [`Self::usage`] or the LLM window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupancy: Option<crate::model::OccupancySnapshot>,
    /// The turn's execution timing facts (ADR-0164 Decision 7): `None` for
    /// turns that closed no model round-trip (preflight refusals / `NoModel`)
    /// and for turns recorded before the field (serde default -- zero
    /// migration). Display-only: never enters the LLM window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<TurnStats>,
}

/// One delivered artifact on a turn's manifest (ADR-0124, issue #1087):
/// an in-place absolute path (ADR-0137 Decision 6 -- nothing is copied;
/// a legacy manifest pointing into the per-session `artifacts/` directory
/// still serves unchanged), and its file name. The manifest's primary is DERIVED as the first entry
/// (no stored flag, #1090): `present_files` declarations keep their
/// declared order, a scan-only manifest's order is first-seen. File
/// existence is a runtime fact checked at render time; the manifest is
/// never rewritten.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnArtifact {
    /// Absolute in-place filesystem path.
    pub path: String,
    /// The entry's file name (display + external-open label).
    pub file_name: String,
}

/// One round of a turn's execution trace (ADR-0103, calibrating ADR-0078):
/// the thinking + connective prose + tool-call batch of ONE provider
/// round-trip. The round boundary is the provider reply that requested the
/// batch -- prose emitted alongside a terminal text reply is the outcome
/// body, not a round. Optional members are absent (not empty) when the
/// runtime offered no source for them: no thinking block, or a reply with
/// tool calls and no prose. A pre-v5 turn's migrated flat trace is a single
/// round carrying only its calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceRound {
    /// The round's model reasoning (ADR-0103 thinking substructure):
    /// duration + the raw thinking text, carried only when the runtime
    /// provides a thinking data source (built-in wiring per ADR-0095/0100
    /// posture; adapters per ADR-0094/0097). `None` = no data source or a
    /// runtime that does not expose one -- rendered without the thinking
    /// fold (honest degrade).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingTrace>,
    /// The round's connective prose (ADR-0078): text the model emitted
    /// alongside its tool-call batch, before the calls dispatched. Part of
    /// the conversational discourse, so it persists with the trace (never
    /// enters the far window verbatim). `None` when the reply carried tool
    /// calls and no text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The round's tool calls, dispatch order, in the same bounded display
    /// shape as the pre-grouping flat trace.
    pub calls: Vec<TraceEntryView>,
}

/// A round's persisted thinking block (ADR-0103): how long the model
/// reasoned plus its raw reasoning text. Plain data shared by the display
/// round and the persisted round -- unlike a tool call there is no
/// lossy projection between them (no `tool_use_id` to drop, no success
/// excerpt to empty), so one type serves both forms. The text carries no
/// length cap: it is process retrospect, and its cost governance is the
/// posture thought-level entry's concern (ADR-0095/0100), not the trace's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingTrace {
    /// Wall-clock thinking duration in milliseconds.
    pub duration_ms: u64,
    /// The raw thinking text, verbatim.
    pub text: String,
}

/// The display form of one execution-trace entry (ADR-0078, issue #297): what
/// the rail's expanded trace + the in-flight `turn-progress` tool-call events
/// carry. Field-for-field the persisted [`crate::persistence::recipe::
/// RecipeTraceEntry`] shape, so a live turn and its resumed reincarnation
/// render identically: a successful call's result payload is dropped at
/// capture (data-bearing; the `recipe.json` carries none of it, ADR-0036) while a
/// failed call carries its bounded error / denial message -- the cross-turn
/// failure retrospection anchor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEntryView {
    /// The call's id, present ONLY on a live delegation's completion
    /// (ADR-0135 Decision 2): the routing fact that pairs the completion
    /// with its started row where name+summary would mispair same-name
    /// parallel delegations. Never lands on the recorded trace or the
    /// recipe -- the projection mints nothing, so the persisted wire shape
    /// is unchanged (absent on this field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Tool name -- a built-in (`explore` / `materialize` / `describe` /
    /// `sample`) or an external MCP server's tool name.
    pub name: String,
    /// Operation badge (ADR-0083 read/write/execute/network) -- presentation
    /// only.
    pub operation_kind: OperationKind,
    /// Short argument summary (the SQL or reference_name), NOT the full args.
    pub summary: String,
    /// The FULL text behind a cut summary (issue #1636): the model's original
    /// argument, carried only when the summary cap actually cut it, bounded
    /// at the summary-detail cap (4KB, the failure-detail scale). Rides both
    /// success and failure arms. Absent when uncut, on the fallback arm, and
    /// on pre-#1636 records -- the render falls back to `summary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_detail: Option<String>,
    /// Whether the call succeeded. A tool-level error (incl. an approval
    /// denial) routes back to the agent (ADR-0077); the trace records it.
    pub success: bool,
    /// Bounded excerpt of a FAILED call's result (error / denial message);
    /// empty for a successful call -- the capped delegation report's
    /// truncation notice excepted (issue #1047).
    pub result_excerpt: String,
    /// The model-visible error text of a FAILED call (issue #1610), bounded
    /// at the failure-detail cap: the durable audit record the failure
    /// anchor renders in full, where `result_excerpt` keeps only the bounded
    /// head. Absent on every success entry and on every arm that produced no
    /// real text (a denial constant, a synthesized marker); absent on
    /// pre-#1610 records -- the render falls back to `result_excerpt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_detail: Option<String>,
    /// The landed line counts of a successful built-in write/edit (issue
    /// #1621): added = the lines the call wrote (`write`: the whole
    /// `content`; `edit`: `new_string`), removed = the displaced
    /// `old_string` lines (`None` on a `write` -- an overwrite's `+N`
    /// names the lines landed, not a diff). Absent on every failed /
    /// denied entry, every non-write call, and pre-#1621 records (serde
    /// degrade, zero migration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_added: Option<u64>,
    /// The removed-line half of the landed counts -- see
    /// [`Self::lines_added`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines_removed: Option<u64>,
    /// The edit's replacement count (issue #1621): how many sites
    /// `old_string` replaced (a count beyond 1 implies `replace_all`).
    /// Absent on a `write` and every non-write arm; same absent-on-wire
    /// posture as the counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacements: Option<u64>,
    /// The delegation report's FULL text (ADR-0135 Decision 3), present only
    /// on a live delegation's completion -- a display-face fact the slim
    /// projection does not persist (the recorded entry keeps its bounded
    /// excerpt); after resume only the excerpt exists. Same absent-on-wire
    /// posture as [`Self::id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
    /// The delegation entry's nested sub-trace (ADR-0117 Decision 6, issue
    /// #934): the sub-agent's rounds under the same slim projection the
    /// main trace takes. Absent for every ordinary call; the nesting is
    /// physically depth 1 (the sub-face excludes every delegation tool), so
    /// a nested entry never itself carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_rounds: Option<Vec<TraceRound>>,
}

/// One discrete progress event of an in-flight turn. ADR-0059 introduced the
/// `turn-progress` side channel with `Thinking` / `Querying` phase markers;
/// ADR-0078 (issue #297) calibrates it into a TOOL-CALL EVENT STREAM -- the
/// trace is the stream's persisted form, so the rail renders the in-flight
/// turn's trace progressively from the same events that later land on
/// [`TurnRecord::trace`]. `Thinking` survives as the one wait that is not a
/// tool call (the LLM round-trip); the retired `Querying` marker is superseded
/// by the `ToolCallStarted` / `ToolCallCompleted` pair around each dispatch.
/// The attempt number is the 1-based agent STEP (round-trip, ADR-0081), so a
/// multi-step trajectory reads "step N" honestly. Rides the side-channel
/// `turn-progress` event; does NOT enter the [`TurnOutcome`] contract payload.
///
/// Externally-tagged on the wire (`{"Thinking":{"attempt":1}}`) to mirror the
/// sibling [`crate::ResumeEvent`] resume-progress event shape.
/// `ToolCallCompleted` wraps a [`TraceEntryView`] verbatim (a newtype variant
/// serializes to the same flat object the struct fields would), so the
/// frontend appends the payload as its live trace entry with zero mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TurnPhase {
    /// About to call the provider (the LLM "thinking" wait). Fired once per
    /// step, after the loop-top cancel pre-check, right before
    /// `generate_tool_turn`.
    Thinking { attempt: u32 },
    /// A tool call passed the approval gate (ADR-0080) and is about to
    /// dispatch. Fired right before `analysis_tools::dispatch` -- AFTER the gate, so a
    /// gated call surfaces as an `approval-request` event first and only
    /// starts once allowed. The frontend renders the in-flight row (spinner);
    /// `summary` matches the approval card's so the two merge into one row.
    ToolCallStarted {
        /// The call's id, present only on a delegation row (ADR-0135
        /// Decision 2): the id minted at the delegation's execute entry,
        /// pairing the started row with its completion and its forwarded
        /// sub-events. Absent on an ordinary call -- those keep the
        /// name+summary pairing, the existing rule.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        name: String,
        operation_kind: OperationKind,
        summary: String,
        /// The FULL text behind a cut summary (issue #1636): carried at the
        /// started event too (the classification ran before dispatch), so a
        /// live row expands to the same text its completion will persist.
        /// Absent on an ordinary call whose summary was not cut.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary_detail: Option<String>,
        /// The delegation task's full text (ADR-0135 Decision 3), present
        /// only on a delegation row: the reader-facing task the trace's
        /// bounded summary stands in for while live. Absent on an ordinary
        /// call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// A tool call finished dispatch (or was denied at the gate): the trace
    /// entry exactly as it lands on [`TurnRecord::trace`]. Fired once per
    /// call, paired with its `ToolCallStarted` (a gate-denied call fires only
    /// this, with `success: false`). The excerpt follows the persisted shape
    /// -- empty on success, the bounded failure / denial message on failure.
    ToolCallCompleted(TraceEntryView),
    /// One streamed prose delta (ADR-0126): a fragment of the round's
    /// connective text or of the terminal answer, fired the moment it
    /// arrives off the runtime stream -- no merging, no windowing. Belongs
    /// to the CURRENT round (the round's `Thinking` wait has already
    /// arrived, so `live.step` is known); the round's seal is the batch's
    /// first `ToolCallStarted` -- a delta run that ends without one was the
    /// terminal answer, streaming live for the first time. An empty
    /// fragment emits nothing (the emission sites gate on payload).
    TextDelta { delta: String },
    /// One streamed thinking delta (issue #1658): a fragment of the
    /// round's reasoning text, fired the moment it arrives off the runtime
    /// stream -- the thinking counterpart of [`TextDelta`] (same pure
    /// increment, no merging). Belongs to the CURRENT round (its `Thinking`
    /// wait has already arrived, so `live.step` is known); the round's
    /// seal is the batch's first `ToolCallStarted` or the freeze's
    /// [`ThinkingCompleted`], which then overwrites the streamed text with
    /// the full block (idempotent settle). An empty fragment emits nothing
    /// (the emission sites gate on payload). Only source-bearing arms fire
    /// it (the built-in loop's reasoning deltas, the ACP thought chunks,
    /// and the claude-direct `thinking_delta` stream); the codex and
    /// gateway-external paths stay whole-block
    /// (honest degrade). Like `TextDelta`, filtered at the delegation
    /// sink -- the sub-agent's thinking rides the settle's `sub_rounds`.
    ThinkingDelta { delta: String },
    /// One round's thinking block completed (ADR-0103, issue #608): its
    /// duration and raw reasoning text, the live counterpart of
    /// [`ThinkingTrace`]. Fired after the round's `Thinking` wait and its
    /// [`TextDelta`] stream, before the batch's call events, only when the
    /// runtime exposes a thinking data source -- otherwise nothing fires
    /// and the frontend renders the round without a thinking fold (honest
    /// degrade).
    ThinkingCompleted { duration_ms: u64, text: String },
    /// One forwarded sub-event of a running delegation (ADR-0135 Decision 1):
    /// the sub-agent's event fold produced the inner phase; the tagged sink
    /// forwards it wrapped with the owning delegation's call id (Decision 2),
    /// so the frontend routes it into that delegation's live buffer --
    /// same-name parallel delegations included, which no name+order pairing
    /// could separate. Only the non-delta variants ever ride here:
    /// `TextDelta` and `ThinkingDelta` are filtered at the sink (the round
    /// prose and thinking go live only through the settle's `sub_rounds`).
    DelegationSubEvent {
        delegation_id: String,
        phase: Box<TurnPhase>,
    },
    /// The in-flight turn's boundary snapshot (ADR-0164 Decision 7): the
    /// current turn's complete accumulated [`TurnStats`] plus the latest
    /// optional [`TokenUsage`] and [`OccupancySnapshot`]. Fired ONLY at the
    /// boundaries -- round-trip settlement (`assistant/message` / a usage-
    /// bearing `assistant/attempt`) and each tool result settling (the
    /// claude channel defers the tool-result boundary to the next usage-
    /// bearing assistant frame, its tool_ms riding that snapshot) -- never
    /// per delta, so the frontend overlays an idempotent whole value and the
    /// turn-end refetch converges to the persisted record. A delegated turn's
    /// live usage is the main chain only; sub-agent usage folds in at settle
    /// via `TurnUsage::compose`.
    StatsSnapshot {
        stats: TurnStats,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<crate::model::TokenUsage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occupancy: Option<crate::model::OccupancySnapshot>,
    },
}

/// One `turn-progress` side-channel event (ADR-0059, issue #76). Wraps a
/// [`TurnPhase`] with the addressing `session_id` so a multi-session frontend
/// filters the global Tauri event broadcast down to the one SessionPane that
/// owns the turn (ADR-0056). `session_id` is the runtime id the `ask` command
/// received (a typed UUID), NOT the `recipe_path` [`crate::SessionMetadata`]
/// exposes. The field is required -- a phase without a session it belongs to is
/// not addressable, so the type makes the missing-id state unrepresentable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnProgress {
    pub session_id: SessionId,
    pub phase: TurnPhase,
}

/// One `session-named` side-channel event (issue #1353, calibrating ADR-0089
/// Decision 4): the turn-start auto-name push. Fires exactly once, when the
/// session's first question is accepted (before any runtime branch), so the
/// frontend updates the sidebar row + session header without waiting for the
/// turn's terminal state. `session_id` addressing mirrors [`TurnProgress`]
/// (ADR-0056); `name` is the landed bounded truncation, already visible on
/// the session when the event fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionNamedPayload {
    pub session_id: SessionId,
    pub name: String,
}

/// A shared live-phase emission face (issue #1242): the external turn's two
/// parallel threads -- the ACP engine driving its fold-layer emissions and
/// the gateway serve emitting its authoritative tool-call rows -- both feed
/// ONE caller-owned channel through a `&dyn` reference (the
/// `sink: &dyn ApprovalSink` shape, ADR-0085), so neither thread owns the
/// channel and the two emission families interleave on the same live rail.
pub trait TurnPhaseSink: Send + Sync {
    fn emit(&self, phase: TurnPhase);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR-0161 Decision 5: the runtime key is `id`. The pre-plugin
    /// `recipe.json` wrote `name` on both skill record types, so the rename
    /// carries `#[serde(alias = "name")]`: an old file reads through the
    /// alias, and a new write emits `id` only (one shape forward, no
    /// format_version bump).
    #[test]
    fn old_name_keys_read_as_id_and_new_writes_emit_id() {
        let old_invocation = serde_json::json!({
            "name": "sql-coach",
            "body": "Coach the SQL.\n",
            "actor": "Agent",
            "content_hash": "h",
        });
        let invocation: SkillInvocation =
            serde_json::from_value(old_invocation).expect("the old `name` key aliases to id");
        assert_eq!(invocation.id, "sql-coach");
        let written = serde_json::to_value(&invocation).expect("serialize");
        assert_eq!(written["id"], "sql-coach");
        assert!(written.get("name").is_none(), "new writes carry `id` only");

        let old_provenance = serde_json::json!({"name": "pdf-tools", "content_hash": "h"});
        let provenance: SkillProvenance =
            serde_json::from_value(old_provenance).expect("the old `name` key aliases to id");
        assert_eq!(provenance.id, "pdf-tools");
        let written = serde_json::to_value(&provenance).expect("serialize");
        assert_eq!(written["id"], "pdf-tools");
        assert!(written.get("name").is_none(), "new writes carry `id` only");
    }

    /// Issue #1658: the delta variant rides the externally-tagged wire form
    /// flat (`{"ThinkingDelta":{"delta":"…"}}`), the ADR-0126 `TextDelta`
    /// discipline -- a serde round-trip pins the IPC contract.
    #[test]
    fn thinking_delta_round_trips_through_serde() {
        let phase = TurnPhase::ThinkingDelta {
            delta: "frag".into(),
        };
        let v = serde_json::to_value(&phase).expect("serialize");
        assert_eq!(v, serde_json::json!({"ThinkingDelta": {"delta": "frag"}}));
        let back: TurnPhase = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, phase);
    }

    /// ADR-0164 Decision 7: the boundary snapshot variant rides the
    /// externally-tagged wire shape and round-trips through serde, absent
    /// optional members omitted.
    #[test]
    fn stats_snapshot_round_trips_through_serde() {
        let stats = TurnStats {
            steps: 2,
            llm_ms: 1200,
            tool_ms: 40,
            ttft_ms: 300,
            ttft_steps: 2,
            decode_ms: 500,
            decode_tokens: 90,
        };
        let phase = TurnPhase::StatsSnapshot {
            stats,
            usage: Some(crate::model::TokenUsage {
                input_tokens: 100,
                cache_read_tokens: 20,
                cache_write_tokens: 0,
                output_tokens: 40,
                reasoning_tokens: None,
            }),
            occupancy: Some(crate::model::OccupancySnapshot {
                tokens: 100,
                limit: Some(200_000),
                breakdown: None,
            }),
        };
        let v = serde_json::to_value(&phase).expect("serialize");
        assert_eq!(
            v,
            serde_json::json!({
                "StatsSnapshot": {
                    "stats": {
                        "steps": 2,
                        "llm_ms": 1200,
                        "tool_ms": 40,
                        "ttft_ms": 300,
                        "ttft_steps": 2,
                        "decode_ms": 500,
                        "decode_tokens": 90
                    },
                    "usage": {
                        "input_tokens": 100,
                        "cache_read_tokens": 20,
                        "cache_write_tokens": 0,
                        "output_tokens": 40
                    },
                    "occupancy": {"tokens": 100, "limit": 200000}
                }
            })
        );
        let back: TurnPhase = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, phase);

        let bare = TurnPhase::StatsSnapshot {
            stats: TurnStats::default(),
            usage: None,
            occupancy: None,
        };
        let v = serde_json::to_value(&bare).expect("serialize");
        assert!(v["StatsSnapshot"].get("usage").is_none());
        assert!(v["StatsSnapshot"].get("occupancy").is_none());
    }

    /// ADR-0164 Decision 7: `TurnRecord.stats` is absent from pre-field
    /// records (opens as `None`, zero migration) and omitted on write when
    /// absent; a measured turn round-trips verbatim.
    #[test]
    fn turn_record_stats_round_trips_and_old_records_open_without_it() {
        let base = serde_json::json!({
            "question": "q",
            "outcome": {"kind": "Cancelled", "data": null},
            "trace": [],
            "provenance": {"skills": []}
        });
        let old: TurnRecord = serde_json::from_value(base.clone()).expect("old record opens");
        assert_eq!(old.stats, None, "honest absent, no backfill");
        let written = serde_json::to_value(&old).expect("serialize");
        assert!(written.get("stats").is_none(), "absent stats omits the key");

        let mut measured = old.clone();
        measured.stats = Some(TurnStats {
            steps: 3,
            llm_ms: 900,
            tool_ms: 120,
            ttft_ms: 150,
            ttft_steps: 3,
            decode_ms: 400,
            decode_tokens: 64,
        });
        let v = serde_json::to_value(&measured).expect("serialize");
        assert_eq!(
            v["stats"],
            serde_json::json!({
                "steps": 3,
                "llm_ms": 900,
                "tool_ms": 120,
                "ttft_ms": 150,
                "ttft_steps": 3,
                "decode_ms": 400,
                "decode_tokens": 64
            })
        );
        let back: TurnRecord = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, measured);
    }
}
