// merge_outcomes (issue #299 slice 9c) + the agent-loop / gateway types it
// composes -- tested in isolation here so a regression in the dedup
// contract surfaces without driving the full Session -> AcpEngine -> bridge
// chain.
use super::{merge_outcomes, GatewayOutcome};
use crate::approval::OperationKind;
use crate::contracts::loop_contract::{LoopOutcome, LoopRound, Termination, TraceEntry};
use crate::model::ThinkingTrace;

// --- merge_outcomes (issue #299 slice 9c, ADR-0085 trace merge) -------

/// Build a trace entry with default fields (the merge tests vary
/// `name` + `success` -- the pairing keys; the in-place tests override
/// the display fields after construction to pin the whole-row
/// replacement, issue #817).
fn trace_entry(id: &str, name: &str, success: bool) -> TraceEntry {
    TraceEntry {
        summary_detail: None,
        tool_use_id: id.into(),
        name: name.into(),
        operation_kind: OperationKind::Read,
        summary: format!("{name} summary"),
        success,
        output_truncated: false,
        result_excerpt: format!("{name} excerpt"),
        failure_detail: None,
        lines_added: None,
        lines_removed: None,
        replacements: None,
        sub_trace: None,
    }
}

/// A gateway outcome carrying `trace` + no promotions.
fn gateway_outcome(trace: Vec<TraceEntry>) -> GatewayOutcome {
    GatewayOutcome {
        trace,
        promotions: Vec::new(),
    }
}

/// An ACP loop outcome carrying `trace` + a textual termination.
fn acp_outcome(trace: Vec<TraceEntry>) -> LoopOutcome {
    LoopOutcome {
        termination: Termination::Text("acp reply".into()),
        promotions: Vec::new(),
        trace: LoopRound::flat_wrap(trace),
        usage: None,
        occupancy: None,
        stats: None,
        discovered_runtime: None,
    }
}

/// A gateway-routed builtin (`explore`) appears in BOTH sources when the
/// CLI forwards its own tool-call notification; the gateway record wins
/// (it ran the SQL, so its `success` flag + excerpt are authoritative),
/// and the ACP duplicate is replaced in place (issue #817).
#[test]
fn merge_outcomes_gateway_builtin_wins_over_acp_duplicate() {
    let gateway = gateway_outcome(vec![trace_entry("g1", "explore", true)]);
    let acp = acp_outcome(vec![trace_entry("a1", "explore", false)]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(
        merged.trace.len(),
        1,
        "the ACP duplicate is replaced in place"
    );
    assert_eq!(merged.trace[0].calls[0].tool_use_id, "g1");
    assert!(
        merged.trace[0].calls[0].success,
        "the gateway success flag wins"
    );
}

/// Issue #673: a registered CLI tool name is gateway-served too, so the
/// same one-call-one-row rule holds -- the gateway's dispatch record
/// wins and the engine notification for the identical call is replaced
/// in place.
/// Registrations pair through the unified per-name quota (issue #820):
/// no special-cased vocabulary, the same arm every gateway-served name
/// takes.
#[test]
fn merge_outcomes_gateway_cli_registration_wins_over_acp_duplicate() {
    let gateway = gateway_outcome(vec![trace_entry("g1", "doc-convert", false)]);
    let acp = acp_outcome(vec![trace_entry("a1", "doc-convert", true)]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(
        merged.trace.len(),
        1,
        "the engine duplicate is replaced in place"
    );
    assert_eq!(merged.trace[0].calls[0].tool_use_id, "g1");
    assert!(
        !merged.trace[0].calls[0].success,
        "the gateway success flag wins"
    );
}

/// Issue #673 review: a registration-named row the gateway did NOT
/// serve -- the external runtime calling its own same-named tool
/// (registration validation cannot see the runtime's namespace, so the
/// collision is legal config) -- keeps its engine row: a name with no
/// gateway counterpart is the runtime's own work, and the audit surface
/// never drops real work on a name match.
#[test]
fn merge_outcomes_keeps_acp_row_when_no_gateway_counterpart_exists() {
    let gateway = gateway_outcome(Vec::new());
    let acp = acp_outcome(vec![trace_entry("a1", "bash", true)]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(merged.trace.len(), 1, "the runtime's own row survives");
    assert_eq!(merged.trace[0].calls[0].tool_use_id, "a1");
}

/// The per-name pairing is count-aware: two gateway rows under one name
/// replace exactly two same-named engine rows at their slots (one per
/// gateway row), and a third the gateway cannot account for survives
/// with the collision warn -- the rule consumes quota, it does not erase
/// a name.
#[test]
fn merge_outcomes_dedup_consumes_one_quota_per_gateway_row() {
    let gateway = gateway_outcome(vec![
        trace_entry("g1", "doc-convert", true),
        trace_entry("g2", "doc-convert", false),
    ]);
    let acp = acp_outcome(vec![
        trace_entry("a1", "doc-convert", true),
        trace_entry("a2", "doc-convert", true),
        trace_entry("a3", "doc-convert", true),
    ]);
    let merged = merge_outcomes(gateway, acp);
    // One engine round, no residual: the two paired echoes carry the
    // gateway's rows at their slots, the third (past the gateway's
    // count) survives as the runtime's own.
    assert_eq!(merged.trace.len(), 1, "one engine round, no residual");
    assert_eq!(merged.trace[0].calls.len(), 3);
    assert_eq!(merged.trace[0].calls[0].tool_use_id, "g1");
    assert_eq!(merged.trace[0].calls[1].tool_use_id, "g2");
    assert_eq!(
        merged.trace[0].calls[2].tool_use_id, "a3",
        "the row past the gateway's count is the runtime's own"
    );
}

/// The non-builtin engine rows are the pairing's both-ways guardrail
/// (issue #820 rewrite of the original append-only pin): a same-named
/// row is replaced by the gateway's authoritative record at its slot,
/// while a name the gateway has nothing for (bash / edit / etc., which
/// never touch the gateway) is the runtime's own work and stays.
#[test]
fn merge_outcomes_per_name_echo_replaces_while_unknown_name_stays() {
    let gateway = gateway_outcome(vec![trace_entry("g1", "mcp_search_tools", true)]);
    let acp = acp_outcome(vec![
        trace_entry("a1", "mcp_search_tools", false),
        trace_entry("a2", "bash", true),
    ]);
    let merged = merge_outcomes(gateway, acp);
    // One engine round, no residual: the paired echo carries the
    // gateway's row at its slot, the runtime's own call keeps its own.
    assert_eq!(merged.trace.len(), 1);
    assert_eq!(merged.trace[0].calls.len(), 2);
    assert_eq!(merged.trace[0].calls[0].tool_use_id, "g1");
    assert_eq!(merged.trace[0].calls[1].tool_use_id, "a2");
    assert_eq!(merged.trace[0].calls[1].name, "bash");
}

/// A mixed turn: the gateway routed an `explore` (builtin) AND the CLI
/// ran its own `bash` (non-builtin). The CLI's rounds come first; the
/// gateway row the engine never echoed trails as the flat residual
/// round -- never swallowed, never promoted above the engine's rounds.
#[test]
fn merge_outcomes_gateway_builtin_plus_acp_non_builtin() {
    let gateway = gateway_outcome(vec![trace_entry("g1", "explore", true)]);
    let acp = acp_outcome(vec![trace_entry("a1", "bash", true)]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(
        merged.trace.len(),
        2,
        "CLI round + the trailing residual round"
    );
    assert_eq!(merged.trace[0].calls[0].name, "bash");
    assert_eq!(merged.trace[1].calls[0].name, "explore");
}

/// The external-dispatch dedup (issue #820): an `mcp_invoke` engine echo
/// cannot pair by name -- the gateway's fall-through records the row
/// under the RESOLVED namespaced handle (ADR-0105; no `mcp_invoke`
/// gateway row ever exists), so the echo instead consumes the pool's
/// next row FIFO. One dispatch, one surviving row: the gateway's
/// authoritative record, seated at the echo's slot.
#[test]
fn merge_outcomes_mcp_invoke_echo_consumes_the_namespaced_pool() {
    let gateway = gateway_outcome(vec![trace_entry("g1", "mcp__slug__tool", true)]);
    let acp = acp_outcome(vec![trace_entry("a1", "mcp_invoke", true)]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(
        merged.trace.len(),
        1,
        "the echo is replaced; the gateway row is the one record"
    );
    assert_eq!(merged.trace[0].calls[0].name, "mcp__slug__tool");
}

/// The pool pairs by COUNT, not handle: two dispatches to different
/// backends (two namespaced rows, one denied -- a denied call is still
/// a real dispatch the gateway recorded) cover two `mcp_invoke` echoes,
/// and a third echo past the pool survives -- never silently dropped.
#[test]
fn merge_outcomes_invoke_pool_counts_rows_not_handles() {
    let gateway = gateway_outcome(vec![
        trace_entry("g1", "mcp__one__tool", true),
        trace_entry("g2", "mcp__other__tool", false),
    ]);
    let acp = acp_outcome(vec![
        trace_entry("a1", "mcp_invoke", true),
        trace_entry("a2", "mcp_invoke", true),
        trace_entry("a3", "mcp_invoke", true),
    ]);
    let merged = merge_outcomes(gateway, acp);
    // One engine round, no residual: the two paired echoes carry the
    // gateway's rows at their slots, the third (past the pool) survives
    // as the runtime's own.
    assert_eq!(merged.trace.len(), 1, "one engine round, no residual");
    assert_eq!(merged.trace[0].calls.len(), 3);
    assert_eq!(merged.trace[0].calls[0].tool_use_id, "g1");
    assert_eq!(merged.trace[0].calls[1].tool_use_id, "g2");
    assert_eq!(
        merged.trace[0].calls[2].tool_use_id, "a3",
        "the echo past the pool is the runtime's own work"
    );
}

/// The pool counts rows, not names: two dispatches to the SAME handle
/// (two same-named namespaced rows -- the common repeat-call shape)
/// cover two `mcp_invoke` echoes; a distinct-handle pool would leave
/// the second echo alive as a ghost double row.
#[test]
fn merge_outcomes_invoke_pool_counts_repeat_rows_under_one_handle() {
    let gateway = gateway_outcome(vec![
        trace_entry("g1", "mcp__one__tool", true),
        trace_entry("g2", "mcp__one__tool", true),
    ]);
    let acp = acp_outcome(vec![
        trace_entry("a1", "mcp_invoke", true),
        trace_entry("a2", "mcp_invoke", true),
    ]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(
        merged.trace.len(),
        1,
        "both echoes are replaced; the two gateway rows are the records"
    );
    assert_eq!(merged.trace[0].calls.len(), 2);
}

/// The pool is fed by namespaced rows ONLY: a turn whose gateway trace
/// holds none (meta-only here) has an empty pool, so an `mcp_invoke`
/// echo with nothing to consume survives -- never silently swallowed.
#[test]
fn merge_outcomes_invoke_pool_empty_without_namespaced_rows() {
    let gateway = gateway_outcome(vec![trace_entry("g1", "mcp_search_tools", true)]);
    let acp = acp_outcome(vec![trace_entry("a1", "mcp_invoke", true)]);
    let merged = merge_outcomes(gateway, acp);
    // The engine round comes first (its echo stays, keep + warn); the
    // gateway's unpaired meta row trails as the residual.
    assert_eq!(merged.trace.len(), 2);
    assert_eq!(
        merged.trace[0].calls[0].tool_use_id, "a1",
        "the echo with no pool to consume stays (keep + warn)"
    );
    assert_eq!(merged.trace[1].calls[0].name, "mcp_search_tools");
}

/// The pool and the per-name arm never cross-consume (issue #820): a
/// namespaced-NAMED engine echo is the direct-send form -- the gateway
/// has no row under that name, so it stays (per-name miss); it neither
/// eats nor feeds the `mcp_invoke` pool, whose one count still covers
/// the `mcp_invoke` echo.
#[test]
fn merge_outcomes_namespaced_echo_neither_eats_nor_feeds_the_pool() {
    let gateway = gateway_outcome(vec![trace_entry("g1", "mcp__one__tool", true)]);
    let acp = acp_outcome(vec![
        trace_entry("a1", "mcp__other__tool", true),
        trace_entry("a2", "mcp_invoke", true),
    ]);
    let merged = merge_outcomes(gateway, acp);
    // One engine round, no residual: the per-name miss keeps its engine
    // row, and the `mcp_invoke` echo carries the gateway's row at its
    // slot (a cross-consuming pool would leave the echo alive too).
    assert_eq!(merged.trace.len(), 1);
    assert_eq!(merged.trace[0].calls.len(), 2);
    assert_eq!(merged.trace[0].calls[0].tool_use_id, "a1");
    assert_eq!(merged.trace[0].calls[1].tool_use_id, "g1");
}

/// The meta catalog pair + skill tool calls pair BY NAME (issue #820
/// per-class pin): the gateway records those dispatches under the
/// tool's own name (unlike the external fall-through, which renames
/// -- the fourth meta tool, `mcp_invoke`, takes the pool arm instead,
/// so it is deliberately absent from this fixture), so each
/// same-named engine echo is replaced by its gateway row at its slot.
#[test]
fn merge_outcomes_meta_and_skill_echos_pair_by_name() {
    let names = [
        "mcp_search_tools",
        "mcp_list_servers",
        "invoke_skill",
        "read_skill_file",
    ];
    let gateway = gateway_outcome(
        names
            .iter()
            .enumerate()
            .map(|(i, n)| trace_entry(&format!("g{i}"), n, true))
            .collect(),
    );
    let acp = acp_outcome(
        names
            .iter()
            .enumerate()
            .map(|(i, n)| trace_entry(&format!("a{i}"), n, true))
            .collect(),
    );
    let merged = merge_outcomes(gateway, acp);
    // One round survives: the engine round carrying the gateway's
    // four authoritative rows at the echo slots.
    assert_eq!(merged.trace.len(), 1);
    assert_eq!(merged.trace[0].calls.len(), 4);
    assert!(merged.trace[0]
        .calls
        .iter()
        .all(|c| c.tool_use_id.starts_with('g')));
}

/// The CLI's per-round grouping survives the merge (issue #611): each
/// ACP round keeps its thinking + prose + calls, a paired row is
/// replaced INSIDE its round (no leading all-gateway round), and a round
/// whose only call paired keeps the round alive -- the replacement
/// occupies the slot, so a round never vanishes because of the merge.
#[test]
fn merge_outcomes_preserves_acp_round_prose_and_thinking() {
    let gateway = gateway_outcome(vec![trace_entry("g1", "explore", true)]);
    let acp = LoopOutcome {
        termination: Termination::Text("acp reply".into()),
        promotions: Vec::new(),
        usage: None,
        occupancy: None,
        stats: None,
        discovered_runtime: None,
        trace: vec![
            LoopRound {
                thinking: Some(ThinkingTrace {
                    duration_ms: 120,
                    text: "weighing".into(),
                }),
                text: Some("checking first".into()),
                calls: vec![trace_entry("a1", "bash", true)],
            },
            // This round's only call pairs with the gateway's builtin
            // row -- the replacement occupies the slot, so the round
            // survives instead of vanishing.
            LoopRound {
                thinking: None,
                text: None,
                calls: vec![trace_entry("a2", "explore", true)],
            },
        ],
    };
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(merged.trace.len(), 2, "both ACP rounds survive");
    let r1 = &merged.trace[0];
    assert_eq!(
        r1.thinking.as_ref().expect("round thinking survives").text,
        "weighing"
    );
    assert_eq!(r1.text.as_deref(), Some("checking first"));
    assert_eq!(r1.calls[0].tool_use_id, "a1");
    let r2 = &merged.trace[1];
    assert!(r2.thinking.is_none() && r2.text.is_none());
    assert_eq!(
        r2.calls[0].tool_use_id, "g1",
        "the paired row carries the gateway's record at the echo's slot"
    );
}

/// Termination is ACP-only (the gateway serves tools, it does not
/// produce a turn termination). The merge preserves the ACP value
/// verbatim.
#[test]
fn merge_outcomes_termination_from_acp() {
    let gateway = gateway_outcome(Vec::new());
    let acp = LoopOutcome {
        usage: None,
        occupancy: None,
        stats: None,
        discovered_runtime: None,
        termination: Termination::Text("done".into()),
        promotions: Vec::new(),
        trace: Vec::new(),
    };
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(merged.termination, Termination::Text("done".into()));
}

/// Promotions are gateway-only (the ACP engine leaves them empty by
/// design, slice 9a). The merge takes the gateway's promotions verbatim;
/// a non-empty fixture would require a `DatasetDescriptor`, and the
/// single-source rule is a one-line Rust assignment (`acp.promotions =
/// gateway.promotions`) whose semantics the type system guarantees.
#[test]
fn merge_outcomes_promotions_single_source_gateway() {
    let gateway = gateway_outcome(Vec::new());
    let acp = acp_outcome(Vec::new());
    let merged = merge_outcomes(gateway, acp);
    assert!(merged.promotions.is_empty());
}

/// Issue #817 in-place replacement: a paired engine row keeps only its
/// POSITION -- every field comes from the gateway's authoritative row
/// (whole-row replacement, no per-field picking), so the settled read
/// order inside the round is thinking -> prose -> calls with the
/// gateway's values substituted at the echo's slot. No leading
/// all-gateway round exists.
#[test]
fn merge_outcomes_replaces_paired_engine_rows_in_place() {
    let mut gateway_row = trace_entry("g1", "explore", false);
    gateway_row.operation_kind = OperationKind::Execute;
    gateway_row.summary = "gateway summary".into();
    gateway_row.result_excerpt = "gateway excerpt".into();
    let gateway = gateway_outcome(vec![gateway_row]);
    let acp = LoopOutcome {
        termination: Termination::Text("acp reply".into()),
        promotions: Vec::new(),
        usage: None,
        occupancy: None,
        stats: None,
        discovered_runtime: None,
        trace: vec![LoopRound {
            thinking: Some(ThinkingTrace {
                duration_ms: 90,
                text: "weighing".into(),
            }),
            text: Some("checking first".into()),
            calls: vec![
                trace_entry("a1", "explore", true),
                trace_entry("a2", "bash", true),
            ],
        }],
    };
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(
        merged.trace.len(),
        1,
        "no leading round; the engine round is the trace"
    );
    let round = &merged.trace[0];
    assert_eq!(
        round.thinking.as_ref().expect("thinking stays").text,
        "weighing"
    );
    assert_eq!(round.text.as_deref(), Some("checking first"));
    assert_eq!(round.calls.len(), 2, "positions survive, rows are replaced");
    let replaced = &round.calls[0];
    assert_eq!(replaced.tool_use_id, "g1");
    assert_eq!(replaced.name, "explore");
    assert_eq!(replaced.operation_kind, OperationKind::Execute);
    assert_eq!(replaced.summary, "gateway summary");
    assert!(!replaced.success, "the gateway success flag wins");
    assert_eq!(replaced.result_excerpt, "gateway excerpt");
    assert_eq!(
        round.calls[1].tool_use_id, "a2",
        "the unpaired row keeps its slot"
    );
}

/// Issue #817 residual tail: gateway rows with no engine counterpart
/// (wire drift, a CLI that never reports its calls) are never swallowed
/// -- they trail the engine rounds as one flat fallback round, so the
/// audit surface never under-reports. The engine rounds come FIRST.
#[test]
fn merge_outcomes_residual_gateway_rows_trail_as_flat_round() {
    let gateway = gateway_outcome(vec![
        trace_entry("g1", "explore", true),
        trace_entry("g2", "mcp__slug__tool", false),
    ]);
    let acp = acp_outcome(vec![trace_entry("a1", "bash", true)]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(
        merged.trace.len(),
        2,
        "engine round first, residual round trails"
    );
    assert_eq!(merged.trace[0].calls[0].tool_use_id, "a1");
    let residual = &merged.trace[1];
    assert!(
        residual.thinking.is_none() && residual.text.is_none(),
        "the residual round is flat"
    );
    assert_eq!(residual.calls.len(), 2);
    assert_eq!(
        residual.calls[0].tool_use_id, "g1",
        "gateway row order preserved"
    );
    assert_eq!(residual.calls[1].tool_use_id, "g2");
}

/// Issue #817 FIFO pairing: same-named gateway rows pair with same-named
/// echoes in arrival order (gateway rows by trace order, echoes by
/// in-round order), and the residual is whichever gateway row FIFO left
/// unconsumed -- the LAST one in trace order.
#[test]
fn merge_outcomes_fifo_pairs_same_name_by_arrival() {
    let mut g1 = trace_entry("g1", "doc-convert", true);
    g1.result_excerpt = "first dispatch".into();
    let mut g2 = trace_entry("g2", "doc-convert", true);
    g2.result_excerpt = "second dispatch".into();
    let mut g3 = trace_entry("g3", "doc-convert", true);
    g3.result_excerpt = "third dispatch".into();
    let gateway = gateway_outcome(vec![g1, g2, g3]);
    let acp = acp_outcome(vec![
        trace_entry("a1", "doc-convert", true),
        trace_entry("a2", "doc-convert", true),
    ]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(merged.trace.len(), 2, "engine round + the FIFO residual");
    let round = &merged.trace[0];
    assert_eq!(
        round.calls[0].tool_use_id, "g1",
        "first echo pairs the first gateway row"
    );
    assert_eq!(
        round.calls[1].tool_use_id, "g2",
        "second echo pairs the second"
    );
    assert_eq!(
        merged.trace[1].calls[0].tool_use_id, "g3",
        "the residual is the LAST unconsumed gateway row"
    );
}

/// Issue #817 builtin quota (retires #820's tail C): a built-in echo
/// pairs through the SAME per-name quota as every gateway-served name --
/// no unconditional arm. When the gateway under-records the dispatch
/// (wire drift: the engine saw a call the gateway never wrote a row
/// for), the engine row stays instead of being silently dropped: the
/// audit surface never under-reports.
#[test]
fn merge_outcomes_builtin_quota_keeps_engine_row_when_gateway_under_recorded() {
    let gateway = gateway_outcome(Vec::new());
    let acp = acp_outcome(vec![trace_entry("a1", "explore", true)]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(
        merged.trace.len(),
        1,
        "the engine row survives the under-recorded builtin"
    );
    assert_eq!(merged.trace[0].calls[0].tool_use_id, "a1");
    assert_eq!(merged.trace[0].calls[0].name, "explore");
}

/// The contention pin (issue #817 review, Important 4): a namespaced
/// gateway row seats in BOTH the by-name map and the invoke pool, and
/// the slots are the single-consumption arbiter. A turn that echoes
/// the handle directly AND dispatches via `mcp_invoke` must still
/// consume each row exactly once -- the pool skips the index the
/// by-name arm already took, so neither dispatch double-renders and
/// no residual trails.
#[test]
fn merge_outcomes_same_handle_mixed_arms_pair_once() {
    let gateway = gateway_outcome(vec![
        trace_entry("g1", "mcp__duckdb__query_snapshot", true),
        trace_entry("g2", "mcp__duckdb__query_snapshot", false),
    ]);
    let acp = acp_outcome(vec![
        trace_entry("a1", "mcp__duckdb__query_snapshot", true),
        trace_entry("a2", "mcp_invoke", true),
    ]);
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(merged.trace.len(), 1, "one engine round, no residual");
    assert_eq!(merged.trace[0].calls.len(), 2, "one row per dispatch");
    assert_eq!(
        merged.trace[0].calls[0].tool_use_id, "g1",
        "the direct echo pairs the first row"
    );
    assert_eq!(
        merged.trace[0].calls[1].tool_use_id, "g2",
        "the invoke echo skips the stale index and pairs the second"
    );
}

/// The emptied-round guard: a round the pump itself left hollow (no
/// thinking, no prose, no calls) drops at the merge -- empty stays
/// empty, and the in-place replacement never empties or resurrects a
/// round (the rewrite orphaned this branch's pin; restored here).
#[test]
fn merge_outcomes_drops_hollow_engine_rounds() {
    let gateway = gateway_outcome(Vec::new());
    let acp = LoopOutcome {
        termination: Termination::Text("acp reply".into()),
        promotions: Vec::new(),
        usage: None,
        occupancy: None,
        stats: None,
        discovered_runtime: None,
        trace: vec![LoopRound {
            thinking: None,
            text: None,
            calls: Vec::new(),
        }],
    };
    let merged = merge_outcomes(gateway, acp);
    assert_eq!(merged.trace.len(), 0, "a hollow round drops");
}
