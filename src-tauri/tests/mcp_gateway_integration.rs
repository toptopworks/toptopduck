//! Gateway + fake MCP server end-to-end integration (issue #301 slice C-gw).
//!
//! Spawns the `mcp-fake-server` fixture (a stdio MCP server declared as a
//! `[[bin]]` in Cargo.toml) and drives it through the gateway's per-turn
//! lifecycle: [`McpAggregator::connect_all`] spawns + initializes + lists each
//! server, the merged table is namespaced (`mcp__<slug>__<tool>`), and
//! [`McpAggregator::route`] forwards a `tools/call` to the matching server with
//! the prefix stripped. The aggregator owns the spawned children; dropping it
//! kills them (per-turn lifecycle, issue #301 Q2) -- a leaked child would hold
//! the stdin pipe open and hang the test process at exit, so the tests passing
//! + the process exiting cleanly is the implicit kill-on-drop check.
mod common;

use std::collections::BTreeMap;

use serde_json::{json, Value};

use toptopduck_lib::mcp::aggregator::{McpAggregator, RouteError};
use toptopduck_lib::mcp::client::{connect_transport, ConnectRequest, SecretEnv};
use toptopduck_lib::mcp::config::{McpServerConfig, McpServerId, McpTransport};
use toptopduck_lib::mcp::McpClient;

/// Path to the compiled fake MCP server fixture (Cargo sets this at build time;
/// the `[[bin]]` declaration in Cargo.toml is what makes it available).
const FAKE_BIN: &str = env!("CARGO_BIN_EXE_mcp-fake-server");

/// Path to the compiled paginated MCP server fixture (issue #900): a
/// two-page `tools/list` answer joined by `nextCursor`.
const PAGINATED_BIN: &str = env!("CARGO_BIN_EXE_mcp-paginated-server");

/// Build a stdio `McpServerConfig` pointing at the fake server fixture. No
/// keychain env keys, so `connect_all` injects no secrets -- the keychain read
/// path is exercised by the slice B unit tests, not here.
fn fake_config(id: &str, display: &str) -> McpServerConfig {
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    }
}

/// Build a Streamable HTTP `McpServerConfig` pointing at a test server.
fn http_config(
    id: &str,
    display: &str,
    url: &str,
    headers: BTreeMap<String, String>,
) -> McpServerConfig {
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::Http {
            url: url.into(),
            headers,
        },
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    }
}

/// A two-page `tools/list` fixture config (issue #900): page 1 returns
/// `echo` + `add` with a `nextCursor`, page 2 returns `fetch_page2` -- the
/// tool only a cursor-following client can ever see.
fn paginated_config(id: &str, display: &str) -> McpServerConfig {
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::stdio(PAGINATED_BIN, Vec::new()),
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    }
}

/// A fake-server config that never stops paging (`FAKE_CURSOR_LOOP=1` in the
/// child env): every `tools/list` page returns a tool plus a fresh cursor --
/// the page-cap shape (issue #900).
fn cursor_loop_config(id: &str, display: &str) -> McpServerConfig {
    let mut env = BTreeMap::new();
    env.insert("FAKE_CURSOR_LOOP".to_string(), "1".to_string());
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env,
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    }
}

/// Collect the meta-tool names the aggregator mounts on the tool surface
/// (sorted for assertion stability regardless of definition order).
fn meta_names(agg: &McpAggregator) -> Vec<String> {
    let mut names: Vec<String> = agg
        .meta_tool_definitions()
        .iter()
        .map(|d| d.name.clone())
        .collect();
    names.sort();
    names
}

/// The meta-tool trio as `meta_names` sorts it (invoke < list < search) --
/// the expected mount surface wherever a test asserts the trio (issue #661:
/// the sorted list was inlined at every site).
const META_TRIO: [&str; 3] = ["mcp_invoke", "mcp_list_servers", "mcp_search_tools"];

/// A stdio config whose command does not exist: the connect fails instantly
/// and deterministically (the broken sibling in the mixed-outcome tests).
fn broken_config(id: &str, display: &str) -> McpServerConfig {
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::stdio("/no/such/toptopduck-binary", Vec::new()),
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    }
}

/// The handle cards of a FETCHED catalog, in advertised order (the shared
/// extraction the mount / collision / skip / transport tests assert on).
/// Taking the catalog (not the aggregator) lets a caller that already holds
/// it reuse it instead of re-running the search.
fn catalog_handles(catalog: &Value) -> Vec<String> {
    catalog["tools"]
        .as_array()
        .expect("cards")
        .iter()
        .map(|c| c["tool"].as_str().expect("handle").to_string())
        .collect()
}

#[test]
fn the_factory_keychain_reads_ok_under_the_ci_pin() {
    // The factory's Linux mock pin (issue #730) is invisible to the gateway
    // paths: every keychain read in this suite swallows an Err into a skip
    // (collect_secrets), so the mock and a daemon-less real backend behave
    // identically through connect_all. This probe is the one discriminating
    // read -- the pinned mock answers Ok(None), while the pin dropped on a
    // daemon-less Linux runner faults with Err. On Windows/macOS the real
    // platform keychain answers Ok(None) too, so the probe stays green there.
    assert!(
        common::keychain().get_secret("factory-pin-probe").is_ok(),
        "factory keychain read faulted -- the Linux mock pin is missing and \
         the suite only looks green because its reads swallow the Err"
    );
}

#[test]
fn connect_all_mounts_the_trio_and_discovers_by_handle() {
    let keychain = common::keychain();
    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(&[fake_config("srv-1", "FakeMCP")], &keychain);

    // The external surface is the fixed trio (ADR-0105) -- no per-tool
    // flattened advertisement. (meta_names sorts: invoke < list < search.)
    assert_eq!(
        meta_names(&agg),
        META_TRIO.to_vec(),
        "meta-tool trio mounted"
    );

    // An empty query returns the whole catalog; each card's `tool` field is
    // the handle. display "FakeMCP" slugifies to "fakemcp".
    let catalog = agg.search_catalog("");
    let handles = catalog_handles(&catalog);
    assert_eq!(
        handles,
        vec![
            "mcp__fakemcp__echo",
            "mcp__fakemcp__add",
            "mcp__fakemcp__echo_env"
        ],
        "empty query returns the full catalog in advertised order"
    );
    assert_eq!(catalog["total_matched"], 3);
    let card = &catalog["tools"][1];
    assert_eq!(card["server"], "FakeMCP", "card names the display name");
    // The card carries the server's OWN schema verbatim (issue #661: the
    // fake's `add` schema is non-trivial). Full-schema equality (issue #663
    // review: the previous two-field probe let a re-wrap that adds a field
    // while preserving the probe pair pass).
    assert_eq!(
        card["inputSchema"],
        json!({"type": "object",
               "properties": {"a": {"type": "integer"},
                              "b": {"type": "integer"}},
               "required": ["a", "b"]}),
        "card carries the server's schema verbatim, field for field"
    );

    // The manifest names the connected server with its outcome, mirroring
    // the returned ConnectResult from the one typed outcome (issue #661).
    let listing = agg.server_listing();
    assert_eq!(listing["servers"][0]["server"], "FakeMCP");
    assert_eq!(listing["servers"][0]["connected"], true);
    assert_eq!(listing["servers"][0]["tool_count"], results[0].tool_count);
    assert_eq!(results[0].tool_count, 3);

    // Invoke resolution: a catalog handle passes, a wrong slug fails naming
    // the handle (ADR-0105 Decision 4).
    assert!(agg
        .resolve_invoke(&json!({"tool": "mcp__fakemcp__add"}))
        .is_ok());
    let err = agg
        .resolve_invoke(&json!({"tool": "mcp__ghost__echo"}))
        .expect_err("unknown slug");
    assert!(
        err.contains("mcp__ghost__echo"),
        "error names the handle: {err}"
    );

    // Route a namespaced call: the gateway strips the prefix, the server sees
    // its native "add" name, and the result content comes back verbatim.
    let result = agg
        .route("mcp__fakemcp__add", &json!({"a": 2, "b": 3}))
        .expect("route ok");
    let text = result
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");
    assert_eq!(text, "5");

    // Echo verifies the string-arg path + that a second call reuses the same
    // spawned child (id monotonicity exercised inside the client).
    let echo = agg
        .route("mcp__fakemcp__echo", &json!({"message": "hi"}))
        .expect("echo route ok");
    let echo_text = echo
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .expect("echo content");
    assert_eq!(echo_text, "Echo: hi");
}

/// Issue #900: a multi-page server's SECOND page reaches the aggregated
/// catalog -- pre-#900 the client read one page and silently dropped the
/// rest, so `fetch_page2` was unfindable and invokable-nowhere. The full
/// mount surface: Connected result, catalog handles (page-2 tool included,
/// advertised order), invoke resolution, and the manifest.
#[test]
fn connect_all_folds_a_multi_page_server_into_the_catalog() {
    let keychain = common::keychain();
    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(&[paginated_config("srv-pages", "PageMCP")], &keychain);

    assert_eq!(results.len(), 1);
    assert!(results[0].connected, "two pages are a healthy server");
    assert_eq!(results[0].tool_count, 3, "both pages' tools count");

    let catalog = agg.search_catalog("");
    let handles = catalog_handles(&catalog);
    assert_eq!(
        handles,
        vec![
            "mcp__pagemcp__echo",
            "mcp__pagemcp__add",
            "mcp__pagemcp__fetch_page2"
        ],
        "the page-2-only tool is in the catalog, in advertised order"
    );

    // The page-2 tool resolves for invoke too -- it is a first-class catalog
    // citizen, not a search-only ghost.
    assert!(agg
        .resolve_invoke(&json!({"tool": "mcp__pagemcp__fetch_page2"}))
        .is_ok());

    let listing = agg.server_listing();
    assert_eq!(listing["servers"][0]["server"], "PageMCP");
    assert_eq!(listing["servers"][0]["connected"], true);
    assert_eq!(listing["servers"][0]["tool_count"], 3);
}

/// Issue #900: a server that never stops paging trips the page cap; the
/// connect path records it as the server's failure (an explicit
/// `ConnectOutcome::Failed` with the guardrail reason -- no
/// silently-partial catalog) and the manifest carries the outcome.
#[test]
fn connect_all_page_cap_marks_the_server_failed_with_reason() {
    let keychain = common::keychain();
    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(&[cursor_loop_config("srv-loop", "LoopMCP")], &keychain);

    assert_eq!(results.len(), 1);
    assert!(
        !results[0].connected,
        "the cap is a failure, not a truncation"
    );
    let error = results[0].error.as_deref().expect("the failure reason");
    assert!(
        error.contains("LoopMCP"),
        "the reason names the server: {error}"
    );
    assert!(
        error.contains("page cap"),
        "the reason names the tripped dimension: {error}"
    );

    // The manifest (mcp_list_servers) carries the same failure, and the
    // catalog stays empty -- nothing from the looping server was mounted.
    let listing = agg.server_listing();
    assert_eq!(listing["servers"][0]["server"], "LoopMCP");
    assert_eq!(listing["servers"][0]["connected"], false);
    let catalog = agg.search_catalog("");
    let catalog_tools = catalog["tools"].as_array().expect("catalog tools array");
    assert!(
        catalog_tools.is_empty(),
        "no silently-partial catalog: {catalog_tools:?}"
    );
}

/// Issue #900: the tool cap trips when a server keeps paging with unique
/// tools; the manifest names the dimension and no partial catalog mounts.
#[test]
fn connect_all_tool_cap_marks_the_server_failed_with_reason() {
    let mut env = BTreeMap::new();
    env.insert("FAKE_FLOOD_TOOLS".to_string(), "1".to_string());
    let flood = McpServerConfig {
        id: McpServerId("srv-flood".into()),
        display_name: "FloodMCP".into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env,
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    };
    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(&[flood], &common::keychain());
    assert_eq!(results.len(), 1);
    assert!(!results[0].connected);
    let error = results[0].error.as_deref().expect("the failure reason");
    assert!(
        error.contains("FloodMCP") && error.contains("tool cap"),
        "the reason names the server and the tripped dimension: {error}"
    );
    assert!(agg.search_catalog("")["tools"]
        .as_array()
        .unwrap()
        .is_empty());
}

/// Issue #900: a repeated tool name on one page is folded once, first sight
/// winning.
#[test]
fn list_tools_dedups_repeated_tool_names_keeping_first_sight() {
    let mut env = BTreeMap::new();
    env.insert("FAKE_DUP_TOOLS".to_string(), "1".to_string());
    let config = McpServerConfig {
        id: McpServerId("srv-dup".into()),
        display_name: "DupMCP".into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env,
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    };
    let mut client =
        drive(connect_transport(&config, &ConnectRequest::default())).expect("connect dup server");
    let tools = drive(client.list_tools("DupMCP")).expect("tools/list");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, vec!["echo", "add"]);
    assert_eq!(tools[0]["description"], "first echo");
}

/// A non-string `nextCursor` is a protocol violation and fails the
/// traversal rather than silently truncating the catalog.
#[test]
fn list_tools_fails_on_a_non_string_cursor() {
    let mut env = BTreeMap::new();
    env.insert("FAKE_BAD_CURSOR".to_string(), "1".to_string());
    let config = McpServerConfig {
        id: McpServerId("srv-bad-cursor".into()),
        display_name: "BadCursorMCP".into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env,
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    };
    let mut client = drive(connect_transport(&config, &ConnectRequest::default()))
        .expect("connect bad-cursor server");
    let err = drive(client.list_tools("BadCursorMCP"))
        .expect_err("a non-string cursor must fail the traversal");
    use toptopduck_lib::mcp::client::ClientError;
    assert!(
        matches!(err, ClientError::Transport(ref e) if !e.is_empty()),
        "a non-string cursor fails the rmcp response decode and surfaces as a \
         transport fault with attribution, got {err:?}"
    );
}

#[test]
fn connect_all_assigns_unique_slug_suffix_on_display_name_collision() {
    // Two servers sharing display name "FakeMCP": the first keeps the bare slug
    // "fakemcp", the second gets "fakemcp_2" so both stay routable
    // (unique_slug, ADR-0076 same-name distinctness).
    let keychain = common::keychain();
    let mut agg = McpAggregator::empty();
    agg.connect_all(
        &[
            fake_config("srv-1", "FakeMCP"),
            fake_config("srv-2", "FakeMCP"),
        ],
        &keychain,
    );
    // Collision de-duplication surfaces in the catalog's handles (ADR-0105:
    // the card's `tool` field is the composed handle).
    let handles = catalog_handles(&agg.search_catalog(""));
    assert!(
        handles.iter().any(|h| h == "mcp__fakemcp__echo"),
        "first server keeps bare slug, got {handles:?}"
    );
    assert!(
        handles.iter().any(|h| h == "mcp__fakemcp_2__echo"),
        "second server gets _2 suffix, got {handles:?}"
    );

    // Both servers are independently routable under their own slug.
    agg.route("mcp__fakemcp__add", &json!({"a": 1, "b": 1}))
        .expect("first server routable");
    agg.route("mcp__fakemcp_2__add", &json!({"a": 2, "b": 2}))
        .expect("second server routable under suffixed slug");
}

/// ADR-0105 Decision 1's manifest intent: a turn where EVERY enabled server
/// failed to connect still mounts the trio (the mount condition is the
/// attempted set), `mcp_list_servers` surfaces the failure reasons, and the
/// search catalog stays honestly empty.
#[test]
fn all_failed_connects_still_mount_the_trio() {
    let keychain = common::keychain();
    let mut agg = McpAggregator::empty();
    agg.connect_all(&[broken_config("bad", "Bad")], &keychain);
    assert_eq!(
        meta_names(&agg),
        META_TRIO.to_vec(),
        "all-failed turn still mounts the trio for diagnostics"
    );
    let listing = agg.server_listing();
    assert_eq!(listing["servers"][0]["server"], "Bad");
    assert_eq!(listing["servers"][0]["connected"], false);
    assert!(listing["servers"][0]["error"].is_string());
    // An all-failed turn's catalog is EMPTY (not merely matchless): the
    // search result self-explains via the note (issue #661).
    let search = agg.search_catalog("");
    assert_eq!(search["total_matched"], 0, "catalog empty");
    assert!(
        search["note"]
            .as_str()
            .unwrap()
            .contains("mcp_list_servers"),
        "the empty-catalog note points at the manifest"
    );
}

#[test]
fn connect_all_skips_a_server_that_fails_to_spawn_without_bricking_others() {
    // A misconfigured server (command does not exist) is logged + skipped; the
    // turn still aggregates the good server's tools. This is the
    // "a misconfigured server must not brick the gateway" contract.
    let keychain = common::keychain();
    let mut agg = McpAggregator::empty();
    let good = fake_config("good", "Good");
    agg.connect_all(&[broken_config("bad", "Bad"), good], &keychain);
    // The catalog holds only the connected server (ADR-0105 Decision 3: a
    // failed connect leaves no placeholder); the manifest still names the
    // failed attempt with its reason (Decision 1).
    let handles = catalog_handles(&agg.search_catalog(""));
    assert!(
        handles.iter().any(|h| h == "mcp__good__echo"),
        "good server aggregated despite bad sibling, got {handles:?}"
    );
    assert!(
        !handles.iter().any(|h| h.starts_with("mcp__bad")),
        "bad server contributed nothing, got {handles:?}"
    );
    let listing = agg.server_listing();
    let entries = listing["servers"].as_array().expect("manifest");
    assert_eq!(entries.len(), 2, "manifest names both attempts");
    let bad_entry = entries
        .iter()
        .find(|e| e["server"] == "Bad")
        .expect("bad attempt listed");
    assert_eq!(bad_entry["connected"], false);
    assert!(bad_entry["error"].is_string(), "skip reason carried");
    // The mount condition is the ATTEMPTED set (ADR-0105 Decision 1): a
    // turn with at least one enabled server mounts the trio regardless of
    // connect outcomes. (The all-failed shape is pinned in
    // all_failed_connects_still_mount_the_trio below.)
    assert_eq!(
        meta_names(&agg),
        META_TRIO.to_vec(),
        "trio mounted while at least one server connected"
    );
}

#[test]
fn route_to_unknown_slug_surfaces_unknown_server_error() {
    // A namespaced shape but a slug no connected server owns -> UnknownServer.
    // The gateway surfaces this as a tool-level error the agent self-corrects
    // from (ADR-0077) rather than silently dropping the call.
    let keychain = common::keychain();
    let mut agg = McpAggregator::empty();
    agg.connect_all(&[fake_config("srv-1", "FakeMCP")], &keychain);
    let err = agg
        .route("mcp__ghost__echo", &json!({}))
        .expect_err("unknown slug");
    assert!(
        matches!(err, RouteError::UnknownServer(ref s) if s == "ghost"),
        "unknown slug -> UnknownServer(\"ghost\"), got {err:?}"
    );
}

#[test]
fn connect_one_injects_secrets_into_the_child_env() {
    // The gateway resolves `keychain_env_keys` at spawn (ADR-0029) and injects
    // each value into the child env via the stdio connect path.
    // `connect_one` takes the already-resolved `SecretEnv` pairs (the
    // keychain READ is exercised by the slice B unit tests); this test
    // verifies the INJECTION -- a declared secret reaches the spawned child,
    // an undeclared key stays unset. Uses `connect_one` (not `connect_all`)
    // to bypass the keychain (a real OS store, not an in-memory mock) and
    // inject the pair directly. The key name is distinctive to avoid
    // collision with a real env var on the host running the tests.
    let secret_value = "test-secret-xyz";
    let secrets: Vec<SecretEnv> = vec![("TOPTOPDUCK_TEST_MCP_SECRET".into(), secret_value.into())];
    let config = McpServerConfig {
        id: McpServerId("secret-srv".into()),
        display_name: "SecretMCP".into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env: BTreeMap::new(),
        keychain_env_keys: vec!["TOPTOPDUCK_TEST_MCP_SECRET".into()],
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    };
    let mut agg = McpAggregator::empty();
    agg.connect_one(&config, &secrets, &[]);

    // The declared secret reaches the child env (the fake server's echo_env
    // tool reflects std::env::var).
    let result = agg
        .route(
            "mcp__secretmcp__echo_env",
            &json!({"key": "TOPTOPDUCK_TEST_MCP_SECRET"}),
        )
        .expect("route ok");
    let text = result
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");
    assert_eq!(text, secret_value);

    // An absent var reports `<unset>` -- this confirms echo_env distinguishes
    // "set" from "unset" (so the positive assertion above is meaningful, not a
    // tool that always echoes a value). The distinctive name guarantees the var
    // is absent from the child env (which inherits the test process's env).
    let unset = agg
        .route(
            "mcp__secretmcp__echo_env",
            &json!({"key": "TOPTOPDUCK_TEST_MCP_NOT_INJECTED"}),
        )
        .expect("route ok");
    let unset_text = unset
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");
    assert_eq!(
        unset_text, "<unset>",
        "an absent env var reports <unset>, not a stale or fabricated value"
    );
}

#[test]
fn connect_all_returns_per_server_connect_results_with_failure_reasons() {
    // The per-server ConnectResult (issue #301 slice D) pins the shape for
    // the three reachable return paths in connect_one -- success, stdio spawn
    // failure, and HTTP transport failure (remote transports attempt
    // to connect instead of being rejected upfront as "unsupported
    // transport").
    // (The fourth path, tools/list failure, needs a fixture that corrupts
    // tools/list; its construction site is byte-identical to the other two
    // skip paths and is shape-covered by them.)
    let keychain = common::keychain();
    let mut agg = McpAggregator::empty();
    let bad_spawn = broken_config("bad-spawn", "BadSpawn");
    let http_fail = McpServerConfig {
        id: McpServerId("http-fail".into()),
        display_name: "HttpFail".into(),
        transport: McpTransport::Http {
            url: "http://127.0.0.1:1".into(),
            headers: BTreeMap::new(),
        },
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    };
    let good = fake_config("good", "Good");

    // connect_all preserves the configured order in its returned Vec.
    let results = agg.connect_all(&[bad_spawn, http_fail, good], &keychain);
    assert_eq!(results.len(), 3, "one ConnectResult per configured server");

    // Spawn failure -> connected:false, no tools, a carried reason.
    let bad = &results[0];
    assert_eq!(bad.id, McpServerId("bad-spawn".into()));
    assert!(!bad.connected, "bad-spawn did not connect");
    assert_eq!(bad.tool_count, 0);
    assert!(bad.error.is_some(), "spawn failure carries a reason");

    // HTTP connect failure (port 1 unreachable) -> connected:false with an
    // HTTP transport error (no longer "unsupported transport", issue #389).
    let fail = &results[1];
    assert_eq!(fail.id, McpServerId("http-fail".into()));
    assert!(!fail.connected);
    assert_eq!(fail.tool_count, 0);
    let fail_reason = fail.error.as_deref().unwrap_or("");
    assert!(
        fail_reason.contains("HTTP transport error") || fail_reason.contains("Connection refused"),
        "HTTP connect failure carries a transport-level reason, got: {fail_reason}"
    );

    // Success -> connected:true with the live tool count + no error.
    let ok = &results[2];
    assert_eq!(ok.id, McpServerId("good".into()));
    assert!(ok.connected, "good server connected");
    assert_eq!(
        ok.tool_count, 3,
        "fake server advertises add + echo + echo_env"
    );
    assert!(ok.error.is_none(), "good server has no error");
}

// ---------------------------------------------------------------------------
// Protocol negotiation (ADR-0166, issue #1867)
// ---------------------------------------------------------------------------

/// A legacy stdio server rejects `server/discover` with a JSON-RPC error, so
/// rmcp's Auto lifecycle falls back to the 2025-11-25 initialize handshake.
#[test]
fn stdio_legacy_server_negotiates_via_initialize_fallback() {
    let mut client = drive(connect_transport(
        &fake_config("legacy", "Legacy"),
        &ConnectRequest::default(),
    ))
    .expect("legacy stdio connect");
    assert_eq!(
        client.negotiated_protocol_version().as_deref(),
        Some("2024-11-05"),
        "server's initialize result version is adopted"
    );
    let tools = drive(client.list_tools("Legacy")).expect("tools/list");
    assert_eq!(tools.len(), 3);
}

/// A modern stdio server answers `server/discover` with 2026-07-28 and the
/// session stays on it; tool results keep the content / isError /
/// structuredContent envelope.
#[test]
fn stdio_modern_server_negotiates_2026_07_28_via_discover() {
    let mut env = BTreeMap::new();
    env.insert("FAKE_MODERN".to_string(), "1".to_string());
    let config = McpServerConfig {
        id: McpServerId("modern".into()),
        display_name: "Modern".into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env,
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    };
    let mut client = drive(connect_transport(&config, &ConnectRequest::default()))
        .expect("modern stdio connect");
    assert_eq!(
        client.negotiated_protocol_version().as_deref(),
        Some("2026-07-28")
    );
    let tools = drive(client.list_tools("Modern")).expect("tools/list");
    assert_eq!(tools.len(), 3);
    let result = drive(client.call("add", &json!({"a": 20, "b": 22}))).expect("tools/call");
    assert_eq!(result["content"][0]["text"], "42");
    assert_eq!(result["isError"], false);
    assert_eq!(result["structuredContent"]["sum"], 42);
}

// ---------------------------------------------------------------------------
// Streamable HTTP transport integration tests (ADR-0166; SSE retired)
// ---------------------------------------------------------------------------

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Per-server shared state: carries the shutdown flag and every request's
/// captured headers (name lowercased, value verbatim), appended per
/// connection in arrival order (issue #901): the header-injection pins read
/// this back to assert what the transport actually put on the wire.
struct ServerState {
    shutdown: AtomicBool,
    captured_headers: Mutex<Vec<(String, String)>>,
}

/// Which transport protocol the test server speaks.
#[derive(Clone, Copy)]
enum ServerMode {
    /// Streamable HTTP: each POST gets a JSON response.
    Http,
    /// Streamable HTTP with SSE response: each POST gets a
    /// `text/event-stream` response carrying the JSON-RPC envelope.
    HttpSse,
    /// Streamable HTTP answering every POST with `301` + a Location header —
    /// exercises the no-redirect guardrail: the error must name the refused
    /// redirect, not follow it (issue #901).
    HttpRedirect,
    /// Streamable HTTP answering every POST with `404`.
    HttpErrorStatus,
}

/// A minimal in-process HTTP MCP server for integration testing (issue #389).
/// Runs on a background thread; the port is chosen by the OS (bind 0). The
/// tool table mirrors the stdio fake server (`echo`, `add`) so assertions are
/// cross-comparable.
struct HttpMcpServer {
    port: u16,
    state: Arc<ServerState>,
    handle: Option<thread::JoinHandle<()>>,
}

impl HttpMcpServer {
    fn spawn(mode: ServerMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let state = Arc::new(ServerState {
            shutdown: AtomicBool::new(false),
            captured_headers: Mutex::new(Vec::new()),
        });
        let state_clone = state.clone();
        listener.set_nonblocking(true).expect("set_nonblocking");
        let handle = thread::spawn(move || {
            run_server(listener, mode, state_clone);
        });
        Self {
            port,
            state,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for HttpMcpServer {
    fn drop(&mut self) {
        self.state.shutdown.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Accept loop with non-blocking IO so the shutdown flag is checked between
/// connections. Each accepted connection runs on its own thread with a clone
/// of the shared state.
fn run_server(listener: TcpListener, mode: ServerMode, state: Arc<ServerState>) {
    while !state.shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                // The listener polls nonblocking, and a Windows accept
                // inherits that mode: reset the stream so the connection
                // handler's blocking reads WAIT for the request instead of
                // misreading a WouldBlock as EOF/short body (issue #1332,
                // same trap the unit fixture hit).
                let _ = stream.set_nonblocking(false);
                let st = state.clone();
                thread::spawn(move || handle_connection(stream, mode, st));
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => break,
        }
    }
}

/// Handle one HTTP connection. Parses the request line + headers, reads the
/// body, and dispatches by method + transport mode.
fn handle_connection(mut stream: TcpStream, mode: ServerMode, state: Arc<ServerState>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let request_line = match read_line(&mut reader) {
        Some(l) => l,
        None => return,
    };
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0];
    let _path = parts[1];

    // Read headers to get content-length; capture every header (name
    // lowercased) for the issue-901 header-injection pins.
    let mut content_length = 0usize;
    let mut captured: Vec<(String, String)> = Vec::new();
    loop {
        let line = match read_line(&mut reader) {
            Some(l) => l,
            None => return,
        };
        if line.is_empty() {
            break;
        }
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = rest.trim().parse().unwrap_or(0);
        }
        if let Some((name, value)) = line.split_once(':') {
            captured.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    state
        .captured_headers
        .lock()
        .expect("captured_headers poisoned")
        .extend(captured);

    // Read body.
    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        return;
    }

    match (mode, method) {
        (ServerMode::Http, "POST") => handle_jsonrpc_post(&mut stream, &body, "http-fake"),
        (ServerMode::HttpErrorStatus, "POST") => {
            write_response(&mut stream, 404, "application/json", "not found")
        }
        (ServerMode::HttpSse, "POST") => {
            handle_jsonrpc_sse_post(&mut stream, &body, "http-sse-fake")
        }
        (ServerMode::HttpRedirect, "POST") => handle_redirect(&mut stream, "/moved"),
        _ => {
            write_response(&mut stream, 404, "text/plain", "not found");
        }
    }
}

// --- Streamable HTTP handler ----------------------------------------------

/// POST handler for HTTP transport: parse JSON-RPC, return a JSON response.
fn handle_jsonrpc_post(stream: &mut TcpStream, body: &[u8], server_name: &str) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => {
            write_response(stream, 400, "text/plain", "bad json");
            return;
        }
    };
    let resp = build_rpc_response(&req, server_name);
    if let Value::Null = resp {
        // Notification (no id) → 202 with empty body.
        write_response(stream, 202, "application/json", "");
    } else {
        write_response(stream, 200, "application/json", &resp.to_string());
    }
}

/// POST handler for streamable HTTP with SSE response: parse JSON-RPC, wrap the
/// response in a single SSE `message` event (exercises the streamable HTTP
/// client's `text/event-stream` branch, issue #389 I3).
fn handle_jsonrpc_sse_post(stream: &mut TcpStream, body: &[u8], server_name: &str) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => {
            write_response(stream, 400, "text/plain", "bad json");
            return;
        }
    };
    let resp = build_rpc_response(&req, server_name);
    if let Value::Null = resp {
        // Notification (no id) → 202 with empty body.
        write_response(stream, 202, "application/json", "");
    } else {
        // Wrap the JSON-RPC response in a single SSE event.
        let sse_body = format!("event: message\r\ndata: {}\r\n\r\n", resp);
        write_response(stream, 200, "text/event-stream", &sse_body);
    }
}

/// Answer with `301` + a Location header and hold the connection briefly
/// (issue #901): the no-redirect guardrail must see the redirect status, not
/// a followed second hop.
fn handle_redirect(stream: &mut TcpStream, location: &str) {
    let header = format!(
        "HTTP/1.1 301 Moved Permanently\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.flush();
    thread::sleep(Duration::from_millis(200));
}

// --- Shared JSON-RPC response builder --------------------------------------

/// Build a JSON-RPC response for a request. Returns `Value::Null` for
/// notifications (no id). Mirrors the stdio fake server's tool table.
fn build_rpc_response(req: &Value, server_name: &str) -> Value {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");

    if id.is_none() {
        return Value::Null; // Notification — no response body.
    }

    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "serverInfo": {"name": server_name, "version": "0.0.0"}
            }
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [
                    {"name": "echo", "description": "echo the message field",
                     "inputSchema": {"type": "object"}},
                    {"name": "add", "description": "sum a and b",
                     "inputSchema": {"type": "object"}},
                ]
            }
        }),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            let text = match name {
                "add" => {
                    let a = args.get("a").and_then(Value::as_i64).unwrap_or(0);
                    let b = args.get("b").and_then(Value::as_i64).unwrap_or(0);
                    format!("{}", a + b)
                }
                _ => {
                    let msg = args.get("message").and_then(Value::as_str).unwrap_or("");
                    format!("Echo: {msg}")
                }
            };
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{"type": "text", "text": text}],
                    "isError": false
                }
            })
        }
        _ => json!({
            "jsonrpc": "2.0", "id": id,
            "error": {"code": -32601, "message": "method not found"}
        }),
    }
}

// --- HTTP helpers ----------------------------------------------------------

/// Read one CRLF-terminated line, returning the trimmed string. None at EOF.
fn read_line(reader: &mut impl BufRead) -> Option<String> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).ok()?;
    if n == 0 {
        return None;
    }
    Some(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Write a minimal HTTP response with a body.
fn write_response(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    let status_text = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "OK",
    };
    let header = format!(
        "HTTP/1.1 {status} {status_text}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

/// Drive one async-client future on the transport bridge runtime: clients
/// that carry live IO (the SSE stream above all) must have every poll on
/// that one runtime -- a throwaway current-thread runtime per call leaves
/// the carried IO's wakers bound to a dead runtime and the next call dies
/// mid-body ("error decoding response body").
fn drive<F: std::future::Future>(fut: F) -> F::Output {
    toptopduck_lib::mcp::client::block_on(fut)
}

// --- HTTP transport integration tests --------------------------------------

#[test]
fn http_transport_connect_tools_list_and_call() {
    let server = HttpMcpServer::spawn(ServerMode::Http);
    let url = format!("{}/mcp", server.url());

    let mut client = drive(connect_transport(
        &http_config("http-fake", "http-fake", &url, BTreeMap::new()),
        &ConnectRequest::default(),
    ))
    .expect("http connect");

    let tools = drive(client.list_tools("http-fake")).expect("tools/list");
    assert_eq!(tools.len(), 2, "http server advertises echo + add");
    assert_eq!(tools[0]["name"], "echo");
    assert_eq!(tools[1]["name"], "add");

    let result = drive(client.call("add", &json!({"a": 7, "b": 8}))).expect("tools/call");
    let text = first_text(&result);
    assert_eq!(text, "15");

    let echo = drive(client.call("echo", &json!({"message": "hello-http"}))).expect("echo call");
    assert_eq!(first_text(&echo), "Echo: hello-http");
}

#[test]
fn http_transport_aggregator_connect_and_route() {
    let server = HttpMcpServer::spawn(ServerMode::Http);
    let url = format!("{}/mcp", server.url());

    let config = McpServerConfig {
        id: McpServerId("http-srv".into()),
        display_name: "HttpMCP".into(),
        transport: McpTransport::Http {
            url,
            headers: BTreeMap::new(),
        },
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    };
    let keychain = common::keychain();
    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(&[config], &keychain);
    assert_eq!(results.len(), 1);
    assert!(results[0].connected, "http server connected via aggregator");

    // The catalog carries the server's tools as handle cards (ADR-0105).
    let handles = catalog_handles(&agg.search_catalog(""));
    assert!(
        handles.iter().any(|h| h == "mcp__httpmcp__add"),
        "handle cards, got {handles:?}"
    );

    let result = agg
        .route("mcp__httpmcp__add", &json!({"a": 10, "b": 20}))
        .expect("route ok");
    assert_eq!(first_text(&result), "30");
}

// --- Streamable HTTP SSE response tests (issue #389 I3) ---------------------

/// The streamable HTTP client handles `text/event-stream` responses, not
/// just plain JSON. The fixture wraps each JSON-RPC response in a single SSE
/// `message` event (issue #389 I3).
#[test]
fn http_transport_handles_sse_response_branch() {
    let server = HttpMcpServer::spawn(ServerMode::HttpSse);
    let url = format!("{}/mcp", server.url());

    let mut client = drive(connect_transport(
        &http_config("http-sse-fake", "http-sse-fake", &url, BTreeMap::new()),
        &ConnectRequest::default(),
    ))
    .expect("http-sse connect");

    let tools = drive(client.list_tools("http-sse-fake")).expect("tools/list via SSE response");
    assert_eq!(tools.len(), 2, "http-sse server advertises echo + add");

    let result =
        drive(client.call("add", &json!({"a": 20, "b": 22}))).expect("tools/call via SSE response");
    assert_eq!(first_text(&result), "42");
}

/// The non-2xx refusal (#1455): a streamable-HTTP 404 fails the request as
/// a transport-level `Http` error naming the status -- the classification the
/// retired ureq face carried through its error channel -- never as a JSON-RPC
/// envelope parsed out of the error body.
#[test]
fn http_transport_refuses_a_non_2xx_status_as_an_http_fault() {
    let server = HttpMcpServer::spawn(ServerMode::HttpErrorStatus);
    let url = format!("{}/mcp", server.url());

    let err = match drive(connect_transport(
        &http_config("http-fake", "http-fake", &url, BTreeMap::new()),
        &ConnectRequest::default(),
    )) {
        Err(e) => e,
        Ok(_) => panic!("a 404 POST must fail the handshake, not parse the error body"),
    };
    let msg = err.to_string();
    assert!(
        msg.contains("HTTP transport error") && msg.contains("404"),
        "names the refused status, got: {msg}"
    );
}

/// Extract the first text block from an MCP tools/call envelope (test helper).
fn first_text(envelope: &Value) -> String {
    envelope
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string()
}

#[test]
fn with_tool_output_injects_env_var_into_child() {
    // Issue #432 AC#3: a McpAggregator built with `with_tool_output` injects
    // `TOPTOPDUCK_TOOL_OUTPUT_DIR` into each stdio server's child env at spawn.
    // The fake server's `echo_env` tool reflects the child process's env, so
    // routing a call to it verifies the full chain: aggregator field ->
    // connect_transport -> stdio transport env injection -> spawned child
    // sees the var.
    use toptopduck_lib::mcp::client::TOOL_OUTPUT_ENV;
    let dir = "/tmp/toptopduck-test-tool-output-432";
    let mut agg = McpAggregator::with_tool_output(dir.to_string());
    agg.connect_all(&[fake_config("srv-1", "EnvMCP")], &common::keychain());

    let result = agg
        .route("mcp__envmcp__echo_env", &json!({"key": TOOL_OUTPUT_ENV}))
        .expect("route ok");
    assert_eq!(
        first_text(&result),
        dir,
        "TOPTOPDUCK_TOOL_OUTPUT_DIR injected into child env"
    );
}

#[test]
fn empty_aggregator_does_not_inject_tool_output_env() {
    // The complement: an aggregator built via `empty()` (no tool_output_dir)
    // does NOT inject the env var. This confirms the `Option` semantics --
    // tests and probes that don't set a tool_output dir get a clean child env.
    use toptopduck_lib::mcp::client::TOOL_OUTPUT_ENV;
    let mut agg = McpAggregator::empty();
    agg.connect_all(&[fake_config("srv-1", "NoEnvMCP")], &common::keychain());

    let result = agg
        .route("mcp__noenvmcp__echo_env", &json!({"key": TOOL_OUTPUT_ENV}))
        .expect("route ok");
    assert_eq!(
        first_text(&result),
        "<unset>",
        "empty() aggregator does not inject TOPTOPDUCK_TOOL_OUTPUT_DIR"
    );
}

#[test]
fn tool_output_env_overrides_user_configured_value() {
    // ADR-0087: the gateway is the path authority for TOPTOPDUCK_TOOL_OUTPUT_DIR.
    // If a user also sets it in config.env, the session's value must win
    // (last-write-wins in Command::env). This test locks the override direction
    // so a future reordering of .envs() calls cannot silently flip it.
    use std::collections::BTreeMap;
    use toptopduck_lib::mcp::client::TOOL_OUTPUT_ENV;

    let mut env = BTreeMap::new();
    env.insert(
        TOOL_OUTPUT_ENV.to_string(),
        "/user/should/not/win".to_string(),
    );
    let mut config = fake_config("srv-1", "OverrideMCP");
    config.env = env;

    let gateway_dir = "/tmp/toptopduck-test-tool-output-override";
    let mut agg = McpAggregator::with_tool_output(gateway_dir.to_string());
    agg.connect_all(&[config], &common::keychain());

    let result = agg
        .route(
            "mcp__overridemcp__echo_env",
            &json!({"key": TOOL_OUTPUT_ENV}),
        )
        .expect("route ok");
    assert_eq!(
        first_text(&result),
        gateway_dir,
        "gateway tool_output_dir must override user-configured value"
    );
}

// --- Per-call deadline + cancel teardown (issue #889) ----------------------

/// The never-responds stdio fixture (the connect-deadline shape): spawns,
/// keeps the pipe open, never answers any request.
const HANG_BIN: &str = env!("CARGO_BIN_EXE_mcp-hang-server");

/// A stdio config whose command never responds, under a short per-call
/// deadline.
fn hang_config(id: &str, display: &str, timeout_ms: u32) -> McpServerConfig {
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::stdio(HANG_BIN, Vec::new()),
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: Some(timeout_ms),
        enabled: true,
    }
}

/// A fake-server config that answers the handshake but swallows every
/// `tools/call` (`FAKE_HANG_ON_CALL=1` in the child env), under a short
/// per-call deadline.
fn hang_call_config(id: &str, display: &str, timeout_ms: u32) -> McpServerConfig {
    let mut env = BTreeMap::new();
    env.insert("FAKE_HANG_ON_CALL".to_string(), "1".to_string());
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env,
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: Some(timeout_ms),
        enabled: true,
    }
}

/// A fake-server config that answers `initialize` but swallows `tools/list`
/// (`FAKE_HANG_ON_LIST=1` in the child env), under a short per-call
/// deadline -- the tools/list half of the connect-phase park (issue #889
/// review H).
fn hang_list_config(id: &str, display: &str, timeout_ms: u32) -> McpServerConfig {
    let mut env = BTreeMap::new();
    env.insert("FAKE_HANG_ON_LIST".to_string(), "1".to_string());
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env,
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: Some(timeout_ms),
        enabled: true,
    }
}

/// A fake-server config that answers exactly ONE `tools/call` and then exits
/// (`FAKE_DIE_AFTER_CALL=1` in the child env) -- the server-death shape the
/// aggregator's dead latch normalizes (issue #889 review I3).
fn die_call_config(id: &str, display: &str) -> McpServerConfig {
    let mut env = BTreeMap::new();
    env.insert("FAKE_DIE_AFTER_CALL".to_string(), "1".to_string());
    McpServerConfig {
        id: McpServerId(id.into()),
        display_name: display.into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env,
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    }
}

/// A stdio child that spawns but never responds parks the connect phase on
/// a blocking read (issue #889): the per-call deadline bounds it, the server
/// is skipped with a timeout attribution naming it, and the turn is not
/// bricked (the trio still mounts on the attempted set).
#[test]
fn connect_deadline_skips_a_never_responding_stdio_server() {
    use std::time::Instant;

    let started = Instant::now();
    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(
        &[hang_config("hang-1", "HungMCP", 250)],
        &common::keychain(),
    );

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the connect park is bounded by the deadline"
    );
    assert_eq!(results.len(), 1);
    let r = &results[0];
    assert!(!r.connected, "a hung server is skipped, not fatal");
    let error = r.error.as_deref().expect("the timeout reason");
    assert!(
        error.contains("timed out") && error.contains("HungMCP"),
        "attribution names the server + the timeout, got: {error}"
    );
    // The trio mounts on the attempted set; the catalog stays empty.
    assert_eq!(meta_names(&agg), META_TRIO.to_vec());
    assert_eq!(catalog_handles(&agg.search_catalog("")).len(), 0);
}

/// A zero budget deterministically exercises the kill rendezvous the
/// aggregator's comment contracts ("a 0 ms budget surfaces as this gateway
/// fault", issue #899 note): the deadline fires before the transport's
/// handle exists, and whichever side lands second performs the kill -- the
/// connect self-terminates instead of parking. Pinned per the #1872 review:
/// the mutation removing the publish-side expired re-check survived a quiet
/// run, so the probabilistic coverage needed a deterministic leg.
#[test]
fn zero_budget_connect_self_terminates_through_the_kill_rendezvous() {
    use std::time::Instant;

    let config = McpServerConfig {
        id: McpServerId("srv-zero-budget".into()),
        display_name: "ZeroBudgetMCP".into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: Vec::new(),
        timeout_ms: Some(0),
        enabled: true,
    };
    let started = Instant::now();
    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(&[config], &common::keychain());

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a zero budget does not park the connect"
    );
    assert_eq!(results.len(), 1);
    let r = &results[0];
    assert!(!r.connected, "a zero-budget server is skipped");
    let error = r.error.as_deref().expect("the timeout reason");
    assert!(
        error.contains("timed out") && error.contains("ZeroBudgetMCP"),
        "attribution names the server + the timeout, got: {error}"
    );
}

/// A `tools/call` parked on a swallowing server returns at the deadline with
/// server + tool attribution, and the server is unavailable for the rest of
/// the turn: the next call fails fast instead of re-parking for the full
/// budget (issue #889).
#[test]
fn route_deadline_attributed_and_server_unavailable_for_the_turn() {
    use std::time::Instant;
    use toptopduck_lib::mcp::client::ClientError;

    let mut agg = McpAggregator::empty();
    // The budget is generous (not 2 s): the cold-start full-suite run spawns
    // every fixture at once and the handshake can queue past a tight budget
    // on Windows; the pinned behaviors below do not depend on its value.
    let results = agg.connect_all(
        &[hang_call_config("hang-2", "HangCall", 8_000)],
        &common::keychain(),
    );
    // The mounted-name count holds even when a connect failed (the trio
    // mounts on the attempted set), so assert on the connected flag -- the
    // observable that actually distinguishes a healthy handshake.
    assert!(
        results[0].connected,
        "the handshake answered normally -- only tools/call swallows; error was: {:?}",
        results[0].error
    );

    let started = Instant::now();
    let err = match agg.route("mcp__hangcall__echo", &json!({"message": "x"})) {
        Ok(_) => panic!("a swallowed tools/call must hit the deadline"),
        Err(RouteError::Client(e)) => e,
        Err(other) => panic!("expected RouteError::Client, got {other:?}"),
    };
    assert!(
        started.elapsed() < Duration::from_secs(11),
        "the call park is bounded by the deadline"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("HangCall") && msg.contains("echo") && msg.contains("timed out"),
        "attribution names server + tool + timeout, got: {msg}"
    );

    // Disconnected for the rest of the turn: the next call fails FAST.
    let started = Instant::now();
    let err2 = match agg.route("mcp__hangcall__echo", &json!({"message": "x"})) {
        Err(RouteError::Client(e)) => e,
        other => panic!("fast fail expected, got {other:?}"),
    };
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "a dead server fails fast, no re-park"
    );
    assert!(
        matches!(err2, ClientError::ServerClosed),
        "a dead server reports ServerClosed, got {err2:?}"
    );
}

/// The cancel-aware teardown (issue #889): a token fire while a call is
/// parked kills the transport, the parked read returns `ServerClosed` well
/// under the budget, and the stand-down contract holds -- a token fire AFTER
/// the turn is done kills nothing.
#[test]
fn cancel_teardown_unblocks_a_parked_call_and_stands_down_when_done() {
    use std::time::Instant;
    use toptopduck_lib::cancel::CancelToken;
    use toptopduck_lib::mcp::client::ClientError;

    // --- unblock half ------------------------------------------------------
    let cancel = Arc::new(CancelToken::new());
    let turn_done = Arc::new(AtomicBool::new(false));
    let mut agg = McpAggregator::empty();
    // A long budget: only the CANCEL path can unblock this test in time.
    agg.connect_all(
        &[hang_call_config("hang-3", "HangCancel", 60_000)],
        &common::keychain(),
    );
    agg.arm_cancel_teardown(Arc::clone(&cancel), Arc::clone(&turn_done));

    let firer = Arc::clone(&cancel);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        firer.request();
    });

    let started = Instant::now();
    let err = match agg.route("mcp__hangcancel__echo", &json!({"message": "x"})) {
        Ok(_) => panic!("a cancelled park must not succeed"),
        Err(RouteError::Client(e)) => e,
        Err(other) => panic!("expected RouteError::Client, got {other:?}"),
    };
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cancel unblocks the parked read well under the 60s budget"
    );
    assert!(
        matches!(err, ClientError::ServerClosed),
        "a killed transport surfaces ServerClosed, got {err:?}"
    );

    // --- stand-down half ---------------------------------------------------
    let cancel = Arc::new(CancelToken::new());
    let turn_done = Arc::new(AtomicBool::new(true));
    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(&[fake_config("live-1", "LiveMCP")], &common::keychain());
    assert!(
        results[0].connected,
        "the live server connected -- otherwise the route below fails for a \
         connect reason, not the stand-down contract (an environment flake \
         must surface HERE, self-diagnosing)"
    );
    agg.arm_cancel_teardown(Arc::clone(&cancel), Arc::clone(&turn_done));

    cancel.request();
    // Give the watcher a poll cycle to (wrongly) fire if it were to ignore
    // the stand-down flag.
    thread::sleep(Duration::from_millis(100));
    let result = agg
        .route("mcp__livemcp__echo", &json!({"message": "still alive"}))
        .expect("a done turn's token fire must not kill the transport");
    assert_eq!(
        first_text(&result),
        "Echo: still alive",
        "the live server answers after stand-down"
    );
}

/// Issue #889 review I3: the dead latch's NON-deadline half -- a server
/// that dies on its own mid-turn. `FAKE_DIE_AFTER_CALL` answers one
/// `tools/call` then exits; the SECOND route meets the corpse (the raw
/// death shape is platform-dependent, so it is pinned only as a fast
/// error), and the THIRD route must report `ServerClosed` from the latch's
/// fast-fail arm -- the normalization the latch exists for. Deleting the
/// latch degrades the third route to the platform's raw error on Linux
/// (`Framing(BrokenPipe)`) -- the shape assertion is the mutant's
/// discriminant there.
#[test]
fn route_after_a_server_death_fails_fast_with_server_closed() {
    use std::time::Instant;
    use toptopduck_lib::mcp::client::ClientError;

    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(
        &[die_call_config("die-1", "DieAfterCall")],
        &common::keychain(),
    );
    assert!(
        results[0].connected,
        "the handshake + listing answered normally before the death"
    );

    // The first call is answered, then the fixture exits.
    let result = agg
        .route("mcp__dieaftercall__echo", &json!({"message": "x"}))
        .expect("the one pre-death call succeeds");
    assert_eq!(first_text(&result), "Echo: x");

    // The SECOND route meets the corpse: the raw error is platform-shaped
    // (Linux fails the pipe write with EPIPE -> Framing(BrokenPipe); Windows
    // buffers the write and the read EOFs -> ServerClosed) -- either is the
    // death signal that latches `dead`, so only speed + failure are pinned
    // here; the latch's normalization is what the THIRD route pins.
    let started = Instant::now();
    let second = agg
        .route("mcp__dieaftercall__echo", &json!({"message": "x"}))
        .expect_err("a corpse returns an error, fast");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "a dead server fails fast, no re-park for the deadline"
    );
    assert!(
        matches!(second, RouteError::Client(_)),
        "the corpse error is a client error, got {second:?}"
    );

    // The third route rides the latch's fast-fail arm -- the ServerClosed
    // normalization holds regardless of which raw death shape the platform
    // surfaced on the second call. Deleting the latch degrades this to the
    // platform's raw error on Linux (Framing(BrokenPipe)) -- the shape
    // assertion is the mutant's discriminant there.
    let started = Instant::now();
    let err = match agg.route("mcp__dieaftercall__echo", &json!({"message": "x"})) {
        Err(RouteError::Client(e)) => e,
        other => panic!("expected RouteError::Client, got {other:?}"),
    };
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "the latched corpse fails fast"
    );
    assert!(
        matches!(err, ClientError::ServerClosed),
        "the latch normalizes every subsequent call to ServerClosed, got {err:?}"
    );
}

/// Issue #892: the connect-phase cancel gap -- the kill registry only ever
/// held COMPLETED connects' handles and the watcher's arming ran after
/// `connect_all`, so a token fire during the connect phase waited out each
/// hung server's own budget sequentially (N hung servers stacked N budgets;
/// three under the default cap held the session lock ~6 minutes). The fixed
/// shape: each connect's kill slot is pre-registered before its handshake,
/// the arming runs before the connects, and the gap between attempts checks
/// the token -- the hung read is killed immediately and the not-yet-attempted
/// servers are skipped outright.
#[test]
fn connect_phase_cancel_unblocks_hung_servers_without_stacking() {
    use std::time::Instant;
    use toptopduck_lib::cancel::CancelToken;

    let cancel = Arc::new(CancelToken::new());
    let turn_done = Arc::new(AtomicBool::new(false));
    let mut agg = McpAggregator::empty();
    // The post-#892 arming posture: the watcher is live BEFORE the connects
    // (the session paths arm ahead of `connect_all`).
    agg.arm_cancel_teardown(Arc::clone(&cancel), Arc::clone(&turn_done));

    let firer = Arc::clone(&cancel);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        firer.request();
    });

    // Three never-responding servers under a 60s budget each: only the
    // CANCEL path can return inside the assertion bound (stacked deadlines
    // would take 3+ minutes; a single unblocked-but-continuing shape still
    // takes one full budget for every remaining server).
    let started = Instant::now();
    let results = agg.connect_all(
        &[
            hang_config("stack-1", "StackOne", 60_000),
            hang_config("stack-2", "StackTwo", 60_000),
            hang_config("stack-3", "StackThree", 60_000),
        ],
        &common::keychain(),
    );

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "a token fire mid-connect unblocks the hung server and skips the rest"
    );
    assert_eq!(results.len(), 3, "every attempt still reports an outcome");
    for r in &results {
        assert!(
            !r.connected,
            "no server connects once the fire landed: {:?}",
            r.error
        );
    }
    // The direction and wording pins (issue #892 review): the parked server
    // died a transport death (the watcher expired its in-flight handshake),
    // NOT a skip -- while the unstarted ones carry the skip reason, which is
    // also the manifest-source string. An inverted gap check (armed -> skip
    // everything unconditionally) turns the first assertion red at 0s.
    assert!(
        !results[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("skipped"),
        "the parked server's failure is the killed transport, not a skip: {:?}",
        results[0].error
    );
    for r in &results[1..] {
        assert!(
            r.error.as_deref().is_some_and(|e| e.contains("skipped")),
            "unstarted servers must record the skip reason: {:?}",
            r.error
        );
    }
}

/// Issue #892 review (the stale-request half): a stop clicked while no turn
/// is in flight is documented as a no-op besides the flag ("which the next
/// `ask` resets before it starts") -- but the gap check reads the flag
/// before the turn's `begin_turn` clears it, so without the arming consuming
/// the stale flag, every enabled server of the next turn would be skipped
/// outright while the turn itself runs on. The arming clears it; the
/// connect proceeds normally.
#[test]
fn arming_consumes_a_stale_cancel_request_before_the_connects() {
    use toptopduck_lib::cancel::CancelToken;

    let cancel = Arc::new(CancelToken::new());
    // A stop while idle: the flag latches, no turn ever claims it.
    cancel.request();
    assert!(cancel.is_requested(), "precondition: the stale flag is set");

    let turn_done = Arc::new(AtomicBool::new(false));
    let mut agg = McpAggregator::empty();
    // The post-#892 arming posture (ahead of the connects, as both session
    // paths do) -- this is the call that must consume the stale flag.
    agg.arm_cancel_teardown(Arc::clone(&cancel), Arc::clone(&turn_done));

    // A healthy fake server: the stale request must not skip it. Under the
    // mutant (arming does not clear), this lands as the gap check's
    // "skipped" outcome and connected=false.
    let results = agg.connect_all(&[fake_config("stale-1", "StaleOne")], &common::keychain());
    assert_eq!(results.len(), 1);
    assert!(
        results[0].connected,
        "a stale idle-time stop must not skip the next turn's connects: {:?}",
        results[0].error
    );
}

/// Issue #889 review H: the tools/list half of the connect-phase park --
/// `initialize` answered, the listing swallows. Same budget, same timeout
/// attribution as the never-responds shape, but the park lands AFTER the
/// handshake (the fixture half the deadline family never modeled alone).
#[test]
fn connect_deadline_bounds_a_tools_list_hang() {
    use std::time::Instant;

    let started = Instant::now();
    let mut agg = McpAggregator::empty();
    let results = agg.connect_all(
        &[hang_list_config("hang-list-1", "HangListMCP", 250)],
        &common::keychain(),
    );

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the tools/list park is bounded by the deadline"
    );
    assert_eq!(results.len(), 1);
    assert!(!results[0].connected, "a hung listing skips the server");
    let error = results[0].error.as_deref().expect("the timeout reason");
    assert!(
        error.contains("timed out") && error.contains("HangListMCP"),
        "attribution names the server + the timeout, got: {error}"
    );
}

// --- Remote transport headers (issue #901) ----------------------------------

/// The captured-headers assertion helper: true when at least one captured
/// request carried the exact `(name, value)` pair. Name matching is
/// case-insensitive on the fixture side (the fixture lowercases what it
/// captures), mirroring HTTP header-name semantics.
fn captured_has(server: &HttpMcpServer, name: &str, value: &str) -> bool {
    let captured = server.state.captured_headers.lock().expect("poisoned");
    captured.iter().any(|(n, v)| n == name && v == value)
}

/// The configured (non-secret) headers reach the wire: the HTTP transport
/// attaches them to every POST (issue #901 AC: the injection is assertable by the
/// fixture). initialize + tools/list both POST, so the pair is captured
/// twice over; one hit suffices.
#[test]
fn http_transport_sends_configured_headers_on_every_post() {
    let server = HttpMcpServer::spawn(ServerMode::Http);
    let url = format!("{}/mcp", server.url());
    let mut headers = BTreeMap::new();
    headers.insert("X-Test-Token".into(), "plain-config-value".into());

    let mut client = drive(connect_transport(
        &http_config("hdr-fake", "hdr-fake", &url, headers),
        &ConnectRequest::default(),
    ))
    .expect("http connect");
    drive(client.list_tools("hdr-fake")).expect("tools/list");

    assert!(
        captured_has(&server, "x-test-token", "plain-config-value"),
        "the POST carried the configured header, got {:?}",
        server.state.captured_headers.lock().expect("poisoned")
    );
}

/// The header face through the AGGREGATOR with the secret value resolved
/// from the keychain face (issue #901 AC: the secret value never enters the
/// config -- `transport.headers` is empty; `keychain_header_keys` names it;
/// the fixture sees the injected value). The keychain itself is bypassed by
/// passing the resolved pair straight to `connect_one` (its documented
/// seam -- the command / aggregator resolve from the OS store in production).
#[test]
fn aggregator_injects_keychain_header_secrets_into_http_requests() {
    let server = HttpMcpServer::spawn(ServerMode::Http);
    let config = McpServerConfig {
        id: McpServerId("hdr-secret".into()),
        display_name: "HdrSecret".into(),
        transport: McpTransport::Http {
            url: format!("{}/mcp", server.url()),
            headers: BTreeMap::new(),
        },
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        // The SECRET header rides only as a name -- the value lives in the
        // keychain face, never in this config.
        keychain_header_keys: vec!["X-Test-Token".into()],
        timeout_ms: None,
        enabled: true,
    };
    let mut agg = McpAggregator::empty();
    let header_secrets: Vec<SecretEnv> = vec![("X-Test-Token".into(), "keychain-value".into())];
    agg.connect_one(&config, &[], &header_secrets);

    assert!(
        captured_has(&server, "x-test-token", "keychain-value"),
        "the keychain-resolved value reached the wire, got {:?}",
        server.state.captured_headers.lock().expect("poisoned")
    );
}

/// The probe's remote transport entry (issue #904): `probe_mcp_server`
/// resolves both secret faces from the keychain then hands the pairs to
/// `connect_transport` -- the no-kill entry no other test drives (the
/// aggregator's `connect_one` wraps the kill-slot variant). This pins that
/// entry's header-face distribution: the declared name + resolved pair
/// reach the wire exactly as the aggregator path delivers them (a probe
/// regression that drops the resolved pairs here goes red, not green).
#[test]
fn connect_transport_injects_keychain_header_secrets_into_http_requests() {
    let server = HttpMcpServer::spawn(ServerMode::Http);
    let config = McpServerConfig {
        id: McpServerId("probe-hdr".into()),
        display_name: "ProbeHdr".into(),
        transport: McpTransport::Http {
            url: format!("{}/mcp", server.url()),
            headers: BTreeMap::new(),
        },
        env: BTreeMap::new(),
        keychain_env_keys: Vec::new(),
        keychain_header_keys: vec!["X-Test-Token".into()],
        timeout_ms: None,
        enabled: true,
    };
    let header_secrets: Vec<SecretEnv> =
        vec![("X-Test-Token".into(), "probe-keychain-value".into())];
    let mut client = drive(connect_transport(
        &config,
        &ConnectRequest {
            header_secrets,
            ..Default::default()
        },
    ))
    .expect("connect via the probe's transport entry");
    drive(client.list_tools("ProbeHdr")).expect("tools/list");

    assert!(
        captured_has(&server, "x-test-token", "probe-keychain-value"),
        "the probe entry put the keychain-resolved header on the wire, got {:?}",
        server.state.captured_headers.lock().expect("poisoned")
    );
}

/// The aggregator's stdio transport entry (issue #904): `connect_transport`
/// routes a stdio config to the stdio constructor, whose command/env
/// construction is the same seam `probe_mcp_server` drives (the probe calls
/// `connect_transport` with a kill slot too). The resolved keychain env pair
/// reaches the spawned child's environment (the echo_env tool reflects
/// std::env::var). The keychain is bypassed at the documented seam: the probe
/// resolves from the OS store in production, the resolved pair rides here.
#[test]
fn connect_transport_injects_keychain_env_secrets_into_the_child_env() {
    let config = McpServerConfig {
        id: McpServerId("probe-env".into()),
        display_name: "ProbeEnv".into(),
        transport: McpTransport::stdio(FAKE_BIN, Vec::new()),
        env: BTreeMap::new(),
        keychain_env_keys: vec!["TOPTOPDUCK_TEST_MCP_SECRET".into()],
        keychain_header_keys: Vec::new(),
        timeout_ms: None,
        enabled: true,
    };
    let secrets: Vec<SecretEnv> = vec![(
        "TOPTOPDUCK_TEST_MCP_SECRET".into(),
        "probe-env-value".into(),
    )];
    let mut client = drive(connect_transport(
        &config,
        &ConnectRequest {
            secrets,
            ..Default::default()
        },
    ))
    .expect("stdio connect via the probe's transport entry");
    let result = drive(client.call("echo_env", &json!({"key": "TOPTOPDUCK_TEST_MCP_SECRET"})))
        .expect("echo_env call ok");
    let text = result
        .get("content")
        .and_then(|c| c.get(0))
        .and_then(|b| b.get("text"))
        .and_then(|t| t.as_str())
        .expect("content text");
    assert_eq!(text, "probe-env-value");
}

/// The no-redirect guardrail, HTTP half (issue #901 guardrail one): the
/// egress client pins redirects off, so a 301 surfaces as an HTTP transport
/// error naming the status instead of being followed.
#[test]
fn http_transport_refuses_redirect_instead_of_following() {
    let server = HttpMcpServer::spawn(ServerMode::HttpRedirect);
    let url = format!("{}/mcp", server.url());

    let err = drive(connect_transport(
        &http_config("http-fake", "http-fake", &url, BTreeMap::new()),
        &ConnectRequest::default(),
    ))
    .err()
    .expect("a redirecting endpoint must fail the connect");
    let msg = err.to_string();
    assert!(
        msg.contains("HTTP transport error") && msg.contains("301"),
        "names the refused status, got: {msg}"
    );
}
