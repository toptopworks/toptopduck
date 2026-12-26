//! The gateway/ACP outcome merge species (ADR-0085 trace merge, issue #299
//! slice 9c): where the gateway's authoritative dispatch records
//! (`GatewayOutcome`) -- the MCP server the external runtime's bridge
//! connects back to -- and the external ACP engine's loop stream
//! (`LoopOutcome`) fold into one turn record. `merge_outcomes` pairs gateway
//! rows with engine echoes (by name or through the `mcp_invoke` pool) so one
//! call is one audited row. Deterministic functions only -- no row reads,
//! persistence, or turn driving. The projection onto the turn-record outcome
//! stays in the session domain (`session::outcome_projection`). The two merge
//! warnings keep the pre-move target `toptopduck::session` so log filtering
//! stays continuous across the lift (same rationale as the panic renderer's
//! dispatch target).

use std::collections::{HashMap, VecDeque};

use crate::model::Promotion;

use super::loop_contract::{LoopOutcome, LoopRound, TraceEntry};
use super::naming::{is_namespaced, META_INVOKE};

/// The trace + promotions a serve collected from the bridge's tool calls
/// (ADR-0078 cross-runtime trace contract). The turn assembler (slice 9c)
/// merges this with the built-in loop's output shape verbatim.
#[derive(Debug, Default)]
pub struct GatewayOutcome {
    pub trace: Vec<TraceEntry>,
    pub promotions: Vec<Promotion>,
}

/// Merge the gateway's per-connection outcome with the ACP engine's loop
/// outcome into one [`LoopOutcome`] (issue #299 slice 9c, ADR-0085 +
/// ADR-0078).
///
/// A gateway-served tool appears in BOTH sources -- the gateway's
/// `tools/call` dispatch record (authoritative, ADR-0076 audit) and the
/// engine's own tool-call notification (the ACP `session/update`, codex
/// `mcp_tool_call`, claude `tool_use` echo -- one merge point, one pairing
/// semantics for all three paths, issue #820). The gateway record wins by
/// REPLACING the echo IN ITS ROUND (issue #817): the paired engine row
/// keeps only its position, every field comes from the gateway row (it ran
/// the call, so its success flag + excerpt are the truth), and the settled
/// read order inside each round stays thinking -> prose -> calls. The
/// pairing is one of two arms:
/// - by name: meta catalog / skill / CLI-registration / built-in calls are
///   recorded under the tool's own name, so a same-named echo pairs
///   directly, one per row under that name (issue #673's registration
///   case is now this arm -- registrations no longer get a special-cased
///   vocabulary; built-ins pair through it too, issue #817 retired the
///   unconditional arm);
/// - by the `mcp_invoke` pool: an external dispatch is recorded under the
///   RESOLVED namespaced handle (the fall-through renames before
///   recording, ADR-0105), so the `mcp_invoke` echo pairs against the
///   turn's namespaced-row total instead. Both arms consume their rows
///   FIFO in gateway trace order.
///
/// An engine row the gateway cannot account for stays silently -- the
/// runtime's own work (bash / edit / etc. never touch the gateway), wire
/// drift for a built-in the gateway under-recorded, or a call the
/// gateway deliberately recorded nothing for (issue #1244's accepted
/// boundary); a same-named row
/// past the gateway's count stays too, with a warn -- a name collision is
/// a suspicion, not proof, and the audit surface never silently
/// under-reports. A gateway row no echo consumed (wire drift, a CLI that
/// never reports its calls) trails the engine rounds as one flat residual
/// round -- never swallowed. Promotions are gateway-only (the ACP engine
/// leaves them empty by design, slice 9a); termination is ACP-only
/// (the gateway serves tools, it does not produce a turn termination).
///
/// A real ACP CLI drive (e.g. antigravity-cli) re-names MCP tool calls in its
/// `session/update` notifications (the canonical `mcp__<server>__` form or
/// the `<server>_<tool>` flattening observed on the retired gemini-cli, issue
/// #1222; presumed inherited by antigravity-cli pending the real-CLI E2E
/// tracked by #342); the ACP fold layer normalizes those titles to the bare
/// name before they reach this merge, so the by-name pairing still hits. The
/// slice 9c integration test drives a fake CLI that replays the observed
/// renamed shapes; real-CLI naming is verified in the manual E2E checklist.
pub fn merge_outcomes(gateway: GatewayOutcome, mut acp: LoopOutcome) -> LoopOutcome {
    acp.promotions = gateway.promotions;
    // ADR-0103 (issues #608 + #611, calibrated by #817): the gateway's
    // authoritative rows replace the engine's echo rows IN PLACE -- a paired
    // engine row keeps only its position inside its round, every field comes
    // from the gateway row (whole-row replacement), so the settled read
    // order inside each round is thinking -> prose -> calls. There is no
    // leading all-gateway round. A gateway row with no engine counterpart
    // (wire drift, a CLI that never reports its calls) is never swallowed:
    // the unconsumed rows trail the engine rounds as one flat fallback
    // round -- the audit surface never under-reports.
    // Pairing (issue #820's unified vocabulary): every gateway row queues
    // under its own name, consumed FIFO in trace order -- built-in names
    // pair through the same per-name quota as every gateway-served name, no
    // unconditional arm. An `mcp_invoke` echo cannot pair by name (the
    // gateway's fall-through records the row under the RESOLVED namespaced
    // handle, ADR-0105), so it instead consumes the turn's namespaced-row
    // pool in the same FIFO order. Every namespaced row counts regardless
    // of result: a denied call is still a real dispatch the gateway
    // recorded (ADR-0085). An echo whose arm has nothing left keeps the
    // engine row with a warn; a name the gateway has NO row under stays
    // silently -- the runtime's own work for a native tool name, wire
    // drift for a built-in the gateway under-recorded, or a call the
    // gateway deliberately recorded nothing for (issue #1244's accepted
    // live/settle boundary, detailed at the keep arms below).
    let mut by_name: HashMap<String, VecDeque<usize>> = HashMap::new();
    let mut invoke_pool: VecDeque<usize> = VecDeque::new();
    for (index, entry) in gateway.trace.iter().enumerate() {
        if is_namespaced(&entry.name) {
            invoke_pool.push_back(index);
        }
        by_name
            .entry(entry.name.clone())
            .or_default()
            .push_back(index);
    }
    let mut slots: Vec<Option<TraceEntry>> = gateway.trace.into_iter().map(Some).collect();
    let mut rounds = Vec::new();
    for mut round in std::mem::take(&mut acp.trace) {
        // A row the gateway can account for is the gateway's to report: an
        // `mcp_invoke` echo takes one pool row, a same-named row takes the
        // name's next queued row. A name the gateway has NO row under stays
        // silently -- the runtime's own work for a native tool name, wire
        // drift for a built-in the gateway under-recorded, or a call the
        // gateway deliberately recorded nothing for (issue #1244): a
        // resolution-refused call answers ahead of the gate with no trace
        // row (the call never reached a tool), and a call suspended at the
        // approval gate when the turn cancels lands nothing either (the
        // gate returns `GateCancelled`, the bridge gets its error). Either
        // way the row is real, so it stays -- for the zero-record
        // scenarios it is the turn's only record, the engine-side fact
        // that the model emitted the call and self-corrected off the
        // error -- and past the queued rows it stays with a warn (the
        // audit surface never silently under-reports). Live carries no
        // row for those scenarios; the turn-end refresh materializes
        // this one -- an accepted boundary, not a defect.
        round.calls = round
            .calls
            .into_iter()
            .map(|entry| {
                if entry.name == META_INVOKE {
                    return match take_next_queued(&mut slots, &mut invoke_pool) {
                        Some(gateway_row) => gateway_row,
                        None => {
                            log::warn!(
                                target: "toptopduck::session",
                                "engine `mcp_invoke` row past the gateway's namespaced-row \
                                 count this turn; keeping the row (likely an external-runtime \
                                 tool of the same name)"
                            );
                            entry
                        }
                    };
                }
                match by_name.get_mut(entry.name.as_str()) {
                    Some(queue) => match take_next_queued(&mut slots, queue) {
                        Some(gateway_row) => gateway_row,
                        None => {
                            log::warn!(
                                target: "toptopduck::session",
                                "engine tool-call row `{}` past the gateway's recorded count \
                                 for the name; keeping the row (likely an external-runtime \
                                 tool of the same name)",
                                entry.name
                            );
                            entry
                        }
                    },
                    None => entry,
                }
            })
            .collect();
        let emptied = round.calls.is_empty() && round.thinking.is_none() && round.text.is_none();
        if !emptied {
            rounds.push(round);
        }
    }
    rounds.extend(LoopRound::flat_wrap(slots.into_iter().flatten().collect()));
    acp.trace = rounds;
    acp
}

/// Take the next live gateway row a pairing queue can supply, skipping
/// indexes the sibling arm already consumed: every namespaced row seats in
/// BOTH the by-name map and the invoke pool, and the slots are the
/// single-consumption arbiter between the arms. A popped index whose slot
/// is empty means the other arm took that row, not that the gateway
/// under-recorded, so the queue advances past it instead of warning.
fn take_next_queued(
    slots: &mut [Option<TraceEntry>],
    queue: &mut VecDeque<usize>,
) -> Option<TraceEntry> {
    while let Some(index) = queue.pop_front() {
        if let Some(gateway_row) = slots[index].take() {
            return Some(gateway_row);
        }
    }
    None
}

#[cfg(test)]
mod tests;
