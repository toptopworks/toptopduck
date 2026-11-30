import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useViewedResult } from "../useViewedResult";
import { materialized, textual } from "./fixtures";
import type { ThreadEntry } from "../../types/thread";

// Tests for useViewedResult (issue #229) -- see useViewedResult.ts for the
// domain boundary. These pin the behaviors the parent used to inline -- R5
// resume landing and the viewedResult moves (ADR-0114 retired the pin flag;
// selection only moves viewedResult) -- in isolation from react-query /
// intl (the hook takes the thread as a plain argument).

// The dataset face of the (dataset | file | viz) union (ADR-0124, #1093): a
// local narrowing read so the assertions below say "which dataset" without
// repeating the discriminated-union ternary six times.
function datasetRefOf(
  vr:
    | { kind: "dataset"; referenceName: string }
    | { kind: "file"; path: string }
    | { kind: "viz"; spec: string }
    | null,
): string | null {
  return vr?.kind === "dataset" ? vr.referenceName : null;
}

describe("useViewedResult", () => {
  describe("R5 resume init (ADR-0062 R5)", () => {
    it("starts with no view (viewedResult null) when the thread is empty", () => {
      const { result } = renderHook(({ thread }) => useViewedResult(thread), {
        initialProps: { thread: [] as ThreadEntry[] },
      });
      expect(result.current.viewedResult).toBeNull();
    });

    it("points viewedResult at the LAST Materialized on first content (resume landing)", () => {
      const { result, rerender } = renderHook(({ thread }) => useViewedResult(thread), {
        initialProps: { thread: [] as ThreadEntry[] },
      });
      rerender({ thread: [materialized("result_1"), materialized("result_2")] });
      // R5 scans tail-first; result_2 is the last Materialized -> the resume
      // landing is "where the user left off".
      expect(datasetRefOf(result.current.viewedResult)).toBe("result_2");
    });

    it("stays viewless when the thread has no Materialized turn", () => {
      const { result, rerender } = renderHook(({ thread }) => useViewedResult(thread), {
        initialProps: { thread: [] as ThreadEntry[] },
      });
      rerender({ thread: [textual("which?")] });
      expect(result.current.viewedResult).toBeNull();
    });

    it("runs at most once per mount (a later Materialized does not move viewedResult)", () => {
      const { result, rerender } = renderHook(({ thread }) => useViewedResult(thread), {
        initialProps: { thread: [materialized("result_1")] },
      });
      // R5 fired on initial content (viewedResult=result_1); a later thread
      // update must not re-fire R5 and yank viewedResult to result_2.
      rerender({ thread: [materialized("result_1"), materialized("result_2")] });
      expect(datasetRefOf(result.current.viewedResult)).toBe("result_1");
    });
  });

  describe("selectResult (ADR-0114: moves only viewedResult)", () => {
    it("moves viewedResult to the clicked reference, history or current alike", () => {
      // No pin flag anymore: a history selection and the current working
      // position are the same action -- set viewedResult, nothing else.
      const thread = [materialized("result_1"), materialized("result_2")];
      const { result } = renderHook(() => useViewedResult(thread));
      act(() => result.current.selectResult("result_1"));
      expect(datasetRefOf(result.current.viewedResult)).toBe("result_1");
      act(() => result.current.selectResult("result_2"));
      expect(datasetRefOf(result.current.viewedResult)).toBe("result_2");
    });
  });

  describe("selectFile (ADR-0124 Decision 3: the file face of the same stage)", () => {
    it("moves viewedResult onto the clicked manifest path", () => {
      const { result } = renderHook(() => useViewedResult([]));
      act(() => result.current.selectFile("/tmp/artifacts/report.pdf"));
      expect(result.current.viewedResult).toEqual({
        kind: "file",
        path: "/tmp/artifacts/report.pdf",
      });
    });

    it("a later file selection displaces a dataset view (single stage, last wins)", () => {
      const { result } = renderHook(() => useViewedResult([materialized("result_1")]));
      act(() => result.current.selectResult("result_1"));
      act(() => result.current.selectFile("/tmp/artifacts/page.html"));
      expect(result.current.viewedResult?.kind).toBe("file");
      // And back: the twin move works in the other direction too.
      act(() => result.current.selectResult("result_1"));
      expect(result.current.viewedResult).toEqual({
        kind: "dataset",
        referenceName: "result_1",
      });
    });

    it("clearForNewSource clears a file view like a dataset one", () => {
      const { result } = renderHook(() => useViewedResult([]));
      act(() => result.current.selectFile("/tmp/artifacts/report.pdf"));
      act(() => result.current.clearForNewSource());
      expect(result.current.viewedResult).toBeNull();
    });
  });

  describe("selectViz (issue #1093: the fence chart's face of the same stage)", () => {
    it("moves viewedResult onto the clicked fence's spec text", () => {
      const { result } = renderHook(() => useViewedResult([]));
      act(() => result.current.selectViz("{\"mark\":\"bar\"}"));
      expect(result.current.viewedResult).toEqual({
        kind: "viz",
        spec: "{\"mark\":\"bar\"}",
      });
    });

    it("a later dataset / viz selection displaces it either way (single stage, last wins)", () => {
      const { result } = renderHook(() => useViewedResult([materialized("result_1")]));
      act(() => result.current.selectResult("result_1"));
      act(() => result.current.selectViz("{\"mark\":\"bar\"}"));
      expect(result.current.viewedResult?.kind).toBe("viz");
      // The rail click's twin move: a dataset selection takes the stage back.
      act(() => result.current.selectResult("result_1"));
      expect(result.current.viewedResult).toEqual({
        kind: "dataset",
        referenceName: "result_1",
      });
    });

    it("markProduced displaces a viz view like any other view (zero new rules)", () => {
      const { result } = renderHook(() => useViewedResult([]));
      act(() => result.current.selectViz("{\"mark\":\"bar\"}"));
      act(() => result.current.markProduced("result_2"));
      expect(result.current.viewedResult).toEqual({
        kind: "dataset",
        referenceName: "result_2",
      });
    });

    it("clearForNewSource clears a viz view like every other face", () => {
      const { result } = renderHook(() => useViewedResult([]));
      act(() => result.current.selectViz("{\"mark\":\"bar\"}"));
      act(() => result.current.clearForNewSource());
      expect(result.current.viewedResult).toBeNull();
    });
  });

  describe("markProduced / clearForNewSource", () => {
    it("markProduced selects the just-produced result", () => {
      const { result } = renderHook(() => useViewedResult([materialized("result_1")]));
      act(() => result.current.markProduced("result_3"));
      expect(datasetRefOf(result.current.viewedResult)).toBe("result_3");
    });

    it("clearForNewSource resets viewedResult to null", () => {
      const { result } = renderHook(() =>
        useViewedResult([materialized("result_1"), textual("q")]),
      );
      act(() => result.current.selectResult("result_1"));
      expect(result.current.viewedResult).not.toBeNull();
      act(() => result.current.clearForNewSource());
      expect(result.current.viewedResult).toBeNull();
    });
  });

  describe("jumpToLatest (issue #757 back-to-latest exit)", () => {
    it("moves viewedResult to the latest Materialized primary", () => {
      const thread = [materialized("result_1"), materialized("result_2")];
      const { result } = renderHook(() => useViewedResult(thread));
      act(() => result.current.selectResult("result_1"));
      act(() => result.current.jumpToLatest());
      expect(datasetRefOf(result.current.viewedResult)).toBe("result_2");
    });

    it("skips trailing non-materialized turns", () => {
      const thread = [materialized("result_1"), materialized("result_2"), textual("which?")];
      const { result } = renderHook(() => useViewedResult(thread));
      act(() => result.current.selectResult("result_1"));
      act(() => result.current.jumpToLatest());
      expect(datasetRefOf(result.current.viewedResult)).toBe("result_2");
    });

    it("falls back to no view when the thread materialized no primary", () => {
      // Defensive landing: the exit button is only reachable while a result is
      // showing (so some Materialized turn exists), but the move itself must
      // degrade to the no-view landing rather than crash on a primary-less thread. Selecting
      // a ghost first makes the null landing observable -- a no-op fallback
      // would strand viewedResult on the stale selection.
      const { result } = renderHook(() => useViewedResult([textual("which?")]));
      act(() => result.current.selectResult("ghost"));
      act(() => result.current.jumpToLatest());
      expect(result.current.viewedResult).toBeNull();
    });
  });

  describe("suppressInit", () => {
    it("prevents the R5 resume init from firing on later thread content", () => {
      const { result, rerender } = renderHook(({ thread }) => useViewedResult(thread), {
        initialProps: { thread: [] as ThreadEntry[] },
      });
      // The parent's handleAsk calls suppressInit() right after the optimistic
      // thread append (any outcome) -- the user has acted, so R5 is moot even
      // if the thread query resolves later.
      act(() => result.current.suppressInit());
      rerender({ thread: [materialized("result_1")] });
      expect(result.current.viewedResult).toBeNull();
    });
  });
});
