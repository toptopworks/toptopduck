//! ACP fake CLI fixture (ADR-0081 test seam C, issue #299).
//!
//! A minimal binary that speaks the ACP v1 stdio JSON-RPC subset so the adapter
//! engine ([`toptopduck_lib::runtime::acp::engine`]) can be exercised end-to-end
//! in CI without the real antigravity-cli install + login. Declared as a `[[bin]]`
//! in `Cargo.toml`; integration tests resolve its path via
//! `env!("CARGO_BIN_EXE_acp-fake-cli")` and pick the scripted behavior via the
//! `ACP_FAKE_SCENARIO` env var.
//!
//! Scenarios cover the engine's observable branches: a clean text reply, a
//! prompt echo (the received blocks made observable to the test), a
//! multi-step tool-call trajectory, a failed tool call, a stop_reason ceiling,
//! a cooperative cancel, a permission handshake, a runaway (step-cap trip), and
//! a mid-turn crash (EOF). Each plays out as a scripted stream of
//! `session/update` notifications + a final `session/prompt` response.
//!
//! Framing: newline-delimited JSON (NDJSON), one JSON-RPC message per line --
//! the same framing the engine + the real CLI agents use over stdio.

use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Mutex;
use std::thread;

use toptopduck_lib::runtime::acp::wire::{
    self, ContentBlock, InitializeResult, NewSessionResult, Notification, PermissionOption,
    PermissionOptionKind, PermissionToolCall, PromptResult, RequestId, RequestPermissionParams,
    Response, RpcError, SessionUpdate, SessionUpdateParams, StopReason, ToolCallContent,
    ToolCallStatus, ToolKind,
};

/// Append one trace line to the file named by `ACP_FAKE_TRACE_FILE` (when
/// set). The integration test passes a temp file so it can assert on what the
/// CLI received (stdout belongs to the engine's protocol channel; stderr
/// inherits to the CI console where no test can read it). A no-op when the
/// var is absent, so ad-hoc manual runs keep working.
fn trace_line(line: &str) {
    let Some(path) = std::env::var_os("ACP_FAKE_TRACE_FILE") else {
        return;
    };
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// The text blocks of a received `session/prompt`, block-separated: the
/// prompt_echo scenario's echo and the ADR-0128 continuation trace share
/// the extraction (the resumed window's prompt is the nudge alone, and the
/// trace file is the only assertable face).
fn received_prompt_text(req: &serde_json::Value) -> String {
    let mut text = String::new();
    if let Some(blocks) = req
        .get("params")
        .and_then(|p| p.get("prompt"))
        .and_then(|b| b.as_array())
    {
        for block in blocks {
            let block_text = block
                .get("text")
                .and_then(|t| t.as_str())
                .unwrap_or_default();
            if !text.is_empty() {
                text.push_str("\n----\n");
            }
            text.push_str(block_text);
        }
    }
    text
}

/// Heartbeat interval for the `handshake_silent` scenario (issue #534): the
/// diagnostic-probe cleanup test polls the trace file and asserts the beats
/// stop after the probe kills this process.
const HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// Append a heartbeat line to the `ACP_FAKE_TRACE_FILE` every
/// [`HEARTBEAT_INTERVAL`] until the process dies. The diagnostic probe (ADR
/// 0096) proves it reaps its child by asserting these beats stop; a plain
/// trace-on-write would not show liveness.
fn spawn_heartbeat() {
    thread::spawn(|| loop {
        trace_line("heartbeat");
        thread::sleep(HEARTBEAT_INTERVAL);
    });
}

fn main() {
    let scenario = std::env::var("ACP_FAKE_SCENARIO").unwrap_or_else(|_| "text_reply".into());
    // Env-injection observability (issue #1341): when the harness sets
    // ACP_FAKE_ENV_PROBE, trace the value the SPAWN actually delivered -- the
    // one assertable face of the spec's env channel (stdout is the engine's
    // protocol channel; stderr inherits to the CI console).
    if let Ok(value) = std::env::var("ACP_FAKE_ENV_PROBE") {
        trace_line(&format!("ACP_FAKE_RECEIVED_ENV={value}"));
    }
    // The silent-handshake scenario must still be observably alive (its
    // whole point is to hang past the probe's wall-clock timeout).
    if scenario == "handshake_silent" {
        spawn_heartbeat();
    }
    let mut out = std::io::stdout();
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut line = String::new();
    // Tracks whether session/cancel was received (the cooperative-cancel
    // scenario waits on it before responding Cancelled).
    let mut cancel_seen = false;
    // `handshake_crash` exits on the request AFTER initialize (see the
    // branch below).
    let mut crash_on_next = false;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        // Exit WITHOUT answering the pending request: the caller's write has
        // landed (no EPIPE race with an early exit) and its read hits stdout
        // EOF deterministically -- what the crash tests pin.
        if crash_on_next {
            std::process::exit(0);
        }
        let trimmed = line.trim_end_matches(['\n', '\r']);
        if trimmed.is_empty() {
            continue;
        }
        let v: serde_json::Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let method = v.get("method").and_then(serde_json::Value::as_str);
        let id = v.get("id").cloned();
        match method {
            // `handshake_silent` (issue #534): swallow initialize without
            // answering and keep the process alive -- the diagnostic probe's
            // wall-clock timeout is the only way out.
            Some("initialize") if scenario == "handshake_silent" => {}
            // `handshake_error` (issue #534): answer initialize with a
            // JSON-RPC error -- the diagnostic probe must surface a
            // HandshakeFailure naming the step, not a timeout. Also prints a
            // stderr diagnosis first (issue #542): the probe's failure detail
            // must carry the CLI's own words.
            Some("initialize") if scenario == "handshake_error" => {
                eprintln!("acp-fake-cli: auth required: complete the CLI's login flow");
                respond(
                    &mut out,
                    &Response::<InitializeResult> {
                        jsonrpc: "2.0".into(),
                        id: parse_id(&id),
                        result: None,
                        error: Some(RpcError {
                            code: -32000,
                            message: "not logged in".into(),
                            data: None,
                        }),
                    },
                );
            }
            // `handshake_crash` (issue #534): acknowledge initialize, then
            // exit on the NEXT request without answering it -- the caller's
            // next write lands and its read hits stdout EOF (never a hang),
            // deterministically (no write-EPIPE race with an early exit).
            // Prints a stderr panic first (issue #542): the EOF detail
            // carries the tail.
            Some("initialize") if scenario == "handshake_crash" => {
                eprintln!("acp-fake-cli: panicked at 'node runtime too old'");
                respond(
                    &mut out,
                    &Response::<InitializeResult> {
                        jsonrpc: "2.0".into(),
                        id: parse_id(&id),
                        result: Some(InitializeResult {
                            protocol_version: wire::PROTOCOL_VERSION,
                            agent_info: Some(wire::Implementation {
                                name: "acp-fake-cli".into(),
                                version: "0.0.0".into(),
                                title: None,
                            }),
                        }),
                        error: None,
                    },
                );
                let _ = out.flush();
                crash_on_next = true;
            }
            Some("initialize") => {
                respond(
                    &mut out,
                    &Response::<InitializeResult> {
                        jsonrpc: "2.0".into(),
                        id: parse_id(&id),
                        result: Some(InitializeResult {
                            protocol_version: wire::PROTOCOL_VERSION,
                            agent_info: Some(wire::Implementation {
                                name: "acp-fake-cli".into(),
                                version: "0.0.0".into(),
                                title: None,
                            }),
                        }),
                        error: None,
                    },
                );
            }
            Some("session/new") => {
                // `chatty_handshake` (issue #540): two stray lines ahead of
                // the response -- a notification (carries a method field) and
                // a response with an unrelated id. The round-trip must drop
                // both (not an error) and still complete the handshake.
                if scenario == "chatty_handshake" {
                    write_line(
                        &mut out,
                        &serde_json::json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {},
                        }),
                    );
                    write_line(
                        &mut out,
                        &serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 999,
                            "result": {},
                        }),
                    );
                }
                // `session_new_malformed` (issue #540): a response with the
                // right id but a result of the wrong type -- the round-trip
                // surfaces the parse failure, never a hang. Early-continue
                // so the normal response block below stays untouched.
                if scenario == "session_new_malformed" {
                    write_line(
                        &mut out,
                        &serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": "not-a-session",
                        }),
                    );
                    continue;
                }
                // `session_new_raw` (issue #630): the session/new response as
                // a raw schema-shaped line -- `sessionId` + `modes` + `_meta`
                // alongside `configOptions`, the full NewSessionResponse field
                // set the crate named by `wire::MODELED_SCHEMA` defines. The
                // typed respond below serializes OUR NewSessionResult (self
                // consistency only); this line pins the handshake against the
                // real-agent shape (an unknown/extra field must parse).
                if scenario == "session_new_raw" {
                    write_line(
                        &mut out,
                        &serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "sessionId": "fake-session",
                                "modes": {
                                    "currentModeId": "default",
                                    "availableModes": [{"id": "default", "name": "Default"}],
                                },
                                "configOptions": fake_config_options(),
                                "_meta": {"source": "raw-schema-fixture"},
                            },
                        }),
                    );
                    continue;
                }
                // When the descriptor names a real bridge binary (the
                // gateway_tool_call scenario), spawn it now so it connects
                // back to the gateway before session/prompt fires MCP at it.
                // A placeholder path (no descriptor / missing file) is skipped
                // so the no-bridge scenarios keep working unchanged.
                if let Some(server) = v
                    .get("params")
                    .and_then(|p| p.get("mcpServers"))
                    .and_then(|s| s.as_array())
                    .and_then(|a| a.first())
                {
                    try_spawn_bridge(server);
                }
                respond(
                    &mut out,
                    &Response::<NewSessionResult> {
                        jsonrpc: "2.0".into(),
                        id: parse_id(&id),
                        result: Some(NewSessionResult {
                            session_id: "fake-session".into(),
                            // ADR-0095 (AC: fake fixture returns
                            // config_options): the shape comes from
                            // `fake_config_options` (shared with the raw
                            // schema-shaped scenario).
                            config_options: Some(fake_config_options()),
                        }),
                        error: None,
                    },
                );
                // `no_stdin_hold` (issue #813): the handshake completes, then
                // the agent stops reading stdin for good (a real CLI wedging
                // in its own MCP init after a healthy handshake). The 30s
                // hold keeps the read end alive so the engine's oversized
                // prompt write blocks in the pipe -- only a cancel-driven
                // kill may break it (a missed break fails loudly at 30s
                // instead of hanging CI).
                if scenario == "no_stdin_hold" {
                    thread::sleep(std::time::Duration::from_secs(30));
                    std::process::exit(0);
                }
                // `die_before_stdin` (issue #813): the handshake completes,
                // then the agent dies before draining the prompt -- the
                // oversized write is either still blocked in the pipe (the
                // exit closes the read end and unblocks it with a broken
                // pipe) or fails on the closed pipe outright; both land on
                // the same write-failure settle.
                if scenario == "die_before_stdin" {
                    std::process::exit(0);
                }
            }
            Some("session/prompt") => {
                play_scenario(&scenario, &mut out, &id, &v, &mut reader, &mut cancel_seen);
            }
            Some("session/set_config_option") => {
                // ADR-0095: acknowledge the model / thought-level injection.
                // The received (configId, value) traces to the file named by
                // `ACP_FAKE_TRACE_FILE` (set by the integration test; stdout
                // is the engine's, stderr goes to the CI console where a test
                // cannot assert on it). Only the ids the catalog above
                // declared are accepted -- a hardcoded id that does not match
                // the fixture's agent-chosen ids is an RPC error, not an ack
                // (the engine keys injection on the catalog entry's id, D4;
                // this makes the mapping a tested contract instead of a
                // masked mismatch).
                let config_id = v
                    .get("params")
                    .and_then(|p| p.get("configId"))
                    .and_then(|o| o.as_str())
                    .unwrap_or("");
                let value = v
                    .get("params")
                    .and_then(|p| p.get("value"))
                    .and_then(|o| o.as_str())
                    .unwrap_or("");
                trace_line(&format!("ACP_FAKE_RECEIVED_SETOPTION={config_id}={value}"));
                let (ack, error) = if scenario == "set_config_option_reject" {
                    (
                        None,
                        Some(RpcError {
                            code: -32602,
                            message: format!("invalid params: unknown config id `{config_id}`"),
                            data: None,
                        }),
                    )
                } else {
                    match config_id {
                        "model" | "thought" => (Some(serde_json::json!({})), None),
                        other => (
                            None,
                            Some(RpcError {
                                code: -32602,
                                message: format!("invalid params: unknown config id `{other}`"),
                                data: None,
                            }),
                        ),
                    }
                };
                respond(
                    &mut out,
                    &Response::<serde_json::Value> {
                        jsonrpc: "2.0".into(),
                        id: parse_id(&id),
                        result: ack,
                        error,
                    },
                );
            }
            Some("session/cancel") => {
                // Notification (no id) -- record + acknowledge cooperatively.
                cancel_seen = true;
            }
            _ => {
                if id.is_some() {
                    respond(
                        &mut out,
                        &Response::<serde_json::Value> {
                            jsonrpc: "2.0".into(),
                            id: parse_id(&id),
                            result: None,
                            error: Some(RpcError {
                                code: -32601,
                                message: "method not found".into(),
                                data: None,
                            }),
                        },
                    );
                }
            }
        }
        let _ = out.flush();
    }
}

/// Play the scripted behavior for `session/prompt` and emit the final response.
/// `req` is the raw `session/prompt` request value -- only the echo scenario
/// reads it (the others are blind to the received prompt).
fn play_scenario(
    scenario: &str,
    out: &mut std::io::Stdout,
    prompt_id: &Option<serde_json::Value>,
    req: &serde_json::Value,
    reader: &mut BufReader<std::io::StdinLock<'_>>,
    cancel_seen: &mut bool,
) {
    let id = parse_id(prompt_id);
    match scenario {
        "text_reply" => {
            notify(out, agent_message("the answer is 42"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #1414 (the run_turn wiring rig): the text_reply shape plus
        // one deliverable-file mention, so the turn's settle manifest -- and
        // with it the entry's grant port -- carries a non-empty list. The
        // integration test pre-creates `report.html` in the session's
        // seated workspace; the reply-text scan resolves the mention
        // against it.
        "text_reply_artifact" => {
            notify(out, agent_message("the answer is 42, see report.html"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // ADR-0129 (issue #1270): the spec's usage_update is a
        // context-occupancy snapshot -- modeled in its REAL shape
        // (`used`/`size`; no input/output split exists at this boundary).
        // The integration test pins that the turn stays fail-closed on
        // usage despite the update arriving.
        "usage_update" => {
            notify(
                out,
                SessionUpdate::UsageUpdate {
                    used: 1500,
                    size: 200_000,
                },
            );
            notify(out, agent_message("the answer is 42"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // `prompt_response_raw` (issue #851): the prompt response as a raw
        // schema-shaped line -- `stopReason: "end_turn"`, the spelling the
        // schema crate named by `wire::MODELED_SCHEMA` defines. The typed
        // respond_prompt serializes OUR StopReason (self consistency only);
        // this line pins the inbound parse against the real-agent spelling
        // (a wrong variant name must fail the parse).
        "prompt_response_raw" => {
            notify(out, agent_message("raw end_turn settles as text"));
            write_line(
                out,
                &serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id.clone(),
                    "result": {"stopReason": "end_turn"},
                }),
            );
        }
        // Issue #702 (PR #709 review): echo every text block the engine sent
        // in the `session/prompt` params back as one agent message,
        // block-separated. Stdout is the engine's protocol channel, so the
        // echo is the only way the received blocks become observable -- the
        // ACP counterpart of the built-in face's provider-side prompt capture.
        // The integration test asserts on the disclosure mix the CLI received
        // (index entries + activated bodies, not full-text mounts).
        "prompt_echo" => {
            notify(out, agent_message(&received_prompt_text(req)));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        "tool_calls" => {
            notify_tool_call_roundtrip(
                out,
                "tc_1",
                "explore SELECT 1",
                ToolKind::Search,
                "rows: 3",
            );
            notify(out, agent_message("found 3 rows"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #1222: the tool_call notification carries the CLI's own
        // flattened gateway rename (`<server>_<tool>`, the shape observed on
        // the retired gemini-cli and presumed inherited by antigravity-cli
        // pending #342) plus a misleading kind -- the fold layer must
        // normalize the identity AND override the badge with the gateway's
        // classification.
        "gateway_rename_title" => {
            notify_tool_call_roundtrip(
                out,
                "tc_1",
                "toptopduck-gateway_explore",
                ToolKind::Execute,
                "rows: 3",
            );
            notify(out, agent_message("done via gateway"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #1222 (the failure-anchor AC): the renamed + FAILED shape --
        // the identity normalizes while the failure anchor still lands from
        // the wire content.
        "gateway_rename_failed" => {
            notify(
                out,
                tool_call_start_failed(
                    "tc_1",
                    "toptopduck-gateway_explore",
                    ToolKind::Execute,
                    "syntax error in sql",
                ),
            );
            notify(out, agent_message("the query failed"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #1222 (the late-title arm AC): a pathological start (no
        // title AND an empty id -- the only shape that leaves the pending
        // row's summary empty) followed by an update carrying the gateway
        // rename. The late-title arm must normalize through the same
        // identity triple as the start path: bare name/summary + the
        // gateway ladder's badge (not a wire kind -- none was sent, so the
        // un-normalized default Read and the ladder's Network differ here,
        // making both the strip and the badge re-derivation observable).
        "gateway_rename_late" => {
            let line = serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "fake-session",
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "",
                        "status": "in_progress",
                        "content": [],
                    },
                },
            });
            write_line(out, &line);
            notify(
                out,
                tool_call_finish(
                    "",
                    "toptopduck-gateway_mcp__duckdb__query_snapshot",
                    "rows: 3",
                ),
            );
            notify(out, agent_message("done via gateway"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        "tool_failure" => {
            notify(
                out,
                tool_call_start_failed("tc_1", "explore bad sql", ToolKind::Search, "syntax error"),
            );
            notify(out, agent_message("the query failed"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #611: thought + prose chunks ahead of each tool-call batch,
        // a terminal prose stretch after the last batch. Drives the per-round
        // grouping (round boundary = the tool-call batch split), the
        // ThinkingCompleted / TextDelta live events, and the terminal-text
        // rule (the trailing stretch, not the concatenation of every chunk).
        "round_prose_thinking" => {
            notify(out, agent_thought("weighing schema options"));
            notify(out, agent_message("checking the data first"));
            notify_tool_call_roundtrip(
                out,
                "tc_1",
                "explore SELECT 1",
                ToolKind::Search,
                "rows: 3",
            );
            notify(out, agent_thought("narrowing the filter"));
            notify(out, agent_message("refining the query"));
            notify_tool_call_roundtrip(
                out,
                "tc_2",
                "explore SELECT 2",
                ToolKind::Search,
                "rows: 1",
            );
            notify(out, agent_message("both rounds folded"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #611: raw JSON lines in the schema-crate wire shape named by
        // `wire::MODELED_SCHEMA` (the `sessionUpdate` discriminator + ONE
        // content block per chunk) --
        // pins the parse path against the real-agent form, independent of the
        // typed helpers above (which serialize our own types).
        "real_wire_chunks" => {
            raw_session_update(out, "agent_thought_chunk", "real thought");
            raw_session_update(out, "agent_message_chunk", "real prose");
            notify_tool_call_roundtrip(
                out,
                "rw_1",
                "explore SELECT 9",
                ToolKind::Search,
                "rows: 9",
            );
            raw_session_update(out, "agent_message_chunk", "real terminal");
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #611: prose alongside the batch, then end_turn with no
        // trailing message stretch -- the terminal text falls back to the accumulated
        // prose (the fallback semantics this slice must preserve).
        "midturn_prose_no_terminal" => {
            notify(out, agent_message("checking alongside"));
            notify_tool_call_roundtrip(
                out,
                "tc_1",
                "explore SELECT 1",
                ToolKind::Search,
                "rows: 3",
            );
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // A schema-legal `kind: "read"` tool_call on the raw wire (the typed
        // helpers never emit it) -- the line must parse and the call must
        // land in the trace instead of being dropped whole.
        "tool_kind_read" => {
            raw_tool_call_start(out, "tc_r", "read the schema", "read");
            notify(out, tool_call_finish("tc_r", "read the schema", "42 lines"));
            notify(out, agent_message("read it"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // A pending call whose completion arrives AFTER the next round
        // opened -- the row must land on the round that opened it, not
        // whichever round is current when the finish arrives.
        "pending_across_round" => {
            notify(
                out,
                tool_call_start("tc_1", "explore SELECT 1", ToolKind::Search),
            );
            notify(out, agent_thought("the finish is still in flight"));
            notify(out, agent_message("round two prose"));
            notify(out, tool_call_finish("tc_1", "explore SELECT 1", "rows: 3"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // A call left unresolved when the turn ends -- the drain lands it on
        // its opening round as a completed row.
        "pending_turn_end_drain" => {
            notify(out, agent_message("round one prose"));
            notify(
                out,
                tool_call_start("tc_1", "explore SELECT 1", ToolKind::Search),
            );
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // ADR-0128: the agent's own turn budget tops out EVERY window -- the
        // scenario replays per `session/prompt`, so the engine exhausts its
        // resume budget (1 + 3 windows) and lands the derived ceiling.
        "max_turns" => {
            respond_prompt(out, &id, StopReason::MaxTurnRequests);
        }
        // ADR-0128 continuation: window one tops out mid-work (a tool batch
        // in flight); the RESUMED prompt -- the engine's convergence nudge
        // on the same session -- answers. Rounds must carry across the
        // windows (the same pump, one settle).
        "max_turns_resume" => {
            static WINDOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
            let window = WINDOW.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // PR #1227 review (Important 2): trace the prompt text this
            // window received -- the resumed window's whole prompt must be
            // the engine's convergence nudge, and the trace file is the
            // only assertable face (stdout is the protocol channel).
            trace_line(&format!(
                "ACP_FAKE_PROMPT[{window}]={}",
                received_prompt_text(req)
            ));
            if window == 1 {
                notify(out, agent_message("checking the table"));
                notify_tool_call_roundtrip(
                    out,
                    "tc_1",
                    "explore SELECT 1",
                    ToolKind::Search,
                    "rows: 3",
                );
                respond_prompt(out, &id, StopReason::MaxTurnRequests);
            } else {
                notify(out, agent_message("the answer is 42"));
                respond_prompt(out, &id, StopReason::EndTurn);
            }
        }
        "refusal" => {
            notify(out, agent_message("I can't do that"));
            respond_prompt(out, &id, StopReason::Refusal);
        }
        "permission" | "permission_no_always" | "permission_reject_only" => {
            // Ask the client for permission; the engine's policy decides.
            let req_id = RequestId::Num(100);
            let options = match scenario {
                "permission_no_always" => permission_options(false),
                "permission_reject_only" => vec![PermissionOption {
                    id: "reject_once".into(),
                    label: "Reject".into(),
                    kind: Some(PermissionOptionKind::RejectOnce),
                }],
                _ => permission_options(true),
            };
            request_permission(
                out,
                &req_id,
                "perm_1",
                Some("bash"),
                "bash ls",
                ToolKind::Execute,
                options,
            );
            finish_permission_turn(out, &id, reader, &req_id, cancel_seen);
        }
        // Issue #1502: after the card is answered the agent stalls -- the
        // watchdog must resume counting once the freeze guard drops.
        "permission_then_stall" => {
            let req_id = RequestId::Num(100);
            request_permission(
                out,
                &req_id,
                "perm_1",
                Some("bash"),
                "bash ls",
                ToolKind::Execute,
                permission_options(true),
            );
            let _ = drain_until_response(reader, &req_id, cancel_seen);
            loop {
                if *cancel_seen {
                    respond_prompt(out, &id, StopReason::Cancelled);
                    return;
                }
                if drain_once(reader, cancel_seen) {
                    continue;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        // Issue #1502: a gated builtin meta-tool arrives on the handshake
        // exactly like an external tool; the engine decides between auto-allow
        // and the in-flow card through the same policy.
        "permission_gated" => {
            let req_id = RequestId::Num(100);
            request_permission(
                out,
                &req_id,
                "perm_gated",
                Some("create_skill"),
                "mcp__toptopduck-gateway__create_skill",
                ToolKind::Other,
                permission_options(true),
            );
            finish_permission_turn(out, &id, reader, &req_id, cancel_seen);
        }
        // Issue #1502: two permission requests while the first is parked --
        // the second must be refused immediately with a Cancelled outcome and
        // leave the first card valid.
        "permission_twice" => {
            let first = RequestId::Num(100);
            let second = RequestId::Num(101);
            request_permission(
                out,
                &first,
                "perm_1",
                Some("bash"),
                "bash ls",
                ToolKind::Execute,
                permission_options(true),
            );
            request_permission(
                out,
                &second,
                "perm_2",
                Some("bash"),
                "bash ls again",
                ToolKind::Execute,
                permission_options(true),
            );
            let first_v = serde_json::to_value(&first).unwrap();
            let second_v = serde_json::to_value(&second).unwrap();
            let mut seen_first = false;
            let mut seen_second = false;
            let mut line = String::new();
            while !(seen_first && seen_second) {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim_end()) else {
                    continue;
                };
                if v.get("method").and_then(serde_json::Value::as_str) == Some("session/cancel") {
                    *cancel_seen = true;
                    continue;
                }
                if v.get("method").is_some() {
                    continue;
                }
                let outcome = v
                    .pointer("/result/outcome/type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let option = v
                    .pointer("/result/outcome/optionId")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let id_v = v.get("id").cloned().unwrap_or(serde_json::Value::Null);
                if id_v == first_v {
                    trace_line(&format!("PERMISSION_RESPONSE[first]={outcome}:{option}"));
                    seen_first = true;
                }
                if id_v == second_v {
                    trace_line(&format!("PERMISSION_RESPONSE[second]={outcome}:{option}"));
                    seen_second = true;
                }
            }
            if *cancel_seen {
                respond_prompt(out, &id, StopReason::Cancelled);
            } else {
                notify(out, agent_message("done"));
                respond_prompt(out, &id, StopReason::EndTurn);
            }
        }
        // Issue #1502: the agent asks permission then dies -- stdout EOF while
        // the card is parked settles the card abandoned and fails the turn.
        "permission_disconnect" => {
            let req_id = RequestId::Num(100);
            request_permission(
                out,
                &req_id,
                "perm_1",
                Some("bash"),
                "bash ls",
                ToolKind::Execute,
                permission_options(true),
            );
            std::process::exit(0);
        }
        "stuck" => {
            // Never produce a prompt response; wait for the engine's wall-clock
            // watchdog to fire the shared token, the pump to send session/cancel,
            // then cooperate (respond Cancelled). Exercises the watchdog path no
            // other scenario reaches.
            loop {
                if *cancel_seen {
                    respond_prompt(out, &id, StopReason::Cancelled);
                    return;
                }
                if drain_once(reader, cancel_seen) {
                    continue;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        // Issue #640: a runaway agent -- a flood of update lines the pump
        // cannot fold to completion before the engine's cancel arrives. The
        // bounded reader channel (capacity 8) backpressures the flood at the
        // source; the turn must still resolve through the cancel (cooperative
        // Cancelled) with the pre-cancel lines folded. The flood loop never
        // reads stdin, so an early session/cancel simply waits in the pipe
        // until the drain below finds it -- no write-side deadlock either way.
        "runaway" => {
            const RUNAWAY_LINES: u32 = 50_000;
            for i in 0..RUNAWAY_LINES {
                notify(out, agent_message(&format!("runaway line {i}")));
            }
            // This loop never produces an end_turn on its own: like the stuck
            // scenario, only the engine's cancel ends it.
            loop {
                if *cancel_seen {
                    respond_prompt(out, &id, StopReason::Cancelled);
                    return;
                }
                if drain_once(reader, cancel_seen) {
                    continue;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        "prompt_error" => {
            // The agent returns a JSON-RPC error for session/prompt (no result).
            // The engine maps it to a Runtime carrying this message, NOT
            // "closed stdout" (the diagnostic-misdirection regression fixed
            // alongside this fixture).
            respond(
                out,
                &Response::<serde_json::Value> {
                    jsonrpc: "2.0".into(),
                    id: id.clone(),
                    result: None,
                    error: Some(RpcError {
                        code: -32603,
                        message: "agent internal error".into(),
                        data: None,
                    }),
                },
            );
        }
        "cancel" => {
            // Spin emitting progress until the client sends session/cancel,
            // then respond Cancelled (cooperative).
            loop {
                if *cancel_seen {
                    respond_prompt(out, &id, StopReason::Cancelled);
                    return;
                }
                notify(out, agent_message("working..."));
                // Drain any pending input (the session/cancel notification).
                if drain_once(reader, cancel_seen) {
                    continue;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        // Issue #629: after session/cancel, the pump stops folding content
        // updates. Stream prose until the cancel notification arrives, then
        // emit a post-cancel marker (which must NOT reach the trace) and
        // respond Cancelled (cooperative).
        "cancel_ignore_updates" => loop {
            if *cancel_seen {
                notify(out, agent_message("after-cancel"));
                respond_prompt(out, &id, StopReason::Cancelled);
                return;
            }
            notify(out, agent_message("before-cancel"));
            if drain_once(reader, cancel_seen) {
                continue;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        },
        // Issue #629: stream more prose than the engine's accumulation cap;
        // the turn still completes normally and the answer carries the
        // visible truncation marker. Three 3-MiB chunks clear the 8-MiB cap
        // while each line stays under the 4-MiB line cap (JSON envelope
        // included).
        "accum_cap" => {
            let chunk = "x".repeat(3 * 1024 * 1024);
            for _ in 0..3 {
                notify(out, agent_message(&chunk));
            }
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #629 review: a line past the 4-MiB line cap is dropped and
        // the connection stays up -- the prose on the NEXT line still
        // arrives. The first line is raw non-JSON garbage (it is dropped
        // before any parse, so no envelope is needed).
        "line_cap_overlong" => {
            let _ = writeln!(out, "{}", "g".repeat(5 * 1024 * 1024));
            notify(out, agent_message("still alive"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        "crash" => {
            // Close stdout mid-turn (the engine sees reader EOF -> Eof path).
            notify(out, agent_message("about to crash"));
            let _ = out.flush();
            std::process::exit(0);
        }
        "gateway_tool_call" => {
            // Drive one tools/call through the spawned bridge -> the app's
            // gateway -> analysis_tools::dispatch, then report it via session/update so
            // the engine pump folds the call into the ACP trace. Exercises the
            // full wiring: the bridge connects back, the gateway serves the
            // MCP subset, and the dispatch lands in the gateway's trace (the
            // turn assembler merges it -- de-duplicated against this pump's own
            // tool_call notification, which carries the same builtin name).
            bridge_write(&mcp_request(
                1,
                "initialize",
                serde_json::json!({"protocolVersion":"2024-11-05","clientInfo":{"name":"acp-fake-cli","version":"0.0.0"}}),
            ));
            // Consumed, not drained (issue #854): the initialize response
            // arriving at all is this scenario's own proof that the spawn's
            // env propagation reached the bridge, independent of the
            // cli_gateway scenario's assertions.
            let initialized = bridge_read().expect("initialize response");
            assert_eq!(
                initialized["id"],
                serde_json::json!(1),
                "the initialize response carries the matching id: {initialized}"
            );
            bridge_write(&mcp_request(
                2,
                "tools/call",
                serde_json::json!({"name":"explore","arguments":{"sql":"SELECT 1 AS x"}}),
            ));
            let called = bridge_read().expect("tools/call response");
            assert_eq!(
                called["result"]["isError"],
                serde_json::json!(false),
                "the explore call lands through the gateway: {called}"
            );
            notify(out, tool_call_start("gw_1", "explore", ToolKind::Search));
            notify(out, tool_call_finish("gw_1", "explore", "rows: 1"));
            notify(out, agent_message("done via gateway"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #1222: like gateway_tool_call, but the session/update
        // notifications carry the CLI's flattened gateway rename instead of
        // the bare name -- the settle merge must still pair the pump's echo
        // row with the gateway's authoritative record (one row, gateway
        // summary), not append a duplicated authoritative segment.
        "gateway_rename" => {
            bridge_write(&mcp_request(
                1,
                "initialize",
                serde_json::json!({"protocolVersion":"2024-11-05","clientInfo":{"name":"acp-fake-cli","version":"0.0.0"}}),
            ));
            let initialized = bridge_read().expect("initialize response");
            assert_eq!(
                initialized["id"],
                serde_json::json!(1),
                "the initialize response carries the matching id: {initialized}"
            );
            bridge_write(&mcp_request(
                2,
                "tools/call",
                serde_json::json!({"name":"explore","arguments":{"sql":"SELECT 1 AS x"}}),
            ));
            let called = bridge_read().expect("tools/call response");
            assert_eq!(
                called["result"]["isError"],
                serde_json::json!(false),
                "the explore call lands through the gateway: {called}"
            );
            notify(
                out,
                tool_call_start("gw_1", "toptopduck-gateway_explore", ToolKind::Execute),
            );
            notify(
                out,
                tool_call_finish("gw_1", "toptopduck-gateway_explore", "rows: 1"),
            );
            notify(out, agent_message("done via gateway"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #889 review I4: like gateway_tool_call, but the call
        // addresses an external MCP server through the meta-tool (ADR-0105:
        // the handle rides mcp_invoke's `tool` argument, read from
        // ACP_FAKE_GATEWAY_TOOL) and the response envelope is consumed
        // without asserting isError -- the wiring test points this at a hung
        // server whose call is unblocked by a cancel teardown, so the
        // envelope that comes back IS the error shape and the scenario must
        // tolerate it to keep the chain comparable.
        "gateway_mcp_call" => {
            bridge_write(&mcp_request(
                1,
                "initialize",
                serde_json::json!({"protocolVersion":"2024-11-05","clientInfo":{"name":"acp-fake-cli","version":"0.0.0"}}),
            ));
            let _ = bridge_read().expect("initialize response");
            let handle =
                std::env::var("ACP_FAKE_GATEWAY_TOOL").unwrap_or_else(|_| "mcp_invoke".into());
            bridge_write(&mcp_request(
                2,
                "tools/call",
                serde_json::json!({
                    "name": "mcp_invoke",
                    "arguments": {"tool": handle}
                }),
            ));
            let _ = bridge_read().expect("tools/call response");
            notify(
                out,
                tool_call_start("gw_1", "gateway-mcp", ToolKind::Search),
            );
            notify(
                out,
                tool_call_finish("gw_1", "gateway-mcp", "gateway call settled"),
            );
            notify(out, agent_message("done via gateway"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #673 (ADR-0108 Decision 6): a registered CLI tool must be
        // advertised on the bridge's `tools/list` (single tool plane) and a
        // bridge-originated `tools/call` must route through the gateway into
        // the same spawn engine + approval gate a built-in-initiated call
        // uses. The registration name is fixed by the wiring test
        // ("cli-fixture-echo"); asserting the advertisement HERE makes a
        // split plane fail loudly at the source rather than as a confusing
        // downstream "unknown tool".
        "cli_gateway_tool_call" => {
            bridge_write(&mcp_request(
                1,
                "initialize",
                serde_json::json!({"protocolVersion":"2024-11-05","clientInfo":{"name":"acp-fake-cli","version":"0.0.0"}}),
            ));
            let _ = bridge_read();
            bridge_write(&mcp_request(2, "tools/list", serde_json::json!({})));
            let listed = bridge_read().expect("tools/list response");
            let names: Vec<&str> = listed["result"]["tools"]
                .as_array()
                .expect("tools array")
                .iter()
                .map(|t| t["name"].as_str().expect("named entry"))
                .collect();
            assert!(
                names.contains(&"cli-fixture-echo"),
                "the registered CLI tool must be advertised on the bridge surface: {names:?}"
            );
            bridge_write(&mcp_request(
                3,
                "tools/call",
                serde_json::json!({
                    "name": "cli-fixture-echo",
                    "arguments": {"args": ["hello", "from", "bridge"]}
                }),
            ));
            let called = bridge_read().expect("tools/call response");
            assert_eq!(
                called["result"]["isError"],
                serde_json::json!(false),
                "the CLI call succeeds through the gateway: {called}"
            );
            assert!(
                called["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("hello"),
                "the child's stdout rides the tool result: {called}"
            );
            notify(
                out,
                tool_call_start("gw_cli_1", "cli-fixture-echo", ToolKind::Execute),
            );
            notify(
                out,
                tool_call_finish("gw_cli_1", "cli-fixture-echo", "echoed"),
            );
            notify(out, agent_message("done via cli gateway"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #989 review I2: the external face's mid-turn invocation
        // binding had no observation point -- a detached-vec mutant
        // survived the entire wiring file because every external
        // provenance assertion is satisfied by the submit-time user
        // invocations alone. This scenario drives the agent-side
        // `invoke_skill` through the gateway (the invocation channel's
        // external consumer) and lists the tools first so the wiring test
        // can pin the read surface's snapshot mount off the same turn:
        // `read_skill_file` appears on the bridge's tools/list only when
        // the discovery snapshot is non-empty (the read gate's
        // external wiring -- asserting it HERE makes an empty-snapshot
        // regression fail loudly at the source).
        "invoke_skill_mid_turn" => {
            bridge_write(&mcp_request(
                1,
                "initialize",
                serde_json::json!({"protocolVersion":"2024-11-05","clientInfo":{"name":"acp-fake-cli","version":"0.0.0"}}),
            ));
            let _ = bridge_read();
            bridge_write(&mcp_request(2, "tools/list", serde_json::json!({})));
            let listed = bridge_read().expect("tools/list response");
            let names: Vec<&str> = listed["result"]["tools"]
                .as_array()
                .expect("tools array")
                .iter()
                .map(|t| t["name"].as_str().expect("named entry"))
                .collect();
            assert!(
                names.contains(&"read_skill_file"),
                "the discovery snapshot mounts the read surface on the bridge: {names:?}"
            );
            bridge_write(&mcp_request(
                3,
                "tools/call",
                serde_json::json!({
                    "name": "invoke_skill",
                    "arguments": {"id": "sql-coach"}
                }),
            ));
            let invoked = bridge_read().expect("invoke_skill response");
            assert_eq!(
                invoked["result"]["isError"],
                serde_json::json!(false),
                "the mid-turn invoke serves through the gateway: {invoked}"
            );
            assert!(
                invoked["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Coach"),
                "the body rides the invocation result verbatim: {invoked}"
            );
            notify(out, agent_message("done after invoking"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #646: same chain as gateway_tool_call, but the tools/call
        // frame exceeds the gateway's per-line byte cap. The gateway fails the
        // read and tears the connection down -- no id=2 response ever exists
        // -- so the session's turn lands on the serve-error path (a failed
        // outcome naming the framing cause), not a Cancelled hang.
        "gateway_overlong_call" => {
            bridge_write(&mcp_request(
                1,
                "initialize",
                serde_json::json!({"protocolVersion":"2024-11-05","clientInfo":{"name":"acp-fake-cli","version":"0.0.0"}}),
            ));
            let _ = bridge_read();
            // 5 MiB with margin over the 4 MiB cap: the cap is pub(crate),
            // invisible to this integration fixture, so the margin keeps the
            // scenario over-long even if the cap inches up.
            let big = "x".repeat(5 * 1024 * 1024);
            bridge_write(&mcp_request(
                2,
                "tools/call",
                serde_json::json!({"name":"explore","arguments":{"sql":big}}),
            ));
            // The gateway tears the connection down once the over-long frame
            // drained: EOF (or a reset) reads back as None -- never a
            // response for id=2. The no-response half is pinned at the serve
            // level (the serve_connection over-long e2e); this fixture only
            // proceeds -- the prompt response is what lets the turn settle on
            // the serve error, not a hang.
            let _ = bridge_read();
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #856: a serve that already promoted a result (a successful
        // materialize dispatch -- a working-set write plus a collected
        // promotion) and THEN dies on an over-long frame. The turn must
        // land Failed(Runtime) all the same: the serve-error early return
        // drops the collected promotions by decision. Unlike
        // `gateway_overlong_call` (whose first and only tools/call IS the
        // over-long frame, so nothing was ever dispatched), this scenario
        // gives the drop decision a discriminating face -- the promotion
        // exists, the turn reports Failed (#851's lesson: a fixture without
        // the interesting state pins nothing).
        "gateway_materialize_then_overlong" => {
            bridge_write(&mcp_request(
                1,
                "initialize",
                serde_json::json!({"protocolVersion":"2024-11-05","clientInfo":{"name":"acp-fake-cli","version":"0.0.0"}}),
            ));
            let _ = bridge_read();
            bridge_write(&mcp_request(
                2,
                "tools/call",
                serde_json::json!({"name":"materialize","arguments":{"sql":"SELECT 1 AS x"}}),
            ));
            let promoted = bridge_read().expect("materialize response");
            assert_eq!(
                promoted["result"]["isError"],
                serde_json::json!(false),
                "the promotion lands through the gateway first: {promoted}"
            );
            // Same 5 MiB-with-margin shape as `gateway_overlong_call` over
            // the 4 MiB per-line cap.
            let big = "x".repeat(5 * 1024 * 1024);
            bridge_write(&mcp_request(
                3,
                "tools/call",
                serde_json::json!({"name":"explore","arguments":{"sql":big}}),
            ));
            let _ = bridge_read();
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // Issue #630: one round, two calls in the same batch -- starts
        // interleaved (start, start) before the finishes. Pins the saw_call
        // thinking freeze firing once for the round's FIRST call, not per
        // call. The starts/finishes interleave on purpose: the
        // adjacent-pair shape has its own `notify_tool_call_roundtrip`.
        "single_round_two_calls" => {
            notify(out, agent_message("batch prelude prose"));
            notify(
                out,
                tool_call_start("tc_1", "explore SELECT 1", ToolKind::Search),
            );
            notify(
                out,
                tool_call_start("tc_2", "explore SELECT 2", ToolKind::Search),
            );
            notify(out, tool_call_finish("tc_1", "explore SELECT 1", "rows: 3"));
            notify(out, tool_call_finish("tc_2", "explore SELECT 2", "rows: 1"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        // `session_new_raw` (issue #630) differs only in the handshake's
        // session/new line (raw schema shape); the prompt phase is the plain
        // text reply.
        "session_new_raw" => {
            notify(out, agent_message("the answer is 42"));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
        other => {
            // Unknown scenario: respond success with a marker so a mis-spelled
            // scenario name fails loudly rather than hanging.
            notify(out, agent_message(&format!("unknown scenario: {other}")));
            respond_prompt(out, &id, StopReason::EndTurn);
        }
    }
}

// ---------------------------------------------------------------------------
// Notification builders
// ---------------------------------------------------------------------------

/// The ADR-0095 discovery catalog: the real SessionConfigOption wire shape
/// (id / category / currentValue / options[], camelCase) with one model entry
/// (two offered, one current) + one thought_level entry (three offered, one
/// current). Shared by the typed session/new respond and the raw
/// schema-shaped `session_new_raw` line so both pin the same catalog.
fn fake_config_options() -> serde_json::Value {
    serde_json::json!([
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "currentValue": "fake-opus",
            "options": [
                { "value": "fake-opus", "name": "Opus" },
                { "value": "fake-sonnet", "name": "Sonnet" },
            ],
        },
        {
            "id": "thought",
            "name": "Thinking",
            "category": "thought_level",
            "currentValue": "medium",
            "options": [
                { "value": "low", "name": "Low" },
                { "value": "medium", "name": "Medium" },
                { "value": "high", "name": "High" },
            ],
        },
    ])
}

fn notify(out: &mut std::io::Stdout, update: SessionUpdate) {
    let n = Notification::new(
        "session/update",
        SessionUpdateParams {
            session_id: "fake-session".into(),
            update,
        },
    );
    write_line(out, &n);
}

/// Emit one `session/update` as a hand-built JSON line in the schema-crate
/// wire shape named by `wire::MODELED_SCHEMA` (issue #611) --
/// `sessionUpdate` discriminator, one content block. Unlike [`notify`] this
/// never serializes our own types, so the engine's parse path is pinned to
/// the real-agent form.
fn raw_session_update(out: &mut std::io::Stdout, kind: &str, text: &str) {
    let line = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "fake-session",
            "update": {
                "sessionUpdate": kind,
                "messageId": "m1",
                "content": {"type": "text", "text": text},
            },
        },
    });
    write_line(out, &line);
}

/// Emit a `tool_call` start as a hand-built JSON line with a RAW kind string
/// (not our `ToolKind` enum) -- pins that a schema-legal kind the typed
/// helpers never emit still parses instead of dropping the whole line.
fn raw_tool_call_start(out: &mut std::io::Stdout, id: &str, title: &str, kind: &str) {
    let line = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "fake-session",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "title": title,
                "status": "in_progress",
                "kind": kind,
                "content": [],
            },
        },
    });
    write_line(out, &line);
}

fn agent_message(text: &str) -> SessionUpdate {
    SessionUpdate::AgentMessageChunk {
        message_id: Some("m1".into()),
        content: ContentBlock::text(text),
    }
}

/// An `agent_thought_chunk` carrying one text block (issue #611).
fn agent_thought(text: &str) -> SessionUpdate {
    SessionUpdate::AgentThoughtChunk {
        message_id: Some("mt1".into()),
        content: ContentBlock::text(text),
    }
}

fn tool_call_start(id: &str, title: &str, kind: ToolKind) -> SessionUpdate {
    SessionUpdate::ToolCall {
        tool_call_id: id.into(),
        title: Some(title.into()),
        status: ToolCallStatus::InProgress,
        kind: Some(kind),
        content: Vec::new(),
    }
}

fn tool_call_finish(id: &str, title: &str, output: &str) -> SessionUpdate {
    SessionUpdate::ToolCallUpdate {
        tool_call_id: id.into(),
        status: Some(ToolCallStatus::Completed),
        title: Some(title.into()),
        content: vec![ToolCallContent::Content {
            content: ContentBlock::text(output),
        }],
    }
}

/// A complete tool-call round trip on the wire: the start notification
/// immediately followed by the completed finish, nothing interleaved -- the
/// common fixture shape. Scenarios that interleave chunks between the two
/// (`pending_across_round`) or drive the raw wire (`tool_kind_read`) keep
/// the separate paths (issue #630).
fn notify_tool_call_roundtrip(
    out: &mut std::io::Stdout,
    id: &str,
    title: &str,
    kind: ToolKind,
    output: &str,
) {
    notify(out, tool_call_start(id, title, kind));
    notify(out, tool_call_finish(id, title, output));
}

fn tool_call_start_failed(id: &str, title: &str, kind: ToolKind, err: &str) -> SessionUpdate {
    // A tool call that arrives already Failed (the engine finalizes it).
    SessionUpdate::ToolCall {
        tool_call_id: id.into(),
        title: Some(title.into()),
        status: ToolCallStatus::Failed,
        kind: Some(kind),
        content: vec![ToolCallContent::Content {
            content: ContentBlock::text(err),
        }],
    }
}

fn permission_options(allow_always: bool) -> Vec<PermissionOption> {
    let mut options = vec![PermissionOption {
        id: "allow_once".into(),
        label: "Allow once".into(),
        kind: Some(PermissionOptionKind::AllowOnce),
    }];
    if allow_always {
        options.push(PermissionOption {
            id: "allow_always".into(),
            label: "Always allow".into(),
            kind: Some(PermissionOptionKind::AllowAlways),
        });
    }
    options.push(PermissionOption {
        id: "reject_once".into(),
        label: "Reject".into(),
        kind: Some(PermissionOptionKind::RejectOnce),
    });
    options
}

/// Drain the permission response, trace its outcome, then end the prompt
/// cooperatively (Cancelled when the engine refused/cancelled, else EndTurn).
fn finish_permission_turn(
    out: &mut std::io::Stdout,
    prompt_id: &RequestId,
    reader: &mut BufReader<std::io::StdinLock<'_>>,
    req_id: &RequestId,
    cancel_seen: &mut bool,
) {
    let response = drain_until_response(reader, req_id, cancel_seen);
    let outcome_type = response
        .as_ref()
        .and_then(|v| v.pointer("/result/outcome/type"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    trace_line(&format!("ACP_FAKE_PERMISSION_OUTCOME={outcome_type}"));
    if let Some(option) = response
        .as_ref()
        .and_then(|v| v.pointer("/result/outcome/optionId"))
        .and_then(serde_json::Value::as_str)
    {
        trace_line(&format!("ACP_FAKE_PERMISSION_OPTION={option}"));
    }
    if outcome_type == "cancelled" || *cancel_seen {
        respond_prompt(out, prompt_id, StopReason::Cancelled);
    } else {
        notify(out, agent_message("done"));
        respond_prompt(out, prompt_id, StopReason::EndTurn);
    }
}

#[allow(clippy::too_many_arguments)]
fn request_permission(
    out: &mut std::io::Stdout,
    req_id: &RequestId,
    tool_call_id: &str,
    name: Option<&str>,
    title: &str,
    kind: ToolKind,
    options: Vec<PermissionOption>,
) {
    let req = wire::Request::new(
        req_id.clone(),
        "session/request_permission",
        RequestPermissionParams {
            session_id: "fake-session".into(),
            tool_call: PermissionToolCall {
                tool_call_id: tool_call_id.into(),
                name: name.map(str::to_owned),
                title: Some(title.into()),
                kind: Some(kind),
            },
            options,
        },
    );
    write_line(out, &req);
}

// ---------------------------------------------------------------------------
// Response helpers
// ---------------------------------------------------------------------------

fn respond<W: Write>(out: &mut W, resp: &Response<impl serde::Serialize>) {
    write_line(out, resp);
}

fn respond_prompt(out: &mut std::io::Stdout, id: &RequestId, stop: StopReason) {
    respond(
        out,
        &Response::<PromptResult> {
            jsonrpc: "2.0".into(),
            id: id.clone(),
            result: Some(PromptResult { stop_reason: stop }),
            error: None,
        },
    );
}

fn write_line<W: Write, T: serde::Serialize>(out: &mut W, msg: &T) {
    if let Ok(s) = serde_json::to_string(msg) {
        let _ = writeln!(out, "{s}");
        let _ = out.flush();
    }
}

fn parse_id(v: &Option<serde_json::Value>) -> RequestId {
    match v {
        Some(serde_json::Value::Number(n)) => {
            n.as_u64().map(RequestId::Num).unwrap_or(RequestId::Null)
        }
        Some(serde_json::Value::String(s)) => RequestId::Str(s.clone()),
        _ => RequestId::Null,
    }
}

/// Block reading lines until a response matching `req_id` arrives (the
/// permission scenario's wait for the client's decision). Sets `cancel_seen`
/// if a session/cancel notification passes through. Returns the matching
/// response line when one arrived before EOF.
fn drain_until_response(
    reader: &mut BufReader<std::io::StdinLock<'_>>,
    req_id: &RequestId,
    cancel_seen: &mut bool,
) -> Option<serde_json::Value> {
    let target = serde_json::to_value(req_id).unwrap_or(serde_json::Value::Null);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return None;
        }
        let v: serde_json::Value = match serde_json::from_str(line.trim_end()) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if v.get("method").and_then(|m| m.as_str()) == Some("session/cancel") {
            *cancel_seen = true;
        }
        if v.get("id") == Some(&target) && v.get("method").is_none() {
            return Some(v);
        }
    }
}

/// A single-line probe used by the cancel scenario to notice a `session/cancel`
/// notification between progress emissions. Returns true if a line was read.
/// Sets `cancel_seen` on the notification.
fn drain_once(reader: &mut BufReader<std::io::StdinLock<'_>>, cancel_seen: &mut bool) -> bool {
    let mut line = String::new();
    // Cooperative contract: the engine sends session/cancel promptly once the
    // pump decides to cancel; the 20ms sleep between probes (in the caller)
    // bounds CPU while waiting for that line.
    let n = reader.read_line(&mut line).unwrap_or(0);
    if n == 0 {
        return false;
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim_end()) {
        if v.get("method").and_then(|m| m.as_str()) == Some("session/cancel") {
            *cancel_seen = true;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Bridge spawn + MCP client helpers (ADR-0085 wiring)
// ---------------------------------------------------------------------------

/// The spawned bridge child's stdio, stashed at `session/new` and read by the
/// `gateway_tool_call` scenario. The child handle is dropped after taking its
/// stdio: the bridge self-terminates on stdin EOF when this process exits, so
/// the handle is not needed for cleanup. The `Mutex` keeps the `static` `Sync`
/// without unsafe; the fake CLI is single-threaded, so there is never
/// contention.
struct BridgeProc {
    stdin: ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

static BRIDGE: Mutex<Option<BridgeProc>> = Mutex::new(None);

/// Spawn the bridge binary named in the `session/new` descriptor (when it is a
/// real path) and stash its stdio for the `gateway_tool_call` scenario. A
/// missing / empty / non-existent command is a no-op so the placeholder
/// descriptor and the no-bridge scenarios keep working unchanged.
fn try_spawn_bridge(server: &serde_json::Value) {
    let command = server
        .get("command")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if command.is_empty() || !std::path::Path::new(command).exists() {
        return;
    }
    let mut cmd = Command::new(command);
    // env is the `{name, value}` pair array the schema crate named by
    // `wire::MODELED_SCHEMA` defines for the session/new wire (issue #851) --
    // read it as the array the strict agents validate.
    if let Some(env) = server.get("env").and_then(serde_json::Value::as_array) {
        for var in env {
            if let (Some(k), Some(v)) = (
                var.get("name").and_then(serde_json::Value::as_str),
                var.get("value").and_then(serde_json::Value::as_str),
            ) {
                cmd.env(k, v);
            }
        }
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    *BRIDGE.lock().unwrap() = Some(BridgeProc {
        stdin,
        stdout: BufReader::new(stdout),
    });
}

/// Write one MCP request through the bridge as a single NDJSON line. A no-op
/// when no bridge was spawned (the scenario stays linear -- it does not branch
/// on every call).
fn bridge_write(msg: &serde_json::Value) {
    let mut guard = BRIDGE.lock().unwrap();
    let Some(b) = guard.as_mut() else {
        return;
    };
    if let Ok(s) = serde_json::to_string(msg) {
        let _ = writeln!(b.stdin, "{s}");
        let _ = b.stdin.flush();
    }
}

/// Read one NDJSON line back from the bridge. `None` on EOF, parse failure, or
/// no bridge -- draining scenarios treat a missing response as "the gateway
/// did not serve" and let the observable trace carry the assertion; consuming
/// scenarios (issue #854) `.expect` the response here to fail fast at the
/// source.
fn bridge_read() -> Option<serde_json::Value> {
    let mut guard = BRIDGE.lock().unwrap();
    let b = guard.as_mut()?;
    let mut line = String::new();
    if b.stdout.read_line(&mut line).unwrap_or(0) == 0 {
        return None;
    }
    serde_json::from_str(line.trim_end()).ok()
}

/// Build a JSON-RPC 2.0 request envelope for the bridge MCP channel.
fn mcp_request(id: u64, method: &str, params: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}
