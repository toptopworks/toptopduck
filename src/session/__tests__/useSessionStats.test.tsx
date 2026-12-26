// Session-scope derivation pins (ADR-0164): the usage sum over every Turn's
// usage.total with its no-evidence / zero-bill hide shapes and the summed
// usage facts the shared bucket rows derive from (Decision 3); the stats
// derivation and the occupancy rules, live-snapshot supersession and
// latest-reading-wins (Decisions 2/4/7); and the shell subscription's cache
// plumb (the SessionPane owner key, no second fetch) plus the live stats
// channel overlay.

import { afterEach, describe, expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import {
  deriveOccupancy,
  deriveSessionStats,
  deriveSessionUsage,
  useSessionStats,
} from "../useSessionStats";
import { conversation } from "../../api";
import { sessionKeys } from "../queryKeys";
import { clearAllLiveStats, clearLiveStats, publishLiveStats } from "../liveStats";
import type { ThreadEntry, TokenUsage, TurnRecord } from "../../types/thread";

vi.mock("../../api", () => ({ conversation: vi.fn() }));

afterEach(() => {
  clearAllLiveStats();
});

function turnEntry(over: Partial<TurnRecord> = {}): ThreadEntry {
  const record: TurnRecord = {
    question: "问",
    outcome: {
      kind: "Textual",
      data: { text_kind: "Agent", body: "答", assumption: null },
    },
    trace: [],
    provenance: { skills: [] },
    ...over,
  };
  return { entry: "Turn", data: record };
}

function usage(over: Partial<TokenUsage> = {}): TokenUsage {
  return {
    input_tokens: 1000,
    cache_read_tokens: 400,
    cache_write_tokens: 100,
    output_tokens: 500,
    ...over,
  };
}

describe("deriveSessionUsage (ADR-0164 Decision 3)", () => {
  it("sums every usage-bearing turn's usage.total into the session buckets", () => {
    const result = deriveSessionUsage([
      turnEntry({ usage: { total: usage() } }),
      turnEntry({
        usage: {
          total: usage({
            input_tokens: 2000,
            cache_read_tokens: 1000,
            cache_write_tokens: 0,
            output_tokens: 700,
            reasoning_tokens: 30,
          }),
        },
      }),
    ]);
    expect(result).toEqual({
      total: 4200,
      input: 3000,
      output: 1200,
      cacheRead: 1400,
      cacheWrite: 100,
      reasoning: 30,
    });
  });

  it("keeps reasoning null when no turn reports the field", () => {
    const result = deriveSessionUsage([turnEntry({ usage: { total: usage() } })]);
    expect(result?.reasoning).toBeNull();
  });

  it("keeps a reported zero reasoning sum as 0 instead of folding to null", () => {
    const result = deriveSessionUsage([
      turnEntry({ usage: { total: usage({ reasoning_tokens: 0 }) } }),
    ]);
    expect(result?.reasoning).toBe(0);
  });

  it("skips non-Turn entries -- a mixed timeline sums only the turns", () => {
    const source: ThreadEntry = {
      entry: "Source",
      data: { kind: "Added", reference_name: "ref-1", display_name: "A source" },
    };
    const result = deriveSessionUsage([
      source,
      turnEntry({ usage: { total: usage() } }),
      source,
    ]);
    expect(result?.total).toBe(1500);
    expect(result?.cacheRead).toBe(400);
  });

  it("hides the whole reading with no evidence or a zero bill", () => {
    expect(deriveSessionUsage(null)).toBeNull();
    expect(deriveSessionUsage([])).toBeNull();
    expect(deriveSessionUsage([turnEntry()])).toBeNull();
    expect(
      deriveSessionUsage([
        turnEntry({
          usage: {
            total: usage({
              input_tokens: 0,
              cache_read_tokens: 0,
              cache_write_tokens: 0,
              output_tokens: 0,
            }),
          },
        }),
      ]),
    ).toBeNull();
  });

  it("hides the reading when input_tokens sums to zero (no cache-hit denominator)", () => {
    expect(
      deriveSessionUsage([
        turnEntry({
          usage: {
            total: usage({
              input_tokens: 0,
              cache_read_tokens: 0,
              cache_write_tokens: 0,
              output_tokens: 500,
            }),
          },
        }),
      ]),
    ).toBeNull();
  });
});

describe("useSessionStats shell subscription (ADR-0164)", () => {
  function renderStats(sessionId: string | null, prefill?: readonly ThreadEntry[]) {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false, staleTime: Infinity } },
    });
    if (prefill != null) {
      queryClient.setQueryData(sessionKeys.thread("sess-1"), prefill);
    }
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    );
    return { ...renderHook(() => useSessionStats(sessionId), { wrapper }), queryClient };
  }

  it("derives from the SessionPane owner cache key without a second fetch", () => {
    const entries = [turnEntry({ usage: { total: usage() } })];
    const { result } = renderStats("sess-1", entries);
    expect(result.current.usage?.total).toBe(1500);
    expect(vi.mocked(conversation)).not.toHaveBeenCalled();
  });

  it("cold start yields null readings and never fetches", () => {
    const { result } = renderStats(null);
    expect(result.current.usage).toBeNull();
    expect(result.current.stats).toBeNull();
    expect(result.current.occupancy).toBeNull();
    expect(vi.mocked(conversation)).not.toHaveBeenCalled();
  });

  it("re-derives when the shared cache updates after mount", async () => {
    const { result, queryClient } = renderStats("sess-1", [
      turnEntry({ usage: { total: usage() } }),
    ]);
    expect(result.current.usage?.total).toBe(1500);
    // react-query batches cache notifications and React schedules the
    // re-render asynchronously, so the updated derive is awaited, not
    // assumed synchronous with the cache write.
    act(() => {
      queryClient.setQueryData(sessionKeys.thread("sess-1"), [
        turnEntry({
          usage: { total: usage({ input_tokens: 2000, output_tokens: 1000 }) },
        }),
      ]);
    });
    await waitFor(() => expect(result.current.usage?.total).toBe(3000));
    expect(vi.mocked(conversation)).not.toHaveBeenCalled();
  });
});

describe("deriveSessionStats (ADR-0164 Decision 2/7)", () => {
  const stats = (
    over: Partial<import("../../types/thread").TurnStats> = {},
  ) => ({
    steps: 2,
    llm_ms: 1000,
    tool_ms: 200,
    ttft_ms: 300,
    ttft_steps: 2,
    decode_ms: 500,
    decode_tokens: 100,
    ...over,
  });

  it("sums stats-bearing turns and ignores pre-field turns", () => {
    const result = deriveSessionStats([
      turnEntry({ stats: stats() }),
      turnEntry(),
      turnEntry({
        stats: stats({
          steps: 1,
          llm_ms: 500,
          tool_ms: 0,
          ttft_ms: 100,
          ttft_steps: 1,
          decode_ms: 200,
          decode_tokens: 40,
        }),
      }),
    ]);
    expect(result).toEqual({
      turns: 2,
      steps: 3,
      llmMs: 1500,
      toolMs: 200,
      ttftMs: 400,
      ttftSteps: 3,
      decodeMs: 700,
      decodeTokens: 140,
    });
  });

  it("hides for old sessions / zero-step evidence", () => {
    expect(deriveSessionStats(null)).toBeNull();
    expect(deriveSessionStats([])).toBeNull();
    expect(deriveSessionStats([turnEntry()])).toBeNull();
    expect(deriveSessionStats([turnEntry({ stats: stats({ steps: 0 }) })])).toBeNull();
  });

  it("overlays the live snapshot on top of the settled sum", () => {
    const result = deriveSessionStats([turnEntry({ stats: stats() })], {
      stats: stats({ steps: 1, llm_ms: 700, tool_ms: 30, ttft_ms: 50, ttft_steps: 1, decode_ms: 300, decode_tokens: 60 }),
    });
    expect(result).toEqual({
      turns: 2,
      steps: 3,
      llmMs: 1700,
      toolMs: 230,
      ttftMs: 350,
      ttftSteps: 3,
      decodeMs: 800,
      decodeTokens: 160,
    });
  });

  it("returns the live turn alone when no settled stats exist yet", () => {
    const result = deriveSessionStats([], {
      stats: stats({ steps: 1, llm_ms: 400, tool_ms: 0, ttft_ms: 20, ttft_steps: 1, decode_ms: 100, decode_tokens: 10 }),
    });
    expect(result?.turns).toBe(1);
    expect(result?.steps).toBe(1);
  });

  it("ignores a live snapshot with no closed step", () => {
    expect(
      deriveSessionStats([], { stats: stats({ steps: 0 }) }),
    ).toBeNull();
  });
});

describe("deriveSessionUsage live overlay (ADR-0164 Decision 7)", () => {
  it("adds the live turn's main-chain usage to the settled sum", () => {
    const result = deriveSessionUsage([turnEntry({ usage: { total: usage() } })], usage({
      input_tokens: 1000,
      cache_read_tokens: 0,
      cache_write_tokens: 0,
      output_tokens: 500,
    }));
    expect(result?.input).toBe(2000);
    expect(result?.output).toBe(1000);
    expect(result?.total).toBe(3000);
  });

  it("shows a live-only reading when no settled usage exists yet", () => {
    const result = deriveSessionUsage([], usage());
    expect(result?.total).toBe(1500);
    expect(result?.cacheRead).toBe(400);
  });
});

describe("deriveOccupancy (ADR-0164 Decision 4/7)", () => {
  it("returns null when the timeline is missing or carries no reading", () => {
    expect(deriveOccupancy(null, null)).toBeNull();
    expect(deriveOccupancy([], null)).toBeNull();
    expect(deriveOccupancy([turnEntry()], null)).toBeNull();
    // The old ring contract: a missing timeline hides even a live reading.
    expect(
      deriveOccupancy(null, { tokens: 90_000, limit: 200_000 }),
    ).toBeNull();
  });

  it("lets the live snapshot supersede the settled timeline", () => {
    expect(
      deriveOccupancy(
        [turnEntry({ occupancy: { tokens: 10_000, limit: 200_000 } })],
        { tokens: 90_000, limit: 200_000 },
      ),
    ).toEqual({ tokens: 90_000, limit: 200_000 });
  });

  it("keeps the latest settled reading -- a later turn without one does not erase it", () => {
    expect(
      deriveOccupancy(
        [
          turnEntry({ occupancy: { tokens: 10_000, limit: 200_000 } }),
          turnEntry({ occupancy: { tokens: 20_000, limit: 200_000 } }),
          turnEntry(),
        ],
        null,
      ),
    ).toEqual({ tokens: 20_000, limit: 200_000 });
  });
});

describe("useSessionStats live snapshot subscription (ADR-0164 Decision 7)", () => {
  it("overlays the live snapshot from the channel and falls back when cleared", async () => {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false, staleTime: Infinity } },
    });
    queryClient.setQueryData(sessionKeys.thread("sess-1"), [
      turnEntry({ usage: { total: usage() } }),
    ]);
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    );
    const { result } = renderHook(() => useSessionStats("sess-1"), { wrapper });
    expect(result.current.stats).toBeNull();
    expect(result.current.occupancy).toBeNull();
    expect(result.current.usage?.total).toBe(1500);

    const live = {
      stats: {
        steps: 1,
        llm_ms: 800,
        tool_ms: 0,
        ttft_ms: 100,
        ttft_steps: 1,
        decode_ms: 300,
        decode_tokens: 60,
      },
      usage: usage({ input_tokens: 1000, output_tokens: 500, cache_read_tokens: 0, cache_write_tokens: 0 }),
      occupancy: { tokens: 90_000, limit: 200_000 },
    };
    act(() => {
      publishLiveStats("sess-1", live);
    });
    await waitFor(() => expect(result.current.stats?.steps).toBe(1));
    expect(result.current.stats?.turns).toBe(1);
    expect(result.current.usage?.total).toBe(3000);
    expect(result.current.occupancy).toEqual({ tokens: 90_000, limit: 200_000 });

    act(() => {
      clearLiveStats("sess-1");
    });
    await waitFor(() => expect(result.current.stats).toBeNull());
    expect(result.current.usage?.total).toBe(1500);
    expect(result.current.occupancy).toBeNull();
    expect(vi.mocked(conversation)).not.toHaveBeenCalled();
  });
});
