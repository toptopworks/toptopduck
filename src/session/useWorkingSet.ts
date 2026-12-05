import { useCallback, useMemo } from "react";
import { useIntl } from "react-intl";
import {
  useQuery,
  useQueryClient,
  type QueryClient,
  type QueryKey,
} from "@tanstack/react-query";
import {
  activeDataset,
  discardResult,
  listWorkingSet,
  previewDeleteImpact,
  previewDiscardImpact,
  readRows,
  resultLineage,
  removeSource,
  renameDataset,
  replaceSource,
  setDatasetPrivacy,
} from "../api";
import { toAppError } from "../lib/error-presentation";
import { loadErrorDisplay } from "../lib/loadErrorDisplay";
import { log } from "../lib/log";
import { sessionKeys } from "./queryKeys";
import { resolveWorkingSetDetail } from "./workspace";
import type { BatchProgress } from "./useWorkspaceDatasets";
import type { VerdictThunk } from "./useComposerQueue";
import type { AppError, SessionFlowKind } from "../types/error";
import type {
  DatasetPrivacy,
  DeleteImpactEntry,
  DiscardImpactPreview,
  LineageView,
  RowPage,
  StaleAnchor,
  WorkingSetRow,
} from "../types/dataset";

// The working-set seam (ADR-0123): the single owner of the working-set
// domain -- its descriptor queries (workingSet / active / previewRows /
// deleteImpact / discardImpact / lineage), its five mutations (rename /
// replace / delete / discard / privacy), the detail-pick resolution, and
// the post-mutation invalidation cascade. Consumers: the session pane renders this
// hook directly (the active dataset tab's detail face -- the master-detail
// tab retired, #1689; the pane passes it session addressing, the
// cross-domain busy gate, the empty card's ingest entry, and the mutation
// reporting surfaces -- nothing else); useSessionState renders the read slice below
// for the pane's own surfaces (rail badges, error aggregation, hero
// empties); useIngestFlow reaches the cascade through
// useSessionState's refreshServerState wrapper around the exported
// full-cascade entry (ingest stays an orchestration consumer, never an
// owner -- ADR-0123 Decision 3); useTurnFlow reaches the turn-end entry
// (invalidateSessionData) directly.
//
// Invalidation cascade (the authoritative narrative; previously dispersed
// across queryKeys doc comments and the callers' refresh helpers): every
// mutation fans out to the three session descriptors -- workingSet, active,
// thread. thread shares the fan-out even though this seam never observes it:
// source lifecycle events append to the thread, so a mutation without the
// thread refresh would leave the rail stale. The turn-end refresh joined the
// full cascade with ADR-0124 (issue #1088): the recorded row carries the
// settle-computed artifact manifest the optimistic append cannot know, and
// record_turn commits before `ask` resolves, so the refetch converges the
// append onto the authoritative row -- the #1080-era working-set-only
// divergence retired with it. The previewRows key NESTS
// under the workingSet prefix, so the workingSet invalidation refreshes the
// sample page alongside the descriptor -- with the app-wide staleTime
// Infinity (ADR-0051) a replaced source's cached rows would otherwise
// linger forever. The deleteImpact key nests the same way, so a reopened
// confirm dialog can never show a stale cascade list.
//
// Detail-pick resolution + preview gating: the pick (selectedName) arrives
// as a parameter -- the useState lives in the consuming component (ADR-0123
// Decision 2). Resolution is pick ?? active ?? first list item; the pick
// starts unset, so a fresh mount follows the active dataset until the user
// picks. The preview query's enabled gate keys on the RESOLVED pick, never
// on tab visibility or unmount -- the pane hosts the seam once for every
// tab (#1689), so a visibility gate would idle the preview whenever another
// tab is active; a null pick on an empty set simply idles the query.
//
// Mutation surfaces are INJECTED (ADR-0123): the error banner, the busy
// union, and the persist poll stay pane-level -- the strip renders outside
// both tab panels, so a working-set mutation's failure stays visible
// whichever tab is active (issue #1060) -- and this seam reports through
// the same sinks useIngestFlow takes as deps. The seam itself owns no
// cross-domain UI state.

// Module-level empty constant so `query.data ?? EMPTY` keeps a stable
// reference across renders while the query is still loading (avoids
// cascading re-renders in the derivations that consume `datasets`).
const EMPTY_DATASETS: WorkingSetRow[] = [];

/** The working-set read slice: the two descriptor queries plus their
 *  derivations. Single wiring site for the workingSet / active queries --
 *  useWorkingSet (below) and useSessionState's pane reads both consume this
 *  slice, sharing the same cache entries, never a second wiring. */
export interface WorkingSetData {
  datasets: WorkingSetRow[];
  activeName: string | null;
  /** Stale map derived from the working set (runtime truth, ADR-0051):
   *  feeds the rail's stale badges + the workspace content derivation. */
  staleByReference: ReadonlyMap<string, StaleAnchor>;
  /** The slice's query errors in fixed order (workingSet -> active); empty
   *  while both are healthy. The pane composes thread's error after these
   *  (the session banner's aggregate order, issue #763). */
  queryErrors: ReadonlyArray<Error>;
  /** Refetch only the slice's errored queries -- the banner Retry's half;
   *  useSessionState composes the thread retry beside it. */
  retryFailed: () => void;
  /** True while the descriptors query holds its data (not a loading or
   *  cache-reset fallback). One half of the pane's prune gate (#1689
   *  review): a reset window must not read the empty fallback as a GC. */
  loaded: boolean;
}

export function useWorkingSetData(sessionId: string): WorkingSetData {
  const workingSetQuery = useQuery({
    queryKey: sessionKeys.workingSet(sessionId),
    queryFn: () => listWorkingSet(sessionId),
  });
  const activeQuery = useQuery({
    queryKey: sessionKeys.active(sessionId),
    queryFn: () => activeDataset(sessionId),
  });

  const datasets = workingSetQuery.data ?? EMPTY_DATASETS;
  const activeName = activeQuery.data?.reference_name ?? null;

  const staleByReference = useMemo(() => {
    const m = new Map<string, StaleAnchor>();
    for (const d of datasets) if (d.stale) m.set(d.reference_name, d.stale);
    return m;
  }, [datasets]);

  const { error: workingSetError, refetch: refetchWorkingSet } = workingSetQuery;
  const { error: activeError, refetch: refetchActive } = activeQuery;
  const queryErrors = useMemo(() => {
    const errs: Error[] = [];
    if (workingSetError !== null) errs.push(workingSetError);
    if (activeError !== null) errs.push(activeError);
    return errs;
  }, [workingSetError, activeError]);
  const retryFailed = useCallback(() => {
    if (workingSetError !== null) void refetchWorkingSet();
    if (activeError !== null) void refetchActive();
  }, [workingSetError, refetchWorkingSet, activeError, refetchActive]);

  return { datasets, activeName, staleByReference, queryErrors, retryFailed, loaded: workingSetQuery.data !== undefined };
}

const invalidateKeys = (
  queryClient: QueryClient,
  keys: ReadonlyArray<QueryKey>,
): Promise<void> =>
  Promise.all(
    keys.map((queryKey) => queryClient.invalidateQueries({ queryKey })),
  ).then(() => undefined);

/** The three-key fan-out every working-set mutation runs, the ingest
 *  domain's refreshServerState dep, AND the turn-end refresh (issue #1088)
 *  -- one undifferentiated cascade (ADR-0123 Decision 3: no kind labels
 *  here, they stay on the error wrappers). Error tagging stays with each
 *  consumer's error surface. */
export function invalidateSessionData(
  queryClient: QueryClient,
  sessionId: string,
): Promise<void> {
  return invalidateKeys(queryClient, [
    sessionKeys.workingSet(sessionId),
    sessionKeys.active(sessionId),
    sessionKeys.thread(sessionId),
  ]);
}

/** The live sample preview's fixed first window (issue #1061): the query's
 *  limit; the detail renderer shows exactly the page it returns. Lives with
 *  the query owner. Exported for the tests to pin. */
export const SAMPLE_ROW_LIMIT = 20;

/** The session-level mutation surfaces the seam reports into (ADR-0123) --
 *  the same sinks useIngestFlow takes as deps: the pane-level error banner
 *  (the strip that stays visible from both tabs, issue #1060), the busy
 *  union's mutation domain, and the persist poll. */
export interface UseWorkingSetSurfaces {
  setError: (error: AppError | null) => void;
  setMutationLoading: (loading: boolean) => void;
  pollPersistError: () => Promise<void>;
  /** Arm the replace flight with the queue (#1512): the verdict thunk (the
   *  resolve-only contract -- Loaded -> true, every failure route -> false
   *  -- lives on VerdictThunk as its single home) plus the swap target the
   *  rail's progress line names. Called synchronously at the handler's
   *  entry; the pane's armWindow invokes the thunk in the same tick, so
   *  the queue gate closes before the IPC's first microtask. */
  armReplace: (verdict: VerdictThunk, info: ReplaceFlightInfo) => void;
}

/** The session-state slice of the surfaces (#1512): the sinks
 *  useSessionState owns directly. SessionPane composes `armReplace` on
 *  top (the composer queue lives there, not in the state hook), so the
 *  state hook's `mutationSurfaces` return carries this base only. */
export type UseWorkingSetSurfacesBase = Omit<UseWorkingSetSurfaces, "armReplace">;

/** The replace flight's swap target (#1512): the reference being taken
 *  over and the incoming file -- the progress line's two names. */
export interface ReplaceFlightInfo {
  referenceName: string;
  path: string;
}

/** The rail's in-flight replace line's content model (#1512): the flight's
 *  swap target plus its start stamp (ONE clock, minted in the arming tick
 *  at the single report site -- SessionPane's armReplace, the stamp handed
 *  out by the queue's armWindow). Rendered by the rail's live region beside
 *  the ingest block; cleared on every settle. Client UI state only -- never
 *  enters any cache.
 *
 *  A projection of the shared-face seam's unified batch progress union
 *  (#1519): this face's member is recognized by its `referenceName` field,
 *  and the armReplace construction site is unchanged. */
export type ReplaceProgress = Extract<BatchProgress, { referenceName: string }>;

export interface UseWorkingSet {
  // Data plane.
  datasets: WorkingSetRow[];
  activeName: string | null;
  /** The resolved detail target: the pick, else the active, else the first
   *  list item; null only while the set is empty. */
  shown: WorkingSetRow | null;
  // Sample preview (issue #1061): the fetched first window, its in-flight
  // flag, and the raw read error (formatted one-line by the renderer).
  sample: RowPage | null;
  sampleLoading: boolean;
  sampleError: Error | null;
  // Mutations.
  handleRename: (referenceName: string, newDisplay: string) => void;
  handleReplace: (referenceName: string, path: string) => void;
  handleDelete: (referenceName: string) => void;
  /** Soft-invalidate a materialized result (issue #1712, ADR-0158). */
  handleDiscard: (referenceName: string) => void;
  handlePrivacyChange: (
    referenceName: string,
    privacy: DatasetPrivacy,
  ) => void;
}

export function useWorkingSet(
  sessionId: string,
  /** The active dataset tab's pick -- the tab IS the selection (#1689):
   *  opening a dataset tab selects its detail. The useState lives in the
   *  pane (ADR-0123 Decision 2). */
  selectedName: string | null,
  surfaces: UseWorkingSetSurfaces,
): UseWorkingSet {
  const queryClient = useQueryClient();
  const intl = useIntl();
  // Destructured out first (the useIngestFlow / useTurnFlow pattern): the
  // sinks are dispatch- or useCallback-stable inside useSessionState, while
  // the surfaces object itself is rebuilt per render -- depending on the
  // methods keeps the handler identities below stable across renders.
  const { setError, setMutationLoading, pollPersistError, armReplace } = surfaces;

  const { datasets, activeName } = useWorkingSetData(sessionId);

  // Resolved once, above everything: the preview query's gate needs the
  // same resolved pick the detail pane renders, so there is exactly one
  // resolution.
  const shown = resolveWorkingSetDetail(datasets, selectedName, activeName);
  const referenceName = shown?.reference_name ?? null;

  // The live sample preview (issue #1061): one fixed first window of the
  // shown dataset through the paged read (ADR-0024). enabled:false with no
  // pick simply idles the query (the `?? ""` placeholders never execute: a
  // disabled query's queryFn never runs).
  const preview = useQuery({
    queryKey: sessionKeys.previewRows(sessionId, referenceName ?? ""),
    queryFn: () => readRows(sessionId, referenceName ?? "", 0, SAMPLE_ROW_LIMIT),
    enabled: referenceName !== null,
  });

  /** Run the cascade and surface a refresh failure as a distinct
   *  "saved but refresh failed" error tagged with the operation kind --
   *  never a silent no-op. */
  const refreshServerState = useCallback(
    async (kind: SessionFlowKind): Promise<void> => {
      try {
        await invalidateSessionData(queryClient, sessionId);
      } catch (refreshErr) {
        setError(toAppError(refreshErr, intl, kind, { refreshFailed: true }));
      }
    },
    [queryClient, sessionId, intl, setError],
  );

  // Rename / privacy / delete share the simple mutation shape: call the API,
  // then refresh. Tagged per-kind so a refusal carries the right prefix.
  const runSimpleMutation = useCallback(
    async (kind: SessionFlowKind, fn: () => Promise<unknown>) => {
      setMutationLoading(true);
      setError(null);
      try {
        await fn();
      } catch (e) {
        setError(toAppError(e, intl, kind));
        setMutationLoading(false);
        void pollPersistError();
        return;
      }
      await refreshServerState(kind);
      setMutationLoading(false);
      void pollPersistError();
    },
    [refreshServerState, pollPersistError, intl, setError, setMutationLoading],
  );

  const handleRename = useCallback(
    (referenceName: string, newDisplay: string) => {
      void runSimpleMutation("rename", () => renameDataset(sessionId, referenceName, newDisplay));
    },
    [runSimpleMutation, sessionId],
  );

  const handlePrivacyChange = useCallback(
    (referenceName: string, privacy: DatasetPrivacy) => {
      void runSimpleMutation("privacy", () =>
        setDatasetPrivacy(sessionId, referenceName, privacy),
      );
    },
    [runSimpleMutation, sessionId],
  );

  const handleReplace = useCallback(
    async (referenceName: string, path: string) => {
      setMutationLoading(true);
      setError(null);
      // The verdict thunk (#1512): resolve-only per VerdictThunk (Loaded ->
      // true, every failure route -> false), handed over lazy -- the pane's
      // armWindow invokes it in the entry tick, so this body runs
      // synchronously up to the replaceSource await and the queue gate
      // closes before the IPC's first microtask, never racing a fast
      // submit.
      armReplace(async () => {
        try {
          const result = await replaceSource(sessionId, referenceName, path);
          if (result.kind === "Loaded") {
            await refreshServerState("replace");
            return true;
          } else if (result.kind === "NeedsGuidance") {
            // Structured replace never yields NeedsGuidance; defensive guard.
            setError({
              message: intl.formatMessage({
                id: "error.flow.replaceNeedsGuidanceUnsupported",
                defaultMessage:
                  "Replace source doesn't support files that need header guidance; use a regular spreadsheet file (e.g. .csv / .xlsx) instead",
              }),
              kind: "replace",
              detail: null,
            });
            return false;
          } else {
            setError({ ...loadErrorDisplay(result.data, intl), kind: "replace" });
            return false;
          }
        } catch (e) {
          setError(toAppError(e, intl, "replace"));
          return false;
        } finally {
          setMutationLoading(false);
          void pollPersistError();
        }
      }, { referenceName, path });
    },
    [
      sessionId,
      refreshServerState,
      pollPersistError,
      intl,
      setError,
      setMutationLoading,
      armReplace,
    ],
  );

  // Source deletion is a plain management action (ADR-0158): every source --
  // including the most recently uploaded one -- goes straight through
  // removeSource, no continuation dialog.
  const handleDelete = useCallback(
    (referenceName: string) => {
      void runSimpleMutation("delete", () => removeSource(sessionId, referenceName));
    },
    [runSimpleMutation, sessionId],
  );

  // Result discard (issue #1712, ADR-0158): soft invalidation, not a source
  // removal -- the row, its history, and the physical table stay.
  const handleDiscard = useCallback(
    (referenceName: string) => {
      void runSimpleMutation("discard", () =>
        discardResult(sessionId, referenceName),
      );
    },
    [runSimpleMutation, sessionId],
  );

  return {
    datasets,
    activeName,
    shown,
    sample: preview.data ?? null,
    sampleLoading: preview.isLoading,
    sampleError: preview.error,
    handleRename,
    handleReplace,
    handleDelete,
    handleDiscard,
    handlePrivacyChange,
  };
}

// Same stable-reference rationale as EMPTY_DATASETS: the fallback must not
// mint a fresh array per render.
const EMPTY_IMPACT: DeleteImpactEntry[] = [];

/** The delete-confirm dialogs' cascade-impact preview (issue #1063): the live
 *  results a source removal would mark stale, read through the read-only IPC
 *  command (`preview_delete_impact`). The dialogs mount conditionally (Radix
 *  confirm dialogs) and always pass a non-null target, so the mount itself
 *  gates the query: with no dialog open the hook never mounts and nothing
 *  fetches.
 *
 *  Lives in the seam module per ADR-0123 Decision 1: a working-set-domain
 *  query (keyed under the workingSet prefix so the seam's invalidation
 *  cascade refreshes it) belongs with the seam's other queries, not beside
 *  its consumers.
 *
 *  Failure is not fatal by contract: the dialogs degrade to today's copy and
 *  the delete stays executable (the preview is a read-only convenience, never
 *  a single point of dependency for the removal). The error type is unknown
 *  by structure -- Tauri IPC rejects with the raw serialized error, which
 *  fmtError narrows -- unlike the Error-typed sampleError above. */
export function useDeleteImpact(
  sessionId: string,
  referenceName: string,
): {
  entries: DeleteImpactEntry[];
  isFetching: boolean;
  error: unknown;
} {
  const query = useQuery<DeleteImpactEntry[], unknown>({
    queryKey: sessionKeys.deleteImpact(sessionId, referenceName),
    queryFn: () => previewDeleteImpact(sessionId, referenceName),
  });
  return {
    entries: query.data ?? EMPTY_IMPACT,
    isFetching: query.isFetching,
    error: query.error,
  };
}

// Same stable-reference rationale as EMPTY_IMPACT.
const EMPTY_DISCARD_IMPACT: DiscardImpactPreview = {
  downstream: [],
  next_active: null,
};

/** The discard-confirm dialog's preview (issue #1712): the downstream results
 *  a discard would invalidate plus the table that would become the next
 *  question's default. Same mounting / invalidation / lenient-degrade
 *  contract as `useDeleteImpact` -- the dialog's conditional mount gates the
 *  query, a failure leaves the discard executable, and the next-active target
 *  comes from the backend's single `resolve_active` rule so the preview and
 *  the committed state cannot disagree. */
export function useDiscardImpact(
  sessionId: string,
  referenceName: string,
): {
  preview: DiscardImpactPreview;
  isFetching: boolean;
  error: unknown;
} {
  const query = useQuery<DiscardImpactPreview, unknown>({
    queryKey: sessionKeys.discardImpact(sessionId, referenceName),
    queryFn: () => previewDiscardImpact(sessionId, referenceName),
  });
  return {
    preview: query.data ?? EMPTY_DISCARD_IMPACT,
    isFetching: query.isFetching,
    error: query.error,
  };
}

/** The result detail's read-only upstream lineage view (ADR-0159 D6): direct
 *  and transitive dependencies, precision, conservative sentinels, and the
 *  invalidating event for a stale node. A read-only convenience: data wins
 *  over errors (a failed refetch keeps the cached view; only a failed first
 *  read yields error-without-view, which the lineage face renders with its
 *  own unavailable wording) and never affects the result view. */
export function useResultLineage(
  sessionId: string,
  referenceName: string,
): {
  view: LineageView | null;
  error: unknown;
  /** True while the first load is in flight (no data yet); a refetch over
   *  cached data stays false, so the graph renders through it. */
  isPending: boolean;
} {
  const query = useQuery<LineageView, unknown>({
    queryKey: sessionKeys.lineage(sessionId, referenceName),
    queryFn: () =>
      resultLineage(sessionId, referenceName).catch((e: unknown) => {
        // The degrade stays observable: a first-read failure strips the
        // lineage face and the conservative disclosure with it, so the log
        // is the trace the user-facing surfaces do not carry.
        log.warn("session/lineage", "result lineage fetch failed", {
          referenceName,
          error: e,
        });
        throw e;
      }),
  });
  return {
    view: query.data ?? null,
    error: query.error,
    isPending: query.isPending,
  };
}
