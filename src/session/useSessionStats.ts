import { useQuery } from "@tanstack/react-query";

import { conversation } from "../api";
import { COLD_START_SESSION_ID, sessionKeys } from "./queryKeys";
import type { ThreadEntry } from "../types/thread";

// Session-scope usage derivation (ADR-0164 Decision 3, P1): a pure sum over
// every Turn's `usage.total` (input + output, sub-agent subtotals already
// folded upstream by ADR-0129's compose) -- no stored aggregate, no second
// fact source. The cache-hit rate rides cache_read / input through the
// shared formatPercent throat in the view. The reading hides as a whole on
// no usage evidence, a zero bill, or a zero input total (no denominator).

/** The derived session-scope billing totals. */
export type SessionUsage = {
  /** Σ(input_tokens + output_tokens) -- the pill figure's basis. */
  total: number;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  /** input − cache_read − cache_write, floored at 0 (additive bucket). */
  uncachedInput: number;
  /** Σ reasoning_tokens across turns that reported the split; null when no
   * turn ever did (the reasoning sub-row hides). */
  reasoning: number | null;
};

/** Pure derivation over the timeline. Null = render no usage pill. */
export function deriveSessionUsage(
  entries: readonly ThreadEntry[] | null,
): SessionUsage | null {
  if (entries == null) return null;
  let input = 0;
  let output = 0;
  let cacheRead = 0;
  let cacheWrite = 0;
  let reasoning = 0;
  let hasUsage = false;
  let hasReasoning = false;
  for (const entry of entries) {
    if (entry.entry !== "Turn") continue;
    const usage = entry.data.usage?.total;
    if (usage == null) continue;
    hasUsage = true;
    input += usage.input_tokens;
    output += usage.output_tokens;
    cacheRead += usage.cache_read_tokens;
    cacheWrite += usage.cache_write_tokens;
    if (usage.reasoning_tokens !== undefined) {
      hasReasoning = true;
      reasoning += usage.reasoning_tokens;
    }
  }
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
    uncachedInput: Math.max(0, input - cacheRead - cacheWrite),
    reasoning: hasReasoning ? reasoning : null,
  };
}

/** The shell-side subscription shared with SessionPane's query owner (one
 * key, one fetch, staleTime Infinity): this hook adds a reader, never a
 * second request. The disabled form (cold start) rides the shared inert
 * sentinel and never fetches. */
export function useSessionStats(sessionId: string | null): {
  entries: readonly ThreadEntry[] | null;
  usage: SessionUsage | null;
} {
  const { data } = useQuery({
    queryKey: sessionKeys.thread(sessionId ?? COLD_START_SESSION_ID),
    queryFn: () => conversation(sessionId ?? COLD_START_SESSION_ID),
    enabled: sessionId != null,
  });
  const entries = data ?? null;
  return { entries, usage: deriveSessionUsage(entries) };
}
