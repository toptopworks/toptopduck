import { act, renderHook, waitFor } from "@testing-library/react";
import { QueryClient } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { flatIntl } from "../../components/common/__tests__/helpers";
import { sessionKeys } from "../queryKeys";
import {
  buildLiveRounds,
  choiceToTurnRuntime,
  liveRoundsToTrace,
  mergeLiveTrace,
  useTurnFlow,
  type LiveCall,
  type LiveRound,
  type LiveTraceRow,
} from "../useTurnFlow";
import { materialized, textual } from "./fixtures";
import type { ApprovalEntry } from "../useApprovalEvents";
import type { ThreadEntry, TurnOutcome, TurnRecord } from "../../types/thread";
import type { TurnProgress } from "../../types/session";
import type { SessionRuntimeChoice } from "../../types/runtime";

// Tests for useTurnFlow (issue #230, evolved by issue #297) -- pins the
// behaviors extracted from useSessionState: the long-lived turn-progress
// listener + event lifecycle (ADR-0059, calibrated to the tool-call event
// stream by ADR-0078), the in-flight LIVE TRACE (Thinking step + started/
// completed call rows merged with approval entries), the optimistic thread
// append carrying the settled trace with selective invalidate (thread stays
// un-invalidated, ADR-0051), and the viewed method call timing (markProduced
// on Materialized, issue #229). Drives the
// hook through stub deps + a captured onTurnProgress callback so it runs
// offline (jsdom has no Tauri event bus).

// Capture the onTurnProgress callback so a test can emit Thinking / tool-call
// events addressed to THIS session vs a stranger (the ADR-0056 multi-session
// filter inside the listener).
const turnProgressCb = vi.hoisted(() => ({
  current: null as null | ((ev: TurnProgress) => void),
}));

vi.mock("../../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../api")>();
  return {
    ...actual,
    askQuestion: vi.fn(),
    // Defaults to a FAILED read (the catch-path degradation: no runtime
    // stamped) so the pre-existing asks stay runtime-less unless a test
    // resolves a value. (The real API never resolves undefined -- a fresh
    // session resolves built_in, the server-side degradation.)
    getSessionRuntime: vi.fn(async () => undefined),
    cancelQuery: vi.fn(async () => {}),
    // Capture the listener callback so a test can emit phases; the returned
    // unlisten is a no-op (jsdom has no real Tauri event bus).
    onTurnProgress: vi.fn(async (cb: (ev: TurnProgress) => void) => {
      turnProgressCb.current = cb;
      return () => {};
    }),
  };
});

import { askQuestion, cancelQuery, getSessionRuntime } from "../../api";
import { invalidateSessionData } from "../useWorkingSet";

// The turn-end refresh routes through the seam's cascade entry (issue #1088
// retired the #1080 working-set-only divergence): wrap the real
// implementation in a mock fn so the coupling stays assertable while the
// key-set tests below keep exercising the true fan-out (the queryClient spy
// still sees the real invalidateQueries calls), and failure-injection can
// still target this seam edge.
vi.mock("../useWorkingSet", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../useWorkingSet")>();
  return { ...actual, invalidateSessionData: vi.fn(actual.invalidateSessionData) };
});

const SID = "sess-1";
const STRANGER = "sess-other";

// Minimal-but-real outcome fixtures: reuse the shared thread fixtures and pull
// the `.data.outcome` (askQuestion returns a TurnOutcome, not a ThreadEntry).
// The fixtures always mint the Turn variant, so the cast to TurnRecord is safe
// (ThreadEntry.data is a TurnRecord | SourceLifecycleEvent union).
const materializedOutcome = (ref: string): TurnOutcome =>
  (materialized(ref).data as TurnRecord).outcome;
const textualOutcome = (body: string): TurnOutcome =>
  (textual(body).data as TurnRecord).outcome;

function setup() {
  // gcTime left at default (not 0): a 0 gcTime would GC the query immediately
  // after setQueryData (no observer mounts in a hook test), so getQueryData
  // would read undefined and the optimistic-append assertion would flake.
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  // Spy invalidateQueries so a test can assert which keys were invalidated. The
  // spy passes through to the real method, but the queries have no observers /
  // queryFn (only setQueryData was used), so invalidation marks stale without
  // triggering a refetch.
  const invalidateSpy = vi.spyOn(queryClient, "invalidateQueries");
  const viewed = { markProduced: vi.fn() };
  const setTurnLoading = vi.fn();
  const setError = vi.fn();
  const pollPersistError = vi.fn(async () => {});
  const intl = flatIntl();
  const deps = {
    queryClient,
    intl,
    setTurnLoading,
    setError,
    pollPersistError,
    viewed,
  };
  return { queryClient, invalidateSpy, viewed, setTurnLoading, setError, pollPersistError, deps };
}

function emitProgress(sessionId: string, phase: TurnProgress["phase"]) {
  act(() => turnProgressCb.current!({ session_id: sessionId, phase }));
}

describe("useTurnFlow", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    turnProgressCb.current = null;
  });

  describe("turn-progress listener + live folding (ADR-0059)", () => {
    it("mounts a LONG-LIVED listener once (reused across turns, ADR-0059 C-4)", () => {
      const { deps } = setup();
      renderHook(() => useTurnFlow(SID, deps));
      expect(turnProgressCb.current).not.toBeNull();
    });

    it("folds a Thinking / tool-call event addressed to this session into the live turn", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      expect(result.current.liveTurn?.step).toBe(1);
      // ADR-0078: the tool-call event stream folds a running row.
      emitProgress(SID, {
        ToolCallStarted: { name: "explore", operation_kind: "read", summary: "SELECT 1" },
      });
      const rows = result.current.liveTurn?.rounds[0]?.rows ?? [];
      expect(rows).toHaveLength(1);
      expect(rows[0]).toMatchObject({ name: "explore", running: true });
    });

    it("filters out events addressed to ANOTHER session (ADR-0056 multi-session filter)", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      expect(result.current.liveTurn?.step).toBe(1);
      // A sibling pane's event must never leak in: no row folds.
      emitProgress(STRANGER, {
        ToolCallStarted: { name: "explore", operation_kind: "read", summary: "SELECT 1" },
      });
      expect(result.current.liveTurn?.rounds[0]?.rows ?? []).toHaveLength(0);
    });

    it("folds the live turn away on every ask end (finally, incl. a Cancelled outcome)", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockResolvedValue({ kind: "Cancelled", data: null });
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      let ask!: Promise<void>;
      act(() => {
        ask = result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      expect(result.current.liveTurn).not.toBeNull();
      await act(async () => {
        await ask;
      });
      expect(result.current.liveTurn).toBeNull();
    });

    it("hasLiveTurn probes the live truth: false before, true mid-turn, false after the settle (#1503)", async () => {
      const { deps } = setup();
      let resolveAsk!: (o: TurnOutcome) => void;
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>((res) => { resolveAsk = res; }),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());

      expect(result.current.hasLiveTurn()).toBe(false);
      let ask!: Promise<void>;
      act(() => {
        ask = result.current.handleAsk("q");
        // Asserted BEFORE act's flush: the live arm lands in handleAsk's
        // synchronous head (commitLive before the first await), so the ref
        // reads true here while the lagging state mirror still holds the
        // pre-turn render -- a post-flush assertion cannot tell the two
        // apart, and this pre-flush truth is the off-render accuracy the
        // composer queue's settle rides.
        expect(result.current.hasLiveTurn()).toBe(true);
      });

      await act(async () => {
        resolveAsk(textualOutcome("done"));
        await ask;
      });
      expect(result.current.hasLiveTurn()).toBe(false);
    });

    it("clears phase to null even when askQuestion rejects (IPC failure)", async () => {
      const { deps, setError, queryClient } = setup();
      vi.mocked(askQuestion).mockRejectedValue(new Error("ipc down"));
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      await act(async () => {
        await result.current.handleAsk("q");
      });
      // Error + loading teardown on the failure path: setError(null) clears the
      // prior error at the ask start, then the reject sets a fresh AppError.
      expect(setError).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "ask" }));
      // Issue #620: the failure path tears the exchange down too -- no live
      // residue, and no optimistic record lands on the thread cache.
      expect(result.current.liveTurn).toBeNull();
      const thread = queryClient.getQueryData<ThreadEntry[]>(sessionKeys.thread(SID));
      expect(thread ?? []).toHaveLength(0);
    });
  });

  describe("delegation live sub-events (ADR-0135)", () => {
    // A pending ask keeps the live turn mounted so the phase stream folds.
    async function setupLiveTurn() {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      return result;
    }

    const delegationStarted = (id: string) =>
      ({
        ToolCallStarted: {
          id,
          name: "analyst",
          operation_kind: "execute",
          summary: "clean the sheet",
          task: "Clean the whole sheet, report back",
        },
      }) as const;

    it("routes forwarded sub-events into the owning delegation's buffer", async () => {
      const result = await setupLiveTurn();
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, delegationStarted("d1"));
      emitProgress(SID, {
        DelegationSubEvent: {
          delegation_id: "d1",
          phase: { Thinking: { attempt: 1 } },
        },
      });
      emitProgress(SID, {
        DelegationSubEvent: {
          delegation_id: "d1",
          phase: { ThinkingCompleted: { duration_ms: 500, text: "child reasoning" } },
        },
      });
      emitProgress(SID, {
        DelegationSubEvent: {
          delegation_id: "d1",
          phase: {
            ToolCallStarted: {
              name: "explore",
              operation_kind: "read",
              summary: "SELECT 1",
            },
          },
        },
      });
      // The main face carries the delegation row alone: the sub-events fold
      // into the buffer, never into the turn's own rounds.
      const rounds = result.current.liveTurn?.rounds ?? [];
      expect(rounds[0]?.rows).toHaveLength(1);
      const view = rounds[0]?.rows[0]?.delegation;
      expect(view?.task).toBe("Clean the whole sheet, report back");
      expect(view?.step).toBe(1);
      // The buffer's rounds: the sub-fold's own thinking + its running
      // sub-call row, grouped by the sub-fold's own step.
      expect(view?.rounds).toEqual([
        {
          thinking: { duration_ms: 500, text: "child reasoning" },
          rows: [
            expect.objectContaining({ name: "explore", running: true, key: "call-0" }),
          ],
        },
      ]);
      // A sub-event for an unknown id (the buffer's turn is gone) drops
      // rather than inventing a fold.
      emitProgress(SID, {
        DelegationSubEvent: {
          delegation_id: "stranger",
          phase: { Thinking: { attempt: 2 } },
        },
      });
      // The main face is untouched by the stranger: still the one
      // delegation row, nothing leaked into the turn's own rounds.
      expect(result.current.liveTurn?.rounds[0]?.rows).toHaveLength(1);
      expect(result.current.liveTurn?.rounds[0]?.rows[0]?.delegation?.step).toBe(1);
    });

    it("pairs same-name parallel delegations by id at completion", async () => {
      const result = await setupLiveTurn();
      emitProgress(SID, { Thinking: { attempt: 1 } });
      // Two same-name delegations with one task -- the name+summary scan
      // cannot tell them apart; the execute-entry ids can (Decision 2).
      emitProgress(SID, delegationStarted("d1"));
      emitProgress(SID, delegationStarted("d2"));
      emitProgress(SID, {
        DelegationSubEvent: { delegation_id: "d2", phase: { Thinking: { attempt: 3 } } },
      });
      // The completion carries d1's id: the FIRST started row (the one a
      // last-wins name+summary scan would mispair onto d2) settles, d2
      // keeps running, and the buffers keep their own facts.
      emitProgress(SID, {
        ToolCallCompleted: {
          id: "d1",
          name: "analyst",
          operation_kind: "execute",
          summary: "clean the sheet",
          success: true,
          result_excerpt: "",
          report: "Done; 3 rows cleaned.",
        },
      });
      const rows = result.current.liveTurn?.rounds[0]?.rows ?? [];
      expect(rows[0]).toMatchObject({ running: false, success: true, callId: "d1" });
      expect(rows[1]).toMatchObject({ running: true, callId: "d2" });
      // d1's buffer parks the report's full text and exhausts its fold; d2's
      // keeps its own step (d1's sub-events never crossed).
      expect(rows[0]?.delegation?.report).toBe("Done; 3 rows cleaned.");
      // The task's full text survives the landing too (live-only display
      // until settle): the completed panel reads it, not the summary.
      expect(rows[0]?.delegation?.task).toBe("Clean the whole sheet, report back");
      expect(rows[0]?.delegation?.rounds).toEqual([]);
      expect(rows[1]?.delegation?.step).toBe(3);
    });

    it("keeps a thinking-only sub-round on the live rounds", async () => {
      const result = await setupLiveTurn();
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, delegationStarted("d1"));
      emitProgress(SID, {
        DelegationSubEvent: { delegation_id: "d1", phase: { Thinking: { attempt: 1 } } },
      });
      emitProgress(SID, {
        DelegationSubEvent: {
          delegation_id: "d1",
          phase: { ThinkingCompleted: { duration_ms: 400, text: "final reasoning" } },
        },
      });
      // A sub-round may carry thinking and no sub-call (the report round's
      // only trace in production): the thinkings term of the last-step max
      // must still mint the round -- dropping it would lose the round
      // entirely.
      const view = result.current.liveTurn?.rounds[0]?.rows[0]?.delegation;
      expect(view?.rounds).toHaveLength(1);
      expect(view?.rounds[0]?.thinking).toEqual({
        duration_ms: 400,
        text: "final reasoning",
      });
    });

    it("derives the row chip counts from the forwarded events", async () => {
      const result = await setupLiveTurn();
      emitProgress(SID, { Thinking: { attempt: 1 } });
      for (const id of ["d1", "d2", "d3"]) {
        emitProgress(SID, delegationStarted(id));
      }
      emitProgress(SID, {
        DelegationSubEvent: { delegation_id: "d2", phase: { Thinking: { attempt: 4 } } },
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          id: "d1",
          name: "analyst",
          operation_kind: "execute",
          summary: "clean the sheet",
          success: true,
          result_excerpt: "",
        },
      });
      const rows = result.current.liveTurn?.rounds[0]?.rows ?? [];
      // The batch counts read the turn's delegation rows: d1 settled, d2/d3
      // running; every running row's chip reads the same aggregate.
      expect(rows[1]?.delegation?.batch).toEqual({ done: 1, running: 2, total: 3 });
      // Each buffer's own step stays its own: d2's fold advanced to 4,
      // d3's never opened (null -- the chip's ?? 1 floor).
      expect(rows[1]?.delegation?.step).toBe(4);
      expect(rows[2]?.delegation?.step).toBeNull();
      // The batch is per round (per model-turn -- the cap counter's scope):
      // a NEXT round's delegation reads its own batch, never the turn-wide
      // tally, so it reads as a lone delegation again.
      emitProgress(SID, { Thinking: { attempt: 2 } });
      emitProgress(SID, delegationStarted("d4"));
      const laterRows = result.current.liveTurn?.rounds[1]?.rows ?? [];
      expect(laterRows[0]?.delegation?.batch).toEqual({ done: 0, running: 1, total: 1 });
    });

    it("falls a completed delegation whose id matches no buffer to the name+summary row", async () => {
      const result = await setupLiveTurn();
      emitProgress(SID, { Thinking: { attempt: 1 } });
      // An ordinary running row -- no id, not a delegation -- sharing the
      // name and summary the stray completion carries.
      emitProgress(SID, {
        ToolCallStarted: {
          name: "analyst",
          operation_kind: "execute",
          summary: "clean the sheet",
        },
      });
      // The id matches no buffer (no started phase ever opened one): the
      // completion settles the running row by name+summary -- Decision 2's
      // explicit fallback -- instead of appending a second row.
      emitProgress(SID, {
        ToolCallCompleted: {
          id: "ghost",
          name: "analyst",
          operation_kind: "execute",
          summary: "clean the sheet",
          success: true,
          result_excerpt: "",
        },
      });
      const rows = result.current.liveTurn?.rounds[0]?.rows ?? [];
      expect(rows).toHaveLength(1);
      expect(rows[0]).toMatchObject({ running: false, success: true });
      expect(rows[0]?.callId).toBeUndefined();
    });

    it("degrades a phase the fold does not know instead of crashing", async () => {
      const result = await setupLiveTurn();
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, {
        ThinkingCompleted: { duration_ms: 100, text: "reasoning" },
      });
      emitProgress(
        SID,
        { UnknownMarker: {} } as unknown as Parameters<typeof emitProgress>[1],
      );
      // A future variant folds nowhere: the round stands as it was, empty
      // of rows, its thinking intact.
      expect(result.current.liveTurn?.rounds).toHaveLength(1);
      expect(result.current.liveTurn?.rounds[0]?.rows).toHaveLength(0);
    });
  });

  describe("live runtime attribution (issue #818)", () => {
    it("carries the ask-time choice on the live turn once the read resolves", async () => {
      const { deps } = setup();
      vi.mocked(getSessionRuntime).mockResolvedValue({
        kind: "external",
        data: "claude-code",
      });
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}), // stays in flight
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("问");
      });
      // The initial live commit precedes the read (the bubble mounts at
      // submit); the mapped choice arrives with it -- the same value the
      // optimistic append stamps, one source for both marker sites.
      await waitFor(() =>
        expect(result.current.liveTurn?.runtime).toEqual({
          kind: "external",
          data: { adapter_id: "claude-code", display_name: null },
        }),
      );
      // Phase evolution spreads the previous state, so the attribution
      // survives every subsequent progress event.
      emitProgress(SID, { Thinking: { attempt: 1 } });
      expect(result.current.liveTurn?.runtime).toEqual({
        kind: "external",
        data: { adapter_id: "claude-code", display_name: null },
      });
    });

    it("stays undefined when the read fails (no marker, matching the append)", async () => {
      const { deps } = setup();
      // The API resolves SessionRuntimeChoice; undefined only ever comes
      // from the failure catch -- the read's own degrade path.
      vi.mocked(getSessionRuntime).mockRejectedValue(new Error("ipc down"));
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      act(() => {
        void result.current.handleAsk("问");
      });
      await act(async () => {}); // flush the read's resolution microtasks
      expect(result.current.liveTurn?.runtime).toBeUndefined();
    });
  });

  describe("in-flight live trace (ADR-0078, issue #297)", () => {
    it("renders null before any ask and mounts the live card on ask start", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}), // stays in flight
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      expect(result.current.liveTurn).toBeNull();
      act(() => {
        void result.current.handleAsk("多少行？");
      });
      // askedAt is the client's submit stamp (#610): the live bubble's
      // asked_at source, present before any progress event lands.
      expect(result.current.liveTurn).toMatchObject({
        question: "多少行？",
        step: null,
        rounds: [],
      });
      expect(typeof result.current.liveTurn?.askedAt).toBe("number");
    });

    it("appends TextDelta fragments to the current round (ADR-0126)", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, { TextDelta: { delta: "先看一眼" } });
      emitProgress(SID, { TextDelta: { delta: "数据。" } });
      expect(result.current.liveTurn?.rounds).toEqual([{ text: "先看一眼数据。", rows: [] }]);
      // A second round without prose pads nothing; a started call there
      // lands on round 2.
      emitProgress(SID, { Thinking: { attempt: 2 } });
      emitProgress(SID, {
        ToolCallStarted: { name: "explore", operation_kind: "read", summary: "SELECT 1" },
      });
      expect(result.current.liveTurn?.rounds[0]?.text).toBe("先看一眼数据。");
      // Round membership is positional (the row carries no step): the call
      // lands inside round 2's block, round 1 keeps no row.
      expect(result.current.liveTurn?.rounds[0]?.rows).toEqual([]);
      expect(result.current.liveTurn?.rounds[1]?.rows[0]?.key).toBe("call-0");
    });

    it("appends ThinkingDelta fragments to the current round's live thinking stream (issue #1658)", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, { ThinkingDelta: { delta: "先想 " } });
      emitProgress(SID, { ThinkingDelta: { delta: "再想" } });
      expect(result.current.liveTurn?.rounds).toEqual([
        { thinkingText: "先想 再想", rows: [] },
      ]);
      // The freeze overwrites the stream (idempotent settle): the
      // ThinkingCompleted block supersedes the append-only text on the
      // same round.
      emitProgress(SID, {
        ThinkingCompleted: { duration_ms: 5, text: "先想 再想，完成。" },
      });
      expect(result.current.liveTurn?.rounds[0]).toMatchObject({
        thinking: { duration_ms: 5, text: "先想 再想，完成。" },
        thinkingText: "先想 再想",
      });
    });

    it("routes each round's ThinkingDelta to its own round slot (issue #1658)", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, { ThinkingDelta: { delta: "第一轮思考。" } });
      emitProgress(SID, { Thinking: { attempt: 2 } });
      emitProgress(SID, { ThinkingDelta: { delta: "第二轮思考。" } });
      // Positional round membership: each round's stream stays in its own
      // slot -- a later round's delta must never land in round 1's text.
      expect(result.current.liveTurn?.rounds).toEqual([
        { thinkingText: "第一轮思考。", rows: [] },
        { thinkingText: "第二轮思考。", rows: [] },
      ]);
    });

    it("keeps the round's thinking on the live state (issues #608/#610)", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, {
        ThinkingCompleted: { duration_ms: 900, text: "reasoning" },
      });
      // The thinking block rides the rounds (#610): the live fold renders
      // from it, so it must not be dropped.
      expect(result.current.liveTurn?.rounds).toEqual([
        { thinking: { duration_ms: 900, text: "reasoning" }, rows: [] },
      ]);
      // A second round's thinking slots by round, padding the round that
      // emitted none.
      emitProgress(SID, { Thinking: { attempt: 2 } });
      emitProgress(SID, { ThinkingCompleted: { duration_ms: 1200, text: "more" } });
      expect(result.current.liveTurn?.rounds).toEqual([
        { thinking: { duration_ms: 900, text: "reasoning" }, rows: [] },
        { thinking: { duration_ms: 1200, text: "more" }, rows: [] },
      ]);
      // A repeated completion for the same round is last-wins (the slot is
      // overwritten in place, the array does not grow).
      emitProgress(SID, { ThinkingCompleted: { duration_ms: 1500, text: "revised" } });
      expect(result.current.liveTurn?.rounds).toEqual([
        { thinking: { duration_ms: 900, text: "reasoning" }, rows: [] },
        { thinking: { duration_ms: 1500, text: "revised" }, rows: [] },
      ]);
    });

    it("falls a ThinkingCompleted that precedes any Thinking back to round 1", async () => {
      // Same ordering fallback the call-event handlers use (step ?? 1):
      // structurally unreachable from the loop (Thinking opens the round),
      // but the state layer stays total rather than dropping the block.
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, { ThinkingCompleted: { duration_ms: 300, text: "early" } });
      expect(result.current.liveTurn?.rounds).toEqual([
        { thinking: { duration_ms: 300, text: "early" }, rows: [] },
      ]);
    });

    it("grows rows from the tool-call event stream (started -> completed)", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, {
        ToolCallStarted: { name: "explore", operation_kind: "read", summary: "SELECT 1" },
      });
      expect(result.current.liveTurn?.step).toBe(1);
      expect(result.current.liveTurn?.rounds).toEqual([
        {
          rows: [
            {
              key: "call-0",
              name: "explore",
              server: null,
              operationKind: "read",
              summary: "SELECT 1",
              approval: null,
              running: true,
              success: null,
              resultExcerpt: "",
            },
          ],
        },
      ]);
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "explore",
          operation_kind: "read",
          summary: "SELECT 1",
          success: true,
          result_excerpt: "",
        },
      });
      const row = result.current.liveTurn?.rounds[0]?.rows[0];
      expect(row).toMatchObject({ running: false, success: true, key: "call-0" });
    });

    // The full live pipeline for a delegation row (PR #946 review Critical
    // 1): the completion event's sub_rounds ride the phase handler into
    // the grouped rounds through buildLiveRounds -- the one hop whose row
    // literal once dropped the field. Driving the real hook puts the
    // ingestion (applyPhase) and the grouping (buildLiveRounds) both under
    // test; the pure projection onto the trace entry is the next test.
    it("a completed delegation row carries its sub-rounds through the live pipeline", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, {
        ToolCallStarted: { name: "analyst", operation_kind: "execute", summary: "clean the sheet" },
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "analyst",
          operation_kind: "execute",
          summary: "clean the sheet",
          success: true,
          result_excerpt: "",
          sub_rounds: [{ text: "child prose", calls: [] }],
        },
      });
      expect(result.current.liveTurn?.rounds[0]?.rows[0]).toMatchObject({
        name: "analyst",
        subRounds: [{ text: "child prose", calls: [] }],
      });
    });

    it("appends a completed row for a gate-denied call (no started event)", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "fetch",
          operation_kind: "network",
          summary: "GET /x",
          success: false,
          result_excerpt: "denied by approval gateway",
        },
      });
      expect(result.current.liveTurn?.rounds[0]?.rows).toHaveLength(1);
      expect(result.current.liveTurn?.rounds[0]?.rows[0]).toMatchObject({
        name: "fetch",
        success: false,
        resultExcerpt: "denied by approval gateway",
        running: false,
      });
    });

    // The wire's failure_detail enters the live chain at the merge
    // ingestion site (issue #1610): a started+completed pair folds the
    // completion into the open row (completeCallAt), and the merged row
    // carries the field the anchor renders -- the ingestion hop the
    // factory-based chain test bypasses.
    it("a merged completion carries the wire failure_detail onto the row", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, {
        ToolCallStarted: { name: "explore", operation_kind: "read", summary: "SELECT 1" },
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "explore",
          operation_kind: "read",
          summary: "SELECT 1",
          success: false,
          result_excerpt: "boom…",
          failure_detail: "boom: relation not found (full text)",
        },
      });
      expect(result.current.liveTurn?.rounds[0]?.rows[0]).toMatchObject({
        running: false,
        success: false,
        failureDetail: "boom: relation not found (full text)",
      });
    });

    // The wire's summary_detail rides both events of the pair (issue
    // #1636): the started event lands it on the RUNNING row (a live row
    // expands to the full text before the completion exists) and the
    // merged completion keeps it -- the ingestion hop the factory-based
    // chain test bypasses.
    it("a started row and its merged completion carry the wire summary_detail", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, {
        ToolCallStarted: {
          name: "explore",
          operation_kind: "read",
          summary: "SELECT …",
          summary_detail: "SELECT * FROM people",
        },
      });
      expect(result.current.liveTurn?.rounds[0]?.rows[0]).toMatchObject({
        running: true,
        summaryDetail: "SELECT * FROM people",
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "explore",
          operation_kind: "read",
          summary: "SELECT …",
          summary_detail: "SELECT * FROM people",
          success: true,
          result_excerpt: "",
        },
      });
      expect(result.current.liveTurn?.rounds[0]?.rows[0]).toMatchObject({
        running: false,
        success: true,
        summaryDetail: "SELECT * FROM people",
      });
    });

    // The wire's landed stats enter the live chain at the same merge hop
    // (issue #1621): a started+completed pair folds the completion into
    // the open row, and the merged row carries the fields the badge and
    // the replacements line render.
    it("a merged completion carries the wire landed stats onto the row (issue #1621)", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, {
        ToolCallStarted: { name: "edit", operation_kind: "write", summary: "s.py" },
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "edit",
          operation_kind: "write",
          summary: "s.py",
          success: true,
          result_excerpt: "",
          lines_added: 1,
          lines_removed: 2,
          replacements: 2,
        },
      });
      expect(result.current.liveTurn?.rounds[0]?.rows[0]).toMatchObject({
        running: false,
        success: true,
        linesAdded: 1,
        linesRemoved: 2,
        replacements: 2,
      });
    });

    // The append ingestion site (issue #1610): a completion with no started
    // event rides applyRoundFold's positional callRow pass -- the trailing
    // hole the factory-based tests never cross -- and the appended row
    // keeps the field.
    it("an appended completion (no started event) carries the failure_detail", async () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "explore",
          operation_kind: "read",
          summary: "SELECT 1",
          success: false,
          result_excerpt: "boom…",
          failure_detail: "boom: relation not found (full text)",
        },
      });
      expect(result.current.liveTurn?.rounds[0]?.rows).toHaveLength(1);
      expect(result.current.liveTurn?.rounds[0]?.rows[0]).toMatchObject({
        running: false,
        success: false,
        failureDetail: "boom: relation not found (full text)",
      });
    });

    it("merges approval entries into the matching call row (one row per call)", async () => {
      const approval: ApprovalEntry = {
        requestId: "req-1",
        server: "acme",
        tool: "fetch",
        operationKind: "network",
        summary: "GET /x",
        receivedAt: 1_000,
        status: { kind: "resolved", response: "allow_once" },
      };
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() =>
        useTurnFlow(SID, { ...deps, approvals: [approval] }),
      );
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      // Pending card row before any tool event (the gate suspends dispatch).
      expect(result.current.liveTurn?.rounds).toEqual([
        {
          rows: [
            expect.objectContaining({ key: "req-1", approval: { requestId: "req-1", response: "allow_once" }, success: null }),
          ],
        },
      ]);
      emitProgress(SID, {
        ToolCallStarted: { name: "fetch", operation_kind: "network", summary: "GET /x" },
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "fetch",
          operation_kind: "network",
          summary: "GET /x",
          success: true,
          result_excerpt: "",
        },
      });
      // ONE merged row: the card's identity + the call's outcome.
      expect(result.current.liveTurn?.rounds[0]?.rows).toHaveLength(1);
      expect(result.current.liveTurn?.rounds[0]?.rows[0]).toMatchObject({
        key: "req-1",
        server: "acme",
        approval: { requestId: "req-1", response: "allow_once" },
        success: true,
      });
    });

    it("stamps a round-2 gate wait's pending card with round 2 (hook wiring, issue #610)", async () => {
      // The hook passes live.step into the merge (not a constant): after
      // round 1 completes its call and round 2's Thinking opens, a pending
      // approval must trail at step 2 -- the live grouping renders its card
      // inside round 2's block. A wiring regression to a constant null/1
      // keeps every other test green while stranding the card in round 1.
      const approval: ApprovalEntry = {
        requestId: "req-1",
        server: "acme",
        tool: "fetch",
        operationKind: "network",
        summary: "GET /x",
        receivedAt: 1_000,
        status: { kind: "pending" },
      };
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const { result } = renderHook(() =>
        useTurnFlow(SID, { ...deps, approvals: [approval] }),
      );
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      act(() => {
        void result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, {
        ToolCallStarted: { name: "explore", operation_kind: "read", summary: "SELECT 1" },
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "explore",
          operation_kind: "read",
          summary: "SELECT 1",
          success: true,
          result_excerpt: "",
        },
      });
      emitProgress(SID, { Thinking: { attempt: 2 } });
      // Round 1's completed call, then the round-2 gate wait trailing in
      // place -- each inside its own round's block.
      expect(result.current.liveTurn?.rounds).toHaveLength(2);
      expect(result.current.liveTurn?.rounds[0]?.rows[0]).toMatchObject({
        key: "call-0",
        success: true,
      });
      expect(result.current.liveTurn?.rounds[1]?.rows[0]).toMatchObject({
        key: "req-1",
        approval: { requestId: "req-1", response: null },
        success: null,
      });
    });

    it("clears the live card on ask end and calls onApprovalsSettled", async () => {
      const { deps } = setup();
      let resolveAsk!: (o: TurnOutcome) => void;
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>((res) => (resolveAsk = res)),
      );
      const onApprovalsSettled = vi.fn();
      const { result } = renderHook(() =>
        useTurnFlow(SID, { ...deps, onApprovalsSettled }),
      );
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      let askDone!: Promise<void>;
      act(() => {
        askDone = result.current.handleAsk("q");
      });
      expect(result.current.liveTurn).not.toBeNull();
      await act(async () => {
        resolveAsk({ kind: "Cancelled", data: null });
        await askDone;
      });
      expect(result.current.liveTurn).toBeNull();
      expect(onApprovalsSettled).toHaveBeenCalledTimes(1);
    });

    it("folds the settled rows into the optimistic TurnRecord.trace", async () => {
      const { queryClient, deps } = setup();
      queryClient.setQueryData(sessionKeys.thread(SID), []);
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      // The ask promise resolves on our signal so events can land mid-turn.
      let resolveAsk!: (o: TurnOutcome) => void;
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>((res) => (resolveAsk = res)),
      );
      let askDone!: Promise<void>;
      act(() => {
        askDone = result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, {
        ThinkingCompleted: { duration_ms: 500, text: "hmm" },
      });
      emitProgress(SID, { TextDelta: { delta: "先看一眼数据。" } });
      emitProgress(SID, {
        ToolCallStarted: { name: "explore", operation_kind: "read", summary: "SELECT 1" },
      });
      emitProgress(SID, {
        ToolCallCompleted: {
          name: "explore",
          operation_kind: "read",
          summary: "SELECT 1",
          success: false,
          result_excerpt: "no such table",
        },
      });
      await act(async () => {
        resolveAsk({ kind: "Cancelled", data: null });
        await askDone;
      });
      const thread = queryClient.getQueryData<ThreadEntry[]>(sessionKeys.thread(SID));
      expect(thread).toHaveLength(1);
      const entry = thread?.[0];
      if (entry?.entry !== "Turn") throw new Error("expected a Turn entry");
      // #610: the fold carries thinking + prose + calls onto the optimistic
      // record's round, so the settled round renders exactly what the live
      // exchange showed (the no-jump settle swap).
      expect(entry.data.trace).toEqual([
        {
          thinking: { duration_ms: 500, text: "hmm" },
          text: "先看一眼数据。",
          calls: [
            {
              name: "explore",
              operation_kind: "read",
              summary: "SELECT 1",
              success: false,
              result_excerpt: "no such table",
            },
          ],
        },
      ]);
      // The optimistic record carries client-clock timestamps (the ask
      // read at submit, the settle at fold time) until a reopened mount
      // lands the backend's stamps (no in-place refetch, ADR-0051).
      expect(typeof entry.data.asked_at).toBe("number");
      expect(typeof entry.data.settled_at).toBe("number");
      expect(entry.data.asked_at).toBeLessThanOrEqual(entry.data.settled_at!);
    });

    it("drops the trailing prose round from the optimistic trace when the ask resolves a body-bearing outcome (ADR-0126)", async () => {
      const { queryClient, deps } = setup();
      queryClient.setQueryData(sessionKeys.thread(SID), []);
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      // The ask promise resolves on our signal so events can land mid-turn.
      let resolveAsk!: (o: TurnOutcome) => void;
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>((res) => (resolveAsk = res)),
      );
      let askDone!: Promise<void>;
      act(() => {
        askDone = result.current.handleAsk("q");
      });
      emitProgress(SID, { Thinking: { attempt: 1 } });
      emitProgress(SID, { TextDelta: { delta: "部分答案" } });
      await act(async () => {
        resolveAsk({
          kind: "Textual",
          data: { text_kind: "Agent", body: "部分答案", assumption: null },
        });
        await askDone;
      });
      const thread = queryClient.getQueryData<ThreadEntry[]>(sessionKeys.thread(SID));
      expect(thread).toHaveLength(1);
      const entry = thread?.[0];
      if (entry?.entry !== "Turn") throw new Error("expected a Turn entry");
      // The settle mirror at the wiring seam: the trailing prose round
      // drops from the optimistic trace (it rides the outcome's body, the
      // same clear the backend settle applies), so the turn-end refresh
      // lands no second change.
      expect(entry.data.trace).toEqual([]);
      expect(result.current.liveTurn).toBeNull();
    });

    it("stamps the optimistic record's User invocations and carries the staging on the live turn (review I3, #991)", async () => {
      const { queryClient, deps } = setup();
      queryClient.setQueryData(sessionKeys.thread(SID), []);
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      let resolveAsk!: (o: TurnOutcome) => void;
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>((res) => (resolveAsk = res)),
      );
      let askDone!: Promise<void>;
      act(() => {
        askDone = result.current.handleAsk("q", ["sql-coach", "charting"]);
      });
      // The live exchange's badge face renders the client-known staging
      // immediately (ADR-0119 Decision 5).
      expect(result.current.liveTurn?.invocationNames).toEqual([
        "sql-coach",
        "charting",
      ]);
      await act(async () => {
        resolveAsk({ kind: "Cancelled", data: null });
        await askDone;
      });
      const thread = queryClient.getQueryData<ThreadEntry[]>(sessionKeys.thread(SID));
      expect(thread).toHaveLength(1);
      const entry = thread?.[0];
      if (entry?.entry !== "Turn") throw new Error("expected a Turn entry");
      // The optimistic record stamps the staged names as User-actor
      // invocation records (the badge's settled face) -- the body and hash
      // are the backend's materialization and stay empty until the
      // recorded row lands (the same optimistic degrade as runtime).
      expect(entry.data.invocations).toEqual([
        { id: "sql-coach", body: "", actor: "User", content_hash: "" },
        { id: "charting", body: "", actor: "User", content_hash: "" },
      ]);
      // The staging always rides the wire as the third argument (#992;
      // non-empty here -- the bare-ask [] direction is pinned in the
      // optimistic-append suite).
      expect(askQuestion).toHaveBeenCalledWith("sess-1", "q", [
        "sql-coach",
        "charting",
      ]);
    });
  });

  describe("mergeLiveTrace + buildLiveRounds + liveRoundsToTrace (pure helpers)", () => {
    const row = (over: Partial<LiveTraceRow> = {}): LiveTraceRow => ({
      key: "call-0",
      step: 1,
      name: "explore",
      server: null,
      operationKind: "read",
      summary: "SELECT 1",
      approval: null,
      running: false,
      success: false,
      resultExcerpt: "boom",
      ...over,
    });

    it("choiceToTurnRuntime maps both choice forms onto the attribution shape (#725)", () => {
      // built-in is identity; external lifts the bare adapter string into
      // the attribution's adapter-id object (the only payload difference,
      // per TurnRuntime).
      expect(choiceToTurnRuntime({ kind: "built_in" })).toEqual({ kind: "built_in" });
      expect(choiceToTurnRuntime({ kind: "external", data: "claude-code" })).toEqual({
        kind: "external",
        data: { adapter_id: "claude-code", display_name: null },
      });
    });

    const call = (over: Partial<LiveCall> = {}): LiveCall => ({
      key: "call-0",
      step: 1,
      name: "explore",
      operationKind: "read",
      summary: "SELECT 1",
      running: false,
      success: true,
      resultExcerpt: "",
      ...over,
    });
    const approval = (over: Partial<ApprovalEntry> = {}): ApprovalEntry => ({
      requestId: "req-1",
      server: "acme",
      tool: "fetch",
      operationKind: "network",
      summary: "GET /x",
      receivedAt: 1_000,
      status: { kind: "pending" },
      ...over,
    });
    it("passes plain calls through as ungated rows", () => {
      expect(mergeLiveTrace([call()], [], null)).toEqual([
        expect.objectContaining({ key: "call-0", approval: null, success: true }),
      ]);
    });

    it("trails unmatched approvals (still pending at the gate)", () => {
      const rows = mergeLiveTrace([call()], [approval()], null);
      expect(rows).toHaveLength(2);
      expect(rows[1]).toMatchObject({
        key: "req-1",
        approval: { requestId: "req-1", response: null },
        success: null,
      });
    });

    it("maps an abandoned entry onto the row's abandoned marker (issue #1267)", () => {
      // The dropped call's card renders its terminal state, not a pending
      // card: the merge carries the abandonment through as the marker.
      const rows = mergeLiveTrace([], [approval({ status: { kind: "abandoned" } })], 1);
      expect(rows[0]?.approval).toMatchObject({ requestId: "req-1", response: "abandoned" });
    });

    it("carries the paramValues snapshot onto the approval card row (issue #672)", () => {
      // The pending card is the snapshot's only surface: the approver
      // expands it against a value whose temp file is deleted when the call
      // ends, so the merge must not drop it on the way to the row.
      const values = [{ param: "code", content: "print(1)" }];
      const rows = mergeLiveTrace([], [approval({ paramValues: values })], 1);
      expect(rows[0]?.approval).toMatchObject({
        requestId: "req-1",
        response: null,
        paramValues: values,
      });
    });

    it("stamps a trailing approval row with the current round (issue #610)", () => {
      // The trailing card belongs to the round whose gate holds the turn:
      // the live round grouping reads the step, so a round-2 gate wait must
      // not strand the card in round 1's block.
      const rows = mergeLiveTrace([], [approval()], 2);
      expect(rows[0]?.step).toBe(2);
      // No Thinking yet (step null): falls back to round 1, matching the
      // event handlers' own fallback.
      expect(mergeLiveTrace([], [approval()], null)[0]?.step).toBe(1);
    });

    it("merges by tool name + summary, consuming each approval once", () => {
      const a = approval();
      const rows = mergeLiveTrace(
        [
          call({ key: "call-0", name: "fetch", operationKind: "network", summary: "GET /x" }),
          call({ key: "call-1", name: "fetch", operationKind: "network", summary: "GET /x" }),
        ],
        [a, approval({ requestId: "req-2" })],
        1,
      );
      // Two calls + two approvals -> two merged rows (no trailing card).
      expect(rows.map((r) => r.key)).toEqual(["req-1", "req-2"]);
    });

    it("trails a same-name approval whose summary misses the call row (issue #1501)", () => {
      // The exact-match merge needs both legs: a same-name entry whose
      // summary differs must NOT fold onto the row -- it trails as its own
      // card instead of cross-merging onto a sibling call. The deny path's
      // card body is bounded to the row's identity precisely so this
      // predicate holds for long titles; the negative leg keeps a future
      // name-only "simplification" from passing silently.
      const rows = mergeLiveTrace(
        [call({ name: "fetch", operationKind: "network", summary: "GET /x" })],
        [approval({ summary: "GET /y" })],
        1,
      );
      expect(rows).toHaveLength(2);
      expect(rows[0]).toMatchObject({ key: "call-0", approval: null });
      expect(rows[1]).toMatchObject({ key: "req-1", approval: { requestId: "req-1" } });
    });

    it("merges a resolved deny entry onto its call row (issue #1501)", () => {
      // The external-CLI deny path emits request + resolved back-to-back
      // without a user answer; the resolved entry must fold onto the failed
      // call's row carrying the deny badge, not trail as a separate card.
      const rows = mergeLiveTrace(
        [
          call({
            key: "call-0",
            name: "fetch",
            operationKind: "network",
            summary: "GET /x",
            success: false,
          }),
        ],
        [approval({ status: { kind: "resolved", response: "deny" } })],
        1,
      );
      expect(rows).toHaveLength(1);
      expect(rows[0]).toMatchObject({
        key: "req-1",
        name: "fetch",
        summary: "GET /x",
        approval: { requestId: "req-1", response: "deny" },
      });
    });

    it("liveRoundsToTrace keeps completed calls, drops unsettled rows, groups by round", () => {
      const rounds: LiveRound[] = [
        { rows: [row()] },
        {
          text: "先看一眼数据。",
          rows: [
            // gate-cancelled: no backend trace entry
            row({ key: "req-1", step: 2, name: "fetch", server: "acme", operationKind: "network", summary: "GET /x", approval: { requestId: "req-1", response: "deny" }, success: null }),
            row({ key: "call-2", step: 2, name: "materialize", operationKind: "write", summary: "SELECT 1", success: true, resultExcerpt: "" }),
          ],
        },
      ];
      // Round 2 emitted prose (the TextDelta stream); round 1 emitted none.
      expect(liveRoundsToTrace(rounds)).toEqual([
        {
          calls: [
            {
              name: "explore",
              operation_kind: "read",
              summary: "SELECT 1",
              success: false,
              result_excerpt: "boom",
            },
          ],
        },
        {
          text: "先看一眼数据。",
          calls: [
            {
              name: "materialize",
              operation_kind: "write",
              summary: "SELECT 1",
              success: true,
              result_excerpt: "",
            },
          ],
        },
      ]);
    });

    // The delegation entry's nested sub-trace rides the optimistic turn
    // flow (issue #934): a completed row's subRounds project onto the entry's
    // sub_rounds verbatim, so the optimistic trace equals the backend's
    // recorded rounds for a delegation turn, view affordance included.
    it("liveRoundsToTrace carries a delegation row's sub-rounds onto the entry", () => {
      const delegation: LiveTraceRow = {
        key: "call-0",
        step: 1,
        name: "analyst",
        server: null,
        operationKind: "execute",
        summary: "clean the sheet",
        approval: null,
        running: false,
        success: true,
        resultExcerpt: "",
        subRounds: [
          {
            text: "Checking the sheet first.",
            calls: [
              {
                name: "explore",
                operation_kind: "read",
                summary: "SELECT count(*) AS n FROM result_1",
                success: true,
                result_excerpt: "",
              },
            ],
          },
        ],
      };
      expect(liveRoundsToTrace([{ rows: [delegation] }])).toEqual([
        {
          calls: [
            {
              name: "analyst",
              operation_kind: "execute",
              summary: "clean the sheet",
              success: true,
              result_excerpt: "",
              sub_rounds: [
                {
                  text: "Checking the sheet first.",
                  calls: [
                    {
                      name: "explore",
                      operation_kind: "read",
                      summary: "SELECT count(*) AS n FROM result_1",
                      success: true,
                      result_excerpt: "",
                    },
                  ],
                },
              ],
            },
          ],
        },
      ]);
    });

    it("liveRoundsToTrace keeps a prose-only round (a cancel mid-batch)", () => {
      // A round that emitted prose but completed no calls still records as a
      // round carrying the text -- matching the backend, which opens the
      // round when the tool-call reply arrives, not when a call completes.
      expect(liveRoundsToTrace([{ text: "先看一眼数据。", rows: [] }])).toEqual([
        { text: "先看一眼数据。", calls: [] },
      ]);
    });

    it("liveRoundsToTrace drops the trailing prose on a body-bearing outcome (ADR-0126)", () => {
      // The settle mirror: a Textual/Materialized outcome carries the
      // terminal text itself, so the trailing call-less round's prose
      // clears (and the emptied round drops) -- the same clear the backend
      // settle applies, so the turn-end refresh converges with no change.
      const rounds: LiveRound[] = [{ rows: [row()] }, { text: "部分答案", rows: [] }];
      const outcome: TurnOutcome = {
        kind: "Textual",
        data: { text_kind: "Clarify", body: "部分答案", assumption: null },
      };
      expect(liveRoundsToTrace(rounds, outcome)).toEqual([
        {
          calls: [
            {
              name: "explore",
              operation_kind: "read",
              summary: "SELECT 1",
              success: false,
              result_excerpt: "boom",
            },
          ],
        },
      ]);
    });

    it("liveRoundsToTrace keeps the trailing partial prose on Cancelled (the #628 settle mirror)", () => {
      // A non-body outcome keeps the trailing partial prose -- the diagnosis
      // settle the backend records -- so the refresh lands the same round.
      const rounds: LiveRound[] = [{ rows: [row()] }, { text: "半截答案", rows: [] }];
      expect(liveRoundsToTrace(rounds, { kind: "Cancelled", data: null })).toEqual([
        {
          calls: [
            {
              name: "explore",
              operation_kind: "read",
              summary: "SELECT 1",
              success: false,
              result_excerpt: "boom",
            },
          ],
        },
        { text: "半截答案", calls: [] },
      ]);
    });

    it("liveRoundsToTrace keeps a call-bearing trailing round's prose under a body-bearing outcome", () => {
      // The fork clears only the call-LESS trailing round -- `rows.length
      // === 0` is the client-side saw_call (no call event landed on the
      // round). A trailing round that carried calls keeps its prose under a
      // body-bearing outcome too: the backend re-states that text as the
      // terminal answer (terminal_text's fallback) while the round keeps
      // its own slot, so the optimistic trace must match.
      const rounds: LiveRound[] = [
        { rows: [row()], text: "answer alongside the batch" },
      ];
      const outcome: TurnOutcome = {
        kind: "Textual",
        data: { text_kind: "Agent", body: "answer alongside the batch", assumption: null },
      };
      expect(liveRoundsToTrace(rounds, outcome)).toEqual([
        {
          text: "answer alongside the batch",
          calls: [
            {
              name: "explore",
              operation_kind: "read",
              summary: "SELECT 1",
              success: false,
              result_excerpt: "boom",
            },
          ],
        },
      ]);
    });

    it("threads the failure detail through merge + grouping + the settle projection (issue #1610)", () => {
      // The wire's failure_detail rides the whole live chain -- the fold's
      // call, the merge, the round grouping, and the settled projection back
      // onto the trace shape -- so the live anchor and the optimistic record
      // both render the full model-visible text. A row without one (a
      // pre-#1610 record, a no-text arm) keeps an absent key: the anchor
      // falls back to the excerpt.
      const failed = call({
        success: false,
        resultExcerpt: "boom…",
        failureDetail: "boom: relation not found (full text)",
      });
      const trace = liveRoundsToTrace(
        buildLiveRounds(
          { step: 1, calls: [failed], roundTexts: [], roundThinkingTexts: [], roundThinkings: [], delegations: {} },
          [],
        ),
      );
      expect(trace[0]?.calls[0]?.failure_detail).toBe(
        "boom: relation not found (full text)",
      );
      const plain = call({ success: false, resultExcerpt: "boom" });
      const plainTrace = liveRoundsToTrace(
        buildLiveRounds(
          { step: 1, calls: [plain], roundTexts: [], roundThinkingTexts: [], roundThinkings: [], delegations: {} },
          [],
        ),
      );
      expect(plainTrace[0]?.calls[0]?.failure_detail).toBeUndefined();
    });

    it("threads the landed write stats through merge + grouping + the settle projection (issue #1621)", () => {
      // The wire's lines_added / lines_removed / replacements ride the
      // whole live chain like the failure detail above -- the settled row
      // renders the same badge a resumed (recipe-played) row would, the
      // zero-mapping projection parity. A row without them (every
      // non-write arm, a failed call) keeps absent keys: no badge, no
      // replacements line.
      const wrote = call({
        success: true,
        resultExcerpt: "",
        linesAdded: 12,
        linesRemoved: 3,
        replacements: 2,
      });
      const trace = liveRoundsToTrace(
        buildLiveRounds(
          { step: 1, calls: [wrote], roundTexts: [], roundThinkingTexts: [], roundThinkings: [], delegations: {} },
          [],
        ),
      );
      expect(trace[0]?.calls[0]).toMatchObject({
        lines_added: 12,
        lines_removed: 3,
        replacements: 2,
      });
      const plain = call({ success: true, resultExcerpt: "" });
      const plainTrace = liveRoundsToTrace(
        buildLiveRounds(
          { step: 1, calls: [plain], roundTexts: [], roundThinkingTexts: [], roundThinkings: [], delegations: {} },
          [],
        ),
      );
      expect(plainTrace[0]?.calls[0]?.lines_added).toBeUndefined();
      expect(plainTrace[0]?.calls[0]?.lines_removed).toBeUndefined();
      expect(plainTrace[0]?.calls[0]?.replacements).toBeUndefined();
    });

    it("carries the landed write stats through a delegation's running fold (issue #1621)", () => {
      // A sub-agent's completed write rides the shared completion landing
      // (completeCallAt) into the buffer's fold, and foldRounds projects
      // that fold onto the running panel's rows -- the panel's settled rows
      // render through the same traceEntryFromRow as the main rail, so the
      // stats must survive this hand-synced table too, or the running
      // panel's write/edit rows show no badge until the delegation
      // completes and the wire's sub_rounds take over (the settle
      // isomorphism torn for the delegation's whole run).
      const agent = call({ name: "agent", callId: "d1", summary: "fix things" });
      const wrote = call({
        key: "sub-0",
        step: 1,
        name: "write",
        operationKind: "write",
        success: true,
        resultExcerpt: "",
        linesAdded: 12,
        linesRemoved: 3,
        replacements: 2,
      });
      const rounds = buildLiveRounds(
        {
          step: 1,
          calls: [agent],
          roundTexts: [],
          roundThinkingTexts: [],
          roundThinkings: [],
          delegations: {
            d1: { task: "fix the widget", fold: { step: 1, calls: [wrote], roundThinkings: [] } },
          },
        },
        [],
      );
      expect(rounds[0]?.rows[0]?.delegation?.rounds[0]?.rows[0]).toMatchObject({
        linesAdded: 12,
        linesRemoved: 3,
        replacements: 2,
      });
    });

    it("threads the cut summary detail through merge + grouping + the settle projection (issue #1636)", () => {
      // The wire's summary_detail rides the whole live chain like the
      // failure detail above -- the settled row's fold expands the model's
      // original argument while the line keeps the bounded head, and the
      // optimistic record matches what a resumed (recipe-played) row would
      // render. A row without one (an uncut argument, every arm the wire
      // omits it on) keeps an absent key: the fold falls back to the head.
      const fullText = "SELECT * FROM people WHERE name = 'ada' ORDER BY id";
      const cut = call({
        name: "sandbox_sql",
        operationKind: "execute",
        summary: "SELECT * FROM people WHERE…",
        summaryDetail: fullText,
      });
      const trace = liveRoundsToTrace(
        buildLiveRounds(
          { step: 1, calls: [cut], roundTexts: [], roundThinkingTexts: [], roundThinkings: [], delegations: {} },
          [],
        ),
      );
      expect(trace[0]?.calls[0]?.summary_detail).toBe(fullText);
      const plain = call({ summary: "SELECT 1" });
      const plainTrace = liveRoundsToTrace(
        buildLiveRounds(
          { step: 1, calls: [plain], roundTexts: [], roundThinkingTexts: [], roundThinkings: [], delegations: {} },
          [],
        ),
      );
      expect(plainTrace[0]?.calls[0]?.summary_detail).toBeUndefined();
    });

    it("carries the cut summary detail through a delegation's running fold (issue #1636)", () => {
      // Mirror of the landed-stats fold test above: a sub-agent's cut SQL
      // rides the shared completion landing (completeCallAt) into the
      // buffer's fold, and foldRounds projects it onto the running panel's
      // rows -- the panel's rows expand through the same summaryDetail the
      // main rail's rows carry, or the running panel degrades to the head
      // for the delegation's whole run.
      const fullText = "SELECT * FROM people WHERE name = 'ada' ORDER BY id";
      const agent = call({ name: "agent", callId: "d1", summary: "fix things" });
      const cut = call({
        key: "sub-0",
        step: 1,
        name: "sandbox_sql",
        operationKind: "execute",
        summary: "SELECT * FROM people WHERE…",
        summaryDetail: fullText,
      });
      const rounds = buildLiveRounds(
        {
          step: 1,
          calls: [agent],
          roundTexts: [],
          roundThinkingTexts: [],
          roundThinkings: [],
          delegations: {
            d1: { task: "fix the widget", fold: { step: 1, calls: [cut], roundThinkings: [] } },
          },
        },
        [],
      );
      expect(rounds[0]?.rows[0]?.delegation?.rounds[0]?.rows[0]).toMatchObject({
        summaryDetail: fullText,
      });
    });

    it("buildLiveRounds turns padded null slots into absent members (a round that emitted none)", () => {
      // withRoundSlot pads skipped rounds with null (round 1 emitted nothing
      // when round 2's event lands first); the derivation converts the
      // padding to absent members -- round 1's round carries neither prose
      // nor thinking, not null placeholders.
      const rounds = buildLiveRounds(
        { step: 2, calls: [], roundTexts: [null, "第二轮散文。"], roundThinkingTexts: [null, null], roundThinkings: [null, null], delegations: {} },
        [],
      );
      expect(rounds).toHaveLength(2);
      expect(rounds[0]?.text).toBeUndefined();
      expect(rounds[0]?.thinking).toBeUndefined();
      expect(rounds[0]?.rows).toEqual([]);
      expect(rounds[1]?.text).toBe("第二轮散文。");
    });

    it("liveRoundsToTrace attaches per-round thinking to its round (issue #610)", () => {
      // The live thinking fold survives the settle swap: the round's thinking
      // block lands on the optimistic record's round, not dropped at fold
      // time. Rounds without thinking stay thinking-free (honest degrade).
      const thinking = { duration_ms: 900, text: "reasoning" };
      const trace = liveRoundsToTrace([
        { text: "先看一眼数据。", rows: [] },
        { thinking, rows: [] },
      ]);
      expect(trace).toEqual([
        { text: "先看一眼数据。", calls: [] },
        { thinking: { duration_ms: 900, text: "reasoning" }, calls: [] },
      ]);
      // Identity, not just structure (issue #620): the settle seed keys on
      // the thinking block's REFERENCE, so the projection must carry the
      // same object -- a structurally-equal clone would break the seed while
      // this toEqual above stays green.
      expect(trace[1]?.thinking).toBe(thinking);
    });

    it("buildLiveRounds spans rows leading the slot arrays; the projection preserves the round order (issue #620)", () => {
      // A call can land in round 3 while only round 1 emitted prose (the
      // slot arrays lag the dispatch stream): the single derivation spans by
      // step, and the settle projection walks the rounds in order -- the
      // settled trace reads the same round sequence the exchange rendered,
      // with the empty middle round dropped and no arrival-order artifacts.
      const rounds = buildLiveRounds(
        // The grouping inputs only (the derivation's Pick): no question /
        // askedAt -- the turn identity is not the derivation's concern.
        {
          step: 3,
          delegations: {},
          calls: [
            call({
              key: "call-2",
              step: 3,
              name: "materialize",
              operationKind: "write",
              summary: "SELECT 3",
            }),
          ],
          roundTexts: ["先看一眼数据。"],
          roundThinkingTexts: [],
          roundThinkings: [],
        },
        [],
      );
      expect(rounds.map((r) => [r.text, r.rows.map((row) => row.key)])).toEqual([
        ["先看一眼数据。", []],
        [undefined, []],
        [undefined, ["call-2"]],
      ]);
      expect(liveRoundsToTrace(rounds)).toEqual([
        { text: "先看一眼数据。", calls: [] },
        {
          calls: [
            {
              name: "materialize",
              operation_kind: "write",
              summary: "SELECT 3",
              success: true,
              result_excerpt: "",
            },
          ],
        },
      ]);
    });
  });

  describe("optimistic thread append + selective invalidate (ADR-0051)", () => {
    it("appends the new turn to the thread cache via setQueryData", async () => {
      const { queryClient, deps } = setup();
      queryClient.setQueryData(sessionKeys.thread(SID), []);
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(askQuestion).mockResolvedValue(textualOutcome("answer"));

      await act(async () => {
        await result.current.handleAsk("why?");
      });

      // A bare ask carries an empty staging array on the wire (#992):
      // the hook-layer half of the absent-equals-empty contract.
      expect(askQuestion).toHaveBeenCalledWith("sess-1", "why?", []);
      const thread = queryClient.getQueryData<unknown[]>(sessionKeys.thread(SID));
      expect(thread).toHaveLength(1);
      expect(thread?.[0]).toMatchObject({
        entry: "Turn",
        data: { question: "why?", outcome: { kind: "Textual" } },
      });
    });

    it("appends even when the thread cache has no prior entry (first ask, old===undefined)", async () => {
      const { queryClient, deps } = setup();
      // No setQueryData seed: the thread query has not resolved yet (first ask
      // on a cold session), so setQueryData's updater receives undefined. The
      // append must mint the initial [newEntry] array via the `old ? ... :`
      // branch, not crash reading old.length.
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(askQuestion).mockResolvedValue(textualOutcome("answer"));

      await act(async () => {
        await result.current.handleAsk("q");
      });

      const thread = queryClient.getQueryData<unknown[]>(sessionKeys.thread(SID));
      expect(thread).toHaveLength(1);
      expect(thread?.[0]).toMatchObject({ entry: "Turn" });
    });

    it("stamps the ask-time external choice onto the optimistic record (#725)", async () => {
      const { queryClient, deps } = setup();
      queryClient.setQueryData(sessionKeys.thread(SID), []);
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(getSessionRuntime).mockResolvedValue({ kind: "external", data: "claude-code" });
      vi.mocked(askQuestion).mockResolvedValue(textualOutcome("answer"));

      await act(async () => {
        await result.current.handleAsk("why?");
      });

      // The choice read precedes the ask dispatch: the stamped value mirrors
      // the turn-top snapshot as of submit. set_session_runtime is
      // lock-light (never blocks on a turn), so ordering the read this way
      // keeps the only mismatch window to the read-to-dispatch gap -- a
      // settle-time read would widen it to the turn's whole duration.
      expect(getSessionRuntime).toHaveBeenCalledWith(SID);
      // Single read, fired at ask: a settle-time re-read (the rejected
      // compromise) would still pass the ordering pin above but not this
      // count.
      expect(getSessionRuntime).toHaveBeenCalledTimes(1);
      expect(vi.mocked(getSessionRuntime).mock.invocationCallOrder[0]).toBeLessThan(
        vi.mocked(askQuestion).mock.invocationCallOrder[0],
      );

      const thread = queryClient.getQueryData<ThreadEntry[]>(sessionKeys.thread(SID));
      expect(thread?.[0]).toMatchObject({
        entry: "Turn",
        data: {
          provenance: { runtime: { kind: "external", data: { adapter_id: "claude-code", display_name: null } } },
        },
      });
    });

    it("stamps a built_in choice as the built-in runtime", async () => {
      const { queryClient, deps } = setup();
      queryClient.setQueryData(sessionKeys.thread(SID), []);
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(getSessionRuntime).mockResolvedValue({ kind: "built_in" });
      vi.mocked(askQuestion).mockResolvedValue(textualOutcome("answer"));

      await act(async () => {
        await result.current.handleAsk("q");
      });

      const thread = queryClient.getQueryData<ThreadEntry[]>(sessionKeys.thread(SID));
      expect(thread?.[0]).toMatchObject({
        entry: "Turn",
        data: { provenance: { runtime: { kind: "built_in" } } },
      });
    });

    it("degrades honestly (no runtime stamped) when the choice read fails", async () => {
      const { queryClient, deps } = setup();
      queryClient.setQueryData(sessionKeys.thread(SID), []);
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(getSessionRuntime).mockRejectedValue(new Error("ipc down"));
      vi.mocked(askQuestion).mockResolvedValue(textualOutcome("answer"));

      await act(async () => {
        await result.current.handleAsk("q");
      });

      // The ask still succeeds; only the attribution is absent -- the
      // unrecorded-turn degradation, rendered markerless until reopened.
      const thread = queryClient.getQueryData<ThreadEntry[]>(sessionKeys.thread(SID));
      const first = thread?.[0];
      expect(first?.entry).toBe("Turn");
      if (first?.entry === "Turn") {
        expect(first.data.provenance.runtime).toBeUndefined();
      }
    });

    it("reopens the busy gate when the unmapped choice throws (#825)", async () => {
      // The stamp's designed loud failure (#725) rejects handleAsk from
      // inside the tail try; the fire paths' log-only catches (#825) rest
      // on the tail finally clearing loading BEFORE the rejection escapes
      // -- pin the reopen directly, the safety story no other test observes.
      const { deps, setTurnLoading } = setup();
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      // Once, not a plain override: clearAllMocks never restores a mock's
      // implementation, so a lingering resolved value would poison every
      // later test that rides the factory default (the read is single-shot
      // per ask, so one Once covers it).
      vi.mocked(getSessionRuntime).mockResolvedValueOnce(
        { kind: "genuinely_unmapped" } as unknown as SessionRuntimeChoice,
      );
      vi.mocked(askQuestion).mockResolvedValue(textualOutcome("answer"));

      let rejection: unknown;
      await act(async () => {
        rejection = await result.current.handleAsk("q").catch((e: unknown) => e);
      });

      expect((rejection as Error).message).toContain("unhandled runtime choice");
      expect(setTurnLoading).toHaveBeenLastCalledWith(false);
    });

    it("invalidates workingSet + active on a Materialized outcome", async () => {
      const { invalidateSpy, deps } = setup();
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(askQuestion).mockResolvedValue(materializedOutcome("result_1"));

      await act(async () => {
        await result.current.handleAsk("build it");
      });

      const invalidatedKeys = invalidateSpy.mock.calls.map(
        (call) => (call[0] as { queryKey: unknown }).queryKey,
      );
      expect(invalidatedKeys).toContainEqual(sessionKeys.workingSet(SID));
      expect(invalidatedKeys).toContainEqual(sessionKeys.active(SID));
    });

    it("routes the turn-end refresh through the seam's cascade entry (#1088)", async () => {
      const { deps } = setup();
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(askQuestion).mockResolvedValue(materializedOutcome("result_1"));

      await act(async () => {
        await result.current.handleAsk("build it");
      });

      expect(invalidateSessionData).toHaveBeenCalledWith(deps.queryClient, SID);
    });

    it("refreshes the thread on EVERY settled outcome (the recorded row converges the append)", async () => {
      // ADR-0124 (issue #1088): the recorded row carries settle-computed
      // fields the optimistic append cannot know (the artifact manifest, the
      // terminal body, invocation hashes), and record_turn commits before
      // the ask resolves -- the refetch lands a richer row, never a wipe.
      // A textual outcome matters most here: it is the artifact-carrying
      // shape with no working-set change of its own.
      const { invalidateSpy, deps } = setup();
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(askQuestion).mockResolvedValue(textualOutcome("answer"));

      await act(async () => {
        await result.current.handleAsk("build it");
      });

      const invalidatedKeys = invalidateSpy.mock.calls.map(
        (call) => (call[0] as { queryKey: unknown }).queryKey,
      );
      expect(invalidatedKeys).toContainEqual(sessionKeys.thread(SID));
      expect(invalidatedKeys).toContainEqual(sessionKeys.workingSet(SID));
      expect(invalidatedKeys).toContainEqual(sessionKeys.active(SID));
    });

    it("invalidates the model config on a non-Materialized outcome too (Textual, ADR-0095)", async () => {
      // Issue #1088: the turn-end cascade now runs on every settled outcome
      // (the recorded row's settle-computed fields), so a textual turn
      // refreshes workingSet/active/thread AND the model config -- an
      // external-runtime turn's discovered catalog lands on the backend
      // handle cache regardless of how the turn ended.
      const { invalidateSpy, deps } = setup();
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(askQuestion).mockResolvedValue(textualOutcome("answer"));

      await act(async () => {
        await result.current.handleAsk("q");
      });

      expect(invalidateSpy).toHaveBeenCalledWith({
        queryKey: sessionKeys.modelConfig(SID),
      });
    });

    it("surfaces a refresh failure via setError without skipping setTurnLoading(false)", async () => {
      const { queryClient, invalidateSpy, deps, setError, setTurnLoading } = setup();
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(askQuestion).mockResolvedValue(materializedOutcome("result_1"));
      invalidateSpy.mockRejectedValueOnce(new Error("refresh failed"));

      await act(async () => {
        await result.current.handleAsk("build it");
      });

      // A refresh reject reaches setError (tagged ask) AND setTurnLoading(false)
      // still runs -- QuestionBar is not left locked forever. setError(null)
      // ran at the ask start (clear), then the refresh reject set the error.
      expect(setError).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "ask" }));
      // The refreshFailed option selects the "saved, but refreshing" banner
      // (ADR-0069). The stub intl returns "err" for every descriptor, so the
      // observable seam here is the descriptor id, not the composed message
      // (the wording itself is pinned in toAppError.test.ts).
      expect(vi.mocked(deps.intl.formatMessage)).toHaveBeenLastCalledWith(
        expect.objectContaining({ id: "error.flow.savedRefreshFailed" }),
        expect.anything(),
      );
      expect(setTurnLoading).toHaveBeenLastCalledWith(false);
      // Thread cache holds the optimistic append (a refresh failure skips
      // the refetch, so the append stands).
      const thread = queryClient.getQueryData<unknown[]>(sessionKeys.thread(SID));
      expect(thread).toHaveLength(1);
      expect(thread?.[0]).toMatchObject({ entry: "Turn" });
    });
  });

  describe("viewed method timing (issue #229 -- auto-select)", () => {
    it("calls markProduced on a Materialized outcome (auto-select)", async () => {
      const { viewed, deps } = setup();
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(askQuestion).mockResolvedValue(materializedOutcome("result_7"));

      await act(async () => {
        await result.current.handleAsk("build it");
      });

      expect(viewed.markProduced).toHaveBeenCalledTimes(1);
      expect(viewed.markProduced).toHaveBeenCalledWith("result_7");
    });

    it("does NOT call markProduced on a non-Materialized outcome", async () => {
      const { viewed, deps } = setup();
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      vi.mocked(askQuestion).mockResolvedValue(textualOutcome("answer"));

      await act(async () => {
        await result.current.handleAsk("q");
      });

      expect(viewed.markProduced).not.toHaveBeenCalled();
    });
  });

  describe("handleCancel", () => {
    it("calls cancelQuery with the session id", async () => {
      const { deps } = setup();
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await act(async () => {
        await result.current.handleCancel();
      });
      expect(cancelQuery).toHaveBeenCalledWith(SID);
    });

    it("surfaces a cancel failure via setError (tagged ask)", async () => {
      const { deps, setError } = setup();
      vi.mocked(cancelQuery).mockRejectedValueOnce(new Error("cancel failed"));
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      await act(async () => {
        await result.current.handleCancel();
      });
      expect(setError).toHaveBeenCalledTimes(1);
    });
  });

  describe("turn clock (issue #1264 turn-clock ruling, #1612 re-host)", () => {
    // The figure's stamps ride liveTurn (`askedAt` / `pausedSince`): the
    // ask stamp while the turn is in flight, frozen at the earliest PENDING
    // approval's arrival while the gate holds the user's turn. Derived,
    // never stored.
    it("starts at the ask stamp and dies with the turn", async () => {
      const { deps } = setup();
      const nowSpy = vi.spyOn(Date, "now").mockReturnValue(1_000);
      let resolveAsk!: (outcome: TurnOutcome) => void;
      vi.mocked(askQuestion).mockImplementationOnce(
        () =>
          new Promise<TurnOutcome>((res) => {
            resolveAsk = res;
          }),
      );
      const { result } = renderHook(() => useTurnFlow(SID, deps));
      expect(result.current.liveTurn).toBeNull();
      await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
      let askPromise!: Promise<void>;
      act(() => {
        askPromise = result.current.handleAsk("问");
      });
      expect(result.current.liveTurn?.askedAt).toBe(1_000);
      expect(result.current.liveTurn?.pausedSince).toBeNull();
      await act(async () => {
        resolveAsk(textualOutcome("答案"));
        await askPromise;
      });
      expect(result.current.liveTurn).toBeNull();
      nowSpy.mockRestore();
    });

    it("freezes at the earliest pending approval's arrival while the gate holds", () => {
      const { deps } = setup();
      vi.mocked(askQuestion).mockImplementation(
        () => new Promise<TurnOutcome>(() => {}),
      );
      const entry = (receivedAt: number, kind: "pending" | "resolved") =>
        ({
          requestId: `req-${receivedAt}`,
          server: "acme",
          tool: "fetch",
          operationKind: "network",
          summary: "GET /x",
          receivedAt,
          status:
            kind === "pending"
              ? ({ kind: "pending" } as const)
              : ({ kind: "resolved", response: "allow_once" } as const),
        }) satisfies ApprovalEntry;
      const { result, rerender } = renderHook(
        ({ approvals }: { approvals: ApprovalEntry[] }) =>
          useTurnFlow(SID, { ...deps, approvals }),
        { initialProps: { approvals: [entry(5_000, "pending"), entry(9_000, "pending")] } },
      );
      act(() => {
        void result.current.handleAsk("问");
      });
      // Arrival order is gateway order -- the FIRST pending is the earliest
      // hold, and the figure freezes there.
      expect(result.current.liveTurn?.pausedSince).toBe(5_000);
      // The first approval resolves: the clock resumes (null) only when no
      // pending remains -- the later hold re-freezes the figure at ITS
      // arrival.
      rerender({ approvals: [entry(5_000, "resolved"), entry(9_000, "pending")] });
      expect(result.current.liveTurn?.pausedSince).toBe(9_000);
      rerender({ approvals: [entry(5_000, "resolved"), entry(9_000, "resolved")] });
      expect(result.current.liveTurn?.pausedSince).toBeNull();
    });
  });
});

describe("StatsSnapshot live publishing (ADR-0164 Decision 7)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    turnProgressCb.current = null;
  });

  it("writes the boundary snapshot to the liveStats leaf and clears it at settle", async () => {
    const { deps, queryClient } = setup();
    let resolveAsk!: (o: TurnOutcome) => void;
    vi.mocked(askQuestion).mockImplementation(
      () => new Promise<TurnOutcome>((res) => { resolveAsk = res; }),
    );
    const { result } = renderHook(() => useTurnFlow(SID, deps));
    await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
    let ask!: Promise<void>;
    act(() => {
      ask = result.current.handleAsk("q");
    });
    const snapshot = {
      stats: {
        steps: 1,
        llm_ms: 100,
        tool_ms: 0,
        ttft_ms: 10,
        ttft_steps: 1,
        decode_ms: 50,
        decode_tokens: 20,
      },
      usage: {
        input_tokens: 100,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 20,
      },
      occupancy: { tokens: 100, limit: 200_000 },
    };
    emitProgress(SID, { StatsSnapshot: snapshot });
    expect(queryClient.getQueryData(sessionKeys.liveStats(SID))).toEqual(snapshot);
    // A later delta must not clobber the boundary snapshot.
    emitProgress(SID, { TextDelta: { delta: "x" } });
    expect(queryClient.getQueryData(sessionKeys.liveStats(SID))).toEqual(snapshot);

    await act(async () => {
      resolveAsk(textualOutcome("done"));
      await ask;
    });
    expect(queryClient.getQueryData(sessionKeys.liveStats(SID))).toBeNull();
  });

  it("drops a late StatsSnapshot after the turn settled (no resurrect)", async () => {
    const { deps, queryClient } = setup();
    vi.mocked(askQuestion).mockResolvedValue(textualOutcome("done"));
    const { result } = renderHook(() => useTurnFlow(SID, deps));
    await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
    await act(async () => {
      await result.current.handleAsk("q");
    });
    emitProgress(SID, {
      StatsSnapshot: {
        stats: { steps: 1, llm_ms: 1, tool_ms: 0, ttft_ms: 0, ttft_steps: 0, decode_ms: 0, decode_tokens: 0 },
      },
    });
    expect(queryClient.getQueryData(sessionKeys.liveStats(SID))).toBeNull();
  });

  it("clears a stale liveStats leaf when a fresh ask starts", async () => {
    const { deps, queryClient } = setup();
    let resolveAsk!: (o: TurnOutcome) => void;
    vi.mocked(askQuestion).mockImplementation(
      () => new Promise<TurnOutcome>((res) => { resolveAsk = res; }),
    );
    const { result } = renderHook(() => useTurnFlow(SID, deps));
    await waitFor(() => expect(turnProgressCb.current).not.toBeNull());
    // A stale leaf a previous turn left behind (the settle clear is the
    // primary guard; the submit clear is defense-in-depth).
    const stale = {
      stats: { steps: 2, llm_ms: 500, tool_ms: 0, ttft_ms: 0, ttft_steps: 0, decode_ms: 0, decode_tokens: 0 },
    };
    queryClient.setQueryData(sessionKeys.liveStats(SID), stale);
    let ask!: Promise<void>;
    act(() => {
      ask = result.current.handleAsk("q");
    });
    expect(queryClient.getQueryData(sessionKeys.liveStats(SID))).toBeNull();
    await act(async () => {
      resolveAsk(textualOutcome("done"));
      await ask;
    });
  });
});
