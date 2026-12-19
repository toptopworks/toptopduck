// Session-scope usage derivation pins (ADR-0164 Decision 3): the pure sum
// over every Turn's usage.total, the no-evidence / zero-bill hide shapes,
// the additive bucket closure inputs, and the shell subscription's cache
// plumb (the SessionPane owner key, no second fetch).

import { describe, expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { deriveSessionUsage, useSessionStats } from "../useSessionStats";
import { conversation } from "../../api";
import { sessionKeys } from "../queryKeys";
import type { ThreadEntry, TokenUsage, TurnRecord } from "../../types/thread";

vi.mock("../../api", () => ({ conversation: vi.fn() }));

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
      uncachedInput: 1500,
      reasoning: 30,
    });
  });

  it("keeps reasoning null when no turn reports the field", () => {
    const result = deriveSessionUsage([turnEntry({ usage: { total: usage() } })]);
    expect(result?.reasoning).toBeNull();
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

  it("floors uncached input at zero when cache buckets exceed the input total", () => {
    const result = deriveSessionUsage([
      turnEntry({
        usage: {
          total: usage({
            input_tokens: 100,
            cache_read_tokens: 80,
            cache_write_tokens: 50,
            output_tokens: 10,
          }),
        },
      }),
    ]);
    expect(result?.uncachedInput).toBe(0);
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
    expect(result.current.entries).toEqual(entries);
    expect(result.current.usage?.total).toBe(1500);
    expect(vi.mocked(conversation)).not.toHaveBeenCalled();
  });

  it("cold start yields null entries + usage and never fetches", () => {
    const { result } = renderStats(null);
    expect(result.current.entries).toBeNull();
    expect(result.current.usage).toBeNull();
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
