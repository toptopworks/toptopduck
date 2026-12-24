//! Offline behavior-contract pins for the loop runtime (ADR-0116, issue
//! #917): every termination + dispatch + fold path driven by rig's offline
//! `MockCompletionModel` (stream-event scripts) or the app-provider bridge
//! (a blocking scripted provider) -- no network, no key, no `Session`.
//! Scripted trajectory + the real materializer + an in-memory DuckDB
//! engine, asserting the `LoopOutcome` shapes these suites pin -- the
//! termination vocabulary, round grouping, and dispatch contract.
//! Loop-detection
//! steer-and-abort is ported at the dispatch seam (issue #918): the steer
//! rides the ADR-0028 error channel -- the refused call genuinely does
//! not run -- and the post-nudge repeat latches the honest abort, so
//! interchangeability is claimed for the pinned surfaces plus this
//! ported seam, never as a blanket equivalence.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rig_agent::agent::model::ModelHandle;
use rig_core::completion::{FinishReason, Message, Usage};
use rig_core::message::UserContent;
use rig_core::streaming::StreamFinal;
use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};

use serde_json::{json, Value as JsonValue};

use crate::analysis_tools::builtin_table;
use crate::analysis_tools::test_support::inert_deps_with_temp;
use crate::approval::{ApprovalResponse, ApprovalSink, ApprovalState};
use crate::cancel::CancelToken;
use crate::contracts::loop_contract::{LoopOutcome, Termination, MAX_WINDOW_RESUMES};
use crate::mcp::aggregator::McpAggregator;
use crate::model::{SourceKind, TurnPhase};
use crate::provider::tool_calling::{
    ToolDefinition, ToolTurnMessage, ToolTurnOutcome, ToolTurnReply, ToolTurnRequest,
};
use crate::provider::{Provider, ProviderError};
use crate::session::engine::AdminEngine;
use crate::session::loop_runtime::LoopRuntime;
use crate::session::materializer::RealMaterializer;
use crate::util::ACCUM_MAX_BYTES;
use crate::workingset::WorkingSet;

use tempfile::TempDir;

/// Script one model turn: committed reasoning, one text delta, the batch's
/// tool calls, then the terminal record every stream turn requires.
fn batch_turn(
    thinking: &str,
    prose: Option<&str>,
    calls: &[(&str, &str, JsonValue)],
) -> Vec<MockStreamEvent> {
    let mut events = Vec::new();
    if !thinking.is_empty() {
        events.push(MockStreamEvent::reasoning(thinking));
    }
    if let Some(p) = prose {
        events.push(MockStreamEvent::text(p));
    }
    for (id, name, args) in calls {
        events.push(MockStreamEvent::tool_call(*id, *name, args.clone()));
    }
    events.push(MockStreamEvent::final_response_with_default_usage());
    events
}

/// Script one terminal text turn.
fn text_turn(text: &str) -> Vec<MockStreamEvent> {
    vec![
        MockStreamEvent::text(text),
        MockStreamEvent::final_response_with_default_usage(),
    ]
}

/// Script one terminal text turn whose stream terminal carries a NON-ZERO
/// usage record (ADR-0129, issue #1270): the wiring-level collection pins
/// need real evidence -- the default terminal reports the zero sentinel.
fn usage_turn(text: &str, usage: Usage) -> Vec<MockStreamEvent> {
    vec![
        MockStreamEvent::text(text),
        MockStreamEvent::FinalResponse(StreamFinal::new("mock", usage)),
    ]
}

/// Script one terminal text turn that stopped at the output-token cap
/// (issue #1003): the stream terminal carries `FinishReason::Length`.
fn length_capped_text_turn(text: &str) -> Vec<MockStreamEvent> {
    vec![
        MockStreamEvent::text(text),
        MockStreamEvent::FinalResponse(
            StreamFinal::new("mock", Usage::new()).with_finish_reason(FinishReason::Length),
        ),
    ]
}

/// Script one batch turn whose stream terminal carries a Length stop
/// (issue #1045): the mid-run shape of a cap cut -- the tool-call turn
/// hit the cap (in production its arguments' JSON cuts mid-parse into
/// the #1003 accumulator shape; the mock face ends the turn cleanly) --
/// composed over the shared batch builder by replacing its default
/// terminal record.
fn length_capped_batch_turn(
    thinking: &str,
    prose: Option<&str>,
    calls: &[(&str, &str, JsonValue)],
) -> Vec<MockStreamEvent> {
    let mut events = batch_turn(thinking, prose, calls);
    events.pop();
    events.push(MockStreamEvent::FinalResponse(
        StreamFinal::new("mock", Usage::new()).with_finish_reason(FinishReason::Length),
    ));
    events
}

/// The #1001 incident's accumulator EOF detail exactly as production
/// composes it -- rig's accumulator wording Display-prefixed with its
/// variant's "ResponseError: " rendering -- the wiring pin's fault
/// payload. Mirrors the unit fixture in `truncation` (kept local rather
/// than exporting a test const).
const ACCUMULATOR_EOF_DETAIL: &str = "ResponseError: tool call `python` arrived with malformed JSON input: EOF while parsing a string at line 1 column 5232";

/// A no-op approval sink: these suites never exercise approval flows, so
/// the sink only satisfies the gate's constructor (the recording sink it
/// retires kept a request-id ledger nothing ever read, #922).
struct NoopSink;

impl ApprovalSink for NoopSink {
    fn emit_request(&self, _body: &crate::approval::ApprovalRequestBody) {}
    fn emit_resolved(
        &self,
        _body: &crate::approval::ApprovalRequestBody,
        _response: ApprovalResponse,
    ) {
    }
}

/// A recording sink for the approval pin (issue #928): unlike the no-op
/// sink above -- its ledger was retired in #922 because nothing ever read
/// it -- this one has a reader. The responder thread polls the emitted
/// request ids to time its Deny against the gate's condvar wait. The wire
/// carries ids as strings; they parse once here so the responder answers
/// with the typed id (mirrors the gate-test sink in turn_dispatch's
/// suites).
#[derive(Default)]
struct RecordingSink {
    request_ids: Mutex<Vec<uuid::Uuid>>,
    /// The originator annotation each emitted card carried (issue #934),
    /// parallel to `request_ids`: the origin-wiring pin asserts the
    /// delegating sub-agent's name rode the gate END TO END (None = a
    /// main-loop / external-runtime call).
    origins: Mutex<Vec<Option<String>>>,
}

impl ApprovalSink for RecordingSink {
    fn emit_request(&self, body: &crate::approval::ApprovalRequestBody) {
        let id = uuid::Uuid::parse_str(&body.request_id).expect("the gate stamps uuid ids");
        self.request_ids.lock().unwrap().push(id);
        self.origins.lock().unwrap().push(body.origin_agent.clone());
    }
    fn emit_resolved(
        &self,
        _body: &crate::approval::ApprovalRequestBody,
        _response: ApprovalResponse,
    ) {
    }
}

/// The pandoc CLI tool config the approval / delegation pins share: a
/// one-param argv tool the harness cannot actually run (the dispatch parks
/// on the gate or the spawn fails as a route error -- the card and the
/// resolved row are what those pins exercise, not a real conversion).
fn pandoc_tool() -> crate::cli_tools::config::CliToolConfig {
    use crate::cli_tools::config::{CliParamDelivery, CliToolParam};
    crate::cli_tools::config::CliToolConfig {
        name: "pandoc".into(),
        description: "convert".into(),
        executable: "/bin/pandoc".into(),
        argv_template: vec!["-o".into(), "{output}".into()],
        params: vec![CliToolParam {
            name: "output".into(),
            description: "target".into(),
            delivery: CliParamDelivery::Argv,
            varargs: false,
        }],
        env: Default::default(),
        enabled: true,
        source: Default::default(),
        baseline: None,
    }
}

/// The deny-first responder thread the approval pins share: poll the
/// recording sink for the first request id, park `delay` past its arrival,
/// then Deny it (the freeze pin parks past the no-progress cap, the resume
/// pin answers promptly -- the delay is the pin's one degree of freedom).
fn spawn_first_request_denier(
    approval: &Arc<ApprovalState>,
    sink: &Arc<RecordingSink>,
    delay: Duration,
) -> std::thread::JoinHandle<()> {
    let approval = Arc::clone(approval);
    let sink = Arc::clone(sink);
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        loop {
            if let Some(id) = sink.request_ids.lock().unwrap().first().copied() {
                std::thread::sleep(delay);
                approval
                    .respond(id, ApprovalResponse::Deny)
                    .expect("respond ok");
                return;
            }
            if start.elapsed() > Duration::from_secs(5) {
                panic!("no approval request arrived");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    })
}

/// A scripted app provider driving the bridge path (the cancel / watchdog
/// pins): replies pop in order; optional behaviors fire per turn -- firing
/// the app token before answering (the mid-run user cancel), or blocking
/// the generation until the token requests (the silence the select race
/// and the watchdog must break).
struct BlockingProvider {
    script: Mutex<VecDeque<Result<ToolTurnOutcome, ProviderError>>>,
    /// Request the token before answering the Nth call (1-based).
    fire_cancel_on: Option<(usize, Arc<CancelToken>)>,
    /// Hold every call until the token is requested (the silence pin), then
    /// answer with a transient nobody reads (the driver has abandoned).
    block_until_cancel: Option<Arc<CancelToken>>,
    calls: Mutex<usize>,
    /// Every app request the bridge handed over, in arrival order -- the
    /// recording face the module-local translation guards read (issue #926:
    /// system lift + thought-level read-back must redden inside this suite,
    /// not only in the blackbox layers).
    requests: Mutex<Vec<ToolTurnRequest>>,
}

impl BlockingProvider {
    fn new(script: Vec<Result<ToolTurnOutcome, ProviderError>>) -> Self {
        Self {
            script: Mutex::new(script.into()),
            fire_cancel_on: None,
            block_until_cancel: None,
            calls: Mutex::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn with_fire_cancel_on(mut self, turn: usize, token: Arc<CancelToken>) -> Self {
        self.fire_cancel_on = Some((turn, token));
        self
    }

    fn with_block_until_cancel(mut self, token: Arc<CancelToken>) -> Self {
        self.block_until_cancel = Some(token);
        self
    }
}

impl Provider for BlockingProvider {
    fn generate_tool_turn(
        &self,
        request: &ToolTurnRequest,
    ) -> Result<ToolTurnOutcome, ProviderError> {
        self.requests.lock().unwrap().push(request.clone());
        let turn = {
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        if let Some((fire_at, token)) = &self.fire_cancel_on {
            if *fire_at == turn {
                token.request();
            }
        }
        if let Some(token) = &self.block_until_cancel {
            while !token.is_requested() {
                std::thread::sleep(Duration::from_millis(5));
            }
            return Err(ProviderError::Unavailable("cancelled in generation".into()));
        }
        self.script
            .lock()
            .unwrap()
            .pop_front()
            .expect("script exhausted before the run ended")
    }
}

/// The harness's optional per-phase test hook: fires on every phase, on
/// the caller thread, before the phase lands in the collected log -- how
/// the mid-batch gate pins request the token at dispatch time.
type PhaseHook = Arc<dyn Fn(&TurnPhase) + Send + Sync>;

/// One turn's harness state: the engine + working set + temp dir + deps
/// stand-ins the real materializer needs.
struct Harness {
    engine: AdminEngine,
    ws: WorkingSet,
    sources: HashMap<String, std::path::PathBuf>,
    refs: HashMap<String, crate::session::materializer::CachedDerivedRef>,
    temp: TempDir,
    phases: Arc<Mutex<Vec<TurnPhase>>>,
    read_invoked: Vec<String>,
    read_root: std::path::PathBuf,
    phase_hook: Option<PhaseHook>,
    /// The turn's delegation specs (issue #933): defaults empty; the
    /// delegation suites seed specs and advertise the matching tool names
    /// on the request.
    delegations: Vec<crate::agents::DelegationSpec>,
    /// The turn's discovery-snapshot fragments (issue #985): defaults
    /// empty (no index, no invocation tool); the sub-agent skill suites
    /// seed a registry-backed fragment set.
    skills: Vec<crate::skills::SkillPromptFragment>,
    /// The invocation channel's discovery snapshot names (issue #985):
    /// what the unknown-name self-correction lists. Defaults empty.
    skill_snapshot: Vec<String>,
    /// The turn's landed pending invocation records (issue #985): moved
    /// here when `run_turn` returns, so the suites can assert the
    /// sub-agent-sourced records' shape.
    landed_invocations: Vec<crate::model::SkillInvocation>,
}

impl Harness {
    fn new() -> Self {
        Self {
            engine: AdminEngine::materialized(),
            ws: WorkingSet::default(),
            sources: HashMap::new(),
            refs: HashMap::new(),
            temp: TempDir::new().unwrap(),
            phases: Arc::new(Mutex::new(Vec::new())),
            read_invoked: Vec::new(),
            read_root: std::path::PathBuf::new(),
            phase_hook: None,
            delegations: Vec::new(),
            skills: Vec::new(),
            skill_snapshot: Vec::new(),
            landed_invocations: Vec::new(),
        }
    }

    /// Seed a registered result_1 so explore / materialize have a target.
    fn seed_result_1(&mut self) {
        self.engine
            .conn()
            .execute_batch("CREATE TABLE result_1 (id INTEGER)")
            .unwrap();
        self.engine
            .conn()
            .execute_batch("INSERT INTO result_1 VALUES (1), (2)")
            .unwrap();
        self.ws.register_result(crate::model::DatasetDescriptor {
            reference_name: "result_1".into(),
            display_name: "result_1".into(),
            source_path: String::new(),
            columns: vec![crate::model::ColumnSchema {
                name: "id".into(),
                canonical_type: "INTEGER".into(),
            }],
            row_count: 2,
            sample: Vec::new(),
            fingerprint: String::new(),
            rectify: crate::model::RectifyProvenance::NotApplicable,
            privacy: crate::model::DatasetPrivacy::default(),
            size_bytes: 0,
            stale: None,
            source_kind: SourceKind::File,
        });
    }

    fn request(&self, question: &str) -> ToolTurnRequest {
        ToolTurnRequest {
            system: "system prompt".into(),
            messages: vec![ToolTurnMessage::user(question)],
            tools: builtin_table(),
            max_tokens: 512,
            thought_level: None,
        }
    }

    /// A request whose tool table additionally advertises the named tools:
    /// a scripted external call must be advertised for the loop to
    /// dispatch it at all (the unknown-tool fallback would otherwise land
    /// the honest transient).
    fn request_with_tools(&self, question: &str, extra: &[&str]) -> ToolTurnRequest {
        let mut request = self.request(question);
        for name in extra {
            request.tools.push(ToolDefinition {
                name: (*name).into(),
                description: "test-external tool".into(),
                input_schema: json!({"type": "object"}),
            });
        }
        request
    }

    fn run(
        &mut self,
        request: &ToolTurnRequest,
        runtime: LoopRuntime,
        cancel: Arc<CancelToken>,
    ) -> LoopOutcome {
        self.run_with_caps(request, runtime, cancel, 24, None)
    }

    /// The default turn shape: a fresh approval state, the no-op sink, no
    /// CLI tools -- the suites calling this never exercise approval flows.
    fn run_with_caps(
        &mut self,
        request: &ToolTurnRequest,
        runtime: LoopRuntime,
        cancel: Arc<CancelToken>,
        step_cap: u32,
        no_progress_cap: Option<Duration>,
    ) -> LoopOutcome {
        self.run_turn(
            request,
            runtime,
            cancel,
            step_cap,
            no_progress_cap,
            &[],
            &ApprovalState::new(),
            &NoopSink,
        )
    }

    /// The parameterized turn assembly the default entry points and the
    /// approval pin share (issue #928): the gate's recording sink and the
    /// CLI tool table are the approval pin's only extras.
    #[allow(clippy::too_many_arguments)]
    fn run_turn(
        &mut self,
        request: &ToolTurnRequest,
        runtime: LoopRuntime,
        cancel: Arc<CancelToken>,
        step_cap: u32,
        no_progress_cap: Option<Duration>,
        cli: &[crate::cli_tools::config::CliToolConfig],
        approval: &ApprovalState,
        sink: &dyn ApprovalSink,
    ) -> LoopOutcome {
        let runtime = runtime.with_caps(step_cap, no_progress_cap);
        let mut deps = inert_deps_with_temp(
            &self.engine,
            &mut self.ws,
            &mut self.sources,
            self.temp.path(),
            &mut self.refs,
        );
        let mut mcp = McpAggregator::empty();
        let phases = Arc::clone(&self.phases);
        let phase_hook = self.phase_hook.clone();
        let read = crate::skills::read::SkillReadGate {
            invoked: &self.read_invoked,
            disabled: &[],
            root: &self.read_root,
            plugins_root: std::path::Path::new(""),
        };
        let mut invocations: Vec<crate::model::SkillInvocation> = Vec::new();
        // The harness's invocation channel (issue #985): the registry root
        // rides the read gate's root (the suites seed one tempdir registry
        // for both surfaces); the snapshot lists what the self-correction
        // message offers.
        let mut invocation_ctx = crate::skills::invocation::SkillInvocationCtx {
            pending: &mut invocations,
            snapshot: &self.skill_snapshot,
            root: &self.read_root,
            plugins_root: std::path::Path::new(""),
            disabled: &[],
        };
        let outcome = runtime.run(
            request,
            &mut deps,
            &mut RealMaterializer,
            &mut mcp,
            cli,
            &self.delegations,
            &self.skills,
            &mut invocation_ctx,
            &mut Vec::new(),
            &read,
            &crate::skills::create::SkillCreateGate::inert(),
            approval,
            sink,
            cancel,
            move |phase| {
                if let Some(hook) = &phase_hook {
                    hook(&phase);
                }
                phases.lock().unwrap().push(phase);
            },
        );
        self.landed_invocations = invocations;
        outcome
    }
}

fn mock_runtime(model: MockCompletionModel) -> LoopRuntime {
    LoopRuntime::new(ModelHandle::new(model))
}

fn bridged_runtime(provider: Arc<dyn Provider>) -> LoopRuntime {
    LoopRuntime::bridged(provider)
}

/// The dispatch server's per-request forward switch (issue #1359): a
/// request carrying a delegation id rides the tagged wrapper (its phases
/// land on the sink as `DelegationSubEvent`s carrying that id, `TextDelta`
/// filtered -- the delegation's live panel, never an ownerless main-rail
/// row), a main-face request keeps the plain sink (verbatim, deltas
/// included). Mutation-kill standard: removing the switch fails either leg
/// (always-plain drops the wrapper, always-tagged wraps the main face).
#[test]
fn dispatch_forward_switches_sink_by_delegation_id() {
    use super::adapter::{emit_phase, PhaseSink};
    use super::forward_sink_for;

    let recorded: Arc<Mutex<Vec<TurnPhase>>> = Arc::new(Mutex::new(Vec::new()));
    let recorder = Arc::clone(&recorded);
    let phases: PhaseSink = Arc::new(Mutex::new(move |p: TurnPhase| {
        recorder.lock().unwrap().push(p);
    }));
    let started = TurnPhase::ToolCallStarted {
        summary_detail: None,
        id: None,
        name: "explore".into(),
        operation_kind: crate::OperationKind::Read,
        summary: "SELECT 1".into(),
        task: None,
    };
    let delta = TurnPhase::TextDelta {
        delta: "partial".into(),
    };

    // Main face: plain forward -- both phases verbatim, in order.
    let main = forward_sink_for(&phases, None);
    emit_phase(&main, delta.clone());
    emit_phase(&main, started.clone());
    assert_eq!(
        recorded.lock().unwrap().as_slice(),
        &[delta.clone(), started.clone()],
        "the main face's phases stay plain on the live rail"
    );

    // Sub face: tagged wrapper -- the delta filtered, the call pair
    // wrapped with the delegation's id.
    recorded.lock().unwrap().clear();
    let tagged = forward_sink_for(&phases, Some("del-1"));
    emit_phase(&tagged, delta);
    emit_phase(&tagged, started.clone());
    assert_eq!(
        recorded.lock().unwrap().as_slice(),
        &[TurnPhase::DelegationSubEvent {
            delegation_id: "del-1".into(),
            phase: Box::new(started),
        }],
        "a delegated call's phases ride the tagged wrapper with the id"
    );
}

/// Multi-step success with thinking, prose, and two dispatch rounds: the
/// trace is round-grouped (thinking
/// and prose on round 1, the batch's entries in dispatch order), the
/// promotion carries the materializer's `result_N` name, and the terminal
/// text lands verbatim. The dispatch path is the shared gateway core, so
/// this doubles as the materialization-discipline pin for the layer.
#[test]
fn multi_step_success_groups_rounds_and_promotes() {
    let mut h = Harness::new();
    h.seed_result_1();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "count the rows first",
            Some("Looking at the data."),
            &[(
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        batch_turn(
            "now materialize",
            None,
            &[(
                "tu_2",
                "materialize",
                json!({"sql": "SELECT count(*) AS n FROM result_1"}),
            )],
        ),
        text_turn("There are 2 rows."),
    ]);
    let outcome = h.run(
        &h.request("how many rows"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("There are 2 rows.".into())
    );
    assert_eq!(outcome.trace.len(), 2, "one round per tool-call batch");
    let round1 = &outcome.trace[0];
    assert_eq!(
        round1.thinking.as_ref().expect("round 1 thinking").text,
        "count the rows first"
    );
    assert_eq!(round1.thinking.as_ref().unwrap().duration_ms, 0);
    assert_eq!(round1.text.as_deref(), Some("Looking at the data."));
    assert_eq!(round1.calls.len(), 1);
    assert_eq!(round1.calls[0].name, "explore");
    assert!(round1.calls[0].success, "explore succeeds");
    let round2 = &outcome.trace[1];
    assert_eq!(
        round2.thinking.as_ref().expect("round 2 thinking").text,
        "now materialize",
        "a no-prose turn's thinking rides its batch round, never dropped"
    );
    assert_eq!(
        round2.text.as_deref(),
        None,
        "round 2 streamed no prose; round 1's must not leak into it"
    );
    assert_eq!(round2.calls[0].name, "materialize");
    // result_1 occupied, so the promotion is result_2 -- the materializer's
    // monotonic naming, unchanged through the adapter.
    assert_eq!(outcome.promotions.len(), 1);
    assert_eq!(outcome.promotions[0].dataset.reference_name, "result_2");

    // The phase rail stays per-turn: round 1's prose and the terminal
    // answer both stream as their TextDeltas (the prose-less round 2
    // contributes none; the terminal delta is the same-source pin --
    // byte-identical to the Termination text asserted above, ADR-0126's
    // rig terminal-round verification), one ThinkingCompleted per
    // thinking-bearing turn with that turn's thinking alone (never a
    // cross-turn concatenation), and a Thinking marker for every turn
    // opened -- three turns, the terminal one included.
    let phases = h.phases.lock().unwrap();
    let round_texts: Vec<&str> = phases
        .iter()
        .filter_map(|p| match p {
            TurnPhase::TextDelta { delta } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        round_texts,
        vec!["Looking at the data.", "There are 2 rows."],
        "round 1's prose + the terminal answer stream; the terminal delta is byte-same-source with the Termination text"
    );
    let think_done: Vec<&str> = phases
        .iter()
        .filter_map(|p| match p {
            TurnPhase::ThinkingCompleted { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        think_done,
        vec!["count the rows first", "now materialize"],
        "each turn's thinking completes alone, at its own close"
    );
    let attempts: Vec<u32> = phases
        .iter()
        .filter_map(|p| match p {
            TurnPhase::Thinking { attempt } => Some(*attempt),
            _ => None,
        })
        .collect();
    assert_eq!(attempts, vec![1, 2, 3], "every turn opens, prose or not");
}

/// The batched-`tool_result` wire contract (ADR-0116's diagnostic-probe
/// pin): a two-call batch's results ride the NEXT model request as ONE user
/// message carrying both `ToolResult` blocks -- the merge whose absence
/// was the >=2-tool-calls 400 fault. Asserted off the
/// mock's recorded requests (the exact history rig's providers serialize).
#[test]
fn multi_call_batch_merges_results_into_one_user_message() {
    let mut h = Harness::new();
    h.seed_result_1();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            Some("two at once."),
            &[
                ("tu_1", "explore", json!({"sql": "SELECT 1 AS a"})),
                ("tu_2", "explore", json!({"sql": "SELECT 2 AS b"})),
            ],
        ),
        text_turn("both explored."),
    ]);
    let probe = model.clone();
    let outcome = h.run(
        &h.request("two calls"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(
        outcome.termination,
        Termination::Text("both explored.".into())
    );
    assert_eq!(outcome.trace.len(), 1, "one round per batch, not per call");
    assert_eq!(outcome.trace[0].calls.len(), 2);
    assert!(outcome.trace[0].calls.iter().all(|c| c.success));

    // The wire pin: the second request's history closes with ONE user
    // message carrying BOTH results, following the batch's assistant turn.
    let requests = probe.requests();
    assert!(requests.len() >= 2, "two model round-trips happened");
    let second = &requests[1];
    let last_user = second
        .chat_history
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::User { content } => Some(content.clone()),
            _ => None,
        })
        .expect("a user message carries the batch results");
    let result_count = last_user
        .iter()
        .filter(|b| matches!(b, UserContent::ToolResult(_)))
        .count();
    assert_eq!(
        result_count, 2,
        "both batch results ride one user message, never split"
    );
}

/// Terminal fault classification (ADR-0116 Decision 5), driven through the
/// bridge: `NotWired` rides an honest HTTP 401 (the status class the
/// terminal derivation maps to NotWired for every rig provider, live ones
/// included), `InvalidConfig` rides 400 + the module's prefix encoding and
/// strips back to its payload, and everything else lands an honest
/// transient. (A live provider's own 401/403/500 wire shapes get their pins
/// when #918 wires the real clients -- the classification arm itself is the
/// same code path these pins exercise.)
#[test]
fn terminal_faults_classify_by_status_and_encoding() {
    let fault = |err: ProviderError| -> LoopOutcome {
        let mut h = Harness::new();
        let provider = Arc::new(BlockingProvider::new(vec![Err(err)]));
        h.run(
            &h.request("fault"),
            bridged_runtime(provider),
            Arc::new(CancelToken::new()),
        )
    };
    assert_eq!(
        fault(ProviderError::NotWired).termination,
        Termination::NotWired,
        "not-wired rides 401, the not-wired status class"
    );
    assert_eq!(
        fault(ProviderError::InvalidConfig(
            "scheme `file` is not http/https".into()
        ))
        .termination,
        Termination::InvalidConfig("scheme `file` is not http/https".into()),
        "invalid config rides 400 + prefix and strips back to its payload"
    );
    assert!(
        matches!(
            fault(ProviderError::Unavailable("rate limited".into())).termination,
            Termination::Transient(_)
        ),
        "other faults land an honest transient"
    );
}

/// A provider-owned 400 body must never strip into the app's
/// `InvalidConfig` class, even when its text happens to start with the
/// legacy human-readable prefix phrase: the live encoding is
/// control-character-led, a shape no provider error body structurally
/// takes, so phrase-shaped text classifies as the honest transient it is.
/// The ambiguity this pin kills: phrase-prefix matching would turn a live
/// provider's own 400 into a permanent fault class (#922).
#[test]
fn provider_owned_400_body_is_transient_even_when_prefix_shaped() {
    let err = rig_core::completion::CompletionError::ProviderResponse(
        rig_core::ProviderResponseError::new(
            http::StatusCode::BAD_REQUEST,
            "invalid config: scheme `file` is not http/https",
        ),
    );
    assert!(
        matches!(
            super::termination_for_completion(&err),
            Termination::Transient(_)
        ),
        "a provider-owned 400 body must not classify as InvalidConfig"
    );
}

/// The Fail fallback's termination mapping (issue #1625): the Skip hook
/// retires the in-app path to this arm, but rig's post-assembly
/// validation still raises `UnknownToolCall` without consulting the
/// invalid-call hook -- so the mapping stays total and honest: a
/// transient carrying the name, never a silent success.
#[test]
fn unknown_tool_call_prompt_error_maps_to_the_honest_transient() {
    let err = rig_agent::completion::PromptError::UnknownToolCall {
        tool_name: "explode".into(),
        available_tools: vec!["explore".into()],
        allowed_tools: vec!["explore".into()],
        chat_history: Box::default(),
    };
    assert_eq!(
        super::termination_for_prompt(&err, 8, None),
        Termination::Transient("model attempted to call unknown tool `explode`".into())
    );
}

/// The bridged face's request-translation guards (issue #926): the loop
/// runtime feeds rig the system prompt through the preamble slot, and the
/// bridge must lift it back onto the app request's own `system` field;
/// the drive thread stamps the posture's thought level under the
/// app-private key, and the bridge must read it back onto
/// `thought_level`. Asserted off the scripted provider's recorded
/// requests, INSIDE the module suite -- the blackbox layers pin the same
/// paths, but a module-local revert (the lift's fallback dropped, the
/// read-back dropped) must redden here first, not only there.
#[test]
fn bridged_requests_keep_the_system_prompt_and_thought_level() {
    let mut h = Harness::new();
    let provider = Arc::new(BlockingProvider::new(vec![Ok(ToolTurnOutcome {
        thinking: Vec::new(),
        reply: ToolTurnReply::Text("ok".into()),
    })]));
    let mut request = h.request("guarded");
    request.thought_level = Some("high".into());
    let outcome = h.run(
        &request,
        bridged_runtime(Arc::clone(&provider) as Arc<dyn Provider>),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(outcome.termination, Termination::Text("ok".into()));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "one round-trip: the reply ends the turn");
    let seen = &requests[0];
    assert_eq!(
        seen.system, "system prompt",
        "the preamble lifts back onto the app request's own system field"
    );
    assert_eq!(
        seen.thought_level.as_deref(),
        Some("high"),
        "the app-private key's stamp reads back onto thought_level"
    );
    // The lifted system prompt must not ALSO ride the conversation as a
    // user turn -- the contract: system as its own field, never a user turn.
    assert!(
        !seen.messages.iter().any(|m| matches!(
            m,
            ToolTurnMessage::User { content } if content == "system prompt"
        )),
        "the system prompt never leaks into the message list: {:?}",
        seen.messages
    );
}

/// The dispatch seam's cap stamp (issue #1001): the drive thread rewrites
/// the request's assembled cap ahead of both of its consumers -- the main
/// agent build and the sub-agent context -- so the bridge hand-over
/// carries the stamped value, never the window's model-blind default.
/// The stamp-less counterpart pins the bridged face's pass-through: no
/// stamp, the assembled cap stands verbatim. Asserted off the scripted
/// provider's recorded requests, INSIDE the module suite -- a module-local
/// revert (the stamp dropped, or made to clobber the bridged face too)
/// must redden here first.
#[test]
fn the_seam_stamps_the_request_cap_and_the_bridged_face_passes_it_through() {
    // Stamped (via the test seam -- production reaches the stamp only
    // through the live factory): the overwrite beats the request's own 512.
    let mut h = Harness::new();
    let provider = Arc::new(BlockingProvider::new(vec![Ok(ToolTurnOutcome {
        thinking: Vec::new(),
        reply: ToolTurnReply::Text("ok".into()),
    })]));
    let outcome = h.run(
        &h.request("capped"),
        bridged_runtime(Arc::clone(&provider) as Arc<dyn Provider>).with_output_cap(2048),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(outcome.termination, Termination::Text("ok".into()));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 1, "one round-trip: the reply ends the turn");
    assert_eq!(
        requests[0].max_tokens, 2048,
        "the seam overwrites the assembled default before the bridge hand-over"
    );

    // Stamp-less (the bridged production shape): the assembled cap stands.
    let provider = Arc::new(BlockingProvider::new(vec![Ok(ToolTurnOutcome {
        thinking: Vec::new(),
        reply: ToolTurnReply::Text("ok".into()),
    })]));
    let outcome = h.run(
        &h.request("uncapped"),
        bridged_runtime(Arc::clone(&provider) as Arc<dyn Provider>),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(outcome.termination, Termination::Text("ok".into()));
    let requests = provider.requests.lock().unwrap();
    assert_eq!(
        requests[0].max_tokens, 512,
        "the bridged face keeps the request's assembled cap verbatim"
    );
}

/// The stamp's sub-agent half (issue #1001): the drive rewrites the
/// request's cap ahead of BOTH consumers, and the sub-agent context
/// inherits it -- a stamp moved past the context's construction would
/// hand sub-agents the assembled default instead of the stamped catalog
/// cap. The delegation fixture's second recorded request is the
/// sub-agent's own turn; its max_tokens must be the stamped value.
#[test]
fn the_seam_stamp_reaches_the_subagent_contexts_cap() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "count the rows"}))],
        ),
        text_turn("sub done"),
        text_turn("main done"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "count"),
        mock_runtime(model.clone()).with_output_cap(2048),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(outcome.termination, Termination::Text("main done".into()));
    let requests = model.requests();
    // Both consumers of one stamped turn: the main request carries the
    // stamped 2048 (the seam's overwrite), and the sub-agent's own turn
    // carries the same cap through the context built from the post-stamp
    // request -- the assembled 512 appears in neither.
    assert_eq!(requests[0].max_tokens, Some(2048));
    assert_eq!(requests[1].max_tokens, Some(2048));
}

/// ADR-0129 Decision 6 (issue #1270): a delegated turn's usage composes
/// END TO END -- the sub-agent's own fold reports onto the shared table,
/// the finish composes it INTO the turn total (never a side table alone),
/// and the outcome carries both. The bridged face's default scripts
/// report the zero sentinel everywhere, which is exactly the wiring this
/// pin holds: silently dropping the run's report or the compose leaves
/// CI green without it.
#[test]
fn delegation_usage_composes_into_the_turn_total_end_to_end() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "count the rows"}))],
        ),
        usage_turn(
            "sub done",
            Usage {
                input_tokens: 40,
                cached_input_tokens: 10,
                output_tokens: 12,
                ..Usage::new()
            },
        ),
        usage_turn(
            "main done",
            Usage {
                input_tokens: 100,
                cached_input_tokens: 30,
                output_tokens: 20,
                ..Usage::new()
            },
        ),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "count"),
        mock_runtime(model.clone()),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(outcome.termination, Termination::Text("main done".into()));
    let usage = outcome.usage.as_ref().expect("the turn settles a usage");
    // The compose (Decision 6): main (verbatim 100/30/20) + sub (40/10/12).
    assert_eq!(usage.total.input_tokens, 140);
    assert_eq!(usage.total.cache_read_tokens, 40);
    assert_eq!(usage.total.output_tokens, 32);
    // The attribution table rides alongside, never a fabricated split.
    assert_eq!(usage.subagents.len(), 1);
    assert_eq!(usage.subagents[0].name, "analyst");
    assert_eq!(usage.subagents[0].usage.input_tokens, 40);
    assert_eq!(usage.subagents[0].usage.output_tokens, 12);
}

/// A cap-stamped run surfaces the tool-input truncation shape at the
/// wiring (issue #1003): the accumulator's EOF-family fault -- the #1001
/// incident's detail as the Display-composed string production feeds the
/// matcher -- is re-attributed as an output truncation, while the
/// stamp-less (bridged production) shape keeps the verbatim detail. The
/// unit quartet in `truncation` pins the mapping function itself; this
/// pin holds the Completion-arm call (dropping the wiring would leave
/// both faces verbatim with nothing red).
#[test]
fn a_stamped_run_reattributes_the_accumulator_eof_fault_at_the_wiring() {
    let mut h = Harness::new();
    let provider = Arc::new(BlockingProvider::new(vec![Err(
        ProviderError::Unavailable(ACCUMULATOR_EOF_DETAIL.to_string()),
    )]));
    let outcome = h.run(
        &h.request("fault"),
        bridged_runtime(provider).with_output_cap(2048),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(
        outcome.termination,
        Termination::Transient(format!(
            "{}{ACCUMULATOR_EOF_DETAIL}",
            super::truncation::LIKELY_TRUNCATION_PREFIX
        )),
        "the stamped run re-attributes the EOF-family fault as truncation"
    );

    // Stamp-less (the bridged production face): the same fault stays
    // verbatim.
    let provider = Arc::new(BlockingProvider::new(vec![Err(
        ProviderError::Unavailable(ACCUMULATOR_EOF_DETAIL.to_string()),
    )]));
    let outcome = h.run(
        &h.request("fault"),
        bridged_runtime(provider),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(
        outcome.termination,
        Termination::Transient(ACCUMULATOR_EOF_DETAIL.to_string()),
        "without the cap stamp the detail passes through verbatim"
    );
}

/// A terminal reply that stopped at the output cap carries the explicit
/// truncation marker (issue #1003): the Length reason rides rig's stream
/// terminal, the hook seam records it, and the reply mapping appends the
/// marker to the otherwise-verbatim reply. Every other finish shape keeps
/// the plain text (the suites asserting plain `Termination::Text` replies
/// pin that arm).
#[test]
fn length_capped_terminal_reply_carries_the_truncation_marker() {
    let mut h = Harness::new();
    let model = MockCompletionModel::from_stream_turns([length_capped_text_turn(
        "Here is the first half of the answ",
    )]);
    let outcome = h.run(
        &h.request("write something long"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(
        outcome.termination,
        Termination::Text(format!(
            "Here is the first half of the answ{}",
            super::truncation::TRUNCATED_REPLY_MARKER
        ))
    );
}

/// Last-wins on the end-to-end face (issue #1045): a run whose MID turn
/// stopped at the cap (a Length-stamped batch) and whose terminal turn
/// stopped plainly reports the plain fact -- the marker rides the FINAL
/// turn's reason alone, and an earlier turn's Length stop never leaks
/// into the reply. The watcher pair's semantics are unit-pinned; this
/// pin holds them through the wiring.
#[test]
fn an_earlier_length_stop_does_not_mark_the_final_plain_reply() {
    let mut h = Harness::new();
    h.seed_result_1();
    let model = MockCompletionModel::from_stream_turns([
        length_capped_batch_turn(
            "",
            None,
            &[(
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        text_turn("the final answer, finished cleanly"),
    ]);
    let outcome = h.run(
        &h.request("explore then answer"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(
        outcome.termination,
        Termination::Text("the final answer, finished cleanly".into()),
        "the marker reflects the FINAL turn's reason: an earlier Length \
         stop must not leak into a plainly-finished reply"
    );
}

/// The sub-agent's Length-capped terminal reply surfaces through the
/// truncation marker (issue #1044): the sub-agent's final report feeds
/// back to the main model as the delegation tool's text result, so a
/// cap-cut report must not read as a finished one -- the same marker the
/// main reply mapping appends rides the report, and the main turn keeps
/// running either way (ADR-0117 Decision 5's tool-level vocabulary).
#[test]
fn a_length_capped_subagent_report_carries_the_truncation_marker() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "write a long report"}))],
        ),
        length_capped_text_turn("the sub answer cut mid-sentence"),
        text_turn("main recovered the truncated report"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "delegate"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(
        outcome.termination,
        Termination::Text("main recovered the truncated report".into()),
        "the capped sub-agent report is a tool-level fact, not a turn fault"
    );
    let row = &outcome.trace[0].calls[0];
    assert_eq!(row.name, "analyst");
    assert!(row.success, "a capped report is still a completed run");
    assert!(
        row.result_excerpt
            .contains(super::truncation::TRUNCATED_REPLY_MARKER),
        "the capped report carries the marker: {}",
        row.result_excerpt
    );
}

/// The over-cap half of the same signal (issue #1047): a Length-capped
/// sub-agent report LONGER than the excerpt cap still lands its tail
/// marker on the delegation entry -- the landing reserves tail room for
/// the marker through the cut -- and the entry's cap stamp keeps the
/// notice through the reduced projection, where a plain success excerpt
/// would empty.
#[test]
fn an_over_cap_capped_subagent_report_keeps_the_marker_through_the_landing() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let long_report = "the sub answer cut mid-sentence ".repeat(20);
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "write a long report"}))],
        ),
        length_capped_text_turn(&long_report),
        text_turn("main recovered the truncated report"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "delegate"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );
    let row = &outcome.trace[0].calls[0];
    assert!(row.success, "a capped report is still a completed run");
    assert!(
        row.output_truncated,
        "the landing stamps the cap cut on the entry"
    );
    assert!(
        row.result_excerpt
            .ends_with(super::truncation::TRUNCATED_REPLY_MARKER),
        "the marker rides the bounded excerpt's tail: {}",
        row.result_excerpt
    );
    // The projection half: the flag keys the one success-excerpt exception
    // in the reduced mapping, so every trace surface (the live event, the
    // recorded view, the persisted recipe) renders the notice.
    let view = crate::model::TraceEntryView::from(row);
    assert_eq!(
        view.result_excerpt, row.result_excerpt,
        "the capped notice survives the reduced projection"
    );
}

/// The accumulation-cap half of the same signal (issue #1171): the fold's
/// 8MB runaway guard latches the parked bytes while the provider's own
/// finish reason stays a clean turn end -- the flag reads the parked
/// text's length, not the finish reason alone, so the stamp and the
/// accumulation marker ride the delegation entry exactly as the
/// Length-capped half does.
#[test]
fn an_accumulation_capped_subagent_report_keeps_the_marker_through_the_landing() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let oversized = "x".repeat(ACCUM_MAX_BYTES + 2048);
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "write a long report"}))],
        ),
        text_turn(&oversized),
        text_turn("main recovered the truncated report"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "delegate"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );
    let row = &outcome.trace[0].calls[0];
    assert!(row.success, "a latched park is still a completed run");
    assert!(
        row.output_truncated,
        "the landing stamps the accumulation cut on the entry"
    );
    assert!(
        row.result_excerpt.ends_with(crate::util::TRUNCATION_MARKER),
        "the accumulation marker rides the bounded excerpt's tail: {}",
        row.result_excerpt
    );
    // The projection half: the flag keys the one success-excerpt exception
    // in the reduced mapping, so every trace surface (the live event, the
    // recorded view, the persisted recipe) renders the notice.
    let view = crate::model::TraceEntryView::from(row);
    assert_eq!(
        view.result_excerpt, row.result_excerpt,
        "the capped notice survives the reduced projection"
    );
}

/// The delegation EOF-fault fixture (issue #1044): the main loop
/// delegates, the sub-agent's first generation hits the accumulator's
/// EOF-family fault, and the main loop recovers -- only the cap stamp
/// and the recovery wording differ between the two arms of the pin
/// below.
fn delegation_eof_fault_provider(recovery: &str) -> BlockingProvider {
    BlockingProvider::new(vec![
        Ok(ToolTurnOutcome {
            thinking: Vec::new(),
            reply: ToolTurnReply::ToolCalls {
                text: None,
                calls: vec![crate::provider::tool_calling::ToolUse {
                    id: "tu_d1".into(),
                    name: "analyst".into(),
                    input: json!({"prompt": "try to explore"}),
                }],
            },
        }),
        Err(ProviderError::Unavailable(
            ACCUMULATOR_EOF_DETAIL.to_string(),
        )),
        Ok(ToolTurnOutcome {
            thinking: Vec::new(),
            reply: ToolTurnReply::Text(recovery.into()),
        }),
    ])
}

/// The sub-agent's tool-input truncation shape (issue #1044): on a
/// cap-stamped turn the accumulator's EOF-family fault re-attributes as
/// an output truncation in the delegation row too -- the stamp's PRESENCE
/// rides the sub-agent context (the cap value always did, through
/// `max_tokens`), so the sub-agent's inherited cap gets the same honest
/// attribution the main turn's #1003 wiring gives its own run.
#[test]
fn a_stamped_subagent_run_reattributes_the_accumulator_eof_fault() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let outcome = h.run(
        &delegation_request(&h, "delegate then survive"),
        bridged_runtime(Arc::new(delegation_eof_fault_provider(
            "recovered after the truncation fault",
        )))
        .with_output_cap(2048),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(
        outcome.termination,
        Termination::Text("recovered after the truncation fault".into()),
        "the re-attributed fault stays tool-level"
    );
    let row = &outcome.trace[0].calls[0];
    assert!(!row.success);
    assert!(
        row.result_excerpt
            .contains(super::truncation::LIKELY_TRUNCATION_PREFIX.trim_end()),
        "the stamped sub-agent run re-attributes the EOF fault: {}",
        row.result_excerpt
    );
    assert!(
        row.result_excerpt.contains("sub-agent failed"),
        "the failure vocabulary stays: {}",
        row.result_excerpt
    );
    // The model-visible failure text persists as the detail (issue #1610):
    // the report the model saw, beside its bounded head.
    assert!(
        row.failure_detail
            .as_deref()
            .is_some_and(|d| d.contains("sub-agent failed")),
        "the failed delegation persists its model-visible report"
    );

    // Stamp-less (the bridged production shape): the same fault keeps its
    // verbatim passthrough -- #669's contract holds on the delegation
    // row's error face exactly as it does on the main turn's.
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let outcome = h.run(
        &delegation_request(&h, "delegate then survive"),
        bridged_runtime(Arc::new(delegation_eof_fault_provider(
            "recovered after the verbatim fault",
        ))),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(
        outcome.termination,
        Termination::Text("recovered after the verbatim fault".into())
    );
    let row = &outcome.trace[0].calls[0];
    assert!(!row.success);
    assert!(
        row.result_excerpt
            .contains(&format!("sub-agent failed: {ACCUMULATOR_EOF_DETAIL}")),
        "without the stamp the detail passes through verbatim: {}",
        row.result_excerpt
    );
    assert!(
        row.failure_detail
            .as_deref()
            .is_some_and(|d| d.contains("sub-agent failed")),
        "the verbatim fault rides the failure detail too (issue #1610)"
    );
}

/// Dispatch call ids mint uuid-backed: uniqueness is intrinsic to the
/// mint, never an artifact of counter scope (#922 retired the per-turn
/// `gateway-0` collisions a scoped counter minted). This pin holds the
/// mint's contract -- one distinct id per call, `gateway-` prefixed
/// against provider-issued handles; the retired collision shape is no
/// longer constructible to replay.
#[test]
fn call_ids_mint_distinct_ids() {
    let round_one = super::adapter::next_call_id();
    let round_two = super::adapter::next_call_id();
    assert_ne!(
        round_one, round_two,
        "the mint itself yields distinct ids -- uniqueness rides the mint, not counter scope"
    );
    assert!(round_one.starts_with("gateway-"));
}

/// The windowed hard ceiling (ADR-0128): a turn that never converges
/// exhausts each window's cap, spends every resume reopening, and only
/// then lands `StepCap` -- carrying the DERIVED total budget `cap x
/// (1 + MAX_WINDOW_RESUMES)`, never the single window's cap.
#[test]
fn step_cap_exhaustion_lands_step_cap() {
    let mut h = Harness::new();
    h.seed_result_1();
    // One tool-call turn per window: cap 1 tops out each window on its
    // first turn, so the resume budget spans exactly four windows.
    // Per-turn SQL variants: the identical-arguments loop detector
    // (#926) would otherwise abort before the resume budget runs out.
    let model =
        MockCompletionModel::from_stream_turns(["tu_1", "tu_2", "tu_3", "tu_4"].map(|id| {
            batch_turn(
                "",
                None,
                &[(
                    id,
                    "explore",
                    json!({"sql": format!("SELECT count(*) FROM result_1 -- {id}")}),
                )],
            )
        }));
    let outcome = h.run_with_caps(
        &h.request("never converges"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
        1,
        None,
    );
    assert_eq!(
        outcome.termination,
        Termination::StepCap(1 + MAX_WINDOW_RESUMES)
    );
}

/// The step-cap wiring seam (issue #921, windowed by ADR-0128): a cap of
/// 2 must run BOTH batches of every window before that window tops out --
/// asserted off the trace's round count, because the termination alone
/// renders off the derived budget either way. A wiring that silently
/// dropped the `.max_turns` handoff would run rig's default budget of 1
/// turn per window and surface one round per window, which this pin
/// catches; the sibling pin above (cap 1) shares that default's value and
/// so cannot.
#[test]
fn step_cap_wiring_feeds_the_configured_budget() {
    let mut h = Harness::new();
    h.seed_result_1();
    // Two tool-call turns per window, four windows of resume budget:
    // 2 x (1 + MAX_WINDOW_RESUMES) scripted turns in all.
    // Per-turn SQL variants: the identical-arguments loop detector
    // (#926) would otherwise abort before the resume budget runs out.
    let model = MockCompletionModel::from_stream_turns(
        [
            "tu_1", "tu_2", "tu_3", "tu_4", "tu_5", "tu_6", "tu_7", "tu_8",
        ]
        .map(|id| {
            batch_turn(
                "",
                None,
                &[(
                    id,
                    "explore",
                    json!({"sql": format!("SELECT count(*) FROM result_1 -- {id}")}),
                )],
            )
        }),
    );
    let outcome = h.run_with_caps(
        &h.request("never converges"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
        2,
        None,
    );
    assert_eq!(
        outcome.termination,
        Termination::StepCap(2 * (1 + MAX_WINDOW_RESUMES))
    );
    assert_eq!(
        outcome.trace.len(),
        2 * (1 + MAX_WINDOW_RESUMES as usize),
        "every capped batch of every window ran: the configured budget crossed the wiring seam, not rig's default"
    );
}

/// Windowed auto-continuation (ADR-0128): an exhausted window reopens on
/// the error's in-flight history with the convergence nudge as the new
/// prompt; the fold carries over, so a turn that converges in the second
/// window lands its terminal text with BOTH windows' rounds on one
/// continuous trace.
#[test]
fn window_resume_converges_after_exhaustion() {
    let mut h = Harness::new();
    h.seed_result_1();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[(
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        text_turn("the resumed window's final answer"),
    ]);
    let outcome = h.run_with_caps(
        &h.request("converges one window later"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
        1,
        None,
    );
    assert_eq!(
        outcome.termination,
        Termination::Text("the resumed window's final answer".into())
    );
    // The terminal text turn leaves no round (its prose rides the outcome
    // body), so the trace IS the first window's round: its survival is the
    // continuity proof -- a resume that rebuilt the fold would drop it.
    assert_eq!(outcome.trace.len(), 1);
    assert_eq!(outcome.trace[0].calls.len(), 1);
    assert_eq!(outcome.trace[0].calls[0].name, "explore");
}

/// The convergence nudge is in-flight only (ADR-0128): it rides the
/// reopened window's prompt -- the second model request's last message --
/// and persists nowhere: no trace round's text carries it (the trace is
/// what lands on `recipe.json` and what the next turn's window assembles from).
#[test]
fn window_resume_nudge_stays_in_flight() {
    let mut h = Harness::new();
    h.seed_result_1();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[(
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        batch_turn(
            "",
            None,
            &[(
                "tu_2",
                "explore",
                json!({"sql": "SELECT count(*) AS n FROM result_1"}),
            )],
        ),
    ]);
    let probe = model.clone();
    let outcome = h.run_with_caps(
        &h.request("never converges"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
        1,
        None,
    );
    // The wire side: every reopened request's prompt IS the nudge.
    let requests = probe.requests();
    assert!(requests.len() > 1, "the turn resumed at least one window");
    for reopened in &requests[1..] {
        let last = reopened
            .chat_history
            .last()
            .expect("the reopened request carries a prompt");
        assert!(
            matches!(last, Message::User { content }
                if content.iter().any(|b| matches!(b,
                    UserContent::Text(t) if t.text == super::WINDOW_CONVERGENCE_NUDGE))),
            "the reopened window's prompt is the convergence nudge"
        );
    }
    // The persistence side: no round's text carries it.
    for round in &outcome.trace {
        if let Some(text) = &round.text {
            assert!(
                !text.contains(super::WINDOW_CONVERGENCE_NUDGE),
                "the nudge must never fold onto the trace"
            );
        }
    }
}

/// The cancel seam rides the reopened window (ADR-0128): a cancel that
/// lands mid-resume stops the turn exactly as it would mid-first-window
/// -- the reopened request carries the same watcher hooks, so the
/// termination is the cancel landing, never a settle of the exhausted
/// window.
#[test]
fn a_cancel_during_a_resumed_window_lands_cancelled() {
    let mut h = Harness::new();
    h.seed_result_1();
    let cancel = Arc::new(CancelToken::new());
    let completions_seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let token = Arc::clone(&cancel);
        let seen = Arc::clone(&completions_seen);
        h.phase_hook = Some(Arc::new(move |phase: &TurnPhase| {
            // fetch_add returns the OLD count, so firing on 1 waits for
            // the second completed call -- the resumed window's; the
            // first window's call is completion #0.
            if matches!(phase, TurnPhase::ToolCallCompleted(_))
                && seen.fetch_add(1, Ordering::SeqCst) == 1
            {
                token.request();
            }
        }));
    }
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[(
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        batch_turn(
            "",
            None,
            &[(
                "tu_2",
                "explore",
                json!({"sql": "SELECT count(*) AS n FROM result_1"}),
            )],
        ),
    ]);
    let probe = model.clone();
    let outcome = h.run_with_caps(
        &h.request("cancelled mid-resume"),
        mock_runtime(model),
        cancel,
        1,
        None,
    );
    // The reopen is pinned, not assumed: the second completion ran inside
    // a request the first window never made.
    assert!(
        probe.requests().len() > 1,
        "the turn reopened a window before the cancel landed"
    );
    assert!(matches!(outcome.termination, Termination::Cancelled));
}

/// Last-wins finish reasons across the window boundary (issue #1003 meet
/// ADR-0128): the resumed window re-registers onto the ONE watcher/record
/// pair, so a terminal reply that stops at the output cap in the RESUMED
/// window still carries the truncation marker. A per-window watcher would
/// drop the marker exactly here, on the long cap-exhausting turns the
/// windowing exists to serve.
#[test]
fn a_length_capped_reply_in_the_resumed_window_keeps_the_marker() {
    let mut h = Harness::new();
    h.seed_result_1();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[(
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        length_capped_text_turn("the resumed window's cut-off ans"),
    ]);
    let outcome = h.run_with_caps(
        &h.request("explore then answer"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
        1,
        None,
    );
    assert_eq!(
        outcome.termination,
        Termination::Text(format!(
            "the resumed window's cut-off ans{}",
            super::truncation::TRUNCATED_REPLY_MARKER
        ))
    );
}

/// The identical-arguments loop detection, ported at the dispatch seam
/// (issue #918, the #920-review-I4 disposition): a model re-issuing one
/// call verbatim executes it twice, the seam then refuses to dispatch
/// (the refusal text rides back as the error result the model can
/// self-correct from -- rig has no mid-run message-injection surface for
/// a nudge, so the steer rides the ADR-0028
/// error channel), and the repeat after that nudge latches an honest
/// abort the cancel watcher stops the run with -- long before the step
/// cap, with the loop's own reason in the termination.
#[test]
fn loop_detection_refuses_identical_arguments_then_aborts() {
    let mut h = Harness::new();
    h.seed_result_1();
    // A SQL past the summary budget (issue #1636): the refused rows' detail
    // wiring is observable only when the classification actually cuts.
    let long_sql = format!("SELECT '{}' AS n FROM result_1", "x".repeat(600));
    let call = ("tu_1", "materialize", json!({ "sql": long_sql.clone() }));
    let model = MockCompletionModel::from_stream_turns([
        batch_turn("t1", None, std::slice::from_ref(&call)),
        batch_turn("t2", None, std::slice::from_ref(&call)),
        batch_turn("t3", None, std::slice::from_ref(&call)),
        batch_turn("t4", None, &[call]),
        text_turn("never reached: the abort stops the next model call"),
    ]);
    let outcome = h.run(
        &h.request("stuck"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    match &outcome.termination {
        Termination::Transient(detail) => {
            assert!(
                detail.contains("loop detection aborted the run"),
                "the abort carries the loop's own reason: {detail:?}"
            );
            assert!(
                detail.contains("identical arguments"),
                "the repetition detail rides the termination: {detail:?}"
            );
            assert!(
                detail.contains("after being asked to change approach"),
                "the nudge history is part of the honest reason: {detail:?}"
            );
        }
        other => panic!("expected the loop-detection abort, got {other:?}"),
    }
    // Execution-side discrimination: only the first two calls ran (each
    // promoting once); the refused repeats promote nothing.
    assert_eq!(
        outcome.promotions.len(),
        2,
        "the steered and aborted repeats must not execute"
    );
    // Trace-side: every model-issued call keeps an honest row -- the first
    // two succeed, the refused pair land as failed entries carrying the
    // refusal.
    let calls: Vec<&crate::contracts::loop_contract::TraceEntry> =
        outcome.trace.iter().flat_map(|r| r.calls.iter()).collect();
    assert_eq!(calls.len(), 4, "one row per model-issued call");
    assert_eq!(
        calls.iter().filter(|c| c.success).count(),
        2,
        "the identical pair executed, the refused pair did not"
    );
    let refused = calls.iter().filter(|c| !c.success).collect::<Vec<_>>();
    assert!(refused
        .iter()
        .all(|c| c.result_excerpt.contains("identical arguments")));
    // The refusal text IS model-visible (issue #1610): the refused rows
    // keep it as the failure detail beside the excerpt head.
    assert!(refused.iter().all(|c| c
        .failure_detail
        .as_deref()
        .is_some_and(|d| d.contains("identical arguments"))));
    // The refused rows keep the classification's cut-summary detail beside
    // the refusal anchor (issue #1636): the long SQL's full text survives
    // the fallback row's wiring.
    assert!(refused
        .iter()
        .all(|c| c.summary_detail.as_deref() == Some(long_sql.as_str())));
}

/// The detector counts arrivals per (tool name, argument signature)
/// cumulatively over the whole turn: two arrivals of each of two
/// signatures sit below the refuse-at-3 threshold, so a model iterating
/// towards different queries never trips the refusal here. The count is
/// never reset by interleaving -- the mixed-batch pin below pins that
/// half; this one pins only the below-threshold side.
#[test]
fn two_arrivals_of_each_signature_sit_below_the_refusal_threshold() {
    let mut h = Harness::new();
    h.seed_result_1();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "t1",
            None,
            &[(
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        batch_turn(
            "t2",
            None,
            &[(
                "tu_2",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        batch_turn(
            "t3",
            None,
            &[("tu_3", "explore", json!({"sql": "SELECT id FROM result_1"}))],
        ),
        batch_turn(
            "t4",
            None,
            &[("tu_4", "explore", json!({"sql": "SELECT id FROM result_1"}))],
        ),
        text_turn("done"),
    ]);
    let outcome = h.run(
        &h.request("iterating"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(
        outcome.termination,
        Termination::Text("done".into()),
        "per-signature counts sit below the threshold: nothing refused"
    );
    assert!(outcome
        .trace
        .iter()
        .flat_map(|r| r.calls.iter())
        .all(|c| c.success));
}

/// The cumulative semantics of the mixed batch -- the ADR-0116
/// calibration's core behavioral claim: a model re-issuing the SAME
/// two-call batch every round is just as stuck as a single repeated
/// call, so arrivals accumulate per (tool name, argument signature)
/// across the whole turn and the interleaved repeats steer on each
/// pair's third arrival, abort on the fourth. A last-signature-seen
/// design -- a single
/// streak any different call resets -- would take the alternation for
/// progress and release the run to the step cap; this pin is what keeps
/// that design out.
#[test]
fn mixed_batch_repetitions_accumulate_across_rounds() {
    let mut h = Harness::new();
    h.seed_result_1();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "t1",
            None,
            &[
                (
                    "tu_1",
                    "explore",
                    json!({"sql": "SELECT count(*) FROM result_1"}),
                ),
                ("tu_2", "explore", json!({"sql": "SELECT id FROM result_1"})),
            ],
        ),
        batch_turn(
            "t2",
            None,
            &[
                (
                    "tu_3",
                    "explore",
                    json!({"sql": "SELECT count(*) FROM result_1"}),
                ),
                ("tu_4", "explore", json!({"sql": "SELECT id FROM result_1"})),
            ],
        ),
        batch_turn(
            "t3",
            None,
            &[
                (
                    "tu_5",
                    "explore",
                    json!({"sql": "SELECT count(*) FROM result_1"}),
                ),
                ("tu_6", "explore", json!({"sql": "SELECT id FROM result_1"})),
            ],
        ),
        batch_turn(
            "t4",
            None,
            &[
                (
                    "tu_7",
                    "explore",
                    json!({"sql": "SELECT count(*) FROM result_1"}),
                ),
                ("tu_8", "explore", json!({"sql": "SELECT id FROM result_1"})),
            ],
        ),
        text_turn("never reached: the abort stops the next model call"),
    ]);
    let outcome = h.run(
        &h.request("stuck-batch"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    match &outcome.termination {
        Termination::Transient(detail) => {
            assert!(
                detail.contains("loop detection aborted the run"),
                "the mixed batch aborts, not the step cap: {detail:?}"
            );
            assert!(
                detail.contains("identical arguments"),
                "the repetition detail rides the termination: {detail:?}"
            );
        }
        other => panic!("expected the loop-detection abort, got {other:?}"),
    }
    // Honest rows: the first two rounds execute both calls (four
    // successes), the third round's arrivals both refuse (two failed
    // rows), and the fourth round's first arrival refuses and latches
    // the abort -- its sibling lands gate-cancelled at the loop top (the
    // run is over; the mid-batch check precedes the screen), owing no
    // row of its own.
    let calls: Vec<&crate::contracts::loop_contract::TraceEntry> =
        outcome.trace.iter().flat_map(|r| r.calls.iter()).collect();
    assert_eq!(calls.len(), 7, "one row per screened call");
    assert_eq!(
        calls.iter().filter(|c| c.success).count(),
        4,
        "the first two rounds executed; the refused repeats did not"
    );
    let refused = calls.iter().filter(|c| !c.success).collect::<Vec<_>>();
    assert_eq!(refused.len(), 3, "two steers and the abort that latched");
    assert!(refused
        .iter()
        .all(|c| c.result_excerpt.contains("identical arguments")));
}

/// A user cancel mid-run wins over any reply (ADR-0021): the token fires
/// inside the second generation; the driver's select race abandons the
/// silent wait and the landing is a plain `Cancelled`.
#[test]
fn user_cancel_wins_over_the_reply() {
    let mut h = Harness::new();
    h.seed_result_1();
    let token = Arc::new(CancelToken::new());
    let provider = BlockingProvider::new(vec![Ok(ToolTurnOutcome {
        thinking: Vec::new(),
        reply: ToolTurnReply::ToolCalls {
            text: None,
            calls: vec![crate::provider::tool_calling::ToolUse {
                id: "tu_1".into(),
                name: "explore".into(),
                input: json!({"sql": "SELECT count(*) FROM result_1"}),
            }],
        },
    })]);
    // The second generation goes silent; a background thread requests the
    // token shortly after it starts.
    let fire_token = Arc::clone(&token);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        fire_token.request();
    });
    let provider = provider.with_block_until_cancel(Arc::clone(&token));
    let outcome = h.run_with_caps(
        &h.request("cancel me"),
        bridged_runtime(Arc::new(provider) as Arc<dyn Provider>),
        token,
        24,
        None,
    );
    assert_eq!(outcome.termination, Termination::Cancelled);
}

/// A user cancel wins over a SUCCESS reply too (issue #921): the token
/// fires inside the second generation and the provider then returns a
/// text answer -- the in-flight-reply shape the sibling
/// `user_cancel_wins_over_the_reply` pin cannot reach (its blocking
/// provider only ever surfaces an error once unblocked). The win rides
/// the cancel machinery's layered channels: the watcher's text-delta
/// checkpoint stops the run as the reply's content starts flowing, the
/// driver's select race covers the silent stretch, and the runner's
/// post-join turn-over check is the last line. Mutating any single
/// channel is masked by the others (deliberate depth); this pin holds
/// the behavioral contract -- a scripted success reply in flight never
/// lands as the turn's text once the token is requested.
#[test]
fn user_cancel_wins_over_a_late_success_reply() {
    let mut h = Harness::new();
    h.seed_result_1();
    let token = Arc::new(CancelToken::new());
    let provider = BlockingProvider::new(vec![
        Ok(ToolTurnOutcome {
            thinking: Vec::new(),
            reply: ToolTurnReply::ToolCalls {
                text: None,
                calls: vec![crate::provider::tool_calling::ToolUse {
                    id: "tu_1".into(),
                    name: "explore".into(),
                    input: json!({"sql": "SELECT count(*) FROM result_1"}),
                }],
            },
        }),
        Ok(ToolTurnOutcome {
            thinking: Vec::new(),
            reply: ToolTurnReply::Text("late reply after cancel".into()),
        }),
    ])
    .with_fire_cancel_on(2, Arc::clone(&token));
    let outcome = h.run_with_caps(
        &h.request("cancel me"),
        bridged_runtime(Arc::new(provider) as Arc<dyn Provider>),
        token,
        24,
        None,
    );
    assert_eq!(
        outcome.termination,
        Termination::Cancelled,
        "the cancel overrides the in-flight success reply, not just error exits"
    );
}

/// The mid-batch gate (issue #921): a user cancel landing between the
/// calls of a two-call batch -- fired at the first call's completion, the
/// last dispatch-side phase before the queue moves on -- must answer the
/// remaining queued calls instead of running them (the per-call gate the
/// rig executor lacks between one batch's calls). The executed call still
/// accounts (its trace entry lands on the trace); the gated remainder
/// neither lands a trace row nor promotes. Fired at completion rather
/// than start because the tool executors honor the token directly: a
/// start-time fire would short-circuit the call instead of executing it.
#[test]
fn mid_batch_cancel_gates_the_remaining_calls() {
    let mut h = Harness::new();
    h.seed_result_1();
    let token = Arc::new(CancelToken::new());
    let fired = Arc::new(AtomicBool::new(false));
    {
        let token = Arc::clone(&token);
        let fired = Arc::clone(&fired);
        h.phase_hook = Some(Arc::new(move |phase: &TurnPhase| {
            if matches!(phase, TurnPhase::ToolCallCompleted(_))
                && !fired.swap(true, Ordering::SeqCst)
            {
                token.request();
            }
        }));
    }
    let model = MockCompletionModel::from_stream_turns([batch_turn(
        "",
        None,
        &[
            (
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            ),
            (
                "tu_2",
                "materialize",
                json!({"sql": "SELECT count(*) AS n FROM result_1"}),
            ),
        ],
    )]);
    let outcome = h.run_with_caps(
        &h.request("batch then cancel"),
        mock_runtime(model),
        token,
        24,
        None,
    );
    assert_eq!(outcome.termination, Termination::Cancelled);
    assert_eq!(
        outcome.trace.len(),
        1,
        "the interrupted batch's round survives"
    );
    assert_eq!(
        outcome.trace[0].calls.len(),
        1,
        "only the executed call lands"
    );
    assert_eq!(outcome.trace[0].calls[0].name, "explore");
    assert!(
        outcome.trace[0].calls[0].success,
        "the executed call completed before the gate saw the token"
    );
    assert!(
        outcome.promotions.is_empty(),
        "the never-run materialize promotes nothing"
    );
}

/// The empty-round drop (`loop_contract`'s `retain_landed_rounds`): a
/// round with no thinking, no prose, and no completed call must not
/// survive to the recorded trace -- the frontend fold cannot see such a
/// round (none of its events ever fired), so the recorded trace must
/// match it. The shape is a cancellation between the reply and the first
/// dispatch: the turn opens with an empty-text item (the `Thinking`
/// wait marker fires; empty prose leaves no field), the batch's single
/// call commits the round, and the per-call gate -- which sees the
/// requested token before the executor ever starts -- answers it without
/// running it, so no row lands and the round drops on its way out. The
/// port of the retired layer's trace-empty pin (its suite asserted an
/// un-dispatched round leaves no entry at all); the grouping half is
/// pinned separately by `multi_step_success_groups_rounds_and_promotes`.
#[test]
fn a_fully_gated_round_drops_from_the_trace() {
    let mut h = Harness::new();
    h.seed_result_1();
    let token = Arc::new(CancelToken::new());
    let fired = Arc::new(AtomicBool::new(false));
    {
        let token = Arc::clone(&token);
        let fired = Arc::clone(&fired);
        h.phase_hook = Some(Arc::new(move |phase: &TurnPhase| {
            if matches!(phase, TurnPhase::Thinking { .. }) && !fired.swap(true, Ordering::SeqCst) {
                token.request();
            }
        }));
    }
    let model = MockCompletionModel::from_stream_turns([batch_turn(
        "",
        Some(""),
        &[(
            "tu_1",
            "explore",
            json!({"sql": "SELECT count(*) FROM result_1"}),
        )],
    )]);
    let outcome = h.run_with_caps(
        &h.request("gate the batch before the first dispatch"),
        mock_runtime(model),
        token,
        24,
        None,
    );
    assert_eq!(outcome.termination, Termination::Cancelled);
    assert!(
        outcome.trace.is_empty(),
        "the fully-gated round drops: {:?}",
        outcome.trace
    );
}

/// An executed call interrupted by the cancel still accounts (issue #921):
/// the token fires at the first call's completion phase and the hook then
/// HOLDS the dispatch rail open past the watcher's 25ms poll, so the
/// driver's select race is guaranteed to abandon the silent wait with the
/// call's reply still unsent -- the window where the old adapter's
/// post-`spawn_blocking` recording segment was never polled and the trace
/// row vanished. The executed call's trace entry must still land, through
/// the dispatch-side record-before-send and the finish-time drain of the
/// queue the abandoned stream left behind. The call is a materialize so
/// the recording site's promotion half rides the same window: a revert
/// of the promotion push back into the callback's abandoned segment
/// would drop it with no other pin noticing.
#[test]
fn cancelled_in_flight_call_still_lands_its_trace() {
    let mut h = Harness::new();
    h.seed_result_1();
    let token = Arc::new(CancelToken::new());
    let fired = Arc::new(AtomicBool::new(false));
    {
        let token = Arc::clone(&token);
        let fired = Arc::clone(&fired);
        h.phase_hook = Some(Arc::new(move |phase: &TurnPhase| {
            if matches!(phase, TurnPhase::ToolCallCompleted(_))
                && !fired.swap(true, Ordering::SeqCst)
            {
                token.request();
                // Hold the completed call's reply unsent: the watcher
                // thread (25ms poll) resolves the driver's select on the
                // notification while the stream still waits for this
                // call's result -- deterministic, not a race the
                // assertion hopes to lose.
                std::thread::sleep(Duration::from_millis(120));
            }
        }));
    }
    let model = MockCompletionModel::from_stream_turns([batch_turn(
        "",
        None,
        &[(
            "tu_1",
            "materialize",
            json!({"sql": "SELECT count(*) AS n FROM result_1"}),
        )],
    )]);
    let outcome = h.run_with_caps(
        &h.request("cancel my single call"),
        mock_runtime(model),
        token,
        24,
        None,
    );
    assert_eq!(outcome.termination, Termination::Cancelled);
    assert_eq!(
        outcome.trace.len(),
        1,
        "the round survives the interruption"
    );
    assert_eq!(
        outcome.trace[0].calls.len(),
        1,
        "the executed call's trace row lands despite the abandoned stream"
    );
    assert_eq!(outcome.trace[0].calls[0].name, "materialize");
    assert!(outcome.trace[0].calls[0].success);
    assert_eq!(
        outcome.promotions.len(),
        1,
        "the interrupted materialize's promotion lands despite the abandoned stream"
    );
}

/// A driver-thread panic after a call's result event has folded lands the
/// honest Transient termination (issue #321) without tripping the
/// finish-time exactly-once pairing: the join arm replaces the fold the
/// dead driver had been consuming (its landed calls go with it), while
/// `recorded_calls` survives on the shared state -- the pairing is
/// exempted for the replaced fold, and the drain still salvages whatever
/// the dead stream left queued. The panic rides the phase hook at the
/// second turn's `Thinking` (a DRIVER-side phase, folded on the driver
/// thread -- unlike `ToolCallCompleted`, which the dispatch server emits
/// and whose panics the #321 dispatch guard catches, a path its own pin
/// already covers); the first turn's call has already folded by then,
/// which is what makes the pre-fix assert's arithmetic diverge (0 landed
/// vs 1 recorded).
#[test]
fn driver_panic_after_a_folded_call_lands_transient_cleanly() {
    let mut h = Harness::new();
    h.seed_result_1();
    let fired = Arc::new(AtomicBool::new(false));
    h.phase_hook = Some(Arc::new(move |phase: &TurnPhase| {
        if matches!(phase, TurnPhase::Thinking { attempt: 2.. })
            && !fired.swap(true, Ordering::SeqCst)
        {
            panic!("injected driver failure after the call folded");
        }
    }));
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[(
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        text_turn("late prose that never lands"),
    ]);
    let outcome = h.run_with_caps(
        &h.request("fold one call then die"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
        24,
        None,
    );
    assert!(
        matches!(outcome.termination, Termination::Transient(_)),
        "the driver panic lands the honest Transient, not a crash: {:?}",
        outcome.termination
    );
    // The replacement fold never folds a round-trip, so occupancy stays
    // fail-closed absent -- no reading, never a stamped stale one (#1837).
    assert!(
        outcome.occupancy.is_none(),
        "the panic path must not surface an occupancy reading"
    );
}

/// The no-progress watchdog's kill (ADR-0115): a generation that goes
/// silent past the cap lands `NoProgress` with the armed cap -- the
/// cancelled-vs-timed-out fork of the same cancel landing. The measured
/// silence must cover the cap (the `NoProgressDetail` contract: "at least
/// the cap") -- the measurement half this pin shares with its retired
/// yoagent original (issue #928).
#[test]
fn no_progress_silence_lands_no_progress() {
    let mut h = Harness::new();
    let token = Arc::new(CancelToken::new());
    let provider = BlockingProvider::new(Vec::new()).with_block_until_cancel(Arc::clone(&token));
    let outcome = h.run_with_caps(
        &h.request("go silent"),
        bridged_runtime(Arc::new(provider) as Arc<dyn Provider>),
        token,
        24,
        Some(Duration::from_millis(150)),
    );
    match &outcome.termination {
        Termination::NoProgress(detail) => {
            assert_eq!(detail.cap, Duration::from_millis(150));
            assert!(
                detail.silence >= detail.cap,
                "the measured silence covers the cap: {detail:?}"
            );
        }
        other => panic!("expected NoProgress, got {other:?}"),
    }
}

/// The #1653 transport-liveness harness: a REAL rig anthropic model over
/// the production `LivenessClient` wrapping a `ScriptedBodyClient`, so the
/// turn drives the exact wire path production drives (request -> wrapper ->
/// SSE parse -> fold) and the loop's cancel token reaches the wrapper the
/// same way the wiring seam hands it over. The base URL is never
/// contacted -- the scripted client ignores every request.
fn scripted_liveness_runtime(
    token: &Arc<CancelToken>,
    make_body: impl Fn() -> rig_core::http_client::sse::BoxedStream + Send + Sync + 'static,
) -> LoopRuntime {
    use rig_core::client::CompletionClient;

    let client = rig_core::providers::anthropic::Client::builder()
        .api_key("sk-test")
        .base_url("http://127.0.0.1:9")
        .http_client(super::transport::LivenessClient::new(
            super::transport::ScriptedBodyClient::new(make_body),
            Some(Arc::clone(token)),
        ))
        .build()
        .expect("the client builds over the scripted transport");
    LoopRuntime::live(
        ModelHandle::new(client.completion_model("claude-test")),
        crate::model::Protocol::Anthropic,
        crate::provider::output_cap::OUTPUT_TOKEN_CAP,
        "claude-test".into(),
    )
}

/// The anthropic terminal-text SSE tail (the provider_integration fixture
/// shape): one text block and an `end_turn` stop. The heartbeat pins only
/// need the turn to terminate after their scripted window.
fn anthropic_terminal_text_sse() -> String {
    let events = [
        ("message_start", r#"{"type": "message_start"}"#),
        (
            "content_block_start",
            r#"{"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}"#,
        ),
        (
            "content_block_delta",
            r#"{"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "done"}}"#,
        ),
        (
            "content_block_stop",
            r#"{"type": "content_block_stop", "index": 0}"#,
        ),
        (
            "message_delta",
            r#"{"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 10}}"#,
        ),
        ("message_stop", r#"{"type": "message_stop"}"#),
    ];
    events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect()
}

/// The heartbeat-shaped scripted body (#1653): `beats` SSE comment lines at
/// a `cadence`, then the terminal text tail as one chunk. The comment
/// lines are swallowed by the SSE parser before dispatch -- zero event
/// items reach the fold -- which is exactly the queue/processing window
/// the calibration covers.
fn heartbeat_then_text_body(
    beats: usize,
    cadence: Duration,
) -> rig_core::http_client::sse::BoxedStream {
    use futures::StreamExt;
    use rig_core::http_client::Error as HttpError;

    let tail = anthropic_terminal_text_sse();
    let stream =
        futures::stream::iter((0..beats).map(move |_| (cadence, ": keep-alive\n\n".to_string())))
            .chain(futures::stream::iter([(Duration::ZERO, tail)]))
            .then(|(delay, chunk)| async move {
                tokio::time::sleep(delay).await;
                Ok::<bytes::Bytes, HttpError>(bytes::Bytes::from(chunk))
            });
    Box::pin(stream)
}

/// #1653, AC 1: a comment-heartbeat-shaped live stream is NOT killed by
/// the no-progress watchdog. The scripted transport answers with SSE
/// comment lines only -- the parser swallows them before dispatch, so zero
/// event items reach the fold's touch -- paced at cap/5 for twice the cap,
/// then the terminal text. Under ADR-0115's calibrated bytes-are-liveness
/// predicate the wrapper's per-chunk re-arms keep the clock alive and the
/// turn converges; under the retired event-item-only predicate (or with
/// the wrapper's note removed) the 1000 ms cap kills the turn inside the
/// heartbeat window. The 1000 ms cap leaves load headroom for the unfrozen
/// pacing gaps between beats that a 250 ms cap tripped under full-suite
/// load.
#[test]
fn comment_heartbeat_stream_survives_the_no_progress_cap() {
    const CAP: Duration = Duration::from_millis(1000);
    const BEATS: usize = 10;
    let mut h = Harness::new();
    let token = Arc::new(CancelToken::new());
    let runtime = scripted_liveness_runtime(&token, || heartbeat_then_text_body(BEATS, CAP / 5));
    let outcome = h.run_with_caps(
        &h.request("queue behind a heartbeat"),
        runtime,
        Arc::clone(&token),
        24,
        Some(CAP),
    );
    match outcome.termination {
        Termination::Text(text) => assert_eq!(text, "done"),
        other => panic!("the heartbeat-fed turn must converge, got {other:?}"),
    }
}

/// #1653, AC 2: a transport-silent stream is still killed on time -- the
/// calibration extends liveness, it does not abolish the kill. The
/// scripted transport resolves the response but never yields a body chunk,
/// so neither the wrapper (no bytes) nor the fold (no event items) re-arms
/// the clock; the short cap lands NoProgress on schedule.
#[test]
fn transport_silent_stream_still_trips_the_no_progress_cap() {
    let mut h = Harness::new();
    let token = Arc::new(CancelToken::new());
    let runtime = scripted_liveness_runtime(&token, || Box::pin(futures::stream::pending()));
    let outcome = h.run_with_caps(
        &h.request("go silent on the wire"),
        runtime,
        Arc::clone(&token),
        24,
        Some(Duration::from_millis(150)),
    );
    match &outcome.termination {
        Termination::NoProgress(detail) => {
            assert_eq!(detail.cap, Duration::from_millis(150));
            assert!(
                detail.silence >= detail.cap,
                "the measured silence covers the cap: {detail:?}"
            );
        }
        other => panic!("expected NoProgress, got {other:?}"),
    }
}

/// The freeze (ADR-0115): an approval pending past the cap does NOT kill
/// the turn -- the loop freezes the progress clock across the dispatch
/// (an approval pending on the condvar is a wait on an external
/// principal), and the turn resumes when the responder answers: the Deny
/// feeds back as a tool-level error, the loop self-corrects, the terminal
/// text lands. Ported from the retired yoagent suites (issue #928): the
/// behavior lives in the shared dispatch core, the pin lives here.
#[test]
fn approval_pending_survives_past_the_cap() {
    let mut h = Harness::new();
    let cli_tool = pandoc_tool();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[("tu_1", "pandoc", json!({"output": "out.pdf"}))],
        ),
        text_turn("denied, moving on."),
    ]);
    // The gate waits on the shared approval state while the responder
    // parks PAST the cap, then drives the Deny -- if the freeze were
    // missing, the no-progress clock would kill the turn mid-pending.
    let approval = Arc::new(ApprovalState::new());
    let sink = Arc::new(RecordingSink::default());
    // Park past the cap before answering: the 500 ms cap leaves headroom for
    // the unfrozen generation gaps outside the approval window (freeze
    // release to the next turn's first stream touch), which a 100 ms cap
    // tripped under full-suite load. 3x the cap keeps the #886 timing
    // budget's park/cap ratio.
    const CAP: Duration = Duration::from_millis(500);
    let park = CAP * 3;
    let responder = spawn_first_request_denier(&approval, &sink, park);
    let outcome = h.run_turn(
        &h.request_with_tools("call pandoc", &["pandoc"]),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
        24,
        Some(CAP),
        std::slice::from_ref(&cli_tool),
        approval.as_ref(),
        sink.as_ref(),
    );
    responder.join().unwrap();
    assert_eq!(
        outcome.termination,
        Termination::Text("denied, moving on.".into()),
        "the turn must survive a pending approval past the cap"
    );
    assert_eq!(
        outcome.trace.len(),
        1,
        "the denied call leaves exactly its resolved-deny row"
    );
}

/// The approval gate interleaves with a window resume (ADR-0128): the
/// denied call resolves inside the FIRST window, the window tops out, and
/// the reopened window converges -- the gate's freeze and the resume's
/// reopen compose, with the denied row on the one continuous trace.
#[test]
fn an_approval_gate_interleaves_with_a_window_resume() {
    let mut h = Harness::new();
    let cli_tool = pandoc_tool();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[("tu_1", "pandoc", json!({"output": "out.pdf"}))],
        ),
        text_turn("denied, moving on."),
    ]);
    let approval = Arc::new(ApprovalState::new());
    let sink = Arc::new(RecordingSink::default());
    let responder = spawn_first_request_denier(&approval, &sink, Duration::from_millis(50));
    // Cap 1: the denied batch is the first window's only turn, so the
    // terminal text lands in the RESUMED window.
    let outcome = h.run_turn(
        &h.request_with_tools("call pandoc", &["pandoc"]),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
        1,
        None,
        std::slice::from_ref(&cli_tool),
        approval.as_ref(),
        sink.as_ref(),
    );
    responder.join().unwrap();
    assert_eq!(
        outcome.termination,
        Termination::Text("denied, moving on.".into()),
        "the reopened window converges after the denial"
    );
    assert_eq!(
        outcome.trace.len(),
        1,
        "the denied call leaves exactly its resolved-deny row"
    );
}

/// The invalid-tool-call self-correction (issue #1625): a model reaching
/// for a tool outside the advertised table no longer fails the run -- the
/// Skip hook feeds back a synthetic error `tool_result` (the reason names
/// the hallucination and lists the advertised table), the next turn
/// self-corrects, and the trace renders the invalid call as an error row
/// on the hallucinating turn's own round. The `Fail` arm this retires
/// stays the honest default for a hook stack that chooses it (the
/// termination mapping's `UnknownToolCall` arm, unchanged).
#[test]
fn unknown_tool_call_feeds_back_and_self_corrects() {
    let mut h = Harness::new();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn("", None, &[("tu_1", "not_a_registered_tool", json!({}))]),
        text_turn("recovered without it."),
    ]);
    let outcome = h.run(
        &h.request("call something unknown"),
        mock_runtime(model.clone()),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("recovered without it.".into()),
        "the run self-corrects past the invalid call"
    );
    // The invalid turn's round survives on the synthetic row alone (the
    // turn streamed no thinking and no prose), wearing the hallucinated
    // name and the reason text in the ordinary failed-row shape.
    assert_eq!(outcome.trace.len(), 1, "{:?}", outcome.trace);
    let row = &outcome.trace[0].calls[0];
    assert_eq!(row.name, "not_a_registered_tool");
    assert!(!row.success, "the synthetic row is an error row");
    assert!(
        row.result_excerpt.contains("not_a_registered_tool"),
        "the anchor names the hallucination: {}",
        row.result_excerpt
    );
    assert!(
        row.result_excerpt.contains("available tools: ["),
        "the anchor lists the advertised table: {}",
        row.result_excerpt
    );
    assert!(
        row.failure_detail.is_some(),
        "the reason rides as the model-visible failure text too"
    );
    // The wire the self-correction rode (issue #1625's orphan-free pin):
    // the second request's history carries the rolled-back pair -- the
    // assistant turn with the invalid call, answered by the synthetic
    // error result -- so the invalid call id never stands orphaned.
    let wire =
        serde_json::to_string(&model.requests()[1].chat_history).expect("messages serialize");
    assert!(
        wire.contains("not_a_registered_tool"),
        "the hallucinated name rides both the call and its answer: {wire}"
    );
    assert!(
        wire.contains("does not exist"),
        "the synthetic error text answers the invalid call: {wire}"
    );
    assert!(
        wire.matches("tu_1").count() >= 2,
        "the call id is answered (assistant call + user result), never orphaned: {wire}"
    );
}

/// A sub-agent's hallucinated tool name self-corrects inside the
/// delegation (issue #1625): the same Skip resolver registers on the
/// sub-agent's run, so the invalid call feeds back within the sub-agent's
/// own loop -- the delegation never fails on it, the sub-agent's report
/// lands, and the hallucination surfaces as the error row on the nested
/// sub-trace's round.
#[test]
fn subagent_unknown_tool_call_self_corrects_inside_the_delegation() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "count the rows"}))],
        ),
        // The sub-agent's first turn hallucinates a name outside its
        // sub-face; its second turn delivers the report.
        batch_turn("", None, &[("tu_s1", "not_on_any_face", json!({}))]),
        text_turn("sub report"),
        text_turn("main done"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "count"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("main done".into()),
        "the delegation survived the sub-agent's hallucination"
    );
    // The delegation entry lands succeeded with the report; its nested
    // sub-trace carries the hallucinating round's synthetic error row.
    let entry = &outcome.trace[0].calls[0];
    assert_eq!(entry.name, "analyst");
    assert!(entry.success, "the delegation itself succeeds");
    let sub = entry
        .sub_trace
        .as_ref()
        .expect("the sub-agent's rounds ride the delegation entry");
    assert_eq!(sub.len(), 1, "{sub:?}");
    let row = &sub[0].calls[0];
    assert_eq!(row.name, "not_on_any_face");
    assert!(!row.success);
    assert!(
        row.result_excerpt.contains("available tools: ["),
        "the sub-agent's reason lists its own sub-face: {}",
        row.result_excerpt
    );
}

/// The layer's own history conversion -- the ADR-0116 diagnostic-probe
/// contract at its source. The runtime suites' harness requests start
/// fresh conversations, so rig-assembled histories never exercise this
/// conversion; this pin drives it directly. Consecutive tool results from
/// one assistant batch merge into ONE rig user message, never split across
/// user turns -- the wire shape whose absence was the
/// >=2-tool-calls 400 fault (a split here is exactly that fault's return).
#[test]
fn to_rig_history_merges_batch_results_into_one_user_message() {
    use crate::provider::tool_calling::ThinkingBlock;
    use crate::session::loop_runtime::model::to_rig_history;
    let messages = vec![
        ToolTurnMessage::user("first question"),
        ToolTurnMessage::Assistant {
            text: None,
            tool_calls: vec![
                crate::provider::tool_calling::ToolUse {
                    id: "tu_1".into(),
                    name: "explore".into(),
                    input: json!({"sql": "SELECT 1 AS a"}),
                },
                crate::provider::tool_calling::ToolUse {
                    id: "tu_2".into(),
                    name: "explore".into(),
                    input: json!({"sql": "SELECT 2 AS b"}),
                },
            ],
            thinking: vec![ThinkingBlock::Thinking {
                thinking: "plan".into(),
                signature: "sig".into(),
            }],
        },
        ToolTurnMessage::ToolResult {
            tool_use_id: "tu_1".into(),
            content: "one".into(),
            is_error: false,
        },
        ToolTurnMessage::ToolResult {
            tool_use_id: "tu_2".into(),
            content: "two".into(),
            is_error: false,
        },
        ToolTurnMessage::user("next question"),
    ];
    let history = to_rig_history(&messages);
    // [User, Assistant(thinking + 2 calls), User(merged results), User]:
    // the two results ride exactly one user message between the batch and
    // the next question.
    let user_messages: Vec<&Vec<UserContent>> = history
        .iter()
        .filter_map(|m| match m {
            Message::User { content } => Some(content),
            _ => None,
        })
        .collect();
    assert_eq!(
        user_messages.len(),
        3,
        "three user turns: question, merged results, next question"
    );
    let result_blocks = user_messages[1]
        .iter()
        .filter(|b| matches!(b, UserContent::ToolResult(_)))
        .count();
    assert_eq!(
        result_blocks, 2,
        "both batch results ride ONE user message, never split"
    );
}

/// The empty-string-to-absent signature boundary the shared
/// thinking_to_reasoning helper exists to enforce, driven directly in the
/// history direction: a paired signature rides through as Some, an empty
/// signature converts to absent (never Some("")), and redacted data
/// passes through verbatim. The helper being shared, the same shape
/// governs the outcome direction; the reverse round-trip pin below
/// covers the opposite conversion without routing through the helper.
#[test]
fn to_rig_history_maps_empty_signature_to_absent_and_keeps_signed() {
    use crate::provider::tool_calling::ThinkingBlock;
    use crate::session::loop_runtime::model::to_rig_history;
    use rig_core::message::{AssistantContent, Reasoning, ReasoningContent};

    let messages = vec![ToolTurnMessage::Assistant {
        text: None,
        tool_calls: vec![],
        thinking: vec![
            ThinkingBlock::Thinking {
                thinking: "signed".into(),
                signature: "sig".into(),
            },
            ThinkingBlock::Thinking {
                thinking: "unsigned".into(),
                signature: String::new(),
            },
            ThinkingBlock::Redacted {
                data: "opaque".into(),
            },
        ],
    }];
    let history = to_rig_history(&messages);
    let Message::Assistant { content, .. } = &history[0] else {
        panic!("the assistant turn converts to one rig assistant message");
    };
    let reasoning: Vec<&Reasoning> = content
        .iter()
        .filter_map(|c| match c {
            AssistantContent::Reasoning(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(reasoning.len(), 3, "one reasoning entry per thinking block");
    assert!(
        matches!(
            &reasoning[0].content[..],
            [ReasoningContent::Text { text, signature }]
                if text == "signed" && signature == &Some("sig".to_string())
        ),
        "a paired signature rides through: {:?}",
        reasoning[0]
    );
    assert!(
        matches!(
            &reasoning[1].content[..],
            [ReasoningContent::Text { text, signature }]
                if text == "unsigned" && signature.is_none()
        ),
        "an empty signature becomes absent, never Some(empty): {:?}",
        reasoning[1]
    );
    assert!(
        matches!(
            &reasoning[2].content[..],
            [ReasoningContent::Redacted { data }] if data == "opaque"
        ),
        "redacted data passes through verbatim: {:?}",
        reasoning[2]
    );
}

/// The bridge's reverse conversion, which the harness never drives past a
/// turn-one fault: a rig assistant turn carrying thinking blocks converts
/// back onto the app vocabulary with the blocks intact, signatures
/// round-tripping through the empty-string-to-absent boundary.
#[test]
fn to_app_messages_round_trips_thinking_blocks() {
    use crate::provider::tool_calling::ThinkingBlock;
    use crate::session::loop_runtime::model::to_app_messages;
    use rig_core::message::{AssistantContent, Reasoning, ReasoningContent};
    let history = vec![Message::Assistant {
        id: None,
        content: vec![
            AssistantContent::Reasoning(Reasoning::new_with_signature(
                "signed",
                Some("sig".to_string()),
            )),
            AssistantContent::Reasoning(Reasoning::new_with_signature("unsigned", None)),
            AssistantContent::Reasoning(Reasoning {
                id: None,
                content: vec![ReasoningContent::Redacted {
                    data: "opaque".into(),
                }],
            }),
            AssistantContent::text("prose"),
        ],
    }];
    let converted = to_app_messages(&history);
    let ToolTurnMessage::Assistant { text, thinking, .. } = &converted[0] else {
        panic!("the assistant turn converts to the app assistant shape");
    };
    assert_eq!(text.as_deref(), Some("prose"));
    assert_eq!(
        thinking,
        &vec![
            ThinkingBlock::Thinking {
                thinking: "signed".into(),
                signature: "sig".into(),
            },
            ThinkingBlock::Thinking {
                thinking: "unsigned".into(),
                signature: String::new(),
            },
            ThinkingBlock::Redacted {
                data: "opaque".into(),
            },
        ],
        "absent signatures land as empty strings, redacted blocks stay redacted"
    );
}

// ---------------------------------------------------------------------------
// Named delegation (issue #933, ADR-0117): the mock model's script queue is
// SHARED between the main loop and every sub-agent (one ModelHandle, one
// Arc'd state), so the scripts below read in global consumption order --
// the main turn's calls, then each delegated sub-agent's turns as the
// sequential executor reaches them, then the main loop's continuation.
// ---------------------------------------------------------------------------

/// The fixture spec: one enabled definition named `analyst`, unbound.
fn analyst_spec() -> crate::agents::DelegationSpec {
    crate::agents::DelegationSpec {
        name: "analyst".to_string(),
        description: "Open-ended analysis delegate.".to_string(),
        preamble: "You are a focused analyst.".to_string(),
        skill_injections: Vec::new(),
    }
}

/// A main-loop turn whose tool table also advertises the harness's seeded
/// delegation specs (the direct-list the session assembly performs).
fn delegation_request(h: &Harness, question: &str) -> ToolTurnRequest {
    let mut request = h.request(question);
    for spec in &h.delegations {
        request.tools.push(spec.tool_definition());
    }
    request
}

/// The fixture spec's bound variant (PR #947 review Important 1): two
/// injections in mark order, for pinning the render at the wiring site.
fn bound_analyst_spec() -> crate::agents::DelegationSpec {
    crate::agents::DelegationSpec {
        skill_injections: vec![
            crate::agents::SkillInjection {
                id: "sql".to_string(),
                body: "Prefer CTEs.".to_string(),
            },
            crate::agents::SkillInjection {
                id: "pdf-tools".to_string(),
                body: "Extract tables first.".to_string(),
            },
        ],
        ..analyst_spec()
    }
}

/// The bound injections reach the sub-agent's system prompt in mark order
/// (PR #947 review Important 1): the wiring site renders
/// `subagent_preamble` into the agent construction, so the delegated
/// turn's request carries both skill sections, in the order the spec
/// lists them -- dropping the render (or reversing it) fails here.
#[test]
fn delegation_renders_the_bound_injections_into_the_subagent_prompt() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![bound_analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "count the rows"}))],
        ),
        text_turn("sub done"),
        text_turn("main done"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "count"),
        mock_runtime(model.clone()),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(outcome.termination, Termination::Text("main done".into()));
    // The sub-agent's turn is the second request through the shared mock
    // (the main delegate turn went first); its system prompt is the
    // rendered injection set -- both sections, in mark order, bodies
    // included.
    let sub_request = &model.requests()[1];
    let rendered = sub_request
        .chat_history
        .iter()
        .find_map(|m| match m {
            Message::System { content } => Some(content.as_str()),
            _ => None,
        })
        .expect("the sub-agent turn carries its rendered system prompt");
    let sql = rendered
        .find("# Skill: sql")
        .expect("the sql section renders");
    let pdf = rendered
        .find("# Skill: pdf-tools")
        .expect("the pdf-tools section renders");
    assert!(
        sql < pdf,
        "mark order is the render order (sql first, pdf-tools second)"
    );
    assert!(rendered.contains("Prefer CTEs."));
    assert!(rendered.contains("Extract tables first."));
}

/// The happy delegation path plus the AC #5 numbering pin: the main model
/// delegates, the sub-agent runs over the SHARED face (its materialize
/// dispatches through the same server), reports back, and the main loop's
/// own later materialize continues the SAME monotonic `result_N` sequence
/// -- result_2 inside the sub-agent, result_3 after it, one numberer, one
/// promotion list, in dispatch order.
#[test]
fn delegation_runs_a_subagent_over_the_shared_face_with_one_numberer() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate the count",
            None,
            &[(
                "tu_d1",
                "analyst",
                json!({"prompt": "count the rows and materialize the count"}),
            )],
        ),
        // The sub-agent turns, consumed while the delegation callback runs.
        batch_turn(
            "sub: materialize",
            None,
            &[(
                "tu_s1",
                "materialize",
                json!({"sql": "SELECT count(*) AS n FROM result_1"}),
            )],
        ),
        text_turn("sub promoted result_2"),
        // The main loop resumes after the delegation returned.
        batch_turn(
            "main: materialize too",
            None,
            &[(
                "tu_m1",
                "materialize",
                json!({"sql": "SELECT count(*) AS n FROM result_1"}),
            )],
        ),
        text_turn("done with result_3"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "count and materialize"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("done with result_3".into())
    );
    // One numberer: the sub-agent promotion landed first (result_2), the
    // main loop continues after it (result_3) -- monotonic across the
    // delegation boundary, in dispatch order.
    let promoted: Vec<&str> = outcome
        .promotions
        .iter()
        .map(|p| p.dataset.reference_name.as_str())
        .collect();
    assert_eq!(promoted, vec!["result_2", "result_3"]);
    // The main trace carries the delegation as ONE call row on its round;
    // the sub-agent's rounds hang under it as the NESTED sub-trace
    // (ADR-0117 Decision 6, issue #934), never as additional flat rows.
    assert_eq!(outcome.trace.len(), 2, "main rounds only");
    let round1 = &outcome.trace[0];
    assert_eq!(round1.calls.len(), 1);
    assert_eq!(round1.calls[0].name, "analyst");
    assert!(round1.calls[0].success, "the delegation reported back");
    assert!(
        round1.calls[0]
            .result_excerpt
            .contains("sub promoted result_2"),
        "the report rides the excerpt: {}",
        round1.calls[0].result_excerpt
    );
    // The nested sub-trace: the sub-agent's tool-bearing round with its
    // executed materialize (the result_2 promotion) under the entry.
    let sub = round1.calls[0]
        .sub_trace
        .as_ref()
        .expect("the sub-trace hangs under the delegation entry");
    assert_eq!(sub.len(), 1, "one sub round (the tool-bearing turn)");
    assert_eq!(sub[0].calls.len(), 1);
    assert_eq!(sub[0].calls[0].name, "materialize");
    assert!(sub[0].calls[0].success, "the sub-agent's call succeeded");
    assert_eq!(outcome.trace[1].calls[0].name, "materialize");

    // Live card <-> persisted row are same-source (PR #944 review Advisory
    // G): every call the rail saw as a completed card also lands in the
    // record -- the delegation itself, then the main loop's own. The
    // sub-agent's calls no longer run on the main rail at all (issue #1359):
    // their card pair rides tagged sub-events into the delegation's live
    // panel, carrying the SAME id the delegation's own started phase carried,
    // while the record-side landing under the delegation entry is the
    // sub_trace assertion above.
    let mut delegation_id: Option<String> = None;
    let mut tagged: Vec<(String, &str)> = Vec::new();
    let mut completed_names: Vec<String> = Vec::new();
    for p in h.phases.lock().unwrap().iter() {
        match p {
            TurnPhase::ToolCallStarted {
                id: Some(id), name, ..
            } if name == "analyst" => delegation_id = Some(id.clone()),
            TurnPhase::DelegationSubEvent {
                delegation_id: id,
                phase,
            } => {
                let kind = match phase.as_ref() {
                    TurnPhase::ToolCallStarted { name, .. } if name == "materialize" => "started",
                    TurnPhase::ToolCallCompleted(view) if view.name == "materialize" => "completed",
                    _ => continue,
                };
                tagged.push((id.clone(), kind));
            }
            TurnPhase::ToolCallCompleted(view) => completed_names.push(view.name.clone()),
            _ => {}
        }
    }
    assert_eq!(
        completed_names,
        vec!["analyst".to_string(), "materialize".to_string()],
        "the main rail carries only its own completions: the delegation row, then the main loop's materialize"
    );
    let id = delegation_id.expect("the delegation's started phase carried its id");
    assert_eq!(
        tagged,
        vec![(id.clone(), "started"), (id, "completed")],
        "the sub-agent's call pair rides tagged sub-events with the delegation's id (issue #1359)"
    );
}

/// The sub-agent skill fixture (issue #985): one spec-valid skill with a
/// body + one attachment file, over a caller-owned tempdir.
struct SkillFixture {
    root: std::path::PathBuf,
    _dir: TempDir,
}

impl SkillFixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let skill_dir = dir.path().join("sql-coach");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: sql-coach\ndescription: Coach SQL.\n---\nName the method.\n",
        )
        .unwrap();
        std::fs::write(skill_dir.join("notes.md"), "Prefer CTEs over subqueries.\n").unwrap();
        Self {
            root: dir.path().to_path_buf(),
            _dir: dir,
        }
    }
}

/// The #985 core path, end to end over the shared dispatch server: the
/// delegated sub-agent carries the discovery index in its system prompt,
/// calls `invoke_skill` (the body enters the SUB-agent's context through
/// its own tool result), then reads the skill's attachment in the SAME
/// turn (the read gate unions the parent turn's pending, where the
/// sub-agent's invocation landed with `via_subagent` attribution).
#[test]
fn a_subagent_invokes_a_skill_and_reads_its_attachment_in_the_same_turn() {
    let fx = SkillFixture::new();
    let mut h = Harness::new();
    h.delegations = vec![analyst_spec()];
    h.read_root = fx.root.clone();
    h.skill_snapshot = vec!["sql-coach".to_string()];
    h.skills = crate::skills::prompt::resolve_prompt_fragments(
        &fx.root,
        std::path::Path::new(""),
        &h.skill_snapshot,
    );
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[(
                "tu_d1",
                "analyst",
                json!({"prompt": "use the sql-coach skill"}),
            )],
        ),
        // The sub-agent's tool-bearing turn: invoke, then read the
        // attachment the body points at -- sequential in one batch.
        batch_turn(
            "sub: invoke then read",
            None,
            &[
                ("tu_s1", "invoke_skill", json!({"id": "sql-coach"})),
                (
                    "tu_s2",
                    "read_skill_file",
                    json!({"id": "sql-coach", "path": "notes.md"}),
                ),
            ],
        ),
        text_turn("sub coached"),
        text_turn("main done"),
    ]);
    // The turn's table mirrors the assembly the snapshot gate produces:
    // invoke_skill + read_skill_file mount because the snapshot is
    // non-empty; the sub-face inherits both by subtraction.
    let mut request = delegation_request(&h, "coach me");
    request
        .tools
        .push(crate::skills::invocation::invoke_skill_definition());
    request
        .tools
        .push(crate::skills::read::read_skill_file_definition());
    let outcome = h.run(
        &request,
        mock_runtime(model.clone()),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(outcome.termination, Termination::Text("main done".into()));
    // The sub-agent's FIRST request (index 1) carries the rendered preamble:
    // the discovery index, same bytes as the main face's system prompt.
    let sub_first = &model.requests()[1];
    let system = sub_first
        .chat_history
        .iter()
        .find_map(|m| match m {
            Message::System { content } => Some(content.as_str()),
            _ => None,
        })
        .expect("the sub-agent's system prompt");
    assert!(
        system.contains("【可用技能】"),
        "the discovery index rides the sub-agent's preamble"
    );
    assert!(
        system.contains("- `sql-coach` — Coach SQL."),
        "the index row is the main-face shape"
    );
    // The sub-agent's SECOND request (index 2) carries the tool results of
    // its first turn -- the invocation body entered the SUB-agent's context
    // through its own tool result, and the attachment read served its bytes.
    let sub_second = &model.requests()[2];
    let history_debug = format!("{:?}", sub_second.chat_history);
    assert!(
        history_debug.contains("Name the method."),
        "the invocation body rode the sub-agent's own tool result"
    );
    assert!(
        history_debug.contains("Prefer CTEs over subqueries."),
        "the same-turn attachment read served the file's bytes"
    );
    // The invocation landed on the PARENT turn's pending with the
    // sub-agent attribution (issue #985): agent actor, `via_subagent` name,
    // invocation-time hash, exactly one record (the read is not an
    // invocation).
    assert_eq!(h.landed_invocations.len(), 1);
    let record = &h.landed_invocations[0];
    assert_eq!(record.id, "sql-coach");
    assert_eq!(record.body, "Name the method.\n");
    assert_eq!(record.actor, crate::model::SkillLifecycleActor::Agent);
    assert_eq!(record.via_subagent.as_deref(), Some("analyst"));
    assert!(!record.content_hash.is_empty());
    // Both sub-face calls succeeded under the delegation entry.
    let sub = outcome.trace[0].calls[0]
        .sub_trace
        .as_ref()
        .expect("the sub-trace hangs under the delegation entry");
    let calls: Vec<(&str, bool)> = sub[0]
        .calls
        .iter()
        .map(|c| (c.name.as_str(), c.success))
        .collect();
    assert_eq!(
        calls,
        vec![("invoke_skill", true), ("read_skill_file", true)],
        "the sub-agent's invoke + same-turn read both succeeded"
    );
}

/// AC #3: the same-batch width cap. One model turn carries nine delegation
/// calls; under the pinned sequential execution the first eight run (each
/// consuming its sub-agent script) and the ninth is REFUSED with an
/// explicit text naming the cap -- the row lands failed, the turn itself
/// stays healthy, and the main model reads the refusal and continues.
#[test]
fn the_ninth_delegation_of_one_batch_is_refused_with_an_explicit_text() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let mut calls = Vec::new();
    for n in 1..=9usize {
        calls.push((
            format!("tu_d_{n}"),
            "analyst",
            json!({ "prompt": format!("task number {n}") }),
        ));
    }
    let borrowable: Vec<(&str, &str, JsonValue)> = calls
        .iter()
        .map(|(id, name, args)| (id.as_str(), *name, args.clone()))
        .collect();
    let mut script = vec![batch_turn("delegate nine", None, &borrowable)];
    for n in 1..=8 {
        script.push(text_turn(&format!("sub report {n}")));
    }
    script.push(text_turn("carried on after the refusals"));
    let model = MockCompletionModel::from_stream_turns(script);
    let outcome = h.run(
        &delegation_request(&h, "nine delegations"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("carried on after the refusals".into()),
        "the refusal is a tool result, never a turn failure"
    );
    let round1 = &outcome.trace[0];
    assert_eq!(round1.calls.len(), 9, "every call keeps its honest row");
    let succeeded = round1.calls.iter().filter(|c| c.success).count();
    assert_eq!(succeeded, 8, "the first eight delegations ran");
    let ninth = &round1.calls[8];
    assert!(!ninth.success, "the ninth is refused");
    assert!(
        ninth.result_excerpt.contains("delegation refused"),
        "the refusal names itself: {}",
        ninth.result_excerpt
    );
    assert!(
        ninth.result_excerpt.contains("8"),
        "the refusal names the cap: {}",
        ninth.result_excerpt
    );
}

/// AC #4: a sub-agent that burns its whole step budget feeds an honest
/// failure TEXT back through the tool result -- the main turn keeps
/// running and converges afterwards; the failed delegation row carries
/// the budget wording. (The sub-agent repeated calls use DISTINCT
/// arguments so the dispatch seam identical-arguments screen stays out of
/// the picture -- this pin owns the step-cap path.) The sub-agent's first
/// round MATERIALIZES before the burn, so the pin also carries the orphan
/// note (PR #944 review Advisory G): the promotion entered the shared
/// working set with no visible producer in the report -- the failure text
/// names it -- and the burned rounds persist under the entry.
#[test]
fn a_subagent_step_cap_failure_feeds_back_without_escalating_the_turn() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let mut script = vec![batch_turn(
        "delegate",
        None,
        &[(
            "tu_d1",
            "analyst",
            json!({"prompt": "materialize then explore forever"}),
        )],
    )];
    script.push(batch_turn(
        "sub round 1",
        None,
        &[(
            "tu_s1",
            "materialize",
            json!({"sql": "SELECT count(*) AS n FROM result_1"}),
        )],
    ));
    for n in 2..=10usize {
        script.push(batch_turn(
            &format!("sub round {n}"),
            None,
            &[("tu_s", "explore", json!({ "sql": format!("SELECT {n}") }))],
        ));
    }
    script.push(text_turn("recovered after the sub-agent failed"));
    let model = MockCompletionModel::from_stream_turns(script);
    let outcome = h.run(
        &delegation_request(&h, "delegate then recover"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("recovered after the sub-agent failed".into()),
        "the sub-agent cap is a tool-level failure, never the turn own"
    );
    assert_eq!(
        outcome.trace.len(),
        1,
        "the delegation round alone: the terminal text turn opens no round"
    );
    let row = &outcome.trace[0].calls[0];
    assert_eq!(row.name, "analyst");
    assert!(!row.success, "the budget exhaustion is a failed row");
    assert!(
        row.result_excerpt.contains("did not converge"),
        "the failure words the budget: {}",
        row.result_excerpt
    );
    assert!(
        row.result_excerpt
            .contains("promoted before dying: result_2"),
        "the orphan note names the promotion that outlived the run: {}",
        row.result_excerpt
    );
    // The burned rounds persist under the failed entry: the sub-agent's
    // whole trajectory (the materialize + the explores) stays answerable.
    let sub = row
        .sub_trace
        .as_ref()
        .expect("the burned rounds hang under the failed delegation entry");
    assert_eq!(sub.len(), 10, "one round per burned step");
    assert_eq!(sub[0].calls[0].name, "materialize");
}

/// AC #6: cancellation forwarded into a running sub-agent lands the WHOLE
/// turn Cancelled. The token fires during the sub-agent first generation
/// (the bridged provider second call overall); the sub-agent next dispatch
/// is gate-cancelled, its watcher hook stops it at the following
/// model-call checkpoint, and the main loop own checkpoint lands the
/// ADR-0021 cancel -- the delegation machinery adds no second cancel
/// vocabulary.
#[test]
fn a_cancel_during_the_subagent_lands_the_whole_turn_cancelled() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let token = Arc::new(CancelToken::new());
    let provider = BlockingProvider::new(vec![
        Ok(ToolTurnOutcome {
            thinking: Vec::new(),
            reply: ToolTurnReply::ToolCalls {
                text: None,
                calls: vec![crate::provider::tool_calling::ToolUse {
                    id: "tu_d1".into(),
                    name: "analyst".into(),
                    input: json!({"prompt": "explore the data"}),
                }],
            },
        }),
        // The sub-agent first turn asks for a real dispatch; the token
        // fires while this generation is in flight.
        Ok(ToolTurnOutcome {
            thinking: Vec::new(),
            reply: ToolTurnReply::ToolCalls {
                text: None,
                calls: vec![crate::provider::tool_calling::ToolUse {
                    id: "tu_s1".into(),
                    name: "explore".into(),
                    input: json!({"sql": "SELECT count(*) FROM result_1"}),
                }],
            },
        }),
    ])
    .with_fire_cancel_on(2, Arc::clone(&token));
    let outcome = h.run(
        &delegation_request(&h, "delegate then cancel"),
        bridged_runtime(Arc::new(provider) as Arc<dyn Provider>),
        token,
    );
    assert_eq!(outcome.termination, Termination::Cancelled);
    // The checkpoint-path landing (PR #946 review Important 3): the token
    // fires mid-generation, the sub-agent's own watcher aborts its in-flight
    // request, and the run RETURNS through the checkpoint exit -- the
    // normal collection then lands the cancelled entry (the aborted
    // vocabulary, no sub-trace: nothing completed). The Drop-guard arm --
    // the driver abandoning the future outright -- is the next test.
    let row = outcome
        .trace
        .iter()
        .flat_map(|round| &round.calls)
        .find(|call| call.name == "analyst")
        .expect("the cancelled delegation still lands its trace row");
    assert!(!row.success);
    assert!(
        row.result_excerpt.contains("aborted: cancelled"),
        "the cancelled collection words itself as an abort: {}",
        row.result_excerpt
    );
}

/// The abandonment guard's Drop arm (PR #946 review Important 3): a cancel
/// that lands while the sub-agent is parked on a GATED call's result -- no
/// generation in flight for its own watcher to abort -- is the one window
/// where the driver's notify wins the race and DROPS the delegation's
/// future tree mid-run. The guard then collects and lands the cancelled
/// entry itself: the completed first round (a real explore over result_1)
/// rides under it as the nested sub-trace, instead of vanishing with the
/// dropped future while the trace loses the row entirely. The gated card
/// never resolves -- the cancel is the user's answer to it.
#[test]
fn an_abandoned_delegation_keeps_its_completed_calls_under_the_entry() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let cli_tool = pandoc_tool();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[(
                "tu_d1",
                "analyst",
                json!({"prompt": "explore then convert"}),
            )],
        ),
        // The sub-agent's first round: a real dispatch that completes (its
        // entry pairs with the fold's result event).
        batch_turn(
            "",
            None,
            &[(
                "tu_s1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
        ),
        // The sub-agent's second round: the GATED tool -- the dispatch
        // parks on the approval condvar and the sub parks on its result,
        // which is where the cancel below abandons the run.
        batch_turn(
            "",
            None,
            &[("tu_s2", "pandoc", json!({"output": "out.pdf"}))],
        ),
    ]);
    let approval = Arc::new(ApprovalState::new());
    let sink = Arc::new(RecordingSink::default());
    let token = Arc::new(CancelToken::new());
    // The user's stop: request the token shortly after the gated card
    // appears. The sub is parked on the gated call's result with no
    // generation in flight, so its own watcher has no checkpoint to abort
    // -- the driver's notify wins and drops the delegation future
    // mid-run, deterministically (mutation-verified: disarming the guard
    // reddens this pin).
    let stopper = {
        let sink = Arc::clone(&sink);
        let token = Arc::clone(&token);
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            loop {
                if !sink.request_ids.lock().unwrap().is_empty() {
                    std::thread::sleep(Duration::from_millis(100));
                    token.request();
                    return;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    panic!("no approval card arrived");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };
    let mut request = delegation_request(&h, "delegate then stop mid-approval");
    request.tools.push(ToolDefinition {
        name: "pandoc".into(),
        description: "test-external tool".into(),
        input_schema: json!({"type": "object"}),
    });
    let outcome = h.run_turn(
        &request,
        mock_runtime(model),
        Arc::clone(&token),
        24,
        None,
        std::slice::from_ref(&cli_tool),
        approval.as_ref(),
        sink.as_ref(),
    );
    stopper.join().unwrap();
    assert_eq!(outcome.termination, Termination::Cancelled);
    let row = outcome
        .trace
        .iter()
        .flat_map(|round| &round.calls)
        .find(|call| call.name == "analyst")
        .expect("the abandoned delegation still lands its trace row");
    assert!(!row.success);
    assert!(
        row.result_excerpt.contains("aborted: cancelled"),
        "the abandoned collection words itself as an abort: {}",
        row.result_excerpt
    );
    let sub = row
        .sub_trace
        .as_ref()
        .expect("the completed first round rides the cancelled entry");
    assert!(
        sub.iter()
            .any(|round| round.calls.iter().any(|c| c.name == "explore")),
        "the sub-agent's completed explore stays under the entry"
    );
}

/// The approval-origin wiring pin (issue #934, PR #946 review Important 1):
/// a sub-agent's gated call carries its delegator's name onto the approval
/// card END TO END -- the sub-face's dispatch names the sub-agent, the
/// shared dispatch core threads it onto the request, and the emitted card
/// body reads it (the frontend renders "Sub-agent X wants to call Y" from
/// this wire field). A main-loop call in the SAME turn carries no origin
/// (the None half), so the pin covers both arms of the wiring. The gated
/// tool is a CLI tool the harness cannot actually run -- the responder
/// allows, the spawn fails as a route error, and the models converge on
/// their scripted next turns; only the cards are under test.
#[test]
fn subagent_gated_calls_carry_their_originator_onto_the_card() {
    let mut h = Harness::new();
    h.delegations = vec![analyst_spec()];
    let cli_tool = pandoc_tool();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "convert the sheet"}))],
        ),
        // The sub-agent's first turn calls the GATED tool -- its card is
        // the pin's subject.
        batch_turn(
            "",
            None,
            &[("tu_s1", "pandoc", json!({"output": "sub.pdf"}))],
        ),
        text_turn("converted under delegation."),
        // The main loop then calls the same gated tool itself -- its card
        // must carry NO originator.
        batch_turn(
            "",
            None,
            &[("tu_2", "pandoc", json!({"output": "main.pdf"}))],
        ),
        text_turn("done both ways."),
    ]);
    let approval = Arc::new(ApprovalState::new());
    let sink = Arc::new(RecordingSink::default());
    let responder = {
        let approval = Arc::clone(&approval);
        let sink = Arc::clone(&sink);
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            let mut answered = 0;
            while answered < 2 {
                let ids = sink.request_ids.lock().unwrap().clone();
                if ids.len() > answered {
                    approval
                        .respond(ids[answered], ApprovalResponse::AllowOnce)
                        .expect("respond ok");
                    answered += 1;
                    continue;
                }
                if start.elapsed() > Duration::from_secs(5) {
                    panic!("only {answered} approval requests arrived");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };
    // The request must advertise the CLI tool alongside the delegation
    // spec, so the subtracted sub-face carries it (the model-facing table
    // and the CLI config are the two halves of a gated external call).
    let mut request = delegation_request(&h, "delegate a conversion");
    request.tools.push(ToolDefinition {
        name: "pandoc".into(),
        description: "test-external tool".into(),
        input_schema: json!({"type": "object"}),
    });
    let outcome = h.run_turn(
        &request,
        mock_runtime(model),
        Arc::new(CancelToken::new()),
        24,
        None,
        std::slice::from_ref(&cli_tool),
        approval.as_ref(),
        sink.as_ref(),
    );
    responder.join().unwrap();
    assert_eq!(
        outcome.termination,
        Termination::Text("done both ways.".into()),
        "both gated calls feed back and the turn converges"
    );
    let origins = sink.origins.lock().unwrap().clone();
    assert_eq!(
        origins,
        vec![Some("analyst".to_string()), None],
        "the sub-agent's card names its delegator; the main loop's carries none"
    );
}

/// AC #4 (the provider-fault arm): a sub-agent whose model call faults
/// feeds the honest failure text back through the tool result -- the main
/// turn stays healthy and converges on its own next reply. The bridged
/// provider scripts the sub-agent first generation to fail outright.
#[test]
fn a_subagent_provider_fault_feeds_back_without_escalating_the_turn() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let provider = BlockingProvider::new(vec![
        Ok(ToolTurnOutcome {
            thinking: Vec::new(),
            reply: ToolTurnReply::ToolCalls {
                text: None,
                calls: vec![crate::provider::tool_calling::ToolUse {
                    id: "tu_d1".into(),
                    name: "analyst".into(),
                    input: json!({"prompt": "try to explore"}),
                }],
            },
        }),
        // The sub-agent first generation faults (the provider-error arm of
        // the failure vocabulary).
        Err(ProviderError::Unavailable("provider exploded".into())),
        Ok(ToolTurnOutcome {
            thinking: Vec::new(),
            reply: ToolTurnReply::Text("recovered after the provider fault".into()),
        }),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "delegate then survive"),
        bridged_runtime(Arc::new(provider) as Arc<dyn Provider>),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("recovered after the provider fault".into()),
        "the provider fault inside the sub-agent is a tool-level failure"
    );
    let row = &outcome.trace[0].calls[0];
    assert_eq!(row.name, "analyst");
    assert!(!row.success);
    assert!(
        row.result_excerpt.contains("sub-agent failed"),
        "the failure words itself: {}",
        row.result_excerpt
    );
}

/// Review Critical 1 (#944): a mixed batch with a gateway call BEFORE the
/// delegation call must keep every main-trace row's identity. The shared
/// completion queue was one blind FIFO across two consumer families, so the
/// sub-agent's fold stole the earlier sibling's queued entry (rig surfaces
/// a batch's results only after the whole batch settles): the main agent's
/// materialize row vanished and the row carried the sub-agent's entry
/// instead, with the count pairing balanced and nothing logged. This pin
/// owns the observable contract row by row: each row's summary carries its
/// own call's SQL, and the promotions keep their dispatch order.
#[test]
fn a_mixed_batch_keeps_every_main_row_identity() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "gateway call before the delegation",
            None,
            &[
                (
                    "tu_a1",
                    "materialize",
                    json!({"sql": "SELECT count(*) AS main_count FROM result_1"}),
                ),
                (
                    "tu_d1",
                    "analyst",
                    json!({"prompt": "count and materialize the count"}),
                ),
            ],
        ),
        // The sub-agent's own materialize, consumed inside the delegation
        // callback (its entry must land on the DISCARDED local sub fold,
        // never on the main trace's gateway row).
        batch_turn(
            "sub: materialize",
            None,
            &[(
                "tu_s1",
                "materialize",
                json!({"sql": "SELECT count(*) AS sub_count FROM result_1"}),
            )],
        ),
        text_turn("sub reported"),
        // The main loop's own second materialize, after the delegation.
        batch_turn(
            "main: materialize again",
            None,
            &[(
                "tu_a2",
                "materialize",
                json!({"sql": "SELECT count(*) AS main2_count FROM result_1"}),
            )],
        ),
        text_turn("done"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "mix then delegate"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(outcome.termination, Termination::Text("done".into()));
    // Row identity: the gateway row keeps its OWN SQL on its own row.
    let round1 = &outcome.trace[0];
    assert_eq!(round1.calls.len(), 2);
    assert_eq!(round1.calls[0].name, "materialize");
    assert!(
        round1.calls[0].summary.contains("main_count"),
        "the gateway row carries the main agent's SQL: {}",
        round1.calls[0].summary
    );
    assert!(
        !round1.calls[0].summary.contains("sub_count"),
        "the sub-agent's SQL must not reach the gateway row: {}",
        round1.calls[0].summary
    );
    assert_eq!(round1.calls[1].name, "analyst");
    assert!(round1.calls[1].success);
    assert!(
        round1.calls[1].result_excerpt.contains("sub reported"),
        "the delegation row carries the report: {}",
        round1.calls[1].result_excerpt
    );
    // A clean report (its last turn stopped normally) carries no marker:
    // the marker keys on the observed Length stop alone, never on the
    // run merely having finished.
    assert!(
        !round1.calls[1]
            .result_excerpt
            .contains(super::truncation::TRUNCATED_REPLY_MARKER),
        "a clean report carries no truncation marker: {}",
        round1.calls[1].result_excerpt
    );
    let round2 = &outcome.trace[1];
    assert_eq!(round2.calls.len(), 1);
    assert_eq!(round2.calls[0].name, "materialize");
    assert!(
        round2.calls[0].summary.contains("main2_count"),
        "the post-delegation row carries its own SQL: {}",
        round2.calls[0].summary
    );
    // Promotions keep the dispatch order across the delegation boundary:
    // the main batch's first call promoted before the sub-agent's.
    let promoted: Vec<String> = outcome
        .promotions
        .iter()
        .map(|p| p.dataset.reference_name.clone())
        .collect();
    assert_eq!(promoted, vec!["result_2", "result_3", "result_4"]);
}

/// Review Important 2 (#944): the batch cap scopes to one model turn's
/// batch, never to the total. Two consecutive batches of 8 + 1 delegations
/// all run -- the reset at each turn's usage record is what keeps the 9th
/// of ONE batch the refusal, not the 9th overall (deleting the reset is
/// the mutation this pin kills).
#[test]
fn the_batch_cap_resets_across_model_turns() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    // Turn one: a full batch of eight delegations.
    let mut calls = Vec::new();
    for n in 1..=8usize {
        calls.push((
            format!("tu_d1_{n}"),
            "analyst",
            json!({ "prompt": format!("batch one task {n}") }),
        ));
    }
    let borrowable1: Vec<(&str, &str, JsonValue)> = calls
        .iter()
        .map(|(id, name, args)| (id.as_str(), *name, args.clone()))
        .collect();
    let mut script = vec![batch_turn("eight in batch one", None, &borrowable1)];
    for n in 1..=8 {
        script.push(text_turn(&format!("sub one report {n}")));
    }
    // Turn two: a fresh batch whose own first delegation runs -- the reset
    // made it delegation #1 of ITS batch, not #9 overall.
    script.push(batch_turn(
        "one in batch two",
        None,
        &[("tu_d2_1", "analyst", json!({ "prompt": "batch two task" }))],
    ));
    script.push(text_turn("sub two report"));
    script.push(text_turn("done after two batches"));
    let model = MockCompletionModel::from_stream_turns(script);
    let outcome = h.run(
        &delegation_request(&h, "two batches"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("done after two batches".into()),
        "no refusal anywhere: the cap never spans batches"
    );
    let succeeded: usize = outcome.trace[0].calls.iter().filter(|c| c.success).count();
    assert_eq!(succeeded, 8, "batch one runs all eight");
    assert!(
        outcome.trace[0]
            .calls
            .iter()
            .all(|c| !c.result_excerpt.contains("delegation refused")),
        "batch one never refuses: {:?}",
        outcome.trace[0]
            .calls
            .iter()
            .map(|c| c.result_excerpt.clone())
            .collect::<Vec<_>>()
    );
    let round2 = &outcome.trace[1];
    assert_eq!(round2.calls.len(), 1);
    assert!(round2.calls[0].success, "batch two's first delegation runs");
}

/// Review Advisory A (#944): a delegation call with no prompt parameter is
/// refused up front -- the refusal lands the same failed-row shape the
/// batch cap uses, instead of silently running a sub-agent on an empty
/// task (the schema says required, but providers do not enforce schemas
/// against a misbehaving model).
#[test]
fn a_delegation_without_a_prompt_is_refused_not_run() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate without a prompt",
            None,
            &[(
                "tu_d1",
                "analyst",
                json!({ "task": "not the prompt parameter" }),
            )],
        ),
        text_turn("carried on after the empty-prompt refusal"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "delegate with no prompt"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("carried on after the empty-prompt refusal".into()),
        "the missing prompt is a tool-level refusal, never a turn failure"
    );
    let row = &outcome.trace[0].calls[0];
    assert_eq!(row.name, "analyst");
    assert!(!row.success, "the refusal lands a failed row");
    assert!(
        row.result_excerpt.contains("no task prompt"),
        "the refusal names itself: {}",
        row.result_excerpt
    );
}

/// Review Advisory C (#944): a sub-agent that promotes before dying leaves
/// the promotion standing on the shared working set (ADR-0117 Decision 5's
/// "stays promoted" clause) -- the failed delegation row is honest about
/// the death, and the promotion survives it.
#[test]
fn a_subagent_that_promotes_then_exhausts_leaves_the_promotion_standing() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let mut script = vec![batch_turn(
        "delegate",
        None,
        &[(
            "tu_d1",
            "analyst",
            json!({"prompt": "materialize then keep exploring"}),
        )],
    )];
    // The sub-agent materializes once, then burns its budget exploring.
    script.push(batch_turn(
        "sub: materialize",
        None,
        &[(
            "tu_s1",
            "materialize",
            json!({"sql": "SELECT count(*) AS sub_count FROM result_1"}),
        )],
    ));
    for n in 1..=10usize {
        script.push(batch_turn(
            &format!("sub round {n}"),
            None,
            &[("tu_s", "explore", json!({ "sql": format!("SELECT {n}") }))],
        ));
    }
    script.push(text_turn("recovered after the sub-agent died"));
    let model = MockCompletionModel::from_stream_turns(script);
    let outcome = h.run(
        &delegation_request(&h, "delegate and lose the sub-agent"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(
        outcome.termination,
        Termination::Text("recovered after the sub-agent died".into()),
        "the sub-agent's budget death is a tool-level failure"
    );
    let row = &outcome.trace[0].calls[0];
    assert_eq!(row.name, "analyst");
    assert!(!row.success, "the budget exhaustion is a failed row");
    assert!(
        row.result_excerpt.contains("did not converge"),
        "the failure words the budget: {}",
        row.result_excerpt
    );
    // The promotion the sub-agent landed before dying stays standing.
    let promoted: Vec<&str> = outcome
        .promotions
        .iter()
        .map(|p| p.dataset.reference_name.as_str())
        .collect();
    assert_eq!(promoted, vec!["result_2"]);
}

/// Review Advisory C (#944): the delegation call fires the live rail's
/// `ToolCallStarted` / `ToolCallCompleted` pair like every dispatched call
/// (the module doc claims the contract; removing the pair survived every
/// committed suite before this pin).
#[test]
fn delegation_fires_the_live_rail_phase_pair() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let seen = Arc::new(std::sync::Mutex::new(Vec::<(bool, String)>::new()));
    {
        let seen = Arc::clone(&seen);
        h.phase_hook = Some(Arc::new(move |phase: &TurnPhase| match phase {
            TurnPhase::ToolCallStarted { name, .. } => {
                seen.lock().unwrap().push((true, name.clone()));
            }
            TurnPhase::ToolCallCompleted(entry) => {
                seen.lock().unwrap().push((false, entry.name.clone()));
            }
            _ => {}
        }));
    }
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "look around"}))],
        ),
        text_turn("sub reported"),
        text_turn("done"),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "delegate once"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert_eq!(outcome.termination, Termination::Text("done".into()));
    let pair: Vec<(bool, String)> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, name)| name == "analyst")
        .cloned()
        .collect();
    assert_eq!(
        pair,
        vec![
            (true, "analyst".to_string()),
            (false, "analyst".to_string())
        ],
        "exactly one started/completed pair fires for the delegation"
    );
}

/// The loop-detection arm the module doc's failure-honesty paragraph now
/// defers to the status-quo paragraph (#944 review Important 3): a
/// sub-agent's repeated identical calls screen through the SHARED
/// dispatch seam's detector -- the first repeat draws the steer text, and
/// a repeat that ignores the nudge aborts the MAIN turn as its budget
/// protection (an honest Transient), not a sub-agent terminal channel.
/// The pin's discrimination: if the shared screen did not reach sub-agent
/// dispatches, the sub-agent would burn its whole budget and the turn
/// would land Text, not Transient.
#[test]
fn a_nudge_ignoring_subagent_aborts_the_main_turn_as_budget_protection() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[(
                "tu_d1",
                "analyst",
                json!({"prompt": "explore forever identically"}),
            )],
        ),
        // Four identical dispatches: the detector's thresholds are
        // dispatch at arrivals 1-2, steer at 3, abort at 4.
        batch_turn(
            "sub: identical call one",
            None,
            &[(
                "tu_s",
                "explore",
                json!({ "sql": "SELECT count(*) AS n FROM result_1" }),
            )],
        ),
        batch_turn(
            "sub: identical call two",
            None,
            &[(
                "tu_s",
                "explore",
                json!({ "sql": "SELECT count(*) AS n FROM result_1" }),
            )],
        ),
        batch_turn(
            "sub: identical call three",
            None,
            &[(
                "tu_s",
                "explore",
                json!({ "sql": "SELECT count(*) AS n FROM result_1" }),
            )],
        ),
        batch_turn(
            "sub: identical call four",
            None,
            &[(
                "tu_s",
                "explore",
                json!({ "sql": "SELECT count(*) AS n FROM result_1" }),
            )],
        ),
    ]);
    let outcome = h.run(
        &delegation_request(&h, "delegate into a loop"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );

    assert!(
        matches!(outcome.termination, Termination::Transient(ref text) if text.contains("loop")),
        "the nudge-ignoring repeat aborts the main turn as budget protection, got: {:?}",
        outcome.termination
    );
}

/// ADR-0164 Decision 2/7: the built-in loop's runtime outcome carries the
/// per-turn `TurnStats` measured by the injected clock -- one closed
/// round-trip per streamed turn, wired through the hub into `LoopOutcome`.
#[test]
fn timing_stats_ride_the_runtime_outcome_with_an_injected_clock() {
    let mut h = Harness::new();
    let model = MockCompletionModel::from_stream_turns([usage_turn(
        "done",
        Usage {
            input_tokens: 100,
            output_tokens: 20,
            ..Usage::new()
        },
    )]);
    let clock: crate::util::ClockFn = Arc::new(|| 1_000u64);
    let outcome = h.run(
        &h.request("q"),
        mock_runtime(model).with_clock(clock),
        Arc::new(CancelToken::new()),
    );
    assert_eq!(outcome.termination, Termination::Text("done".into()));
    let stats = outcome.stats.expect("the closed step produced stats");
    assert_eq!(stats.steps, 1);
}

/// #1837: the built-in loop stamps the assembled request's heuristic
/// composition onto the settled occupancy AND the live boundary snapshot.
#[test]
fn occupancy_breakdown_rides_the_runtime_outcome_and_live_snapshot() {
    let mut h = Harness::new();
    let model = MockCompletionModel::from_stream_turns([usage_turn(
        "done",
        Usage {
            input_tokens: 100,
            output_tokens: 20,
            ..Usage::new()
        },
    )]);
    let request = h.request("q");
    let expected = crate::model::estimate::breakdown(&request);
    let outcome = h.run(&request, mock_runtime(model), Arc::new(CancelToken::new()));
    assert_eq!(outcome.termination, Termination::Text("done".into()));
    let occupancy = outcome
        .occupancy
        .expect("a usage-bearing round-trip latches occupancy");
    assert_eq!(occupancy.breakdown, Some(expected));
    let phases = h.phases.lock().unwrap().clone();
    let live = phases.iter().find_map(|phase| match phase {
        TurnPhase::StatsSnapshot { occupancy, .. } => Some(*occupancy),
        _ => None,
    });
    assert_eq!(
        live.flatten().and_then(|snapshot| snapshot.breakdown),
        Some(expected),
        "the live boundary snapshot carries the same composition"
    );
}

/// #1847: the breakdown samples the LAST request the loop dispatches, not
/// the turn-opening one -- each later round-trip's request carries the
/// earlier rounds' assistant messages and tool results, so the messages
/// bucket grows past the turn-opening estimate while system and tools hold.
/// The live boundary snapshots read the same slot, so the settle and the
/// last live snapshot agree.
#[test]
fn occupancy_breakdown_samples_the_last_dispatched_request() {
    fn batch_turn_with_usage(
        thinking: &str,
        prose: Option<&str>,
        calls: &[(&str, &str, JsonValue)],
        usage: Usage,
    ) -> Vec<MockStreamEvent> {
        let mut events = batch_turn(thinking, prose, calls);
        events.pop(); // the zero-usage terminal record
        events.push(MockStreamEvent::FinalResponse(StreamFinal::new(
            "mock", usage,
        )));
        events
    }

    let mut h = Harness::new();
    h.seed_result_1();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn_with_usage(
            "count first",
            Some("Looking."),
            &[(
                "tu_1",
                "explore",
                json!({"sql": "SELECT count(*) FROM result_1"}),
            )],
            Usage {
                input_tokens: 80,
                output_tokens: 10,
                ..Usage::new()
            },
        ),
        batch_turn_with_usage(
            "then sum",
            None,
            &[(
                "tu_2",
                "explore",
                json!({"sql": "SELECT sum(id) FROM result_1"}),
            )],
            Usage {
                input_tokens: 95,
                output_tokens: 10,
                ..Usage::new()
            },
        ),
        usage_turn(
            "There are 2 rows.",
            Usage {
                input_tokens: 110,
                output_tokens: 20,
                ..Usage::new()
            },
        ),
    ]);
    let request = h.request("how many rows?");
    let opening = crate::model::estimate::breakdown(&request);
    let outcome = h.run(&request, mock_runtime(model), Arc::new(CancelToken::new()));
    assert_eq!(
        outcome.termination,
        Termination::Text("There are 2 rows.".into())
    );
    let breakdown = outcome
        .occupancy
        .expect("a usage-bearing round-trip latches occupancy")
        .breakdown
        .expect("the dispatched request stamped a composition");
    assert_eq!(breakdown.system_tokens, opening.system_tokens);
    assert_eq!(breakdown.tools_tokens, opening.tools_tokens);
    assert!(
        breakdown.message_tokens > opening.message_tokens,
        "the later round-trip's request carries the accumulated messages: \
         got {breakdown:?} vs opening {opening:?}"
    );
    let phases = h.phases.lock().unwrap().clone();
    let live: Vec<_> = phases
        .iter()
        .filter_map(|phase| match phase {
            TurnPhase::StatsSnapshot { occupancy, .. } => *occupancy,
            _ => None,
        })
        .collect();
    let first = live
        .first()
        .and_then(|snapshot| snapshot.breakdown)
        .expect("the first live snapshot carries the opening composition");
    assert_eq!(
        first.message_tokens, opening.message_tokens,
        "the first round-trip's live snapshot samples its own request"
    );
    let last = live
        .last()
        .and_then(|snapshot| snapshot.breakdown)
        .expect("the last live snapshot carries the final composition");
    assert_eq!(
        last, breakdown,
        "the settled reading and the last live snapshot share the slot"
    );
}

/// #1847: a sub-agent request never overwrites the main turn's composition
/// sample -- delegations run on the unprobed model handle, so the settled
/// breakdown keeps the main request's system and tools (the sub-agent's own
/// preamble and filtered tool face never leak in).
#[test]
fn subagent_requests_do_not_overwrite_the_main_breakdown() {
    let mut h = Harness::new();
    h.seed_result_1();
    h.delegations = vec![analyst_spec()];
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "delegate",
            None,
            &[("tu_d1", "analyst", json!({"prompt": "look"}))],
        ),
        text_turn("sub report"),
        usage_turn(
            "main done",
            Usage {
                input_tokens: 120,
                output_tokens: 10,
                ..Usage::new()
            },
        ),
    ]);
    let request = delegation_request(&h, "delegate");
    let opening = crate::model::estimate::breakdown(&request);
    let outcome = h.run(&request, mock_runtime(model), Arc::new(CancelToken::new()));
    assert_eq!(outcome.termination, Termination::Text("main done".into()));
    let breakdown = outcome
        .occupancy
        .expect("a usage-bearing round-trip latches occupancy")
        .breakdown
        .expect("the dispatched request stamped a composition");
    assert_eq!(
        breakdown.system_tokens, opening.system_tokens,
        "the sub-agent preamble must not overwrite the main system bucket"
    );
    assert_eq!(
        breakdown.tools_tokens, opening.tools_tokens,
        "the sub-agent tool face must not overwrite the main tools bucket"
    );
    // The settle rides the main chain's continuation request (its messages
    // carry the delegation call, the sub-agent's report, and the tool
    // result), so the bucket grows past the turn-opening estimate -- an
    // equality assertion here would fail the correct implementation.
    assert!(
        breakdown.message_tokens > opening.message_tokens,
        "the settle samples the main chain's continuation request, not the \
         turn-opening one: got {breakdown:?} vs opening {opening:?}"
    );
}

/// ADR-0164 Decision 2: a max-tokens (Length-stop) round-trip is a closed
/// round-trip and lands one `TurnStats` step like any other completion.
#[test]
fn timing_stats_count_a_length_capped_round_trip() {
    let mut h = Harness::new();
    let model = MockCompletionModel::from_stream_turns([length_capped_text_turn("cut")]);
    let outcome = h.run(
        &h.request("q"),
        mock_runtime(model),
        Arc::new(CancelToken::new()),
    );
    let stats = outcome
        .stats
        .expect("a max-tokens closed round-trip counts as a step");
    assert_eq!(stats.steps, 1);
    assert_eq!(stats.ttft_steps, 1, "the text delta carried a first token");
}

/// ADR-0164 Decision 2: the approval-gate wait is excluded from `tool_ms`
/// (timing starts at the post-gate `ToolCallStarted`). The clock jumps a
/// full minute while the gate is pending; the post-gate span on the frozen
/// clock is zero, so any gate-wait inclusion would read 60_000 ms.
#[test]
fn approval_wait_is_excluded_from_tool_time() {
    let mut h = Harness::new();
    let cli_tool = pandoc_tool();
    let model = MockCompletionModel::from_stream_turns([
        batch_turn(
            "",
            None,
            &[("tu_1", "pandoc", json!({"output": "out.pdf"}))],
        ),
        text_turn("allowed, moving on."),
    ]);
    let approval = Arc::new(ApprovalState::new());
    let sink = Arc::new(RecordingSink::default());
    let now = Arc::new(std::sync::atomic::AtomicU64::new(1_000));
    let now_ref = Arc::clone(&now);
    let approval_responder = Arc::clone(&approval);
    let sink_ref = Arc::clone(&sink);
    let responder = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        loop {
            if let Some(id) = sink_ref.request_ids.lock().unwrap().first().copied() {
                now.store(61_000, std::sync::atomic::Ordering::SeqCst);
                approval_responder
                    .respond(id, ApprovalResponse::AllowOnce)
                    .expect("respond ok");
                return;
            }
            if start.elapsed() > Duration::from_secs(5) {
                panic!("no approval request arrived");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let runtime = mock_runtime(model).with_clock(Arc::new(move || {
        now_ref.load(std::sync::atomic::Ordering::SeqCst)
    }));
    let outcome = h.run_turn(
        &h.request_with_tools("call pandoc", &["pandoc"]),
        runtime,
        Arc::new(CancelToken::new()),
        24,
        None,
        std::slice::from_ref(&cli_tool),
        approval.as_ref(),
        sink.as_ref(),
    );
    responder.join().unwrap();
    let stats = outcome.stats.expect("the tool turn closed steps");
    assert_eq!(
        stats.tool_ms, 0,
        "the 60s approval wait is excluded; the post-gate span is 0 on the frozen clock"
    );
}
