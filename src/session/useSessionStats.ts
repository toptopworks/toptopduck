import { useQuery } from "@tanstack/react-query";

import { conversation } from "../api";
import { COLD_START_SESSION_ID, sessionKeys } from "./queryKeys";
import { useLiveStats } from "./liveStats";
import type { StatsSnapshotPayload } from "../types/session";
import type { OccupancySnapshot, ThreadEntry, TokenUsage } from "../types/thread";

// Session-scope usage derivation (ADR-0164 Decision 3, P1): a pure sum over
// every Turn's `usage.total` (input + output, sub-agent subtotals already
// folded upstream by ADR-0129's compose) -- no stored aggregate, no second
// fact source. The cache-hit rate rides cache_read / input through the
// shared formatPercent throat in the view. The reading hides as a whole on
// no usage evidence, a zero bill, or a zero input total (no denominator).
//
// ADR-0164 Decision 7 (issue #1836): the live StatsSnapshot overlays the
// settled sum -- usage adds the current turn's main-chain total, stats add
// the current turn's timing facts, and the snapshot's occupancy supersedes
// the timeline's latest reading. The turn-end refetch converges to the
// persisted row.

/** The derived session-scope billing totals. */
export type SessionUsage = {
  /** Σ(input_tokens + output_tokens) -- the pill figure's basis. */
  total: number;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  /** Σ reasoning_tokens across turns that reported the split; null when no
   * turn ever did (the reasoning row hides). */
  reasoning: number | null;
};

/** The derived session-scope activity totals (ADR-0164 Decision 2/7): the
 * settled turns' `stats` sum plus the live snapshot's current turn. `null`
 * when no evidence exists (old sessions / pre-field turns / zero closed
 * steps) -- the activity pill hides whole. */
export type SessionStats = {
  /** Settled turns that closed at least one step (+ the live turn when it
   * has a closed step). */
  turns: number;
  steps: number;
  llmMs: number;
  toolMs: number;
  ttftMs: number;
  ttftSteps: number;
  decodeMs: number;
  decodeTokens: number;
};

/** Pure derivation over the timeline (+ the optional live snapshot). Null =
 * render no usage pill. The live usage is the current turn's main-chain
 * total: a delegated turn's sub-agent usage folds in only at settle. */
export function deriveSessionUsage(
  entries: readonly ThreadEntry[] | null,
  liveUsage?: TokenUsage | null,
): SessionUsage | null {
  if (entries == null) return null;
  let input = 0;
  let output = 0;
  let cacheRead = 0;
  let cacheWrite = 0;
  let reasoning = 0;
  let hasUsage = false;
  let hasReasoning = false;
  const add = (usage: TokenUsage) => {
    hasUsage = true;
    input += usage.input_tokens;
    output += usage.output_tokens;
    cacheRead += usage.cache_read_tokens;
    cacheWrite += usage.cache_write_tokens;
    if (usage.reasoning_tokens !== undefined) {
      hasReasoning = true;
      reasoning += usage.reasoning_tokens;
    }
  };
  for (const entry of entries) {
    if (entry.entry !== "Turn") continue;
    const usage = entry.data.usage?.total;
    if (usage == null) continue;
    add(usage);
  }
  if (liveUsage != null) add(liveUsage);
  if (!hasUsage) return null;
  const total = input + output;
  // Zero bill, or no input total to divide the cache-hit rate against: the
  // whole pill hides (ADR-0164 Decision 3's zero-input hide clause).
  if (total <= 0 || input <= 0) return null;
  return {
    total,
    input,
    output,
    cacheRead,
    cacheWrite,
    reasoning: hasReasoning ? reasoning : null,
  };
}

/** Pure derivation of the session activity totals (ADR-0164 Decision 2/7).
 * A turn counts only when it carries `stats` with `steps > 0` (the backend
 * records no stats for step-less turns; old sessions carry none at all); the
 * live snapshot adds the in-flight turn the same way. Null when total steps
 * are zero -- the activity pill does not render. */
export function deriveSessionStats(
  entries: readonly ThreadEntry[] | null,
  live?: StatsSnapshotPayload | null,
): SessionStats | null {
  if (entries == null) return null;
  const parts = [
    ...entries.flatMap((entry) =>
      entry.entry === "Turn" && entry.data.stats != null ? [entry.data.stats] : [],
    ),
    ...(live != null ? [live.stats] : []),
  ].filter((stats) => stats.steps > 0);
  if (parts.length === 0) return null;
  return parts.reduce<SessionStats>(
    (sum, stats) => ({
      turns: sum.turns + 1,
      steps: sum.steps + stats.steps,
      llmMs: sum.llmMs + stats.llm_ms,
      toolMs: sum.toolMs + stats.tool_ms,
      ttftMs: sum.ttftMs + stats.ttft_ms,
      ttftSteps: sum.ttftSteps + stats.ttft_steps,
      decodeMs: sum.decodeMs + stats.decode_ms,
      decodeTokens: sum.decodeTokens + stats.decode_tokens,
    }),
    {
      turns: 0,
      steps: 0,
      llmMs: 0,
      toolMs: 0,
      ttftMs: 0,
      ttftSteps: 0,
      decodeMs: 0,
      decodeTokens: 0,
    },
  );
}

/** Pure derivation of the session's context occupancy (ADR-0164 Decision 4/7,
 * issue #1890): the live snapshot's reading supersedes the settled timeline
 * while a turn is in flight; otherwise the latest timeline reading wins -- a
 * later turn without one does not erase it (an occupancy reading is a
 * reference figure, not a per-turn invariant). Null when there is no
 * evidence (null timeline / no reading ever landed). */
export function deriveOccupancy(
  entries: readonly ThreadEntry[] | null,
  liveOccupancy: OccupancySnapshot | null,
): OccupancySnapshot | null {
  if (entries == null) return null;
  if (liveOccupancy != null) return liveOccupancy;
  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i];
    if (entry.entry === "Turn" && entry.data.occupancy != null) {
      return entry.data.occupancy;
    }
  }
  return null;
}

/** The shell-side subscription shared with SessionPane's query owner (one
 * key, one fetch, staleTime Infinity): this hook adds a reader, never a
 * second request. The disabled form (cold start) rides the shared inert
 * sentinel and never fetches. The live snapshot rides the live stats channel
 * (written by useTurnFlow's phase listener, cleared at submit / settle). */
export function useSessionStats(sessionId: string | null): {
  usage: SessionUsage | null;
  stats: SessionStats | null;
  occupancy: OccupancySnapshot | null;
} {
  const { data } = useQuery({
    queryKey: sessionKeys.thread(sessionId ?? COLD_START_SESSION_ID),
    queryFn: () => conversation(sessionId ?? COLD_START_SESSION_ID),
    enabled: sessionId != null,
  });
  const live = useLiveStats(sessionId);
  const entries = data ?? null;
  return {
    usage: deriveSessionUsage(entries, live?.usage),
    stats: deriveSessionStats(entries, live),
    occupancy: deriveOccupancy(entries, live?.occupancy ?? null),
  };
}
