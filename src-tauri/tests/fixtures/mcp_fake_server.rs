//! MCP fake server fixture (issue #301 slice C-gw).
//!
//! Minimal stdio MCP server for the gateway aggregation / routing integration
//! tests. Declared as a `[[bin]]` in Cargo.toml; integration tests resolve its
//! path via `env!("CARGO_BIN_EXE_mcp-fake-server")` and spawn it as a configured
//! `McpServerConfig`. Speaks the MCP stdio newline-delimited JSON-RPC subset
//! the gateway's rmcp stdio client drives (legacy protocol fallback unless
//! `FAKE_MODERN=1` answers `server/discover` with 2026-07-28):
//! - `server/discover` -> method-not-found error for the legacy handshake
//!   (or a modern DiscoverResult with `FAKE_MODERN=1`).
//! - `initialize` -> an `InitializeResult` advertising protocolVersion
//!   `2024-11-05`.
//! - `tools/list` -> a fixed three-tool table (`echo`, `add`, `echo_env`).
//! - `tools/call` -> the result content; `add` sums `a + b`, `echo` echoes the
//!   `message` argument, `echo_env` reflects a child-process env var's value
//!   (so the secret-injection integration test can verify a `keychain_env_keys`
//!   value reached the spawn, ADR-0029). The gateway strips the `mcp__<slug>__`
//!   prefix before routing, so this server only ever sees its native tool name
//!   -- a leaked namespaced name in the call would surface as the `_` fallback.
//!
//! Pure `serde_json` (no `toptopduck_lib` import) so the fixture stays
//! self-contained; the MCP wire shape is plain JSON-RPC over newline-delimited
//! frames, no shared types needed (mirrors the ACP bridge's transport-only
//! stance). A blank or malformed line is skipped -- the gateway's framing
//! already rejects malformed frames upstream, this just keeps the fixture
//! tolerant of stray whitespace.
//!
//! Deadline fixture (issue #889): with `FAKE_HANG_ON_CALL=1` in the child
//! env the server answers `initialize` + `tools/list` normally but swallows
//! every `tools/call` -- read and discarded, never answered -- so the
//! client's blocking read parks until the per-call deadline (or a kill)
//! fires. `FAKE_HANG_ON_LIST=1` swallows `tools/list` instead (initialize
//! answered): the same connect-phase budget, but the park lands after the
//! handshake -- the tools/list half of the connect deadline. The sibling
//! `mcp-hang-server` fixture covers the never-responds-at-all shape for the
//! connect deadline.
//!
//! Server-death fixture (issue #889 review): `FAKE_DIE_AFTER_CALL=1` answers
//! ONE `tools/call` normally and then exits -- the client's next read hits
//! EOF (`ServerClosed`), the shape the aggregator's dead latch exists to
//! normalize.
//!
//! Pagination-cap fixture (issue #900): `FAKE_CURSOR_LOOP=1` answers
//! `tools/list` with one tool plus a `nextCursor` on EVERY page, so the
//! client's traversal can never complete -- the page-cap shape.
//!
//! Process-tree fixture (#1872 review): with `FAKE_ORPHAN_PID_FILE=<path>`
//! in the child env the server spawns a grandchild (this binary re-entered
//! under `FAKE_GRANDCHILD=1`, a plain 30 s sleep) and writes its pid to the
//! path before serving -- the drop-teardown test proves the client's Drop
//! (the rmcp session cancellation) takes the whole tree down.

use std::io::{self, BufRead, BufReader, Write};

use serde_json::{json, Value};

fn main() {
    // The spawned-orphan mode (see the header doc): no JSON-RPC loop, just
    // outlive the parent so the process-tree kill has something to reach.
    if std::env::var("FAKE_GRANDCHILD").ok().as_deref() == Some("1") {
        std::thread::sleep(std::time::Duration::from_secs(30));
        return;
    }
    let modern = std::env::var("FAKE_MODERN").ok().as_deref() == Some("1");
    let hang_on_call = std::env::var("FAKE_HANG_ON_CALL").ok().as_deref() == Some("1");
    let hang_on_list = std::env::var("FAKE_HANG_ON_LIST").ok().as_deref() == Some("1");
    let die_after_call = std::env::var("FAKE_DIE_AFTER_CALL").ok().as_deref() == Some("1");
    let cursor_loop = std::env::var("FAKE_CURSOR_LOOP").ok().as_deref() == Some("1");
    let flood_tools = std::env::var("FAKE_FLOOD_TOOLS").ok().as_deref() == Some("1");
    let dup_tools = std::env::var("FAKE_DUP_TOOLS").ok().as_deref() == Some("1");
    let bad_cursor = std::env::var("FAKE_BAD_CURSOR").ok().as_deref() == Some("1");
    // Spawn the grandchild before serving so the pid file is published
    // ahead of the handshake (the drop-teardown fixture contract).
    if let Ok(path) = std::env::var("FAKE_ORPHAN_PID_FILE") {
        if let Ok(child) = std::process::Command::new(std::env::current_exe().expect("fixture exe"))
            .env("FAKE_GRANDCHILD", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            let _ = std::fs::write(&path, child.id().to_string());
        }
    }
    let mut flood_page: u32 = 0;
    let mut out = io::stdout();
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break, // stdin closed (gateway dropped the client)
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = line.trim_end_matches(['\n', '\r']);
        if trimmed.is_empty() {
            continue;
        }
        let v: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let id = v.get("id").cloned();
        let method = v.get("method").and_then(Value::as_str);
        let resp = match method {
            // rmcp Auto lifecycle probes `server/discover` first: a legacy
            // server answers with a correlated JSON-RPC error (method not
            // found), which triggers the initialize fallback. FAKE_MODERN=1
            // answers the modern discovery result instead.
            Some("server/discover") => {
                if modern {
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "resultType": "complete",
                            "supportedVersions": ["2026-07-28"],
                            "capabilities": {},
                            "ttlMs": 0,
                            "cacheScope": "private"
                        }
                    }))
                } else {
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32601, "message": "Method not found"}
                    }))
                }
            }
            Some("initialize") => Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "serverInfo": {"name": "mcp-fake-server", "version": "0.0.0"}
                }
            })),
            Some("tools/list") => {
                if hang_on_list {
                    // Deadline fixture (issue #889): initialize answered,
                    // the listing swallows -- the client parks on the read
                    // inside the same connect-phase budget.
                    None
                } else if cursor_loop {
                    // Pagination-cap fixture (issue #900): every page returns
                    // one tool and a fresh cursor -- the traversal can never
                    // end, so the client's page cap must trip and the connect
                    // path must record the guardrail error as this server's
                    // failure reason (no silently-partial catalog).
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                {"name": "loop", "description": "endless pagination",
                                 "inputSchema": {"type": "object"}}
                            ],
                            "nextCursor": "more"
                        }
                    }))
                } else if flood_tools {
                    // Tool-cap fixture (issue #900): unique tools on every
                    // page with a cursor outstanding -- the folded tool count
                    // crosses TOOLS_LIST_TOOL_CAP long before the page cap.
                    flood_page += 1;
                    let tools: Vec<Value> = (0..300)
                        .map(|i| {
                            json!({"name": format!("t{flood_page}_{i}"),
                                   "description": "flood",
                                   "inputSchema": {"type": "object"}})
                        })
                        .collect();
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {"tools": tools, "nextCursor": "more"}
                    }))
                } else if bad_cursor {
                    // Protocol violation: a non-string nextCursor must fail
                    // the traversal, not truncate silently.
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                {"name": "echo", "description": "echo",
                                 "inputSchema": {"type": "object"}}
                            ],
                            "nextCursor": 123
                        }
                    }))
                } else if dup_tools {
                    // Dedup fixture (issue #900): a repeated tool name on one
                    // page keeps the first-seen entry only.
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                {"name": "echo", "description": "first echo",
                                 "inputSchema": {"type": "object"}},
                                {"name": "echo", "description": "second echo",
                                 "inputSchema": {"type": "object"}},
                                {"name": "add", "description": "sum a and b",
                                 "inputSchema": {"type": "object"}}
                            ]
                        }
                    }))
                } else {
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                {"name": "echo", "description": "echo the message field",
                                 "inputSchema": {"type": "object"}},
                                {"name": "add", "description": "sum a and b",
                                 "inputSchema": {"type": "object",
                                                 "properties": {"a": {"type": "integer"},
                                                                "b": {"type": "integer"}},
                                                 "required": ["a", "b"]}},
                                {"name": "echo_env", "description": "reflect a child env var",
                                 "inputSchema": {"type": "object"}}
                            ]
                        }
                    }))
                }
            }
            Some("tools/call") => {
                if hang_on_call {
                    // Deadline fixture (issue #889): swallow the request,
                    // never respond -- the client parks on the read.
                    None
                } else {
                    let resp = call_response(id, &v);
                    if die_after_call {
                        // Server-death fixture (issue #889 review): answer
                        // ONE call, then exit -- the next client read hits
                        // EOF (ServerClosed), the dead-latch shape.
                        write_msg(&mut out, &resp);
                        break;
                    }
                    Some(resp)
                }
            }
            _ => None,
        };
        if let Some(r) = resp {
            write_msg(&mut out, &r);
        }
    }
}

/// Build the `tools/call` result. `add` sums the integer `a` + `b` args;
/// `echo_env` reflects the child process's env var named by the `key` arg
/// (returns `<unset>` when absent, so the secret-injection test can distinguish
/// "not injected" from an empty value); any other tool name (including the
/// `echo` fixture + the `_` fallback if a namespaced name ever leaked through)
/// echoes the `message` string arg.
fn call_response(id: Option<Value>, req: &Value) -> Value {
    let params = req.get("params");
    let name = params
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let args = params
        .and_then(|p| p.get("arguments"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut structured = None;
    let text = match name {
        "add" => {
            let a = args.get("a").and_then(Value::as_i64).unwrap_or(0);
            let b = args.get("b").and_then(Value::as_i64).unwrap_or(0);
            structured = Some(json!({"sum": a + b}));
            format!("{}", a + b)
        }
        "echo_env" => {
            let key = args.get("key").and_then(Value::as_str).unwrap_or("");
            std::env::var(key).unwrap_or_else(|_| "<unset>".into())
        }
        _ => {
            let msg = args.get("message").and_then(Value::as_str).unwrap_or("");
            format!("Echo: {msg}")
        }
    };
    let mut result = json!({
        "content": [{"type": "text", "text": text}],
        "isError": false
    });
    if let Some(structured) = structured {
        result["structuredContent"] = structured;
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

/// Write one newline-delimited JSON-RPC frame (the MCP stdio wire form).
fn write_msg(out: &mut impl Write, msg: &Value) {
    let _ = serde_json::to_writer(&mut *out, msg);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}
