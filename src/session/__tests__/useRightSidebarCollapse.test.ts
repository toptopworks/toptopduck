import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { useRightSidebarCollapse } from "../useRightSidebarCollapse";

// The hook owns the panel posture (fold / fullwidth) and the FIRST-CONTENT
// guard (a mount pin for the resume truth + a forward-only tracked ref for
// the async query landing, issue #771); the App-level pins (Shell.windowDnd
// issue #771 + the promotion/ingest flows) ride the full composition.
// #1689: the requested-tab state retired with the single viewed slot -- the
// open tabs + active pointer live in the pane, so this hook is posture-only
// (expandRightSidebar surfaces the panel; the landing tab is the pane's
// concern, opened before noteResultLanded runs).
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
  });

  describe("manual fold (session-ephemeral)", () => {
    it("toggleRightSidebar flips the current state", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.toggleRightSidebar());
      expect(result.current.rightSidebarCollapsed).toBe(false);
      act(() => result.current.toggleRightSidebar());
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });

    it("expandRightSidebar surfaces the panel without touching anything else", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.expandRightSidebar());
      expect(result.current.rightSidebarCollapsed).toBe(false);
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
    it("the first landing expands the collapsed panel (the landing tab is pane-side)", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.noteResultLanded());
      expect(result.current.rightSidebarCollapsed).toBe(false);
    });

    it("a landing on an OPEN panel keeps its posture (no focus steal)", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.toggleRightSidebar()); // open
      act(() => result.current.noteResultLanded());
      expect(result.current.rightSidebarCollapsed).toBe(false);
    });

    it("a later landing is a no-op even after a manual collapse", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.noteResultLanded());
      act(() => result.current.toggleRightSidebar()); // fold again
      act(() => result.current.noteResultLanded());
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });

    it("a manual expand before any landing still spends the guard", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.toggleRightSidebar()); // open manually
      act(() => result.current.noteResultLanded());
      act(() => result.current.toggleRightSidebar()); // fold again
      // The landing was consumed while open; no retro-fire.
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });
  });

  describe("the first-result truth tracks the async landing (issue #771)", () => {
    it("a session that opened with a result starts spent -- no auto-expand", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(true));
      expect(result.current.rightSidebarCollapsed).toBe(true);
      act(() => result.current.noteResultLanded());
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });

    it("a fresh session's first landing still fires (the resume query lands empty)", () => {
      const { result } = renderHook(() => useRightSidebarCollapse(false));
      act(() => result.current.noteResultLanded());
      expect(result.current.rightSidebarCollapsed).toBe(false);
    });

    it("a mount onto empty queries arms the guard when the resume content lands", () => {
      // The resume race: the mount renders on empty caches, then the thread
      // query resolves WITH content -- the forward-only tracking spends the
      // guard, so a later promotion never auto-expands.
      const { result, rerender } = renderHook(
        ({ hasMaterializedResult }) => useRightSidebarCollapse(hasMaterializedResult),
        { initialProps: { hasMaterializedResult: false } },
      );
      rerender({ hasMaterializedResult: true });
      act(() => result.current.noteResultLanded());
      expect(result.current.rightSidebarCollapsed).toBe(true);
    });
  });
});
