//! Codex event stream engine for codex native `exec --json` (ADR-0094, #523;
//! renamed from `json_event_stream` by ADR-0097 Decision 2).
//!
//! Invoked by [`super::engine::AcpEngine::run`] when the adapter's
//! [`StreamFormat`] is [`CodexEventStream`]. Spawns `codex exec --json` with
//! the gateway bridge injected via `-c` config overrides, writes the flattened
//! window text to stdin, then reads NDJSON events from stdout and maps them to
//! [`TurnPhase`] / [`TraceEntry`] / [`Termination`] — the SAME [`LoopOutcome`]
//! shape the ACP path and the built-in loop return.
//!
//! Approval: unlike the ACP path (inline `session/request_permission`), the
//! codex event stream has no protocol-level pre-check. Gateway tool calls
//! carry the approval gate at the gateway (ADR-0085/0094). `--sandbox
//! read-only` does not prevent native command execution — a native
//! command still runs and lands here as a `command_execution` trace row
//! (ADR-0094's trace second source; measured on codex 0.147.0 on Windows,
//! issue #804). Gateway-served tool calls arrive as `mcp_tool_call` items
//! under a bare name; they fold into the trace but emit nothing live
//! (issue #1242) — the gateway serve's direct emission is the row's only
//! live source, while a namespaced `mcp_tool_call` (a native MCP server
//! codex reaches itself) renders its live pair here (issue #816).
//!
//! [`StreamFormat`]: super::adapter::StreamFormat
//! [`CodexEventStream`]: super::adapter::StreamFormat::CodexEventStream

use std::path::Path;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use super::engine::RoundTracker;
use crate::approval::OperationKind;
use crate::cancel::CancelToken;
use crate::contracts::loop_contract::{
    derived_step_ceiling, truncate_trace_excerpt, LoopOutcome, LoopRound, Termination, TraceEntry,
    MAX_WINDOW_RESUMES, TRACE_EXCERPT_MAX, WINDOW_CONVERGENCE_NUDGE,
};
use crate::contracts::progress::ProgressClock;
use crate::model::{CumulativeUsageDelta, TokenUsage, TraceEntryView, TurnPhase, TurnUsage};
use crate::persistence::recipe::{summary_detail_for, truncate_trace_summary};
use crate::runtime::acp::adapter::AdapterSpec;
use crate::runtime::acp::turn_io::{build_model_flags, flatten_prompt};
use crate::runtime::acp::wire::McpServer;

/// The trace-row tool identity for a native codex `command_execution` item.
/// The wire carries the full command but no tool name; the fold head counts
/// calls by tool, so the name stays this fixed identity (the claude path
/// surfaces its own wire tool name, e.g. `Bash`) and the command itself rides
/// the row's summary. Using the command as the name put the whole script into
/// the fold head.
const COMMAND_TOOL_NAME: &str = "shell";

// ---------------------------------------------------------------------------
// Event parser (pure)
// ---------------------------------------------------------------------------

/// One parsed codex `exec --json` event (ADR-0094). The variant set covers the
/// event types that drive the turn; unknown types map to [`Self::Other`] and
/// are ignored by the engine.
#[derive(Debug, PartialEq)]
pub(crate) enum CodexEvent {
    /// The conversation thread opened (`thread.started`): the `thread_id`
    /// is the session handle the windowed continuation resumes via
    /// `codex exec resume <thread_id>` (ADR-0128; live-measured on 0.154 --
    /// the id is a UUID the resume positional accepts directly).
    ThreadStarted { thread_id: String },
    /// The agent started its turn (`turn.started`).
    TurnStarted,
    /// The agent finished normally (`turn.completed`), carrying the turn's
    /// own usage report (ADR-0129 issue #1270, live-measured on 0.154: the
    /// `usage` field rides this event -- `exec --json` emits no
    /// `token_count.updated`). The payload is the turn's terminal value,
    /// not a process cumulative: each continuation window reports its own
    /// (ADR-0128), so the pump accumulates them. `None` when the event
    /// carried no usage or an all-zero one (the fail-closed sentinel).
    TurnCompleted { usage: Option<TokenUsage> },
    /// The turn failed with an error message (`turn.failed` + `error`).
    TurnFailed { error: String },
    /// Agent text fragment — accumulated across the turn (the `text` of an
    /// `agent_message` item).
    AgentMessage { text: String },
    /// The process's cumulative token usage report (`token_count.updated`,
    /// ADR-0129 issue #1270): `info.total_token_usage`, the session-wide
    /// counter the pump differences at the turn boundary (the cumulative
    /// family, Decision 2). `last_token_usage` (the latest active context
    /// size) stays unconsumed: the occupancy numerator rides the
    /// completed-window records, live-measured on 0.154 (`exec --json`
    /// emits no `token_count.updated` at all) -- a version that reports
    /// the counter mid-window could adopt it as a fresher latch
    /// (ADR-0130, issue #1274).
    TokenCount { total: TokenUsage },
    /// A completed reasoning item (the `text` of a `reasoning` item,
    /// issue #807) — the turn's thinking text. Never empty: an empty or
    /// missing text stays [`Self::Other`] at the parse boundary.
    Reasoning { text: String },
    /// A completed command execution (`command_execution` item). `exit_code`
    /// maps the trace outcome: zero succeeds, non-zero fails; an absent /
    /// null code is an unknown outcome that stays success.
    CommandExecution {
        /// Call id or command identifier (for trace row pairing).
        call_id: String,
        /// The wire's command string (the trace row's summary; the row's
        /// tool name is [`COMMAND_TOOL_NAME`]).
        command: String,
        /// The item's `exit_code`, when the wire carried one.
        exit_code: Option<i64>,
    },
    /// A completed gateway-served MCP tool call (`mcp_tool_call` item,
    /// issue #816). `failed` carries the wire's failure signal
    /// (`status == "failed"`; any other status — absent included — stays
    /// success, the exit-code-absent posture of issue #804), and
    /// `error_message` the wire's failure anchor when it carried one.
    /// `arguments` is the item's argument object serialized compact at the
    /// parse boundary (empty when the wire carried none).
    McpToolCall {
        /// Call id (for trace row pairing).
        call_id: String,
        /// The invoked tool's name, verbatim from the wire — the identity
        /// the gateway's dispatch row carries for every class but
        /// external dispatches, which it records under the resolved
        /// namespaced handle (ADR-0105). The settle-time merge
        /// (`merge_outcomes`) pairs the two: every gateway row queues
        /// under its own name (built-ins included) and a paired echo is
        /// replaced in place; an `mcp_invoke` echo instead consumes the
        /// turn's namespaced-row pool FIFO (issues #820 + #817).
        name: String,
        /// The wire's `arguments`, compact-serialized.
        arguments: String,
        /// Whether the wire reported the call failed.
        failed: bool,
        /// The wire's `error.message`, when the call failed with one.
        error_message: Option<String>,
    },
    /// An execution item opened (the `item.started` envelope of a
    /// `command_execution` / `mcp_tool_call` item): the agent's own tool
    /// execution begins -- a freeze segment for the no-progress clock
    /// (ADR-0115). Only the execution item types parse here; generation
    /// items (`agent_message`, `reasoning`) stay free activity.
    ExecutionStarted,
    /// Any other event type (ignored by the engine).
    Other,
}

/// Parse one NDJSON line (already deserialized to [`Value`]) into a
/// [`CodexEvent`]. Defensive: unknown shapes, missing fields, or type
/// mismatches produce [`CodexEvent::Other`], never panic.
///
/// The accepted shapes are the ones `codex exec --json` actually emits
/// (measured on codex 0.147.0, issue #804; the `mcp_tool_call` item is
/// protocol-pinned instead — codex 0.153.1, issue #816): dot-typed turn
/// events and
/// `item.completed` envelopes whose nested `item.type` discriminates the
/// payload. `item.started` is the streaming variant of the same items —
/// its payload is not yet aggregated and folding it would double every
/// row, so only its EXECUTION item types parse (into
/// [`CodexEvent::ExecutionStarted`], the no-progress freeze window opener,
/// ADR-0115); every other started item stays [`CodexEvent::Other`] like
/// every other unmeasured type; the reasoning item folds only its completed
/// envelope (issue #807), and `thread.started` parses into the resume-handle
/// capture (ADR-0128) -- no longer one of the ignored kinds.
pub(crate) fn parse_event(value: &Value) -> CodexEvent {
    let event_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match event_type {
        "thread.started" => value
            .get("thread_id")
            .and_then(|v| v.as_str())
            .map(|thread_id| CodexEvent::ThreadStarted {
                thread_id: thread_id.to_string(),
            })
            .unwrap_or(CodexEvent::Other),
        "token_count.updated" => value
            .get("info")
            .and_then(|info| info.get("total_token_usage"))
            .and_then(parse_codex_usage)
            .map(|total| CodexEvent::TokenCount { total })
            .unwrap_or(CodexEvent::Other),
        "turn.started" => CodexEvent::TurnStarted,
        "turn.completed" => CodexEvent::TurnCompleted {
            usage: value.get("usage").and_then(parse_codex_usage),
        },
        "turn.failed" => CodexEvent::TurnFailed {
            error: extract_error(value),
        },
        "turn.aborted" => CodexEvent::TurnFailed {
            // The abort vocabulary stays visible: an aborted turn is a
            // distinct wire event, not a failed one with a lost detail.
            error: extract_error_detail(value)
                .unwrap_or_else(|| "turn aborted (no error detail)".to_string()),
        },
        "item.started" => {
            // The freeze-window opener: only the execution item types (the
            // agent's own tool runs, an external wait) count -- generation
            // items started here are free activity and stay ignored.
            let item_type = value
                .get("item")
                .and_then(|item| item.get("type"))
                .and_then(|t| t.as_str())
                .unwrap_or("");
            match item_type {
                "command_execution" | "mcp_tool_call" => CodexEvent::ExecutionStarted,
                _ => CodexEvent::Other,
            }
        }
        "item.completed" => {
            // None = an item type the parser does not recognize, or a
            // recognized one with a degenerate payload (an empty
            // reasoning text, a missing agent_message text). Wire drift
            // lands here, so the drop stays observable at debug level;
            // the known-legitimate ignored kinds (thread.started,
            // non-execution item.started) never reach this arm.
            let event = parse_item(value.get("item"));
            if event.is_none() {
                log::debug!(
                    target: "toptopduck::acp",
                    "unrecognized or degenerate item.completed (item type: {}), staying Other",
                    value
                        .get("item")
                        .and_then(|item| item.get("type"))
                        .and_then(|t| t.as_str())
                        .unwrap_or("<missing>")
                );
            }
            event.unwrap_or(CodexEvent::Other)
        }
        _ => CodexEvent::Other,
    }
}

/// Parse + normalize one codex usage counter object (ADR-0129 Decision 1 --
/// the codex channel's collection point; the same shape serves both the
/// `turn.completed` terminal value and the `token_count.updated` fallback).
/// The counters follow the OpenAI family convention: `input_tokens` already
/// contains `cached_input_tokens` (a subset -- taken verbatim, never
/// re-added), `cache_write_input_tokens` is the cache-write subset, and
/// `reasoning_output_tokens` is the output split. An absent object, or one
/// whose MAIN PAIR (input + output) is all-zero, is the fail-closed
/// sentinel (`None`, Decision 3): a breakdown surviving an all-zero main
/// pair is a malformed report, not evidence.
fn parse_codex_usage(value: &Value) -> Option<TokenUsage> {
    let field = |name: &str| value.get(name).and_then(|v| v.as_u64()).unwrap_or(0);
    let input = field("input_tokens");
    let output = field("output_tokens");
    let cached = field("cached_input_tokens");
    let cache_write = field("cache_write_input_tokens");
    let reasoning = field("reasoning_output_tokens");
    if input == 0 && output == 0 {
        return None;
    }
    Some(TokenUsage {
        input_tokens: input,
        cache_read_tokens: cached,
        cache_write_tokens: cache_write,
        output_tokens: output,
        reasoning_tokens: (reasoning > 0).then_some(reasoning),
    })
}

/// Parse the nested `item` of an `item.completed` envelope. Only the item
/// types that drive the turn are recognized: `agent_message` (the text
/// rides `item.text`), `reasoning` (non-empty `item.text`, issue #807),
/// `command_execution` (issue #804), and `mcp_tool_call` — the
/// gateway-served tool call, whose shape is pinned from the codex 0.153.1
/// protocol definition, not a capture (issue #816).
fn parse_item(item: Option<&Value>) -> Option<CodexEvent> {
    let item = item?;
    match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
        "agent_message" => {
            item.get("text")
                .and_then(|v| v.as_str())
                .map(|text| CodexEvent::AgentMessage {
                    text: text.to_string(),
                })
        }
        "reasoning" => item
            .get("text")
            .and_then(|v| v.as_str())
            .filter(|text| !text.is_empty())
            .map(|text| CodexEvent::Reasoning {
                text: text.to_string(),
            }),
        "command_execution" => extract_command(item),
        "mcp_tool_call" => extract_mcp_tool_call(item),
        _ => None,
    }
}

/// Extract a completed `mcp_tool_call` item into its
/// [`CodexEvent::McpToolCall`] variant (issue #816). The tool name anchors
/// the row — a missing or empty one is degenerate and stays unparsed (no
/// identity to anchor the row); `id` falls back empty like the command
/// path. A missing `status` stays success (the exit-code-absent posture);
/// `"failed"` is the only failure vocabulary.
fn extract_mcp_tool_call(item: &Value) -> Option<CodexEvent> {
    let name = item
        .get("tool")
        .and_then(|v| v.as_str())
        .filter(|name| !name.is_empty())?;
    let call_id = item
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let arguments = item
        .get("arguments")
        .filter(|v| !v.is_null())
        .map(|v| v.to_string())
        .unwrap_or_default();
    let failed = item.get("status").and_then(|v| v.as_str()) == Some("failed");
    let error_message = item
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Some(CodexEvent::McpToolCall {
        call_id,
        name: name.to_string(),
        arguments,
        failed,
        error_message,
    })
}

/// The badge + argument digest a gateway call's settle trace row carries
/// (issue #816; the echo classes are live-silent since #1242): the badge is
/// [`super::engine::gateway_tool_badge`]'s
/// classification ladder (shared with the ACP fold layer since issue #1222;
/// a bare unknown name approximates the gateway's CLI arm as `Execute`
/// because the registration table is not reachable from the stream layer).
/// The digest is the wire's compact argument JSON under the shared trace
/// summary discipline (512-char head + 4KB summary_detail when cut); an
/// empty digest (no arguments, or an empty argument object) degrades to the
/// tool name so the row never renders bare.
fn mcp_tool_call_display(name: &str, arguments: &str) -> (OperationKind, String, Option<String>) {
    let kind = super::engine::gateway_tool_badge(name);
    let (digest, detail) = if arguments.is_empty() || arguments == "{}" {
        (name.to_string(), None)
    } else {
        (
            truncate_trace_summary(arguments),
            summary_detail_for(arguments),
        )
    };
    (kind, digest, detail)
}

/// Extract the error detail from a terminal-turn event, falling back
/// through common field names; `None` when the wire carried no detail.
fn extract_error_detail(value: &Value) -> Option<String> {
    value
        .get("error")
        .and_then(|v| {
            v.as_str().map(|s| s.to_string()).or_else(|| {
                v.get("message")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
            })
        })
        .or_else(|| {
            value
                .get("message")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
}

/// The failed-turn error message: the wire detail, or the generic failed
/// fallback.
fn extract_error(value: &Value) -> String {
    extract_error_detail(value).unwrap_or_else(|| "turn failed (no error detail)".to_string())
}

/// Extract a completed `command_execution` item into its
/// [`CodexEvent::CommandExecution`] variant. The call id is `item.id` (a
/// `call_id` spelling is tolerated); a missing command contributes nothing.
fn extract_command(item: &Value) -> Option<CodexEvent> {
    let command = item
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::to_string)?;

    let call_id = item
        .get("id")
        .or_else(|| item.get("call_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // as_i64 is None for a missing or null code -- an unknown outcome.
    let exit_code = item.get("exit_code").and_then(|v| v.as_i64());

    Some(CodexEvent::CommandExecution {
        call_id,
        command,
        exit_code,
    })
}

// ---------------------------------------------------------------------------
// Config override builder (pure)
// ---------------------------------------------------------------------------

/// Encode `value` as a TOML string scalar. `-c key=value` override values
/// are parsed with TOML semantics on the codex side, so a bare numeric port
/// lands as an integer and codex rejects the whole config; Windows paths
/// fare likewise. The `toml` encoder owns the escaping (backslashes,
/// embedded quotes).
fn encode_toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

/// Build the `-c key=value` argv segments that inject the gateway bridge MCP
/// server entry into codex's runtime config (ADR-0094 Decision 4). Each
/// `McpServer::Stdio` in `mcp_servers` becomes a set of `-c` overrides under
/// `mcp_servers.<name>`. Scalar values go through [`encode_toml_string`] so
/// overrides stay shape-safe regardless of value content.
pub(crate) fn build_config_overrides(mcp_servers: &[McpServer]) -> Vec<String> {
    let mut flags = Vec::new();
    for server in mcp_servers {
        if let McpServer::Stdio {
            name,
            command,
            args,
            env,
        } = server
        {
            flags.push("-c".to_string());
            flags.push(format!(
                "mcp_servers.{name}.command={}",
                encode_toml_string(command)
            ));
            if !args.is_empty() {
                let joined = args
                    .iter()
                    .map(|a| encode_toml_string(a))
                    .collect::<Vec<_>>()
                    .join(", ");
                flags.push("-c".to_string());
                flags.push(format!("mcp_servers.{name}.args=[{joined}]"));
            }
            for var in env {
                flags.push("-c".to_string());
                flags.push(format!(
                    "mcp_servers.{name}.env.{}={}",
                    var.name,
                    encode_toml_string(&var.value)
                ));
            }
            // Server-level tool-approval posture (issue #800): codex exec's
            // approval gate auto-rejects annotation-less MCP tools (their
            // destructive / open-world hints default to needing approval) —
            // `user cancelled MCP tool call` before the call reaches the
            // gateway. Gated on the gateway server IDENTITY, not loop
            // membership: only the bridge ever earns `approve`, so a future
            // non-gateway Stdio entry in this slice cannot silently inherit
            // the exemption; the shell approval policy and the read-only
            // sandbox posture (ADR-0094) are untouched.
            if name.as_str() == crate::contracts::GATEWAY_SERVER_NAME {
                flags.push("-c".to_string());
                flags.push(format!(
                    "mcp_servers.{name}.default_tools_approval_mode={}",
                    encode_toml_string("approve")
                ));
            }
        }
    }
    flags
}

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

/// Drive one codex `exec --json` turn (ADR-0094). Spawns the CLI with the
/// bridge MCP injected via config overrides, writes the flattened prompt to
/// stdin, reads NDJSON events from stdout, and returns the SAME [`LoopOutcome`]
/// shape as the ACP path. The caller owns the cancel token + execution caps;
/// `on_phase` mirrors the ACP path's phase emission.
///
/// `approval` + `sink` are accepted for signature parity with the ACP path but
/// unused — the gateway enforces approval (ADR-0094 Decision 5); the JSON event
/// stream has no protocol-level permission request.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_codex_event_stream(
    adapter: &AdapterSpec,
    cancel: Arc<CancelToken>,
    step_cap: u32,
    no_progress_cap: Option<Duration>,
    input: &super::engine::AcpTurnInput,
    binary: &Path,
    _approval: &crate::approval::ApprovalState,
    _sink: &dyn crate::approval::ApprovalSink,
    mut on_phase: impl FnMut(TurnPhase),
) -> LoopOutcome {
    let guard = cancel.begin_turn();

    // No-progress watchdog (same predicate as the ACP path, ADR-0115):
    // inbound event lines re-arm the clock (touch below), and the agent's
    // own tool executions freeze it -- an `item.started` envelope for a
    // `command_execution` / `mcp_tool_call` item opens a freeze window the
    // matching completion echo closes (`reconcile_exec_freeze` below). A
    // silent native codex command running past the cap is exactly the
    // legal-wait shape the cap must not kill. Gateway-routed calls are
    // additionally covered by the gateway's own serve-side freeze.
    let clock = no_progress_cap
        .map(|timeout| ProgressClock::arm_and_publish(guard.generation(), &cancel, timeout));

    // Spawn codex exec --json with the bridge injected via -c overrides +
    // the ADR-0095 model / thought-level selections: the model rides
    // `[model_arg, id]` right after the argv prefix, the thought level rides
    // a `-c {key}={value}` override (the same `-c` mechanism as the bridge).
    // No window budget rides the spawn (openai/codex#12336).
    let config_flags = build_config_overrides(&input.mcp_servers);
    let model_flags = build_model_flags(
        adapter,
        input.model.as_deref(),
        input.thought_level.as_deref(),
    );
    let mut child = match super::process::spawn_turn(
        binary,
        &adapter.argv,
        &adapter.env,
        &model_flags,
        &config_flags,
        &input.cwd,
    ) {
        Ok(c) => c,
        Err(e) => {
            return outcome(
                Termination::Runtime(format!("failed to spawn codex exec `{}`: {e}", adapter.id)),
                Vec::new(),
                None,
                None,
            )
        }
    };

    // Write the flattened prompt to stdin, then close stdin so codex begins
    // processing (exec reads the prompt from stdin when no positional arg is
    // given). The write rides the cancel-aware helper (issue #808): a CLI
    // that stalls before draining stdin cannot wedge the turn before the
    // pump loop's cancel check becomes reachable. The two former per-write
    // failure messages collapse into one (the flush leg only failed on an
    // already-broken pipe, which the single message now names).
    let stdin = child.stdin.take().expect("piped stdin");
    let prompt = flatten_prompt(&input.prompt_blocks);
    match super::process::write_prompt_with_cancel(stdin, prompt, &cancel, &mut child) {
        super::process::StdinWriteOutcome::Done => {}
        super::process::StdinWriteOutcome::Failed(e) => {
            return outcome(
                Termination::Runtime(format!("stdin write failed: {e}")),
                Vec::new(),
                None,
                None,
            )
        }
        super::process::StdinWriteOutcome::Cancelled => {
            // ADR-0115: the pre-pump relabel -- a watchdog fire during
            // the stdin drain is generation silence past the cap.
            return outcome(
                ProgressClock::cancel_landing(clock.as_ref()),
                Vec::new(),
                None,
                None,
            );
        }
    }

    let stdout = child.stdout.take().expect("piped stdout");

    // Reader thread (shared, line-capped -- issue #639).
    let mut rx = super::process::spawn_line_reader(stdout);

    // Signal Thinking once before the event pump (one exec invocation = one
    // turn = one thinking wait).
    on_phase(TurnPhase::Thinking { attempt: 1 });

    let mut pump = JsonPump::new(step_cap, clock.clone(), input.model.clone());

    let mut termination: Option<Termination>;
    // Windowed auto-continuation (ADR-0128): a turn-limit `turn.failed` is
    // the window boundary -- under the resume budget the engine spawns
    // `exec resume <thread_id>` (the convergence nudge is the resumed
    // window's prompt alone, so nothing of it persists), keeping the pump's
    // rounds, the cancel token, and the watchdog clock on the turn's one
    // trajectory. The whole budget spent lands the derived ceiling below.
    let mut window_resumes = 0u32;
    let mut discards = super::process::DiscardLog::new();

    loop {
        // Cancel check (mirrors the ACP loop-top check).
        if cancel.is_requested() {
            termination = Some(Termination::Cancelled);
            break;
        }

        match rx.recv_timeout(super::process::PUMP_POLL_INTERVAL) {
            Ok(line) => {
                // Inbound stream activity (ADR-0115): re-arm the
                // no-progress clock before anything else.
                if let Some(clock) = clock.as_ref() {
                    clock.touch();
                }
                let value: Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => {
                        // Top-level discard, answerable in logs (#886).
                        super::process::note_discard(&mut discards, adapter.id.as_str(), &line);
                        continue; // skip unparseable line
                    }
                };
                if let Some(term) = pump.fold(parse_event(&value), &mut on_phase) {
                    // A window boundary (the modelled turn-limit signal,
                    // ADR-0128 -- compat-reserved with no live event
                    // source): resume the same session when the budget
                    // allows and the thread id is in hand.
                    let window_trip = matches!(term, Termination::StepCap(_))
                        && window_resumes < MAX_WINDOW_RESUMES
                        && pump.thread_id.is_some();
                    if window_trip {
                        let thread_id = pump.thread_id.clone().expect("checked above");
                        window_resumes += 1;
                        super::process::kill_and_reap(&mut child);
                        let resume_argv: Vec<String> = adapter
                            .argv
                            .iter()
                            .cloned()
                            .chain([
                                "resume".to_string(),
                                thread_id.to_string(),
                                WINDOW_CONVERGENCE_NUDGE.to_string(),
                            ])
                            .collect();
                        match super::process::spawn_turn(
                            binary,
                            &resume_argv,
                            &adapter.env,
                            &model_flags,
                            &config_flags,
                            &input.cwd,
                        ) {
                            Ok(c) => {
                                child = c;
                                // The nudge rides the PROMPT positional; a
                                // held-open stdin would block the CLI's
                                // "additional input from stdin" read, so the
                                // pipe closes (EOF) at once.
                                drop(child.stdin.take());
                                let stdout = child.stdout.take().expect("piped stdout");
                                rx = super::process::spawn_line_reader(stdout);
                                continue;
                            }
                            Err(e) => {
                                termination = Some(Termination::Runtime(format!(
                                    "failed to spawn codex exec resume `{}`: {e}",
                                    adapter.id
                                )));
                                break;
                            }
                        }
                    }
                    termination = Some(term);
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // stdout closed before a terminal event. If the tracker holds
                // terminal text, treat it as success (codex may close stdout
                // after the final message without an explicit turn.completed);
                // otherwise it is an external-runtime failure.
                termination = Some(
                    pump.tracker
                        .text_or_runtime("codex closed stdout without a terminal event"),
                );
                break;
            }
        }
    }

    // The whole resume budget spent: the landing carries the derived total
    // budget every windowed runtime renders (ADR-0128).
    if let Some(Termination::StepCap(_)) = termination {
        termination = Some(Termination::StepCap(derived_step_ceiling(step_cap)));
    }

    super::process::kill_and_reap(&mut child);

    let term = termination.unwrap_or_else(|| {
        // No terminal event and no error — the pump exited without resolution.
        // Treat the terminal text as the answer if any; otherwise an
        // external-runtime failure.
        pump.tracker
            .text_or_runtime("codex turn ended without a terminal event")
    });

    // Close the trailing round's thought stream before the settle (the
    // claude path's turn-end freeze, issue #807): `settle_rounds` reads
    // only frozen thinking, so an unfrozen buffer would silently drop, and
    // a call-less trailing round holding reasoning must survive the pop.
    // No pending-row drain here -- command events carry no result frame.
    pump.tracker.freeze_trailing_thinking(&mut on_phase);
    // ADR-0115: a cancel landing after the clock latched is the watchdog's
    // (generation silence past the cap), not a user cancel.
    let term = match term {
        Termination::Cancelled => ProgressClock::cancel_landing(clock.as_ref()),
        other => other,
    };
    // Read ahead of the settle -- `settle_rounds` consumes the tracker.
    let usage = pump.settle_usage();
    let occupancy = pump.occupancy();
    let rounds = pump.tracker.settle_rounds(&term);
    outcome(term, rounds, usage, occupancy)
}

/// Mutable state accumulated while pumping codex events. The round
/// bookkeeping + terminal-text fallback are shared with the other stream
/// paths (ADR-0103, issues #611/#612/#613); command events carry no result
/// frame, so no pending-row drain exists here.
struct JsonPump {
    tracker: RoundTracker,
    /// The conversation's thread id once `thread.started` arrives -- the
    /// `codex exec resume` handle (ADR-0128). `None` before the frame (or
    /// on a stream that never sent one), in which case a window trip has
    /// no resume channel and lands the ceiling.
    thread_id: Option<String>,
    /// The window cap the turn-limit fold reports -- the WINDOW-TRIP signal
    /// only (ADR-0128): the driver resumes under the budget and lands the
    /// derived ceiling otherwise, so no app-side counting rides this path.
    step_cap: u32,
    /// The turn's no-progress clock (ADR-0115): open execution windows
    /// freeze it -- a silent native codex command running past the cap is
    /// a legal external wait, not generation silence.
    clock: Option<Arc<ProgressClock>>,
    /// In-flight execution items (`item.started` seen, completion echo not
    /// yet). Started/completed are envelope pairs for the same item, so a
    /// saturating depth pairs them; a stream that dies mid-execution ends
    /// the pump, and the guard dies with it (the ACP pending-window
    /// lifecycle).
    exec_depth: u32,
    /// The cumulative usage counter's boundary differentiator (ADR-0129
    /// issue #1270): `token_count.updated` reports `total_token_usage`, a
    /// process-level cumulative value the pump differences at the turn
    /// boundary (Decision 2). A resumed window (`codex exec resume`) is a
    /// NEW process whose counter starts over -- the negative boundary
    /// delta re-latches the baseline and fails the turn closed. A FALLBACK
    /// only: live-measured on 0.154, `exec --json` emits no
    /// `token_count.updated` -- the turn's usage rides `turn.completed`.
    usage_delta: CumulativeUsageDelta,
    /// The `turn.completed` usage sum (ADR-0129 issue #1270): each event
    /// carries its own window's terminal value (ADR-0128 continuation
    /// emits one per window), accumulated so a multi-window turn carries
    /// its full spend. The authoritative source -- `settle_usage` adopts
    /// it whenever it is non-zero, the differentiator only otherwise.
    turn_usage: crate::model::TokenUsage,
    /// The LAST completed window's usage (ADR-0130, issue #1274): the
    /// occupancy numerator's latch -- the same per-record replace the
    /// built-in fold applies. Each `turn.completed` with a usage report
    /// replaces it (the freshest context measurement); a window without a
    /// usage report replaces nothing (the reading it earned stays).
    /// `None` until the first report (fail-closed, no zero reading).
    last_window_usage: Option<crate::model::TokenUsage>,
    /// Held while `exec_depth` > 0 (the open execution window).
    exec_freeze: Option<crate::contracts::progress::FreezeGuard>,
    /// The session's model id (ADR-0130 Decision 4, #1290): the
    /// occupancy denominator's catalog
    /// key. `None` when the turn input carried no model (the CLI's own
    /// default then serves, unidentifiable) -- the reading stays hollow.
    model: Option<String>,
}

impl JsonPump {
    fn new(step_cap: u32, clock: Option<Arc<ProgressClock>>, model: Option<String>) -> Self {
        Self {
            tracker: RoundTracker::new(),
            thread_id: None,
            step_cap,
            clock,
            exec_depth: 0,
            exec_freeze: None,
            usage_delta: CumulativeUsageDelta::new(),
            turn_usage: crate::model::TokenUsage::default(),
            last_window_usage: None,
            model,
        }
    }

    /// The turn's usage (ADR-0129 issue #1270): the `turn.completed`
    /// terminal sum when the stream reported one (the authoritative source,
    /// live-measured on 0.154), the cumulative counter's boundary growth
    /// otherwise (the `token_count.updated` fallback). Either way a
    /// HOST-turn aggregate -- codex reports only a process aggregate or a
    /// window terminal value, so attribution never splits (Decision 6).
    fn settle_usage(&self) -> Option<TurnUsage> {
        let total = if self.turn_usage.is_zero() {
            self.usage_delta.settle()?
        } else {
            self.turn_usage
        };
        Some(TurnUsage {
            total,
            subagents: Vec::new(),
        })
    }

    /// The turn's occupancy numerator (ADR-0130, issue #1274): the LAST
    /// completed window's context size, the OpenAI arm of the protocol
    /// split (server-side chaining: the derived total IS the active
    /// context). The cumulative counter (the BILLING fallback) never
    /// produces a reading; `None` when no window completed (fail-closed,
    /// no zero reading) -- a hollow ring, never a fabricated zero.
    /// ADR-0130 Decision 4 (#1290):
    /// the denominator stamps here off the session's model id -- an absent
    /// or uncataloged id stays hollow.
    fn occupancy(&self) -> Option<crate::model::OccupancySnapshot> {
        self.last_window_usage.map(|last| {
            let mut snapshot = crate::model::OccupancySnapshot::from_last_roundtrip(
                last,
                Some(crate::model::Protocol::Openai),
            );
            crate::provider::context_window::stamp(&mut snapshot, self.model.as_deref());
            snapshot
        })
    }

    /// Reconcile the execution freeze with the in-flight depth (ADR-0115):
    /// an open window holds a freeze; the last completion releases it.
    /// Idempotent; call after every depth mutation.
    fn reconcile_exec_freeze(&mut self) {
        match (self.exec_freeze.is_some(), self.exec_depth == 0) {
            (false, false) => {
                self.exec_freeze = self.clock.as_ref().map(|c| c.freeze());
            }
            (true, true) => self.exec_freeze = None,
            _ => {}
        }
    }

    /// Fold one parsed event: emit live phases, accumulate the round
    /// bookkeeping, and return the turn's termination when the event is a
    /// terminal one (issue #613 -- the claude path's pump fold seam).
    fn fold(
        &mut self,
        event: CodexEvent,
        on_phase: &mut impl FnMut(TurnPhase),
    ) -> Option<Termination> {
        match event {
            CodexEvent::ThreadStarted { thread_id } => {
                // The resume handle (ADR-0128): first writer wins -- a
                // resumed window's `thread.started` echoes the SAME id (the
                // conversation thread is the session), so the latch is
                // idempotent by construction.
                self.thread_id.get_or_insert(thread_id);
                None
            }
            CodexEvent::TokenCount { total } => {
                // ADR-0129 Decision 2 (issue #1270): feed the cumulative
                // counter; the differentiator owns the boundary semantics
                // (first reading counts in full, a resumed process's reset
                // fails the turn closed).
                self.usage_delta.feed(&total);
                None
            }
            // Already signaled Thinking before the pump; a redundant signal
            // would confuse the UI. No-op.
            CodexEvent::TurnStarted => None,
            CodexEvent::ExecutionStarted => {
                // The execution window opens: freeze the clock for the
                // agent's own tool run (ADR-0115).
                self.exec_depth += 1;
                self.reconcile_exec_freeze();
                None
            }
            CodexEvent::TurnCompleted { usage } => {
                // ADR-0129 issue #1270: the event's terminal usage is the
                // window's own report -- accumulate (one event per
                // continuation window, ADR-0128), never difference.
                if let Some(usage) = usage {
                    self.turn_usage.add(&usage);
                    // ADR-0130 (issue #1274): the window's usage is also
                    // the occupancy numerator's latch -- the freshest
                    // context measurement wins, a cancel keeps the reading
                    // it earned (the same already-reported rule the usage
                    // sum applies).
                    self.last_window_usage = Some(usage);
                }
                Some(Termination::Text(self.tracker.terminal_text()))
            }
            CodexEvent::TurnFailed { error } => {
                // A turn-limit failure is the WINDOW-TRIP signal the driver
                // resumes off (ADR-0128); any other failure stays the turn's
                // own Runtime. Both classifications log the full error text:
                // the wording is not live-pinned, so drift must stay
                // answerable from the log.
                if error.to_ascii_lowercase().contains("turn limit") {
                    log::warn!("codex turn.failed read as the step window boundary: {error}");
                    Some(Termination::StepCap(self.step_cap))
                } else {
                    log::warn!("codex turn.failed read as a runtime failure: {error}");
                    Some(Termination::Runtime(error))
                }
            }
            CodexEvent::AgentMessage { text } => {
                // Empty text (an `agent_message` item carrying an empty
                // text string) would open a ghost round and fire a phantom
                // Thinking pointer; skip it (the claude path guards the
                // same case before push_prose).
                if !text.is_empty() {
                    self.tracker.push_prose(&text, on_phase);
                }
                None
            }
            CodexEvent::CommandExecution {
                call_id,
                command,
                exit_code,
            } => {
                // The completion echo closes the execution window.
                self.exec_depth = self.exec_depth.saturating_sub(1);
                self.reconcile_exec_freeze();
                // exit_code maps the row's success (issue #804): zero (or
                // absent -- an unknown outcome) succeeds, non-zero fails
                // with the code as the failure anchor.
                // The same summary discipline as every other trace row
                // (ADR-0078, issue #1636): the head cuts at the trace-summary
                // budget and a cut command carries its bounded full text as
                // the expand detail (a native command is the one trace row
                // with no gateway/classification producer to run it).
                let summary = truncate_trace_summary(&command);
                let summary_detail = summary_detail_for(&command);
                let entry = match exit_code {
                    Some(code) if code != 0 => TraceEntry::failed(
                        call_id,
                        COMMAND_TOOL_NAME,
                        OperationKind::Execute,
                        summary.clone(),
                        format!("command exited with code {code}"),
                    ),
                    _ => TraceEntry::succeeded(
                        call_id,
                        COMMAND_TOOL_NAME,
                        OperationKind::Execute,
                        summary.clone(),
                        String::new(),
                    ),
                }
                .with_summary_detail(summary_detail.clone());
                // The round's first call freezes its thinking BEFORE the
                // batch's ToolCallStarted (the live order the frontend's
                // round grouping relies on).
                let round = self.tracker.call_round(on_phase);
                on_phase(TurnPhase::ToolCallStarted {
                    id: None,
                    name: COMMAND_TOOL_NAME.to_string(),
                    operation_kind: OperationKind::Execute,
                    summary,
                    summary_detail,
                    task: None,
                });
                on_phase(TurnPhase::ToolCallCompleted(TraceEntryView::from(&entry)));
                self.tracker.land_call(round, entry);
                None
            }
            CodexEvent::Reasoning { text } => {
                // The parse boundary guarantees a non-empty text, so the
                // fold needs no empty guard. Duration stays pinned to 0
                // (push_thought_pinned's no-clock contract, issue #807).
                self.tracker.push_thought_pinned(&text, on_phase);
                None
            }
            CodexEvent::McpToolCall {
                call_id,
                name,
                arguments,
                failed,
                error_message,
            } => {
                // The completion echo closes the execution window.
                self.exec_depth = self.exec_depth.saturating_sub(1);
                self.reconcile_exec_freeze();
                // A BARE name is the bridge face (the built-in / CLI / meta
                // tools the gateway advertises; codex surfaces its own MCP
                // servers namespaced). A gateway-routed echo stays
                // live-silent (issue #1242): the gateway serve emits the
                // row's authoritative phases itself, so this fold only
                // accumulates the settle merge's anchor.
                let gateway_routed = !crate::contracts::naming::is_namespaced(&name);
                // The badge + digest replay the gateway's dispatch row
                // where the stream layer can (issue #816). The settle-time
                // merge (`merge_outcomes`) replaces this echo in place with
                // the gateway's authoritative row whenever the gateway can
                // account for the call: per-name quota (built-ins included)
                // or the `mcp_invoke` pool (issues #820 + #817).
                let (operation_kind, summary, summary_detail) =
                    mcp_tool_call_display(&name, &arguments);
                let entry = if failed {
                    // An empty message degrades to the constructor's
                    // failure-anchor fallback — the anchor is never empty;
                    // a longer one truncates under the trace-excerpt
                    // discipline (the bounded-anchor caller contract). The
                    // message itself rides the failure detail under the
                    // detail cap (issue #1610): the wire's error text is
                    // what the model saw.
                    let message = error_message.as_deref().unwrap_or("");
                    TraceEntry::failed(
                        call_id,
                        name.clone(),
                        operation_kind,
                        summary.clone(),
                        truncate_trace_excerpt(message, TRACE_EXCERPT_MAX),
                    )
                    .with_failure_detail(message)
                    .with_summary_detail(summary_detail.clone())
                } else {
                    TraceEntry::succeeded(
                        call_id,
                        name.clone(),
                        operation_kind,
                        summary.clone(),
                        String::new(),
                    )
                    .with_summary_detail(summary_detail.clone())
                };
                // Same-point phase pair + round landing as the
                // command_execution shape (issue #816): the round's first
                // call freezes the thinking BEFORE the batch's
                // ToolCallStarted (the live order). A gateway-routed echo
                // skips the pair (issue #1242) -- the landing stays.
                let round = self.tracker.call_round(on_phase);
                if !gateway_routed {
                    on_phase(TurnPhase::ToolCallStarted {
                        id: None,
                        name,
                        operation_kind,
                        summary,
                        summary_detail,
                        task: None,
                    });
                    on_phase(TurnPhase::ToolCallCompleted(TraceEntryView::from(&entry)));
                }
                self.tracker.land_call(round, entry);
                None
            }
            CodexEvent::Other => None,
        }
    }
}

/// Build the [`LoopOutcome`] (same shape as the ACP engine's `outcome`).
fn outcome(
    termination: Termination,
    rounds: Vec<LoopRound>,
    usage: Option<TurnUsage>,
    occupancy: Option<crate::model::OccupancySnapshot>,
) -> LoopOutcome {
    LoopOutcome {
        termination,
        // Promotions are gateway-side (ADR-0085: the bridge -> gateway ->
        // analysis_tools::dispatch path); the JSON event stream engine owns only the
        // event-driving half.
        promotions: Vec::new(),
        // ADR-0103 (issue #613): the trajectory settles per round (each
        // batch round carries its prose); an empty trajectory stays an
        // empty round list (no ghost round).
        trace: rounds,
        usage,
        // ADR-0095: `exec --json` exposes no config catalog -- no discovery.
        discovered_runtime: None,
        // ADR-0130 (issue #1274): the event stream joins the occupancy
        // channel -- the LAST completed window's usage is the numerator
        // (the built-in fold's OpenAI arm, the same per-record replace).
        // The BILLING channel is untouched: usage stays the windows' sum
        // with its counter fallback (ADR-0129).
        occupancy,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::loop_contract::TRACE_FAILURE_DETAIL_MAX;
    use crate::runtime::acp::wire::McpServer;
    use serde_json::json;
    use std::collections::BTreeMap;

    // --- parse_event --------------------------------------------------------

    /// One full turn as the real CLI emits it (codex 0.147.0, captured in
    /// issue #804; values neutralized). Every measured
    /// turn/command/agent/reasoning wire-format pin below traces back to
    /// these lines (the `turn.failed` error-field forms are synthetic
    /// defensive fallbacks); the `mcp_tool_call` shape is protocol-pinned
    /// instead (its own fixture, issue #816).
    const MEASURED_TURN_NDJSON: &[&str] = &[
        r#"{"type":"thread.started","thread_id":"<uuid>"}"#,
        r#"{"type":"turn.started"}"#,
        r#"{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"thinking..."}}"#,
        r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"<command>","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"<command>","aggregated_output":"<output>","exit_code":0,"status":"completed"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"the answer"}}"#,
        r#"{"type":"turn.completed","usage":{"input_tokens":20552,"cached_input_tokens":3840,"cache_write_input_tokens":0,"output_tokens":5,"reasoning_output_tokens":0}}"#,
    ];

    /// Parse one fixture line (the lines are literals; a deserialization
    /// failure is a fixture-authoring error, never a runtime one).
    fn fixture_event(line: &str) -> CodexEvent {
        let v: Value = serde_json::from_str(line).unwrap();
        parse_event(&v)
    }

    /// The end-of-turn freeze + settle the driver performs (the claude
    /// path's settle seam, issue #807): freeze the trailing round's thought
    /// stream (its ThinkingCompleted renders live), then settle the rounds
    /// under the turn's termination.
    fn settle(
        mut pump: JsonPump,
        phases: &mut Vec<TurnPhase>,
        termination: &Termination,
    ) -> Vec<LoopRound> {
        pump.tracker
            .freeze_trailing_thinking(&mut |p| phases.push(p));
        pump.tracker.settle_rounds(termination)
    }

    #[test]
    fn parse_turn_started() {
        assert_eq!(
            fixture_event(MEASURED_TURN_NDJSON[1]),
            CodexEvent::TurnStarted
        );
    }

    /// The terminal event carries the turn's own usage (live-measured on
    /// 0.154: usage rides `turn.completed`; `exec --json` emits no
    /// `token_count.updated`), parsed with the OpenAI-family verbatim
    /// input, the cache-write subset, and the zero-split fold.
    #[test]
    fn parse_turn_completed_with_usage() {
        match fixture_event(MEASURED_TURN_NDJSON[6]) {
            CodexEvent::TurnCompleted { usage } => {
                let usage = usage.expect("a non-zero report is evidence");
                assert_eq!(usage.input_tokens, 20552, "taken verbatim (cache inside)");
                assert_eq!(usage.cache_read_tokens, 3840);
                assert_eq!(usage.cache_write_tokens, 0);
                assert_eq!(usage.output_tokens, 5);
                assert_eq!(usage.reasoning_tokens, None, "a zero split folds away");
            }
            other => panic!("expected TurnCompleted, got {other:?}"),
        }
        // An all-zero object -- or a breakdown surviving an all-zero main
        // pair -- is a malformed report, not evidence: the fail-closed
        // sentinel (Decision 3).
        let zero = json!({
            "type": "turn.completed",
            "usage": {
                "input_tokens": 0,
                "output_tokens": 0,
                "cached_input_tokens": 500,
            },
        });
        match parse_event(&zero) {
            CodexEvent::TurnCompleted { usage } => {
                assert!(
                    usage.is_none(),
                    "a cache-only survivor is malformed, not evidence"
                )
            }
            other => panic!("expected TurnCompleted, got {other:?}"),
        }
    }

    /// The `error` field never triggered in the captured turns; both field
    /// forms stay defensive fallbacks (issue #804).
    #[test]
    fn parse_turn_failed_error_string() {
        let v: Value = serde_json::json!({"type": "turn.failed", "error": "rate limited"});
        assert_eq!(
            parse_event(&v),
            CodexEvent::TurnFailed {
                error: "rate limited".into()
            }
        );
    }

    #[test]
    fn parse_turn_failed_error_object() {
        let v: Value =
            serde_json::json!({"type": "turn.failed", "error": {"message": "bad config"}});
        assert_eq!(
            parse_event(&v),
            CodexEvent::TurnFailed {
                error: "bad config".into()
            }
        );
    }

    /// An aborted turn keeps its abort vocabulary in the fallback — an
    /// abort is a distinct wire event, not a failure with a lost detail.
    #[test]
    fn parse_turn_aborted_without_error_detail() {
        let v: Value = serde_json::json!({"type": "turn.aborted"});
        assert_eq!(
            parse_event(&v),
            CodexEvent::TurnFailed {
                error: "turn aborted (no error detail)".into()
            }
        );
    }

    #[test]
    fn parse_item_completed_agent_message() {
        assert_eq!(
            fixture_event(MEASURED_TURN_NDJSON[5]),
            CodexEvent::AgentMessage {
                text: "the answer".into()
            }
        );
    }

    #[test]
    fn parse_item_completed_command_execution_zero_exit() {
        assert_eq!(
            fixture_event(MEASURED_TURN_NDJSON[4]),
            CodexEvent::CommandExecution {
                call_id: "item_1".into(),
                command: "<command>".into(),
                exit_code: Some(0),
            }
        );
    }

    #[test]
    fn parse_item_completed_command_execution_nonzero_exit() {
        let v: Value = serde_json::json!({
            "type": "item.completed",
            "item": {
                "id": "item_7",
                "type": "command_execution",
                "command": "<command>",
                "exit_code": 2,
                "status": "completed"
            }
        });
        assert_eq!(
            parse_event(&v),
            CodexEvent::CommandExecution {
                call_id: "item_7".into(),
                command: "<command>".into(),
                exit_code: Some(2),
            }
        );
    }

    /// The `mcp_tool_call` item shape per the codex 0.153.1 protocol
    /// definition (`McpToolCallItem`: `id` / `server` / `tool` /
    /// `arguments` / `status` / optional `error`) — pinned from the
    /// protocol source, not a capture; the real-CLI capture is pending
    /// (issue #816).
    const MCP_TOOL_CALL_LINES: &[&str] = &[
        r#"{"type":"item.completed","item":{"id":"item_1","type":"mcp_tool_call","server":"toptopduck-gateway","tool":"convert","arguments":{"input":"a.csv"},"status":"completed"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_2","type":"mcp_tool_call","server":"toptopduck-gateway","tool":"convert","arguments":{"input":"b.csv"},"status":"failed","error":{"message":"converter crashed"}}}"#,
    ];

    #[test]
    fn parse_item_completed_mcp_tool_call_success() {
        assert_eq!(
            fixture_event(MCP_TOOL_CALL_LINES[0]),
            CodexEvent::McpToolCall {
                call_id: "item_1".into(),
                name: "convert".into(),
                arguments: r#"{"input":"a.csv"}"#.into(),
                failed: false,
                error_message: None,
            }
        );
    }

    #[test]
    fn parse_item_completed_mcp_tool_call_failed_carries_error() {
        assert_eq!(
            fixture_event(MCP_TOOL_CALL_LINES[1]),
            CodexEvent::McpToolCall {
                call_id: "item_2".into(),
                name: "convert".into(),
                arguments: r#"{"input":"b.csv"}"#.into(),
                failed: true,
                error_message: Some("converter crashed".into()),
            }
        );
    }

    /// A missing `tool` is degenerate (no identity to anchor the row): the
    /// item stays Other rather than landing an anonymous trace row.
    #[test]
    fn parse_item_completed_mcp_tool_call_without_tool_stays_other() {
        let v: Value = serde_json::json!({
            "type": "item.completed",
            "item": {"id": "item_1", "type": "mcp_tool_call", "status": "completed"}
        });
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    /// An empty `tool` is the same degeneration as a missing one: it stays
    /// Other rather than landing a nameless ghost row.
    #[test]
    fn parse_item_completed_mcp_tool_call_with_empty_tool_stays_other() {
        let v: Value = serde_json::json!({
            "type": "item.completed",
            "item": {"id": "item_1", "type": "mcp_tool_call", "tool": "", "status": "completed"}
        });
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    /// An absent `status` stays success — the exit-code-absent posture
    /// (issue #804): a missing outcome signal is unknown, not failed.
    #[test]
    fn parse_item_completed_mcp_tool_call_without_status_stays_success() {
        let v: Value = serde_json::json!({
            "type": "item.completed",
            "item": {"id": "item_1", "type": "mcp_tool_call", "tool": "convert"}
        });
        assert_eq!(
            parse_event(&v),
            CodexEvent::McpToolCall {
                call_id: "item_1".into(),
                name: "convert".into(),
                arguments: String::new(),
                failed: false,
                error_message: None,
            }
        );
    }

    /// `arguments: null` carries no digest — the null filter at the parse
    /// boundary keeps the row's summary from rendering a bare `null`.
    #[test]
    fn parse_item_completed_mcp_tool_call_null_arguments_stay_empty() {
        let v: Value = serde_json::json!({
            "type": "item.completed",
            "item": {
                "id": "item_1",
                "type": "mcp_tool_call",
                "tool": "convert",
                "arguments": null,
                "status": "completed"
            }
        });
        assert_eq!(
            parse_event(&v),
            CodexEvent::McpToolCall {
                call_id: "item_1".into(),
                name: "convert".into(),
                arguments: String::new(),
                failed: false,
                error_message: None,
            }
        );
    }

    /// The row's badge/summary replay the gateway's dispatch
    /// classification where the stream layer can (issue #816): a builtin
    /// name keeps its spec badge, a namespaced external name keeps
    /// Network, anything else (a registered CLI tool's name — the
    /// registration table is not reachable from the stream layer) badges
    /// Execute. An empty argument digest degrades to the tool name.
    #[test]
    fn mcp_tool_call_badge_and_summary_replay_gateway_classification() {
        let (kind, summary, detail) = mcp_tool_call_display("explore", r#"{"sql":"SELECT 1"}"#);
        assert_eq!(kind, OperationKind::Read);
        assert_eq!(summary, r#"{"sql":"SELECT 1"}"#);
        assert_eq!(detail, None, "an uncut argument digest carries no detail");

        let (kind, _, _) = mcp_tool_call_display("mcp__duckdb__query_snapshot", "{}");
        assert_eq!(kind, OperationKind::Network);

        let (kind, summary, _) = mcp_tool_call_display("convert", "{}");
        assert_eq!(kind, OperationKind::Execute);
        assert_eq!(summary, "convert", "an empty digest degrades to the name");

        let long_args = format!(r#"{{"sql":"{}"}}"#, "x".repeat(600));
        let (_, summary, detail) = mcp_tool_call_display("explore", &long_args);
        assert_eq!(summary.chars().count(), 512);
        assert_eq!(detail.as_deref(), Some(long_args.as_str()));

        let (_, summary, detail) = mcp_tool_call_display("convert", "");
        assert_eq!(summary, "convert");
        assert_eq!(detail, None);
    }

    /// The measured wire carries `id`; a `call_id` spelling is tolerated
    /// as the fallback, never the winner when both are present.
    #[test]
    fn parse_item_completed_command_execution_call_id_spelling() {
        for (item, want) in [
            (
                serde_json::json!({"id": "item_a", "call_id": "call_b", "type": "command_execution", "command": "ls"}),
                "item_a",
            ),
            (
                serde_json::json!({"call_id": "call_b", "type": "command_execution", "command": "ls"}),
                "call_b",
            ),
        ] {
            let v: Value = serde_json::json!({"type": "item.completed", "item": item});
            assert_eq!(
                parse_event(&v),
                CodexEvent::CommandExecution {
                    call_id: want.into(),
                    command: "ls".into(),
                    exit_code: None,
                }
            );
        }
    }

    /// The streaming variant never folds a row: its aggregated_output is
    /// empty and its exit_code is null — folding it would double every
    /// trace row. An EXECUTION started item does open the no-progress
    /// freeze window (ADR-0115); a GENERATION started item stays ignored.
    #[test]
    fn parse_item_started_command_execution_opens_the_freeze_window() {
        assert_eq!(
            fixture_event(MEASURED_TURN_NDJSON[3]),
            CodexEvent::ExecutionStarted
        );
        // A generation item's started envelope stays Other (never folded).
        let v: Value = serde_json::json!({
            "type": "item.started",
            "item": {"id": "item_9", "type": "agent_message", "text": ""}
        });
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    #[test]
    fn parse_thread_started_captures_the_resume_handle() {
        // ADR-0128: the thread id is the `exec resume` handle -- the first
        // line of the measured capture now parses into the capture variant.
        assert_eq!(
            fixture_event(MEASURED_TURN_NDJSON[0]),
            CodexEvent::ThreadStarted {
                thread_id: "<uuid>".into()
            }
        );
    }

    /// A completed reasoning item folds its text (issue #807): the
    /// per-round thinking fold's wire source.
    #[test]
    fn parse_reasoning_item() {
        assert_eq!(
            fixture_event(MEASURED_TURN_NDJSON[2]),
            CodexEvent::Reasoning {
                text: "thinking...".into()
            }
        );
    }

    /// An empty reasoning text is defensive Other -- the fold would
    /// otherwise open a ghost round and fire a phantom Thinking pointer
    /// (the AgentMessage guard's same case).
    #[test]
    fn parse_reasoning_empty_text_is_other() {
        let v: Value = serde_json::json!({
            "type": "item.completed",
            "item": {"id": "item_0", "type": "reasoning", "text": ""}
        });
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    /// A reasoning item carrying no text field (or a non-string one)
    /// contributes nothing.
    #[test]
    fn parse_reasoning_missing_or_non_string_text_is_other() {
        for item in [
            serde_json::json!({"id": "item_0", "type": "reasoning"}),
            serde_json::json!({"id": "item_0", "type": "reasoning", "text": 42}),
        ] {
            let v: Value = serde_json::json!({"type": "item.completed", "item": item});
            assert_eq!(parse_event(&v), CodexEvent::Other, "shape parsed: {v}");
        }
    }

    /// The `item.started` streaming variant of a reasoning item stays Other
    /// -- the completed envelope is the only folded half, so a wire that
    /// streams both never double-counts the block (the `command_execution`
    /// precedent, issue #807's measured-but-unconfirmed case).
    #[test]
    fn parse_item_started_reasoning_is_other() {
        let v: Value = serde_json::json!({
            "type": "item.started",
            "item": {"id": "item_0", "type": "reasoning", "text": "thinking..."}
        });
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    #[test]
    fn parse_item_completed_unknown_item_type_is_other() {
        let v: Value = serde_json::json!({
            "type": "item.completed",
            "item": {"id": "item_8", "type": "file_change", "path": "x.txt"}
        });
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    /// An `item.completed` envelope with no item object at all.
    #[test]
    fn parse_item_completed_missing_item_is_other() {
        let v: Value = serde_json::json!({"type": "item.completed"});
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    /// A command_execution item without a command string contributes
    /// nothing (no row to pair).
    #[test]
    fn parse_command_execution_without_command_is_other() {
        let v: Value = serde_json::json!({
            "type": "item.completed",
            "item": {"id": "item_9", "type": "command_execution", "exit_code": 0}
        });
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    /// The pre-measurement guessed shapes (underscore types, the nested
    /// `{"type":"turn",...}` / `{"type":"item",...}` envelopes) have no
    /// source on the wire — they stay unaccepted, no dual-format
    /// compatibility (issue #804).
    #[test]
    fn guessed_pre_measurement_shapes_stay_other() {
        for v in [
            serde_json::json!({"type": "turn_completed"}),
            serde_json::json!({"type": "turn", "status": "completed"}),
            serde_json::json!({"type": "item", "subtype": "agent_message", "status": "completed"}),
        ] {
            assert_eq!(
                parse_event(&v),
                CodexEvent::Other,
                "guessed shape parsed: {v}"
            );
        }
    }

    #[test]
    fn parse_unknown_event_is_other() {
        let v: Value = serde_json::json!({"type": "session_meta", "id": "abc"});
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    #[test]
    fn parse_missing_type_is_other() {
        let v: Value = serde_json::json!({"foo": "bar"});
        assert_eq!(parse_event(&v), CodexEvent::Other);
    }

    // --- build_config_overrides ---------------------------------------------

    #[test]
    fn config_overrides_for_stdio_server() {
        let server = McpServer::stdio_bridge(
            "toptopduck-gateway",
            "/abs/path/to/bridge",
            vec![],
            BTreeMap::from([
                ("TOPTOPDUCK_GATEWAY_PORT".to_string(), "12345".to_string()),
                ("TOPTOPDUCK_GATEWAY_TOKEN".to_string(), "abc".to_string()),
            ]),
        );
        let flags = build_config_overrides(&[server]);
        assert!(flags.contains(&"-c".to_string()));
        // Scalar values are TOML-encoded strings so `-c` overrides keep the
        // string type codex expects, whatever the value looks like.
        assert!(flags
            .iter()
            .any(|f| f == "mcp_servers.toptopduck-gateway.command=\"/abs/path/to/bridge\""));
        assert!(flags
            .iter()
            .any(|f| f == "mcp_servers.toptopduck-gateway.env.TOPTOPDUCK_GATEWAY_PORT=\"12345\""));
        assert!(flags
            .iter()
            .any(|f| f == "mcp_servers.toptopduck-gateway.env.TOPTOPDUCK_GATEWAY_TOKEN=\"abc\""));
        // Issue #800: the server-level tool-approval posture rides with the
        // descriptor so codex exec's approval gate cannot auto-reject the
        // gateway tools before the call reaches the gateway.
        assert!(
            flags
                .iter()
                .any(|f| f
                    == "mcp_servers.toptopduck-gateway.default_tools_approval_mode=\"approve\"")
        );
        // No args override when args is empty.
        assert!(!flags.iter().any(|f| f.contains(".args=")));
    }

    #[test]
    fn config_overrides_includes_args_array() {
        let server = McpServer::stdio_bridge(
            "srv",
            "/bin/srv",
            vec!["--flag".to_string(), "value".to_string()],
            BTreeMap::new(),
        );
        let flags = build_config_overrides(&[server]);
        let args_flag = flags
            .iter()
            .find(|f| f.starts_with("mcp_servers.srv.args="));
        assert!(args_flag.is_some());
        assert!(args_flag.unwrap().contains("\"--flag\""));
        assert!(args_flag.unwrap().contains("\"value\""));
        // Issue #800 (review follow-up): the approve override is gated on
        // the gateway server identity — a non-gateway Stdio entry never
        // inherits the exemption.
        assert!(!flags
            .iter()
            .any(|f| f.contains("default_tools_approval_mode")));
    }

    /// Parse the RHS of a `-c key=value` override with TOML value semantics,
    /// mirroring how codex consumes the override.
    fn override_value(flag: &str) -> toml::Value {
        flag.split_once('=')
            .and_then(|(_, v)| v.parse::<toml::Value>().ok())
            .unwrap_or_else(|| panic!("override value parses as TOML: {flag}"))
    }

    /// Regression pin for the codex config rejection: a bare numeric port
    /// parses as a TOML integer and codex rejects the whole config
    /// ("invalid type: integer, expected a string"). The override must carry
    /// a quoted string that still parses as a string.
    #[test]
    fn config_overrides_numeric_env_value_is_toml_string() {
        let server = McpServer::stdio_bridge(
            "gw",
            "/bin/gw",
            vec![],
            BTreeMap::from([("PORT".to_string(), "52787".to_string())]),
        );
        let flags = build_config_overrides(&[server]);
        assert!(flags
            .iter()
            .any(|f| f == "mcp_servers.gw.env.PORT=\"52787\""));
        let flag = flags
            .iter()
            .find(|f| f.starts_with("mcp_servers.gw.env.PORT="))
            .unwrap();
        let value = override_value(flag);
        assert_eq!(value.as_str(), Some("52787"));
        assert_eq!(value.as_integer(), None);
    }

    /// Windows paths and embedded quotes stay round-trip clean through the
    /// TOML encoding codex applies to `-c` values.
    #[test]
    fn config_overrides_escape_windows_paths_and_embedded_quotes() {
        let command = "C:\\dev\\toptopduck-bridge.exe";
        let token = "a\"b\\c";
        let server = McpServer::stdio_bridge(
            "gw",
            command,
            vec![],
            BTreeMap::from([("TOKEN".to_string(), token.to_string())]),
        );
        let flags = build_config_overrides(&[server]);
        let flag = flags
            .iter()
            .find(|f| f.starts_with("mcp_servers.gw.command="))
            .unwrap();
        assert_eq!(override_value(flag).as_str(), Some(command));
        let flag = flags
            .iter()
            .find(|f| f.starts_with("mcp_servers.gw.env.TOKEN="))
            .unwrap();
        assert_eq!(override_value(flag).as_str(), Some(token));
    }

    #[test]
    fn config_overrides_args_values_escape_embedded_quotes() {
        let server = McpServer::stdio_bridge(
            "srv",
            "/bin/srv",
            vec!["say \"hi\"".to_string(), "C:\\path".to_string()],
            BTreeMap::new(),
        );
        let flags = build_config_overrides(&[server]);
        let flag = flags
            .iter()
            .find(|f| f.starts_with("mcp_servers.srv.args="))
            .unwrap();
        assert_eq!(
            override_value(flag),
            toml::Value::Array(vec![
                toml::Value::String("say \"hi\"".into()),
                toml::Value::String("C:\\path".into()),
            ])
        );
    }

    #[test]
    fn config_overrides_empty_for_no_servers() {
        assert!(build_config_overrides(&[]).is_empty());
    }

    // --- pump fold: rounds (issue #613) --------------------------------------

    /// A full trajectory settles into per-round slots: each batch round
    /// carries its prose and its calls; the trailing call-less prose rides
    /// the terminal text, not a round of its own.
    #[test]
    fn rounds_carry_prose_and_calls() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        // Round 1: prose + one command (its result implicit -- success
        // defaults to true).
        pump.fold(
            CodexEvent::AgentMessage {
                text: "let me query".into(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "explore SELECT 1".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        // Trailing round: prose only -- the terminal answer.
        pump.fold(
            CodexEvent::AgentMessage {
                text: "the answer is 42".into(),
            },
            &mut |p| phases.push(p),
        );
        assert_eq!(pump.tracker.terminal_text(), "the answer is 42");
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text("the answer is 42".into()));
        assert_eq!(rounds.len(), 1, "the trailing prose-only round drops");
        assert_eq!(rounds[0].text.as_deref(), Some("let me query"));
        assert_eq!(rounds[0].calls.len(), 1);
        assert_eq!(rounds[0].calls[0].name, COMMAND_TOOL_NAME);
        assert_eq!(rounds[0].calls[0].summary, "explore SELECT 1");
        assert!(rounds[0].thinking.is_none(), "no thinking data source");
    }

    /// A native command uses the shared trace-summary discipline (ADR-0078,
    /// issue #1636): the head cuts at the 512-char summary budget (not the
    /// 240-char excerpt cap) and a cut command carries its full text as
    /// summary_detail on both the live phase and the settled row, so the
    /// expand block can show the whole command.
    #[test]
    fn long_command_carries_full_summary_detail() {
        let command = "x".repeat(600);
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: command.clone(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        let rounds = settle(pump, &mut phases, &Termination::Text(String::new()));
        let call = &rounds[0].calls[0];
        assert_eq!(call.summary.chars().count(), 512);
        assert!(
            call.summary.ends_with('…'),
            "the cut head carries the marker"
        );
        assert_eq!(call.summary_detail.as_deref(), Some(command.as_str()));
        assert!(matches!(
            &phases[0],
            TurnPhase::ToolCallStarted { summary_detail: Some(detail), .. }
                if detail == &command
        ));
    }

    /// A command that clears the 240-char excerpt cap but fits the 512-char
    /// summary budget stays whole on the row head with no duplicate detail.
    #[test]
    fn command_between_excerpt_and_summary_budgets_stays_whole() {
        let command = "c".repeat(300);
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: command.clone(),
                exit_code: Some(0),
            },
            &mut |p| phases.push(p),
        );
        let rounds = settle(pump, &mut phases, &Termination::Text(String::new()));
        let call = &rounds[0].calls[0];
        assert_eq!(call.summary, command);
        assert_eq!(call.summary_detail, None);
    }

    /// A native MCP call with arguments past the summary budget carries the
    /// cut digest's full text on both the live phase and the settled row --
    /// the fold-level wiring behind `mcp_tool_call_display`'s summary pair.
    #[test]
    fn long_mcp_arguments_carry_full_summary_detail() {
        let arguments = format!(r#"{{"sql":"{}"}}"#, "x".repeat(600));
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::McpToolCall {
                call_id: "call_1".into(),
                name: "mcp__duckdb__query_snapshot".into(),
                arguments: arguments.clone(),
                failed: false,
                error_message: None,
            },
            &mut |p| phases.push(p),
        );
        let rounds = settle(pump, &mut phases, &Termination::Text(String::new()));
        let call = &rounds[0].calls[0];
        assert_eq!(call.summary.chars().count(), 512);
        assert_eq!(call.summary_detail.as_deref(), Some(arguments.as_str()));
        assert!(matches!(
            &phases[0],
            TurnPhase::ToolCallStarted { summary, summary_detail: Some(detail), .. }
                if summary.chars().count() == 512 && detail == &arguments
        ));
    }

    /// Same-round agent_message fragments merge into one round prose at
    /// settle; each fragment streams live as its own TextDelta (ADR-0126).
    #[test]
    fn same_round_fragments_merge_into_one_prose() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::AgentMessage {
                text: "checking ".into(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::AgentMessage {
                text: "the table".into(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "ls".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text(String::new()));
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].text.as_deref(), Some("checking the table"));
        let deltas: Vec<&str> = phases
            .iter()
            .filter_map(|p| match p {
                TurnPhase::TextDelta { delta } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            deltas,
            vec!["checking ", "the table"],
            "one delta per fragment"
        );
    }

    /// A batch round that offered no prose carries no text and fires no
    /// TextDelta.
    #[test]
    fn call_without_prose_keeps_round_text_empty() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "ls".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text(String::new()));
        assert_eq!(rounds.len(), 1);
        assert!(rounds[0].text.is_none());
        assert!(!phases
            .iter()
            .any(|p| matches!(p, TurnPhase::TextDelta { .. })));
    }

    /// Issue #1242: a gateway-routed mcp call (a BARE tool name -- the
    /// built-in / CLI / meta faces the bridge advertises; codex surfaces
    /// native MCP servers namespaced) folds into the rounds but emits
    /// NOTHING live -- the gateway serve's direct emission is the row's
    /// only live source. A namespaced native call keeps its live pair.
    #[test]
    fn gateway_routed_mcp_call_is_silent_live_native_keeps_its_pair() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::McpToolCall {
                call_id: "c1".into(),
                name: "explore".into(),
                arguments: r#"{"sql":"SELECT 1"}"#.into(),
                failed: false,
                error_message: None,
            },
            &mut |p| phases.push(p),
        );
        assert!(
            phases.is_empty(),
            "the gateway echo emits no live phase: {phases:?}"
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text("done".into()));
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].calls.len(), 1);
        assert_eq!(rounds[0].calls[0].name, "explore");

        // The namespaced counterpart (a native MCP server codex reaches
        // itself): no gateway in the path, live pair intact.
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::McpToolCall {
                call_id: "c2".into(),
                name: "mcp__duckdb__query_snapshot".into(),
                arguments: "{}".into(),
                failed: false,
                error_message: None,
            },
            &mut |p| phases.push(p),
        );
        assert_eq!(phases.len(), 2, "the native call keeps its live pair");
        assert!(matches!(
            &phases[0],
            TurnPhase::ToolCallStarted { name, .. } if name == "mcp__duckdb__query_snapshot"
        ));
        assert!(matches!(&phases[1], TurnPhase::ToolCallCompleted(_)));
    }

    /// The live channel's order for one round (ADR-0126): the TextDelta
    /// fires on arrival, then the batch's ToolCallStarted / Completed pair.
    /// The trailing prose opens round 2 -- the round pointer fires -- and
    /// streams its own delta (the terminal round's first live text).
    #[test]
    fn live_order_delta_then_call_then_round_pointer() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::AgentMessage {
                text: "let me query".into(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "explore SELECT 1".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        assert_eq!(phases.len(), 3);
        match &phases[0] {
            TurnPhase::TextDelta { delta } => assert_eq!(delta, "let me query"),
            other => panic!("expected TextDelta, got {other:?}"),
        }
        assert!(matches!(
            &phases[1],
            TurnPhase::ToolCallStarted { name, summary, .. }
                if name == COMMAND_TOOL_NAME && summary == "explore SELECT 1"
        ));
        assert!(matches!(phases[2], TurnPhase::ToolCallCompleted(_)));
        pump.fold(
            CodexEvent::AgentMessage {
                text: "the answer".into(),
            },
            &mut |p| phases.push(p),
        );
        assert_eq!(phases.len(), 5);
        match &phases[3] {
            TurnPhase::Thinking { attempt } => assert_eq!(*attempt, 2),
            other => panic!("expected the round-2 Thinking wait, got {other:?}"),
        }
        match &phases[4] {
            TurnPhase::TextDelta { delta } => assert_eq!(delta, "the answer"),
            other => panic!("expected the trailing delta, got {other:?}"),
        }
    }

    /// The mcp arm's order (issue #816), the command arm's `live_order` pin
    /// mirrored: the round's prose delta fires BEFORE the batch's
    /// ToolCallStarted, and consecutive native calls share one batch round
    /// under a single thinking freeze. The names are namespaced native MCP
    /// calls -- a bare (bridge-face) name is a gateway echo and stays
    /// live-silent (issue #1242), pinned by its own test.
    #[test]
    fn mcp_tool_call_fold_delta_precedes_phase_pair() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::AgentMessage {
                text: "let me convert".into(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::McpToolCall {
                call_id: "item_1".into(),
                name: "mcp__duckdb__query_snapshot".into(),
                arguments: r#"{"input":"a.csv"}"#.into(),
                failed: false,
                error_message: None,
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::McpToolCall {
                call_id: "item_2".into(),
                name: "mcp__duckdb__query_snapshot".into(),
                arguments: String::new(),
                failed: false,
                error_message: None,
            },
            &mut |p| phases.push(p),
        );
        let round_text = phases
            .iter()
            .position(|p| matches!(p, TurnPhase::TextDelta { .. }))
            .expect("the round's prose delta fired");
        let first_started = phases
            .iter()
            .position(|p| {
                matches!(
                    p,
                    TurnPhase::ToolCallStarted { name, .. }
                        if name == "mcp__duckdb__query_snapshot"
                )
            })
            .expect("the batch's first ToolCallStarted");
        assert!(round_text < first_started, "the delta precedes the batch");
        assert_eq!(
            phases
                .iter()
                .filter(|p| matches!(p, TurnPhase::TextDelta { .. }))
                .count(),
            1,
            "one prose delta for the batch"
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text(String::new()));
        assert_eq!(rounds.len(), 1, "one batch round");
        assert_eq!(
            rounds[0].calls.len(),
            2,
            "both gateway calls share the round"
        );
    }

    /// The wire's error message truncates under the trace-excerpt
    /// discipline (issue #816): the failure anchor honors the bounded-
    /// anchor caller contract like every other producer of a wire-
    /// controlled excerpt.
    #[test]
    fn failed_mcp_tool_call_anchor_truncates_at_trace_excerpt_max() {
        let mut pump = JsonPump::new(24, None, None);
        pump.fold(
            CodexEvent::McpToolCall {
                call_id: "item_1".into(),
                name: "convert".into(),
                arguments: String::new(),
                failed: true,
                error_message: Some("x".repeat(TRACE_EXCERPT_MAX + 100)),
            },
            &mut |_| {},
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text(String::new()));
        let excerpt = &rounds[0].calls[0].result_excerpt;
        assert_eq!(excerpt.chars().count(), TRACE_EXCERPT_MAX);
        assert!(
            excerpt.ends_with('…'),
            "the cut renders the ellipsis marker"
        );
        // The same message rides the failure detail whole (issue #1610): this
        // text is under the detail budget, so the wire's error text lands
        // verbatim beside its bounded head.
        let message = "x".repeat(TRACE_EXCERPT_MAX + 100);
        assert_eq!(
            rounds[0].calls[0].failure_detail.as_deref(),
            Some(message.as_str()),
            "a sub-budget message rides the detail verbatim"
        );
    }

    /// An over-budget wire error message caps at the detail budget (issue
    /// #1610): the excerpt stays its bounded head while the detail keeps the
    /// model-visible text up to the 4KB scale.
    #[test]
    fn failed_mcp_tool_call_detail_caps_at_the_failure_detail_budget() {
        let mut pump = JsonPump::new(24, None, None);
        pump.fold(
            CodexEvent::McpToolCall {
                call_id: "item_1".into(),
                name: "convert".into(),
                arguments: String::new(),
                failed: true,
                error_message: Some("y".repeat(TRACE_FAILURE_DETAIL_MAX + 100)),
            },
            &mut |_| {},
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text(String::new()));
        let detail = rounds[0].calls[0]
            .failure_detail
            .as_deref()
            .expect("an over-budget message still lands a detail");
        assert_eq!(detail.chars().count(), TRACE_FAILURE_DETAIL_MAX);
        assert!(detail.ends_with('…'), "the cut renders the marker");
    }

    /// Prose stays in the round it was emitted in: cross-round fragments do
    /// not blend, and each round's settle carries its own accumulated
    /// deltas.
    #[test]
    fn cross_round_prose_stays_in_its_round() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        for (text, call) in [("checking", "call_1"), ("verifying", "call_2")] {
            pump.fold(CodexEvent::AgentMessage { text: text.into() }, &mut |p| {
                phases.push(p)
            });
            pump.fold(
                CodexEvent::CommandExecution {
                    call_id: call.into(),
                    command: "ls".into(),
                    exit_code: None,
                },
                &mut |p| phases.push(p),
            );
        }
        pump.fold(
            CodexEvent::AgentMessage {
                text: "done".into(),
            },
            &mut |p| phases.push(p),
        );
        assert_eq!(pump.tracker.terminal_text(), "done");
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text("done".into()));
        assert_eq!(rounds.len(), 2);
        assert_eq!(rounds[0].text.as_deref(), Some("checking"));
        assert_eq!(rounds[1].text.as_deref(), Some("verifying"));
    }

    /// A call-less turn answers with all its prose (the single trailing
    /// stretch) and settles to an empty round list -- a zero-call turn
    /// records no round.
    #[test]
    fn call_less_turn_answers_with_all_prose() {
        let mut pump = JsonPump::new(24, None, None);
        pump.fold(
            CodexEvent::AgentMessage {
                text: "part one ".into(),
            },
            &mut |_| {},
        );
        pump.fold(
            CodexEvent::AgentMessage {
                text: "part two".into(),
            },
            &mut |_| {},
        );
        let end = pump.fold(CodexEvent::TurnCompleted { usage: None }, &mut |_| {});
        assert_eq!(end, Some(Termination::Text("part one part two".into())));
        assert!(pump
            .tracker
            .settle_rounds(&Termination::Text("part one part two".into()))
            .is_empty());
    }

    /// turn.completed with no prose yields the empty text -- the honest
    /// degrade shape the answer path already returns.
    #[test]
    fn turn_completed_without_prose_yields_empty_text() {
        let mut pump = JsonPump::new(24, None, None);
        let end = pump.fold(CodexEvent::TurnCompleted { usage: None }, &mut |_| {});
        assert_eq!(end, Some(Termination::Text(String::new())));
    }

    /// stdout closing after a batch answers with the trailing stretch ONLY
    /// -- the mid-batch prose stays in its round slot (the dual-track
    /// semantics, the claude path's EOF precedent).
    #[test]
    fn eof_after_batch_answers_with_trailing_stretch_only() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::AgentMessage {
                text: "checking".into(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "ls".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::AgentMessage {
                text: "final answer".into(),
            },
            &mut |p| phases.push(p),
        );
        assert_eq!(pump.tracker.terminal_text(), "final answer");
        assert_eq!(
            pump.tracker.text_or_runtime("eof"),
            Termination::Text("final answer".into())
        );
        // Settling under the promoted Text drops the tail (its prose rode
        // the terminal text) -- the EOF fallback and the round settle stay
        // consistent (issue #628).
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text("final answer".into()));
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].text.as_deref(), Some("checking"));
        assert!(phases
            .iter()
            .any(|p| matches!(p, TurnPhase::TextDelta { delta } if delta == "checking")));
    }

    /// An empty agent_message (an item whose `text` is an empty string)
    /// opens no round and fires no phantom round pointer -- the pre-#613
    /// no-op shape (the claude path guards the same case before
    /// push_prose).
    #[test]
    fn empty_agent_message_opens_no_round() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::AgentMessage {
                text: String::new(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "ls".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::AgentMessage {
                text: String::new(),
            },
            &mut |p| phases.push(p),
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text(String::new()));
        assert_eq!(rounds.len(), 1, "the empty prose opens no extra round");
        assert!(rounds[0].text.is_none());
        assert!(
            !phases
                .iter()
                .any(|p| matches!(p, TurnPhase::Thinking { .. })),
            "no phantom round pointer"
        );
    }

    /// stdout closing right after a batch (no trailing stretch) falls back
    /// to the full accumulation -- the shared terminal-text semantics for
    /// models that put their answer alongside the final batch. The prose
    /// still sits in its round slot.
    #[test]
    fn eof_after_batch_without_trailing_falls_back_to_full_text() {
        let mut pump = JsonPump::new(24, None, None);
        pump.fold(
            CodexEvent::AgentMessage {
                text: "checking".into(),
            },
            &mut |_| {},
        );
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "ls".into(),
                exit_code: None,
            },
            &mut |_| {},
        );
        assert_eq!(pump.tracker.terminal_text(), "checking");
        assert_eq!(
            pump.tracker.text_or_runtime("eof"),
            Termination::Text("checking".into())
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text("checking".into()));
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].text.as_deref(), Some("checking"));
    }

    /// Consecutive commands with no prose between them form ONE batch: both
    /// calls land on the same round, one prose delta fires, and no new
    /// round pointer appears mid-batch.
    #[test]
    fn consecutive_commands_share_one_round() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::AgentMessage {
                text: "let me query".into(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "explore SELECT 1".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_2".into(),
                command: "explore SELECT 2".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text(String::new()));
        assert_eq!(rounds.len(), 1, "one batch round");
        assert_eq!(rounds[0].calls.len(), 2, "both calls share the round");
        assert_eq!(rounds[0].text.as_deref(), Some("let me query"));
        assert_eq!(
            phases
                .iter()
                .filter(|p| matches!(p, TurnPhase::TextDelta { .. }))
                .count(),
            1,
            "one prose delta for the batch"
        );
        assert!(
            !phases
                .iter()
                .any(|p| matches!(p, TurnPhase::Thinking { attempt: 2 })),
            "no round pointer mid-batch"
        );
    }

    // --- pump fold: reasoning thinking fold (issue #807) ---------------------

    /// A reasoning item folds into the round's thinking via the existing
    /// freeze mechanism: the buffer holds it until the batch's first call
    /// freezes it as ThinkingCompleted (the round's prose already streamed
    /// as its TextDeltas on arrival), then the batch's call events.
    /// Reasoning, prose, and the call batch share ONE round (issue #807's
    /// attribution ruling).
    #[test]
    fn reasoning_folds_into_round_thinking_pinned_zero() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::Reasoning {
                text: "planning the query".into(),
            },
            &mut |p| phases.push(p),
        );
        assert!(
            phases.is_empty(),
            "the reasoning buffers -- no phase fires until the batch seal or turn end"
        );
        pump.fold(
            CodexEvent::AgentMessage {
                text: "let me query".into(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "explore SELECT 1".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        let rounds = settle(pump, &mut phases, &Termination::Text(String::new()));
        assert_eq!(
            rounds.len(),
            1,
            "reasoning, prose, and the call share one round"
        );
        let thinking = rounds[0].thinking.as_ref().expect("frozen thinking");
        assert_eq!(thinking.text, "planning the query");
        assert_eq!(thinking.duration_ms, 0, "no fabricated window");
        assert_eq!(rounds[0].text.as_deref(), Some("let me query"));
        assert_eq!(rounds[0].calls.len(), 1);
        // The live order (ADR-0126): the TextDelta fires on arrival, then
        // the batch seal's ThinkingCompleted, then the batch's
        // ToolCallStarted.
        assert!(matches!(
            &phases[0],
            TurnPhase::TextDelta { delta } if delta == "let me query"
        ));
        assert!(matches!(
            &phases[1],
            TurnPhase::ThinkingCompleted { duration_ms, text }
                if *duration_ms == 0 && text == "planning the query"
        ));
        assert!(matches!(&phases[2], TurnPhase::ToolCallStarted { .. }));
    }

    /// Reasoning landing AFTER the last call batch stays visible: the
    /// trailing round's thinking survives the turn-end freeze whether or
    /// not closing prose follows, and the freeze fires its live
    /// ThinkingCompleted (issue #807 acceptance criteria 2).
    #[test]
    fn reasoning_after_last_batch_survives_turn_end_freeze() {
        // Shape A: reasoning -> closing prose. The prose rides the terminal
        // text; the thinking stays on the round.
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "ls".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::Reasoning {
                text: "wrapping up".into(),
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::AgentMessage {
                text: "the answer".into(),
            },
            &mut |p| phases.push(p),
        );
        let rounds = settle(pump, &mut phases, &Termination::Text("the answer".into()));
        assert_eq!(rounds.len(), 2);
        let thinking = rounds[1].thinking.as_ref().expect("trailing thinking");
        assert_eq!(thinking.text, "wrapping up");
        assert_eq!(thinking.duration_ms, 0);
        assert_eq!(
            rounds[1].text, None,
            "the closing prose rides the terminal text"
        );
        assert!(
            phases.iter().any(|p| matches!(p,
                TurnPhase::ThinkingCompleted { duration_ms: 0, text } if text == "wrapping up")),
            "the turn-end freeze fires its ThinkingCompleted"
        );

        // Shape B: reasoning-only trailing round -- no prose follows.
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "ls".into(),
                exit_code: None,
            },
            &mut |p| phases.push(p),
        );
        pump.fold(
            CodexEvent::Reasoning {
                text: "done thinking".into(),
            },
            &mut |p| phases.push(p),
        );
        let rounds = settle(pump, &mut phases, &Termination::Text(String::new()));
        assert_eq!(
            rounds.len(),
            2,
            "the reasoning-only trailing round is not popped"
        );
        let thinking = rounds[1].thinking.as_ref().expect("trailing thinking");
        assert_eq!(thinking.text, "done thinking");
        assert_eq!(rounds[1].text, None);
    }

    /// A wire that streams BOTH the item.started and item.completed
    /// reasoning envelopes folds the text once: the started variant parses
    /// to Other at the boundary (issue #807 acceptance criteria 6).
    #[test]
    fn reasoning_started_variant_never_doubles() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        pump.fold(
            fixture_event(
                r#"{"type":"item.started","item":{"id":"item_0","type":"reasoning","text":"thinking..."}}"#,
            ),
            &mut |p| phases.push(p),
        );
        pump.fold(fixture_event(MEASURED_TURN_NDJSON[2]), &mut |p| {
            phases.push(p)
        });
        let rounds = settle(pump, &mut phases, &Termination::Text(String::new()));
        let thinking = rounds[0].thinking.as_ref().expect("frozen thinking");
        assert_eq!(
            thinking.text, "thinking...",
            "the started variant contributes nothing"
        );
    }

    /// Two reasoning items landing in the same call-less stretch share
    /// the round and concatenate verbatim, separator-less -- the
    /// whole-block join convention the agent_message path and the
    /// loop runtime fold also use. The wire's two-item-per-round shape is
    /// unmeasured (the capture carries one), so this pins today's
    /// behavior, not an observed shape.
    #[test]
    fn two_reasoning_items_in_one_round_concatenate_verbatim() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        for text in ["block one", "block two"] {
            pump.fold(CodexEvent::Reasoning { text: text.into() }, &mut |p| {
                phases.push(p)
            });
        }
        let rounds = settle(pump, &mut phases, &Termination::Text(String::new()));
        assert_eq!(rounds.len(), 1, "no call separates the two items");
        let thinking = rounds[0].thinking.as_ref().expect("frozen thinking");
        assert_eq!(thinking.text, "block oneblock two");
        assert_eq!(thinking.duration_ms, 0);
    }

    // --- pump fold: exit_code mapping (issue #804) ---------------------------

    /// A non-zero exit code lands a failed trace row whose failure anchor
    /// keeps the code (the cross-turn retrospection surface renders it).
    #[test]
    fn nonzero_exit_lands_failed_trace_row() {
        let mut pump = JsonPump::new(24, None, None);
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "item_7".into(),
                command: "false".into(),
                exit_code: Some(1),
            },
            &mut |_| {},
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text(String::new()));
        let call = &rounds[0].calls[0];
        assert!(!call.success);
        assert_eq!(call.result_excerpt, "command exited with code 1");
    }

    /// An absent / null exit code is an unknown outcome -- it stays a
    /// succeeded row (the pre-#804 default-true behavior).
    #[test]
    fn unknown_exit_stays_succeeded() {
        let mut pump = JsonPump::new(24, None, None);
        pump.fold(
            CodexEvent::CommandExecution {
                call_id: "call_1".into(),
                command: "ls".into(),
                exit_code: None,
            },
            &mut |_| {},
        );
        let rounds = pump
            .tracker
            .settle_rounds(&Termination::Text(String::new()));
        assert!(rounds[0].calls[0].success);
    }

    // --- measured wire sequence, end to end (issue #804) ---------------------

    /// The measured turn drives the pump to a normal Text termination: the
    /// agent_message lands the terminal text, the command lands exactly one
    /// trace row (the streaming `item.started` variant never folds), the
    /// reasoning folds into the round's thinking (issue #807), and
    /// `turn.completed` settles the turn before any stdout-close fallback
    /// could fire (issue #804 acceptance criteria 1-4).
    #[test]
    fn measured_turn_sequence_settles_as_text() {
        let mut pump = JsonPump::new(24, None, None);
        let mut phases = Vec::new();
        let mut termination = None;
        for line in MEASURED_TURN_NDJSON {
            if let Some(term) = pump.fold(fixture_event(line), &mut |p| phases.push(p)) {
                termination = Some(term);
                break;
            }
        }
        assert_eq!(
            termination,
            Some(Termination::Text("the answer".into())),
            "turn.completed settles the turn; the stdout-close fallback never fires"
        );
        let rounds = settle(pump, &mut phases, &Termination::Text("the answer".into()));
        assert_eq!(rounds.len(), 1);
        assert_eq!(
            rounds[0].calls.len(),
            1,
            "the item.started streaming variant must not double the row"
        );
        let call = &rounds[0].calls[0];
        assert_eq!(call.tool_use_id, "item_1");
        assert_eq!(call.name, COMMAND_TOOL_NAME);
        assert_eq!(call.summary, "<command>");
        assert!(call.success, "exit_code 0 lands a succeeded row");
        let thinking = rounds[0]
            .thinking
            .as_ref()
            .expect("measured reasoning folds");
        assert_eq!(thinking.text, "thinking...");
        assert_eq!(thinking.duration_ms, 0);
    }

    // --- usage collection (ADR-0129, issue #1270) -------------------------------

    fn token_count_event(input: u64, cached: u64, output: u64, reasoning: u64) -> CodexEvent {
        let v = json!({
            "type": "token_count.updated",
            "info": {
                "last_token_usage": {
                    "input_tokens": 10,
                    "cached_input_tokens": 5,
                    "output_tokens": 3,
                    "reasoning_output_tokens": 0,
                    "total_tokens": 18,
                },
                "total_token_usage": {
                    "input_tokens": input,
                    "cached_input_tokens": cached,
                    "output_tokens": output,
                    "reasoning_output_tokens": reasoning,
                    "total_tokens": input + cached + output + reasoning,
                },
            },
        });
        parse_event(&v)
    }

    /// ADR-0129 Decision 1: the OpenAI-family counters normalize verbatim --
    /// input already contains its cache (a subset), reasoning rides its
    /// output split. The event parses off `info.total_token_usage`
    /// (`last_token_usage` stays unconsumed: the occupancy numerator rides
    /// the completed-window records, ADR-0130 issue #1274).
    #[test]
    fn token_count_parses_the_cumulative_counter() {
        match token_count_event(100, 80, 50, 20) {
            CodexEvent::TokenCount { total } => {
                assert_eq!(total.input_tokens, 100, "taken verbatim (cache inside)");
                assert_eq!(total.cache_read_tokens, 80);
                assert_eq!(total.cache_write_tokens, 0);
                assert_eq!(total.output_tokens, 50);
                assert_eq!(total.reasoning_tokens, Some(20));
            }
            other => panic!("expected TokenCount, got {other:?}"),
        }
        // An all-zero counter parses to Other (the fail-closed sentinel).
        assert!(matches!(token_count_event(0, 0, 0, 0), CodexEvent::Other));
    }

    /// ADR-0129 Decision 2/3: the counter is process-cumulative -- the
    /// turn's usage is the boundary growth; a `codex exec resume` window
    /// is a NEW process whose counter starts over, and the negative delta
    /// re-latches + fails the turn closed (no partial bill).
    #[test]
    fn token_count_differences_the_boundary_and_fails_closed_on_resume() {
        let mut pump = JsonPump::new(24, None, None);
        pump.fold(token_count_event(100, 80, 50, 20), &mut |_| {});
        pump.fold(token_count_event(150, 110, 70, 25), &mut |_| {});
        let usage = pump.settle_usage().expect("a monotone chain settles");
        // The FIRST reading counts in full (the per-turn process's counter
        // starts at zero -- that reading already spent this turn); the
        // second contributes only its growth.
        assert_eq!(usage.total.input_tokens, 150);
        assert_eq!(usage.total.cache_read_tokens, 110);
        assert_eq!(usage.total.output_tokens, 70);
        assert_eq!(usage.total.reasoning_tokens, Some(25));
        assert!(
            usage.subagents.is_empty(),
            "external attribution never splits"
        );
        // The resume signature: the new process's counter dropped below the
        // latched baseline.
        pump.fold(token_count_event(5, 0, 2, 0), &mut |_| {});
        assert!(pump.settle_usage().is_none(), "the turn fails closed");
    }

    /// The `turn.completed` terminal values are the AUTHORITATIVE source
    /// (live-measured on 0.154): one event per continuation window
    /// (ADR-0128), accumulated into the turn sum, and outranking the
    /// cumulative counter when both arrived -- feeding both would
    /// double-count.
    #[test]
    fn turn_completed_usage_accumulates_and_outranks_the_counter() {
        let terminal = |input: u64, output: u64| CodexEvent::TurnCompleted {
            usage: Some(crate::model::TokenUsage {
                input_tokens: input,
                output_tokens: output,
                ..Default::default()
            }),
        };
        let mut pump = JsonPump::new(24, None, None);
        pump.fold(token_count_event(100, 0, 50, 0), &mut |_| {});
        let end = pump.fold(terminal(30, 12), &mut |_| {});
        assert_eq!(end, Some(Termination::Text(String::new())));
        // The second continuation window's terminal adds on top.
        pump.fold(terminal(5, 3), &mut |_| {});
        let usage = pump.settle_usage().expect("terminal evidence settles");
        assert_eq!(usage.total.input_tokens, 35, "both windows' terminals sum");
        assert_eq!(usage.total.output_tokens, 15);
    }

    /// ADR-0130 (issue #1274): the event stream's occupancy numerator
    /// latches the LAST completed window's usage -- the built-in fold's
    /// OpenAI arm (server-side chaining: the window's derived total IS the
    /// active context). A turn cut after its last completed window keeps
    /// the reading it earned; no completed window: fail-closed -- and the
    /// cumulative counter (the BILLING fallback) never produces one.
    #[test]
    fn occupancy_latches_the_last_completed_window_openai_arm() {
        let terminal = |input: u64, output: u64| CodexEvent::TurnCompleted {
            usage: Some(crate::model::TokenUsage {
                input_tokens: input,
                output_tokens: output,
                ..Default::default()
            }),
        };
        // Two windows: the LAST window's derived total is the reading.
        // #1290: a cataloged session model stamps the denominator -- the
        // catalog's answer for `gpt-5` rides the same reading.
        let mut pump = JsonPump::new(24, None, Some("gpt-5".into()));
        pump.fold(terminal(30, 12), &mut |_| {});
        pump.fold(terminal(5, 3), &mut |_| {});
        assert_eq!(
            pump.occupancy(),
            Some(crate::model::OccupancySnapshot {
                tokens: 8,            // 5 + 3: the OpenAI arm's derived total
                limit: Some(400_000), // the context-window catalog's gpt-5 row
            })
        );
        // The BILLING channel is untouched by the latch: the windows' sum
        // stands.
        let usage = pump.settle_usage().expect("terminal evidence settles");
        assert_eq!(usage.total.input_tokens, 35);
        assert_eq!(usage.total.output_tokens, 15);
        // A turn cut after its first completed window keeps that window's
        // reading (the same already-reported rule the usage sum applies).
        // #1290: an uncataloged model id never stamps a window -- the
        // hollow ring is the miss's terminal state.
        let mut pump = JsonPump::new(24, None, Some("doubao-1.5-pro".into()));
        pump.fold(terminal(30, 12), &mut |_| {});
        assert_eq!(
            pump.occupancy(),
            Some(crate::model::OccupancySnapshot {
                tokens: 42, // 30 + 12
                limit: None,
            })
        );
        // No completed window: fail-closed -- and the cumulative counter
        // (the BILLING fallback) never produces a reading.
        let mut pump = JsonPump::new(24, None, None);
        pump.fold(token_count_event(100, 0, 50, 0), &mut |_| {});
        let usage = pump
            .settle_usage()
            .expect("billing settles off the counter");
        assert_eq!(usage.total.input_tokens, 100);
        assert_eq!(usage.total.output_tokens, 50);
        assert!(pump.occupancy().is_none());
    }
}
