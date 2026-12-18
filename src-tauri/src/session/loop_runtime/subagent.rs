//! The named delegation tool family's execution (issue #933, ADR-0117):
//! each enabled agent definition becomes one [`DynamicTool`] on the main
//! loop's face whose callback runs a SUB-AGENT -- a nested rig agent built
//! from the definition's preamble (+ assembly-time skill injections) over
//! the subtracted tool face (see [`crate::agents::delegation`]) -- and
//! feeds the sub-agent's final report back to the main model as the tool's
//! text result.
//!
//! Failure honesty (ADR-0117 Decision 5): a sub-agent that exhausts its
//! step cap or faults at the provider returns an explicit failure TEXT
//! through the tool result -- the main turn keeps running, and any
//! `result_N` the sub-agent promoted before dying stays promoted. Loop
//! detection is the one arm that escalates past this vocabulary: a
//! nudge-ignoring repeat aborts the MAIN turn as its budget protection
//! (see the Loop-detection paragraph below), everything else stays
//! tool-level. The callback always resolves `Ok` (the gateway
//! adapter's stance): rig's fail-fast error channel stays structurally
//! unreachable, so a sub-agent failure can never escalate into a turn
//! termination by accident. Cancellation is forwarded, not mapped -- the
//! sub-agent's watcher hook reads the SAME token / shared state, so a user
//! cancel stops the sub-agent at its next checkpoint and the main loop
//! lands the turn as Cancelled exactly as it would without delegation; a
//! cancel that lands mid-call instead drops the delegation's future tree,
//! and the run's abandonment guard collects and lands the cancelled entry
//! before the drop finishes (PR #946 review Important 3) -- either way the
//! sub-agent's completed calls stay under the delegation entry.
//!
//! Budget accounting: one delegation call = one main-loop step (rig counts
//! the tool call itself; the sub-agent's internal rounds never touch the
//! main cap), the sub-agent's internal cap is
//! [`SUBAGENT_STEP_CAP`], and the same-batch width cap
//! ([`DELEGATION_BATCH_CAP`]) refuses the 9th delegation of one
//! model-turn's batch with an explicit error text. rig's executor runs a
//! batch's calls under `tool_concurrency = 1` (the pinned ordering
//! guarantee), so "same batch" counts by execution order with the counter
//! reset at every turn-boundary usage record -- the committed calls of a
//! batch all arrive before the first one executes.
//!
//! Loop-detection status quo: a sub-agent's repeated identical calls
//! screen through the SHARED dispatch seam's identical-arguments detector
//! -- the steer text feeds back into the sub-agent for self-correction
//! (ADR-0028), and only a sub-agent that ignores the nudge and keeps
//! repeating aborts, as the main turn's budget protection (an honest
//! Transient), not as a sub-agent terminal channel. The sub-agent's own
//! budget terminations (step cap, provider fault) are the failure arms
//! that feed back as tool text.
//!
//! Trace + phases: the delegation call lands its own trace entry through
//! the same record-before-send discipline the dispatch server applies
//! (entry queued and counted on the MAIN completion channel before the
//! result crosses -- the delegation's result event surfaces on the MAIN
//! stream, so the main fold stays the channel's one consumer and the
//! order pairing stays exact), and the live rail sees the same
//! `ToolCallStarted` / `ToolCallCompleted` pair every dispatched call
//! fires. The sub-agent's own rounds hang under that entry as the NESTED
//! SUB-TRACE (ADR-0117 Decision 6, issue #934): its executed calls record
//! onto the sub-agent's PRIVATE completion channel, the run's local fold
//! drains it, and the fold's rounds ride the report onto the entry --
//! projected through the same slim projection the main rounds take, never
//! onto the main trace as flat rows. Their promotions ride the shared
//! promotion list.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use futures::StreamExt;
use rig_agent::agent::{AgentBuilder, StreamingError, StreamingPromptRequest};
use rig_agent::tool::DynamicTool;
use std::future::IntoFuture;

use crate::agents::delegation::{
    subagent_preamble, subagent_tool_face, DelegationSpec, DELEGATION_BATCH_CAP, SUBAGENT_STEP_CAP,
};
use crate::approval::OperationKind;
use crate::cancel::CancelToken;
use crate::contracts::loop_contract::{
    retain_landed_rounds, truncate_trace_excerpt, LoopRound, Termination, TraceEntry,
    TRACE_EXCERPT_MAX,
};
use crate::contracts::progress::ProgressClock;
use crate::model::TurnPhase;
use crate::provider::tool_calling::ToolDefinition;
use crate::util::is_latched;

use super::adapter::{emit_phase, next_call_id, DispatchRequest, PhaseSink, SharedTurnState};
use super::cancel::CancelWatcher;
use super::invalid_tool::InvalidToolSkipper;
use super::truncation;
use super::EventFold;

/// Everything a delegation callback needs to run its sub-agent, shared by
/// every tool of the family (one per turn): the same model handle the main
/// loop runs (ADR-0117 Decision 2 -- no model axis; the sub-agent reuses
/// the active profile's model and the turn's thought-level posture), the
/// shared dispatch channel + turn state (identical-by-construction
/// approval / audit / promotion), and the turn's execution inputs.
pub(crate) struct SubagentCtx {
    pub(crate) model: rig_agent::agent::ModelHandle,
    pub(crate) state: Arc<SharedTurnState>,
    pub(crate) dispatch: mpsc::Sender<DispatchRequest>,
    pub(crate) phases: PhaseSink,
    pub(crate) clock: Option<Arc<ProgressClock>>,
    pub(crate) token: Arc<CancelToken>,
    /// The live face's protocol + the turn's thought level, re-rendered
    /// onto the sub-agent's requests (the same posture the main loop
    /// stamps -- a sub-agent thinks exactly as its parent does).
    pub(crate) protocol: Option<crate::model::Protocol>,
    pub(crate) thought_level: Option<String>,
    pub(crate) max_tokens: u64,
    /// The #1001 cap stamp's PRESENCE (issue #1044): the sub-agent
    /// inherits the stamped cap VALUE through `max_tokens`, but the
    /// truncation re-attribution keys on the stamp's presence -- the
    /// bridged face's assembled default is not a #1001 cap, and its
    /// EOF-family faults keep the verbatim detail (#669).
    pub(crate) cap_stamped: bool,
    /// The subtracted face (ADR-0117 Decision 4, calibrated by ADR-0145),
    /// precomputed once per turn: the turn's tool table minus every
    /// delegation tool. `invoke_skill` and `read_skill_file` survive with
    /// it (issue #985) -- a sub-agent self-serves skills under the same
    /// machine-level enable axis as the main face, its `invoke_skill`
    /// dispatches landing on the parent turn's pending invocation records.
    pub(crate) sub_face: Vec<ToolDefinition>,
    /// The discovery-snapshot index block (issue #985), rendered once per
    /// turn from the same fragments the main face's system prompt carries:
    /// appended to every sub-agent's preamble at assembly, so a sub-agent
    /// knows which skills it can invoke. Empty for a zero-skill session --
    /// nothing appends, no standing cost.
    pub(crate) skill_index: String,
}

/// Build one named delegation tool (ADR-0117 Decision 1): tool name =
/// definition name, description = the spec's routing description, single
/// `prompt` parameter. The callback consults `batch` (the current
/// model-turn's delegation count, reset by the driver at each turn
/// boundary) before running anything.
pub(crate) fn delegation_dynamic_tool(
    spec: DelegationSpec,
    batch: Arc<AtomicUsize>,
    ctx: Arc<SubagentCtx>,
) -> DynamicTool {
    let name = spec.name.clone();
    let definition = spec.tool_definition();
    DynamicTool::new(
        definition.name,
        definition.description,
        definition.input_schema,
        move |_context, args| {
            let spec = spec.clone();
            let name = name.clone();
            let batch = Arc::clone(&batch);
            let ctx = Arc::clone(&ctx);
            Box::pin(async move {
                // The delegation's call id, minted at the execute entry
                // (ADR-0135 Decision 2): one identity for the started
                // phase, every forwarded sub-event, and the landed entry --
                // same-name parallel delegations route on it, never on a
                // name+order pairing. The refusal arms mint-and-land the
                // same way (the id exists even when nothing live rides it).
                let delegation_id = next_call_id();
                // A missing, non-string, or blank prompt is refused up
                // front (#944 review Advisory A): the schema says
                // required, but providers do not enforce schemas against a
                // misbehaving model, and a sub-agent run on an empty task
                // spends up to a full step budget for nothing. The refusal
                // rides the same failed-row shape the batch cap uses.
                let task = match args.get("prompt").and_then(serde_json::Value::as_str) {
                    Some(task) if !task.trim().is_empty() => task.to_string(),
                    _ => {
                        let refusal = "delegation refused: no task prompt was provided".to_string();
                        land_delegation_entry(
                            &ctx,
                            &delegation_id,
                            &name,
                            "",
                            &refusal,
                            false,
                            false,
                            Vec::new(),
                        );
                        return Ok(rig_agent::tool::ToolOutput::text(refusal));
                    }
                };
                // The batch width cap (ADR-0117 Decision 5): the count is
                // per model-turn (the driver resets it at each turn's usage
                // record, which precedes the batch's committed calls and --
                // under the pinned sequential execution -- their callbacks).
                // A refused delegation lands its entry like the dispatch
                // server's loop-detector refusal: honest failed row, no
                // phase pair (the call never ran).
                let batch_index = batch.fetch_add(1, Ordering::SeqCst);
                if batch_index >= DELEGATION_BATCH_CAP {
                    let refusal = format!(
                        "delegation refused: this batch already carries \
                         {DELEGATION_BATCH_CAP} delegations (the cap); defer the task to a \
                         later batch or narrow the delegation"
                    );
                    land_delegation_entry(
                        &ctx,
                        &delegation_id,
                        &name,
                        &task,
                        &refusal,
                        false,
                        false,
                        Vec::new(),
                    );
                    return Ok(rig_agent::tool::ToolOutput::text(refusal));
                }
                emit_phase(
                    &ctx.phases,
                    delegation_started_phase(&delegation_id, &name, &task),
                );
                let report = run_subagent(&spec, &task, &ctx, &delegation_id).await;
                let entry = land_delegation_entry(
                    &ctx,
                    &delegation_id,
                    &name,
                    &task,
                    &report.text,
                    report.success,
                    report.capped,
                    report.rounds,
                );
                let view = delegation_completed_view(
                    crate::model::TraceEntryView::from(&entry),
                    &delegation_id,
                    &report.text,
                );
                emit_phase(&ctx.phases, TurnPhase::ToolCallCompleted(view));
                Ok(rig_agent::tool::ToolOutput::text(report.text))
            })
        },
    )
}

/// A sub-agent run's terminal report: the text the main model reads plus
/// the success flag the trace entry records (a failed run keeps its
/// excerpt in the failed-entry shape), plus the run's round-grouped
/// trajectory -- the nested sub-trace (ADR-0117 Decision 6, issue #934)
/// that hangs under the delegation entry.
struct SubagentReport {
    text: String,
    /// The terminal report stopped at the output cap (issue #1047): the
    /// finish reason's own fact, read once where the marker is stamped --
    /// the landing keys the entry's `output_truncated` from this rather
    /// than re-deriving it from the text.
    capped: bool,
    success: bool,
    /// Every round the run's local fold accumulated, including entries the
    /// finish-time residual drain landed after a cancellation abandoned the
    /// event stream -- on EITHER cancel path: a checkpoint exit collects
    /// through `finish_run`, and a mid-call driver abandonment collects
    /// through the guard's Drop (PR #946 review Important 3) -- so a
    /// cancelled sub-agent's completed calls stay visible under the
    /// delegation entry instead of vanishing with the private channel
    /// (PR #944 review Advisory G).
    rounds: Vec<LoopRound>,
}

/// How the sub-agent's event stream ended, as the collection sees it: the
/// three honest exits plus the driver's abandonment (PR #946 review
/// Important 3 -- a token-requested cancel breaks the driver's biased
/// select and drops the whole tool-future tree while the delegation's
/// future is still pending; the guard's Drop is the only code that runs
/// then).
enum RunExit {
    /// The stream ended cleanly (with or without a final report).
    Done,
    /// The stream surfaced a structured error (the failure vocabulary).
    Failed(StreamingError),
    /// The driver dropped the future mid-run (a token-requested cancel).
    Abandoned,
}

/// The run's collection state, owned by the abandonment guard: the local
/// fold, the private channel, the promotions watermark, and the identity a
/// landed entry needs -- owned copies, no borrows, because its Drop runs
/// while the surrounding callback state is itself being torn down.
/// `armed` is the disarm flag: the normal path collects through the same
/// [`finish_run`] and disarms, so the Drop arm is exactly the abandoned
/// collection, nothing else.
struct SubagentRun {
    ctx: Arc<SubagentCtx>,
    /// The delegation's execute-entry id (ADR-0135 Decision 2): the
    /// abandonment Drop lands its cancelled entry under the same identity
    /// the started phase and every forwarded sub-event carried.
    delegation_id: String,
    name: String,
    task: String,
    channel: Arc<super::adapter::CompletionChannel>,
    promotions_before: usize,
    fold: EventFold,
    /// The driver's reader half of the finish-reason pair (issue #1044):
    /// read once the stream ends, to mark a Length-stopped final report.
    finish_record: truncation::FinishReasonRecord,
    armed: bool,
}

impl Drop for SubagentRun {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // The abandoned collection: land the cancelled entry so the
        // sub-agent's completed calls and promotions stay answerable (the
        // entry carries the drained sub-trace; the orphan note names the
        // promotions the working set keeps; PR #946 review Important 3).
        // No phase pair -- the same #921 posture the main finish's residual
        // drain takes; the main finish then pairs the landed entry.
        let report = finish_run(self, RunExit::Abandoned);
        land_delegation_entry(
            &self.ctx,
            &self.delegation_id,
            &self.name,
            &self.task,
            &report.text,
            report.success,
            report.capped,
            report.rounds,
        );
    }
}

/// Collect the run's terminal state -- shared by the normal exit and the
/// abandonment guard so the two paths cannot drift: finish the fold, drain
/// the private channel's residual recorded entries, drop the
/// landed-nothing rounds, and map the exit onto the report text. Every
/// failure arm carries the orphan note (PR #946 review Important 2 /
/// Advisory B): a failed run's already-landed promotions entered the
/// shared working set with no visible producer -- name them.
fn finish_run(run: &mut SubagentRun, exit: RunExit) -> SubagentReport {
    run.fold.finish();
    // A cancellation that abandoned the event stream mid-call leaves the
    // private channel's recorded entries queued with no result event ever
    // coming for them -- drain them onto the fold (the #921 residual-drain
    // posture the main finish applies; PR #944 review Advisory G), so the
    // cancelled sub-agent's completed calls still project under the
    // delegation entry.
    run.fold.drain_residual(&run.channel);
    // The same landed-round filter the main finish applies
    // (`retain_landed_rounds`): drop a round nothing landed on, so a batch
    // that confirmed but whose every call was gate-cancelled before dispatch
    // persists no empty ghost round under the delegation entry.
    retain_landed_rounds(&mut run.fold.rounds);
    let rounds = std::mem::take(&mut run.fold.rounds);
    // ADR-0129 Decision 6 (issue #1270): report the run's usage subtotal
    // onto the shared table -- the sub-agent's fold is as private as its
    // rounds, so the finished run reports here and the turn's finish
    // composes the table. A run that never saw a usage record reports
    // nothing (fail-closed, Decision 3); a cancelled run keeps its
    // already-reported round-trips, like the main fold.
    if let Some(usage) = run.fold.usage() {
        run.ctx
            .state
            .subagent_usage
            .lock()
            .expect("subagent usage lock poisoned")
            .push(crate::model::SubagentUsage {
                name: run.name.clone(),
                usage,
            });
    }
    // Promotions still ride the shared list: a sub-agent's `result_N` lands
    // on the working set regardless of the sub-agent's fate.
    let promoted = promoted_since(&run.ctx.state, run.promotions_before);
    // Read once, above the exit match: the Done arm owns the record
    // (the failure arms never consult it), and every arm sees the
    // same already-taken view.
    let finish_reason = run.finish_record.last();
    match exit {
        RunExit::Done => match run.fold.final_output.take() {
            // The final report's Length stop surfaces as the same explicit
            // marker the main reply mapping appends (issue #1044): the
            // report feeds back as tool text, so a cap-cut report must not
            // read as a finished one. The accumulation cap is a second
            // truncation face the finish reason cannot see (issue #1171):
            // the fold's runaway guard latches the parked bytes while the
            // provider's own reason stays a clean turn end, so the flag
            // reads the parked text's latched length too -- a union with
            // the Length-only predicate, not a rewrite of it (#1003/#1047).
            Some(text) => {
                let accumulation_capped = is_latched(&text);
                SubagentReport {
                    text: truncation::marked_reply(text, finish_reason.as_ref()),
                    capped: truncation::is_output_capped(finish_reason.as_ref())
                        || accumulation_capped,
                    success: true,
                    rounds,
                }
            }
            None => SubagentReport {
                text: failure_text_with_orphans(
                    "sub-agent failed: ended without a final report",
                    &promoted,
                ),
                capped: false,
                success: false,
                rounds,
            },
        },
        RunExit::Failed(err) => SubagentReport {
            text: failure_text_with_orphans(
                &subagent_failure_text(&err, run.ctx.cap_stamped),
                &promoted,
            ),
            capped: false,
            success: false,
            rounds,
        },
        RunExit::Abandoned => SubagentReport {
            text: failure_text_with_orphans("sub-agent aborted: cancelled", &promoted),
            capped: false,
            success: false,
            rounds,
        },
    }
}

/// The failure text carrying its orphan note (PR #944 review Advisory G).
/// The note rides the HEAD (PR #946 review Important 2): the excerpt
/// truncator keeps the head, so a tail-appended note was the first
/// casualty of any verbose failure body -- with the head placement every
/// trace surface (live card, persisted recipe, resumed view) still names
/// the promotions, and only the tool result the main model reads carries
/// the untruncated detail.
fn failure_text_with_orphans(base: &str, promoted: &[String]) -> String {
    if promoted.is_empty() {
        return base.to_string();
    }
    format!("(promoted before dying: {}) {base}", promoted.join(", "))
}

/// The delegation's tagged sink (ADR-0135 Decision 1): wraps the turn's
/// phase sink so every phase the sub-agent's fold produces rides as a
/// [`TurnPhase::DelegationSubEvent`] carrying the delegation's id, except
/// the delta variants -- `TextDelta` and `ThinkingDelta` (issue #1658),
/// filtered at this single convergence point (the round prose and thinking
/// go live only through the settle's sub_rounds). The dispatch
/// server reuses this shape for a sub-agent's tool-call phases (issue
/// #1359: the request carries the delegation id; the per-request forward
/// wraps here). The gate path is untouched: approval cards keep their own
/// channel (the dispatch origin annotation, issue #934).
pub(super) fn tagged_delegation_sink(phases: &PhaseSink, delegation_id: &str) -> PhaseSink {
    let phases = Arc::clone(phases);
    let delegation_id = delegation_id.to_string();
    Arc::new(Mutex::new(move |phase: TurnPhase| {
        if matches!(
            phase,
            TurnPhase::TextDelta { .. } | TurnPhase::ThinkingDelta { .. }
        ) {
            return;
        }
        emit_phase(
            &phases,
            TurnPhase::DelegationSubEvent {
                delegation_id: delegation_id.clone(),
                phase: Box::new(phase),
            },
        );
    }))
}

/// ADR-0135 Decision 2: the delegation's live started phase carries the
/// minted id (the routing fact the completion pairs on) beside the task's
/// full text -- live-only display; the landed entry keeps neither.
fn delegation_started_phase(id: &str, name: &str, task: &str) -> TurnPhase {
    TurnPhase::ToolCallStarted {
        id: Some(id.to_string()),
        name: name.to_string(),
        operation_kind: OperationKind::Execute,
        summary: delegation_summary(task),
        summary_detail: None,
        task: Some(task.to_string()),
    }
}

/// ADR-0135 Decision 3: the live completion view carries the delegation's
/// id and the report's full text -- both ride the wire view, not the
/// record (the landed entry keeps its bounded excerpt alone).
fn delegation_completed_view(
    mut view: crate::model::TraceEntryView,
    id: &str,
    report: &str,
) -> crate::model::TraceEntryView {
    view.id = Some(id.to_string());
    view.report = Some(report.to_string());
    view
}

/// Run one sub-agent to its terminal reply (ADR-0117 Decisions 2/4/5) and
/// map its exit onto the report text the main model reads. The sub-agent's
/// events fold locally (the nested sub-trace data; projected by #934) and
/// ride the turn's phase sink tagged with the delegation's id (ADR-0135
/// Decision 1) -- they surface in the delegation's live panel, never
/// interleaving with the main rail's step numbering -- while every inbound
/// event re-arms the turn's no-progress clock: sub-agent generation
/// activity IS turn progress, so the watchdog's cap times the whole turn
/// including the sub-agent's model calls (the un-layered wall clock of
/// Decision 5).
async fn run_subagent(
    spec: &DelegationSpec,
    task: &str,
    ctx: &Arc<SubagentCtx>,
    delegation_id: &str,
) -> SubagentReport {
    // The promotions watermark for the orphan note (PR #944 review Advisory
    // G): a failed run names the result_N it promoted before dying -- they
    // entered the shared working set with no visible producer in the report.
    let promotions_before = ctx
        .state
        .promotions
        .lock()
        .expect("promotions lock poisoned")
        .len();
    // The sub-agent's PRIVATE completion channel (#944 review Critical 1):
    // its fold must only ever pair its own dispatches' entries. Recording
    // into the main channel left one blind FIFO with two consumer
    // families -- and because rig surfaces a batch's results only after
    // the whole batch settles, the sub fold stole the main loop's earlier
    // siblings' queued entries while the main fold could not yet drain
    // them (the main trace lost a row, another wore its identity, and the
    // count pairing stayed balanced).
    let channel = Arc::new(super::adapter::CompletionChannel::new());
    let tools = ctx
        .sub_face
        .iter()
        .cloned()
        .map(|def| {
            super::adapter::gateway_dynamic_tool(
                def,
                Arc::clone(&ctx.state),
                Arc::clone(&channel),
                ctx.dispatch.clone(),
                // The originator annotation (issue #934): every sub-face
                // dispatch names its delegating sub-agent, so the approval
                // card reads "sub-agent X wants to call Y".
                Some(spec.name.clone()),
                // The delegation identity (issue #1359): every sub-face
                // dispatch carries its delegation's call id, so the
                // dispatch server forwards the call's phases into that
                // delegation's live panel instead of the main rail.
                Some(delegation_id.to_string()),
            )
        })
        .collect::<Vec<_>>();
    let agent = AgentBuilder::new(ctx.model.clone())
        .preamble(subagent_preamble(spec, &ctx.skill_index).as_str())
        .max_tokens(ctx.max_tokens)
        .dynamic_tools(tools)
        .build();
    let (finish_watcher, finish_record) = truncation::FinishReasonWatcher::new();
    let prompt =
        super::model::to_rig_history(&[crate::provider::tool_calling::ToolTurnMessage::user(task)])
            .pop()
            .expect("a single user message always converts to exactly one");
    let mut stream = StreamingPromptRequest::from_agent(&agent, prompt)
        .max_turns(SUBAGENT_STEP_CAP)
        .tool_concurrency(1)
        .without_memory()
        .merge_additional_params(super::live::thought_level_params(
            ctx.protocol,
            ctx.thought_level.as_deref(),
        ))
        .add_hook(CancelWatcher::new(
            Arc::clone(&ctx.token),
            ctx.clock.clone(),
            Arc::clone(&ctx.state),
        ))
        // The finish-reason observer (issue #1044): the sub-agent's final
        // report feeds back to the main model as tool text, so how its
        // last turn stopped is read off the same hook seam the main loop's
        // watcher rides.
        .add_hook(finish_watcher)
        // The invalid-tool-call self-correction (issue #1625): the same
        // Skip resolver the host loop registers -- a sub-agent's
        // hallucinated name feeds back as a synthetic error result it
        // corrects from, instead of failing the whole delegation.
        .add_hook(InvalidToolSkipper)
        .into_future()
        .await;
    // The tagged sink (ADR-0135 Decision 1): replaces the noop -- every
    // phase the sub-agent's fold produces rides to the turn's sink wrapped
    // as a DelegationSubEvent carrying the delegation's id.
    let tagged_sink = tagged_delegation_sink(&ctx.phases, delegation_id);
    // The abandonment guard (PR #946 review Important 3): owns the fold,
    // the private channel, and the watermark so a mid-run drop still
    // collects and lands the cancelled entry. Constructed AFTER the stream
    // (so the normal path's disarm runs before the stream's own teardown)
    // and armed from the start -- the loop feeds the guard's fold, the
    // normal exit collects through the same `finish_run` and disarms.
    let mut run = SubagentRun {
        ctx: Arc::clone(ctx),
        delegation_id: delegation_id.to_string(),
        name: spec.name.clone(),
        task: task.to_string(),
        channel: Arc::clone(&channel),
        promotions_before,
        fold: EventFold::new(ctx.protocol),
        finish_record,
        armed: true,
    };
    let exit = loop {
        match stream.next().await {
            None => break RunExit::Done,
            Some(Err(err)) => break RunExit::Failed(err),
            Some(Ok(item)) => {
                run.fold.event(&item, &run.channel, &tagged_sink);
                if let Some(clock) = &ctx.clock {
                    clock.touch();
                }
            }
        }
    };
    let report = finish_run(&mut run, exit);
    run.armed = false;
    report
}

/// The result names promoted since the `before` watermark (PR #944 review
/// Advisory G). The shared promotion list is append-only and the sub-agent
/// is the only promoter while it runs (sequential execution), so the tail
/// slice is exactly this run's promotions.
fn promoted_since(state: &SharedTurnState, before: usize) -> Vec<String> {
    state.promotions.lock().expect("promotions lock poisoned")[before..]
        .iter()
        .map(|p| p.dataset.reference_name.clone())
        .collect()
}

/// Map a sub-agent's structured run error onto the honest failure /
/// abort text (ADR-0117 Decision 5's vocabulary, mirrored from the main
/// loop's termination mapping but as tool-result text -- the main turn
/// keeps running). A cancel (the forwarded token) words itself as an
/// abort: the main loop's next checkpoint owns the Cancelled landing.
/// The completion arm rides the main loop's own termination mapping plus
/// the #1003 re-attribution (issue #1044): on a cap-stamped turn the
/// accumulator's EOF-family fault reads as the output truncation it is,
/// and the transient detail lands in the same wording the main turn
/// would -- while the not-wired / invalid-config classes carry no
/// transient text and keep the verbatim Display.
fn subagent_failure_text(err: &StreamingError, cap_stamped: bool) -> String {
    match err {
        StreamingError::Prompt(prompt) => match prompt.as_ref() {
            rig_agent::completion::PromptError::MaxTurnsError { .. } => format!(
                "sub-agent failed: did not converge within its {SUBAGENT_STEP_CAP}-step budget"
            ),
            rig_agent::completion::PromptError::PromptCancelled { reason, .. } => {
                format!("sub-agent aborted: {reason}")
            }
            rig_agent::completion::PromptError::CompletionError(err) => {
                format!("sub-agent failed: {err}")
            }
            rig_agent::completion::PromptError::UnknownToolCall { tool_name, .. } => {
                format!("sub-agent failed: attempted unknown tool `{tool_name}`")
            }
            // Structurally unreachable (`without_memory`), kept total.
            rig_agent::completion::PromptError::MemoryError(err) => {
                format!("sub-agent failed: conversation memory failed: {err}")
            }
        },
        StreamingError::Completion(err) => {
            match truncation::reattribute_tool_input_truncation(err, cap_stamped) {
                Termination::Transient(detail) => format!("sub-agent failed: {detail}"),
                _ => format!("sub-agent failed: {err}"),
            }
        }
    }
}

/// The delegation call's trace entry, landed through the same
/// record-before-send discipline the dispatch server applies: the entry is
/// queued and `recorded_calls` incremented BEFORE the result crosses back
/// to rig, so the main fold's result-event drain (or the finish-time
/// residual drain, if a cancellation abandoned the stream) pairs it
/// exactly once. A failed report keeps a bounded excerpt; a succeeded one
/// records the report's head (the final answer the sub-agent handed back
/// -- the one excerpt a reader of the trace actually wants), with a capped
/// report's tail marker reserved through the cut (issue #1047) and the
/// entry's flag keying the projections' one success-excerpt exception.
#[allow(clippy::too_many_arguments)]
fn land_delegation_entry(
    ctx: &SubagentCtx,
    id: &str,
    name: &str,
    task: &str,
    report: &str,
    success: bool,
    capped: bool,
    rounds: Vec<LoopRound>,
) -> TraceEntry {
    // The id arrives minted at the execute entry (ADR-0135 Decision 2):
    // the landed entry, the started phase, and every forwarded sub-event
    // share one identity -- the mint is no longer the landing's own fact.
    let mut entry = if success {
        TraceEntry::succeeded(
            id.to_string(),
            name.to_string(),
            OperationKind::Execute,
            delegation_summary(task),
            truncation::marked_reply_excerpt(report, TRACE_EXCERPT_MAX),
        )
    } else {
        // A failed run's report IS the model-visible failure text (issue
        // #1610): the bounded excerpt stays the anchor head, the detail
        // keeps the report capped at the detail budget.
        TraceEntry::failed(
            id.to_string(),
            name.to_string(),
            OperationKind::Execute,
            delegation_summary(task),
            truncation::marked_reply_excerpt(report, TRACE_EXCERPT_MAX),
        )
        .with_failure_detail(report)
    };
    // The cap-cut stamp (issue #1047): keys the projections' exception --
    // the capped report's marker-bearing notice survives where every
    // other success excerpt empties (ADR-0078). The conjunction keeps the
    // stamp a success-arm fact: a failure never carries it.
    entry.output_truncated = success && capped;
    // The nested sub-trace (ADR-0117 Decision 6, issue #934): the sub-agent's
    // rounds hang under the delegation entry. Absent when the run produced
    // none -- a refused (blank prompt / batch cap) or never-started
    // delegation carries no sub-trace, so no empty placeholder persists.
    if !rounds.is_empty() {
        entry.sub_trace = Some(rounds);
    }
    ctx.state
        .main
        .completed
        .lock()
        .expect("completed lock poisoned")
        .push_back(entry.clone());
    ctx.state.main.recorded_calls.fetch_add(1, Ordering::SeqCst);
    entry
}

/// The call's summary (the argument digest the started phase, the trace
/// entry, and any approval card share): the task's head, bounded by the
/// trace excerpt cap.
fn delegation_summary(task: &str) -> String {
    truncate_trace_excerpt(task, TRACE_EXCERPT_MAX)
}

/// The per-turn sub-agent context over the turn's tool table: the shared
/// execution inputs plus the subtracted sub-face, computed once for the
/// whole family (every sub-agent of the turn sees the same face --
/// ADR-0117 Decision 4's "sub-face is a property of the turn").
#[allow(clippy::too_many_arguments)]
pub(crate) fn subagent_ctx(
    model: rig_agent::agent::ModelHandle,
    state: Arc<SharedTurnState>,
    dispatch: mpsc::Sender<DispatchRequest>,
    phases: PhaseSink,
    clock: Option<Arc<ProgressClock>>,
    token: Arc<CancelToken>,
    protocol: Option<crate::model::Protocol>,
    thought_level: Option<String>,
    max_tokens: u64,
    cap_stamped: bool,
    tools: &[ToolDefinition],
    delegation_names: &std::collections::BTreeSet<&str>,
    skill_index: String,
) -> Arc<SubagentCtx> {
    Arc::new(SubagentCtx {
        model,
        state,
        dispatch,
        phases,
        clock,
        token,
        protocol,
        thought_level,
        max_tokens,
        cap_stamped,
        sub_face: subagent_tool_face(tools, delegation_names),
        skill_index,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR-0135 Decisions 2/3, the live emit contract (PR #1358 review
    /// Important 2): the started phase carries the minted id and the
    /// task's full text, the completion view the id and the report's full
    /// text -- pinned at the constructors because no black-box round
    /// drives a real delegation.
    #[test]
    fn the_live_started_phase_carries_the_minted_id_and_task() {
        let TurnPhase::ToolCallStarted { id, task, .. } =
            delegation_started_phase("gateway-1", "analyst", "Clean the sheet")
        else {
            panic!("expected a started phase");
        };
        assert_eq!(id.as_deref(), Some("gateway-1"));
        assert_eq!(task.as_deref(), Some("Clean the sheet"));
    }

    #[test]
    fn the_live_completed_view_carries_the_id_and_report() {
        let view = delegation_completed_view(
            crate::model::TraceEntryView {
                summary_detail: None,
                name: "analyst".to_string(),
                operation_kind: OperationKind::Execute,
                summary: "clean the sheet".to_string(),
                success: true,
                result_excerpt: String::new(),
                failure_detail: None,
                lines_added: None,
                lines_removed: None,
                replacements: None,
                id: None,
                report: None,
                sub_rounds: None,
            },
            "gateway-1",
            "Done; 3 rows.",
        );
        assert_eq!(view.id.as_deref(), Some("gateway-1"));
        assert_eq!(view.report.as_deref(), Some("Done; 3 rows."));
    }

    /// The orphan note survives the excerpt cap on a verbose failure body
    /// (PR #946 review Important 2): the note rides the HEAD of the failure
    /// text and the truncator keeps the head, so the bounded excerpt every
    /// trace surface records still names the promotion -- where the retired
    /// tail placement lost it to the cut. The no-orphans half: a clean
    /// failure text passes through unchanged.
    #[test]
    fn the_orphan_note_survives_excerpt_truncation() {
        let verbose = format!("sub-agent failed: {}", "payload ".repeat(120));
        let with_note = failure_text_with_orphans(&verbose, &["result_2".to_string()]);
        let excerpt = truncate_trace_excerpt(&with_note, TRACE_EXCERPT_MAX);
        assert!(
            excerpt.contains("promoted before dying: result_2"),
            "the note leads the excerpt: {excerpt}"
        );
        let clean =
            failure_text_with_orphans("sub-agent failed: ended without a final report", &[]);
        assert_eq!(
            clean, "sub-agent failed: ended without a final report",
            "no orphans: the base text rides untouched"
        );
    }

    /// ADR-0135 Decision 1: the tagged sink forwards every non-delta phase
    /// wrapped as a DelegationSubEvent carrying the delegation's id, and
    /// drops the delta variants (TextDelta, ThinkingDelta -- issue #1658)
    /// at the sink (the single convergence point) -- the round prose and
    /// thinking go live only through the settle's sub_rounds.
    #[test]
    fn tagged_sink_forwards_tagged_and_filters_text_deltas() {
        let seen: Arc<Mutex<Vec<TurnPhase>>> = Arc::new(Mutex::new(Vec::new()));
        let inner: PhaseSink = {
            let seen = Arc::clone(&seen);
            Arc::new(Mutex::new(move |phase: TurnPhase| {
                seen.lock().expect("recording sink poisoned").push(phase)
            }))
        };
        let tagged = tagged_delegation_sink(&inner, "gateway-1");
        for phase in [
            TurnPhase::Thinking { attempt: 1 },
            TurnPhase::TextDelta {
                delta: "dropped".into(),
            },
            TurnPhase::ThinkingDelta {
                delta: "dropped too".into(),
            },
            TurnPhase::ThinkingCompleted {
                duration_ms: 10,
                text: "child reasoning".into(),
            },
            TurnPhase::ToolCallStarted {
                summary_detail: None,
                id: None,
                name: "explore".into(),
                operation_kind: crate::approval::OperationKind::Read,
                summary: "SELECT 1".into(),
                task: None,
            },
        ] {
            emit_phase(&tagged, phase);
        }
        let seen = seen.lock().expect("recording sink poisoned");
        assert_eq!(seen.len(), 3, "the deltas never ride: {seen:?}");
        let inner_phases: Vec<&TurnPhase> = seen
            .iter()
            .map(|phase| match phase {
                TurnPhase::DelegationSubEvent {
                    delegation_id,
                    phase,
                } => {
                    assert_eq!(delegation_id, "gateway-1");
                    assert!(
                        !matches!(
                            phase.as_ref(),
                            TurnPhase::TextDelta { .. } | TurnPhase::ThinkingDelta { .. }
                        ),
                        "no delta crosses the sink"
                    );
                    phase.as_ref()
                }
                other => panic!("every forwarded phase rides wrapped: {other:?}"),
            })
            .collect();
        assert!(matches!(
            inner_phases[0],
            TurnPhase::Thinking { attempt: 1 }
        ));
        assert!(matches!(inner_phases[2], TurnPhase::ToolCallStarted { .. }));
    }
}
