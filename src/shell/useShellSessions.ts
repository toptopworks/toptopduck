// Runtime open-session state (issue #195). Owns the in-memory OPEN session set
// + active id (ADR-0060 multi-session) + every action that mutates them:
// register / createSessionWithQuestion / openPersisted / clearPendingIngest /
// clearPendingQuestion / activateSession / goToEmptyState / closeOpen. The
// persisted file-ops species (deletePersisted / renameEntry / syncSessionName)
// composes in via useSessionFileOps (#1155). The resume indicator lives here,
// and together with the species' persistenceBusy it drives the shell `busy`
// flag that gates the webview drop listener + the sidebar / topbar disabled
// states.
//
// ADR-0068: this is advisory state held in React (NOT TanStack Query) -- the
// open set is the shell's in-memory bookkeeping, and resumeStatus (here) and
// persistenceBusy (in the composed useSessionFileOps) are UI gates. The
// queryClient passed in is the SEAM to the
// session-level Query cache (ADR-0051/0055): unmountOpen drops a session's
// cache slice (ADR-0058 retry / ADR-0055 close / ADR-0063 delete), and
// openPersisted invalidates after a resume replay.
//
// Single webview-level drop listener (#81), ADR-0157: Tauri's
// onDragDropEvent is a window-level signal with no hit-test, so exactly one
// listener (here, in the shell) forwards every drop to the shell's staging
// router -- the retired three-branch router (cold-start drop-to-create /
// in-session immediate ingest / composer-bar inertia, #501) collapsed into
// ONE route: every drop lands on the composer staging (cold list or the
// active session's), ingested at the commit boundary. The listener also
// drives the drag-over hint (enter/leave) and hands over ALL dropped paths
// (the former first-path-only shape is gone). This replaces the
// per-SessionPane FileDropzone listeners, which stacked 1:1 with keep-alive
// panes and fired N ingests per single drop.
import { useCallback, useEffect, useRef, useState } from "react";
import type { IntlShape } from "react-intl";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import type { QueryClient } from "@tanstack/react-query";
import type { SetPosturePersistOutcome } from "../api";
import {
  closeSession,
  createSession,
  listLiveSessions,
  onResumeProgress,
  onSessionNamed,
  openRecipe,
  setAuthorizationMode,
  setSessionPosture,
  setSessionRuntime,
} from "../api";
import type { LiveSessionEntry } from "../api";
import { errorDetail, fmtError, toAppError } from "../lib/error-presentation";
import { log } from "../lib/log";
import type { AppError } from "../types/error";
import type { ModelPosture } from "../types/app-config";
import type { AuthMode } from "../types/approval";
import { AUTH_MODE_DEFAULT } from "../types/approval";
import type { SessionRuntimeChoice } from "../types/runtime";
import type { OpenSession } from "../session/sidebarModel";
import { clearLiveStats } from "../session/liveStats";
import { useSessionFileOps } from "./useSessionFileOps";

/** Composer posture the user picked on the cold-start bar before a session
 *  existed (ADR-0092 Decision 6, issue #500). The shell applies it to a
 *  freshly minted session BEFORE registering it open, so the SessionPane's
 *  pendingQuestion / pendingIngestPaths consumption on mount runs under the
 *  chosen runtime + authorization mode with the pre-activated skills
 *  activated (MCP
 *  servers are config-level enablement since ADR-0106 -- nothing to apply
 *  per session). authMode defaults to the backend default and a field
 *  still at that default skips its IPC (nothing to apply); runtime's unset
 *  marker is null for the same skip (issue #572: the backend's own
 *  create_session resolution already started the session on the resolved
 *  default_runtime), while an EXPLICIT pick -- including a built-in pick
 *  against an external default -- always applies. modelPosture follows the
 *  same null-sentinel shape (ADR-0099/0100, issue #574): null = untouched
 *  (the backend's create_session startup backfill applies); a non-null pair
 *  is EXPLICIT -- null fields are real clears -- and lands via the two model
 *  set IPCs. */
export interface PendingComposerPosture {
  runtime: SessionRuntimeChoice | null;
  authMode: AuthMode;
  /** Model posture picked on the cold-start bar's cascade menu (ADR-0100,
   *  issue #574): applied to the minted session AFTER the runtime write so
   *  the pair lands on the chosen external adapter. */
  modelPosture: ModelPosture | null;
}

/** Resume / open-busy status (ADR-0034). A structured discriminated union, not
 *  a pre-baked string: App sits above <IntlProvider> and cannot format messages
 *  itself, so the ResumeProgress child (inside the provider) renders the union
 *  into the active locale. Produced by openPersisted (Source / Replay events
 *  from onResumeProgress) and consumed by ResumeProgress in App.tsx.
 *
 *  `idle` is the first-class resting state (issue #205): it replaces the old
 *  `| null` escape hatch so `busy` and every consumer discriminate via `kind`
 *  inside the ADT instead of truthiness-coercing a nullable. openPersisted
 *  leaves `idle` on both its success and reject tails. */
export type ResumeStatus =
  | { kind: "idle" }
  | { kind: "opening" }
  | { kind: "source"; index: number; total: number; name: string }
  | { kind: "replay"; index: number; total: number; name: string };

export interface UseShellSessionsDeps {
  intl: IntlShape;
  queryClient: QueryClient;
  /** From usePersistedSessions: bumps sessionsEpoch to re-fetch list_sessions
   *  after a save / delete / rename lands on disk, and after openPersisted
   *  succeeds (#1403: open-is-unarchive is a disk-side metadata change). */
  refreshSessions: () => void;
  /** From useShellError: surfaces a shell-layer AppError (kind "shell") for a
   *  createSession / openRecipe / save / delete / rename reject. */
  setShellError: (error: AppError | null) => void;
  /** The staging router (ADR-0157): every webview drop lands here with ALL
   *  dropped paths. The listener in this hook re-binds when the callback's
   *  identity moves; App hands the always-stable ref dispatcher (the
   *  late-bound seam declared beside useShellSessions), so the binding only
   *  follows the busy gate. */
  onDropPaths: (paths: string[]) => void;
}

/** Merged open-set state (issue #205): the session list + the active id move as
 *  one value so the invariant `activeId !== null => activeId ∈ sessions` is
 *  enforced at a single transition chokepoint (see `apply` in the hook) instead
 *  of re-derived across two independent useStates. */
type SessionsState = {
  sessions: OpenSession[];
  activeId: string | null;
};

/** Build an isolated pending-write wrapper for the mint chain's posture
 *  writes (ADR-0092 / ADR-0100): a rejected write logs + surfaces via
 *  setShellError but never fails the creation -- the session opens on the
 *  backend default for that facet. Resolves false on a reject (the fault is
 *  already surfaced). */
function isolatedPendingWrite(
  intl: IntlShape,
  setShellError: (error: AppError | null) => void,
  onFault: string,
) {
  return async (
    write: () => Promise<unknown>,
    facet: string,
    ...labels: unknown[]
  ): Promise<boolean> => {
    try {
      await write();
      return true;
    } catch (e) {
      log.warn(
        "useShellSessions",
        `apply pending ${facet} failed; ${onFault}`,
        ...labels,
        fmtError(e, intl),
      );
      setShellError(toAppError(e, intl, "shell"));
      return false;
    }
  };
}

export function useShellSessions({
  intl,
  queryClient,
  refreshSessions,
  setShellError,
  onDropPaths,
}: UseShellSessionsDeps): {
  openSessions: OpenSession[];
  activeSessionId: string | null;
  activateSession: (sid: string) => void;
  /** ADR-0092: navigate to the centered empty state (sidebar "+"). Existing
   *  keep-alive sessions stay mounted hidden. */
  goToEmptyState: () => void;
  /** Shell-wide busy gate: a persistence wait in the composed file-ops
   *  species (save / open / delete) OR a resume in flight. Drives the
   *  sidebar / topbar disabled states and suspends the webview drop listener
   *  while busy. */
  busy: boolean;
  resumeStatus: ResumeStatus;
  /** ADR-0092 (#500): create a session from a cold-start bar submit, carrying
   *  the question as pendingQuestion + the picked files as pendingIngestPaths
   *  for the new SessionPane to consume on mount (files ingest BEFORE the
   *  question fires). `skillInvocations` rides the same pending channel: the
   *  cold-start staging is the FIRST ask's user invocations (ADR-0119). The
   *  posture (runtime + auth mode picked on the centered bar's draft-mode
   *  controls) is applied before the pane mounts so the FIRST turn runs under
   *  it. `pendingFiles` may be empty (a bare question submit). Resolves true
   *  when the session was created (the shell resets its pending state); false
   *  when createSession rejected (the error rode setShellError). */
  createSessionWithQuestion: (
    question: string,
    skillInvocations: string[],
    posture: PendingComposerPosture,
    pendingFiles: string[],
    pendingDirectories: string[],
    workspace?: string | null,
  ) => Promise<boolean>;
  openPersisted: (path: string, name: string) => Promise<void>;
  /** Issue #1715 review: reopen a path the caller JUST closed (the conflict
   *  Reload leg) -- skips openPersisted's already-open shortcut, whose
   *  closure state is stale by construction across an awaited close. */
  reopenPersisted: (path: string, name: string) => Promise<void>;
  /** True while a file drag hovers the window (the Tauri enter/leave pair):
   *  the shell renders the one-line "release to add" hint. Cleared on drop
   *  and on leave; torn down with the listener while `busy` (a drop during a
   *  resume / persistence wait is swallowed -- the retired listener's gate,
   *  unchanged). */
  dragOver: boolean;
  clearPendingIngest: (sid: string) => void;
  /** ADR-0092: clear a consumed pending question after SessionPane fires it. */
  clearPendingQuestion: (sid: string) => void;
  closeOpen: (sid: string) => Promise<void>;
  /** Wait-release close (ADR-0063): resolves after the canonical key is free, unmounts the pane, and surfaces a rejection on the shell error bar. The guard-confirm path rides this so its stop promise survives a close failure. */
  closeOpenAndWait: (sid: string) => Promise<boolean>;
  deletePersisted: (path: string, sid: string | null) => Promise<void>;
  /** Pin/unpin a persisted session (ADR-0127, issue #1175) -- see
   *  useSessionFileOps for the error-surface + refetch contract. */
  setPinned: (path: string, pinned: boolean) => Promise<void>;
  /** Archive/restore a persisted session (ADR-0127, issue #1175) -- archiving
   *  an open session closes it first (the delete contract, Decision 6). */
  setArchived: (path: string, archived: boolean, sid: string | null) => Promise<void>;
  renameEntry: (
    sid: string | null,
    path: string,
    newName: string,
  ) => Promise<void>;
  /** Issue #1715 (ADR-0035 D3): after a conflict "Save As New" resolution the
   *  open session's backing file moved -- update the open-set entry's path
   *  (the sidebar's already-open lookup keys on it) and refresh the
   *  persisted list so the new recipe file appears. */
  rebindEntryPath: (sid: string, newPath: string) => void;
  /** Sync an open session's display name after the backend auto-names it
   *  (ADR-0089 Decision 4: first terminal turn). Reads the live name from the
   *  backend, updates the in-memory open-session entry, and refreshes the
   *  sidebar so the persisted list matches. */
  syncSessionName: (sid: string) => Promise<void>;
} {
  // The open set + active id live in ONE state object (issue #205) so the
  // invariant "activeId !== null => activeId ∈ sessions" is enforced at a
  // single transition chokepoint (apply) instead of re-derived across two
  // separate useStates. sessions: every session with a live in-memory
  // instance, each rendered as a keep-alive SessionPane. activeId: the visible
  // one (null = the ADR-0092 centered empty state). A close drops the entry +
  // removeQueries its cache (ADR-0055).
  const [state, setState] = useState<SessionsState>({
    sessions: [],
    activeId: null,
  });
  // Resume / open-busy indicator (ADR-0034). `idle` is the resting state
  // (issue #205); Resume blocks the open action + the indicator shows globally
  // while the clicked session is opening -- the "blocks" is the resumingRef
  // guard in openPersisted below (#1562).
  const [resumeStatus, setResumeStatus] = useState<ResumeStatus>({
    kind: "idle",
  });

  // Single pure transition into the merged open-set state (issue #205). Each
  // caller hands back the intended next { sessions, activeId }; apply() then
  // RECONCILES activeId against the resulting sessions so the invariant
  // (activeId !== null => activeId ∈ sessions) can never be broken -- a
  // transition that drops the active session without naming a successor falls
  // back to the first remaining entry, then null. This replaces unmountOpen's
  // old closure-write of `next` plus a separate setActiveId setter: nesting a
  // setter inside another's updater violates React's purity contract (updaters
  // may double-fire in StrictMode / concurrent mode), so both fields move as
  // one pure function of `prev`.
  const apply = useCallback(
    (transform: (prev: SessionsState) => SessionsState): void => {
      setState((prev) => {
        const next = transform(prev);
        // ADR-0092: explicit null activeId is a valid target (sidebar "+"
        // navigates to the centered empty state). The reconciliation only
        // kicks in for a non-null activeId that is no longer in sessions --
        // a stale sid falls back to the first remaining entry (then null).
        const activeId =
          next.activeId !== null
            ? next.sessions.some((s) => s.sid === next.activeId)
              ? next.activeId
              : (next.sessions[0]?.sid ?? null)
            : null;
        return { sessions: next.sessions, activeId };
      });
    },
    [],
  );

  // Pure list / field update that never touches activeId (issue #205). For
  // transitions that only mutate a session entry (rename / clear-pending /
  // save-as bind / drop-onto-active), the active id is unaffected, so there is
  // nothing to reconcile. Routing these through `apply` would redundantly
  // re-validate activeId and force each caller to echo `activeId: prev.activeId`
  // boilerplate. mapSessions takes only the sessions array and preserves
  // activeId verbatim, so reconciliation stays exclusive to the add / remove /
  // activate paths that can actually invalidate activeId.
  const mapSessions = useCallback(
    (fn: (prev: OpenSession[]) => OpenSession[]): void => {
      setState((prev) => ({
        sessions: fn(prev.sessions),
        activeId: prev.activeId,
      }));
    },
    [],
  );

  const openSessions = state.sessions;
  const activeSessionId = state.activeId;

  // Switch the active session by id (sidebar click). Semantic action -- there
  // is no standalone activeId setter: the merged open-set state moves only
  // through `apply`, and registerOpen / openPersisted / unmountOpen adjust the
  // active id as a side effect of their own transition. THIS is the only
  // public way to flip the active id standalone. The hook contract narrows the
  // arg to a non-null string so an outside caller cannot null-out the active
  // id from outside the open/close lifecycle; `apply` reconciles, so a stale
  // sid (not in sessions) falls back to the first entry rather than dangling.
  const activateSession = useCallback(
    (sid: string): void => {
      // A stale sid (not in sessions -- a sidebar click racing a close) is a
      // no-op: keep the current active id rather than silently jumping to the
      // first session, so a failed switch never activates a session the user
      // did not click (issue #205). `apply` still guarantees activeId ∈
      // sessions on the valid-sid path.
      apply((prev) =>
        prev.sessions.some((s) => s.sid === sid)
          ? { sessions: prev.sessions, activeId: sid }
          : prev,
      );
    },
    [apply],
  );

  // ADR-0092: navigate to the centered empty state (sidebar "+"). Sets
  // activeSessionId to null without closing any keep-alive session — existing
  // panes stay mounted hidden, in-flight turns continue. The user returns to
  // the centered bar + greeting; the next submit creates a fresh session.
  const goToEmptyState = useCallback(() => {
    apply((prev) => ({ sessions: prev.sessions, activeId: null }));
  }, [apply]);

  /** Add a freshly-minted session to the open set and activate it. The caller
   *  hands the createSession result + an optional bound path/name (resume). */
  const registerOpen = useCallback(
    (entry: OpenSession) => {
      apply((prev) =>
        prev.sessions.some((s) => s.sid === entry.sid)
          ? { sessions: prev.sessions, activeId: entry.sid }
          : { sessions: [...prev.sessions, entry], activeId: entry.sid },
      );
    },
    [apply],
  );

  // Issue #842: the startup re-adoption sweep. A webview reload (dev Ctrl+R /
  // HMR full-reload, WebView2 F5) wipes this hook's open-session set while the
  // backend sessions stay alive holding their canonical single-writer keys --
  // every re-open of the same `recipe.json` then rejects with AlreadyOpen until
  // process restart. On mount the frontend asks the backend which sessions
  // are still live: idle ones are re-adopted into the open set (the backend
  // returns them sid-sorted, so activating the first is deterministic), while
  // in-flight ones (and any unbound oddity) are closed best-effort -- the turn
  // is cancelled, the session stays on disk (an empty timeline lets the
  // close's ADR-0089 Decision 6 cleanup remove the directory -- nothing of
  // value to keep), and the user re-opens it from the sidebar. Best-effort by
  // design: a rejected enumeration only logs -- the
  // reloaded shell lands on the centered empty state, same as before the
  // sweep existed, and the sessions stay closable via the next reload's sweep.
  const sweptRef = useRef(false);
  useEffect(() => {
    // StrictMode dev double-invoke guard: the sweep is a one-shot. Every
    // callback it touches is stable, so the ref (not the deps) carries the
    // "already ran" verdict.
    if (sweptRef.current) return;
    sweptRef.current = true;
    void (async () => {
      let live: LiveSessionEntry[];
      try {
        live = await listLiveSessions();
      } catch (e) {
        log.warn("useShellSessions", "live-session sweep failed", fmtError(e, intl));
        return;
      }
      let firstAdopted: string | null = null;
      for (const entry of live) {
        if (entry.in_flight || entry.recipe_path === null) {
          // Note the bounded transient window (ADR-0021 soft-cancel): the
          // single-writer key releases only when the cancelled turn's Arc
          // drops (HTTP <=120s), so a sidebar re-open inside that window
          // still rejects with AlreadyOpen -- eventual, not instant. The
          // null-path arm also covers a lock-busy row (try_session_lock
          // failed without a turn/resume flag) -- reachable only while a
          // command initiated before the reload still runs (a long ingest
          // holds the session lock for its whole copy-in); rare, and
          // sweeping it the same way is harmless.
          void closeSession(entry.session_id)
            .then((cleanedUp: boolean) => {
              // Mirror closeOpen: an empty-timeline close (ADR-0089 Decision
              // 6) deletes the directory, and the mounted sidebar scan
              // predates that deletion -- re-fetch or a ghost row lingers.
              if (cleanedUp) refreshSessions();
            })
            .catch((e: unknown) => {
              // Split by SessionError kind like closeOpen: NotFound is the
              // expected idempotent path (the snapshot raced a detach -- the
              // row is already closed); debug-level only. Everything else
              // stays a warn so a genuine close failure remains observable.
              if (
                typeof e === "object" &&
                e !== null &&
                "kind" in e &&
                e.kind === "NotFound"
              ) {
                log.debug(
                  "useShellSessions",
                  "orphan close: session already gone",
                  entry.session_id,
                );
                return;
              }
              log.warn("useShellSessions", "orphan close failed", fmtError(e, intl));
            });
          continue;
        }
        if (firstAdopted === null) firstAdopted = entry.session_id;
        registerOpen({
          sid: entry.session_id,
          name: entry.session_name ?? "",
          path: entry.recipe_path,
          pendingIngestPaths: [],
          pendingDirectories: [],
          pendingQuestion: null,
          pendingSkillInvocations: [],
        });
      }
      // registerOpen activates each entry as it lands; the sweep's own
      // contract (issue #842 triage Q1) is the FIRST adoptable row wins, so
      // re-activate it over whatever landed last.
      if (firstAdopted !== null) activateSession(firstAdopted);
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- one-shot on mount: listLiveSessions / closeSession are module imports, registerOpen / activateSession / refreshSessions are useCallback-stable, intl is stable per locale
  }, []);

  // Shared mint: createSession (backend creates + persists immediately,
  // returning the runtime id + bound recipe.json path, ADR-0061/0089) -> apply the
  // cold-start composer posture -> registerOpen + activate -> refresh the
  // sidebar. Every cold-start creation path (bar submit, window drop) funnels
  // through here; the paths differ only in the pending payload the new
  // SessionPane consumes on mount. name starts empty; the display layer
  // renders a localized "New session" placeholder until the first turn
  // auto-names or the user renames.
  //
  // Posture ordering (ADR-0092 Decision 6): the posture writes land BEFORE
  // registerOpen so the pane mounts (and consumes pendingIngestPaths /
  // pendingQuestion) only after the session carries the user's picks — the
  // first turn runs on the chosen runtime + auth mode with the picked skills
  // activated (MCP servers are config-level enablement since ADR-0106 -- no
  // per-session enable step). A rejected posture write is logged and skipped
  // (the session opens on
  // the backend default for that facet; the picker's keep-server-posture
  // semantics) instead of failing the whole creation. A rejected write also
  // surfaces via setShellError so the user is informed their picker selection
  // was not applied.
  //
  // Reentry guard: mintingRef blocks a second creation while the
  // createSession IPC is in flight — a fast double-submit on the cold-start
  // bar would otherwise mint two sessions before activeSessionId flips.
  // The resumingRef guard in openPersisted below mirrors the pattern.
  const mintingRef = useRef(false);
  const mintAndRegister = useCallback(
    async (opts: {
      pendingIngestPaths?: string[];
      /** The staged directories riding the same pending channel (ADR-0157):
       *  consumed by the pane's commit chain BEFORE the file batch. */
      pendingDirectories?: string[];
      pendingQuestion?: string | null;
      pendingSkillInvocations?: string[];
      posture?: PendingComposerPosture;
      /** The workspace directory to bind at creation (ADR-0137/0138, issue
       *  #1384): the selector pill's value rides here once, consumed by the
       *  mint. Absent/null keeps the default lazy-mint behavior. */
      workspace?: string | null;
    }): Promise<void> => {
      if (mintingRef.current) return;
      mintingRef.current = true;
      try {
        const { session_id: sid, recipe_path: path } = await createSession(
          opts.workspace ?? null,
        );
        if (opts.posture) {
          const posture = opts.posture;
          // One write per posture facet, isolated: a rejected write logs +
          // surfaces via setShellError but never fails the whole creation --
          // the session opens on the backend default for that facet and the
          // remaining picks still apply (the picker's keep-server-posture
          // semantics). The write kinds share this helper so the catch
          // contract lives in one place.
          const applyPostureWrite = isolatedPendingWrite(
            intl,
            setShellError,
            "the session opens without it",
          );
          // The posture write carries the #529 persist verdict in the
          // RESOLVED value (never a reject): surface it like the picker's
          // fault lines, because an un-surfaced verdict leaves the selection
          // in memory only -- a restart resumes the recipe without it and
          // the user has no signal the recipe.json write failed, breaking "set
          // means persisted" (ADR-0095 Decision 6) silently.
          const surfacePersistVerdict = (
            outcome: SetPosturePersistOutcome,
          ): void => {
            if (outcome.persist_error !== null) {
              log.warn(
                "useShellSessions",
                "pending posture applied but not persisted",
                fmtError(outcome.persist_error, intl),
              );
              setShellError({
                message: intl.formatMessage(
                  {
                    id: "composer.runtimePicker.persistFault",
                    defaultMessage: "Selection not saved: {reason}",
                  },
                  { reason: fmtError(outcome.persist_error, intl) },
                ),
                kind: "shell",
                detail: errorDetail(outcome.persist_error),
              });
            } else if (outcome.persist_suspended) {
              log.warn(
                "useShellSessions",
                "pending posture applied but persist suspended (ADR-0035 conflict)",
              );
              setShellError({
                message: intl.formatMessage({
                  id: "composer.runtimePicker.persistSuspended",
                  defaultMessage:
                    "Selection not saved: the session file was changed outside the app, so autosave is paused until you resolve the conflict.",
                }),
                kind: "shell",
                detail: null,
              });
            }
          };
          if (posture.runtime !== null) {
            // Local const so the null narrowing survives into the write
            // closure (a property access would widen back to the union).
            const runtimePick = posture.runtime;
            await applyPostureWrite(
              () => setSessionRuntime(sid, runtimePick),
              "runtime",
            );
          }
          if (posture.modelPosture !== null) {
            // ADR-0100 (issue #574): the cold-start cascade menu's explicit
            // pair -- AFTER the runtime write so the model / thought level
            // land on the chosen external adapter. One full-pair command
            // (issue #603): both dimensions always write, null fields being
            // explicit clears the user made on the bar, not "leave whatever
            // the startup backfill seated".
            const modelPick = posture.modelPosture;
            await applyPostureWrite(
              async () =>
                surfacePersistVerdict(await setSessionPosture(sid, modelPick)),
              "posture",
            );
          }
          if (posture.authMode !== AUTH_MODE_DEFAULT) {
            await applyPostureWrite(
              () => setAuthorizationMode(sid, posture.authMode),
              "auth mode",
            );
          }
        }
        registerOpen({
          sid,
          name: "",
          path,
          pendingIngestPaths: opts.pendingIngestPaths ?? [],
          pendingDirectories: opts.pendingDirectories ?? [],
          pendingQuestion: opts.pendingQuestion ?? null,
          pendingSkillInvocations: opts.pendingSkillInvocations ?? [],
        });
        refreshSessions();
      } finally {
        mintingRef.current = false;
      }
    },
    [intl, registerOpen, refreshSessions, setShellError],
  );

  // ADR-0092 cold-start submit (#500): the centered bar's submit with no
  // active session mints a session carrying the question as pendingQuestion +
  // the pending file list as pendingIngestPaths. The SessionPane consumes
  // them on mount — files arm the tracked ingest batch first, and the
  // question holds into the composer queue slot (#1500), whose settle
  // auto-sends it on a full load — each cleared through onIngestConsumed /
  // onQuestionConsumed. ADR-0089 auto-persist applies (createSession binds
  // the recipe.json immediately).
  const createSessionWithQuestion = useCallback(
    async (
      question: string,
      skillInvocations: string[],
      posture: PendingComposerPosture,
      pendingFiles: string[],
      pendingDirectories: string[],
      workspace: string | null = null,
    ): Promise<boolean> => {
      try {
        await mintAndRegister({
          pendingQuestion: question,
          pendingSkillInvocations: skillInvocations,
          pendingIngestPaths: pendingFiles,
          pendingDirectories,
          posture,
          workspace,
        });
        return true;
      } catch (e) {
        setShellError(toAppError(e, intl, "shell"));
        return false;
      }
    },
    [intl, mintAndRegister, setShellError],
  );

  // Clear consumed pending ingest payloads (#81 A1, #500, ADR-0157): once
  // the SessionPane has kicked off the commit chain, the session's pending
  // file AND directory lists are emptied so a remount cannot re-ingest.
  const clearPendingIngest = useCallback(
    (sid: string) => {
      mapSessions((sessions) =>
        sessions.map((o) =>
          // The length guard keeps the entry identity-stable when nothing is
          // pending (a stale clear cannot churn the pane's consumption effect).
          o.sid === sid &&
          (o.pendingIngestPaths.length > 0 || o.pendingDirectories.length > 0)
            ? { ...o, pendingIngestPaths: [], pendingDirectories: [] }
            : o,
        ),
      );
    },
    [mapSessions],
  );

  // ADR-0092: clear a consumed pending question (the SessionPane fired
  // handleAsk on mount). Mirrors clearPendingIngest so a remount cannot
  // re-fire the question.
  const clearPendingQuestion = useCallback(
    (sid: string) => {
      mapSessions((sessions) =>
        sessions.map((o) =>
          o.sid === sid
            ? { ...o, pendingQuestion: null, pendingSkillInvocations: [] }
            : o,
        ),
      );
    },
    [mapSessions],
  );

  // Resume a persisted recipe.json into a fresh runtime instance (ADR-0061/0034).
  // open_recipe reuses the id (ADR-0056), so createSession mints it first, then
  // openRecipe loads the recipe + replays the chain into that id. If the same
  // path is already open, just switch to it (no second instance, keep-alive).
  //
  // Reentry guard (#1562): resumingRef blocks a second resume while the
  // createSession + openRecipe window is in flight. The open-set entry
  // only lands on success (registerOpen below), so a second sidebar /
  // search / tray click inside the window finds no `existing` row and
  // would mint a ghost session that dies on the backend's AlreadyOpen
  // rejection (ADR-0035 D3) as a false-error banner. The swallowed call
  // needs no queueing -- the first resume's registerOpen activates the
  // session on landing -- and the already-open branch precedes the guard
  // so activating an open session stays available mid-window. Mirrors
  // the mintingRef pattern above; this is what the "Resume blocks the
  // open action" note at the resumeStatus declaration means.
  const resumingRef = useRef(false);
  // Issue #1715 review (reload-leg fix): the post-close reopen channel --
  // openPersisted's resume body WITHOUT the already-open shortcut. That
  // shortcut reads `openSessions` from the CLOSURE, and the conflict Reload
  // leg calls this right after `closeOpenAndWait` resolves, from inside an
  // async IIFE whose captured open-set still lists the just-closed session:
  // the stale check would eat the reopen as an already-open no-op (the pane
  // just closes, nothing reopens). The resume body below is closure-safe to
  // call stale -- every open-set write rides apply/registerOpen functional
  // updates -- so this variant never observes a stale open-set at all.
  const reopenPersisted = useCallback(
    async (path: string, name: string) => {
      if (resumingRef.current) return;
      resumingRef.current = true;
      try {
        setResumeStatus({ kind: "opening" });
        // ADR-0056 / issue #76: resume-progress is a global Tauri broadcast keyed
        // by session_id. The listener registers BEFORE createSession mints the
        // id, so targetSid starts null and is assigned the instant the id lands;
        // every event is then filtered to the session THIS resume opened. An event
        // for a different session (a concurrent resume path, or a stray broadcast)
        // is dropped before it can move our status indicator. #83 R5: this filter
        // is the multi-session seam -- without it a sibling resume's Source/Replay
        // ticks would hijack this opener's progress strip.
        let targetSid: string | null = null;
        const unlisten = await onResumeProgress((ev) => {
          // Defensive try/catch: this callback runs on the Tauri event loop's
          // microtask, so a throw escapes PAST openPersisted's try/catch --
          // it surfaces as an unhandled rejection, busy sticks true (soft-lock),
          // and the listener leaks. Log and bail; the outer flow still clears
          // resumeStatus when openRecipe resolves/rejects. #83 R5: the targetSid
          // filter below is the multi-session isolation seam (issue #203).
          try {
            if (ev.session_id !== targetSid) return;
            const { event } = ev;
            if ("Source" in event) {
              setResumeStatus({
                kind: "source",
                index: event.Source.index,
                total: event.Source.total,
                name: event.Source.reference_name,
              });
            } else if ("Replay" in event) {
              setResumeStatus({
                kind: "replay",
                index: event.Replay.index,
                total: event.Replay.total,
                name: event.Replay.reference_name,
              });
            }
          } catch (e) {
            log.error("onResumeProgress", "listener threw", fmtError(e, intl));
          }
        });
        try {
          // createSession mints a new session + binds an empty recipe at
          // sessions/{new_uuid}/recipe.json. The resume target is the EXISTING
          // file at `path` (a prior session's recipe.json), not the freshly-created empty
          // one — so openRecipe replays `path` into the minted sid and the open-set
          // entry binds `path` too (the sidebar's already-open lookup keys on it).
          const { session_id: sid } = await createSession();
          targetSid = sid;
          await openRecipe(sid, path);
          await queryClient.invalidateQueries({ queryKey: ["session", sid] });
          registerOpen({
            sid,
            name,
            path,
            pendingIngestPaths: [],
            pendingDirectories: [],
            pendingQuestion: null,
            pendingSkillInvocations: [],
          });
          // Open-is-unarchive (ADR-0127 Decision 4): resuming an archived recipe
          // removed its sidecar key server-side -- a metadata change no open-set
          // merge mirrors, so the persisted list re-scans to land the row back
          // in the main list (#1403). Local IPC, millisecond round trip.
          refreshSessions();
          setResumeStatus({ kind: "idle" });
        } catch (e) {
          // C2: if createSession succeeded but openRecipe failed, the just-minted
          // session is persisted on disk (ADR-0089 auto-persist). Close it
          // best-effort so it does not linger as a ghost empty row in the
          // sidebar scan. The close IPC itself may fail (the session may have
          // been partially created); suppress that — the error toast is already
          // surfaced via setShellError.
          if (targetSid) {
            void closeSession(targetSid).catch(() => {});
            refreshSessions();
          }
          setShellError(toAppError(e, intl, "shell"));
          setResumeStatus({ kind: "idle" });
        } finally {
          void unlisten();
        }
      } finally {
        resumingRef.current = false;
      }
    },
    [intl, queryClient, registerOpen, setShellError, refreshSessions],
  );

  // The sidebar-facing open: idempotent -- an already-open path just
  // activates. Callers that JUST closed the path (the conflict Reload leg)
  // must use `reopenPersisted` instead: this shortcut's closure state is
  // stale by construction across an awaited close.
  const openPersisted = useCallback(
    async (path: string, name: string) => {
      const existing = openSessions.find((s) => s.path === path);
      if (existing) {
        apply((prev) => ({ sessions: prev.sessions, activeId: existing.sid }));
        return;
      }
      return reopenPersisted(path, name);
    },
    [openSessions, apply, reopenPersisted],
  );

  // Synchronous UI teardown for an open session: drop the cache + open-set
  // entry + active id. Shared by closeOpen (ADR-0055, runs BEFORE the
  // background close fires) and deletePersisted (ADR-0063, runs AFTER the
  // wait-release variant resolves). Issue #205: the session filter + the
  // active-id fallback are now ONE pure transition through `apply` -- the old
  // shape read `next` out of an updater closure and ran a second setState for
  // the active id, nesting a setter inside another's updater (a React purity
  // violation: updaters may double-fire in StrictMode / concurrent mode).
  // Keeping the stale sid as activeId when the removed sid was active lets
  // `apply`'s reconciler pick the fallback (first remaining session, then
  // null). Explicitly setting null would now be respected as ADR-0092
  // empty-state navigation instead of triggering the fallback.
  const unmountOpen = useCallback(
    (sid: string): void => {
      queryClient.removeQueries({ queryKey: ["session", sid] });
      clearLiveStats(sid);
      apply((prev) => {
        const sessions = prev.sessions.filter((s) => s.sid !== sid);
        // Keep the stale sid as activeId so apply's reconciler picks the
        // fallback (first remaining session, then null). Explicitly setting
        // null would now be respected as ADR-0092 empty-state navigation
        // instead of triggering the fallback.
        const activeId = prev.activeId;
        return { sessions, activeId };
      });
    },
    [queryClient, apply],
  );

  // Close an open session (ADR-0055/0060). The user's view must disappear with
  // ZERO wait even when a turn is in-flight: unmount the pane SYNCHRONOUSLY,
  // THEN fire closeSession in the background. closeSession (cancel + mark
  // closing + drop the handle) returns immediately on the backend too -- it
  // does NOT wait for an in-flight ask; the ask's post-turn check sees closing
  // and discards (no thread append, no recipe entry). The orphan ask promise
  // resolves against an absent cache (TanStack setQueryData on a removed key
  // is a no-op) and the turn-progress listener cleanup runs in the pane's
  // unmount effect. The recipe.json stays on disk and remains in the sidebar
  // (re-openable). NOT delete -- the delete path uses the wait-release variant
  // (see deletePersisted), not this fire-and-forget close.
  //
  // ADR-0089 Decision 6: an empty session (no turns, no sources, no skills)
  // gets its per-session directory deleted by the backend on close. The return
  // value is `true` when that cleanup happened -- in that case, the sidebar's
  // persisted session list is stale (the entry is gone from disk) and needs a
  // refresh so the "新会话" entry disappears.
  const closeOpen = useCallback(
    (sid: string): Promise<void> => {
      unmountOpen(sid);
      // ADR-0055: the UI is already gone; cancel + mark closing only reaches
      // backend bookkeeping. The promise is RETURNED, not awaited here --
      // fire-cancel-don't-wait. Best-effort: NotFound is the expected idempotent
      // path (already dropped); other failures log to devtools so IPC/panic
      // stay observable. NOT a user toast -- pane is gone.
      return closeSession(sid)
        .then((cleanedUp: boolean) => {
          if (cleanedUp) refreshSessions();
        })
        .catch((e: unknown) => {
          // ADR-0055: the UI is already gone, so neither branch is a user toast.
          // Split by SessionError kind. NotFound is the expected idempotent path
          // (the session already dropped -- a double-close, or a close racing a
          // delete's wait-release); debug-level only. Everything else -- panic,
          // lock poison, IPC contract break, canonical single-writer leak -- is a
          // real failure that log.error keeps observable in devtools, so the cause
          // of a later deletePersisted try_acquire gate miss stays diagnosable. The
          // raw kind is logged so a non-SessionError panic (kind "unknown") is
          // distinguishable from a typed SessionError::Engine (issue #203).
          if (
            typeof e === "object" &&
            e !== null &&
            "kind" in e &&
            e.kind === "NotFound"
          ) {
            log.debug(
              "closeSession",
              "background close: session already gone",
              sid,
            );
            return;
          }
          const kind =
            typeof e === "object" && e !== null && "kind" in e
              ? String(e.kind)
              : "unknown";
          log.error(
            "closeSession",
            "background close failed",
            sid,
            kind,
            fmtError(e, intl),
            errorDetail(e),
          );
        });
    },
    [intl, unmountOpen, refreshSessions],
  );

  // Narrow open-set write for the file-ops species (#1155): the one in-memory
  // name-update move -- renameEntry's landed name and syncSessionName's
  // auto-name both funnel here, so the species never needs broader open-set
  // mutation rights.
  const patchOpenName = useCallback(
    (sid: string, name: string) => {
      mapSessions((sessions) =>
        sessions.map((s) => (s.sid === sid ? { ...s, name } : s)),
      );
    },
    [mapSessions],
  );

  // Issue #1715: the conflict "Save As New" resolution moved the open
  // session's backing file. In-memory the open-set row re-points at the new
  // path (the already-open lookup + reload addressing key on it); on disk the
  // persisted list re-scans so the new recipe.json shows up in the sidebar.
  const rebindEntryPath = useCallback(
    (sid: string, newPath: string) => {
      mapSessions((sessions) =>
        sessions.map((s) => (s.sid === sid ? { ...s, path: newPath } : s)),
      );
      refreshSessions();
    },
    [mapSessions, refreshSessions],
  );

  // Issue #1353 (ADR-0089 Decision 4 calibrated): mount-once listener for
  // the backend's turn-start auto-name push (the same long-lived posture as
  // the pane's turn-progress listener, ADR-0059 C-4 -- mount listen once,
  // unmount unlisten). The event fires when a session's first question is
  // accepted, before the turn settles, so the sidebar row + session header
  // read the new name immediately. patchOpenName is the same narrow
  // in-memory name-write renameEntry / syncSessionName funnel through; no
  // refreshSessions here -- the persisted display_name correction stays
  // with the terminal-state chain (syncSessionName, unchanged).
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    void onSessionNamed((ev) => {
      if (!active) return;
      patchOpenName(ev.session_id, ev.name);
    }).then((un) => {
      // Unmount raced the listen resolution: unlisten immediately so the
      // orphan callback cannot fire setters post-unmount.
      if (!active) {
        un();
        return;
      }
      unlisten = un;
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [patchOpenName]);

  // Nested facade (#1155): the file-ops species destructures here; its
  // members ride the return below.
  const {
    deletePersisted,
    setPinned,
    setArchived,
    renameEntry,
    syncSessionName,
    persistenceBusy,
    closeOpenAndWait,
  } = useSessionFileOps({
    intl,
    refreshSessions,
    setShellError,
    unmountOpen,
    patchOpenName,
  });

  const busy = persistenceBusy || resumeStatus.kind !== "idle";

  // Drag-over hint state (ADR-0157): enter/leave drive the one-line
  // "release to add" hint; drop and leave clear it. Plain boolean -- no
  // counting of concurrent drags (the OS delivers one hover stream at a
  // time).
  const [dragOver, setDragOver] = useState(false);

  // Busy-gated webview drop listener (#204): torn down while a resume or a
  // persistence wait holds `busy`, re-bound once it clears. Declared after
  // the file-ops composition because `busy` reads the species'
  // persistenceBusy. ADR-0157: every drop forwards ALL paths to the shell's
  // staging router (onDropPaths) -- no hit-test, no direct mint (the
  // retired drop-to-create route), no first-path-only truncation.
  useEffect(() => {
    if (busy) return;
    const app = getCurrentWebviewWindow();
    const unlisten = app.onDragDropEvent((event) => {
      if (event.payload.type === "enter") {
        setDragOver(true);
      } else if (event.payload.type === "leave") {
        setDragOver(false);
      } else if (event.payload.type === "drop" && event.payload.paths.length > 0) {
        setDragOver(false);
        onDropPaths(event.payload.paths);
      }
    });
    return () => {
      // Clear the hint on teardown: the leave event that would end a drag
      // can be lost when busy tears the listener down mid-drag (a resume or
      // a persistence wait starting while files hover) -- without this the
      // hint pill would stick until the next drag.
      setDragOver(false);
      void unlisten.then((u) => u());
    };
  }, [busy, onDropPaths]);

  return {
    openSessions,
    activeSessionId,
    activateSession,
    goToEmptyState,
    busy,
    resumeStatus,
    createSessionWithQuestion,
    openPersisted,
    reopenPersisted,
    dragOver,
    clearPendingIngest,
    clearPendingQuestion,
    closeOpen,
    deletePersisted,
    closeOpenAndWait,
    setPinned,
    setArchived,
    renameEntry,
    rebindEntryPath,
    syncSessionName,
  };
}
