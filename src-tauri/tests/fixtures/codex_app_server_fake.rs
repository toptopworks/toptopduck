//! Codex app-server fake fixture (ADR-0096 D2, issue #535).
//!
//! A minimal binary that speaks the codex `app-server` JSON-RPC-over-stdio
//! subset (newline-delimited, WITHOUT the `jsonrpc` field -- the app-server
//! neither sends nor expects it) so the diagnostic probe's `model/list`
//! catalog read and the ADR-0162 turn driver's protocol surface can be
//! exercised end-to-end in CI without the real codex install.
//! Declared as a `[[bin]]` in `Cargo.toml`; integration tests resolve
//! its path via `env!("CARGO_BIN_EXE_codex-app-server-fake")` and pick the
//! scripted behavior via the `CODEX_APP_SERVER_SCENARIO` env var.
//!
//! Three server rules are enforced unconditionally (measured against
//! codex-cli 0.147.0): every request must carry a non-null `params` field
//! (an object even when the method takes no arguments; the server reports a
//! null the same as an absent field), nothing is served before an
//! `initialize` handshake completes, and the handshake must carry a non-null
//! `clientInfo`. These pin the wire contract the real server enforces, so a
//! request-shape regression fails CI instead of degrading against the real
//! CLI.
//!
//! Pure serde_json -- no lib import -- so the fixture stays self-contained.

use std::io::{BufRead, BufReader, Write};
use std::thread;

/// Heartbeat interval for the `catalog_silent` scenario: the probe cleanup
/// test polls the trace file and asserts the beats stop after the probe kills
/// this process.
const HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// Append one trace line to the file named by `CODEX_APP_SERVER_TRACE_FILE`
/// (when set). A no-op when absent.
fn trace_line(line: &str) {
    let Some(path) = std::env::var_os("CODEX_APP_SERVER_TRACE_FILE") else {
        return;
    };
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Append a heartbeat line every [`HEARTBEAT_INTERVAL`] until the process
/// dies -- the same liveness signal as the ACP fixture's `handshake_silent`.
fn spawn_heartbeat() {
    thread::spawn(|| loop {
        trace_line("heartbeat");
        thread::sleep(HEARTBEAT_INTERVAL);
    });
}

/// One model entry on the wire (camelCase, the subset the probe reads).
fn model(
    id: &str,
    display_name: &str,
    is_default: bool,
    default_effort: &str,
    efforts: &[(&str, &str)],
) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "model": id,
        "displayName": display_name,
        "description": "fake",
        "hidden": false,
        "isDefault": is_default,
        "defaultReasoningEffort": default_effort,
        "supportedReasoningEfforts": efforts
            .iter()
            .map(|(effort, desc)| serde_json::json!({ "reasoningEffort": effort, "description": desc }))
            .collect::<Vec<_>>(),
    })
}

/// The default model (ordered efforts: low -> medium -> high).
fn model_codex() -> serde_json::Value {
    model(
        "gpt-5.2-codex",
        "GPT-5.2 Codex",
        true,
        "medium",
        &[
            ("low", "fast"),
            ("medium", "balanced"),
            ("high", "thorough"),
        ],
    )
}

/// A second model with a single effort (never the default).
fn model_mini() -> serde_json::Value {
    model(
        "gpt-5.1-codex-mini",
        "GPT-5.1 Codex Mini",
        false,
        "low",
        &[("low", "fast")],
    )
}

/// Every known scenario name (issue #543): an unknown `CODEX_APP_SERVER_SCENARIO`
/// fails fast with a non-zero exit instead of silently falling into the
/// success path (a mistyped failure scenario would otherwise produce
/// confusing green tests).
const SCENARIOS: &[&str] = &[
    "catalog_success",
    "catalog_silent",
    "catalog_error",
    "catalog_crash",
    "catalog_malformed",
    "catalog_chatty",
    "catalog_paginated",
    "catalog_garbage",
    "catalog_cursor_loop",
    "catalog_dup_ids",
    "catalog_error_chatty",
    "catalog_init_error",
    "turn_text_reply",
    "turn_usage",
    "turn_usage_no_window",
    "turn_usage_regression",
    "turn_tool_call",
    "turn_failed_command",
    "turn_slow_exec",
    "turn_mcp_tool_call",
    "turn_mcp_tool_call_failed",
    "turn_round_prose",
    "turn_mcp_rounds",
    "turn_failed",
    "turn_interrupted",
    "turn_thread_start_error",
    "turn_turn_start_error",
    "turn_server_request",
    "turn_crash",
    "turn_empty_stdout",
    "turn_cancel_with_prose",
    "turn_overlong_line",
    "turn_no_stdin_hold",
    "turn_die_before_stdin",
];

fn main() {
    let scenario =
        std::env::var("CODEX_APP_SERVER_SCENARIO").unwrap_or_else(|_| "catalog_success".into());
    let argv: Vec<String> = std::env::args().skip(1).collect();
    trace_line(&format!("CODEX_FAKE_ARGV={}", argv.join(" ")));
    if !SCENARIOS.contains(&scenario.as_str()) {
        eprintln!(
            "codex-fake: unknown scenario `{scenario}` (known: {})",
            SCENARIOS.join(", ")
        );
        std::process::exit(1);
    }
    // The silent scenario must still be observably alive (its whole point is
    // to hang past the probe's wall-clock timeout).
    if scenario == "catalog_silent" {
        spawn_heartbeat();
    }

    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut out = std::io::stdout();
    let mut line = String::new();
    // Server-side protocol state: set by a completed `initialize` handshake.
    // Everything before it is refused (the real 0.147.0 server's rule).
    let mut initialized = false;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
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
        let id = v.get("id").cloned().unwrap_or(serde_json::Value::Null);

        // Rule 1 (every request): `params` must be present and non-null --
        // an object even for no-argument methods. The real server reports a
        // null the same as an absent field.
        if method.is_some() && !v.get("params").is_some_and(|p| !p.is_null()) {
            respond(
                &mut out,
                &serde_json::json!({
                    "id": id,
                    "error": { "code": -32600, "message": "Invalid request: missing field `params`" }
                }),
            );
            continue;
        }

        // Rule 3: the handshake must carry a non-null `clientInfo` -- the
        // real server rejects the handshake without it (`missing field
        // clientInfo`), which would degrade every probe.
        if method == Some("initialize")
            && !v
                .get("params")
                .and_then(|p| p.get("clientInfo"))
                .is_some_and(|c| !c.is_null())
        {
            respond(
                &mut out,
                &serde_json::json!({
                    "id": id,
                    "error": { "code": -32600, "message": "Invalid request: missing field `clientInfo`" }
                }),
            );
            continue;
        }

        // The handshake (rule 2): answers with a minimal result (the probe
        // reads none of its fields). `catalog_init_error` degrades instead --
        // the probe must surface the refusal, not fold an empty catalog.
        match (scenario.as_str(), method) {
            ("catalog_init_error", Some("initialize")) => {
                respond(
                    &mut out,
                    &serde_json::json!({
                        "id": id,
                        "error": { "code": -32000, "message": "auth required: run `codex login`" }
                    }),
                );
                // One request, one response: the failed handshake must not
                // also hit the rule-2 gate below (the real server answers
                // exactly once).
                continue;
            }
            (_, Some("initialize")) => {
                initialized = true;
                respond(
                    &mut out,
                    &json_result(
                        id.clone(),
                        serde_json::json!({ "userAgent": "codex-fake/0.0.0", "codexHome": "/tmp" }),
                    ),
                );
            }
            _ => {}
        }
        // Rule 2 (gated): nothing is served before `initialize` completes.
        if !initialized {
            if method.is_some() && v.get("id").is_some() {
                respond(
                    &mut out,
                    &serde_json::json!({
                        "id": id,
                        "error": { "code": -32600, "message": "Not initialized" }
                    }),
                );
            }
            continue;
        }

        // ADR-0162 turn-driver scenarios: thread/start and turn/start share
        // the same app-server wire the probe speaks.
        if scenario.starts_with("turn_") {
            trace_line(&format!("CODEX_FAKE_REQUEST={trimmed}"));
            match method {
                Some("thread/start") => {
                    if scenario == "turn_thread_start_error" {
                        respond(
                            &mut out,
                            &serde_json::json!({
                                "id": id,
                                "error": { "code": -32000, "message": "thread start refused" }
                            }),
                        );
                        let _ = out.flush();
                        continue;
                    }
                    let model = v
                        .get("params")
                        .and_then(|p| p.get("model"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("gpt-5.2-codex");
                    respond(
                        &mut out,
                        &json_result(
                            id,
                            serde_json::json!({
                                "thread": { "id": THREAD_ID },
                                "model": model
                            }),
                        ),
                    );
                    let _ = out.flush();
                    if scenario == "turn_no_stdin_hold" {
                        // Never drain the oversized turn/start line: the
                        // driver's cancel/watchdog-aware writer must break
                        // the blocked pipe write.
                        std::thread::sleep(std::time::Duration::from_secs(30));
                    } else if scenario == "turn_die_before_stdin" {
                        // Exit before reading turn/start: the oversized write
                        // fails on the broken pipe.
                        std::process::exit(0);
                    }
                    continue;
                }
                Some("turn/start") => {
                    if scenario == "turn_turn_start_error" {
                        respond(
                            &mut out,
                            &serde_json::json!({
                                "id": id,
                                "error": { "code": -32000, "message": "turn start refused" }
                            }),
                        );
                        let _ = out.flush();
                        continue;
                    }
                    respond(
                        &mut out,
                        &json_result(
                            id,
                            serde_json::json!({
                                "turn": { "id": TURN_ID, "status": "inProgress" }
                            }),
                        ),
                    );
                    let _ = out.flush();
                    emit_turn_script(&scenario, &mut out, &mut reader);
                    let _ = out.flush();
                    continue;
                }
                _ => {}
            }
            let _ = out.flush();
            continue;
        }

        match (scenario.as_str(), method) {
            // A CLI that answers model/list with a JSON-RPC error (old codex
            // without the RPC / not logged in) -> the probe degrades.
            ("catalog_error", Some("model/list")) => {
                respond(
                    &mut out,
                    &serde_json::json!({
                        "id": id,
                        "error": { "code": -32601, "message": "method not found: model/list" }
                    }),
                );
            }
            // A CLI that starts but never answers -> the probe's wall clock.
            ("catalog_silent", Some("model/list")) => {}
            // A CLI that exits immediately on model/list -> stdout EOF. Prints
            // a stderr diagnosis first (issue #542): the EOF detail carries
            // the tail.
            ("catalog_crash", Some("model/list")) => {
                eprintln!("codex-fake: auth flow failed: run `codex login`");
                let _ = out.flush();
                std::process::exit(0);
            }
            // `catalog_malformed` + `catalog_chatty` (issue #540): the
            // former answers with the right id but an envelope that fails
            // to deserialize (`error.message` of the wrong type -- `result`
            // is an untyped `Value`, so the envelope is the only place a
            // parse can fail); the latter precedes the real response with
            // two stray lines -- a notification (carries a method field)
            // and a response with an unrelated id -- which the round-trip
            // must drop (not an error) before completing.
            ("catalog_malformed", Some("model/list")) => {
                respond(
                    &mut out,
                    &serde_json::json!({ "id": id, "error": { "code": -1, "message": 42 } }),
                );
            }
            ("catalog_chatty", Some("model/list")) => {
                eprintln!("codex-fake: chatty but healthy");
                respond(
                    &mut out,
                    &serde_json::json!({ "method": "progress", "params": {} }),
                );
                respond(&mut out, &serde_json::json!({ "id": 999, "result": {} }));
                respond(
                    &mut out,
                    &json_result(id, serde_json::json!({ "data": [], "nextCursor": null })),
                );
            }
            // A raw non-JSON garbage line ahead of the catalog response (issue
            // #543): unlike `catalog_chatty` (legal-JSON strays), the line is
            // not even parseable -- the shared loop must skip it and still
            // deliver the catalog.
            ("catalog_garbage", Some("model/list")) => {
                let _ = writeln!(out, "\u{1}[31m DEBUG banner not json \u{1}[0m");
                let _ = out.flush();
                respond(
                    &mut out,
                    &json_result(
                        id,
                        serde_json::json!({ "data": [model_mini()], "nextCursor": null }),
                    ),
                );
                // The handshake's success side never appends a tail (only
                // failure details do), so the fixture's chatty-but-alive
                // stderr proves the append stays OFF this path.
                eprintln!("codex-fake: chatty but healthy");
            }
            // A cursor that always repeats itself (issue #543): every page
            // re-offers the same nextCursor, so only the wall clock ends the
            // traversal. The query must surface Timeout, never hang.
            ("catalog_cursor_loop", Some("model/list")) => {
                respond(
                    &mut out,
                    &json_result(
                        id,
                        serde_json::json!({ "data": [], "nextCursor": "loop-forever" }),
                    ),
                );
            }
            // Cross-page duplicate ids (issue #543): page 1 has the codex
            // model, page 2 repeats it (with a divergent display name) plus a
            // new model. The catalog dedupes by id, first sight wins.
            ("catalog_dup_ids", Some("model/list")) => {
                let has_cursor = v
                    .get("params")
                    .and_then(|p| p.get("cursor"))
                    .and_then(serde_json::Value::as_str)
                    .is_some();
                if has_cursor {
                    respond(
                        &mut out,
                        &json_result(
                            id,
                            serde_json::json!({
                                "data": [
                                    model("gpt-5.2-codex", "DIVERGENT SECOND SIGHT", false, "high", &[("high", "thorough")]),
                                    model_mini()
                                ],
                                "nextCursor": null
                            }),
                        ),
                    );
                } else {
                    respond(
                        &mut out,
                        &json_result(
                            id,
                            serde_json::json!({
                                "data": [model_codex()],
                                "nextCursor": "page2"
                            }),
                        ),
                    );
                }
            }
            // An RPC error with a chatty-but-alive process (issue #543): the
            // degraded `Unavailable` detail must carry the stderr diagnosis
            // too (the not-logged-in shape: the CLI keeps running and prints
            // its auth guidance on stderr).
            ("catalog_error_chatty", Some("model/list")) => {
                eprintln!("codex-fake: please run `codex login` before listing models");
                respond(
                    &mut out,
                    &serde_json::json!({
                        "id": id,
                        "error": { "code": -32000, "message": "auth required" }
                    }),
                );
            }
            // Paginated: page 1 carries nextCursor, page 2 ends the list. The
            // probe must follow the cursor and fold both pages.
            ("catalog_paginated", Some("model/list")) => {
                let has_cursor = v
                    .get("params")
                    .and_then(|p| p.get("cursor"))
                    .and_then(serde_json::Value::as_str)
                    .is_some();
                if has_cursor {
                    respond(
                        &mut out,
                        &json_result(
                            id,
                            serde_json::json!({ "data": [model_mini()], "nextCursor": null }),
                        ),
                    );
                } else {
                    respond(
                        &mut out,
                        &json_result(
                            id,
                            serde_json::json!({ "data": [model_codex()], "nextCursor": "page2" }),
                        ),
                    );
                }
            }
            // Single-page success (the default): both models in one page.
            (_, Some("model/list")) => {
                respond(
                    &mut out,
                    &json_result(
                        id,
                        serde_json::json!({
                            "data": [model_codex(), model_mini()],
                            "nextCursor": null
                        }),
                    ),
                );
            }
            _ => {}
        }
        let _ = out.flush();
    }
}

const THREAD_ID: &str = "01aa-fixture-thread-id";
const TURN_ID: &str = "turn-fixture-1";

fn breakdown(
    input: u64,
    cached: u64,
    cache_write: u64,
    output: u64,
    reasoning: u64,
) -> serde_json::Value {
    serde_json::json!({
        "totalTokens": input + output,
        "inputTokens": input,
        "cachedInputTokens": cached,
        "cacheWriteInputTokens": cache_write,
        "outputTokens": output,
        "reasoningOutputTokens": reasoning,
    })
}

fn item_started(out: &mut std::io::Stdout, item: &serde_json::Value) {
    respond(
        out,
        &serde_json::json!({
            "method": "item/started",
            "params": { "threadId": THREAD_ID, "turnId": TURN_ID, "item": item }
        }),
    );
}

fn item_completed(out: &mut std::io::Stdout, item: &serde_json::Value) {
    respond(
        out,
        &serde_json::json!({
            "method": "item/completed",
            "params": {
                "threadId": THREAD_ID, "turnId": TURN_ID, "item": item,
                "completedAtMs": 1
            }
        }),
    );
}

fn agent_message(id: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id, "type": "agentMessage", "text": text,
        "phase": null, "moderation": null, "memoryCitation": null,
        "delivery": null, "questions": null
    })
}

fn reasoning_item(id: &str, summary: &[&str]) -> serde_json::Value {
    serde_json::json!({
        "id": id, "type": "reasoning",
        "summary": summary, "content": []
    })
}

fn command_item(
    id: &str,
    command: &str,
    status: &str,
    exit_code: Option<i64>,
) -> serde_json::Value {
    serde_json::json!({
        "id": id, "type": "commandExecution", "command": command,
        "cwd": ".", "processId": null, "source": "agent",
        "status": status, "commandActions": [], "aggregatedOutput": "",
        "exitCode": exit_code, "durationMs": 1, "pluginId": null, "scriptPath": null
    })
}

fn mcp_item(
    id: &str,
    tool: &str,
    arguments: serde_json::Value,
    status: &str,
    error: Option<&str>,
) -> serde_json::Value {
    let mut item = serde_json::json!({
        "id": id, "type": "mcpToolCall",
        "server": "toptopduck-gateway", "environmentId": null,
        "tool": tool, "status": status, "arguments": arguments,
        "appContext": null, "mcpAppUi": null, "pluginId": null,
        "readOnlyHint": null, "result": null, "error": null, "durationMs": 1
    });
    if let Some(error) = error {
        item["error"] = serde_json::json!({"message": error});
    }
    item
}

fn token_usage(
    out: &mut std::io::Stdout,
    total: serde_json::Value,
    last: serde_json::Value,
    window: serde_json::Value,
) {
    respond(
        out,
        &serde_json::json!({
            "method": "thread/tokenUsage/updated",
            "params": {
                "threadId": THREAD_ID, "turnId": TURN_ID,
                "tokenUsage": { "total": total, "last": last, "modelContextWindow": window }
            }
        }),
    );
}

fn turn_completed(out: &mut std::io::Stdout, status: &str, error: Option<&str>) {
    let mut turn = serde_json::json!({
        "id": TURN_ID, "status": status, "error": null,
        "items": [], "rootTurnId": null, "clientTurnId": null,
        "itemsView": "full", "startedAt": 1, "completedAt": 2, "durationMs": 1
    });
    if let Some(message) = error {
        turn["error"] = serde_json::json!({
            "message": message, "codexErrorInfo": null,
            "additionalDetails": null, "misalignment": null
        });
    }
    respond(
        out,
        &serde_json::json!({
            "method": "turn/completed",
            "params": { "threadId": THREAD_ID, "turn": turn }
        }),
    );
}

fn emit_turn_script<R: BufRead>(scenario: &str, out: &mut std::io::Stdout, reader: &mut R) {
    // The interrupted status lands with partial artifacts already folded:
    // one completed command call plus trailing prose, so the driver's
    // Cancelled landing can be asserted against a surviving trace.
    if scenario == "turn_interrupted" {
        item_completed(
            out,
            &command_item("item_1", "explore SELECT 1", "completed", Some(0)),
        );
        item_completed(out, &agent_message("item_2", "partial answer"));
        turn_completed(out, "interrupted", None);
        return;
    }
    match scenario {
        "turn_text_reply" => {
            item_completed(out, &reasoning_item("item_0", &["thinking..."]));
            item_completed(out, &agent_message("item_1", "the answer is 42"));
            turn_completed(out, "completed", None);
        }
        "turn_usage" => {
            item_completed(out, &agent_message("item_0", "the answer is 42"));
            token_usage(
                out,
                breakdown(1000, 900, 0, 2, 0),
                breakdown(1000, 900, 0, 2, 0),
                serde_json::json!(200000),
            );
            token_usage(
                out,
                breakdown(20552, 3840, 12, 5, 0),
                breakdown(8000, 3000, 0, 20, 3),
                serde_json::json!(200000),
            );
            turn_completed(out, "completed", None);
        }
        "turn_usage_no_window" => {
            item_completed(out, &agent_message("item_0", "ok"));
            token_usage(
                out,
                breakdown(500, 0, 0, 10, 0),
                breakdown(300, 0, 0, 15, 0),
                serde_json::Value::Null,
            );
            turn_completed(out, "completed", None);
        }
        "turn_usage_regression" => {
            item_completed(out, &agent_message("item_0", "ok"));
            token_usage(
                out,
                breakdown(1000, 0, 0, 10, 0),
                breakdown(400, 0, 0, 10, 0),
                serde_json::json!(200000),
            );
            token_usage(
                out,
                breakdown(500, 0, 0, 5, 0),
                breakdown(450, 0, 0, 10, 0),
                serde_json::json!(200000),
            );
            turn_completed(out, "completed", None);
        }
        "turn_tool_call" => {
            item_started(
                out,
                &command_item("item_1", "explore SELECT 1", "inProgress", None),
            );
            item_completed(
                out,
                &command_item("item_1", "explore SELECT 1", "completed", Some(0)),
            );
            item_completed(out, &agent_message("item_2", "found 3 rows"));
            turn_completed(out, "completed", None);
        }
        "turn_failed_command" => {
            item_started(out, &command_item("item_1", "false", "inProgress", None));
            item_completed(out, &command_item("item_1", "false", "failed", Some(7)));
            item_completed(out, &agent_message("item_2", "the command failed"));
            turn_completed(out, "completed", None);
        }
        "turn_slow_exec" => {
            item_started(
                out,
                &command_item("item_1", "explore SELECT 1", "inProgress", None),
            );
            std::thread::sleep(std::time::Duration::from_millis(4000));
            item_completed(
                out,
                &command_item("item_1", "explore SELECT 1", "completed", Some(0)),
            );
            item_completed(out, &agent_message("item_2", "found 3 rows"));
            turn_completed(out, "completed", None);
        }
        "turn_mcp_tool_call" => {
            item_completed(
                out,
                &mcp_item(
                    "item_1",
                    "convert",
                    serde_json::json!({"input": "a.csv"}),
                    "completed",
                    None,
                ),
            );
            item_completed(
                out,
                &mcp_item(
                    "item_2",
                    "mcp__duckdb__query_snapshot",
                    serde_json::json!({"sql": "SELECT 1"}),
                    "completed",
                    None,
                ),
            );
            item_completed(out, &agent_message("item_3", "converted 2 rows"));
            turn_completed(out, "completed", None);
        }
        "turn_mcp_tool_call_failed" => {
            item_completed(
                out,
                &mcp_item(
                    "item_1",
                    "convert",
                    serde_json::json!({"input": "b.csv"}),
                    "failed",
                    Some("converter crashed"),
                ),
            );
            item_completed(out, &agent_message("item_2", "the call failed"));
            turn_completed(out, "completed", None);
        }
        "turn_round_prose" => {
            item_completed(out, &agent_message("item_1", "checking the table"));
            item_completed(
                out,
                &command_item("item_2", "explore SELECT 1", "completed", Some(0)),
            );
            item_completed(out, &agent_message("item_3", "verifying the count"));
            item_completed(
                out,
                &command_item("item_4", "explore SELECT COUNT(*)", "completed", Some(0)),
            );
            item_completed(out, &agent_message("item_5", "the answer is 42"));
            turn_completed(out, "completed", None);
        }
        "turn_mcp_rounds" => {
            item_completed(out, &reasoning_item("item_0", &["plan the calls"]));
            item_completed(out, &agent_message("item_1", "checking the table"));
            item_completed(
                out,
                &mcp_item(
                    "item_2",
                    "convert",
                    serde_json::json!({"input": "a.csv"}),
                    "completed",
                    None,
                ),
            );
            item_completed(out, &agent_message("item_3", "verifying the count"));
            item_completed(
                out,
                &mcp_item(
                    "item_4",
                    "mcp__duckdb__query_snapshot",
                    serde_json::json!({"sql": "SELECT 1"}),
                    "completed",
                    None,
                ),
            );
            item_completed(
                out,
                &mcp_item(
                    "item_5",
                    "mcp_invoke",
                    serde_json::json!({"tool": "mcp__duckdb__snapshot_extra"}),
                    "completed",
                    None,
                ),
            );
            item_completed(out, &agent_message("item_6", "the answer is 42"));
            turn_completed(out, "completed", None);
        }
        "turn_failed" => {
            turn_completed(out, "failed", Some("rate limited"));
        }
        "turn_server_request" => {
            // An unmodelled server request must be rejected, not block the
            // turn; wait for the client's reply before completing.
            respond(
                out,
                &serde_json::json!({
                    "id": 99,
                    "method": "item/commandExecution/requestApproval",
                    "params": { "threadId": THREAD_ID, "turnId": TURN_ID }
                }),
            );
            let _ = out.flush();
            let mut reply = String::new();
            if reader.read_line(&mut reply).is_ok() {
                trace_line(&format!("CODEX_FAKE_SERVER_REPLY={}", reply.trim()));
            }
            item_completed(out, &agent_message("item_1", "continued past request"));
            turn_completed(out, "completed", None);
        }
        "turn_crash" => {
            item_completed(out, &agent_message("item_1", "about to crash"));
            let _ = out.flush();
            std::process::exit(0);
        }
        "turn_empty_stdout" => {
            let _ = out.flush();
            std::process::exit(0);
        }
        "turn_cancel_with_prose" => {
            item_completed(
                out,
                &command_item("item_1", "explore SELECT 1", "completed", Some(0)),
            );
            item_completed(out, &agent_message("item_2", "partial answer"));
            let _ = out.flush();
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
        "turn_overlong_line" => {
            let _ = writeln!(out, "{}", "g".repeat(5 * 1024 * 1024));
            let _ = out.flush();
            item_completed(out, &agent_message("item_1", "still alive"));
            turn_completed(out, "completed", None);
        }
        _ => {}
    }
}

/// Wrap a result payload in a success response envelope (no `jsonrpc` field).
fn json_result(id: serde_json::Value, result: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "id": id, "result": result })
}

/// Write one NDJSON line + flush.
fn respond(out: &mut std::io::Stdout, value: &serde_json::Value) {
    if let Ok(s) = serde_json::to_string(value) {
        let _ = writeln!(out, "{s}");
        let _ = out.flush();
    }
}
