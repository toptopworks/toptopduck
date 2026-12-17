//! Source/skill lifecycle events and the unified conversation timeline (issue
//! #38, ADR-0040). A source or skill lifecycle event is a user-driven mutation
//! of the working set's membership -- or, since ADR-0110, an agent-driven
//! skill activation -- first-class in the thread, never a turn: it
//! never enters the LLM turn window, never occupies an N=20 slot, and never
//! advances result_N.

use serde::{Deserialize, Serialize};

use super::turn::TurnRecord;
use super::SourceRef;

/// Which kind of source lifecycle mutation produced an event (ADR-0040/0025).
/// Mirrors the Rust enum as a bare variant string across IPC (like
/// [`TextKind`]). `Added` lands on every ingest; `Deleted` on a remove (issue
/// #38); `Replaced` on a re-upload under an existing reference name (issue
/// #41, ADR-0025 -- the name stays but the snapshot is swapped). A future
/// kind that invalidates results must also gain its arm on
/// [`StaleReason`](crate::model::StaleReason) by hand -- the two enums are
/// independent since issue #1712 (a discard is not a source event), so no
/// derivation joins them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceLifecycleKind {
    /// A source Dataset entered the working set (ADR-0022). Appended by every
    /// ingest path after the snapshot is attached and registered.
    Added,
    /// A source Dataset left the working set (issue #38 remove path). The
    /// reference name is gone from the shared namespace; its snapshot is
    /// detached + file deleted.
    Deleted,
    /// A source Dataset's backing snapshot was swapped under the same reference
    /// name (ADR-0025, issue #41): a fresh re-upload takes over the name, the
    /// old snapshot is discarded, dependent result_N cascade stale, and this
    /// event lands in the timeline. Unlike `Deleted` the reference name stays
    /// (still queryable, now resolving to new data).
    Replaced,
}

/// A source lifecycle event (ADR-0040): first-class in the thread, never a turn.
/// Carries the reference name (stable identity, the same key SQL / the recipe
/// chain uses) and the display label (readable, captured at event time so the
/// thread can still render "删除了「Orders」" after the descriptor is gone).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLifecycleEvent {
    pub kind: SourceLifecycleKind,
    pub reference_name: String,
    pub display_name: String,
    /// The source's full specification at event time (ADR-0163 D3/D8): the
    /// new source for `Added`, the taking-over source for `Replaced`, and the
    /// last spec for `Deleted`. Lets a future branch rebuild the source set at
    /// any historical turn after the descriptor is gone or swapped. The v8
    /// writer always fills `Some`; pre-v8 migrated events honest-degrade to
    /// `None` (omitted on the wire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceRef>,
}

/// A result-discard event (ADR-0163 D3/D8, ADR-0158): appended to the
/// transcript when the user discards a materialized result, occupying a `seq`
/// so the invalidation's causal position is recorded. Non-rendered (like
/// [`SharedAttachEvent`]): it crosses IPC so the projection stays total, but
/// no thread row renders and it never affects the replay chain or the LLM
/// window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardEvent {
    /// The discarded result's reference name (`result_N`).
    pub reference_name: String,
    /// The result's display label at discard time -- the same wording the
    /// cascade's [`StaleAnchor`](crate::model::StaleAnchor) captures.
    pub display_name: String,
}

/// Which kind of skill lifecycle mutation produced an event (ADR-0086, issue
/// #363; ADR-0110, issue #698). The lifecycle is a straight-line machine of
/// three transitions -- Mount, Activate, Unmount -- with unmount as the sole
/// exit: a skill is Mounted into the session's mounted (discoverable) set,
/// MAY be Activated from it into the persistent activated subset (activated
/// set ⊆ mounted set), and is Unmounted out of both in one cascade. A skill
/// CONTENT change is NOT a lifecycle
/// event -- it is captured per-turn by each
/// [`crate::model::SkillProvenance`]'s `content_hash`, so the
/// timeline stays free of content churn (only membership changes are events).
/// Mirrors the spec's three-kind identity (Mount/Unmount/Activate); the
/// frontend narrows on the bare variant string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SkillLifecycleKind {
    /// A skill entered the session's mounted set. Subsequent turns assemble
    /// with this skill's metadata until it is Unmounted or the session ends;
    /// its body awaits Activation (ADR-0110 Decision 1).
    Mount,
    /// A skill left the session's mounted set -- and, by cascade, the
    /// activated subset (an unmount is the SOLE exit for an activation;
    /// ADR-0110 Decision 4). Subsequent turns no longer assemble with it;
    /// the Unmount event itself stays in the timeline for audit (both sets
    /// are folded from the full event sequence).
    Unmount,
    /// A mounted skill was promoted into the session's activated subset
    /// (ADR-0110 Decision 2): its body is persistently injected on every
    /// subsequent turn until an Unmount cascades it out. Carries the
    /// initiation actor ([`SkillLifecycleEvent::actor`]).
    Activate,
}

/// Who initiated a skill action (ADR-0110 Decision 4; dual-rolled by
/// ADR-0119 as the invocation record's actor). Pre-v7 lifecycle events:
/// mount / unmount are user-only; activation was user- or agent-initiated
/// (issue #698 recorded only the user actor; the agent channel rode
/// #701). v7 invocation records: the user actor is the submit-time picker
/// materialization (ADR-0112 calibrated by ADR-0119), the agent actor is
/// the `invoke_skill` gateway meta-tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SkillLifecycleActor {
    User,
    Agent,
}

/// A skill lifecycle event (ADR-0086, issue #363; ADR-0110, issue #698):
/// first-class in the thread, never a turn. Carries only the spec `name`
/// (the skill's stable identity, equal to its directory name) plus, for an
/// `Activate`, the initiation actor -- the prompt fragment lives in the
/// registry and is looked up at assembly time, never snapshotted
/// into the timeline (a skill's content evolution is captured per-turn by
/// [`crate::model::SkillProvenance::content_hash`], not by
/// lifecycle events). Isomorphic to [`SourceLifecycleEvent`]: always visible,
/// occupies a timeline slot, but never enters the LLM window or advances
/// `result_N`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillLifecycleEvent {
    pub kind: SkillLifecycleKind,
    /// The skill's spec `name` (kebab-case identity, ADR-0086 Decision 2).
    pub name: String,
    /// The initiation actor, present IFF `kind` is `Activate` (mount /
    /// unmount are user-only by definition, so they carry None and serialize
    /// as JSON null -- the project's no-skip convention). `serde(default)`
    /// keeps v5 recipes (recorded before the field existed) deserializing:
    /// they contain no `Activate` events, so None is the honest value for
    /// every event they do carry.
    #[serde(default)]
    pub actor: Option<SkillLifecycleActor>,
}

/// One entry of the unified conversation timeline (ADR-0040 / ADR-0086): either
/// a Turn (question + outcome, ADR-0028/0039), a source lifecycle event, or a
/// skill lifecycle event. All three occupy a timeline slot in the data; only
/// the Turn variant enters the LLM turn window, and the frontend renders rows
/// for turns and source events only -- a legacy skill event from a migrated
/// pre-v7 file persists in the data unseen (ADR-0119 Decision 2). Adjacently-tagged
/// (`#[serde(tag = "entry", content = "data")]`) so the frontend narrows on
/// `entry` uniformly. The conversation() command returns `Vec<ThreadEntry>`; the
/// window assembler receives only the turns (filtered by the session before
/// assembly), so source and skill events never reach the provider payload.
// A deliberately un-boxed Turn arm (the same stance as TimelineEntry): the
// record grew with the artifact manifest (ADR-0124) past the variant-size
// lint, but the thread holds one entry per turn and serialization moves it
// once per conversation read -- boxing would churn every match site for no
// measurable win.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "entry", content = "data")]
pub enum ThreadEntry {
    Turn(TurnRecord),
    Source(SourceLifecycleEvent),
    Skill(SkillLifecycleEvent),
    /// A workspace shared dataset attached lazily mid-session (ADR-0141 D9).
    /// Recipe-round-trip only: it crosses IPC so the projection stays total,
    /// but the thread renders no row for it (the attach is agent-triggered,
    /// not a user lifecycle action -- the same no-row posture as the
    /// pre-v7 skill events).
    SharedAttach(SharedAttachEvent),
    /// A user result-discard event (ADR-0163 D3/D8): same non-rendered posture
    /// as [`Self::SharedAttach`] -- crosses IPC so the projection stays total,
    /// renders no thread row, never enters the LLM window or the replay chain.
    Discard(DiscardEvent),
}

/// A workspace shared dataset's attach record (ADR-0141 D9): first-class in
/// the recipe's history so resume can restore the attach BEFORE replay -- the
/// replayed SQL names the attach, and a restored session must answer to the
/// same name. The triple is complete: 挂名 (what SQL references), the manifest
/// entry's own name (the workspace vocabulary, which the attach name may
/// diverge from under de-conflict), and the fingerprint at attach time (the
/// resume freshness check -- a match re-attaches, a miss or a gone entry
/// turns the name stale).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedAttachEvent {
    /// The session-side attach name SQL references (卡片名恒等于挂名, D3).
    pub reference_name: String,
    /// The manifest entry's own reference name (D6's shared vocabulary).
    pub entry_name: String,
    /// The manifest fingerprint at attach time (the store key, D2).
    pub fingerprint: String,
}

/// Why a source removal was rejected (issue #38/#1712). `NotFound` is the
/// unknown-name refusal; `Materialized` refuses the source-removal path for a
/// result (issue #1712): a result is discarded, not removed, and removing its
/// descriptor would orphan the physical table beyond GC's reach. Removal is
/// otherwise a plain management action (ADR-0158) -- dependent results never
/// block it (the stale cascade marks them stale, ADR-0013/0040), and no stored
/// current-source pointer exists to protect.
/// Crosses IPC as this serde struct, wrapped in
/// [`SessionError::RemoveSource`](crate::session::store::SessionError) (issue
/// #121); the frontend narrows on `kind` and renders a locale message, so the
/// hand-written `Display` below is Rust-log-only -- NOT the IPC contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum RemoveSourceError {
    /// No dataset carries the given reference name.
    NotFound(String),
    /// The name is a materialized result; results are discarded, not removed
    /// (issue #1712).
    Materialized(String),
}

impl std::fmt::Display for RemoveSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // Rust-log-only (issue #121): the IPC contract is the serde struct above
        // and the user wording lives in the frontend locale catalog, so these
        // English identifiers never reach the UI.
        match self {
            Self::NotFound(name) => write!(f, "dataset not found: {name}"),
            Self::Materialized(name) => {
                write!(
                    f,
                    "dataset is a materialized result, discard it instead: {name}"
                )
            }
        }
    }
}
impl std::error::Error for RemoveSourceError {}

/// Why a result discard was rejected (issue #1712). Mirrors the IPC shape of
/// [`RemoveSourceError`]: `NotFound` for an unknown name, `NotMaterialized`
/// for a source name (sources are removed, not discarded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum DiscardResultError {
    /// No dataset carries the given reference name.
    NotFound(String),
    /// The name is a source, not a materialized result; sources are removed.
    NotMaterialized(String),
}

impl std::fmt::Display for DiscardResultError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // Rust-log-only, like RemoveSourceError: the serde shape above is the
        // IPC contract; user wording lives in the frontend locale catalog.
        match self {
            Self::NotFound(name) => write!(f, "dataset not found: {name}"),
            Self::NotMaterialized(name) => {
                write!(f, "dataset is not a materialized result: {name}")
            }
        }
    }
}
impl std::error::Error for DiscardResultError {}
