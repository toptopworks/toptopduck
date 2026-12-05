import { useCallback, useRef, useState } from "react";
import type { IntlShape } from "react-intl";
import {
  discardGuidedRetention,
  guidanceWindow,
  ingestDirectory,
  ingestFile,
  ingestFileGuided,
} from "../api";
import { toAppError } from "../lib/error-presentation";
import { loadErrorDisplay } from "../lib/loadErrorDisplay";
import { log } from "../lib/log";
import type { BatchProgress } from "./useWorkspaceDatasets";
import type { AppError, SessionFlowKind } from "../types/error";
import type { GuidanceRequest, LoadOutcome, SheetGuidance } from "../types/dataset";

// The ingest-orchestration domain (issue #231), extracted from useSessionState
// (slice 3 of the three-slice deepening). This hook owns the guidance dialog
// state (NeedsGuidance route) and the three handlers that route a LoadOutcome:
// handleIngest (Loaded / NeedsGuidance / Error), handleGuidedSubmit
// (Loaded / Error / NeedsGuidance-recur), and handleGuidedCancel. The parent
// drives it through injected deps and never reaches for the raw viewed setter
// / refreshServerState from here.
//
// Issue #748 deepened the batch + guidance pairing:
// - Guided-submit failures (Error / NeedsGuidance-recur / IPC reject) land in
//   the dialog-dedicated guidanceError state, rendered inline above the dialog
//   footer -- NOT the shared setError banner, which the modal scrim hides.
// - A multi-file batch PARKS on NeedsGuidance instead of halting: the
//   handleIngestMany Promise stays pending (#500 gate: no auto-ask fires
//   underneath the dialog), and a guided Loaded auto-resumes the queued
//   remainder through the same LoadOutcome routing. Only a user cancel, an
//   Error route, or an IPC reject halts terminally; all three surface the
//   remaining-file count (haltedRemaining) when files were left unprocessed.
//
// Pending-ingest consumption (#500): the drop-on-cold-start / cold-start file
// list consumption moved UP to SessionPane, which coordinates the two pending
// payloads (files ingest BEFORE the pending question fires); this hook stays a
// pure orchestrator the pane awaits through handleIngestMany's boolean return.
//
// Boundary is INGEST ORCHESTRATION, which -- unlike the turn domain (useTurnFlow,
// issue #230) -- goes through the parent's GENERIC refreshServerState on a Loaded
// outcome. The difference is honest: ingest never optimistic-appends the thread,
// so invalidating thread cannot wipe an in-flight append (ADR-0051's turn-unique
// risk does not apply here). refreshServerState therefore IS in the deps, where
// useTurnFlow deliberately omits it. A Loaded outcome additionally calls
//
// handleIngest / handleIngestMany are the only paths that can route a
// NeedsGuidance (xlsx) result into the guidance dialog this hook owns --
// which is why the SessionPane's pending-payload consumption (#500) awaits
// handleIngestMany instead of calling ingestFile directly.

export interface UseIngestFlowDeps {
  intl: IntlShape;
  setMutationLoading: (loading: boolean) => void;
  setError: (error: AppError | null) => void;
  /** The generic post-mutation refresh (workingSet + active + thread). ingest
   *  has no optimistic append, so refreshing thread is harmless -- the inverse
   *  of useTurnFlow, which must skip it (ADR-0051). */
  refreshServerState: (kind: SessionFlowKind) => Promise<void>;
  pollPersistError: () => Promise<void>;
}

/** The transient in-flight ingest block's content model (issue #1485): the
 *  file currently materializing, its 1-based position in the batch, the batch
 *  size, and the batch's start stamp (ONE clock for the whole batch -- a
 *  per-file clock would visibly reset on every file). Rendered by the rail's
 *  live region; cleared on every batch exit (drain / park / halt) -- the
 *  next ingest's entry block is minted by the segment loop's head. Client
 *  UI state only -- never enters any cache.
 *
 *  A projection of the shared-face seam's unified batch progress union
 *  (#1519): this face's member is recognized by its `currentPath` field,
 *  and the segment loop below constructs it unchanged. */
export type IngestProgress = Extract<BatchProgress, { currentPath: string }>;

export interface UseIngestFlow {
  /** The open guidance dialog state (NeedsGuidance route), or null. Renders the
   *  GuidedLoadDialog in the session pane; the { request, path } pair carries
   *  the workbook sheets to preview + the original path to feed back into
   *  ingestFileGuided. */
  guidance: { request: GuidanceRequest; path: string } | null;
  /** Guided-submit failure dedicated to the dialog (issue #748): the Error /
   *  NeedsGuidance-recur / IPC-reject branches of handleGuidedSubmit write
   *  here INSTEAD of the shared setError, because the workspace banner sits
   *  behind the modal scrim and would be invisible. Rendered inline above the
   *  dialog footer. Cleared on re-submit, on cancel, and when a freshly
   *  routed guidance opens. */
  guidanceError: AppError | null;
  /** Files left unprocessed by a terminally halted batch (issue #748), or
   *  null. Set by the cancel-halt, Error-halt, and reject-halt paths when
   *  files remain past the halt; rendered as a workspace notice (with the
   *  error banner on the Error-halt screen). Cleared at the start of the
   *  next ingest. */
  haltedRemaining: number | null;
  /** The in-flight ingest's progress block (issue #1485), or null. Set at the
   *  batch entry and updated per file INSIDE runBatchSegment's loop; cleared
   *  on every exit (drained / parked / halted / single-file finally). The
   *  rail renders it above the live turn exchange; `setMutationLoading`
   *  semantics are untouched -- this state is pure presentation. */
  ingestProgress: IngestProgress | null;
  // Declared Promise<void> (not void) so the contract reflects the async
  // implementation: the cold-start drop effect fire-and-forgets it via `void`,
  // and the composer's file-section consumer (handleIngestFiles) accepts it
  // through TypeScript's void-return covariance once useSessionState
  // re-exports it.
  handleIngest: (path: string) => Promise<void>;
  /** Load ONE external directory as a reference-form dataset (ADR-0156):
   *  the composer commit chain's leading leg routes here (ADR-0157: the
   *  menu stages; the ingest runs at the commit boundary). Synchronous
   *  LoadOutcome routing (Loaded refreshes, Error surfaces the banner) --
   *  the directory face has no NeedsGuidance branch, so no batch parking
   *  and no guidance state exist on this path. Resolves true only on a
   *  Loaded outcome: a false verdict stops the commit chain before the
   *  file batch (the banner owns the failure face). */
  handleIngestDirectory: (path: string) => Promise<boolean>;
  /** Multi-file ingest (ADR-0083, issue #351; #748 auto-resume): the composer
   *  "+" file section picks N files and hands them here. Files ingest
   *  SEQUENTIALLY through the same LoadOutcome routing as handleIngest; on a
   *  NeedsGuidance the batch PARKS (the guidance dialog opens) and the Promise
   *  stays PENDING -- a guided Loaded then resumes the queued remainder, while
   *  only a user cancel, an Error route, or an IPC reject halts terminally
   *  (all settle the Promise false and surface the remaining count).
   *  Resolves true when EVERY file loaded (#500): the SessionPane's
   *  pending-payload consumption gates the cold-start auto-ask on it -- while
   *  the dialog parks the batch the pending question must not fire underneath
   *  it. An IPC reject resolves false too (the error banner owns the same
   *  gate). An empty list resolves true (nothing to halt on). */
  handleIngestMany: (paths: string[]) => Promise<boolean>;
  handleGuidedSubmit: (sheetGuidance: SheetGuidance[]) => Promise<void>;
  handleGuidedCancel: () => void;
  /** Fetch one preview window for the PARKED workbook's sheet (issue #750):
   *  rows [offset, offset + limit) rendered as strings, served from the
   *  backend retention -- zero re-parse per page. Bound to the parked
   *  guidance path; rejects when no dialog is parked (defensive -- the
   *  dialog only calls it while open). */
  fetchGuidanceWindow: (sheetName: string, offset: number, limit: number) => Promise<string[][]>;
}

// Which route a single file's LoadOutcome took (issue #351): the batch
// continues only on Loaded; NeedsGuidance parks it on the guidance dialog and
// Error halts it terminally (see runBatchSegment, issue #748).
type IngestRoute = LoadOutcome["kind"];

// A multi-file batch parked on the guidance dialog (issue #748): `remaining`
// is the queue still to attempt once the guided file loads, and `resolve`
// keeps handleIngestMany's caller pending until the queue drains or the batch
// halts terminally (#500 gate). Held in a ref, not state: nothing renders off
// the queue itself -- the render-relevant projections are `guidance` (the
// dialog) and `haltedRemaining` (the halt count).
interface ParkedBatch {
  remaining: string[];
  resolve: (allLoaded: boolean) => void;
  // The ORIGINAL batch's size and how many files already settled by the
  // resume (issue #1485): the count includes the parked file -- it settles
  // through the guidance dialog before the resume segment runs -- so the
  // resume segment must keep counting globally -- "file 3 of 4" -- instead
  // of restarting at "1 of 2" over the remainder.
  total: number;
  consumed: number;
}

export function useIngestFlow(
  sessionId: string,
  deps: UseIngestFlowDeps,
): UseIngestFlow {
  const { intl, setMutationLoading, setError, refreshServerState, pollPersistError } = deps;
  // setMutationLoading / setError are listed in the dep arrays below -- both are
  // useState-dispatch-stable, but listing them satisfies exhaustive-deps now
  // that they arrive via injection (mirrors useTurnFlow, issue #230) and does
  // not change handler identity.
  const [guidance, setGuidance] = useState<{ request: GuidanceRequest; path: string } | null>(null);
  const [guidanceError, setGuidanceError] = useState<AppError | null>(null);
  const [haltedRemaining, setHaltedRemaining] = useState<number | null>(null);
  const [ingestProgress, setIngestProgress] = useState<IngestProgress | null>(null);
  const parkedBatchRef = useRef<ParkedBatch | null>(null);
  // The batch clock's origin (issue #1485): ONE stamp per wait window, minted
  // at the entry point and by the post-guidance resume (the guidance
  // interaction sits between the two segments -- the parked figure is stale,
  // not continued), read by runBatchSegment's per-file updates. Cleared with
  // the block on every batch exit; the i/n count stays global across the
  // resume via the parked batch's total/consumed.
  const batchStartedAtRef = useRef<number | null>(null);

  // Route ONE file's LoadOutcome into its side effects (issue #351 split):
  // - Loaded -> no side effect here (the caller refreshes; ingest is silent on tabs, #1689).
  // - NeedsGuidance -> open the guidance dialog (this hook's state).
  // - Error -> loadErrorDisplay, tagged "load".
  // Returns the route kind so the caller decides refresh + (batch) continuation.
  const routeIngestOutcome = useCallback(
    (result: LoadOutcome, path: string): IngestRoute => {
      if (result.kind === "Loaded") {
        return "Loaded";
      } else if (result.kind === "NeedsGuidance") {
        // A fresh dialog opens clean (#748): a stale inline error from an
        // earlier guided submit must not ride into the next file's guidance.
        // Load-bearing on the supersede path -- a webview drop starting a new
        // batch while a parked dialog still shows an inline error -- since
        // every re-park is preceded by a guided submit that already cleared
        // it on its first line.
        setGuidanceError(null);
        setGuidance({ request: result.data, path });
        return "NeedsGuidance";
      } else if (result.kind === "Error") {
        setError({ ...loadErrorDisplay(result.data, intl), kind: "load" });
        return "Error";
      } else {
        // Exhaustiveness guard: LoadOutcome crosses IPC unchecked, so a
        // future backend variant must throw at the boundary rather than
        // silently fall through (mirrors loadErrorDisplay / toAppError).
        const unhandled: never = result;
        throw new Error(`unhandled LoadOutcome kind: ${JSON.stringify(unhandled)}`);
      }
    },
    [intl, setError],
  );

  // Terminal-halt surface (#748), shared by the Error/reject halt and the
  // guarded post-refresh escape in runBatchSegment, the cancel halt in
  // handleGuidedCancel, and the supersede in handleIngestMany so every path
  // stays in lockstep: the skipped count surfaces (the workspace notice,
  // screen-mate of the banner on an Error halt), the diagnostic carries the
  // halt reason, and the #500 gate settles false. ADR-0029: operation
  // semantics only, no source DATA -- the paths themselves are intentionally
  // not logged.
  const haltBatch = useCallback(
    (
      remaining: string[],
      reason: "error" | "reject" | "cancelled" | "superseded",
      resolve: (allLoaded: boolean) => void,
    ) => {
      if (remaining.length > 0) {
        setHaltedRemaining(remaining.length);
        log.warn("useIngestFlow", "batch halted; remaining files skipped", {
          reason,
          remaining: remaining.length,
        });
      }
      resolve(false);
    },
    [],
  );

  // Run ONE segment of a multi-file batch (issue #748 auto-resume split):
  // sequential ingestFile calls until the queue DRAINS, PARKS on
  // NeedsGuidance, or HALTS terminally (Error route / IPC reject). A segment
  // refreshes ONCE at its end when at least one file loaded
  // IN that segment -- the pre-park run and each post-guidance continuation
  // are separate segments. Settlement order matters: resolve runs AFTER the
  // refresh so the #500 gate's pending question can never race the
  // working-set invalidation, and the refresh itself is guarded so an
  // exception settles the gate instead of rejecting the segment unhandled.
  // A PARK writes its handle at the loop decision point -- before the
  // refresh, while nothing else can race it -- and leaves the Promise
  // pending for the post-Loaded resume.
  const runBatchSegment = useCallback(
    async (
      paths: string[],
      resolve: (allLoaded: boolean) => void,
      // The position of THIS segment inside the original batch (issue #1485):
      // a fresh batch is the whole queue {total: paths.length, consumed: 0};
      // the post-guidance resume passes the parked batch's figures so the
      // block keeps counting globally. The clock itself is the entry stamp
      // the segment launcher mints.
      origin: { total: number; consumed: number } = { total: paths.length, consumed: 0 },
    ): Promise<void> => {
      let loadedAny = false;
      // Paths not yet attempted. The loop head is consumed on EVERY route
      // (loaded, parked-on, or errored), so after a halt `unattempted` holds
      // exactly the files that never ran -> the halt count.
      let unattempted = paths;
      let outcome: "drained" | "parked" | "halted" = "drained";
      let haltReason: "error" | "reject" = "error";
      try {
        while (unattempted.length > 0) {
          const [path, ...rest] = unattempted;
          // The per-file block update (issue #1485): global position (the
          // consumed prefix + this segment's own progress) and the segment
          // entry stamp the launcher minted -- the per-file clock that would
          // visibly restart on every file is the explicitly rejected shape.
          setIngestProgress({
            currentPath: path,
            index: origin.consumed + (paths.length - unattempted.length) + 1,
            total: origin.total,
            startedAt: batchStartedAtRef.current ?? Date.now(),
          });
          setMutationLoading(true);
          let route: IngestRoute;
          try {
            route = routeIngestOutcome(await ingestFile(sessionId, path), path);
          } finally {
            setMutationLoading(false);
          }
          unattempted = rest;
          if (route === "Loaded") {
            loadedAny = true;
            continue;
          }
          if (route === "NeedsGuidance") {
            // Write the park handle AT the decision point, before the
            // post-segment refresh: the refresh is a real IPC round trip
            // during which the dialog is already interactive (loading false),
            // so a cancel or ESC in that window must find the handle here --
            // writing it only after the refresh orphaned the batch (gate hung
            // forever, remainder silently dropped).
            // Origin-based, not segment-local (issue #1485): a resumed
            // segment that parks AGAIN must keep the original batch's
            // figures -- segment-local totals here would reset "file 4 of 4"
            // to "file 2 of 2" on the second resume.
            parkedBatchRef.current = {
              remaining: rest,
              resolve,
              total: origin.total,
              consumed: origin.consumed + (paths.length - rest.length),
            };
            outcome = "parked";
          } else {
            outcome = "halted";
          }
          break;
        }
      } catch (e) {
        // IPC reject mid-batch: the failing file is consumed like an Error
        // route (it failed; the rest never ran), and the banner owns the
        // shared error surface.
        setError(toAppError(e, intl, "load"));
        unattempted = unattempted.slice(1);
        haltReason = "reject";
        outcome = "halted";
      }
      // The block is transient (issue #1485): every segment exit (drained /
      // parked / halted / thrown) clears it and the batch clock with it. A
      // park hands the wait to the guidance dialog; a resume mints a new
      // block from the loop below.
      setIngestProgress(null);
      batchStartedAtRef.current = null;
      if (loadedAny) {
        try {
          await refreshServerState("load");
        } catch (e) {
          // Post-loop escape guard: everything past the ingest loop was
          // otherwise unguarded -- an exception here would reject the segment
          // unhandled and never settle the #500 gate. Mirror the Loaded
          // branch's settle-on-catch: the banner owns the error, the halt
          // path owns the count, and a park handle written in-loop must not
          // outlive the terminated batch.
          parkedBatchRef.current = null;
          setError(toAppError(e, intl, "load"));
          haltBatch(unattempted, haltReason, resolve);
          void pollPersistError();
          return;
        }
      }
      if (outcome === "halted") {
        haltBatch(unattempted, haltReason, resolve);
      } else if (outcome === "drained") {
        resolve(true);
      }
      void pollPersistError();
    },
    [sessionId, routeIngestOutcome, haltBatch, refreshServerState, pollPersistError, intl, setMutationLoading, setError],
  );

  // Load one source (PRD ingest entrypoint). Routes the LoadOutcome:
  // - Loaded -> generic refresh (ingest is silent on tabs, #1689).
  // - NeedsGuidance -> open the guidance dialog (this hook's state).
  // - Error -> loadErrorDisplay, tagged "load".
  const handleIngest = useCallback(
    async (path: string) => {
      // A fresh ingest supersedes the previous batch's halt notice (#748).
      setHaltedRemaining(null);
      setMutationLoading(true);
      setError(null);
      // The single-file block (issue #1485): same content model, 1 of 1.
      batchStartedAtRef.current = Date.now();
      setIngestProgress({ currentPath: path, index: 1, total: 1, startedAt: batchStartedAtRef.current });
      try {
        const route = routeIngestOutcome(await ingestFile(sessionId, path), path);
        if (route === "Loaded") {
          await refreshServerState("load");
          // A freshly-added source has no result yet -> hero / active default.
        }
      } catch (e) {
        setError(toAppError(e, intl, "load"));
      } finally {
        setMutationLoading(false);
        setIngestProgress(null);
        batchStartedAtRef.current = null;
        void pollPersistError();
      }
    },
    [sessionId, routeIngestOutcome, refreshServerState, pollPersistError, intl, setMutationLoading, setError],
  );

  // Load one external directory as a reference-form dataset (ADR-0156).
  // The single-item twin of handleIngest's non-guidance half: same progress
  // block shape (1 of 1, the directory path as the current path), same
  // Loaded refresh / Error banner routing. NeedsGuidance cannot occur on
  // this face, so the outcome routing is a two-way split. The boolean
  // verdict (ADR-0157): true only on Loaded -- a false verdict (Error route
  // or IPC reject) stops the commit chain before the file batch; the banner
  // owns the failure face.
  const handleIngestDirectory = useCallback(
    async (path: string): Promise<boolean> => {
      setHaltedRemaining(null);
      setMutationLoading(true);
      setError(null);
      batchStartedAtRef.current = Date.now();
      setIngestProgress({ currentPath: path, index: 1, total: 1, startedAt: batchStartedAtRef.current });
      try {
        const route = routeIngestOutcome(await ingestDirectory(sessionId, path), path);
        if (route === "Loaded") {
          await refreshServerState("load");
          return true;
        }
        return false;
      } catch (e) {
        setError(toAppError(e, intl, "load"));
        return false;
      } finally {
        setMutationLoading(false);
        setIngestProgress(null);
        batchStartedAtRef.current = null;
        void pollPersistError();
      }
    },
    [sessionId, routeIngestOutcome, refreshServerState, pollPersistError, intl, setMutationLoading, setError],
  );

  // Load a multi-select batch (ADR-0083, issue #351; #748 auto-resume) -- see
  // the interface doc for the park / resume / halt semantics. The Promise is
  // minted here and settled by runBatchSegment: either synchronously within
  // this call (drained / Error halt) or later, after the guidance dialog
  // resolves the parked queue (handleGuidedSubmit / handleGuidedCancel).
  const handleIngestMany = useCallback(
    (paths: string[]): Promise<boolean> => {
      if (paths.length === 0) return Promise.resolve(true);
      // Supersede a parked batch: reachable by a webview file drop onto the
      // window while the guidance dialog is open (the drag-drop event is
      // OS-level -- a modal scrim blocks pointer events, not drops), and
      // defensive for any other re-entry. The stale gate settles through the
      // shared halt path so the drop is observable in logs; the halt's
      // count surface is immediately retired by the start-of-batch clear
      // below, keeping the new batch the sole owner.
      if (parkedBatchRef.current !== null) {
        const stale = parkedBatchRef.current;
        parkedBatchRef.current = null;
        haltBatch(stale.remaining, "superseded", stale.resolve);
      }
      setHaltedRemaining(null);
      setError(null);
      // Mint the batch clock (issue #1485); the segment loop's head owns
      // the first file's block and every later update.
      batchStartedAtRef.current = Date.now();
      return new Promise<boolean>((resolve) => {
        void runBatchSegment(paths, resolve);
      });
    },
    [runBatchSegment, haltBatch, setError],
  );

  // Submit explicit header/skip picks from the guidance dialog. Loaded clears
  // the dialog + refreshes, then resumes the parked batch queue (#748); Error
  // and NeedsGuidance-recur keep the dialog open for retry with an INLINE
  // error (guidanceError -- the workspace banner would sit behind the modal
  // scrim). Re-submit clears any pending inline error first: a retry starts
  // clean.
  const handleGuidedSubmit = useCallback(
    async (sheetGuidance: SheetGuidance[]) => {
      if (!guidance) return;
      const { path } = guidance;
      setMutationLoading(true);
      setError(null);
      setGuidanceError(null);
      let result: LoadOutcome;
      try {
        result = await ingestFileGuided(sessionId, path, sheetGuidance);
      } catch (e) {
        setGuidanceError(toAppError(e, intl, "load"));
        setMutationLoading(false);
        void pollPersistError();
        return;
      }
      try {
        if (result.kind === "Loaded") {
          setGuidance(null);
          const parked = parkedBatchRef.current;
          parkedBatchRef.current = null;
          try {
            await refreshServerState("load");
            // Auto-resume (#748): the guided file loaded, so the queued
            // remainder continues through the same LoadOutcome routing --
            // re-parking on the next NeedsGuidance, halting on Error.
            if (parked !== null) {
              // The resume is a NEW wait window (issue #1485): the guidance
              // interaction sat between the two segments, so the clock
              // re-mints here (the parked figure is stale, not continued) --
              // but the i/n count stays GLOBAL off the parked batch's
              // original size and consumed prefix.
              batchStartedAtRef.current = Date.now();
              await runBatchSegment(parked.remaining, parked.resolve, {
                total: parked.total,
                consumed: parked.consumed,
              });
            }
          } catch (e) {
            // Past the Loaded the dialog is closed -- a failure here belongs
            // on the visible workspace banner again, and the parked batch's
            // #500 gate must settle (double-resolving a Promise is a no-op,
            // so this is safe even if runBatchSegment already settled it).
            if (parked !== null) parked.resolve(false);
            setError(toAppError(e, intl, "load"));
          }
        } else if (result.kind === "Error") {
          setGuidanceError({ ...loadErrorDisplay(result.data, intl), kind: "load" });
        } else if (result.kind === "NeedsGuidance") {
          // NeedsGuidance should not recur after an explicit header pick.
          setGuidanceError({
            message: intl.formatMessage({
              id: "error.flow.guidedStillNeedsGuidance",
              defaultMessage:
                "The worksheet's header rows still can't be detected reliably; adjust the header selection and retry",
            }),
            kind: "load",
            detail: null,
          });
        } else {
          // Exhaustiveness guard (see handleIngest above).
          const unhandled: never = result;
          throw new Error(`unhandled LoadOutcome kind: ${JSON.stringify(unhandled)}`);
        }
      } catch (e) {
        // Only the exhaustiveness guard throws here; the dialog is still open,
        // so the failure surfaces inline like any guided-submit error instead
        // of escaping into an unhandled rejection.
        setGuidanceError(toAppError(e, intl, "load"));
      } finally {
        setMutationLoading(false);
        void pollPersistError();
      }
    },
    [guidance, sessionId, runBatchSegment, refreshServerState, pollPersistError, intl, setMutationLoading, setError],
  );

  // Cancel the guidance dialog. With a parked batch this is the cancel-halt
  // (#748): the queued remainder is dropped, its count surfaced, and the #500
  // gate settled false. Also frees the backend's retained parse (issue #750)
  // best-effort: a reject leaks nothing (the retention is session-ephemeral),
  // so it is logged, never surfaced.
  const handleGuidedCancel = useCallback(() => {
    setGuidance(null);
    setGuidanceError(null);
    const parked = parkedBatchRef.current;
    if (parked !== null) {
      parkedBatchRef.current = null;
      haltBatch(parked.remaining, "cancelled", parked.resolve);
    }
    discardGuidedRetention(sessionId).catch((e) => {
      log.warn("useIngestFlow", "guided-retention discard failed (session-ephemeral; leaking nothing)", {
        error: String(e),
      });
    });
  }, [sessionId, haltBatch]);

  // Page the parked workbook's preview (issue #750): bound to the parked
  // guidance path; the dialog calls it per sheet pager. No parked guidance is
  // a programming error (the dialog only exists while guidance is set), so it
  // rejects instead of faking an empty window.
  const fetchGuidanceWindow = useCallback(
    (sheetName: string, offset: number, limit: number): Promise<string[][]> => {
      if (guidance === null) {
        return Promise.reject(new Error("fetchGuidanceWindow without parked guidance"));
      }
      return guidanceWindow(sessionId, guidance.path, sheetName, offset, limit);
    },
    [sessionId, guidance],
  );

  return {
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
  };
}
