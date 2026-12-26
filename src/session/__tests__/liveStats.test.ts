// The live stats channel pins (ADR-0164 Decision 7, issue #1890): publish /
// get / clear / clearAll semantics, per-session isolation, subscriber
// notification + unsubscribe, and the null-session read.

import { afterEach, describe, expect, it, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";

import {
  clearAllLiveStats,
  clearLiveStats,
  getLiveStats,
  publishLiveStats,
  useLiveStats,
} from "../liveStats";
import type { StatsSnapshotPayload } from "../../types/session";

function snapshot(steps: number): StatsSnapshotPayload {
  return {
    stats: {
      steps,
      llm_ms: 100,
      tool_ms: 0,
      ttft_ms: 10,
      ttft_steps: 1,
      decode_ms: 50,
      decode_tokens: 20,
    },
  };
}

afterEach(() => {
  clearAllLiveStats();
});

describe("liveStats channel", () => {
  it("publishes the last snapshot per session and reads it back", () => {
    const first = snapshot(1);
    const second = snapshot(2);
    publishLiveStats("s1", first);
    expect(getLiveStats("s1")).toBe(first);
    publishLiveStats("s1", second);
    expect(getLiveStats("s1")).toBe(second);
  });

  it("isolates sessions from each other", () => {
    publishLiveStats("s1", snapshot(1));
    publishLiveStats("s2", snapshot(2));
    expect(getLiveStats("s1")?.stats.steps).toBe(1);
    expect(getLiveStats("s2")?.stats.steps).toBe(2);
    clearLiveStats("s1");
    expect(getLiveStats("s1")).toBeNull();
    expect(getLiveStats("s2")?.stats.steps).toBe(2);
  });

  it("returns null for an absent session and for the null session", () => {
    expect(getLiveStats("missing")).toBeNull();
    expect(getLiveStats(null)).toBeNull();
  });

  it("clears one session without touching others, and clearAll empties all", () => {
    publishLiveStats("s1", snapshot(1));
    publishLiveStats("s2", snapshot(2));
    clearLiveStats("s1");
    expect(getLiveStats("s1")).toBeNull();
    expect(getLiveStats("s2")).not.toBeNull();
    clearAllLiveStats();
    expect(getLiveStats("s2")).toBeNull();
  });

  it("notifies only the session's subscribers on publish / clear", () => {
    const s1 = vi.fn();
    const s2 = vi.fn();
    const hook1 = renderHook(() => {
      const value = useLiveStats("s1");
      s1(value?.stats.steps ?? null);
      return value;
    });
    const hook2 = renderHook(() => {
      const value = useLiveStats("s2");
      s2(value?.stats.steps ?? null);
      return value;
    });
    s1.mockClear();
    s2.mockClear();

    act(() => {
      publishLiveStats("s1", snapshot(3));
    });
    expect(hook1.result.current?.stats.steps).toBe(3);
    expect(hook2.result.current).toBeNull();
    expect(s1).toHaveBeenCalled();
    expect(s2).not.toHaveBeenCalled();

    act(() => {
      clearLiveStats("s1");
    });
    expect(hook1.result.current).toBeNull();
  });

  it("stops notifying an unsubscribed component", () => {
    const renders = vi.fn();
    const { result, unmount } = renderHook(() => {
      renders();
      return useLiveStats("s1");
    });
    act(() => {
      publishLiveStats("s1", snapshot(1));
    });
    expect(result.current?.stats.steps).toBe(1);
    const before = renders.mock.calls.length;
    unmount();
    act(() => {
      publishLiveStats("s1", snapshot(2));
      clearLiveStats("s1");
      clearAllLiveStats();
    });
    expect(renders.mock.calls.length).toBe(before);
  });

  it("notifies every subscriber on clearAll", () => {
    const s1 = vi.fn();
    const s2 = vi.fn();
    const hook1 = renderHook(() => {
      const value = useLiveStats("s1");
      s1(value?.stats.steps ?? null);
      return value;
    });
    const hook2 = renderHook(() => {
      const value = useLiveStats("s2");
      s2(value?.stats.steps ?? null);
      return value;
    });
    const second = snapshot(2);
    act(() => {
      publishLiveStats("s1", snapshot(1));
      publishLiveStats("s2", second);
    });
    expect(hook1.result.current?.stats.steps).toBe(1);
    expect(hook2.result.current?.stats.steps).toBe(2);
    act(() => {
      clearAllLiveStats();
    });
    expect(hook1.result.current).toBeNull();
    expect(hook2.result.current).toBeNull();
  });

  it("useLiveStats(null) returns null and never subscribes", () => {
    const renders = vi.fn();
    const { result } = renderHook(() => {
      renders();
      return useLiveStats(null);
    });
    expect(result.current).toBeNull();
    const before = renders.mock.calls.length;
    act(() => {
      publishLiveStats("s1", snapshot(1));
      clearAllLiveStats();
    });
    expect(result.current).toBeNull();
    expect(renders.mock.calls.length).toBe(before);
  });
});
