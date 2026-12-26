//! Codex app-server turn driver integration tests (ADR-0162).
//!
//! Drives the real [`AcpEngine`] (`CodexAppServer` dispatch arm) against the
//! codex app-server fake fixture across the turn pump's observable branches:
//! text/reasoning, tool calls, usage/occupancy, fail-closed paths, cancel,
//! watchdog, and protocol injection. The fixture speaks the same NDJSON
//! JSON-RPC-over-stdio wire the probe tests use.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use toptopduck_lib::approval::{ApprovalResponse, ApprovalSink, ApprovalState, OperationKind};
use toptopduck_lib::cancel::CancelToken;
use toptopduck_lib::contracts::loop_contract::{LoopOutcome, Termination, TraceEntry};
use toptopduck_lib::contracts::outcome::{merge_outcomes, GatewayOutcome};
use toptopduck_lib::model::{OccupancySnapshot, TurnPhase};
use toptopduck_lib::runtime::acp::adapter::codex;
use toptopduck_lib::runtime::acp::engine::{AcpEngine, AcpTurnInput};
use toptopduck_lib::runtime::acp::wire::{ContentBlock, McpServer};

const SCENARIO_ENV: &str = "CODEX_APP_SERVER_SCENARIO";
const TRACE_ENV: &str = "CODEX_APP_SERVER_TRACE_FILE";

/// Resolve the codex app-server fake fixture binary path.
fn fake_cli() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codex-app-server-fake"))
}

/// A minimal turn input: one text block + a placeholder bridge descriptor.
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

fn unique_trace_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "codex-app-server-trace-{}.log",
        std::process::id() as u64
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos() as u64)
    ))
}

/// Process-wide lock so the global scenario/trace env vars are not raced by
/// concurrent tests.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn run(scenario: &str, step_cap: u32) -> (LoopOutcome, Vec<TurnPhase>, std::time::Duration) {
    run_with_cap(scenario, step_cap, std::time::Duration::from_secs(5))
}

fn run_with_cap(
    scenario: &str,
    step_cap: u32,
    cap: std::time::Duration,
) -> (LoopOutcome, Vec<TurnPhase>, std::time::Duration) {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(codex(), cancel).with_caps(step_cap, Some(cap));
    let approval = ApprovalState::new();
    let mut phases = Vec::new();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let start = std::time::Instant::now();
    std::env::remove_var(TRACE_ENV);
    std::env::set_var(SCENARIO_ENV, scenario);
    let outcome = eng.run(&input(), &fake_cli(), &approval, &NoopSink, |p| {
        phases.push(p)
    });
    (outcome, phases, start.elapsed())
}

struct NoopSink;
impl ApprovalSink for NoopSink {
    fn emit_request(&self, _: &toptopduck_lib::approval::ApprovalRequestBody) {}
    fn emit_resolved(
        &self,
        _: &toptopduck_lib::approval::ApprovalRequestBody,
        _: ApprovalResponse,
    ) {
    }
}

fn request_lines(trace: &str) -> Vec<Value> {
    trace
        .lines()
        .filter_map(|line| line.strip_prefix("CODEX_FAKE_REQUEST="))
        .filter_map(|raw| serde_json::from_str(raw).ok())
        .collect()
}

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------

#[test]
fn text_reply_folds_reasoning_into_a_thinking_round() {
    let (outcome, phases, _) = run("turn_text_reply", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "the answer is 42"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1, "the reasoning opens one round");
    let round = &outcome.trace[0];
    assert!(round.calls.is_empty(), "no tool calls");
    assert_eq!(round.text, None, "the prose rides the terminal text");
    let thinking = round.thinking.as_ref().expect("the reasoning folds");
    assert_eq!(thinking.text, "thinking...");
    assert_eq!(thinking.duration_ms, 0, "no fabricated window");
    assert!(phases
        .iter()
        .any(|p| matches!(p, TurnPhase::Thinking { attempt: 1 })));
    assert!(phases.iter().any(
        |p| matches!(p, TurnPhase::ThinkingCompleted { duration_ms, text }
            if *duration_ms == 0 && text == "thinking...")
    ));
    // No token-usage notification -> fail-closed on both channels.
    assert!(outcome.usage.is_none());
    assert!(outcome.occupancy.is_none());
}

#[test]
fn usage_turn_settles_billing_and_real_occupancy() {
    let (outcome, _, _) = run("turn_usage", 24);
    assert!(matches!(outcome.termination, Termination::Text(_)));
    let usage = outcome.usage.as_ref().expect("usage latched");
    assert_eq!(usage.total.input_tokens, 20552);
    assert_eq!(usage.total.cache_read_tokens, 3840);
    assert_eq!(usage.total.cache_write_tokens, 12);
    assert_eq!(usage.total.output_tokens, 5);
    assert_eq!(usage.total.reasoning_tokens, None);
    assert!(usage.subagents.is_empty());
    assert_eq!(
        outcome.occupancy,
        Some(OccupancySnapshot {
            tokens: 8020,
            limit: Some(200_000),
            breakdown: None,
        })
    );
}

#[test]
fn usage_without_window_falls_back_to_catalog_stamp() {
    let cancel = Arc::new(CancelToken::new());
    let eng =
        AcpEngine::new(codex(), cancel).with_caps(24, Some(std::time::Duration::from_secs(5)));
    let approval = ApprovalState::new();
    let mut input = input();
    input.model = Some("gpt-5".into());
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::remove_var(TRACE_ENV);
    std::env::set_var(SCENARIO_ENV, "turn_usage_no_window");
    let outcome = eng.run(&input, &fake_cli(), &approval, &NoopSink, |_| {});
    assert_eq!(
        outcome.occupancy,
        Some(OccupancySnapshot {
            tokens: 315,
            limit: Some(400_000),
            breakdown: None,
        })
    );
}

#[test]
fn usage_total_regression_fails_billing_closed_but_keeps_occupancy() {
    let (outcome, _, _) = run("turn_usage_regression", 24);
    assert!(outcome.usage.is_none());
    assert_eq!(
        outcome.occupancy,
        Some(OccupancySnapshot {
            tokens: 460,
            limit: Some(200_000),
            breakdown: None,
        })
    );
}

#[test]
fn tool_call_yields_trace_with_one_successful_entry() {
    let (outcome, phases, _) = run("turn_tool_call", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "found 3 rows"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    assert_eq!(outcome.trace[0].calls.len(), 1);
    let entry = &outcome.trace[0].calls[0];
    assert!(entry.success);
    assert_eq!(entry.name, "shell");
    assert_eq!(entry.summary, "explore SELECT 1");
    assert!(phases.iter().any(|p| matches!(
        p,
        TurnPhase::ToolCallStarted { name, summary, .. }
            if name == "shell" && summary == "explore SELECT 1"
    )));
    assert!(phases
        .iter()
        .any(|p| matches!(p, TurnPhase::ToolCallCompleted(e) if e.success)));
}

#[test]
fn interrupted_turn_lands_cancelled_with_partial_trace() {
    let (outcome, _, _) = run("turn_interrupted", 24);
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "interrupted -> Cancelled (the watchdog never fired): {:?}",
        outcome.termination
    );
    assert_eq!(outcome.trace.len(), 2, "{:?}", outcome.trace);
    assert_eq!(outcome.trace[0].calls.len(), 1, "{:?}", outcome.trace);
    assert_eq!(outcome.trace[1].text.as_deref(), Some("partial answer"));
    // No token-usage notification in the scenario -> fail-closed on both
    // channels, not zeros.
    assert!(outcome.usage.is_none() && outcome.occupancy.is_none());
}

#[test]
fn slow_exec_survives_past_the_cap() {
    // The cap must cover spawn + the full handshake before the freeze
    // engages (thin margins flaked under parallel load, PR #1816 review);
    // the fixture's frozen exec sleeps 4000ms, far past this cap.
    let (outcome, _, _) =
        run_with_cap("turn_slow_exec", 24, std::time::Duration::from_millis(1500));
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "found 3 rows"),
        other => panic!("the frozen execution must survive past the cap, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    assert_eq!(outcome.trace[0].calls.len(), 1);
}

#[test]
fn failed_command_lands_failed_trace_row() {
    let (outcome, _, _) = run("turn_failed_command", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "the command failed"),
        other => panic!("expected Text, got {other:?}"),
    }
    let entry = &outcome.trace[0].calls[0];
    assert!(!entry.success);
    assert_eq!(entry.result_excerpt, "command exited with code 7");
}

#[test]
fn mcp_tool_call_bare_echo_is_silent_native_keeps_its_pair() {
    let (outcome, phases, _) = run("turn_mcp_tool_call", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "converted 2 rows"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 1);
    let calls = &outcome.trace[0].calls;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].name, "convert");
    assert_eq!(calls[0].tool_use_id, "item_1");
    assert!(calls[0].success);
    assert_eq!(calls[0].operation_kind, OperationKind::Execute);
    assert_eq!(calls[0].summary, r#"{"input":"a.csv"}"#);
    assert_eq!(calls[1].name, "mcp__duckdb__query_snapshot");
    assert_eq!(calls[1].operation_kind, OperationKind::Network);
    assert!(!phases
        .iter()
        .any(|p| matches!(p, TurnPhase::ToolCallStarted { name, .. } if name == "convert")));
    assert!(phases.iter().any(
        |p| matches!(p, TurnPhase::ToolCallStarted { name, operation_kind: OperationKind::Network, .. }
            if name == "mcp__duckdb__query_snapshot")
    ));
    assert_eq!(
        phases
            .iter()
            .filter(|p| matches!(p, TurnPhase::ToolCallCompleted(e) if e.success))
            .count(),
        1
    );
}

#[test]
fn mcp_tool_call_rounds_settle_in_place_after_the_merge() {
    let (outcome, _, _) = run("turn_mcp_rounds", 24);
    match &outcome.termination {
        Termination::Text(t) => assert_eq!(t, "the answer is 42"),
        other => panic!("expected Text, got {other:?}"),
    }
    let gateway_row = |id: &str, name: &str| TraceEntry {
        summary_detail: None,
        tool_use_id: id.into(),
        name: name.into(),
        operation_kind: OperationKind::Execute,
        summary: format!("{name} gateway summary"),
        success: true,
        output_truncated: false,
        result_excerpt: String::new(),
        failure_detail: None,
        lines_added: None,
        lines_removed: None,
        replacements: None,
        sub_trace: None,
    };
    let gateway = GatewayOutcome {
        trace: vec![
            gateway_row("gw_1", "convert"),
            gateway_row("gw_2", "mcp__duckdb__query_snapshot"),
            gateway_row("gw_3", "mcp__duckdb__snapshot_extra"),
            gateway_row("gw_4", "explore"),
        ],
        promotions: Vec::new(),
    };
    let merged = merge_outcomes(gateway, outcome);
    assert_eq!(merged.trace.len(), 3, "{:#?}", merged.trace);
    let r1 = &merged.trace[0];
    assert_eq!(
        r1.thinking.as_ref().expect("round thinking survives").text,
        "plan the calls"
    );
    assert_eq!(r1.text.as_deref(), Some("checking the table"));
    assert_eq!(r1.calls.len(), 1);
    assert_eq!(r1.calls[0].tool_use_id, "gw_1");
    let r2 = &merged.trace[1];
    assert_eq!(r2.text.as_deref(), Some("verifying the count"));
    assert_eq!(r2.calls.len(), 2);
    assert_eq!(r2.calls[0].tool_use_id, "gw_2");
    assert_eq!(r2.calls[1].tool_use_id, "gw_3");
    let residual = &merged.trace[2];
    assert!(residual.thinking.is_none() && residual.text.is_none());
    assert_eq!(residual.calls.len(), 1);
    assert_eq!(residual.calls[0].tool_use_id, "gw_4");
    assert_eq!(residual.calls[0].name, "explore");
}

#[test]
fn failed_mcp_tool_call_lands_failed_row_with_error_anchor() {
    let (outcome, phases, _) = run("turn_mcp_tool_call_failed", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "the call failed"),
        other => panic!("expected Text, got {other:?}"),
    }
    let calls = &outcome.trace[0].calls;
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].success);
    assert_eq!(calls[0].result_excerpt, "converter crashed");
    assert!(!phases
        .iter()
        .any(|p| matches!(p, TurnPhase::ToolCallCompleted(_))));
}

#[test]
fn round_prose_settles_per_round_with_live_variants() {
    let (outcome, phases, _) = run("turn_round_prose", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "the answer is 42"),
        other => panic!("expected Text, got {other:?}"),
    }
    assert_eq!(outcome.trace.len(), 2);
    assert_eq!(outcome.trace[0].text.as_deref(), Some("checking the table"));
    assert_eq!(outcome.trace[0].calls.len(), 1);
    assert_eq!(
        outcome.trace[1].text.as_deref(),
        Some("verifying the count")
    );
    assert_eq!(outcome.trace[1].calls.len(), 1);
    assert!(outcome.trace.iter().all(|r| r.thinking.is_none()));
    let round1_text = phases
        .iter()
        .position(|p| matches!(p, TurnPhase::TextDelta { delta } if delta == "checking the table"))
        .expect("round-1 TextDelta fired");
    let round1_call = phases
        .iter()
        .position(|p| {
            matches!(
                p,
                TurnPhase::ToolCallStarted { name, summary, .. }
                    if name == "shell" && summary == "explore SELECT 1"
            )
        })
        .expect("round-1 ToolCallStarted fired");
    assert!(round1_text < round1_call);
    let round2_text = phases
        .iter()
        .position(|p| matches!(p, TurnPhase::TextDelta { delta } if delta == "verifying the count"))
        .expect("round-2 TextDelta fired");
    let round2_call = phases
        .iter()
        .position(|p| {
            matches!(
                p,
                TurnPhase::ToolCallStarted { name, summary, .. }
                    if name == "shell" && summary == "explore SELECT COUNT(*)"
            )
        })
        .expect("round-2 ToolCallStarted fired");
    assert!(round2_text < round2_call);
    let round2_pointer = phases
        .iter()
        .position(|p| matches!(p, TurnPhase::Thinking { attempt: 2 }))
        .expect("the round-2 wait pointer fired");
    assert!(round2_pointer < round2_text);
    assert!(phases
        .iter()
        .any(|p| matches!(p, TurnPhase::TextDelta { delta } if delta == "the answer is 42")));
    assert!(!phases
        .iter()
        .any(|p| matches!(p, TurnPhase::ThinkingCompleted { .. })));
}

#[test]
fn turn_failed_maps_to_runtime() {
    let (outcome, _, _) = run("turn_failed", 24);
    match &outcome.termination {
        Termination::Runtime(msg) => {
            assert!(msg.contains("rate limited"), "carries the error: {msg}")
        }
        other => panic!("expected Runtime, got {other:?}"),
    }
}

#[test]
fn server_request_is_rejected_not_blocking() {
    let trace_path = unique_trace_path();
    let cancel = Arc::new(CancelToken::new());
    let eng =
        AcpEngine::new(codex(), cancel).with_caps(24, Some(std::time::Duration::from_secs(5)));
    let approval = ApprovalState::new();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var(SCENARIO_ENV, "turn_server_request");
    std::env::set_var(TRACE_ENV, &trace_path);
    let outcome = eng.run(&input(), &fake_cli(), &approval, &NoopSink, |_| {});
    std::env::remove_var(TRACE_ENV);
    let trace = std::fs::read_to_string(&trace_path).unwrap_or_default();
    let _ = std::fs::remove_file(&trace_path);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "continued past request"),
        other => panic!("expected Text, got {other:?}"),
    }
    let reply_line = trace
        .lines()
        .find(|l| l.starts_with("CODEX_FAKE_SERVER_REPLY="))
        .expect("client replied to the server request");
    let reply: Value =
        serde_json::from_str(reply_line.trim_start_matches("CODEX_FAKE_SERVER_REPLY=")).unwrap();
    assert_eq!(reply["id"], 99);
    assert!(
        reply["error"].is_object(),
        "rejected with an error envelope: {reply}"
    );
}

#[test]
fn thread_start_error_maps_to_runtime() {
    let (outcome, _, _) = run("turn_thread_start_error", 24);
    match &outcome.termination {
        Termination::Runtime(msg) => {
            assert!(msg.contains("thread/start error"), "got: {msg}");
            assert!(msg.contains("thread start refused"), "got: {msg}");
        }
        other => panic!("expected Runtime, got {other:?}"),
    }
}

#[test]
fn turn_start_error_maps_to_runtime() {
    let (outcome, _, _) = run("turn_turn_start_error", 24);
    match &outcome.termination {
        Termination::Runtime(msg) => {
            assert!(msg.contains("turn/start error"), "got: {msg}");
            assert!(msg.contains("turn start refused"), "got: {msg}");
        }
        other => panic!("expected Runtime, got {other:?}"),
    }
}

#[test]
fn crash_with_partial_text_treats_as_success() {
    let (outcome, _, _) = run("turn_crash", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "about to crash"),
        other => panic!("expected Text (Disconnected fallback), got {other:?}"),
    }
    assert!(outcome.trace.is_empty(), "{:?}", outcome.trace);
}

#[test]
fn overlong_line_is_dropped_and_reading_continues() {
    let (outcome, _, _) = run("turn_overlong_line", 24);
    match outcome.termination {
        Termination::Text(t) => assert_eq!(t, "still alive"),
        other => panic!("expected Text despite the overlong line, got {other:?}"),
    }
}

#[test]
fn empty_stdout_lands_as_runtime() {
    let (outcome, _, _) = run("turn_empty_stdout", 24);
    match outcome.termination {
        Termination::Runtime(msg) => {
            assert!(msg.contains("without a terminal event"), "got: {msg}");
        }
        other => panic!("expected Runtime, got {other:?}"),
    }
}

#[test]
fn user_cancel_mid_prose_keeps_partial_prose_in_trace() {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(codex(), Arc::clone(&cancel)).with_caps(24, None);
    let approval = ApprovalState::new();
    let phases: Arc<std::sync::Mutex<Vec<TurnPhase>>> = Arc::default();
    let latch = Arc::clone(&phases);
    let cancel_for_thread = Arc::clone(&cancel);
    std::thread::spawn(move || {
        while !latch
            .lock()
            .unwrap()
            .iter()
            .any(|p| matches!(p, TurnPhase::ToolCallStarted { .. }))
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
        cancel_for_thread.request();
    });
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::remove_var(TRACE_ENV);
    std::env::set_var(SCENARIO_ENV, "turn_cancel_with_prose");
    let start = std::time::Instant::now();
    let outcome = eng.run(&input(), &fake_cli(), &approval, &NoopSink, |p| {
        phases.lock().unwrap().push(p);
    });
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "user cancel -> Cancelled: {:?}",
        outcome.termination
    );
    assert_eq!(outcome.trace.len(), 2, "{:?}", outcome.trace);
    assert_eq!(outcome.trace[0].calls.len(), 1, "{:?}", outcome.trace);
    assert_eq!(outcome.trace[1].text.as_deref(), Some("partial answer"));
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "took {elapsed:?}"
    );
}

#[test]
fn cancel_during_blocked_stdin_write_settles_the_turn() {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(codex(), Arc::clone(&cancel)).with_caps(24, None);
    let approval = ApprovalState::new();
    let mut big = input();
    big.prompt_blocks = vec![ContentBlock::text("x".repeat(1 << 20))];
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::remove_var(TRACE_ENV);
    std::env::set_var(SCENARIO_ENV, "turn_no_stdin_hold");
    // Spawn only after the lock is held: the timer must not race the
    // previous test's turn (a pre-lock request would be cleared or miss).
    let cancel_for_thread = Arc::clone(&cancel);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(500));
        cancel_for_thread.request();
    });
    let start = std::time::Instant::now();
    let outcome = eng.run(&big, &fake_cli(), &approval, &NoopSink, |_| {});
    assert!(
        matches!(outcome.termination, Termination::Cancelled),
        "blocked write + cancel -> Cancelled: {:?}",
        outcome.termination
    );
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "took {elapsed:?}"
    );
}

#[test]
fn no_progress_watchdog_fires_during_blocked_stdin_write() {
    let cancel = Arc::new(CancelToken::new());
    let eng =
        AcpEngine::new(codex(), cancel).with_caps(24, Some(std::time::Duration::from_millis(300)));
    let approval = ApprovalState::new();
    let mut big = input();
    big.prompt_blocks = vec![ContentBlock::text("x".repeat(1 << 20))];
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::remove_var(TRACE_ENV);
    std::env::set_var(SCENARIO_ENV, "turn_no_stdin_hold");
    let start = std::time::Instant::now();
    let outcome = eng.run(&big, &fake_cli(), &approval, &NoopSink, |_| {});
    match outcome.termination {
        Termination::NoProgress(detail) => {
            assert_eq!(detail.cap, std::time::Duration::from_millis(300));
            assert!(detail.silence >= detail.cap, "{detail:?}");
        }
        other => panic!("watchdog during the blocked write -> NoProgress, got {other:?}"),
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "took {elapsed:?}"
    );
}

#[test]
fn cli_death_during_stdin_write_settles_runtime() {
    let cancel = Arc::new(CancelToken::new());
    let eng = AcpEngine::new(codex(), Arc::clone(&cancel)).with_caps(24, None);
    let approval = ApprovalState::new();
    let mut big = input();
    big.prompt_blocks = vec![ContentBlock::text("x".repeat(1 << 20))];
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::remove_var(TRACE_ENV);
    std::env::set_var(SCENARIO_ENV, "turn_die_before_stdin");
    let start = std::time::Instant::now();
    let outcome = eng.run(&big, &fake_cli(), &approval, &NoopSink, |_| {});
    match &outcome.termination {
        Termination::Runtime(msg) => {
            assert!(
                msg.contains("stdin write failed"),
                "expected the stdin write failure: {msg}"
            )
        }
        other => panic!("blocked write + CLI death -> Runtime: {other:?}"),
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "took {elapsed:?}"
    );
}

#[test]
fn selections_and_config_ride_protocol_params_not_argv() {
    let cancel = Arc::new(CancelToken::new());
    let eng =
        AcpEngine::new(codex(), cancel).with_caps(24, Some(std::time::Duration::from_secs(5)));
    let approval = ApprovalState::new();
    let mut input = input();
    input.model = Some("gpt-5.1".into());
    input.thought_level = Some("high".into());
    let trace = unique_trace_path();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var(SCENARIO_ENV, "turn_text_reply");
    std::env::set_var(TRACE_ENV, &trace);
    let outcome = eng.run(&input, &fake_cli(), &approval, &NoopSink, |_| {});
    std::env::remove_var(TRACE_ENV);
    assert!(matches!(outcome.termination, Termination::Text(_)));
    let trace_text = std::fs::read_to_string(&trace).unwrap_or_default();
    let _ = std::fs::remove_file(&trace);

    let argv_lines: Vec<&str> = trace_text
        .lines()
        .filter(|l| l.starts_with("CODEX_FAKE_ARGV="))
        .collect();
    assert_eq!(argv_lines.len(), 1);
    let argv = argv_lines[0];
    assert!(argv.contains("CODEX_FAKE_ARGV=app-server"), "got: {argv}");
    assert!(
        argv.contains("-c projects={"),
        "trust override rides argv: {argv}"
    );
    assert!(argv.contains("trust_level"), "got: {argv}");
    assert!(
        !argv.contains("--model"),
        "model is not an argv flag: {argv}"
    );
    assert!(
        !argv.contains("--effort"),
        "effort is not an argv flag: {argv}"
    );

    let requests = request_lines(&trace_text);
    let thread_start = requests
        .iter()
        .find(|r| r["method"] == "thread/start")
        .expect("thread/start request traced");
    let params = &thread_start["params"];
    assert_eq!(params["cwd"], input.cwd);
    assert_eq!(params["sandbox"], "read-only");
    assert_eq!(params["approvalPolicy"], "never");
    assert_eq!(params["ephemeral"], true);
    assert_eq!(params["model"], "gpt-5.1");
    assert_eq!(params["config"]["model_reasoning_summary"], "detailed");
    let gateway = &params["config"]["mcp_servers"]["toptopduck-gateway"];
    assert_eq!(gateway["command"], "/placeholder/bridge");
    assert_eq!(gateway["default_tools_approval_mode"], "approve");

    let turn_start = requests
        .iter()
        .find(|r| r["method"] == "turn/start")
        .expect("turn/start request traced");
    assert_eq!(turn_start["params"]["effort"], "high");
    assert_eq!(
        turn_start["params"]["input"][0]["text"],
        "what is the answer?"
    );
    assert!(turn_start["params"].get("model").is_none());
}

#[test]
fn unselected_turn_omits_model_and_effort_params() {
    let cancel = Arc::new(CancelToken::new());
    let eng =
        AcpEngine::new(codex(), cancel).with_caps(24, Some(std::time::Duration::from_secs(5)));
    let approval = ApprovalState::new();
    let trace = unique_trace_path();
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var(SCENARIO_ENV, "turn_text_reply");
    std::env::set_var(TRACE_ENV, &trace);
    let outcome = eng.run(&input(), &fake_cli(), &approval, &NoopSink, |_| {});
    std::env::remove_var(TRACE_ENV);
    assert!(matches!(outcome.termination, Termination::Text(_)));
    let trace_text = std::fs::read_to_string(&trace).unwrap_or_default();
    let _ = std::fs::remove_file(&trace);
    let requests = request_lines(&trace_text);
    let thread_start = requests
        .iter()
        .find(|r| r["method"] == "thread/start")
        .unwrap();
    assert!(thread_start["params"].get("model").is_none());
    let turn_start = requests
        .iter()
        .find(|r| r["method"] == "turn/start")
        .unwrap();
    assert!(turn_start["params"].get("effort").is_none());
}
