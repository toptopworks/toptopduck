import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useRightSidebarCollapse } from "../useRightSidebarCollapse";

// The hook owns the panel posture (fold / fullwidth / requested tab) and
// the FIRST-CONTENT guard (a mount pin for the resume truth + a
// forward-only tracked ref for the async query landing, issue #771); the
// App-level pins (Shell.windowDnd issue #771 + the promotion/ingest flows)
// ride the full composition.
describe("useRightSidebarCollapse", () => {
  describe("cold start (ADR-0083 default fold)", () => {
    it("starts collapsed on mount (app / session start)", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });

    it("starts collapsed again on remount (no persistence across sessions)", () => {
      const first = renderHook(() => useRightSidebarCollapse(false));
      act(() => first.result.current.toggleRightSidebar());
      expect(first.result.current.rightSidebarCollapsed).toBe(false);
      const second = renderHook(() => useRightSidebarCollapse(false));
      expect(second.result.current.rightSidebarCollapsed).toBe(true);
    });

    it("starts on the start tab (ADR-0155: the manual open's landing)", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      expect(result.current.rightSidebarTab).toBe("start");
    });
  });

  describe("manual fold (session-ephemeral)", () => {
    it("toggleRightSidebar flips the current state", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.toggleRightSidebar());
      expect(result.current.rightSidebarCollapsed).toBe(false);
      act(() => result.current.toggleRightSidebar());
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });

    it("the manual open lands on the start tab (ADR-0155), never a content tab", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      // A stale requested tab from an earlier view selection must not
      // survive the manual open.
      act(() => result.current.openRightSidebar("result"));
      act(() => result.current.toggleRightSidebar()); // fold
      act(() => result.current.toggleRightSidebar()); // re-open
      expect(result.current.rightSidebarTab).toBe("start");
    });

    it("openRightSidebar moves the requested tab and expands in one transition", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.openRightSidebar("workingSet"));
      expect(result.current.rightSidebarCollapsed).toBe(false);
      expect(result.current.rightSidebarTab).toBe("workingSet");
    });
  });

  describe("fullwidth posture (issue #1685)", () => {
    it("starts not-fullwidth", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      expect(result.current.rightSidebarFullwidth).toBe(false);
    });

    it("toggleRightSidebarFullwidth flips the state while expanded", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.toggleRightSidebar());
      act(() => result.current.toggleRightSidebarFullwidth());
      expect(result.current.rightSidebarFullwidth).toBe(true);
      act(() => result.current.toggleRightSidebarFullwidth());
      expect(result.current.rightSidebarFullwidth).toBe(false);
    });

    it("collapsing the panel resets the fullwidth posture (fold owns the reset)", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.toggleRightSidebar());
      act(() => result.current.toggleRightSidebarFullwidth());
      expect(result.current.rightSidebarFullwidth).toBe(true);
      act(() => result.current.toggleRightSidebar());
      expect(result.current.rightSidebarFullwidth).toBe(false);
    });
  });

  describe("content landing (ADR-0155's single rule)", () => {
    it("the first landing expands the collapsed panel onto the landing tab", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.noteContentLanded("result"));
      expect(result.current.rightSidebarCollapsed).toBe(false);
      expect(result.current.rightSidebarTab).toBe("result");
    });

    it("a landing on an OPEN panel keeps its posture and tab (no focus steal)", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.toggleRightSidebar()); // open on start
      act(() => result.current.noteContentLanded("result"));
      expect(result.current.rightSidebarCollapsed).toBe(false);
      expect(result.current.rightSidebarTab).toBe("start");
    });

    it("a later landing is a no-op even after a manual collapse", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.noteContentLanded("result"));
      act(() => result.current.toggleRightSidebar()); // fold again
      act(() => result.current.noteContentLanded("start"));
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });

    it("a manual expand before any landing still spends the guard", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.toggleRightSidebar()); // open manually
      act(() => result.current.noteContentLanded("result"));
      act(() => result.current.toggleRightSidebar()); // fold again
      // The landing was consumed while open; no retro-fire.
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });
  });

  describe("the first-content truth tracks the async landing (issue #771)", () => {
    it("a session that opened with content starts spent -- no auto-expand", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(true));
      expect(result.current.rightSidebarCollapsed).toBe(true);
      act(() => result.current.noteContentLanded("result"));
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });

    it("a fresh session's first landing still fires (the resume query lands empty)", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.noteContentLanded("start"));
      expect(result.current.rightSidebarCollapsed).toBe(false);
      expect(result.current.rightSidebarTab).toBe("start");
    });

    it("a mount onto empty queries arms the guard when the resume content lands", () => {
      // The resume race: the mount renders on empty caches, then the thread
      // query resolves WITH content -- the forward-only tracking spends the
      // guard, so a later promotion never auto-expands.
      const { result, rerender } = renderHook(
        ({ hasContent }) => useRightSidebarCollapse(hasContent),
        { initialProps: { hasContent: false } },
      );
      rerender({ hasContent: true });
      act(() => result.current.noteContentLanded("result"));
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });
  });
});
