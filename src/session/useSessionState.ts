import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useIntl } from "react-intl";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  conflictKeepMine,
  conflictSaveAsNew,
  conversation,
  peekPendingConflict,
  takePersistError,
  takeSourceNotices,
} from "../api";
import { toAppError } from "../lib/error-presentation";
import { sessionKeys } from "./queryKeys";
import { useIngestFlow, type IngestProgress } from "./useIngestFlow";
import {
  invalidateSessionData,
  useWorkingSetData,
  type UseWorkingSetSurfacesBase,
} from "./useWorkingSet";
import { useTurnFlow, type LiveTurn } from "./useTurnFlow";
import { useRightSidebarCollapse } from "./useRightSidebarCollapse";
import type { ApprovalEntry } from "./useApprovalEvents";
import { findLatestMaterializedPrimary } from "./workspace";
import type { AppError, SessionFlowKind } from "../types/error";
import type { DatasetDescriptor, GuidanceRequest, SheetGuidance, StaleAnchor } from "../types/dataset";
import type { PendingConflict, SaveError, SourceNotice } from "../types/session";
import type { ThreadEntry } from "../types/thread";

// Per-session state + actions (ADR-0051). The shell (<App>) creates the
// session id and renders <SessionPane key={sid} sessionId={sid} />; this hook
// owns everything inside: server state (thread via TanStack Query; the
// working-set descriptors via the useWorkingSet read slice) and client UI
// state (the fold posture / loading / dialogs -- the open tabs + active
// pointer live in the pane, #1689). The hook IS the ADR-0051
// "per-tab component autonomy" -- a future multi-session shell renders one
// SessionPane per open id and the keyed caches stay isolated by the
// `['session', sid, ...]` prefix.
//
// ADR-0123: the working-set DOMAIN (its mutations, delete machine, pick
// resolution, and preview) lives in the useWorkingSet seam, hosted by the
// session pane (the active dataset tab's detail face -- the master-detail
// tab retired, #1689). This hook stays the turn-flow orchestration --
// it re-exposes the read slice's descriptors for the pane's own surfaces
// (rail badges, error aggregation) and hands the
// ingest flow + the pane the mutation surfaces (error banner / busy union /
// persist poll) that keep cross-domain reporting pane-level.

// AppError / AppErrorKind / SessionFlowKind live in ../types/error (issue
// #194). The verb prefix logic ("{verb} failed:" / "{verb} saved, but
// refreshing ...") is module-internal to error-presentation (ADR-0069): every
// reject + the post-mutation refresh reject below reach it through the
// single kind-driven toAppError entry (refresh rejects pass { refreshFailed:
// true }).

// Module-level empty constant so `query.data ?? EMPTY` keeps a stable
// reference across renders while the query is still loading (avoids cascading
// re-renders in the useMemo/useCallback that consume `thread`).
const EMPTY_THREAD: ThreadEntry[] = [];

export interface UseSessionState {
  // Server state (ADR-0051): backend is truth.
  datasets: DatasetDescriptor[];
  activeName: string | null;
  thread: ThreadEntry[];
  // Derived from the working set (runtime truth, ADR-0051). Shared with the
  // rail's stale badges so the map is built once per session, not twice.
  staleByReference: ReadonlyMap<string, StaleAnchor>;
  /** Issue #763: the session queries' errors in a fixed order (working
   *  set -> active -> thread); empty while all are healthy. The `data ??`
   *  fallbacks keep the derivations rendering through a failure, so this
   *  aggregate is the pane's only error signal -- it drives the session-level
   *  disclosure banner. */
  queryErrors: ReadonlyArray<Error>;
  /** #1689 review: true while the thread and the working-set descriptors
   *  both hold real data (not a loading / cache-reset fallback). The pane's
   *  prune pass gates on it -- the reset window must not read the empty
   *  fallback as a GC and wipe the tab group. */
  sourcesReady: boolean;
  // Client UI state.
  /** ADR-0083 (issue #298): the right sidebar's fold. Cold-start collapsed;
   *  the session's first content landing auto-expands a closed panel once
   *  (ADR-0155's single rule, subsuming the ADR-0083 one-shot and its #771
   *  init scan), then it is manual. The open tabs + active pointer live in
   *  the pane (#1689) -- this hook owns only the fold posture. */
  rightSidebarCollapsed: boolean;
  /** Issue #1685: the expanded panel's fullwidth posture (session-ephemeral,
   *  reset by the fold). The pane renders it as the session-body's
   *  .right-sidebar-fullwidth class + reports it to the shell-level bar. */
  rightSidebarFullwidth: boolean;
  /** Derived union (turnLoading || mutationLoading): the pane-consumption
   *  ADR-0040 execution-window gate -- either domain in flight disables. */
  loading: boolean;
  /** The turn domain alone (ask/cancel in flight): what the shell-level bar
   *  keys off (Stop button + disabled input, ADR-0021). Dataset/ingest
   *  mutations never flip it, so their in-flight window leaves the bar
   *  untouched. */
  turnLoading: boolean;
  /** The in-flight turn's live trace (ADR-0078, issue #297; process face
   *  ADR-0151): the rail renders it as a live chat exchange (question +
   *  prose segments + the activity line + sealed folds). null when no turn
   *  is running. Client UI state only; folds into
   *  the optimistic TurnRecord.trace when the turn settles. The turn clock
   *  rides it (`askedAt` / `pausedSince`, #1612). */
  liveTurn: LiveTurn | null;
  error: AppError | null;
  /** The most recent per-turn save failure as a typed SaveError (issue #120),
   *  rendered via the locale catalog in the session pane's persist-warning
   *  banner. null after a clean save or once read. */
  persistError: SaveError | null;
  /** Issue #1715 (ADR-0035 D3): the pending external-change conflict that
   *  suspended the auto-write, polled NON-consumingly after every settle
   *  point that also polls `persistError`. Non-null renders the conflict
   *  decision face (reload / keep mine / save as new); a resolution that
   *  lands clears it here while the decision commands clear the backend
   *  slot. While it is non-null the session's changes are NOT on disk. */
  pendingConflict: PendingConflict | null;
  /** ADR-0136: source status notices from a watermark-hit resume -- the open
   *  succeeded but a source file is missing / changed since settle. Drained
   *  once per pane mount; rendered as a right-sidebar notice. */
  sourceNotices: SourceNotice[];
  guidance: { request: GuidanceRequest; path: string } | null;
  /** Issue #748: the guided-submit failure rendered inline inside the
   *  GuidedLoadDialog (the right-sidebar banner would sit behind the modal
   *  scrim). null outside a failed guided submit; cleared on re-submit /
   *  cancel / a freshly routed guidance. */
  guidanceError: AppError | null;
  /** Issue #748: files left unprocessed by a terminally halted batch
   *  (cancel-halt / Error-halt), rendered as a right-sidebar notice; null
   *  otherwise and cleared at the start of the next ingest. */
  haltedRemaining: number | null;
  /** The in-flight ingest's progress block (issue #1485), or null -- the
   *  rail's transient "Loading <file> (i of n)" line with the batch clock.
   *  Client UI state only; set/cleared by useIngestFlow. */
  ingestProgress: IngestProgress | null;
  // Actions.
  // Mirrors UseTurnFlow (async -> Promise<void>, honest + awaitable); the
  // QuestionBar consumer accepts it via void-return covariance.
  handleAsk: (question: string, invocations?: string[]) => Promise<void>;
  handleCancel: () => Promise<void>;
  /** Issue #1715 (ADR-0035 D3 "Keep Mine"): resolve the pending conflict by
   *  force-writing the in-memory recipe over the external edit; a failed
   *  resolution write lands on the persist-error banner. */
  handleConflictKeepMine: () => Promise<void>;
  /** Issue #1715 (ADR-0035 D3 "Save As New"): resolve by writing to a new
   *  path and re-binding. Resolves true only when landed -- the caller then
   *  re-points the shell's open-set entry at the new path. */
  handleConflictSaveAsNew: (newPath: string) => Promise<boolean>;
  /** The synchronous live-turn probe (mirrors UseTurnFlow.hasLiveTurn,
   *  issue #1503). */
  hasLiveTurn: () => boolean;
  handleIngest: (path: string) => void;
  /** Multi-file ingest from the composer "+" file section (ADR-0083, issue
   *  #351; #748 auto-resume). Sequential with park-on-guidance: a
   *  NeedsGuidance parks the batch on the dialog and the Promise stays
   *  pending until the guided Loaded resumes + drains the queue, or a cancel
   *  / Error halts terminally; see useIngestFlow. Resolves true when every
   *  file loaded (#500): the SessionPane's pending-payload consumption gates
   *  the cold-start auto-ask on it. The bar's handleIngestFiles consumer
   *  accepts it via void-return covariance. */
  handleIngestMany: (paths: string[]) => Promise<boolean>;
  /** Load ONE external directory as a reference-form dataset (ADR-0156):
   *  the commit chain's leading leg (ADR-0157). Two-way LoadOutcome routing
   *  (no guidance branch on this face), resolving true only on Loaded; see
   *  useIngestFlow. */
  handleIngestDirectory: (path: string) => Promise<boolean>;
  handleGuidedSubmit: (sheetGuidance: SheetGuidance[]) => void;
  handleGuidedCancel: () => void;
  /** Preview-window pager feed for the GuidedLoadDialog (issue #750): rows
   *  [offset, offset + limit) of the parked workbook's sheet, served from
   *  the backend retention (zero re-parse per page). */
  fetchGuidanceWindow: (sheetName: string, offset: number, limit: number) => Promise<string[][]>;
  /** ADR-0155 (#1689): surface the panel without moving any tab -- the
   *  manual entries (the conversation-entry session entries / the start-tab
   *  row clicks compose their tab moves in the pane, then call this). */
  expandRightSidebar: () => void;
  /** The strip-empty fold (#1690 follow-up): the panel folds when the last
   *  content tab closes (the start tab's sole-tab close is withheld, so the
   *  start face never empties the strip); the header toggle is the way
   *  back, landing on the start tab. */
  collapseRightSidebar: () => void;
  /** The session header's right-sidebar fold toggle (ADR-0083, issue #298). */
  handleToggleRightSidebar: () => void;
  /** The tab-row cluster's fullwidth toggle (issue #1685). */
  handleToggleRightSidebarFullwidth: () => void;
  clearError: () => void;
  /** Issue #763: refetch every session query currently in error state (the
   *  banner's Retry). Healthy queries keep their cached data untouched -- a
   *  retry is a recovery action, not a global refresh. */
  handleRetryQueries: () => void;
  /** ADR-0123: the session-level mutation surfaces the working-set seam
   *  reports into (the same sinks useIngestFlow takes as deps). The error
   *  banner / busy union / persist poll stay pane-level so a working-set
   *  mutation stays visible from both tabs (issue #1060). */
  mutationSurfaces: UseWorkingSetSurfacesBase;
}

export function useSessionState(
  sessionId: string,
  /** This session's approval entries (the app-level useApprovalEvents slice,
   *  ADR-0083 / issue #297): merged into the live trace by useTurnFlow so a
   *  gated external call renders its in-flow card inside the turn. Undefined
   *  (not a fresh []) by default so the hook's stable-empty fallback keeps
   *  handleAsk's identity across renders. */
  approvals?: ReadonlyArray<ApprovalEntry>,
  /** Clears this session's approval entries once its turn settles (the
   *  resolved cards fold into the optimistic thread record). */
  onApprovalsSettled?: () => void,
  /** ADR-0089 Decision 4: called once after the session's FIRST terminal turn
   *  settles, so the shell can sync the auto-generated name into the sidebar
   *  + open-session header. Fires only when the thread had zero turns before
   *  this ask. Takes the sessionId so the shell can pass a useCallback-stable
   *  handler -- the composer registry's identity contract compares reported
   *  handlers by reference (see composerRegistry.ts). */
  onFirstTurnSettled?: (sessionId: string) => void,
  /** #1689: a settled Materialized turn's primary landed -- the pane opens
   *  its instance tab (open + jump). Called synchronously in the settle
   *  continuation (before React re-renders on the cache write), beside the
   *  first-content note, so the two sides of the landing stay one tick. */
  onProduced?: (referenceName: string) => void,
): UseSessionState {
  const queryClient = useQueryClient();
  const intl = useIntl();

  // --- Server state (TanStack Query, ADR-0051) -----------------------------
  // The working-set descriptors come from the useWorkingSet read slice
  // (ADR-0123: the sole wiring site for the workingSet / active queries --
  // the seam's tab and this pane read share the same cache entries); the
  // thread stays here with the turn domain.
  const {
    datasets,
    activeName,
    staleByReference,
    queryErrors: workingSetErrors,
    retryFailed: retryWorkingSetQueries,
    loaded: descriptorsLoaded,
  } = useWorkingSetData(sessionId);

  const threadQuery = useQuery({
    queryKey: sessionKeys.thread(sessionId),
    queryFn: () => conversation(sessionId),
  });
  const thread = threadQuery.data ?? EMPTY_THREAD;

  // Issue #763: the queries' error states, coalesced in the same fixed order
  // the fallbacks above drain them (working set -> active from the slice,
  // thread here). The coalescing renders a failed fetch exactly like a fresh
  // session (empty datasets / no active / empty thread), so this aggregate is
  // what makes the failure observable; the destructured error/refetch pair
  // feeds the retry below (refetch is a stable observer method, so the
  // callback's identity only moves when an error appears or clears).
  const { error: threadError, refetch: refetchThread } = threadQuery;
  // #1689 review: the truth-source gate for the pane's prune pass. The tab
  // liveness predicate reads the thread + descriptor snapshots, and a cache
  // reset (the region retry) or an in-flight initial load reads as the EMPTY
  // fallback -- pruning on that transient would wipe live tabs for a cache
  // state, not a real drop. The gate passes only while both snapshots hold
  // real data.
  const sourcesReady = threadQuery.data !== undefined && descriptorsLoaded;
  const queryErrors = useMemo(() => {
    if (threadError === null) return workingSetErrors;
    return [...workingSetErrors, threadError];
  }, [workingSetErrors, threadError]);
  const handleRetryQueries = useCallback(() => {
    retryWorkingSetQueries();
    if (threadError !== null) void refetchThread();
  }, [retryWorkingSetQueries, threadError, refetchThread]);

  // --- Client UI state -----------------------------------------------------
  // Right-sidebar fold (ADR-0083 fold, ADR-0155 tabs; #1689: tabs live in
  // cold-start collapsed; the session's FIRST content landing auto-expands a
  // closed panel once, then purely manual. Session-ephemeral plain state --
  // never persisted, reset on every pane mount (new / resume). The
  // first-content truth rides the hasContent memo below into the hook
  // (mount pin + forward-only tracking), so a resume onto an
  // already-materialized session starts spent (issue #771).
  const hasContent = useMemo(
    () => findLatestMaterializedPrimary(thread) !== null || datasets.length > 0,
    [thread, datasets],
  );
  const {
    rightSidebarCollapsed,
    rightSidebarFullwidth,
    toggleRightSidebar,
    expandRightSidebar,
    collapseRightSidebar,
    toggleRightSidebarFullwidth,
    noteContentLanded,
  } = useRightSidebarCollapse(hasContent);
  // Two loading domains (kept apart so the shell bar keys off the turn domain
  // only -- a dataset mutation's loading flag leaking into the shell bar made
  // the Ask/Stop button flip for the mutation's whole in-flight window):
  // turnLoading -- an ask/cancel is in flight (useTurnFlow); drives the bar's
  //   Stop button + disabled input (ADR-0021 single in-flight).
  // mutationLoading -- an ingest mutation is in flight (the working-set
  //   mutations report into the same sink through their seam, ADR-0123); it
  //   contributes to the buttons' disabled gate -- the derived `loading`
  //   union drives it (ADR-0040 execution window: either domain in flight
  //   disables).
  const [turnLoading, setTurnLoading] = useState(false);
  const [mutationLoading, setMutationLoading] = useState(false);
  const loading = turnLoading || mutationLoading;
  const [error, setError] = useState<AppError | null>(null);
  const [persistError, setPersistError] = useState<SaveError | null>(null);
  const [pendingConflict, setPendingConflict] = useState<PendingConflict | null>(null);
  const [sourceNoticesFor, setSourceNoticesFor] = useState<{
    sid: string;
    notices: SourceNotice[];
  }>({ sid: sessionId, notices: [] });
  // The visible notices are the drained ones only while they belong to the
  // current session -- a session switch hides the previous session's notices
  // without a synchronous reset setState in the drain effect.
  const sourceNotices =
    sourceNoticesFor.sid === sessionId ? sourceNoticesFor.notices : [];

  // ADR-0136: drain the resume-hit source notices once per pane mount (the
  // backend holds them until read; every replay-path resume drains an empty
  // list, a no-op). The result APPENDS onto the state it already shares the
  // sid with: StrictMode's dev double-invoke drains twice -- the first run
  // takes the notices, the remount gets an empty list -- and a plain replace
  // would let the empty second drain clobber the first result; appending is
  // order-independent. A drain for a different sid replaces, and the ref
  // guard drops a stale session's late resolve entirely.
  const drainSidRef = useRef(sessionId);
  useEffect(() => {
    drainSidRef.current = sessionId;
    takeSourceNotices(sessionId)
      .then((notices) => {
        if (drainSidRef.current === sessionId) {
          setSourceNoticesFor((prev) =>
            prev.sid === sessionId
              ? { sid: sessionId, notices: [...prev.notices, ...notices] }
              : { sid: sessionId, notices },
          );
        }
      })
      .catch(() => {
        // swallow -- notice polling must not surface its own failure
      });
  }, [sessionId]);

  // --- Helpers -------------------------------------------------------------
  // Issue #1715 (ADR-0035 D3): the non-consuming conflict snapshot. NEVER a
  // consuming take here -- while the conflict is pending the suspended write
  // never re-runs the external-change check, so a consumed signal leaves the
  // UI reading auto-saved until the NEXT settle's auto-write re-arms the
  // conflict (the clobber stays unreachable; the poll's idempotency does not).
  // The epoch quashes the decision/poll race: a peek dispatched BEFORE a
  // decision can resolve AFTER the decision cleared the face, and its
  // pre-decision Some would resurrect a face the backend already cleared.
  // Every decision bumps the epoch; a poll applies its result only while
  // its epoch is still current.
  const conflictEpochRef = useRef(0);
  const pollPendingConflict = useCallback(async () => {
    const epoch = conflictEpochRef.current;
    try {
      const conflict = await peekPendingConflict(sessionId);
      if (conflictEpochRef.current === epoch) {
        setPendingConflict(conflict);
      }
    } catch {
      // swallow -- conflict polling must not surface its own failure.
    }
  }, [sessionId]);

  const pollPersistError = useCallback(async () => {
    try {
      setPersistError(await takePersistError(sessionId));
    } catch {
      // swallow -- persist-status polling must not surface its own failure.
    }
    // Issue #1715: the conflict poll rides the persist-error poll -- every
    // settle point that could have recorded a write failure could equally
    // have suspended the write on a conflict. The peek is non-consuming, so
    // the extra leg is harmless on the clean path.
    await pollPendingConflict();
  }, [sessionId, pollPendingConflict]);

  // Issue #1715: one poll on mount -- a conflict that armed before this
  // mount (a pane remount after an error-boundary retry, the app window
  // rehydrating) must surface without waiting for the next settle point.
  // Peek is non-consuming, so the StrictMode double-invoke is harmless. The
  // .then shape (not the shared async poll helper) keeps the setState in a
  // subscription callback with a cancel flag -- the usePersistedSessions
  // mount-scan convention.
  useEffect(() => {
    let cancelled = false;
    const epoch = conflictEpochRef.current;
    peekPendingConflict(sessionId)
      .then((conflict) => {
        if (!cancelled && conflictEpochRef.current === epoch) {
          setPendingConflict(conflict);
        }
      })
      .catch(() => {
        // swallow -- mount polling must not surface its own failure.
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId]);

  /** Issue #1715 (ADR-0035 D3 "Keep Mine"): force-write the in-memory recipe
   *  over the externally-edited file and resume auto-writes. A failed
   *  resolution write lands on the persist-error banner (the same
   *  honest-signal posture) and the backend conflict stays pending, so the
   *  decision face stays up until a resolution actually lands. */
  const handleConflictKeepMine = useCallback(async () => {
    conflictEpochRef.current += 1;
    try {
      const failure = await conflictKeepMine(sessionId);
      if (failure) {
        setPersistError(failure);
        return;
      }
      setPendingConflict(null);
    } catch (e) {
      setError(toAppError(e, intl, "shell"));
    }
  }, [sessionId, intl, setError]);

  /** Issue #1715 (ADR-0035 D3 "Save As New"): write the in-memory recipe to
   *  the user-picked path and re-bind the session to it. Resolves true only
   *  when the re-bind landed -- the caller then re-points the shell's
   *  open-set entry at the new path. A failed write lands on the
   *  persist-error banner; the backend conflict stays pending. */
  const handleConflictSaveAsNew = useCallback(
    async (newPath: string): Promise<boolean> => {
      conflictEpochRef.current += 1;
      try {
        const failure = await conflictSaveAsNew(sessionId, newPath);
        if (failure) {
          setPersistError(failure);
          return false;
        }
        setPendingConflict(null);
        return true;
      } catch (e) {
        setError(toAppError(e, intl, "shell"));
        return false;
      }
    },
    [sessionId, intl, setError],
  );

  /** Invalidate the session descriptors through the working-set seam's
   *  cascade (ADR-0123: the fan-out's sole owner). A failure here surfaces
   *  as a distinct "saved but refresh failed" error tagged with the
   *  operation kind, never a silent no-op. */
  const refreshServerState = useCallback(
    async (kind: SessionFlowKind): Promise<void> => {
      try {
        await invalidateSessionData(queryClient, sessionId);
      } catch (refreshErr) {
        setError(toAppError(refreshErr, intl, kind, { refreshFailed: true }));
      }
      // ADR-0155: the "load" kind is the ingest domain's Loaded cascade -- the
      // only refresh that lands dataset content -- so it is the ingest leg of
      // the first-content auto-expand seam (the promotion leg rides
      // markProducedWithExpand below). The hook's first-content guard makes
      // later loads no-ops.
      // Ingest stays silent on tabs (#1689) -- the landing tab is whatever
      // the session already shows (start on a fresh landing); this only
      // expands the fold.
      if (kind === "load") noteContentLanded();
    },
    [queryClient, sessionId, intl, setError, noteContentLanded],
  );

  // --- Actions -------------------------------------------------------------

  // Turn orchestration (handleAsk + handleCancel + hasLiveTurn) lives in useTurnFlow
  // (issue #230) -- the turn domain's "thread stays un-invalidated" rule is
  // distinct from the generic refreshServerState used by the ingest mutations.
  // Driven through injected deps; this hook never reaches for
  // the raw queryClient / viewed setters for turn work.
  // A settled Materialized turn opens its instance tab (the pane's onProduced:
  // open + jump, #1689) AND rides the right sidebar's first-content auto-expand
  // (ADR-0155's single rule, replacing the ADR-0083 one-shot): the session's
  // first content opens the closed panel; later promotions never steal the
  // FOLD (the tab jump itself is unconditional). Composed here (not inside
  // either hook) so each hook keeps owning exactly one state domain.
  // INVARIANT: onProduced must run unconditionally before noteContentLanded
  // -- noteContentLanded spends the first-content guard whether or not the
  // panel actually moved (its own closed-panel check), so any future guard
  // inside onProduced would desync the two ("content seen but the panel
  // points nowhere"). The pane's onProduced is unconditional by contract;
  // keep it so. The guard itself reads the PRE-landing truth: the settle
  // continuation runs before React re-renders on the cache write, so the
  // hook's tracked ref still holds the pre-landing value here.
  const markProducedWithExpand = useCallback(
    (referenceName: string) => {
      onProduced?.(referenceName);
      noteContentLanded();
    },
    [onProduced, noteContentLanded],
  );
  const {
    liveTurn,
    handleAsk,
    handleCancel,
    hasLiveTurn,
  } = useTurnFlow(sessionId, {
    queryClient,
    intl,
    setTurnLoading,
    setError,
    pollPersistError,
    viewed: { markProduced: markProducedWithExpand },
    approvals,
    onApprovalsSettled,
  });

  // ADR-0089 Decision 4: wrap handleAsk so the first terminal turn triggers a
  // sidebar + header name sync. Reading the query cache directly (not the
  // reactive `thread`) keeps handleAsk's identity stable across renders -- the
  // original useTurnFlow handleAsk deliberately excludes thread from its deps.
  // The optimistic Turn append happens INSIDE handleAsk on the success path
  // only (the IPC-failure catch early-returns without appending), so checking
  // the cache AFTER the await distinguishes success from failure. After the
  // first turn, the name is never auto-changed again (the shared
  // timeline_has_turn predicate enforces this -- turn start plus
  // record_turn's fallback); subsequent turns never fire onFirstTurnSettled.
  const handleAskWithAutoName = useCallback(
    async (question: string, invocations?: string[]) => {
      const key = sessionKeys.thread(sessionId);
      const hadTurns = (queryClient.getQueryData<ThreadEntry[]>(key) ?? []).some(
        (e) => e.entry === "Turn",
      );
      await handleAsk(question, invocations);
      // Fire only when this was the first turn AND it actually landed (the
      // optimistic append happened inside handleAsk on success). On IPC failure
      // handleAsk catches + returns without appending, so the cache is
      // unchanged and the guard correctly suppresses the callback.
      if (!hadTurns) {
        const after = queryClient.getQueryData<ThreadEntry[]>(key) ?? [];
        if (after.some((e) => e.entry === "Turn")) {
          onFirstTurnSettled?.(sessionId);
        }
      }
    },
    [handleAsk, queryClient, sessionId, onFirstTurnSettled],
  );

  // Ingest orchestration (handleIngest + handleIngestMany + handleGuidedSubmit
  // + handleGuidedCancel + guidance dialog state) lives in useIngestFlow
  // (issue #231) -- the ingest domain goes through the GENERIC refreshServerState
  // (the working-set seam's cascade) on a Loaded outcome (no optimistic thread
  // append, so thread refresh is harmless), the inverse of useTurnFlow above
  // which must leave thread un-invalidated. Driven through injected deps; this
  // hook never reaches for the raw guidance setter or the viewed setter for
  // ingest work. Pending-ingest consumption (#500) lives one level up in
  // SessionPane, which sequences the files BEFORE the pending question.
  const {
    guidance,
    guidanceError,
    haltedRemaining,
    ingestProgress,
    handleIngest,
    handleIngestDirectory,
    handleIngestMany,
    handleGuidedSubmit,
    handleGuidedCancel,
    fetchGuidanceWindow,
  } = useIngestFlow(
    sessionId,
    {
      intl,
      setMutationLoading,
      setError,
      refreshServerState,
      pollPersistError,
    },
  );

  const clearError = useCallback(() => setError(null), []);

  // ADR-0123: the bundle the working-set seam's pane host consumes as its
  // reporting sinks. A plain object: nothing compares the bundle's
  // identity (the seam destructures the methods and the pane is not
  // memoized), and the methods inside are dispatch- or useCallback-stable.
  const mutationSurfaces = { setError, setMutationLoading, pollPersistError };

  return {
    datasets,
    activeName,
    thread,
    staleByReference,
    queryErrors,
    sourcesReady,
    rightSidebarCollapsed,
    rightSidebarFullwidth,
    loading,
    turnLoading,
    liveTurn,
    error,
    persistError,
    pendingConflict,
    sourceNotices,
    guidance,
    guidanceError,
    haltedRemaining,
    ingestProgress,
    handleAsk: handleAskWithAutoName,
    handleCancel,
    hasLiveTurn,
    handleConflictKeepMine,
    handleConflictSaveAsNew,
    handleIngest,
    handleIngestDirectory,
    handleIngestMany,
    handleGuidedSubmit,
    handleGuidedCancel,
    fetchGuidanceWindow,
    expandRightSidebar,
    collapseRightSidebar,
    handleToggleRightSidebar: toggleRightSidebar,
    handleToggleRightSidebarFullwidth: toggleRightSidebarFullwidth,
    clearError,
    handleRetryQueries,
    mutationSurfaces,
  };
}
