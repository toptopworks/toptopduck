//! Codex app-server turn driver (ADR-0162).
//!
//! Spawns `codex app-server`, performs the `initialize` handshake, creates an
//! ephemeral thread per app turn, starts one turn with the flattened windowed
//! prompt, and folds the server's notifications into the shared loop outcome
//! shape. The codex channel's only usage/occupancy source is
//! `thread/tokenUsage/updated`: `total` is the turn's billing aggregate (a
//! fresh thread starts at zero), `last` is the latest round-trip's context
//! size, and `modelContextWindow` is the channel-reported denominator.
//!
//! The transport is NDJSON over stdio with a bare `{ id, method, params }`
//! envelope (no `jsonrpc` field). Notifications carry `method` without `id`;
//! server requests carry both and are rejected (unmodelled requests never
//! block the turn); responses carry `id` without `method`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::engine::RoundTracker;
use super::ndjson::NdjsonIo;
use super::turn_io::flatten_prompt;
use super::wire::McpServer;
use crate::approval::OperationKind;
use crate::cancel::CancelToken;
use crate::contracts::loop_contract::{
    truncate_trace_excerpt, LoopOutcome, LoopRound, Termination, TraceEntry, TRACE_EXCERPT_MAX,
};
use crate::contracts::progress::ProgressClock;
use crate::model::{OccupancySnapshot, TokenUsage, TraceEntryView, TurnPhase, TurnUsage};
use crate::persistence::recipe::{summary_detail_for, truncate_trace_summary};
use crate::runtime::acp::adapter::AdapterSpec;
use crate::util::{monotonic_clock, ClockFn};

/// The trace-row tool identity for a native codex `commandExecution` item.
const COMMAND_TOOL_NAME: &str = "shell";
const PROTOCOL_NAME: &str = "codex app-server";

// ---------------------------------------------------------------------------
// Wire helpers
// ---------------------------------------------------------------------------

/// Build the `-c` injection flags: only the session-scoped project trust
/// override (the app-server equivalent of the old `--skip-git-repo-check`).
/// Project trust must be visible before the server reads workspace config or
/// opens a thread, so it rides the startup argv instead of `thread/start`.
fn trust_flags(cwd: &str) -> Vec<String> {
    if cwd.is_empty() {
        return Vec::new();
    }
    let quoted = toml::Value::String(cwd.to_string()).to_string();
    vec![
        "-c".to_string(),
        format!("projects={{ {quoted} = {{ \"trust_level\" = \"trusted\" }} }}"),
    ]
}

/// Build the `thread/start` config override table: the gateway bridge MCP
/// server(s) and the reasoning-summary display switch. The approval posture
/// (gateway server identity only) mirrors the retired exec `-c` overrides.
fn thread_config(mcp_servers: &[McpServer]) -> Value {
    let mut servers = Map::new();
    for server in mcp_servers {
        if let McpServer::Stdio {
            name,
            command,
            args,
            env,
        } = server
        {
            let mut entry = Map::new();
            entry.insert("command".into(), json!(command));
            if !args.is_empty() {
                entry.insert("args".into(), json!(args));
            }
            if !env.is_empty() {
                let mut env_map = Map::new();
                for var in env {
                    env_map.insert(var.name.clone(), json!(var.value));
                }
                entry.insert("env".into(), Value::Object(env_map));
            }
            if name.as_str() == crate::contracts::GATEWAY_SERVER_NAME {
                entry.insert("default_tools_approval_mode".into(), json!("approve"));
            }
            servers.insert(name.clone(), Value::Object(entry));
        }
    }
    json!({
        "mcp_servers": Value::Object(servers),
        "model_reasoning_summary": "detailed",
    })
}

/// Write one JSON message to the server, mapping the bounded writer's
/// outcomes onto the turn's termination vocabulary.
fn send_value(
    io: &mut NdjsonIo,
    child: &mut std::process::Child,
    cancel: &CancelToken,
    msg: &Value,
) -> Result<(), Termination> {
    match io.write_json_with_cancel(msg, cancel, child) {
        super::process::StdinWriteOutcome::Done => Ok(()),
        super::process::StdinWriteOutcome::Failed(e) => Err(Termination::Runtime(format!(
            "{PROTOCOL_NAME} stdin write failed: {e}"
        ))),
        super::process::StdinWriteOutcome::Cancelled => Err(Termination::Cancelled),
    }
}

/// Reject a server-initiated request: the codex channel's approval gate lives
/// at the gateway (ADR-0094 Decision 5), so any protocol-level request is
/// answered with an explicit error instead of blocking the pump.
fn reject_server_request(
    io: &mut NdjsonIo,
    child: &mut std::process::Child,
    cancel: &CancelToken,
    id: &Value,
) -> Result<(), Termination> {
    log::warn!(
        target: "toptopduck::acp",
        "rejecting unmodelled {PROTOCOL_NAME} server request (id: {id})"
    );
    let reply = json!({
        "id": id,
        "error": {
            "code": -32601,
            "message": "server request unsupported in toptopduck",
        }
    });
    send_value(io, child, cancel, &reply)
}

/// One pump tick, shared by the request round-trips and the turn pump:
/// touch the progress clock, read a line, and drop unparseable lines
/// through the shared discard stride (they carry no protocol meaning).
/// `TimedOut` also covers a dropped line, so both callers just loop on it.
enum Inbound {
    TimedOut,
    Line(Value),
    Closed,
}

fn recv_value(
    io: &mut NdjsonIo,
    clock: Option<&Arc<ProgressClock>>,
    discards: &mut super::process::DiscardLog,
) -> Inbound {
    match io.recv_timeout(super::process::PUMP_POLL_INTERVAL) {
        Ok(line) => {
            if let Some(clock) = clock {
                clock.touch();
            }
            match serde_json::from_str(&line) {
                Ok(value) => Inbound::Line(value),
                Err(_) => {
                    super::process::note_discard(discards, PROTOCOL_NAME, &line);
                    Inbound::TimedOut
                }
            }
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Inbound::TimedOut,
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Inbound::Closed,
    }
}

/// Send a request and wait for its response, rejecting unmodelled server
/// requests and ignoring notifications.
#[allow(clippy::too_many_arguments)]
fn request_open(
    io: &mut NdjsonIo,
    child: &mut std::process::Child,
    cancel: &CancelToken,
    clock: Option<&Arc<ProgressClock>>,
    discards: &mut super::process::DiscardLog,
    id: u64,
    method: &'static str,
    params: Value,
) -> Result<Value, Termination> {
    send_value(
        io,
        child,
        cancel,
        &json!({ "id": id, "method": method, "params": params }),
    )?;
    loop {
        if cancel.is_requested() {
            return Err(Termination::Cancelled);
        }
        match recv_value(io, clock, discards) {
            Inbound::TimedOut => continue,
            Inbound::Closed => {
                return Err(Termination::Runtime(format!(
                    "{PROTOCOL_NAME} closed stdout before {method} response"
                )))
            }
            Inbound::Line(value) => {
                if value.get("method").is_some() {
                    if let Some(request_id) = value.get("id") {
                        reject_server_request(io, child, cancel, request_id)?;
                    }
                    continue;
                }
                if value.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(error) = value.get("error") {
                        let detail = error.get("message").and_then(Value::as_str).unwrap_or("");
                        return Err(Termination::Runtime(format!(
                            "{PROTOCOL_NAME} {method} error: {detail}"
                        )));
                    }
                    return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Usage / occupancy parsing
// ---------------------------------------------------------------------------

/// Parse + normalize one `TokenUsageBreakdown` (camelCase) at the collection
/// point into ADR-0129's five-field shape. The wire's `inputTokens` already
/// contains cached read/write (subsets, taken verbatim); an all-zero main
/// pair is the fail-closed sentinel, and so are the two malformed shapes a
/// drifted wire can produce -- a present-but-non-integer field (no
/// fabricated zeros) and cache buckets exceeding the input total (the
/// subset invariant the rest of the codebase constructs by hand).
fn parse_breakdown(value: &Value) -> Option<TokenUsage> {
    // Absent reads as zero (the reference shape serializes every field, so
    // absence is already drift -- but a lenient zero keeps the all-zero
    // sentinel the sole gate); a present field that fails the integer read
    // fails the whole breakdown closed instead of inventing a zero.
    let field = |name: &str| value.get(name).map_or(Some(0), Value::as_u64);
    let input = field("inputTokens")?;
    let output = field("outputTokens")?;
    if input == 0 && output == 0 {
        return None;
    }
    let cached = field("cachedInputTokens")?;
    let cache_write = field("cacheWriteInputTokens")?;
    let reasoning = field("reasoningOutputTokens")?;
    if cached.saturating_add(cache_write) > input {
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

/// A field-wise decrease in the cumulative thread total is the broken-baseline
/// signature (ADR-0129 Decision 2/3): the turn fails closed on usage.
fn total_regressed(previous: &TokenUsage, next: &TokenUsage) -> bool {
    next.input_tokens < previous.input_tokens
        || next.cache_read_tokens < previous.cache_read_tokens
        || next.cache_write_tokens < previous.cache_write_tokens
        || next.output_tokens < previous.output_tokens
        || matches!(
            (previous.reasoning_tokens, next.reasoning_tokens),
            (Some(a), Some(b)) if b < a
        )
}

// ---------------------------------------------------------------------------
// Item parsing
// ---------------------------------------------------------------------------

/// Extract the completed reasoning text from an app-server `reasoning` item:
/// `summary` parts when present, else `content` parts, joined with blank
/// lines. Empty parts are dropped; an all-empty item yields `""`.
fn reasoning_text(item: &Value) -> String {
    let parts = |key: &str| -> Vec<String> {
        item.get(key)
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let summary = parts("summary");
    let chosen = if summary.is_empty() {
        parts("content")
    } else {
        summary
    };
    chosen.join("\n\n")
}

/// The badge + argument digest a gateway call's settle trace row carries
/// (issue #816).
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

/// The failed-turn error detail from a `turn.completed` / `turn.failed`
/// payload. Falls back through the common field spellings, then the generic
/// failure anchor.
fn turn_error_detail(turn: &Value) -> String {
    turn.get("error")
        .and_then(|e| {
            e.get("message")
                .and_then(Value::as_str)
                .or_else(|| e.as_str())
        })
        .or_else(|| turn.get("message").and_then(Value::as_str))
        .unwrap_or("turn failed (no error detail)")
        .to_string()
}

/// Whether an item is a tool execution whose live span the timing stats
/// track (the channel's two tool item kinds, ADR-0164 Decision 2).
fn is_tool_item(item_type: &str) -> bool {
    matches!(item_type, "commandExecution" | "mcpToolCall")
}

// ---------------------------------------------------------------------------
// Pump state
// ---------------------------------------------------------------------------

struct AppServerPump {
    tracker: RoundTracker,
    thread_id: String,
    clock: Option<Arc<ProgressClock>>,
    exec_depth: u32,
    exec_freeze: Option<crate::contracts::progress::FreezeGuard>,
    model: Option<String>,
    latest_total: Option<TokenUsage>,
    usage_broken: bool,
    occupancy: Option<OccupancySnapshot>,
    /// The injectable monotonic clock behind the per-turn timing stats
    /// (ADR-0164 Decision 2).
    stat_clock: ClockFn,
    /// The turn's accumulated timing facts (ADR-0164 Decision 7): `steps`
    /// counts the `thread/tokenUsage/updated` `last` reports (one per model
    /// round-trip on this channel), `tool_ms` the item started -> completed
    /// spans; the stream carries no first-token / decode signal, so those
    /// stay zero (omitted, never fabricated).
    stats: crate::model::TurnStats,
    /// Open tool items' started timestamps, keyed by item id.
    tool_starts: std::collections::HashMap<String, u64>,
}

impl AppServerPump {
    fn new(thread_id: String, clock: Option<Arc<ProgressClock>>, model: Option<String>) -> Self {
        Self {
            tracker: RoundTracker::new(),
            thread_id,
            clock,
            exec_depth: 0,
            exec_freeze: None,
            model,
            latest_total: None,
            usage_broken: false,
            occupancy: None,
            stat_clock: monotonic_clock(),
            stats: crate::model::TurnStats::default(),
            tool_starts: std::collections::HashMap::new(),
        }
    }

    fn stats_now(&self) -> u64 {
        (self.stat_clock)()
    }

    /// The boundary snapshot phase (ADR-0164 Decision 7): accumulated stats
    /// + the current usage / occupancy latches.
    fn snapshot_phase(&self) -> TurnPhase {
        let usage = if self.usage_broken {
            None
        } else {
            self.latest_total
        };
        TurnPhase::StatsSnapshot {
            stats: self.stats,
            usage,
            occupancy: self.occupancy,
        }
    }

    /// The turn's persisted stats: `None` when no round-trip was reported
    /// (no closed step evidence).
    fn settle_stats(&self) -> Option<crate::model::TurnStats> {
        (self.stats.steps > 0).then_some(self.stats)
    }

    fn settle_usage(&self) -> Option<TurnUsage> {
        if self.usage_broken {
            return None;
        }
        self.latest_total.map(|total| TurnUsage {
            total,
            subagents: Vec::new(),
            provider: None,
            // #1862: `thread/start`'s reported model (or the requested
            // selection); the caller fills the provider label.
            model: self.model.clone(),
        })
    }

    fn occupancy(&self) -> Option<OccupancySnapshot> {
        self.occupancy
    }

    fn reconcile_exec_freeze(&mut self) {
        match (self.exec_freeze.is_some(), self.exec_depth == 0) {
            (false, false) => {
                self.exec_freeze = self.clock.as_ref().map(|c| c.freeze());
            }
            (true, true) => self.exec_freeze = None,
            _ => {}
        }
    }

    fn fold_token_usage(&mut self, params: &Value) -> bool {
        if let Some(thread_id) = params.get("threadId").and_then(Value::as_str) {
            if thread_id != self.thread_id {
                return false;
            }
        }
        let Some(token_usage) = params.get("tokenUsage") else {
            log::warn!(
                target: "toptopduck::acp",
                "{PROTOCOL_NAME} tokenUsage update carried no tokenUsage object -- usage and occupancy stay fail-closed"
            );
            return false;
        };
        let mut latched_any = false;
        if let Some(total) = token_usage.get("total").and_then(parse_breakdown) {
            if let Some(previous) = self.latest_total {
                if total_regressed(&previous, &total) {
                    log::warn!(
                        target: "toptopduck::acp",
                        "{PROTOCOL_NAME} cumulative total regressed (broken baseline): billing fails closed, occupancy keeps its readings"
                    );
                    self.usage_broken = true;
                }
            }
            self.latest_total = Some(total);
            latched_any = true;
        }
        if let Some(last) = token_usage.get("last").and_then(parse_breakdown) {
            let mut snapshot =
                OccupancySnapshot::from_last_roundtrip(last, Some(crate::model::Protocol::Openai));
            if let Some(limit) = token_usage
                .get("modelContextWindow")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0)
            {
                snapshot.limit = Some(limit);
            } else {
                crate::provider::context_window::stamp(&mut snapshot, self.model.as_deref());
            }
            self.occupancy = Some(snapshot);
            // ADR-0164 Decision 2/7: each update carrying `last` is one
            // round-trip's report -- count it as a closed step (the channel
            // exposes no timing or token-decode signal beyond this).
            self.stats.steps = self.stats.steps.saturating_add(1);
            latched_any = true;
        }
        if !latched_any {
            log::warn!(
                target: "toptopduck::acp",
                "{PROTOCOL_NAME} tokenUsage update latched neither total nor last -- usage and occupancy stay fail-closed"
            );
        }
        latched_any
    }

    fn handle_notification(
        &mut self,
        value: &Value,
        on_phase: &mut impl FnMut(TurnPhase),
    ) -> Option<Termination> {
        let method = value.get("method").and_then(Value::as_str).unwrap_or("");
        let params = value.get("params").unwrap_or(&Value::Null);
        match method {
            "item/started" => {
                let item_type = params
                    .pointer("/item/type")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if is_tool_item(item_type) {
                    self.exec_depth += 1;
                    self.reconcile_exec_freeze();
                    if let Some(id) = params.pointer("/item/id").and_then(Value::as_str) {
                        let now = self.stats_now();
                        self.tool_starts.insert(id.to_string(), now);
                    }
                }
                None
            }
            "item/completed" => {
                if let Some(item) = params.get("item") {
                    self.fold_item(item, on_phase);
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    if is_tool_item(item_type) {
                        // ADR-0164 Decision 7: each tool result settled --
                        // emit the whole-value snapshot.
                        on_phase(self.snapshot_phase());
                    }
                }
                None
            }
            "thread/tokenUsage/updated" => {
                if self.fold_token_usage(params) {
                    // ADR-0164 Decision 7: tokenUsage boundary -- any update
                    // that latched (total or last) refreshes the snapshot;
                    // only a `last`-bearing update counts a step (inside
                    // fold_token_usage).
                    on_phase(self.snapshot_phase());
                }
                None
            }
            "turn/completed" => {
                if let Some(thread_id) = params.get("threadId").and_then(Value::as_str) {
                    if thread_id != self.thread_id {
                        return None;
                    }
                }
                let turn = params.get("turn").unwrap_or(&Value::Null);
                match turn.get("status").and_then(Value::as_str).unwrap_or("") {
                    "completed" => Some(Termination::Text(self.tracker.terminal_text())),
                    "interrupted" => Some(Termination::Cancelled),
                    "failed" => Some(Termination::Runtime(turn_error_detail(turn))),
                    other => Some(Termination::Runtime(format!(
                        "{PROTOCOL_NAME} turn completed with status {other:?}"
                    ))),
                }
            }
            "turn/failed" => Some(Termination::Runtime(turn_error_detail(params))),
            "error" => {
                log::warn!(
                    target: "toptopduck::acp",
                    "{PROTOCOL_NAME} error notification: {params}"
                );
                None
            }
            _ => None,
        }
    }

    fn fold_item(&mut self, item: &Value, on_phase: &mut impl FnMut(TurnPhase)) {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        match item_type {
            "agentMessage" => {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        self.tracker.push_prose(text, on_phase);
                    }
                }
            }
            "reasoning" => {
                let text = reasoning_text(item);
                if !text.is_empty() {
                    self.tracker.push_thought_pinned(&text, on_phase);
                }
            }
            "commandExecution" => {
                self.exec_depth = self.exec_depth.saturating_sub(1);
                self.reconcile_exec_freeze();
                self.fold_command(item, on_phase);
            }
            "mcpToolCall" => {
                self.exec_depth = self.exec_depth.saturating_sub(1);
                self.reconcile_exec_freeze();
                self.fold_mcp_tool_call(item, on_phase);
            }
            _ => {}
        }
        // ADR-0164 Decision 2: the tool execution span (item started ->
        // completed) accumulates into `tool_ms` when a start was observed.
        if is_tool_item(item_type) {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                if let Some(start) = self.tool_starts.remove(id) {
                    let now = self.stats_now();
                    self.stats.tool_ms =
                        self.stats.tool_ms.saturating_add(now.saturating_sub(start));
                }
            }
        }
    }

    fn fold_command(&mut self, item: &Value, on_phase: &mut impl FnMut(TurnPhase)) {
        let Some(command) = item.get("command").and_then(Value::as_str) else {
            return;
        };
        let call_id = item
            .get("id")
            .or_else(|| item.get("call_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let exit_code = item.get("exitCode").and_then(Value::as_i64);
        let status = item.get("status").and_then(Value::as_str).unwrap_or("");
        let summary = truncate_trace_summary(command);
        let summary_detail = summary_detail_for(command);
        let failure = match exit_code {
            Some(code) if code != 0 => Some(format!("command exited with code {code}")),
            _ if status == "failed" => Some("command failed".to_string()),
            _ if status == "declined" => Some("command declined".to_string()),
            _ => None,
        };
        let entry = match failure {
            Some(message) => TraceEntry::failed(
                call_id,
                COMMAND_TOOL_NAME,
                OperationKind::Execute,
                summary.clone(),
                message,
            ),
            None => TraceEntry::succeeded(
                call_id,
                COMMAND_TOOL_NAME,
                OperationKind::Execute,
                summary.clone(),
                String::new(),
            ),
        }
        .with_summary_detail(summary_detail.clone());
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
    }

    fn fold_mcp_tool_call(&mut self, item: &Value, on_phase: &mut impl FnMut(TurnPhase)) {
        let Some(name) = item
            .get("tool")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let call_id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let arguments = item
            .get("arguments")
            .filter(|v| !v.is_null())
            .map(|v| v.to_string())
            .unwrap_or_default();
        let failed = item.get("status").and_then(Value::as_str) == Some("failed");
        let error_message = item
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .map(str::to_string);
        // Codex surfaces the gateway echo as a BARE tool name (the bridge's
        // advertised native face) while a namespaced `mcp__<slug>__<tool>`
        // handle is a foreign server's own tool -- the INVERSE of the
        // prefix convention the ACP engine documents (engine.rs matches the
        // namespaced gateway prefix). The bare name lands silently (the
        // gateway already showed the call live); the namespaced one emits
        // its phase pair.
        let gateway_routed = !crate::contracts::naming::is_namespaced(name);
        let (operation_kind, summary, summary_detail) = mcp_tool_call_display(name, &arguments);
        let entry = if failed {
            let message = error_message.as_deref().unwrap_or("");
            TraceEntry::failed(
                call_id,
                name.to_string(),
                operation_kind,
                summary.clone(),
                truncate_trace_excerpt(message, TRACE_EXCERPT_MAX),
            )
            .with_failure_detail(message)
            .with_summary_detail(summary_detail.clone())
        } else {
            TraceEntry::succeeded(
                call_id,
                name.to_string(),
                operation_kind,
                summary.clone(),
                String::new(),
            )
            .with_summary_detail(summary_detail.clone())
        };
        let round = self.tracker.call_round(on_phase);
        if !gateway_routed {
            on_phase(TurnPhase::ToolCallStarted {
                id: None,
                name: name.to_string(),
                operation_kind,
                summary,
                summary_detail,
                task: None,
            });
            on_phase(TurnPhase::ToolCallCompleted(TraceEntryView::from(&entry)));
        }
        self.tracker.land_call(round, entry);
    }
}

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

/// Build the [`LoopOutcome`] (same shape as the ACP engine's `outcome`).
fn outcome(
    termination: Termination,
    rounds: Vec<LoopRound>,
    usage: Option<TurnUsage>,
    occupancy: Option<OccupancySnapshot>,
    stats: Option<crate::model::TurnStats>,
) -> LoopOutcome {
    LoopOutcome {
        termination,
        promotions: Vec::new(),
        trace: rounds,
        usage,
        discovered_runtime: None,
        occupancy,
        stats,
    }
}

/// Drive one codex app-server turn (ADR-0162). Spawns the CLI with only the
/// session-scoped project-trust override, runs `initialize` → `thread/start`
/// (ephemeral, read-only, approval never, gateway MCP config) → `turn/start`
/// (flattened window text + effort), then pumps notifications until the turn
/// terminal. The step cap is unused here: codex's turn-limit signal has no
/// live source and the exec-resume continuation retired with the channel
/// (ADR-0162), so the no-progress watchdog is the runaway bound.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_codex_app_server(
    adapter: &AdapterSpec,
    cancel: Arc<CancelToken>,
    _step_cap: u32,
    no_progress_cap: Option<Duration>,
    input: &super::engine::AcpTurnInput,
    binary: &Path,
    _approval: &crate::approval::ApprovalState,
    _sink: &dyn crate::approval::ApprovalSink,
    mut on_phase: impl FnMut(TurnPhase),
) -> LoopOutcome {
    let guard = cancel.begin_turn();
    let clock = no_progress_cap
        .map(|timeout| ProgressClock::arm_and_publish(guard.generation(), &cancel, timeout));

    let injection_flags = trust_flags(&input.cwd);
    let mut child = match super::process::spawn_turn(
        binary,
        &adapter.argv,
        &adapter.env,
        &[],
        &injection_flags,
        &input.cwd,
    ) {
        Ok(c) => c,
        Err(e) => {
            return outcome(
                Termination::Runtime(format!(
                    "failed to spawn {PROTOCOL_NAME} `{}`: {e}",
                    adapter.id
                )),
                Vec::new(),
                None,
                None,
                None,
            )
        }
    };

    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut io = NdjsonIo::new(stdin, stdout);

    let result = drive(&mut child, &mut io, &cancel, &clock, input, &mut on_phase);
    super::process::kill_and_reap(&mut child);
    match result {
        Ok((term, usage, occupancy, stats, rounds)) => {
            outcome(term, rounds, usage, occupancy, stats)
        }
        Err(term) => {
            let term = match term {
                Termination::Cancelled => ProgressClock::cancel_landing(clock.as_ref()),
                other => other,
            };
            outcome(term, Vec::new(), None, None, None)
        }
    }
}

type DriveOutcome = (
    Termination,
    Option<TurnUsage>,
    Option<OccupancySnapshot>,
    Option<crate::model::TurnStats>,
    Vec<LoopRound>,
);

fn drive(
    child: &mut std::process::Child,
    io: &mut NdjsonIo,
    cancel: &CancelToken,
    clock: &Option<Arc<ProgressClock>>,
    input: &super::engine::AcpTurnInput,
    on_phase: &mut impl FnMut(TurnPhase),
) -> Result<DriveOutcome, Termination> {
    let mut discards = super::process::DiscardLog::new();
    let init_params = json!({ "clientInfo": super::wire::Implementation::client() });
    request_open(
        io,
        child,
        cancel,
        clock.as_ref(),
        &mut discards,
        1,
        "initialize",
        init_params,
    )?;

    let mut thread_params = json!({
        "config": thread_config(&input.mcp_servers),
        "cwd": input.cwd,
        "sandbox": "read-only",
        "approvalPolicy": "never",
        "ephemeral": true,
    });
    if let Some(model) = input.model.as_deref() {
        thread_params["model"] = json!(model);
    }
    let thread_result = request_open(
        io,
        child,
        cancel,
        clock.as_ref(),
        &mut discards,
        2,
        "thread/start",
        thread_params,
    )?;
    let thread_id = thread_result
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Termination::Runtime(format!("{PROTOCOL_NAME} thread/start missing thread.id"))
        })?
        .to_string();
    let model = thread_result
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| input.model.clone());

    on_phase(TurnPhase::Thinking { attempt: 1 });

    let text = flatten_prompt(&input.prompt_blocks);
    let mut turn_params = json!({
        "threadId": thread_id,
        "input": [{ "type": "text", "text": text, "text_elements": [] }],
    });
    if let Some(level) = input.thought_level.as_deref() {
        turn_params["effort"] = json!(level);
    }
    let turn_start_id = 3u64;
    send_value(
        io,
        child,
        cancel,
        &json!({ "id": turn_start_id, "method": "turn/start", "params": turn_params }),
    )?;

    let mut pump = AppServerPump::new(thread_id, clock.clone(), model);
    let termination = loop {
        if cancel.is_requested() {
            break Termination::Cancelled;
        }
        match recv_value(io, clock.as_ref(), &mut discards) {
            Inbound::TimedOut => continue,
            Inbound::Closed => {
                break pump.tracker.text_or_runtime(&format!(
                    "{PROTOCOL_NAME} closed stdout without a terminal event"
                ));
            }
            Inbound::Line(value) => {
                if value.get("method").is_some() {
                    if let Some(request_id) = value.get("id") {
                        if let Err(term) = reject_server_request(io, child, cancel, request_id) {
                            break term;
                        }
                        continue;
                    }
                    if let Some(term) = pump.handle_notification(&value, on_phase) {
                        break term;
                    }
                    continue;
                }
                if value.get("id").and_then(Value::as_u64) == Some(turn_start_id) {
                    if let Some(error) = value.get("error") {
                        let detail = error.get("message").and_then(Value::as_str).unwrap_or("");
                        break Termination::Runtime(format!(
                            "{PROTOCOL_NAME} turn/start error: {detail}"
                        ));
                    }
                }
            }
        }
    };

    let term = match termination {
        Termination::Cancelled => ProgressClock::cancel_landing(clock.as_ref()),
        other => other,
    };
    pump.tracker.freeze_trailing_thinking(on_phase);
    let usage = pump.settle_usage();
    let occupancy = pump.occupancy();
    let stats = pump.settle_stats();
    let rounds = pump.tracker.settle_rounds(&term);
    Ok((term, usage, occupancy, stats, rounds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_flags_quote_windows_paths_as_toml() {
        let flags = trust_flags(r"C:\work\duck");
        assert_eq!(flags.len(), 2);
        assert_eq!(flags[0], "-c");
        let parsed: toml::Value = toml::from_str(&flags[1]).expect("trust override is valid TOML");
        assert_eq!(
            parsed["projects"][r"C:\work\duck"]["trust_level"].as_str(),
            Some("trusted")
        );
        assert!(trust_flags("").is_empty());
    }

    #[test]
    fn thread_config_maps_bridge_and_summary_switch() {
        let servers = vec![McpServer::stdio_bridge(
            "toptopduck-gateway",
            "/bin/bridge",
            vec!["arg".into()],
            std::collections::BTreeMap::from([("K".to_string(), "V".to_string())]),
        )];
        let config = thread_config(&servers);
        assert_eq!(config["model_reasoning_summary"], "detailed");
        let gateway = &config["mcp_servers"]["toptopduck-gateway"];
        assert_eq!(gateway["command"], "/bin/bridge");
        assert_eq!(gateway["args"], json!(["arg"]));
        assert_eq!(gateway["env"]["K"], "V");
        assert_eq!(gateway["default_tools_approval_mode"], "approve");
    }

    #[test]
    fn parse_breakdown_normalizes_verbatim_openai_family() {
        let usage = parse_breakdown(&json!({
            "totalTokens": 122,
            "inputTokens": 100,
            "cachedInputTokens": 80,
            "cacheWriteInputTokens": 5,
            "outputTokens": 22,
            "reasoningOutputTokens": 7,
        }))
        .expect("non-zero breakdown");
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.cache_read_tokens, 80);
        assert_eq!(usage.cache_write_tokens, 5);
        assert_eq!(usage.output_tokens, 22);
        assert_eq!(usage.reasoning_tokens, Some(7));
        assert!(parse_breakdown(&json!({"inputTokens": 0, "outputTokens": 0})).is_none());
        assert_eq!(
            parse_breakdown(&json!({"inputTokens": 5, "outputTokens": 0}))
                .unwrap()
                .reasoning_tokens,
            None
        );
        // A present-but-non-integer field fails the whole breakdown closed
        // (no fabricated zeros), and cache buckets exceeding the input
        // total violate the subset invariant the same way.
        assert!(parse_breakdown(&json!({"inputTokens": 100, "outputTokens": "22"})).is_none());
        assert!(parse_breakdown(&json!({
            "inputTokens": 100, "outputTokens": 1,
            "cachedInputTokens": 90, "cacheWriteInputTokens": 20
        }))
        .is_none());
    }

    /// A server-reported window of zero is no window at all: the catalog
    /// stamp fills the snapshot (the degenerate Some(0) ring never forms).
    #[test]
    fn zero_reported_window_falls_back_to_catalog_stamp() {
        let mut pump = AppServerPump::new("t".into(), None, Some("gpt-5".into()));
        pump.fold_token_usage(&json!({
            "threadId": "t",
            "tokenUsage": {
                "total": {"inputTokens": 10, "outputTokens": 1},
                "last": {"inputTokens": 6, "outputTokens": 1},
                "modelContextWindow": 0
            }
        }));
        assert_eq!(
            pump.occupancy(),
            Some(OccupancySnapshot {
                tokens: 7,
                limit: Some(400_000),
                breakdown: None,
            })
        );
    }

    #[test]
    fn reasoning_text_prefers_summary_then_content() {
        let with_summary = json!({"summary": ["a", "", "b"], "content": ["c"]});
        assert_eq!(reasoning_text(&with_summary), "a\n\nb");
        let content_only = json!({"summary": [], "content": ["c", "d"]});
        assert_eq!(reasoning_text(&content_only), "c\n\nd");
        assert_eq!(reasoning_text(&json!({})), "");
    }

    #[test]
    fn total_regressed_detects_any_field_decrease() {
        let base = TokenUsage {
            input_tokens: 100,
            cache_read_tokens: 50,
            cache_write_tokens: 10,
            output_tokens: 20,
            reasoning_tokens: Some(5),
        };
        let larger = TokenUsage {
            input_tokens: 120,
            ..base
        };
        assert!(!total_regressed(&base, &larger));
        let smaller_output = TokenUsage {
            output_tokens: 19,
            ..larger
        };
        assert!(total_regressed(&larger, &smaller_output));
        let smaller_reasoning = TokenUsage {
            reasoning_tokens: Some(4),
            ..larger
        };
        assert!(total_regressed(&larger, &smaller_reasoning));
    }

    #[test]
    fn pump_usage_occupancy_and_fail_closed() {
        let mut pump = AppServerPump::new("thread-1".into(), None, Some("gpt-5".into()));
        pump.fold_token_usage(&json!({
            "threadId": "thread-1",
            "turnId": "turn-1",
            "tokenUsage": {
                "total": {
                    "inputTokens": 1000, "cachedInputTokens": 900,
                    "cacheWriteInputTokens": 0, "outputTokens": 50,
                    "reasoningOutputTokens": 10
                },
                "last": {
                    "inputTokens": 400, "cachedInputTokens": 300,
                    "cacheWriteInputTokens": 0, "outputTokens": 20,
                    "reasoningOutputTokens": 5
                },
                "modelContextWindow": 1000000
            }
        }));
        let usage = pump.settle_usage().expect("usage latched");
        assert_eq!(usage.total.input_tokens, 1000);
        assert_eq!(usage.total.output_tokens, 50);
        // #1862: the settled usage carries the thread/start model as its
        // attribution half; the caller fills the adapter provider label.
        assert_eq!(usage.model.as_deref(), Some("gpt-5"));
        assert_eq!(usage.provider, None);
        assert_eq!(
            pump.occupancy(),
            Some(OccupancySnapshot {
                tokens: 420,
                limit: Some(1_000_000),
                breakdown: None,
            })
        );
        // A later update replaces; an unknown thread is ignored.
        pump.fold_token_usage(&json!({
            "threadId": "other-thread",
            "tokenUsage": {
                "total": {"inputTokens": 99999, "outputTokens": 1},
                "last": {"inputTokens": 99999, "outputTokens": 1},
                "modelContextWindow": 10
            }
        }));
        assert_eq!(pump.settle_usage().unwrap().total.input_tokens, 1000);
        // Absent window falls back to the catalog stamp (gpt-5 -> 400000).
        pump.fold_token_usage(&json!({
            "threadId": "thread-1",
            "tokenUsage": {
                "total": {
                    "inputTokens": 1500, "cachedInputTokens": 900,
                    "cacheWriteInputTokens": 0, "outputTokens": 60,
                    "reasoningOutputTokens": 10
                },
                "last": {
                    "inputTokens": 500, "cachedInputTokens": 300,
                    "cacheWriteInputTokens": 0, "outputTokens": 30,
                    "reasoningOutputTokens": 5
                },
                "modelContextWindow": null
            }
        }));
        assert_eq!(
            pump.occupancy(),
            Some(OccupancySnapshot {
                tokens: 530,
                limit: Some(400_000),
                breakdown: None,
            })
        );
        // A total regression fails the billing turn closed but keeps occupancy.
        pump.fold_token_usage(&json!({
            "threadId": "thread-1",
            "tokenUsage": {
                "total": {"inputTokens": 10, "outputTokens": 1},
                "last": {
                    "inputTokens": 600, "cachedInputTokens": 300,
                    "cacheWriteInputTokens": 0, "outputTokens": 40,
                    "reasoningOutputTokens": 5
                },
                "modelContextWindow": 50000
            }
        }));
        assert!(pump.settle_usage().is_none());
        assert_eq!(
            pump.occupancy(),
            Some(OccupancySnapshot {
                tokens: 640,
                limit: Some(50_000),
                breakdown: None,
            })
        );
        // No notification at all -> fail-closed both channels.
        let empty = AppServerPump::new("thread-2".into(), None, None);
        assert!(empty.settle_usage().is_none());
        assert!(empty.occupancy().is_none());
    }

    /// ADR-0164 Decision 2/7: each `tokenUsage` update carrying `last`
    /// counts one round-trip step; an item started -> completed span
    /// accumulates tool_ms; both boundaries emit a StatsSnapshot. No
    /// decode/TTFT signal exists on this channel, so those stay zero
    /// (omitted, never fabricated).
    #[test]
    fn pump_measures_steps_tool_time_and_emits_snapshots() {
        let now = Arc::new(std::sync::atomic::AtomicU64::new(100));
        let reader = Arc::clone(&now);
        let mut pump = AppServerPump::new("thread-1".into(), None, Some("gpt-5".into()));
        pump.stat_clock = Arc::new(move || reader.load(std::sync::atomic::Ordering::SeqCst));
        let mut phases = Vec::new();
        let mut on_phase = |p: TurnPhase| phases.push(p);

        pump.handle_notification(
            &json!({
                "method": "item/started",
                "params": {
                    "threadId": "thread-1", "turnId": "turn-1",
                    "item": {"id": "item_1", "type": "commandExecution", "command": "echo hi"}
                }
            }),
            &mut on_phase,
        );
        now.store(130, std::sync::atomic::Ordering::SeqCst);
        pump.handle_notification(
            &json!({
                "method": "item/completed",
                "params": {
                    "threadId": "thread-1", "turnId": "turn-1",
                    "item": {
                        "id": "item_1", "type": "commandExecution",
                        "command": "echo hi", "status": "completed", "exitCode": 0
                    }
                }
            }),
            &mut on_phase,
        );
        pump.handle_notification(
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "threadId": "thread-1", "turnId": "turn-1",
                    "tokenUsage": {
                        "total": {"inputTokens": 1000, "outputTokens": 50},
                        "last": {"inputTokens": 400, "outputTokens": 20},
                        "modelContextWindow": 200000
                    }
                }
            }),
            &mut on_phase,
        );

        assert_eq!(
            pump.settle_stats(),
            Some(crate::model::TurnStats {
                steps: 1,
                llm_ms: 0,
                tool_ms: 30,
                ttft_ms: 0,
                ttft_steps: 0,
                decode_ms: 0,
                decode_tokens: 0,
            })
        );
        let snapshots: Vec<_> = phases
            .iter()
            .filter_map(|p| match p {
                TurnPhase::StatsSnapshot {
                    stats,
                    usage,
                    occupancy,
                } => Some((*stats, *usage, *occupancy)),
                _ => None,
            })
            .collect();
        assert_eq!(snapshots.len(), 2, "tool result + token-usage boundaries");
        assert_eq!(snapshots[0].0.tool_ms, 30, "the tool result snapshot");
        assert_eq!(snapshots[1].0.steps, 1, "the round-trip snapshot");
        assert_eq!(snapshots[1].1.map(|u| u.input_tokens), Some(1000));
        assert_eq!(snapshots[1].2.map(|o| o.tokens), Some(420));
    }

    /// ADR-0164 Decision 2/7: a tokenUsage update carrying only `total`
    /// (no `last`) still latches usage and emits the boundary snapshot, but
    /// counts NO step -- `last` is this channel's only step evidence.
    #[test]
    fn pump_total_only_token_usage_emits_snapshot_without_a_step() {
        let mut pump = AppServerPump::new("thread-1".into(), None, None);
        let mut phases = Vec::new();
        let mut on_phase = |p: TurnPhase| phases.push(p);

        pump.handle_notification(
            &json!({
                "method": "thread/tokenUsage/updated",
                "params": {
                    "threadId": "thread-1", "turnId": "turn-1",
                    "tokenUsage": {
                        "total": {"inputTokens": 800, "outputTokens": 40},
                        "modelContextWindow": 200000
                    }
                }
            }),
            &mut on_phase,
        );

        assert_eq!(
            phases
                .iter()
                .filter(|p| matches!(p, TurnPhase::StatsSnapshot { .. }))
                .count(),
            1,
            "the tokenUsage boundary still emits a snapshot"
        );
        assert_eq!(
            pump.settle_stats(),
            None,
            "no `last` -> no step -> no stats"
        );
        assert!(pump.settle_usage().is_some(), "total still latches usage");
    }
}
