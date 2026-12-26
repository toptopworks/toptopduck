//! Per-turn execution timing collection (ADR-0164 Decision 2/7): the built-in
//! loop's [`TurnStats`] accumulator plus the boundary snapshot emitter.
//!
//! Two threads feed the hub: the driver's event fold (round-trip open /
//! first token / close) and the main phase sink (tool start after the
//! approval gate -> result settled). All state sits behind one mutex so the
//! snapshot emitted at either boundary carries a coherent whole value.
//!
//! Timing rules (ADR-0164 Decision 2, verbatim):
//! - step = one closed model round-trip (failures / cancels / max-tokens
//!   included); a round-trip is armed when the request is about to be polled
//!   (or the previous batch's result settles) and opened at the fold's first
//!   streamed item.
//! - `llm_ms` = round-trip start -> final assistant message (a round-trip
//!   closed without a message contributes a step but no time).
//! - `tool_ms` = post-gate `ToolCallStarted` -> `ToolCallCompleted`.
//! - `ttft_ms` = round-trip start -> first non-empty token.
//! - `decode_ms` / `decode_tokens` = first token -> round close, only on
//!   round-trips that reported usage.
//!
//! The clock is injectable so unit tests pin exact readings.

use std::sync::Mutex;

use crate::model::{OccupancySnapshot, TokenUsage, TurnPhase, TurnStats};
use crate::util::ClockFn;

#[derive(Default)]
struct Inner {
    stats: TurnStats,
    usage: Option<TokenUsage>,
    occupancy: Option<OccupancySnapshot>,
    /// When the next round-trip's request is about to start (armed by the
    /// driver before polling a fresh stream / by the fold when a tool result
    /// settles).
    armed_round_start: Option<u64>,
    /// The active round-trip's start (consumed from `armed_round_start`).
    round_start: Option<u64>,
    /// The active round-trip's first token, once observed.
    first_token: Option<u64>,
    /// The active main-chain tool call's post-gate start.
    tool_start: Option<u64>,
}

/// The shared built-in-turn stats accumulator + snapshot builder.
pub(crate) struct StatsHub {
    inner: Mutex<Inner>,
    clock: ClockFn,
    model_name: Option<String>,
}

impl StatsHub {
    pub(crate) fn new(clock: ClockFn, model_name: Option<String>) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            clock,
            model_name,
        }
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Arm the next round-trip's start: the request is about to be polled.
    pub(crate) fn arm_round(&self) {
        let now = self.now();
        let mut inner = self.inner.lock().expect("stats lock poisoned");
        inner.armed_round_start = Some(now);
    }

    /// Open the active round-trip at the fold's first streamed item: consumes
    /// the armed start when one exists (the real request-start timestamp),
    /// else starts now.
    pub(crate) fn open_round(&self) {
        let now = self.now();
        let mut inner = self.inner.lock().expect("stats lock poisoned");
        inner.round_start = Some(inner.armed_round_start.take().unwrap_or(now));
        inner.first_token = None;
    }

    /// Record the active round-trip's first non-empty token (idempotent: only
    /// the first call counts).
    pub(crate) fn note_first_token(&self) {
        let now = self.now();
        let mut inner = self.inner.lock().expect("stats lock poisoned");
        if inner.round_start.is_some() && inner.first_token.is_none() {
            inner.first_token = Some(now);
        }
    }

    /// Close the active round-trip. `with_message` is false for round-trips
    /// closed by a cancel / failure path with no final assistant message:
    /// the step still counts, `llm_ms` and decode speed do not.
    pub(crate) fn close_round(
        &self,
        with_message: bool,
        round_usage: Option<TokenUsage>,
        total_usage: Option<TokenUsage>,
        occupancy: Option<OccupancySnapshot>,
    ) {
        let now = self.now();
        let mut inner = self.inner.lock().expect("stats lock poisoned");
        if let Some(start) = inner.round_start.take() {
            inner.stats.steps = inner.stats.steps.saturating_add(1);
            if with_message {
                inner.stats.llm_ms = inner.stats.llm_ms.saturating_add(now.saturating_sub(start));
            }
            if let Some(first) = inner.first_token.take() {
                inner.stats.ttft_ms = inner
                    .stats
                    .ttft_ms
                    .saturating_add(first.saturating_sub(start));
                inner.stats.ttft_steps = inner.stats.ttft_steps.saturating_add(1);
                if with_message {
                    if let Some(usage) = round_usage {
                        inner.stats.decode_ms = inner
                            .stats
                            .decode_ms
                            .saturating_add(now.saturating_sub(first));
                        inner.stats.decode_tokens = inner
                            .stats
                            .decode_tokens
                            .saturating_add(usage.output_tokens);
                    }
                }
            }
        }
        inner.usage = total_usage;
        inner.occupancy = occupancy;
    }

    /// Observe one main-chain phase for the post-gate tool timing (a
    /// `DelegationSubEvent` wrapper never matches -- the sub-agent's inner
    /// calls are not main-chain tool time). A gate-denied call fires only
    /// `ToolCallCompleted` (no start) and adds nothing.
    pub(crate) fn observe_tool_phase(&self, phase: &TurnPhase) {
        match phase {
            TurnPhase::ToolCallStarted { .. } => {
                let now = self.now();
                let mut inner = self.inner.lock().expect("stats lock poisoned");
                inner.tool_start = Some(now);
            }
            TurnPhase::ToolCallCompleted(_) => {
                let now = self.now();
                let mut inner = self.inner.lock().expect("stats lock poisoned");
                if let Some(start) = inner.tool_start.take() {
                    inner.stats.tool_ms = inner
                        .stats
                        .tool_ms
                        .saturating_add(now.saturating_sub(start));
                }
            }
            _ => {}
        }
    }

    /// Build the boundary snapshot phase: the complete accumulated stats plus
    /// the latest usage / occupancy (the occupancy denominator stamps off the
    /// serving model, the same catalog rule the settle uses).
    pub(crate) fn snapshot_phase(&self) -> TurnPhase {
        let (stats, usage, mut occupancy) = {
            let inner = self.inner.lock().expect("stats lock poisoned");
            (inner.stats, inner.usage, inner.occupancy)
        };
        if let Some(snapshot) = occupancy.as_mut() {
            crate::provider::context_window::stamp(snapshot, self.model_name.as_deref());
        }
        TurnPhase::StatsSnapshot {
            stats,
            usage,
            occupancy,
        }
    }

    /// The turn's persisted stats: `None` when no round-trip closed (a turn
    /// with no model call records no `TurnStats` at all).
    pub(crate) fn final_stats(&self) -> Option<TurnStats> {
        let stats = self.inner.lock().expect("stats lock poisoned").stats;
        (stats.steps > 0).then_some(stats)
    }
}
