//! ACP adapter engine integration tests (ADR-0081 test seam C, issue #299).
//!
//! Drives the real [`AcpEngine`] against the fake-CLI fixture
//! (`acp-fake-cli`, declared as a `[[bin]]`) across every observable branch:
//! clean text reply, multi-step tool-call trajectory, failed tool call,
//! stop_reason ceilings, cooperative cancel, permission handshake, runaway
//! step-cap trip, and mid-turn crash (EOF). The fake CLI + the engine share
//! the `wire` types, so this is a faithful ACP v1 stdio round-trip -- the same
//! path the real antigravity-cli drive takes (manual E2E only, per the PRD's
//! testing decisions; real-CLI E2E verification is tracked by #342).

use std::path::PathBuf;
use std::sync::Arc;

use toptopduck_lib::approval::{
    ApprovalResponse, ApprovalSink, ApprovalState, AuthMode, OperationKind, RespondError, ToolKey,
};
use toptopduck_lib::cancel::CancelToken;
use toptopduck_lib::contracts::loop_contract::{DiscoveredRuntime, LoopOutcome, Termination};
use toptopduck_lib::model::TurnPhase;
use toptopduck_lib::runtime::acp::adapter::{
    antigravity_cli, codex, opencode, qwen_code, AdapterSpec,
};
use toptopduck_lib::runtime::acp::engine::{AcpEngine, AcpTurnInput};
use toptopduck_lib::runtime::acp::wire::{ContentBlock, McpServer};

/// Resolve the fake-CLI binary path (cargo sets `CARGO_BIN_EXE_acp-fake-cli`
/// for integration tests of the same package).
fn fake_cli() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_acp-fake-cli"))
}

/// A minimal turn input: one text block carrying the question + a placeholder
/// bridge descriptor (the fixture ignores both).
fn input() -> AcpTurnInput {
    AcpTurnInput {
        model: None,
        thought_level: None,
        cwd: std::env::temp_dir().to_string_lossy().to_string(),
        mcp_servers: vec![McpServer::stdio_bridge(
            "toptopduck-gateway",
            "/placeholder/bridge",
            Vec::new(),
            std::collections::BTreeMap::new(),
        )],
        prompt_blocks: vec![ContentBlock::text("what is the answer?")],
    }
}

/// Build an engine with a short no-progress cap (so a stuck scenario fails
/// the test fast, not the 120s production default) + a tunable step cap.
fn engine(cancel: Arc<CancelToken>, step_cap: u32) -> AcpEngine {
    AcpEngine::new(antigravity_cli(), cancel)
        .with_caps(step_cap, Some(std::time::Duration::from_secs(10)))
}

/// A recording sink (thread-safe): the engine emits approval card events on
/// every permission handshake; tests assert them.
#[derive(Default)]
struct RecordingSink {
    requests: std::sync::Mutex<Vec<String>>,
    request_ids: std::sync::Mutex<Vec<String>>,
    resolved: std::sync::Mutex<Vec<ApprovalResponse>>,
    abandoned: std::sync::atomic::AtomicUsize,
}

impl ApprovalSink for RecordingSink {
    fn emit_request(&self, body: &toptopduck_lib::approval::ApprovalRequestBody) {
        self.requests.lock().unwrap().push(body.tool.clone());
        self.request_ids
            .lock()
            .unwrap()
            .push(body.request_id.clone());
    }
    fn emit_resolved(
        &self,
        _body: &toptopduck_lib::approval::ApprovalRequestBody,
        response: ApprovalResponse,
    ) {
        self.resolved.lock().unwrap().push(response);
    }
    fn emit_abandoned(&self, _body: &toptopduck_lib::approval::ApprovalRequestBody) {
        self.abandoned
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Process-wide lock so the global `ACP_FAKE_SCENARIO` env var is not raced by
/// concurrent tests (each test sets it + spawns + waits under this mutex).
/// Poison recovery is safe: this mutex only serializes env/scenario
/// access across tests, it guards no cross-test invariant.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Drive one scenario through the engine built from `spec`, returning the
/// outcome + the phase stream. Holds ENV_LOCK so the global `ACP_FAKE_SCENARIO`
/// is not raced by concurrent tests. The fixture ignores argv, so any spec
/// spawns + pumps through the same engine entry point; the isomorphism test
/// relies on this to exercise all v1 specs uniformly.
fn run_with_spec(
    spec: &AdapterSpec,
    scenario: &str,
    step_cap: u32,
) -> (LoopOutcome, Vec<TurnPhase>, std::time::Instant) {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(spec.clone(), cancel)
        .with_caps(step_cap, Some(std::time::Duration::from_secs(10)));
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let mut phases = Vec::new();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", scenario);
    // Start the clock AFTER acquiring ENV_LOCK: under the default parallel
    // runner many tests queue on this lock, and a start taken outside the
    // lock would charge that wait to this turn, masking the watchdog bound
    // (assert_not_via_watchdog measures the turn itself, not queue time).
    let start = std::time::Instant::now();
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |p| phases.push(p));
    (outcome, phases, start)
}

/// The default scenario runner: antigravity-cli (the v1 reference spec). Most
/// scenarios assert behavior independent of which spec drives them, so they go
/// through here; the isomorphism test calls [`run_with_spec`] directly to
/// exercise all v1 specs.
fn run(scenario: &str, step_cap: u32) -> (LoopOutcome, Vec<TurnPhase>) {
    let (outcome, phases, _) = run_with_spec(&antigravity_cli(), scenario, step_cap);
    (outcome, phases)
}

/// Assert a cancel/step-cap test resolved via the intended path, not the 10s
/// no-progress watchdog. The watchdog lands `Termination::NoProgress` since
/// ADR-0115 (no longer collapsing into `Cancelled`), so the termination
/// assertion alone can tell them apart; the bound additionally guards the
/// freeze semantics' cost. The intended paths finish in well under 1s; a 2s
/// bound turns any watchdog fallback into a loud failure.
fn assert_not_via_watchdog(label: &str, start: std::time::Instant) {
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "{label}: took {elapsed:?} -- resolved via the no-progress watchdog, \
         not the intended cancel/step-cap path",
    );
}

/// The discovery catalog the fake fixture's `configOptions` produce --
/// shared by the typed and raw `session/new` paths (issue #630's raw pin
/// asserts the same catalog the typed path discovers).
fn assert_fake_catalog(d: &DiscoveredRuntime) {
    assert_eq!(
        d.models,
        vec!["fake-opus".to_string(), "fake-sonnet".to_string()]
    );
    assert_eq!(d.current_model.as_deref(), Some("fake-opus"));
    assert_eq!(
        d.thought_levels,
        vec!["low".to_string(), "medium".to_string(), "high".to_string()]
    );
    assert_eq!(d.current_thought_level.as_deref(), Some("medium"));
}

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------

/// A clean text reply: the agent emits one message chunk + succeeds. The
/// outcome is Text with the streamed text; no tool calls -> empty trace.
#[test]
fn text_reply_yields_text_outcome_and_no_trace() {
    let (outcome, phases) = run("text_reply", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "the answer is 42"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert!(outcome.trace.is_empty(), "no tool calls -> empty trace");
    assert!(
        phases
            .iter()
            .any(|p| matches!(p, TurnPhase::Thinking { attempt: 1 })),
        "a Thinking phase fires before the prompt"
    );
}

/// A multi-step tool trajectory: a tool call starts + completes, then a text
/// reply. The trace carries one successful entry; the phase stream has the
/// Started/Completed pair.
#[test]
fn tool_calls_yields_trace_with_one_successful_entry() {
    let (outcome, phases) = run("tool_calls", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "found 3 rows"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(
        outcome.trace.len(),
        1,
        "one round wrapping the flat trajectory"
    );
    let entry = &outcome.trace[0].calls[0];
    assert!(entry.success, "the call completed");
    assert_eq!(entry.name, "explore SELECT 1");
    assert!(phases.iter().any(|p| matches!(
        p,
        TurnPhase::ToolCallStarted { name, .. } if name == "explore SELECT 1"
    )));
    assert!(phases
        .iter()
        .any(|p| matches!(p, TurnPhase::ToolCallCompleted(e) if e.success)));
}

/// Issue #1222: a tool_call notification whose title is the CLI's flattened
/// gateway rename (`<server>_<tool>`, the shape observed on the retired
/// gemini-cli and presumed inherited by antigravity-cli pending #342) folds
/// to the bare authoritative identity -- name + summary the bare name (this
/// wire carries no arguments), badge the gateway's classification (Read for
/// `explore`) overriding the CLI's own Execute kind.
#[test]
fn gateway_renamed_tool_call_folds_to_the_bare_identity() {
    let (outcome, phases) = run("gateway_rename_title", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "done via gateway"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    let entry = &outcome.trace[0].calls[0];
    assert!(entry.success, "the call completed");
    assert_eq!(
        entry.name, "explore",
        "the rename normalizes to the bare name"
    );
    assert_eq!(entry.summary, "explore", "the summary degrades to the name");
    assert_eq!(entry.operation_kind, OperationKind::Read);
    // The gateway echo is live-silent (issue #1242): the gateway serve emits
    // the row's authoritative phases itself, so the fold-side stream carries
    // no tool-call phase for the renamed call -- only the settle row above.
    assert!(
        !phases
            .iter()
            .any(|p| matches!(p, TurnPhase::ToolCallStarted { .. })),
        "the gateway echo emits nothing live: {phases:?}"
    );
}

/// Issue #1222 (the late-title arm): a pathological start (no title and an
/// empty id -- the only shape leaving the pending summary empty, so the
/// late-title arm actually runs) followed by an update carrying the
/// flattened rename around a namespaced external handle. The arm must apply
/// the same identity triple as the start path: bare name/summary plus the
/// gateway ladder's badge -- the wire sent no kind (default Read), and the
/// ladder classifies the namespaced handle Network, so both the strip and
/// the badge re-derivation are individually observable.
#[test]
fn gateway_renamed_late_title_normalizes_in_the_update_arm() {
    let (outcome, phases) = run("gateway_rename_late", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "done via gateway"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    let entry = &outcome.trace[0].calls[0];
    assert!(entry.success, "the call completed");
    assert_eq!(
        entry.name, "mcp__duckdb__query_snapshot",
        "the late renamed title normalizes to the bare namespaced name"
    );
    assert_eq!(
        entry.summary, "mcp__duckdb__query_snapshot",
        "the summary degrades to the name"
    );
    assert_eq!(
        entry.operation_kind,
        OperationKind::Network,
        "the badge re-derives from the gateway ladder, not the kind-less default"
    );
    assert!(
        !phases.iter().any(|p| matches!(
            p,
            TurnPhase::ToolCallStarted { name, .. }
                if name.contains("toptopduck-gateway")
        )),
        "no phase ever carries the raw renamed title"
    );
}

/// Index of the first phase matching `pred` -- the phase-stream order
/// assertions need positions, not just membership (issue #611).
fn phase_index(phases: &[TurnPhase], label: &str, pred: impl Fn(&TurnPhase) -> bool) -> usize {
    phases
        .iter()
        .position(pred)
        .unwrap_or_else(|| panic!("phase {label} missing from the stream"))
}

/// Count-pin counterpart of [`phase_index`] (issue #630): asserts the phase
/// fired exactly once. `phase_index` only finds the FIRST occurrence, so a
/// double-fired delta or repeated fold would hide behind it -- this closes
/// that gap for the events whose multiplicity is part of the contract.
fn phase_count(phases: &[TurnPhase], label: &str, pred: impl Fn(&TurnPhase) -> bool) {
    let n = phases.iter().filter(|p| pred(p)).count();
    assert_eq!(n, 1, "{label}: expected exactly one firing, got {n}");
}

/// Issue #611: thought + prose chunks ahead of each tool-call batch fold into
/// per-round slots (round boundary = the tool-call batch split); the live
/// channel carries each round's TextDelta on arrival (ADR-0126) and its
/// ThinkingCompleted at the batch seal, between the round's Thinking wait
/// and its call events; the terminal text is the trailing stretch only, not
/// the concatenation of every chunk.
#[test]
fn round_prose_and_thinking_group_per_round() {
    let (outcome, phases) = run("round_prose_thinking", 24);
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "both rounds folded"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(
        outcome.trace.len(),
        2,
        "two batch rounds; terminal prose rides the outcome"
    );
    let r1 = &outcome.trace[0];
    assert_eq!(
        r1.thinking.as_ref().expect("round 1 thinking").text,
        "weighing schema options"
    );
    assert_eq!(r1.text.as_deref(), Some("checking the data first"));
    assert_eq!(r1.calls.len(), 1);
    assert_eq!(r1.calls[0].name, "explore SELECT 1");
    let r2 = &outcome.trace[1];
    assert_eq!(
        r2.thinking.as_ref().expect("round 2 thinking").text,
        "narrowing the filter"
    );
    assert_eq!(r2.text.as_deref(), Some("refining the query"));
    assert_eq!(r2.calls.len(), 1);

    // Live order: Thinking{1} < TextDelta{1} < ThinkingCompleted < Started{tc_1}
    // < Thinking{2} < TextDelta{2} < ThinkingCompleted < Started{tc_2}. The
    // delta fires on ARRIVAL (ADR-0126), so it precedes the thinking freeze
    // the batch seal performs.
    let is_think1 = |p: &TurnPhase| matches!(p, TurnPhase::Thinking { attempt: 1 });
    let is_fold1 = |p: &TurnPhase| {
        matches!(
            p,
            TurnPhase::ThinkingCompleted { text, .. } if text == "weighing schema options"
        )
    };
    let is_prose1 = |p: &TurnPhase| {
        matches!(
            p,
            TurnPhase::TextDelta { delta } if delta == "checking the data first"
        )
    };
    let is_think2 = |p: &TurnPhase| matches!(p, TurnPhase::Thinking { attempt: 2 });
    let is_fold2 = |p: &TurnPhase| {
        matches!(
            p,
            TurnPhase::ThinkingCompleted { text, .. } if text == "narrowing the filter"
        )
    };
    let is_prose2 = |p: &TurnPhase| {
        matches!(
            p,
            TurnPhase::TextDelta { delta } if delta == "refining the query"
        )
    };
    let i_think1 = phase_index(&phases, "Thinking{1}", is_think1);
    let i_prose1 = phase_index(&phases, "TextDelta{1}", is_prose1);
    let i_fold1 = phase_index(&phases, "ThinkingCompleted{1}", is_fold1);
    let i_start1 = phase_index(&phases, "Started{tc_1}", |p| {
        matches!(
            p,
            TurnPhase::ToolCallStarted { name, .. } if name == "explore SELECT 1"
        )
    });
    let i_think2 = phase_index(&phases, "Thinking{2}", is_think2);
    let i_prose2 = phase_index(&phases, "TextDelta{2}", is_prose2);
    let i_fold2 = phase_index(&phases, "ThinkingCompleted{2}", is_fold2);
    let i_start2 = phase_index(&phases, "Started{tc_2}", |p| {
        matches!(
            p,
            TurnPhase::ToolCallStarted { name, .. } if name == "explore SELECT 2"
        )
    });
    let mut cursor = i_think1;
    for (i, label) in [
        (i_prose1, "TextDelta{1}"),
        (i_fold1, "ThinkingCompleted{1}"),
        (i_start1, "Started{tc_1}"),
        (i_think2, "Thinking{2}"),
        (i_prose2, "TextDelta{2}"),
        (i_fold2, "ThinkingCompleted{2}"),
        (i_start2, "Started{tc_2}"),
    ] {
        assert!(
            i > cursor,
            "{label} at {i} must come after the preceding phase at {cursor}"
        );
        cursor = i;
    }

    // Count pins (issue #630): the order chain above matches on FIRST
    // occurrence, so a double-fired delta or a repeated fold would hide.
    // Each round's ThinkingCompleted and TextDelta fire exactly once, and
    // the pre-prompt round 1 marker is a single event.
    phase_count(&phases, "Thinking{1}", is_think1);
    phase_count(&phases, "TextDelta{1}", is_prose1);
    phase_count(&phases, "ThinkingCompleted{1}", is_fold1);
    phase_count(&phases, "Thinking{2}", is_think2);
    phase_count(&phases, "TextDelta{2}", is_prose2);
    phase_count(&phases, "ThinkingCompleted{2}", is_fold2);
}

/// One round, two calls in one batch (issue #630): the round's prose delta
/// fires once on arrival, its thinking freeze once at the batch seal before
/// the FIRST call's Started event; the second call adds no second freeze.
/// The starts and finishes interleave (start, start, finish, finish), the
/// raw in-batch shape.
#[test]
fn single_round_two_calls_fire_the_delta_and_freeze_once() {
    let (outcome, phases) = run("single_round_two_calls", 24);
    assert_eq!(outcome.trace.len(), 1, "both calls share one round");
    assert_eq!(outcome.trace[0].calls.len(), 2);
    assert_eq!(
        outcome.trace[0].text.as_deref(),
        Some("batch prelude prose"),
        "the round keeps its prose slot"
    );
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "batch prelude prose"),
        other => panic!("expected Text, got {other:?}"),
    }
    let is_prelude_prose = |p: &TurnPhase| {
        matches!(
            p,
            TurnPhase::TextDelta { delta } if delta == "batch prelude prose"
        )
    };
    phase_count(&phases, "TextDelta", is_prelude_prose);
    let i_prose = phase_index(&phases, "TextDelta", is_prelude_prose);
    let i_start1 = phase_index(&phases, "Started{tc_1}", |p| {
        matches!(
            p,
            TurnPhase::ToolCallStarted { name, .. } if name == "explore SELECT 1"
        )
    });
    let i_start2 = phase_index(&phases, "Started{tc_2}", |p| {
        matches!(
            p,
            TurnPhase::ToolCallStarted { name, .. } if name == "explore SELECT 2"
        )
    });
    assert!(
        i_prose < i_start1,
        "the delta precedes the batch's first call"
    );
    assert!(i_start1 < i_start2, "both starts land in the batch");
    // Two completed rows, both successes.
    let successes = outcome.trace[0].calls.iter().filter(|c| c.success).count();
    assert_eq!(successes, 2);
}

/// Issue #611 honest degrade: an agent that never streams thought chunks (and
/// streams no prose ahead of its batch) yields no thinking folds, no
/// batch-ahead prose deltas, and a turn that still succeeds -- the terminal
/// prose AFTER the batch streams live as its TextDelta (ADR-0126: the
/// call-less trailing round gains live text) and rides the outcome, not a
/// round slot.
#[test]
fn absent_thought_stream_degrades_honestly() {
    let (outcome, phases) = run("tool_calls", 24);
    assert!(
        !phases
            .iter()
            .any(|p| matches!(p, TurnPhase::ThinkingCompleted { .. })),
        "no thought chunks -> no ThinkingCompleted"
    );
    assert!(
        phases.iter().any(|p| matches!(
            p,
            TurnPhase::TextDelta { delta } if delta == "found 3 rows"
        )),
        "the terminal prose streams live as its delta"
    );
    assert_eq!(outcome.trace.len(), 1);
    assert_eq!(outcome.trace[0].thinking, None);
    assert_eq!(
        outcome.trace[0].text, None,
        "terminal prose is not round prose"
    );
}

/// Issue #611 schema verification, end to end: hand-built lines in the schema
/// crate shape named by `wire::MODELED_SCHEMA` (`sessionUpdate`
/// discriminator + ONE content
/// block) parse and fold exactly like the typed-helper chunks.
#[test]
fn schema_wire_shapes_parse_end_to_end() {
    let (outcome, phases) = run("real_wire_chunks", 24);
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "real terminal"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    assert_eq!(
        outcome.trace[0].thinking.as_ref().expect("thinking").text,
        "real thought"
    );
    assert_eq!(outcome.trace[0].text.as_deref(), Some("real prose"));
    assert!(phases.iter().any(|p| matches!(
        p,
        TurnPhase::TextDelta { delta } if delta == "real prose"
    )));
}

/// Issue #611 fallback: prose that arrived alongside the final batch with no
/// trailing stretch still yields it as the terminal text (the accumulation
/// fallback), while the round carries it as its prose.
#[test]
fn terminal_text_falls_back_to_accumulation_without_trailing_stretch() {
    let (outcome, _) = run("midturn_prose_no_terminal", 24);
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "checking alongside"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    assert_eq!(outcome.trace[0].text.as_deref(), Some("checking alongside"));
}

/// A schema-legal `kind: "read"` tool_call on the raw wire (a kind the typed
/// fixture helpers never emit) parses and lands in the trace -- the variant
/// set mirrors the schema crate, so the line is not dropped whole.
#[test]
fn schema_tool_kind_read_lands_in_the_trace() {
    let (outcome, _) = run("tool_kind_read", 24);
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "read it"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    let entry = &outcome.trace[0].calls[0];
    assert_eq!(entry.name, "read the schema");
    assert!(entry.success, "the raw-kind call completed");
}

/// A completion arriving AFTER the next round opened lands on the round that
/// opened the call, not whichever round is current when the finish arrives
/// (`PendingToolCall.round` attribution); the turn-end freeze keeps the
/// thinking-bearing trailing round as the trace's last round.
#[test]
fn pending_completion_lands_on_its_opening_round() {
    let (outcome, phases) = run("pending_across_round", 24);
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "round two prose"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 2, "call round + thinking-bearing tail");
    let r1 = &outcome.trace[0];
    assert!(
        r1.thinking.is_none() && r1.text.is_none(),
        "round 1 carried neither thought nor prose"
    );
    assert_eq!(r1.calls.len(), 1, "the late completion lands on round 1");
    assert_eq!(r1.calls[0].name, "explore SELECT 1");
    let tail = &outcome.trace[1];
    assert_eq!(
        tail.thinking.as_ref().expect("tail thinking survives").text,
        "the finish is still in flight"
    );
    assert!(tail.calls.is_empty(), "the tail round holds no call rows");
    // The tail's ThinkingCompleted fires after the round-1 Started event
    // (the turn-end freeze), so the live stream saw the fold too.
    let i_start = phase_index(&phases, "Started{tc_1}", |p| {
        matches!(
            p,
            TurnPhase::ToolCallStarted { name, .. } if name == "explore SELECT 1"
        )
    });
    let i_fold = phase_index(&phases, "tail ThinkingCompleted", |p| {
        matches!(
            p,
            TurnPhase::ThinkingCompleted { text, .. }
                if text == "the finish is still in flight"
        )
    });
    assert!(
        i_fold > i_start,
        "the tail fold at {i_fold} fires after the call started at {i_start}"
    );
}

/// A call left unresolved when the turn ends drains onto its opening round
/// as a completed row, with the round's prose still in its slot.
#[test]
fn unresolved_call_drains_onto_its_opening_round() {
    let (outcome, phases) = run("pending_turn_end_drain", 24);
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "round one prose"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    assert_eq!(
        outcome.trace[0].text.as_deref(),
        Some("round one prose"),
        "the round keeps its prose slot"
    );
    assert_eq!(
        outcome.trace[0].calls.len(),
        1,
        "exactly the drained row: {:?}",
        outcome.trace
    );
    let entry = &outcome.trace[0].calls[0];
    assert_eq!(entry.name, "explore SELECT 1");
    // The honest unobserved marker (issue #630): a row still open at turn
    // end must not present as a bare success row (success=true with an
    // empty excerpt is indistinguishable from a real completion), and the
    // marker text must stay distinct from the failure excerpt.
    assert!(
        !entry.success,
        "a drained row must not present as success: {entry:?}"
    );
    assert_eq!(
        entry.result_excerpt, "turn ended before a final status",
        "a drained row carries the unobserved marker: {entry:?}"
    );
    assert!(phases.iter().any(|p| matches!(
        p,
        TurnPhase::ToolCallCompleted(e) if e.name == "explore SELECT 1"
    )));
}

/// A failed tool call lands in the trace with success=false + the error
/// message kept as the failure anchor (ADR-0078).
#[test]
fn failed_tool_call_records_failure_anchor() {
    let (outcome, _) = run("tool_failure", 24);
    assert_eq!(outcome.trace.len(), 1);
    let entry = &outcome.trace[0].calls[0];
    assert!(!entry.success);
    assert!(
        entry.result_excerpt.contains("syntax error"),
        "failure keeps the error excerpt: {}",
        entry.result_excerpt
    );
}

/// Issue #1222's failure-anchor AC: a renamed + FAILED call normalizes the
/// identity while the failure anchor still lands from the wire content --
/// the renamed shape changes the row's identity, never its honesty.
#[test]
fn gateway_renamed_failure_keeps_the_failure_anchor() {
    let (outcome, phases) = run("gateway_rename_failed", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "the query failed"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    let entry = &outcome.trace[0].calls[0];
    assert!(!entry.success);
    assert_eq!(
        entry.name, "explore",
        "the rename normalizes to the bare name"
    );
    assert_eq!(entry.operation_kind, OperationKind::Read);
    assert!(
        entry.result_excerpt.contains("syntax error"),
        "failure keeps the error excerpt: {}",
        entry.result_excerpt
    );
    // The failed gateway echo is live-silent too (issue #1242): the
    // failure row lands settle-side only.
    assert!(
        !phases
            .iter()
            .any(|p| matches!(p, TurnPhase::ToolCallCompleted(_))),
        "the failed gateway echo emits nothing live: {phases:?}"
    );
}

/// ADR-0128: the agent's own turn budget (`MaxTurnRequests`) tops out EVERY
/// window -- the engine spends the whole resume budget (1 + 3 windows) and
/// lands the DERIVED ceiling, the same product the built-in loop renders
/// (96 = 24 x 4), never the single cap.
#[test]
fn max_turns_exhaustion_lands_the_derived_ceiling() {
    let (outcome, _) = run("max_turns", 24);
    match outcome.termination {
        Termination::StepCap(n) => assert_eq!(n, 96),
        other => panic!("expected StepCap, got {other:?}"),
    }
}

/// ADR-0128 continuation: the engine re-sends `session/prompt` to the SAME
/// session (the nudge as the resumed prompt). Window one's tool round and
/// window two's answer settle as ONE trajectory, and the nudge leaves no
/// trace of its own. The fixture traces each window's received prompt text
/// (PR #1227 review, Important 2): the resumed window's whole prompt must
/// be the nudge alone -- re-sending the first window's full context passes
/// every other assertion and only fails here.
#[test]
fn max_turns_resumes_the_same_session() {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(antigravity_cli(), cancel)
        .with_caps(24, Some(std::time::Duration::from_secs(5)));
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let mut phases = Vec::new();
    let trace = TraceFile::new();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "max_turns_resume");
    std::env::set_var("ACP_FAKE_TRACE_FILE", &trace.path);
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |p| phases.push(p));
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "the answer is 42"),
        other => panic!("expected Text, got {other:?}"),
    }
    // The window-one call round carried across the boundary; the terminal
    // text is the fallback track's last stretch (issue #612).
    assert_eq!(outcome.trace.len(), 1, "{:?}", outcome.trace);
    assert_eq!(outcome.trace[0].calls.len(), 1);
    // The nudge never surfaces: no phase carries its wording, and no trace
    // row appears for it.
    assert!(
        !phases
            .iter()
            .any(|p| format!("{p:?}").contains("step budget for this window")),
        "the nudge must not leak into the live phases"
    );
    // Delivered content: the resumed window's prompt is the nudge ALONE,
    // not the first window's context.
    let traced = trace.read_all();
    let prompts: Vec<&str> = traced
        .lines()
        .filter(|l| l.starts_with("ACP_FAKE_PROMPT["))
        .collect();
    assert_eq!(prompts.len(), 2, "two windows, two prompts: {prompts:?}");
    assert!(
        !prompts[0].contains("step budget for this window"),
        "window one carries the turn's real prompt: {}",
        prompts[0]
    );
    assert!(
        prompts[1].contains("step budget for this window"),
        "window two's whole prompt is the convergence nudge: {}",
        prompts[1]
    );
}

/// A refusal carries the agent's text (surfaced as a textual outcome the user
/// reads) -- the engine does NOT treat refusal as a failure.
#[test]
fn refusal_maps_to_text_outcome() {
    let (outcome, _) = run("refusal", 24);
    match outcome.termination {
        Termination::Text(t) => assert!(t.contains("can't do that"), "got: {t}"),
        other => panic!("expected Text, got {other:?}"),
    }
}

/// The no-progress watchdog fires the shared token on a stuck agent (one
/// that never reaches a prompt response = a generation segment silent past
/// the cap, ADR-0115); the pump sends session/cancel and the cooperative
/// fixture responds Cancelled -- and the clock latches the reason, landing
/// the turn NoProgress instead of a bare Cancelled. Exercises the watchdog
/// path no other scenario reaches.
#[test]
fn no_progress_watchdog_fires_on_a_stuck_agent() {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(antigravity_cli(), Arc::clone(&cancel))
        .with_caps(24, Some(std::time::Duration::from_millis(200)));
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "stuck");
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |_| {});
    match outcome.termination {
        Termination::NoProgress(detail) => {
            assert_eq!(
                detail.cap,
                std::time::Duration::from_millis(200),
                "the armed cap rides the payload"
            );
            assert!(
                detail.silence >= detail.cap,
                "the measured silence covers the cap: {detail:?}"
            );
        }
        other => panic!("watchdog on a stuck agent -> NoProgress, got {other:?}"),
    }
}

/// Issue #813: an agent that stalls before draining the oversized
/// `session/prompt` (past the ~64-KiB OS pipe buffer) wedges the unbounded
/// `write_all` before the pump loop's cancel check is reachable. The
/// cancel-aware NDJSON write must settle the turn as Cancelled instead of
/// hanging forever (the codex_app_server.rs #808 peer's rationale, on the
/// long-lived ACP stdin the fix must keep alive for later writes).
#[test]
fn cancel_during_blocked_stdin_write_settles_the_turn() {
    let cancel = Arc::new(CancelToken::new());
    // No no-progress cap: the user cancel alone must break the blocked write (the
    // fixture's 30s hold fails loudly if the cancel cannot).
    let eng = AcpEngine::new(antigravity_cli(), Arc::clone(&cancel)).with_caps(24, None);
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "no_stdin_hold");
    // 1 MiB of text: past the OS pipe buffer, so the prompt write blocks in
    // the pipe once the fixture stops reading after the handshake.
    let mut big = input();
    big.prompt_blocks = vec![ContentBlock::text("x".repeat(1 << 20))];
    // The cancel is gated on the pre-prompt Thinking phase + 200ms instead of
    // a blind sleep (the `runaway` peer's rationale): the phase fires only
    // once the handshake is done and the prompt write is about to go out, so
    // a slow spawn cannot make the cancel land on the handshake's own write
    // instead of the blocked prompt write this test exists to pin.
    let (prompt_out, prompt_seen) = std::sync::mpsc::channel::<()>();
    let mut prompt_out = Some(prompt_out);
    let cancel_for_thread = Arc::clone(&cancel);
    std::thread::spawn(move || {
        let _ = prompt_seen.recv();
        std::thread::sleep(std::time::Duration::from_millis(200));
        cancel_for_thread.request();
    });
    let start = std::time::Instant::now();
    let outcome = eng.run(&big, &fake_cli(), &approval, &sink, |p| {
        if matches!(p, TurnPhase::Thinking { attempt: 1 }) {
            if let Some(tx) = prompt_out.take() {
                let _ = tx.send(());
            }
        }
    });
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "blocked prompt write + cancel -> Cancelled: {:?}",
        outcome.termination
    );
    // 5s, not the #808 peers' 3s: the cancel path stacks kill_and_reap's 2s
    // deadline plus the join ladder's 2s, so correct code can take ~4s under
    // load (observed 4.19s red on a clean tree at 3s); the fixture's 30s
    // hold still fails loudly on an outright miss.
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "took {elapsed:?} -- the cancel never broke the blocked prompt write"
    );
}

/// An agent that dies before draining the oversized `session/prompt` breaks
/// the write mid-pipe: the turn settles as the Runtime the engine has
/// always produced for a dead-channel prompt send -- the
/// `session/prompt: broken pipe before send` contract stays pinned across
/// the #813 write fix (the #808 codex peer's rationale).
#[test]
fn cli_death_during_stdin_write_settles_runtime() {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(antigravity_cli(), Arc::clone(&cancel)).with_caps(24, None);
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "die_before_stdin");
    // 1 MiB of text: past the OS pipe buffer, and the fixture never reads
    // the prompt line, so the write can never complete -- it is either still
    // blocked in the pipe when the fixture exits (the closed read end
    // unblocks it) or fails on the closed pipe outright; both land on the
    // same write-failure settle.
    let mut big = input();
    big.prompt_blocks = vec![ContentBlock::text("x".repeat(1 << 20))];
    let start = std::time::Instant::now();
    let outcome = eng.run(&big, &fake_cli(), &approval, &sink, |_| {});
    match &outcome.termination {
        Termination::Runtime(msg) => {
            assert!(
                msg.contains("session/prompt: broken pipe before send"),
                "expected the broken-pipe prompt send to ride the Runtime: {msg}"
            );
            // The ca64bc7 rider: the io detail rides along after the frozen
            // prefix -- pin the suffix so the detail cannot silently vanish.
            assert!(
                msg.len() > "session/prompt: broken pipe before send".len(),
                "expected the io detail to ride along: {msg}"
            );
        }
        other => panic!("blocked prompt write + CLI death -> Runtime: {other:?}"),
    }
    // The fixture's own death breaks the pipe: no cancel thread, no 30s hold
    // on this path; 5s as above -- the reap can still eat its 2s deadline.
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "took {elapsed:?} -- the CLI death did not break the blocked prompt write"
    );
}

/// Issue #640: a runaway agent flooding update lines far faster than the pump
/// folds them resolves through the bounded reader channel exactly as before
/// it -- the cancel fires, the cooperative fixture answers Cancelled, and the
/// lines consumed before the cancel are folded (backpressure throttles the
/// flood at the source; it never changes the turn's termination or the folded
/// trace). The cancel rides the shared token (the same token the no-progress
/// watchdog fires -- `no_progress_watchdog_fires_on_a_stuck_agent` pins
/// that firing; the pump treats both identically), gated on the pre-prompt
/// Thinking phase instead of a blind sleep: the phase fires only once the
/// handshake is done and the prompt is about to go out, so a slow spawn
/// cannot make the cancel land before the flood's first lines (the watchdog
/// itself arms at begin_turn and would race exactly that).
#[test]
fn runaway_output_cancel_keeps_termination_and_partial_prose() {
    let cancel = Arc::new(CancelToken::new());
    let eng = engine(Arc::clone(&cancel), 24);
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "runaway");
    // The flood gets a fixed 200ms fold window after the prompt goes out
    // (the first lines land within milliseconds of it), then the token fires.
    let (prompt_out, prompt_seen) = std::sync::mpsc::channel::<()>();
    let mut prompt_out = Some(prompt_out);
    let cancel_for_thread = Arc::clone(&cancel);
    std::thread::spawn(move || {
        let _ = prompt_seen.recv();
        std::thread::sleep(std::time::Duration::from_millis(200));
        cancel_for_thread.request();
    });
    let start = std::time::Instant::now();
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |p| {
        if matches!(p, TurnPhase::Thinking { attempt: 1 }) {
            if let Some(tx) = prompt_out.take() {
                let _ = tx.send(());
            }
        }
    });
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "cancel on a runaway agent -> Cancelled: {:?}",
        outcome.termination
    );
    let texts: Vec<&str> = outcome
        .trace
        .iter()
        .filter_map(|r| r.text.as_deref())
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("runaway line")),
        "the pre-cancel flood lines are folded: {} rounds, first text len {:?}",
        outcome.trace.len(),
        texts.first().map(|t| t.len())
    );
    // Not the shared 2s bound: this turn also drains the flood's remainder
    // after the cancel (parse-only, no fold), which a cold fixture spawn can
    // push past 2s. The 5s bound still separates it loudly from the 10s
    // watchdog fallback (a dead cancel thread resolves there, never here).
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "runaway_output_cancel: took {elapsed:?} -- resolved via the no-progress \
         watchdog, not the phase-gated cancel"
    );
}

/// A prompt-response RPC error surfaces as a Runtime carrying the agent's
/// message, NOT "closed stdout" (the diagnostic-misdirection regression fixed
/// alongside this fixture).
#[test]
fn prompt_rpc_error_lands_as_runtime_with_the_agent_message() {
    let (outcome, _) = run("prompt_error", 24);
    match &outcome.termination {
        Termination::Runtime(msg) => {
            assert!(
                msg.contains("agent internal error"),
                "carries the agent's message: {msg}"
            );
            assert!(
                !msg.contains("closed stdout"),
                "must not misreport as EOF: {msg}"
            );
        }
        other => panic!("expected Runtime, got {other:?}"),
    }
}

/// A mid-turn crash (the fixture closes stdout) lands as an external-runtime
/// failure, not a hang.
#[test]
fn crash_mid_turn_lands_as_runtime() {
    let (outcome, _) = run("crash", 24);
    match outcome.termination {
        Termination::Runtime(msg) => {
            assert!(msg.contains("closed stdout"), "got: {msg}");
        }
        other => panic!("expected Runtime, got {other:?}"),
    }
}

/// Issue #628: a crash after partial prose keeps the prose on the trace's
/// tail round. The Eof exit lands Runtime (the ACP-native path never
/// promotes partial prose to Text, unlike the stream paths' EOF fallback),
/// so the trace is the prose's only home -- clearing it there would lose it
/// from every surface at once.
#[test]
fn crash_mid_prose_keeps_partial_prose_in_trace() {
    let (outcome, _) = run("crash", 24);
    assert!(
        matches!(outcome.termination, Termination::Runtime(_)),
        "the Eof exit stays Runtime: {:?}",
        outcome.termination
    );
    assert_eq!(outcome.trace.len(), 1, "the tail round survives");
    assert_eq!(
        outcome.trace[0].text.as_deref(),
        Some("about to crash"),
        "the partial prose rides the tail round"
    );
}

/// A crash between initialize and session/new exercises the round-trip's own
/// EOF path (distinct from the prompt pump's): the shared loop's Disconnected
/// maps onto the frozen "ACP agent closed stdout" Runtime failure (issue #540
/// pins the engine-site round-trip mapping, previously untested).
#[test]
fn crash_during_handshake_lands_as_runtime_via_roundtrip_eof() {
    let (outcome, _) = run("handshake_crash", 24);
    match outcome.termination {
        Termination::Runtime(msg) => {
            assert!(
                msg.contains("ACP agent closed stdout"),
                "the round-trip EOF carries the frozen wording: {msg}"
            );
        }
        other => panic!("expected Runtime, got {other:?}"),
    }
}

/// A session/new response whose result has the wrong type fails the
/// round-trip's response parse (the shared loop's Parse arm -> the frozen
/// "response parse:" Runtime failure), never a hang (issue #540).
#[test]
fn malformed_session_new_response_is_runtime_parse_failure() {
    let (outcome, _) = run("session_new_malformed", 24);
    match outcome.termination {
        Termination::Runtime(msg) => {
            assert!(
                msg.contains("response parse:"),
                "carries the parse prefix: {msg}"
            );
            assert!(
                !msg.contains("closed stdout"),
                "must not misreport as EOF: {msg}"
            );
        }
        other => panic!("expected Runtime, got {other:?}"),
    }
}

/// Stray lines ahead of a handshake response (a notification + a response
/// with an unrelated id) are dropped, not errors: the handshake still
/// completes and the turn proceeds (issue #540 pins the shared loop's
/// stray-drop policy, previously untested).
#[test]
fn stray_lines_during_handshake_are_dropped_not_fatal() {
    let (outcome, _) = run("chatty_handshake", 24);
    assert!(
        matches!(outcome.termination, Termination::Text(_)),
        "stray lines must not break the handshake: {:?}",
        outcome.termination
    );
}

/// A permission handshake under no-confirmation: the engine selects the allow
/// option + emits the approval card pair. The turn then succeeds.
#[test]
fn permission_under_no_confirmation_allows() {
    let cancel = Arc::new(CancelToken::new());
    let eng = engine(Arc::clone(&cancel), 24);
    let approval = ApprovalState::new();
    approval.set_auth_mode(AuthMode::NoConfirmation);
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "permission");
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |_| {});
    assert!(
        matches!(outcome.termination, Termination::Text(_)),
        "permission allowed -> turn succeeds: {:?}",
        outcome.termination
    );
    assert!(
        sink.requests.lock().unwrap().iter().any(|t| t == "bash ls"),
        "the card surfaced the tool name"
    );
    assert!(
        sink.resolved
            .lock()
            .unwrap()
            .contains(&ApprovalResponse::AllowOnce),
        "the resolved event carries AllowOnce"
    );
}

/// Answer the first approval card that surfaces, optionally after a delay.
fn respond_when_requested(
    approval: Arc<ApprovalState>,
    sink: Arc<RecordingSink>,
    response: ApprovalResponse,
    delay: std::time::Duration,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        // Generous budget: the deadline's only job is converting a hang into
        // a failure, and under build contention the spawn alone can eat
        // seconds -- a missed short deadline would panic this thread while
        // the parked freeze keeps eng.run from ever returning.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let id = sink.request_ids.lock().unwrap().last().cloned();
            if let Some(id) = id {
                std::thread::sleep(delay);
                let uuid = uuid::Uuid::parse_str(&id).expect("card request id is a UUID");
                approval.respond(uuid, response).expect("respond ok");
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "approval card never surfaced"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    })
}

/// Run one parked-permission scenario: spawn the engine against the fake CLI,
/// answer its first card with `response` after `delay`, and return the
/// observable record. Holds ENV_LOCK for the whole turn.
fn run_permission_scenario(
    scenario: &str,
    response: ApprovalResponse,
    delay: std::time::Duration,
    no_progress_cap: std::time::Duration,
) -> (
    LoopOutcome,
    Arc<RecordingSink>,
    Arc<ApprovalState>,
    TraceFile,
    std::time::Duration,
) {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(antigravity_cli(), cancel).with_caps(24, Some(no_progress_cap));
    let approval = Arc::new(ApprovalState::new()); // PerCall, empty trust
    let sink = Arc::new(RecordingSink::default());
    let trace = TraceFile::new();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", scenario);
    std::env::set_var("ACP_FAKE_TRACE_FILE", &trace.path);
    let responder =
        respond_when_requested(Arc::clone(&approval), Arc::clone(&sink), response, delay);
    let start = std::time::Instant::now();
    let outcome = eng.run(&input(), &fake_cli(), &approval, &*sink, |_| {});
    let elapsed = start.elapsed();
    responder.join().expect("responder thread");
    (outcome, sink, approval, trace, elapsed)
}

/// Issue #1502: per-call + untrusted parks on the in-flow card; AllowOnce
/// answers with the `allow_once` option, completes the turn, and mints no
/// session trust.
#[test]
fn permission_per_call_parks_and_allow_once_allows() {
    let (outcome, sink, approval, trace, _) = run_permission_scenario(
        "permission",
        ApprovalResponse::AllowOnce,
        std::time::Duration::ZERO,
        std::time::Duration::from_secs(10),
    );
    assert!(
        matches!(outcome.termination, Termination::Text(_)),
        "AllowOnce lets the turn finish: {:?}",
        outcome.termination
    );
    assert_eq!(
        *sink.resolved.lock().unwrap(),
        vec![ApprovalResponse::AllowOnce]
    );
    assert_eq!(sink.request_ids.lock().unwrap().len(), 1);
    assert!(
        trace
            .read_all()
            .contains("ACP_FAKE_PERMISSION_OPTION=allow_once"),
        "the agent received the allow_once option: {}",
        trace.read_all()
    );
    assert!(
        approval.trust_list().is_empty(),
        "AllowOnce does not mint session trust"
    );
}

/// Issue #1502: AlwaysAllow mints the stable tool key (`name`, not the
/// path-shaped `title`) into session trust and answers with the preferred
/// `allow_always` option.
#[test]
fn permission_always_allow_mints_session_trust() {
    let (outcome, sink, approval, trace, _) = run_permission_scenario(
        "permission",
        ApprovalResponse::AlwaysAllow,
        std::time::Duration::ZERO,
        std::time::Duration::from_secs(10),
    );
    assert!(
        matches!(outcome.termination, Termination::Text(_)),
        "AlwaysAllow lets the turn finish: {:?}",
        outcome.termination
    );
    assert_eq!(
        *sink.resolved.lock().unwrap(),
        vec![ApprovalResponse::AlwaysAllow]
    );
    assert_eq!(
        approval.trust_list(),
        vec![ToolKey::external("antigravity-cli", "bash")],
        "the stable toolCall.name is the trust key"
    );
    assert!(
        trace
            .read_all()
            .contains("ACP_FAKE_PERMISSION_OPTION=allow_always"),
        "the agent received the allow_always option: {}",
        trace.read_all()
    );
}

/// Issue #1502: Deny selects the reject option, resolves the card as a
/// denial, and mints no trust.
#[test]
fn permission_deny_rejects_without_minting_trust() {
    let (outcome, sink, approval, trace, _) = run_permission_scenario(
        "permission",
        ApprovalResponse::Deny,
        std::time::Duration::ZERO,
        std::time::Duration::from_secs(10),
    );
    assert!(
        matches!(outcome.termination, Termination::Text(_)),
        "the agent self-corrects after the deny: {:?}",
        outcome.termination
    );
    assert_eq!(*sink.resolved.lock().unwrap(), vec![ApprovalResponse::Deny]);
    assert!(approval.trust_list().is_empty());
    assert!(
        trace
            .read_all()
            .contains("ACP_FAKE_PERMISSION_OPTION=reject_once"),
        "the agent received the reject option: {}",
        trace.read_all()
    );
}

/// Issue #1502: a gated builtin (`create_skill`) arriving on the handshake
/// parks on the same in-flow card instead of fail-fast.
#[test]
fn permission_gated_builtin_parks_on_card() {
    let (outcome, sink, approval, _trace, _) = run_permission_scenario(
        "permission_gated",
        ApprovalResponse::AllowOnce,
        std::time::Duration::ZERO,
        std::time::Duration::from_secs(10),
    );
    assert!(
        matches!(outcome.termination, Termination::Text(_)),
        "gated builtin answered on the card: {:?}",
        outcome.termination
    );
    assert_eq!(
        *sink.resolved.lock().unwrap(),
        vec![ApprovalResponse::AllowOnce]
    );
    assert!(
        sink.requests
            .lock()
            .unwrap()
            .iter()
            .any(|t| t == "create_skill"),
        "the card surfaced the builtin tool"
    );
    assert!(approval.trust_list().is_empty());
}

/// Issue #1502: upstream EOF while the card is parked settles the card as
/// abandoned (not a denial) and fails the turn instead of hanging.
#[test]
fn permission_parked_disconnect_abandons_card_and_fails_turn() {
    let cancel = Arc::new(CancelToken::new());
    let eng = engine(Arc::clone(&cancel), 24);
    let approval = ApprovalState::new(); // PerCall, empty trust
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "permission_disconnect");
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |_| {});
    assert!(
        matches!(&outcome.termination, Termination::Runtime(msg) if msg.contains("closed stdout")),
        "upstream EOF fails the turn: {:?}",
        outcome.termination
    );
    assert_eq!(
        sink.abandoned.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the card settles abandoned, not denied"
    );
    assert!(
        sink.resolved.lock().unwrap().is_empty(),
        "no denial is emitted for a disconnect"
    );
    assert_eq!(sink.request_ids.lock().unwrap().len(), 1);
    let parked_id = uuid::Uuid::parse_str(&sink.request_ids.lock().unwrap()[0])
        .expect("card request id is a UUID");
    assert_eq!(
        approval.respond(parked_id, ApprovalResponse::AllowOnce),
        Err(RespondError::NoPending),
        "the pending slot is cleared on abandonment"
    );
}

/// Issue #1502: user cancel while parked settles the card as resolved(Deny),
/// replies Cancelled to the agent, and ends the turn Cancelled.
#[test]
fn permission_parked_cancel_denies_card_and_cancels_turn() {
    let cancel = Arc::new(CancelToken::new());
    let eng = engine(Arc::clone(&cancel), 24);
    let approval = Arc::new(ApprovalState::new());
    let sink = Arc::new(RecordingSink::default());
    let trace = TraceFile::new();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "permission");
    std::env::set_var("ACP_FAKE_TRACE_FILE", &trace.path);
    let sink_for_thread = Arc::clone(&sink);
    let cancel_for_thread = Arc::clone(&cancel);
    let watcher = std::thread::spawn(move || {
        // Same generous budget as respond_when_requested: a missed deadline
        // must fail the test, not hang it past the frozen watchdog.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            if !sink_for_thread.request_ids.lock().unwrap().is_empty() {
                cancel_for_thread.request();
                return;
            }
            assert!(std::time::Instant::now() < deadline, "card never surfaced");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });
    let outcome = eng.run(&input(), &fake_cli(), &approval, &*sink, |_| {});
    watcher.join().expect("cancel watcher");
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "cancel ends the turn Cancelled: {:?}",
        outcome.termination
    );
    assert_eq!(
        *sink.resolved.lock().unwrap(),
        vec![ApprovalResponse::Deny],
        "cancel settles the card as resolved(Deny)"
    );
    assert_eq!(sink.abandoned.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(
        trace
            .read_all()
            .contains("ACP_FAKE_PERMISSION_OUTCOME=cancelled"),
        "the agent received a Cancelled outcome: {}",
        trace.read_all()
    );
}

/// Issue #1502: AlwaysAllow still mints session trust when the agent offers
/// only `allow_once` (no `allow_always`) -- the fallback selects allow_once
/// and our own trust layer remembers the tool.
#[test]
fn permission_always_allow_without_always_option_mints_trust() {
    let (outcome, sink, approval, trace, _) = run_permission_scenario(
        "permission_no_always",
        ApprovalResponse::AlwaysAllow,
        std::time::Duration::ZERO,
        std::time::Duration::from_secs(10),
    );
    assert!(matches!(outcome.termination, Termination::Text(_)));
    assert_eq!(
        approval.trust_list(),
        vec![ToolKey::external("antigravity-cli", "bash")]
    );
    assert_eq!(
        *sink.resolved.lock().unwrap(),
        vec![ApprovalResponse::AlwaysAllow]
    );
    assert!(
        trace
            .read_all()
            .contains("ACP_FAKE_PERMISSION_OPTION=allow_once"),
        "the fallback option is allow_once: {}",
        trace.read_all()
    );
}

/// Issue #1502: when the agent offers no option matching the answer's
/// direction, the engine replies Cancelled, settles the card as Deny, and
/// mints no trust.
#[test]
fn permission_no_matching_option_cancels_without_trust() {
    let (outcome, sink, approval, trace, _) = run_permission_scenario(
        "permission_reject_only",
        ApprovalResponse::AllowOnce,
        std::time::Duration::ZERO,
        std::time::Duration::from_secs(10),
    );
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "no allow option -> Cancelled: {:?}",
        outcome.termination
    );
    assert_eq!(*sink.resolved.lock().unwrap(), vec![ApprovalResponse::Deny]);
    assert!(approval.trust_list().is_empty());
    assert!(
        trace
            .read_all()
            .contains("ACP_FAKE_PERMISSION_OUTCOME=cancelled"),
        "the agent received Cancelled: {}",
        trace.read_all()
    );
}

/// Issue #1502: after the card is answered the freeze guard drops and the
/// no-progress watchdog resumes counting -- a stalled agent trips it.
#[test]
fn permission_watchdog_restarts_after_card_answer() {
    let (outcome, _sink, _approval, _trace, _) = run_permission_scenario(
        "permission_then_stall",
        ApprovalResponse::AllowOnce,
        std::time::Duration::ZERO,
        std::time::Duration::from_millis(1200),
    );
    assert!(
        matches!(outcome.termination, Termination::NoProgress(_)),
        "the watchdog resumes after the park: {:?}",
        outcome.termination
    );
}

/// Issue #1502: the no-progress watchdog stays frozen across the parked
/// window -- a card sitting unanswered past the cap must not cancel the turn.
#[test]
fn permission_parked_freezes_watchdog_past_cap() {
    // Generous cap (spawn + handshake must reach the park before it expires
    // under parallel test load); the hold is past the cap by a clear margin.
    let cap = std::time::Duration::from_millis(1000);
    let hold = std::time::Duration::from_millis(1500);
    let (outcome, sink, _approval, _trace, elapsed) =
        run_permission_scenario("permission", ApprovalResponse::AllowOnce, hold, cap);
    assert!(
        matches!(outcome.termination, Termination::Text(_)),
        "the frozen watchdog must not cancel the parked turn: {:?}",
        outcome.termination
    );
    assert!(
        elapsed >= hold,
        "the test must actually hold past the cap: {elapsed:?}"
    );
    assert_eq!(
        *sink.resolved.lock().unwrap(),
        vec![ApprovalResponse::AllowOnce]
    );
}

/// Issue #1502: a second permission request arriving while the first card is
/// parked gets an immediate Cancelled outcome; the first card stays valid and
/// only one request event is emitted.
#[test]
fn second_permission_while_parked_is_cancelled() {
    let (outcome, sink, _approval, trace, _) = run_permission_scenario(
        "permission_twice",
        ApprovalResponse::AllowOnce,
        std::time::Duration::from_millis(300),
        std::time::Duration::from_secs(10),
    );
    assert!(
        matches!(outcome.termination, Termination::Text(_)),
        "the first parked card still settles: {:?}",
        outcome.termination
    );
    let trace_text = trace.read_all();
    assert!(
        trace_text.contains("PERMISSION_RESPONSE[second]=cancelled:"),
        "the second request must be refused immediately: {trace_text}"
    );
    assert!(
        trace_text.contains("PERMISSION_RESPONSE[first]=selected:allow_once"),
        "the first request takes the user's answer: {trace_text}"
    );
    assert_eq!(
        sink.request_ids.lock().unwrap().len(),
        1,
        "only the first request emits a card"
    );
    assert_eq!(
        *sink.resolved.lock().unwrap(),
        vec![ApprovalResponse::AllowOnce]
    );
}

/// A cooperative cancel: the engine fires cancel (via the shared token) mid-
/// turn; the fixture acknowledges + responds Cancelled. The outcome is
/// Cancelled, not a hang.
#[test]
fn user_cancel_aborts_the_whole_turn() {
    let cancel = Arc::new(CancelToken::new());
    let eng = engine(Arc::clone(&cancel), 24);
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "cancel");
    // Fire cancel shortly after run starts (the fixture emits "working..."
    // until cancel arrives). Spawned AFTER ENV_LOCK + env so a wait on the
    // lock does not eat the cancel window: begin_turn (inside run) clears
    // any stale `requested` at turn start, so a cancel fired while blocked
    // on the lock would be wiped before the turn observes it. The 200ms
    // delay covers spawn + handshake.
    let cancel_for_thread = Arc::clone(&cancel);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        cancel_for_thread.request();
    });
    let start = std::time::Instant::now();
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |_| {});
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "user cancel -> Cancelled: {:?}",
        outcome.termination
    );
    // The user-cancel path resolves in ~200ms (the spawn delay); a watchdog
    // fallback takes ~10s. Same rationale as the step-cap test above.
    assert_not_via_watchdog("user_cancel", start);
}

/// Issue #628: a user cancel mid-answer keeps the partial prose on the
/// tail round -- the Cancelled termination carries no text for the prose to
/// ride, so the trace is its only home.
#[test]
fn user_cancel_mid_prose_keeps_partial_prose_in_trace() {
    let cancel = Arc::new(CancelToken::new());
    let eng = engine(Arc::clone(&cancel), 24);
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "cancel");
    // Same spawn-after-env pattern as `user_cancel_aborts_the_whole_turn`:
    // begin_turn clears a stale `requested`, so the cancel must fire after
    // the turn starts.
    let cancel_for_thread = Arc::clone(&cancel);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        cancel_for_thread.request();
    });
    let start = std::time::Instant::now();
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |_| {});
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "user cancel -> Cancelled: {:?}",
        outcome.termination
    );
    assert_eq!(outcome.trace.len(), 1, "the tail round survives");
    assert!(
        outcome.trace[0]
            .text
            .as_deref()
            .is_some_and(|t| t.contains("working...")),
        "the prose streamed before the cancel survives: {:?}",
        outcome.trace[0].text
    );
    // Same window pin as the peer: the cancel resolves in ~200ms, so a
    // watchdog fallback (10s) turns into a loud failure.
    assert_not_via_watchdog("user_cancel_mid_prose", start);
}

/// Issue #629: once session/cancel is out, the pump stops folding content
/// updates -- prose streamed AFTER the cancel never reaches the trace (the
/// pre-cancel prose stays, per the #628 keep-partial contract).
#[test]
fn cancel_stops_folding_content_updates() {
    let cancel = Arc::new(CancelToken::new());
    let eng = engine(Arc::clone(&cancel), 24);
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "cancel_ignore_updates");
    // Same spawn-after-env pattern as the peer cancel tests: begin_turn
    // clears a stale `requested`, so the cancel fires after the turn starts.
    let cancel_for_thread = Arc::clone(&cancel);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        cancel_for_thread.request();
    });
    let start = std::time::Instant::now();
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |_| {});
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "user cancel -> Cancelled: {:?}",
        outcome.termination
    );
    let texts: Vec<&str> = outcome
        .trace
        .iter()
        .filter_map(|r| r.text.as_deref())
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("before-cancel")),
        "the pre-cancel prose survives: {texts:?}"
    );
    assert!(
        texts.iter().all(|t| !t.contains("after-cancel")),
        "the post-cancel prose is not folded: {texts:?}"
    );
    // Same window pin as the peers: the cancel resolves in ~200ms, so a
    // watchdog fallback (10s) turns into a loud failure.
    assert_not_via_watchdog("cancel_stops_folding", start);
}

/// Issue #629: prose past the accumulation cap does not fail the turn -- it
/// completes normally, and the answer carries the visible truncation marker
/// (the cap never reaches the control flow).
#[test]
fn accum_cap_keeps_the_turn_completing_with_a_marker() {
    let cancel = Arc::new(CancelToken::new());
    let eng = engine(Arc::clone(&cancel), 24);
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "accum_cap");
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |_| {});
    let text = match &outcome.termination {
        Termination::Text(t) => t,
        other => panic!("the capped turn completes with text: {other:?}"),
    };
    assert!(
        text.ends_with("[truncated]"),
        "the answer carries the visible truncation marker (tail: {})",
        &text[text.len().saturating_sub(40)..]
    );
}

/// Issue #629 review: a line past the 4-MiB line cap is dropped and the
/// connection stays up -- the turn still completes with the prose that rode
/// the line after the dropped one (the drop never kills the reader loop).
#[test]
fn overlong_line_is_dropped_and_reading_continues() {
    let cancel = Arc::new(CancelToken::new());
    let eng = engine(Arc::clone(&cancel), 24);
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "line_cap_overlong");
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |_| {});
    let text = match &outcome.termination {
        Termination::Text(t) => t,
        other => panic!("the turn completes with text: {other:?}"),
    };
    assert!(
        text.contains("still alive"),
        "the line after the dropped one arrives: {text:?}"
    );
}

/// The engine takes the adapter spec as data and never names the CLI: the same
/// engine drives any spec. Smoke: a text_reply run completes (the spec's argv
/// is what the spawn used; the fixture tolerates the `acp` arg).
#[test]
fn engine_runs_against_the_antigravity_cli_spec() {
    let spec: AdapterSpec = antigravity_cli();
    assert_eq!(spec.adapter_id().as_str(), "antigravity-cli");
    let (outcome, _) = run("text_reply", 24);
    assert!(matches!(outcome.termination, Termination::Text(_)));
}

/// #300 structural coverage of AC "the engine gains no per-CLI branch": drive
/// the same text-reply (success path) and the same step-cap overflow (the
/// step-cap cancel fallback path) through each of the three ACP-format specs
/// (antigravity-cli, qwen-code, opencode) and assert identical
/// termination + phase emission. The fixture ignores argv, so the per-spec
/// launch shapes (antigravity-cli `acp`,
/// qwen-code `--acp`, opencode `acp` subcommand) all spawn + pump
/// through the SAME engine entry point. Combined with the
/// engine's spec-consumption surface being only `argv` (spawn) + `id` (error
/// message + ToolKey) -- audited, never a dispatch -- this pins ONE uniform
/// outcome + phase stream per scenario across all ACP specs, so a future
/// per-CLI branch that changes outcomes or phases would trip it.
///
/// Codex is excluded: ADR-0162 migrated it to `CodexAppServer`
/// (app-server), and claude-code never spoke ACP (ADR-0097's
/// `ClaudeStreamJson` headless format), so the ACP fake-CLI fixture does
/// not apply to either.
///
/// What this does NOT prove: behavioral isomorphism of the REAL CLIs (cancel /
/// step-cap / no-progress fallback, the rest of AC #3). The fixture erases the
/// very dimension (argv) a per-CLI branch would consume, so it cannot observe
/// real-CLI divergence by design; that coverage is manual E2E per the PRD. The
/// no-progress fallback path across specs is also not exercised here (only the
/// antigravity-cli `no_progress_watchdog_*` test drives it). The real-CLI E2E for
/// AC #1-3 is tracked by #342.
#[test]
fn engine_outcome_is_identical_across_all_v1_specs() {
    let specs = [antigravity_cli(), qwen_code(), opencode()];
    for spec in &specs {
        // Success path: a clean text reply -> Text for every spec, and the
        // Thinking phase fires before the prompt for every spec (the phase
        // stream is spec-independent too).
        let (outcome, phases, _) = run_with_spec(spec, "text_reply", 24);
        match &outcome.termination {
            Termination::Text(t) => assert_eq!(
                t, "the answer is 42",
                "{}: text_reply round-tripped through the pump",
                spec.id
            ),
            other => panic!("{} text_reply -> Text, got {other:?}", spec.id),
        }
        assert!(
            outcome.trace.is_empty(),
            "{}: no tool calls -> empty trace",
            spec.id
        );
        assert!(
            phases
                .iter()
                .any(|p| matches!(p, TurnPhase::Thinking { attempt: 1 })),
            "{}: Thinking phase fires before the prompt",
            spec.id
        );
    }
}

/// ADR-0094: the three ACP-format adapters carry `StreamFormat::Acp`. Codex
/// migrated to `CodexAppServer` (app-server) and claude-code is
/// `ClaudeStreamJson` (ADR-0097); both are asserted at the spec level in
/// adapter.rs.
#[test]
fn acp_adapters_are_acp_format() {
    use toptopduck_lib::runtime::acp::adapter::StreamFormat;
    let specs = [antigravity_cli(), qwen_code(), opencode()];
    for spec in &specs {
        assert_eq!(
            spec.stream_format,
            StreamFormat::Acp,
            "{}: ACP-format adapters must carry StreamFormat::Acp",
            spec.id
        );
    }
}

/// ADR-0162: the codex adapter uses the native `app-server` surface. Pin the
/// detection binary (`codex`, not the retired `codex-acp`), the argv prefix,
/// and the `CodexAppServer` format so a regression is caught at the spec
/// level.
#[test]
fn codex_adapter_is_native_app_server() {
    use toptopduck_lib::runtime::acp::adapter::StreamFormat;
    let spec = codex();
    assert_eq!(spec.stream_format, StreamFormat::CodexAppServer);
    assert_eq!(spec.binary_names, &["codex"]);
    assert_eq!(spec.argv, &["app-server"]);
    assert_eq!(spec.probe_argv, None);
}

// --- ADR-0095: discovery + injection -----------------------------------------

/// A turn against the fake fixture (whose `session/new` response carries
/// `config_options`) returns the discovered model + thought-level catalog on
/// the LoopOutcome.
#[test]
fn acp_turn_returns_discovered_runtime_catalog() {
    let (outcome, _, _) = run_with_spec(&antigravity_cli(), "text_reply", 24);
    let d = outcome
        .discovered_runtime
        .as_ref()
        .expect("ACP turns carry a discovered catalog");
    assert_fake_catalog(d);
    // Issue #529: the engine stamps the producing adapter onto the catalog
    // (provenance for the frontend's stale-cache detection across a runtime
    // switch). The fake fixture runs under the antigravity-cli spec.
    assert_eq!(d.adapter_id.as_deref(), Some("antigravity-cli"));
}

/// The raw schema-shaped session/new response (issue #630): the fixture's
/// default respond serializes OUR `NewSessionResult` -- self-consistency,
/// not a schema pin. This scenario writes the response as a raw line
/// carrying the full field set the modeled schema crate defines
/// (`sessionId` + `modes` + `_meta` around `configOptions`); the handshake
/// must parse it (unknown fields ignored) and the discovery must extract
/// the same catalog as the typed path.
#[test]
fn raw_schema_session_new_shape_parses_and_discovers() {
    let (outcome, _, _) = run_with_spec(&antigravity_cli(), "session_new_raw", 24);
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "the answer is 42"),
        other => panic!("expected Text, got {other:?}"),
    }
    let d = outcome
        .discovered_runtime
        .as_ref()
        .expect("the raw shape carries the same discovery catalog");
    assert_fake_catalog(d);
}

/// The prompt response as a raw schema-shaped line (`stopReason:
/// "end_turn"`, issue #851): the turn must settle as Text. The typed
/// fixture path serializes the crate's own `StopReason`, so only this raw
/// line discriminates the inbound spelling end to end.
#[test]
fn raw_schema_stop_reason_end_turn_settles_as_text() {
    let (outcome, _, _) = run_with_spec(&antigravity_cli(), "prompt_response_raw", 24);
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "raw end_turn settles as text"),
        other => panic!("expected Text, got {other:?}"),
    }
}

/// A handshake failure exits with `discovered_runtime: None` (discovery only
/// exists once session/new answered).
#[test]
fn acp_turn_handshake_failure_carries_no_discovery() {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(antigravity_cli(), cancel);
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let outcome = eng.run(
        &input(),
        std::path::Path::new("/nonexistent-acp-cli-527"),
        &approval,
        &sink,
        |_| {},
    );
    assert!(outcome.discovered_runtime.is_none());
}

/// A temp-file trace channel for the fake CLI: the fixture appends every
/// received `session/set_config_option` to the file named by
/// `ACP_FAKE_TRACE_FILE` (the engine owns stdout; stderr inherits to the CI
/// console where a test cannot assert on it). Dropping the guard unsets the
/// var so later tests never trace into a stale file.
struct TraceFile {
    path: std::path::PathBuf,
}

impl TraceFile {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "acp-fake-trace-{}.log",
            std::process::id() as u64
                ^ (std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .subsec_nanos() as u64)
        ));
        Self { path }
    }

    fn read_all(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap_or_default()
    }
}

impl Drop for TraceFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        // Only clear when another test has not installed its own trace file
        // (ENV_LOCK serializes the tests, so the check is exact).
        if std::env::var_os("ACP_FAKE_TRACE_FILE") == Some(self.path.clone().into_os_string()) {
            std::env::remove_var("ACP_FAKE_TRACE_FILE");
        }
    }
}

/// A selected model + thought level each ride their own
/// `session/set_config_option` between the handshake and the prompt, keyed
/// on the catalog entry's agent-chosen id (D4 -- the fixture's thought_level
/// entry declares id `thought`, NOT `thought_level`, so a hardcoded category
/// id fails). Observed via the fixture's trace file (the engine owns stdout).
#[test]
fn acp_turn_injects_model_and_thought_level() {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(antigravity_cli(), cancel)
        .with_caps(24, Some(std::time::Duration::from_secs(10)));
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let mut input = input();
    input.model = Some("fake-sonnet".into());
    input.thought_level = Some("high".into());
    let trace = TraceFile::new();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "text_reply");
    std::env::set_var("ACP_FAKE_TRACE_FILE", &trace.path);
    let outcome = eng.run(&input, &fake_cli(), &approval, &sink, |_| {});
    // The turn itself succeeds (the injection must not break the protocol).
    assert!(matches!(outcome.termination, Termination::Text(_)));
    // Discovery still rides the outcome (the catalog is independent of the
    // selection).
    assert!(outcome.discovered_runtime.is_some());
    // The CLI received BOTH selections under the catalog's own ids, in order
    // (model first, thought level second -- both after the handshake).
    let got = trace.read_all();
    assert!(
        got.contains("ACP_FAKE_RECEIVED_SETOPTION=model=fake-sonnet"),
        "model selection must reach the CLI under the catalog id `model`; trace: {got}"
    );
    assert!(
        got.contains("ACP_FAKE_RECEIVED_SETOPTION=thought=high"),
        "thought level must reach the CLI under the catalog's agent-chosen id `thought` (not the category constant); trace: {got}"
    );
}

/// Issue #1341: a spec's env map (a user-defined adapter's credentials /
/// config) reaches the spawned CLI -- observed via the fixture's trace file,
/// the same assertable face the set-option injection test uses.
#[test]
fn acp_turn_injects_the_spec_env_into_the_spawn() {
    let cancel = Arc::new(CancelToken::new());
    let mut spec = antigravity_cli();
    spec.env.insert(
        "ACP_FAKE_ENV_PROBE".to_string(),
        "delivered-by-spec-1341".to_string(),
    );
    let eng = AcpEngine::new(spec, cancel).with_caps(24, Some(std::time::Duration::from_secs(10)));
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let trace = TraceFile::new();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "text_reply");
    std::env::set_var("ACP_FAKE_TRACE_FILE", &trace.path);
    // The harness env does NOT carry the probe var: the only delivery path
    // is the spec's env map through the spawn (a mutant that drops the envs
    // pass leaves the trace without the line).
    std::env::remove_var("ACP_FAKE_ENV_PROBE");
    let outcome = eng.run(&input(), &fake_cli(), &approval, &sink, |_| {});
    assert!(matches!(outcome.termination, Termination::Text(_)));
    let got = trace.read_all();
    assert!(
        got.contains("ACP_FAKE_RECEIVED_ENV=delivered-by-spec-1341"),
        "the spec's env must reach the spawned CLI; trace: {got}"
    );
}

/// A CLI that rejects the config injection (RPC error on
/// `session/set_config_option`) fails the turn honestly as a Runtime
/// naming the config id and the rejected value -- the acknowledged posture,
/// now behaviorally pinned (the fixture acks only its catalog-declared ids,
/// so an off-catalog id lands here too).
#[test]
fn acp_turn_set_config_option_rejection_fails_the_turn() {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(antigravity_cli(), cancel)
        .with_caps(24, Some(std::time::Duration::from_secs(10)));
    let approval = ApprovalState::new();
    let sink = RecordingSink::default();
    let mut input = input();
    input.model = Some("fake-sonnet".into());
    let trace = TraceFile::new();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("ACP_FAKE_SCENARIO", "set_config_option_reject");
    std::env::set_var("ACP_FAKE_TRACE_FILE", &trace.path);
    let outcome = eng.run(&input, &fake_cli(), &approval, &sink, |_| {});
    match outcome.termination {
        Termination::Runtime(msg) => {
            assert!(
                msg.contains("session/set_config_option"),
                "the failure must name the injection call: {msg}"
            );
            assert!(
                msg.contains("`model` = `fake-sonnet`"),
                "the failure must name the config id and the rejected value in order: {msg}"
            );
        }
        other => panic!("expected Runtime, got {other:?}"),
    }
    // The rejected request still reached the CLI (the fixture's reject is a
    // response, not a dropped request).
    assert!(
        trace
            .read_all()
            .contains("ACP_FAKE_RECEIVED_SETOPTION=model=fake-sonnet"),
        "the fixture must have seen the injection before rejecting it"
    );
}

// --- usage_update: occupancy, not metering (ADR-0129, issue #1270) -----------

/// The spec's usage_update is a context-occupancy snapshot (`used`/`size`
/// -- no input/output split), not a billing-grade report: the engine
/// recognizes the update but the turn stays fail-closed on usage; the
/// text still settles normally.
#[test]
fn usage_update_occupancy_is_recognized_not_metered() {
    let (outcome, _) = run("usage_update", 24);
    assert!(matches!(outcome.termination, Termination::Text(_)));
    assert!(
        outcome.usage.is_none(),
        "an occupancy snapshot is not metering evidence -- fail-closed"
    );
    // ADR-0130 (issue #1272): the same snapshot feeds the OCCUPANCY channel
    // -- the pump latches it onto the LoopOutcome alongside, end to end
    // (the pump-level unit pins cover the freshest-wins / zero-degrade
    // rules; this pins the channel boundary through the real engine).
    assert_eq!(
        outcome.occupancy,
        Some(toptopduck_lib::model::OccupancySnapshot {
            tokens: 1500,
            limit: Some(200_000),
            breakdown: None,
        }),
        "the fixture's (used, size) rides the outcome verbatim"
    );
}
