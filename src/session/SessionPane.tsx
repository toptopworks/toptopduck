import { useCallback, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { ArrowDown, Plus, X } from "lucide-react";
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from "../components/ui/context-menu";
import { useIntl, FormattedMessage } from "react-intl";
import { save as saveDialog } from "@tauri-apps/plugin-dialog";
import { useQueryClient } from "@tanstack/react-query";
import { fmtError, errorDetail } from "../lib/error-presentation";
import { log } from "../lib/log";
import { getApprovalParamValues } from "../api";
import { RightSidebarToggle } from "../shell/RightSidebarToggle";
import { RightSidebarFullwidthToggle } from "../shell/RightSidebarFullwidthToggle";
import { SessionHeaderMenu } from "./SessionHeaderMenu";
import { useRailFollow } from "./useRailFollow";
import { useSelectionSurface } from "./useSelectionSurface";
import { useSessionState } from "./useSessionState";
import { useComposerQueue, type VerdictThunk } from "./useComposerQueue";
import { consumePendingPayload, runCommitChain } from "./pendingPayload";
import type { ComposerSessionFields } from "./useComposerState";
import type { ApprovalEntry, UseApprovalEvents } from "./useApprovalEvents";
import type { ApprovalResponse } from "../types/approval";
import { ErrorBanner } from "../components/common/ErrorBanner";
import { ErrorBoundary } from "../components/common/ErrorBoundary";
import { DatasetDetail } from "../components/dataset/DatasetDetail";
import { GuidedLoadDialog } from "../components/dataset/GuidedLoadDialog";
import { ArtifactView } from "../components/thread/ArtifactView";
import { ResultView, type ResultViewMode } from "../components/thread/ResultView";
import { SelectionToolbar } from "../components/thread/SelectionToolbar";
import { TechnicalDetailsFold } from "../components/common/TechnicalDetailsFold";
import { Thread } from "../components/thread/Thread";
import { Alert, AlertDescription, AlertTitle } from "../components/ui/alert";
import { Button } from "../components/ui/button";
import { toast } from "../components/ui/use-toast";
import { useWorkingSet, type ReplaceFlightInfo, type ReplaceProgress, type UseWorkingSetSurfaces } from "./useWorkingSet";
import { useArtifactAutoOpen } from "./useArtifactAutoOpen";
import { cn } from "@/lib/utils";
import type { DatasetDescriptor } from "../types/dataset";
import {
  INITIAL_TAB_GROUP,
  START_RIGHT_SIDEBAR_TAB,
  closeOtherTabs,
  closeRightTabs,
  closeTab,
  deriveRightSidebarContent,
  dragDropIndex,
  moveTab,
  openTab,
  pruneTabs,
  resultDisplayName,
  stripRevealDelta,
  STRIP_FADE_PX,
  tabKey,
  tabResolves,
  tabTitle,
  type RightSidebarContent,
  type RightSidebarTabGroup,
  type RightSidebarTabId,
  type ViewedResult,
} from "./workspace";
import { RightSidebarStart } from "./RightSidebarStart";
import { VizStageView } from "../components/viz/VizStageView";
import { artifactKeys, sessionKeys } from "./queryKeys";
import { useSkillsRegistry } from "../skills/registry";

// The per-session pane (ADR-0051/0092). One `<SessionPane key={sid} sessionId={sid} />`
// owns ALL of a session's server state (via useSessionState -> TanStack Query)
// and client UI state (viewedResult / loading / dialogs).
// The shell (<App>) places this as the right grid block (rail + right sidebar);
// the session sidebar is a separate, full-height column (R1).
//
// ADR-0092: QuestionBar moved to the shell level. SessionPane no longer owns
// the bar or its composer controls. It reports its bar-relevant fields
// (loading / queued / handleAsk / handleCancel / handleIngestFiles)
// upward via onComposerFields so the shell-level bar can read them for the
// active session.
// Pending payloads from a cold-start submit (#500) are consumed on mount by
// consumePendingPayload (pendingPayload.ts) -- the ordering contract and its
// history live in that module header.

interface SessionPaneProps {
  sessionId: string;
  /** ADR-0051 keep-alive: whether THIS pane's layer is the active/visible one
   *  (App's session-pane-layer stack keeps open panes mounted but
   *  display:none when inactive). The follow hook keys its posture-preserving
   *  session-switch re-alignment on the false -> true transition and never
   *  writes scroll geometry while hidden. */
  isActive: boolean;
  /** Pending data-file paths routed to this session's ingest (#81 A1;
   *  issue #205; #500; ADR-0157). One route sets it now: a cold-start
   *  submit carries its staged files onto the minted session (ingested once
   *  on mount through the commit chain). Empty once consumed or for
   *  sessions opened by any other action. */
  pendingIngestPaths: string[];
  /** The staged directories riding the same mint (ADR-0157): the commit
   *  chain's leading leg, consumed BEFORE pendingIngestPaths. Cleared by
   *  the same onIngestConsumed. */
  pendingDirectories: string[];
  /** Shell callback after the pending ingest is kicked off, so OpenSession is
   *  cleared and a remount cannot re-ingest (#81 A1). */
  onIngestConsumed: () => void;
  /** ADR-0092: a pending question from the shell-level cold-start bar. Set
   *  when the user submits from the centered bar with no active session; the
   *  shell creates a session carrying the question, and the pane holds it
   *  into the composer queue slot (#1500), whose settle auto-sends it once
   *  the pending ingest fully loads (seeding it back on a halt). null once
   *  consumed or for sessions opened by any other action. */
  pendingQuestion: string | null;
  /** The skill names staged on the cold-start bar beside the pending
   *  question (ADR-0119: the first ask's user invocations). Consumed in the
   *  same one-shot effect; cleared by onQuestionConsumed. */
  pendingSkillInvocations: string[];
  /** ADR-0092: shell callback after the pane takes the pending question
   *  into the queue slot, so the OpenSession entry is cleared and a remount
   *  cannot re-fire. */
  onQuestionConsumed: () => void;
  /** #500: hand a held-back pending question back into the bar draft. Fires
   *  when the pending ingest batch halts (NeedsGuidance / Error): the
   *  auto-ask is suppressed so the question is seeded into THIS session's
   *  draft and stays visible + submittable once the guidance / error is
   *  resolved — a failed ingest must never lose the question. */
  onSeedDraft: (sessionId: string, value: string) => void;
  /** Review Important 1 (#991): the ingest-abort branch's invocations
   *  re-seed -- the staged names go back into the session's composer
   *  staging, so a resubmit carries the pick + question pair whole. */
  onSeedInvocations: (sessionId: string, names: string[]) => void;
  /** The directory-leg failure's data seed-back (ADR-0157): the failed and
   *  un-attempted directories AND the un-started files return to the
   *  session's composer staging (merge-unique; succeeded directories stay
   *  consumed), so a resubmit carries the remaining intent. The seed-prop
   *  precedent -- identity-stable, sid-addressed. */
  onSeedData: (
    sessionId: string,
    directories: readonly string[],
    files: readonly string[],
  ) => void;
  /** Stage a selection-surface quote onto this session's composer staging
   *  (#1573): the toolbar's quote action appends to the per-session list the
   *  shell bar displays as chips and materializes at submit. The seed-prop
   *  precedent -- identity-stable, sid-addressed. */
  onStageQuote: (sessionId: string, text: string) => void;
  /** ADR-0092: lifts this session's bar-relevant fields (loading / queued /
   *  handleAsk / handleCancel / handleIngestFiles) to the
   *  shell-level bar. Called via useEffect whenever the fields change. */
  onComposerFields: (sessionId: string, fields: ComposerSessionFields) => void;
  /** ADR-0092: drop this session's bar-fields entry on unmount (close / delete
   *  / error-boundary replacement). A dedicated callback replaces the prior
   *  sentinel-reference dispatch so the removal intent is explicit. */
  onComposerFieldsUnmount: (sessionId: string) => void;
  /** Display name for THIS session's header. The shell owns the open-session
   *  set; each SessionPane receives its own name rather than reaching into
   *  global active-session state (ADR-0060). */
  sessionName: string;
  /** ADR-0089 Decision 4: the shell syncs the auto-generated session name
   *  (from the first terminal turn) into the sidebar + header. Called once
   *  after the session's first turn settles with this pane's sessionId. The
   *  sid-taking shape lets the shell pass a useCallback-stable handler -- an
   *  inline per-session arrow would rebuild handleAskWithAutoName on every
   *  App render, and the composer registry's identity contract compares
   *  reported handlers by reference (see composerRegistry.ts). */
  onFirstTurnSettled: (sessionId: string) => void;
  /** The app-level approval channel (ADR-0083, issue #297): the pane reads
   *  its own session's entries (merged into the live trace by useTurnFlow)
   *  and binds the respond + settled-clear callbacks to its sessionId. */
  approvalEvents: UseApprovalEvents;
  /** ADR-0093 (issue #512): the bound `recipe.json` path for session-level
   *  management actions (rename / delete). Always non-null since
   *  ADR-0089: createSession binds immediately. */
  recipePath: string;
  /** ADR-0093 (issue #512): shell callback to rename this session's entry. */
  onRename: (sessionId: string, recipePath: string, newName: string) => void;
  /** ADR-0093 (issue #512): shell callback to close this session (fires
   *  cancel + approval cleanup + draft drop). */
  onClose: (sessionId: string) => void;
  /** ADR-0093 (issue #512): shell callback to permanently delete this
   *  session. Receives the recipe.json path + runtime sid. */
  onDelete: (recipePath: string, sessionId: string) => void;
  /** Issue #1629: report this session's turn-running state (the turn domain's
   *  `turnLoading`) to the shell, whose sidebar runningSids set drives the
   *  row's running dot + the close/delete running guards. The sid-taking
   *  shape mirrors onFirstTurnSettled: the shell passes a useCallback-stable
   *  handler, so this effect re-fires only on the flag's own flips. The
   *  cleanup reports false, so a close / unmount mid-turn cannot strand the
   *  row lit. */
  onTurnRunningChange: (sessionId: string, running: boolean) => void;
  /** Issue #1715 (ADR-0035 D3): shell callback for the conflict decision's
   *  "Reload" leg -- close this session (releasing the single-writer key)
   *  and reopen the recipe.json at the conflict's path, adopting the
   *  on-disk (externally edited) state. Receives the conflict's path. */
  onReloadConflict: (recipePath: string) => void;
  /** Issue #1715 (ADR-0035 D3): shell callback after a conflict "Save As
   *  New" resolution landed -- the open-set entry re-points at the new
   *  path. Receives the new recipe.json path. */
  onRecipeRebound: (newRecipePath: string) => void;
  /** Shell-wide busy gate: disables the header menu trigger during
   *  persistence / resume operations (ADR-0093, matching the sidebar's
   *  disabled={busy} contract). */
  disabled?: boolean;
}

// A frozen empty slice so a session with no approvals keeps a referentially
// stable prop for useSessionState / useTurnFlow (no every-render fresh []).
const NO_APPROVALS: ApprovalEntry[] = [];

// The right-sidebar tab identities + the tab-group operations (ADR-0155,
// calibrated by #1689 and #1693) live in workspace.ts next to the content
// derivations; the pane is a thin caller.

// #1323 edge-docked scroll containers: both postures break the tabpanel out
// of the right-sidebar-body's p-4 (the host flex column is not a scroll
// container, so nothing enters a scrollable overflow region) so the
// scrollbars dock to the right-sidebar edges; the breathing-room padding rides
// the panel itself -- padding sits inside the scrollbar.
/** The scrolling posture, broken out on all four sides -- all four, or the
 * panel's pt stacks on the host's for a doubled 32px. */
const EDGE_DOCKED_SCROLL_CLASS = "-m-4 overflow-y-auto p-4";

/** The file stage posture (the report pane): the panel retires as
 * a scroll container -- a breakout inside a scroll container enters its
 * scrollable overflow region (margins don't shrink it), so the panel would
 * grow scrollbars that re-indent the very edges the breakout opened. The
 * stage scrolls internally instead (ArtifactView's body / the iframe
 * documents; md re-wraps its own padding). The top stays in the flow
 * padding, or the stage header's border-b sits flush on the tab strip's. */
const FILE_STAGE_CLASS = "-mx-4 -mb-4 overflow-hidden";

/** Pointer travel that promotes a chip press into a drag (#1698); under it
 * the release is an ordinary click. */
const DRAG_THRESHOLD_PX = 4;

/** The drop caret's inset from the strip viewport's edges (#1698): the 2px
 * hair clamps to stay fully visible when a targeted gap sits outside the
 * clip -- a strip a few px narrower than its content buries the last gap
 * exactly at the viewport edge. */
const CARET_INSET_PX = 2;

export function SessionPane({ sessionId, isActive, pendingIngestPaths, pendingDirectories, onIngestConsumed, pendingQuestion, pendingSkillInvocations, onQuestionConsumed, onSeedDraft, onSeedInvocations, onSeedData, onStageQuote, onComposerFields, onComposerFieldsUnmount, sessionName, onFirstTurnSettled, approvalEvents, recipePath, onRename, onClose, onDelete, onTurnRunningChange, onReloadConflict, onRecipeRebound, disabled }: SessionPaneProps) {
  // This session's slice of the app-level approval map + the two stable
  // sessionId-bound callbacks (ADR-0056 addressing: the channel is global,
  // the pane acts on its own session only). The respond / clearSession
  // methods are destructured out first: they are useCallback-stable inside
  // useApprovalEvents, while the hook's return object is rebuilt every
  // render -- depending on the methods (not the object) keeps these two
  // callbacks identity-stable across renders (the same pattern useTurnFlow
  // uses for the viewed methods, issue #229).
  const { approvalsBySession, respond, settleSession } = approvalEvents;
  const sessionApprovals = approvalsBySession.get(sessionId) ?? NO_APPROVALS;
  const handleRespondApproval = useCallback(
    (requestId: string, response: ApprovalResponse) => respond(sessionId, requestId, response),
    [respond, sessionId],
  );
  // Issue #1009: the card's expand view pulls the FULL pre-truncation param
  // values through the pending-window command; the capped broadcast snapshot
  // stays the fallback when it rejects (answered / cancelled / IPC failure).
  const handleLoadApprovalParamValues = useCallback(
    (requestId: string) => getApprovalParamValues(sessionId, requestId),
    [sessionId],
  );
  const handleApprovalsSettled = useCallback(
    // Issue #1267: the turn-settle sweep -- nothing pending outlives its
    // turn, backstopping the backend's abandonment paths.
    () => settleSession(sessionId),
    [settleSession, sessionId],
  );
  // --- Right-sidebar tab group (#1689) -------------------------------------
  // The instance strip's state: the open list + the active pointer, plain
  // pane state. The pane is keyed + keep-alive per session, so the group is
  // session-scoped by construction -- a session switch shows the other
  // pane's group, switching back restores this one, and a restart remounts
  // onto start (never persisted). Declared above useSessionState because
  // the produced callback feeds it.
  const [tabGroup, setTabGroup] = useState<RightSidebarTabGroup>(INITIAL_TAB_GROUP);
  // A settled Materialized turn opens its result tab (open + jump, the
  // "view follows production" semantics translated to the instance strip).
  // Passed into useSessionState as onProduced; identity-stable so the
  // composer registry's handler comparison holds.
  const handleProduced = useCallback((referenceName: string) => {
    setTabGroup((g) => openTab(g, { kind: "result", referenceName }).group);
  }, []);
  // ADR-0159 D6: each result tab remembers its own table / lineage view. The
  // map is keyed by the result reference (the tab identity) and lives beside
  // the tab group, so it is session-scoped by the pane's keep-alive posture.
  const [resultViewModes, setResultViewModes] = useState<Record<string, ResultViewMode>>({});
  const handleResultViewMode = useCallback((referenceName: string, mode: ResultViewMode) => {
    setResultViewModes((modes) => ({ ...modes, [referenceName]: mode }));
  }, []);
  const s = useSessionState(
    sessionId,
    sessionApprovals,
    handleApprovalsSettled,
    onFirstTurnSettled,
    handleProduced,
  );
  // Issue #1629: mirror the turn domain's loading flag to the shell (the
  // sidebar's running dot + the close/delete running guards). The stable
  // sid-taking handler keeps this effect on the flag's own flips; the
  // cleanup reports false, so a close / unmount mid-turn cannot strand the
  // row lit.
  const turnRunning = s.turnLoading;
  useEffect(() => {
    onTurnRunningChange(sessionId, turnRunning);
    return () => onTurnRunningChange(sessionId, false);
  }, [onTurnRunningChange, sessionId, turnRunning]);
  // Issue #1500: the composer question's queue behind an in-flight ingest
  // batch. The tracked ingestMany is the ingest arming point -- one of two
  // (#1512): the manual "+" section (the shell-reported handleIngestFiles),
  // the working-set tab's add entry (issue #792), and the pendingPayload
  // consumption below all route through it, so a cold-start batch gates the
  // bar exactly like a manual one; the replace flight arms the same window
  // separately, through armReplace below. ADR-0157 adds the third arming
  // shape: the commit chain (runCommitChain) arms ONE window over
  // directories-then-files and its held question occupies the SAME slot
  // (hold below), so the session can never carry two pending questions and
  // the bar honestly shows the queued posture during the chain window. The
  // wrapped handleAsk is the fire for BOTH the bar and the ask-again sink
  // (issue #1503: a rail retry / banner rerun mid-batch enters the same
  // slot instead of silently parking on the backend session lock).
  // onSeedDraft / onSeedInvocations / onSeedData are useCallback-stable in
  // the shell (the #991 atomic-rollback channels + the directory-leg data
  // seed-back).
  const { queued, ingestMany, armWindow, handleAsk: queuedHandleAsk, hold } = useComposerQueue({
    sessionId,
    ingestMany: s.handleIngestMany,
    ask: s.handleAsk,
    onSeedDraft,
    onSeedInvocations,
    hasLiveTurn: s.hasLiveTurn,
  });
  // The start face's directory leg (#1708): the immediate face's twin of the
  // tracked ingestMany above. The ingest runs NOW (no staging, no commit
  // chain, no seed-back), but it arms the same queue window so a bar submit
  // during the directory IPC waits in the slot instead of racing the ingest
  // on the backend session lock. This face ignores the handler's return
  // value, but armWindow still consumes the verdict to settle the window: a
  // false verdict (Error route or IPC reject) seeds the held question back
  // instead of auto-sending it. The error banner owns the failure face
  // (ADR-0156).
  const handleIngestDirectory = s.handleIngestDirectory;
  const ingestDirectoryTracked = useCallback(
    (path: string) => {
      armWindow(() => handleIngestDirectory(path));
    },
    [armWindow, handleIngestDirectory],
  );
  // The commit chain's in-session entry (ADR-0157): the shell submit hands a
  // non-empty data staging + question here; runCommitChain arms ONE queue
  // window over directories-then-files and holds the question into the slot.
  // The raw (un-tracked) batch goes in -- the chain's armWindow owns the
  // window identity; a nested tracked arming would steal it. The directory
  // failure seeds the staging back through onSeedData (identity-stable in
  // the shell, the seed-prop precedent).
  const handleDataCommit = useCallback(
    (
      directories: readonly string[],
      files: readonly string[],
      question: string,
      invocations: string[],
    ): void => {
      runCommitChain({
        directories,
        files,
        question,
        invocations,
        ingestDirectories: s.handleIngestDirectory,
        ingestMany: s.handleIngestMany,
        armWindow,
        hold,
        onSeedData: (dirs, fs) => onSeedData(sessionId, dirs, fs),
      });
    },
    [armWindow, hold, onSeedData, sessionId, s.handleIngestDirectory, s.handleIngestMany],
  );
  // The replace window's arming + the rail's progress line (#1512): the
  // working-set seam hands the verdict thunk here at entry; armWindow mints
  // the progress stamp (ONE clock per flight, minted in the arming tick),
  // starts the flight, and arms the queue window (the replace holds the
  // backend session lock, so a question submitted mid-replace must queue,
  // not silently block on it). The handle's settled belongs to THIS flight
  // -- a newer window arming leaves it alone -- so the line clears at its
  // own settle with no identity gate; the queue's slot exit keeps the
  // newest-owner rule for itself.
  const [replaceProgress, setReplaceProgress] = useState<ReplaceProgress | null>(null);
  const armReplace = useCallback(
    (verdict: VerdictThunk, info: ReplaceFlightInfo) => {
      const handle = armWindow(verdict);
      setReplaceProgress({ ...info, startedAt: handle.startedAt });
      void handle.settled.then(() => setReplaceProgress(null));
    },
    [armWindow, setReplaceProgress],
  );
  const workingSetSurfaces: UseWorkingSetSurfaces = { ...s.mutationSurfaces, armReplace };
  // #1689: the working-set seam's new host (the master-detail tab retired).
  // The pick IS the active dataset tab: only one dataset tab is mounted at a
  // time (active-only mounting), so the live sample preview follows exactly
  // the visible detail; with no dataset tab active the pick idles null and
  // the resolution falls back to active ?? first -- the same fetch posture
  // the working-set tab always had. The start section's management actions
  // (rename / replace / delete) ride the same hook's handlers.
  const activeDatasetRef =
    tabGroup.active?.kind === "dataset" ? tabGroup.active.referenceName : null;
  const ws = useWorkingSet(sessionId, activeDatasetRef, workingSetSurfaces);
  // Issue #829: the rail's stick-to-bottom posture. Signals only -- the
  // settled count grows on appends, liveTurn's identity changes per streaming
  // event and per approval-channel update (and its null -> live transition
  // is the submit), and isActive's false -> true transition is the keep-alive
  // session switch (ADR-0051). The extent changes that reach no signal here
  // (the eased bar padding, the fold/unfold reflow) the hook observes itself
  // (#843).
  // isFollowing is the follow pill's render gate; scrollToBottom is its
  // click -- the landed write re-enters the follow (#1307).
  const { railRef, isFollowing, scrollToBottom } = useRailFollow({
    active: isActive,
    entryCount: s.thread.length,
    liveTurn: s.liveTurn,
  });
  const intl = useIntl();
  const persistDetail = s.persistError ? errorDetail(s.persistError) : null;
  const queryClient = useQueryClient();

  // Issue #1715 (ADR-0035 D3 "Save As New"): the native save dialog picks
  // the new path (seeded at the conflicted file's own path); a cancel is a plain
  // no-op, the conflict stays pending. Only a landed re-bind re-points the
  // shell's open-set entry -- a failed write keeps the old path addressing.
  const handleConflictSaveAsNew = useCallback(async (): Promise<void> => {
    const conflict = s.pendingConflict;
    if (!conflict) return;
    const target = await saveDialog({ defaultPath: conflict.path });
    if (!target) return;
    if (await s.handleConflictSaveAsNew(target)) {
      onRecipeRebound(target);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- s.handleConflictSaveAsNew is useCallback-stable inside useSessionState; s.pendingConflict is the decision data this closure must read fresh, and the whole `s` bundle rebuilds per render (depending on it would defeat the memo).
  }, [s.pendingConflict, s.handleConflictSaveAsNew, onRecipeRebound]);

  // ADR-0092: lift this session's bar-relevant fields to the shell-level bar
  // (the composer registry owns the registry and its identity contract --
  // see composerRegistry.ts; the reported handlers must stay
  // useCallback-stable).
  // The payload is the pane-side selection: the TURN-domain turnLoading,
  // NOT the union `loading` (turn OR mutation, ADR-0040) -- a dataset
  // mutation's in-flight window must not flip the bar's Ask/Stop button (the
  // reported flicker). rightSidebarCollapsed (bar-shaping, ADR-0083 fold)
  // changes on the fold toggle + the first-result rule's single expansion
  // (ADR-0155, #1724: the first materialized result landing opens a closed
  // panel once; ingest stays silent); the effect fires on those changes so
  // the shell's registry entry stays fresh for the active session.
  useEffect(() => {
    onComposerFields(sessionId, {
      loading: s.turnLoading,
      queued,
      handleAsk: queuedHandleAsk,
      handleCancel: s.handleCancel,
      handleIngestFiles: ingestMany,
      handleDataCommit,
      rightSidebarCollapsed: s.rightSidebarCollapsed,
      rightSidebarFullwidth: s.rightSidebarFullwidth,
    });
  }, [
    sessionId,
    s.turnLoading,
    queued,
    queuedHandleAsk,
    s.handleCancel,
    ingestMany,
    handleDataCommit,
    s.rightSidebarCollapsed,
    s.rightSidebarFullwidth,
    onComposerFields,
  ]);

  // ADR-0092: drop this session's bar-fields entry when the pane unmounts.
  // If the pane is replaced by the session-level error boundary (a render crash)
  // or removed on close/delete while a turn is mid-flight, the last-reported
  // `loading: true` would otherwise linger in the shell's composer-fields map —
  // the in-flight handleAsk's setTurnLoading(false) lands on an unmounted component
  // (a no-op), so nothing else clears it, and the shell bar would show a stuck
  // stop button for a session the user can no longer query. Unmount-only (empty
  // deps): the reporting effect above owns every in-life update.
  useEffect(() => {
    return () => {
      onComposerFieldsUnmount(sessionId);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- unmount-only: sessionId is constant (keyed component) + onComposerFieldsUnmount is useCallback-stable
  }, []);

  // ADR-0092 (#500) / ADR-0157: the pending payload consumption machine lives
  // in pendingPayload.ts (consumePendingPayload) and arms the same commit
  // chain the in-session submit uses (runCommitChain).
  const consumedPendingRef = useRef<string | null>(null);
  useEffect(() => {
    void consumePendingPayload({
      paths: pendingIngestPaths,
      directories: pendingDirectories,
      question: pendingQuestion,
      invocations: pendingSkillInvocations,
      consumedRef: consumedPendingRef,
      onIngestConsumed,
      onQuestionConsumed,
      ingestDirectories: s.handleIngestDirectory,
      ingestMany: s.handleIngestMany,
      armWindow,
      hold,
      onSeedData: (dirs, files) => onSeedData(sessionId, dirs, files),
      ask: s.handleAsk,
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- one-shot per payload key: s.handleIngestMany / s.handleIngestDirectory / armWindow / hold / s.handleAsk are stable inside useSessionState + useComposerQueue, the consumed callbacks are useCallback-stable in useShellSessions
  }, [pendingIngestPaths, pendingDirectories, pendingQuestion, pendingSkillInvocations, sessionId, onSeedDraft, onSeedInvocations, onSeedData]);

  // --- Right-sidebar instance strip (ADR-0155, #1689, #1693) ---------------
  // Every strip member is an openable, closable chip -- the start face
  // included (the guide model); the "+" pin beside the strip is the start
  // chip's entry. The strip derives what RENDERS per tab: labels from the
  // thread + the working set (tabTitle), the active result-shaped tab's
  // stage content (the per-tab ViewedResult mapping below), the dataset
  // tab's detail from the pane-hosted seam. A tab whose content no longer
  // resolves auto-closes (the prune effect below) -- renders never clamp
  // the pointer.
  const activeId = tabGroup.active ?? START_RIGHT_SIDEBAR_TAB;
  // The pointer can only be off-list while the list is empty, where the
  // start face shows as the fallback view; the tablist owns every open
  // tab, start included.
  const renderedTabs = tabGroup.open;
  const activeIdx = renderedTabs.findIndex((t) => tabKey(t) === tabKey(activeId));
  const tabBaseId = useId();
  const startLabel = intl.formatMessage({ id: "session.tab.start", defaultMessage: "Start" });
  // The start tab's slot and the start panel's label source: the chip while
  // it is open, the "+" pin during the empty-strip fallback (the chip's
  // index shifts, so the id derives from the pin when the chip is away).
  const startTabIndex = renderedTabs.findIndex((t) => t.kind === "start");
  const hasStartTab = startTabIndex >= 0;
  const startPanelLabelledBy =
    hasStartTab ? `${tabBaseId}-tab-${startTabIndex + 1}` : `${tabBaseId}-tab-add`;

  // The active tab's stage content (result / file / viz faces; the dataset
  // face renders from the seam, not this derivation).
  const activeContent = useMemo(() => {
    // Result-shaped active tab -> its ViewedResult view -> the stage
    // content; start and dataset tabs resolve outside this derivation.
    if (activeId.kind === "start" || activeId.kind === "dataset") return null;
    const viewed: ViewedResult =
      activeId.kind === "result"
        ? { kind: "result", referenceName: activeId.referenceName }
        : activeId.kind === "file"
          ? { kind: "file", path: activeId.path }
          : { kind: "viz", spec: activeId.spec };
    return deriveRightSidebarContent(s.thread, viewed, s.staleByReference);
  }, [activeId, s.thread, s.staleByReference]);

  // Manual open (or focus): every conversation / start entry composes its
  // tab move with the fold expansion -- the opened tab lands whether the
  // panel was folded or showing another tab. Same identity focuses in place
  // (openTab's dedupe); a rerun's fresh reference opens a new tab beside the
  // old one.
  const expandRightSidebar = s.expandRightSidebar;
  // The strip's DOM handles and the post-commit focus hand-off (the #1686
  // rule): only a focus inside the sidebar (or dropped to body by the very
  // unmount that closed the tab) hands off -- a focus elsewhere, the
  // composer mid-keystroke being the reachable case, keeps its caret.
  // Declared beside the tab group because the open helpers below hand
  // focus off after their commits.
  const rightSidebarRef = useRef<HTMLElement | null>(null);
  const tablistRef = useRef<HTMLDivElement | null>(null);
  const startButtonRef = useRef<HTMLButtonElement | null>(null);
  const headerToggleRef = useRef<HTMLButtonElement | null>(null);
  const focusLandedTab = useCallback((target: RightSidebarTabId | null) => {
    requestAnimationFrame(() => {
      const holder = rightSidebarRef.current;
      const current = document.activeElement;
      const focusLivedHere =
        current === document.body ||
        (holder !== null && current !== null && holder.contains(current));
      if (!focusLivedHere) return;
      if (target === null) {
        // The empty strip folds the panel the same tick the close lands
        // (the guide model's empty-column posture), so by the time this
        // frame runs the section usually carries inert -- the pin inside
        // it cannot take focus, and the landing is the header toggle, the
        // way back the fold names. The pin stays the landing whenever the
        // section is live (not inert), keeping the un-folded window's
        // contract honest. The attribute probe (not the IDL property)
        // keeps jsdom -- which does not reflect inert -- on the same
        // branch the browser takes.
        if (holder === null || !holder.hasAttribute("inert")) {
          startButtonRef.current?.focus();
          return;
        }
        headerToggleRef.current?.focus();
        return;
      }
      const list = tablistRef.current;
      if (list === null) return;
      const el = ([...list.children] as HTMLElement[]).find(
        (c) => c.getAttribute("aria-selected") === "true",
      );
      el?.focus();
    });
  }, []);
  const openInstance = useCallback(
    (id: RightSidebarTabId) => {
      setTabGroup((g) => openTab(g, id).group);
      expandRightSidebar();
      // The pin unmounts itself the moment the start tab joins the strip;
      // a keyboard activation would otherwise strand focus on body. The
      // #1686 guard keeps outside entries (the rail cards) untouched.
      focusLandedTab(id);
    },
    [expandRightSidebar, focusLandedTab],
  );
  // A pick INSIDE the start tab (the guide model's replace-and-close): the
  // picked tab replaces the start tab -- opened (or revealed), then the
  // start tab closes itself, so the strip shows the content alone and the
  // "+" pin returns for the way back to the index. The picked tab takes
  // the focus hand-off: its source row leaves the focusable tree with the
  // hidden (still-mounted) start panel, so focus drops to body and the
  // rAF lands on the chip that now holds the pointer.
  const openFromStart = useCallback(
    (id: RightSidebarTabId) => {
      setTabGroup((g) => {
        const moved = openTab(g, id);
        if (id.kind === "start") return moved.group;
        return closeTab(moved.group, START_RIGHT_SIDEBAR_TAB).group;
      });
      expandRightSidebar();
      focusLandedTab(id);
    },
    [expandRightSidebar, focusLandedTab],
  );
  const handleSelectResult = useCallback(
    (referenceName: string) => openInstance({ kind: "result", referenceName }),
    [openInstance],
  );
  const handleSelectFile = useCallback(
    (path: string) => openInstance({ kind: "file", path }),
    [openInstance],
  );
  const handleSelectViz = useCallback(
    (spec: string) => openInstance({ kind: "viz", spec }),
    [openInstance],
  );
  // #1689: the artifact auto-open one-shot (ADR-0124 Decision 3, #1724) -- a
  // delivered file opens its own tab and takes the active pointer; a
  // both-present turn keeps its result tab on the strip. Its resume
  // init-scan keeps a reopened session silent (#771 posture).
  // The delivery callback IS the file select entry (same open-or-focus).
  useArtifactAutoOpen(s.thread, handleSelectFile);

  // The strip's scroll fades plus the active-chip reveal, one observer:
  // which sides hold tabs scrolled out of view feeds the data attribute the
  // stylesheet's mask gradients consume, and the reveal keeps the active
  // chip fully in view -- the delta clears the fade band, so a revealed
  // chip is never half-faded under the edge.
  //
  // The reveal rides the RESIZE observer, not just the scroll listener: the
  // fullwidth flip (and the sidebar drag) re-widths the box while its
  // width transition animates -- a commit-time read would measure the
  // animation's first frame, so the observer keeps re-settling per frame
  // until the geometry settles. The strip's own free-scrolling is untouched
  // (a zero delta writes nothing, and a user scroll re-fires no observer).
  // The empty strip resolves no element -- the pin never scrolls. Geometry
  // reads are browser-only: jsdom's zero rects yield a zero delta, and
  // jsdom has no ResizeObserver at all.
  useEffect(() => {
    const box = tablistRef.current;
    if (box === null) return undefined;
    const apply = () => {
      const start = box.scrollLeft > 1;
      const end = box.scrollLeft + box.clientWidth < box.scrollWidth - 1;
      if (start && end) box.dataset.stripScroll = "start end";
      else if (start) box.dataset.stripScroll = "start";
      else if (end) box.dataset.stripScroll = "end";
      else delete box.dataset.stripScroll;
    };
    const reveal = () => {
      // Role-scoped like the drag stream's query: the drop caret span lives
      // in this strip while a drag holds, and a positional children index
      // would run one chip off.
      const chip = Array.from(box.querySelectorAll<HTMLElement>("[role='tab']"))[activeIdx];
      if (chip === undefined) return;
      const delta = stripRevealDelta(
        box.getBoundingClientRect(),
        chip.getBoundingClientRect(),
        STRIP_FADE_PX,
      );
      if (delta === 0) return;
      box.scrollLeft += delta;
    };
    apply();
    reveal();
    box.addEventListener("scroll", apply, { passive: true });
    const observer =
      typeof ResizeObserver === "undefined"
        ? undefined
        : new ResizeObserver(() => {
            apply();
            reveal();
          });
    observer?.observe(box);
    return () => {
      box.removeEventListener("scroll", apply);
      observer?.disconnect();
    };
  }, [tabGroup.open, activeIdx]);

  // Auto-close (GC / delete): a tab whose content no longer resolves (a
  // GC'd result, a deleted dataset) drops from the strip; the neighbor chain
  // (right -> left -> start) takes the pointer when the ACTIVE tab dies, and
  // focus follows it. Derive-during-render cannot express a removal, so
  // this is the one effect the tab group carries.
  useEffect(() => {
    // The truth-source gate (#1689 review): a cache reset (the region
    // retry) or an in-flight initial load reads the snapshots as the EMPTY
    // fallback -- pruning on that transient would wipe live tabs for a
    // cache state, not a real drop. Skip while the sources hold no data.
    if (!s.sourcesReady) return;
    const isDead = (id: RightSidebarTabId) => !tabResolves(s.thread, s.datasets, id);
    if (!tabGroup.open.some(isDead)) return;
    const t = pruneTabs(tabGroup, isDead);
    // External system -> state: the truth sources (thread / working set)
    // dropped a tab's content, so the group prunes to match -- a legitimate
    // one-shot sync, not derived churn (the retired R5 init's posture).
    // eslint-disable-next-line react-hooks/set-state-in-effect
    setTabGroup(t.group);
    focusLandedTab(t.focus);
  }, [tabGroup, s.thread, s.datasets, s.sourcesReady, focusLandedTab]);

  // Manual close (the strip's x): removal + the same neighbor-chain focus.
  // The strip never offers the sole start chip's close (the render guard on
  // the close span below), so the start face always has a chip or the pin
  // holding the entry.
  const handleCloseTab = useCallback(
    (id: RightSidebarTabId) => {
      const t = closeTab(tabGroup, id);
      setTabGroup(t.group);
      focusLandedTab(t.focus);
    },
    [tabGroup, focusLandedTab],
  );

  // The context menu's batch closes (#1698): the same removal + neighbor
  // focus contract as handleCloseTab, through the batch pure functions.
  // "Close other tabs" leaves exactly the anchor and the pointer lands on
  // it; "close to the right" keeps the left side and the pointer survives
  // or falls to the anchor.
  const handleCloseOtherTabs = useCallback(
    (id: RightSidebarTabId) => {
      const t = closeOtherTabs(tabGroup, id);
      setTabGroup(t.group);
      focusLandedTab(t.focus);
    },
    [tabGroup, focusLandedTab],
  );
  const handleCloseRightTabs = useCallback(
    (id: RightSidebarTabId) => {
      const t = closeRightTabs(tabGroup, id);
      setTabGroup(t.group);
      focusLandedTab(t.focus);
    },
    [tabGroup, focusLandedTab],
  );

  // --- Chip drag reorder (#1698) -------------------------------------------
  // Pointer-capture drag, no library: a fixed-width chip row moving within
  // one strip is a narrow gesture, and the drop geometry is a pure function
  // (dragDropIndex) with its own tests. The feedback model is the browser
  // tab canon: the carried chip fades while it travels, a drop caret (a
  // brand hair, absolutely positioned so the row never reflows) names the
  // target gap, and the reorder commits ONCE on release -- the chips
  // themselves never move mid-drag, which is what keeps the caret and the
  // rects stable.
  // Not handled: edge auto-scroll (the strip scrolls horizontally; with
  // instance-scale tab counts the drag never reaches the hidden sides -- add
  // a wheel-time edge nudge if a tab farm ever makes this reachable).
  const dragStateRef = useRef<{
    id: RightSidebarTabId;
    index: number;
    pointerId: number;
    startX: number;
    moved: boolean;
    dropIndex: number;
    lastCaretX: number | null;
  } | null>(null);
  // The rendered drag face -- the carried chip's key drives its faded
  // posture, the caret x rides the strip's content coordinates. State, not
  // a ref: the fade and the caret are render output. Written only when the
  // target slot (or the caret's own edge) changes, so the move stream
  // doesn't re-render per event.
  const [dragFace, setDragFace] = useState<{
    key: string;
    dropIndex: number;
    caretX: number;
  } | null>(null);
  // One-shot click suppressor: a drag that moved eats the click the browser
  // synthesizes on release, so the drag never doubles as an activation.
  const suppressChipClickRef = useRef(false);

  const handleChipPointerDown = useCallback((id: RightSidebarTabId, index: number, e: PointerEvent) => {
    if (e.button !== 0) return;
    // A fresh press disarms any standing suppression: a release whose
    // synthesized click can never reach a chip (a release on an open menu
    // item, a release after the chip unmounted) leaves the flag armed with
    // no consumer, and the next genuine press would pay for it.
    suppressChipClickRef.current = false;
    dragStateRef.current = { id, index, pointerId: e.pointerId, startX: e.clientX, moved: false, dropIndex: index, lastCaretX: null };
  }, []);

  // The cancel leg retires bookkeeping WITHOUT the commit and WITHOUT arming
  // the suppressor: a cancelled pointer never synthesizes a click, and a
  // standing flag would eat the user's next genuine press.
  const cancelChipDrag = useCallback(() => {
    dragStateRef.current = null;
    setDragFace(null);
  }, []);

  // The move stream rides the tablist (events bubble from the chips; the
  // capture taken on the dragged chip keeps the stream alive when the
  // pointer outruns the row). Optional-chained capture: jsdom has no
  // implementation, and tests drive the gesture through the handler contract.
  const handleStripPointerMove = useCallback((e: PointerEvent<HTMLDivElement>) => {
    const st = dragStateRef.current;
    if (!st || st.pointerId !== e.pointerId) return;
    // A buttonless move means the terminal up was lost to this strip (the
    // capture died with an unmounted chip, or was never taken): retire the
    // drag instead of letting a later hover drive a phantom caret.
    if (e.buttons === 0) {
      cancelChipDrag();
      return;
    }
    // Membership can shift under a held pointer (a prune, an auto-open), so
    // the dragged tab's slot is re-read from the group every move -- a tab
    // that no longer resolves cancels the drag rather than indexing stale
    // rects.
    const slot = tabGroup.open.findIndex((t) => tabKey(t) === tabKey(st.id));
    if (slot === -1) {
      cancelChipDrag();
      return;
    }
    st.index = slot;
    if (!st.moved) {
      if (Math.abs(e.clientX - st.startX) < DRAG_THRESHOLD_PX) return;
      st.moved = true;
      const el = tablistRef.current?.querySelectorAll<HTMLElement>("[role='tab']")[slot];
      el?.setPointerCapture?.(st.pointerId);
    }
    const strip = tablistRef.current;
    if (!strip) return;
    // The row is frozen mid-drag (nothing commits until release), but a
    // prune or an auto-open can still land under the pointer -- re-read the
    // rects per event and let the caret follow. The query is role-scoped:
    // the caret span itself lives in the strip and must stay out of the
    // slot math.
    const rects = Array.from(strip.querySelectorAll<HTMLElement>("[role='tab']")).map(
      (c) => c.getBoundingClientRect(),
    );
    const toIndex = dragDropIndex(rects, slot, e.clientX);
    // The caret sits at the gap the release would open, and it draws on
    // EVERY targeted gap -- the end gaps included (dragging past the head
    // or the tail still shows where the chip would land), and the chip's
    // own slot too, split by the pointer's side of the chip's midpoint: the
    // feedback is constant, "the caret is where the pointer is". Content
    // coordinates (viewport delta + scrollLeft) keep the
    // absolutely-positioned caret aligned inside the scrolling strip.
    const mid = (rects[slot].left + rects[slot].right) / 2;
    const gapX =
      toIndex < slot ? rects[toIndex].left
        : toIndex > slot ? rects[toIndex].right
          : e.clientX < mid ? rects[slot].left : rects[slot].right;
    // The gap's content x clamps INTO the viewport: a strip a few pixels
    // narrower than its content puts the last gap outside the clip, and an
    // unclamped caret dies exactly there (the CDP probe caught it: caret at
    // x=304, viewport 301). The clamp is display-only -- the drop slot the
    // release commits is still the gap's own.
    const caretX = Math.min(
      Math.max(gapX - strip.getBoundingClientRect().left + strip.scrollLeft, strip.scrollLeft),
      strip.scrollLeft + strip.clientWidth - CARET_INSET_PX,
    );
    if (toIndex === st.dropIndex && caretX === st.lastCaretX) return;
    st.dropIndex = toIndex;
    st.lastCaretX = caretX;
    setDragFace({ key: tabKey(st.id), dropIndex: toIndex, caretX });
  }, [tabGroup, cancelChipDrag]);

  // The commit leg: the reorder lands ONCE here -- the drag's whole preview
  // was caret-only. The capture releases implicitly on pointer up / cancel
  // (the spec's implicit-release rule); this retires the bookkeeping, arms
  // the click suppressor for the synthesized click, and commits. The
  // pointerid check mirrors the move stream's: a second pointer's release
  // on the strip must not end the first pointer's drag.
  const endChipDrag = useCallback((e: PointerEvent<HTMLDivElement>) => {
    const st = dragStateRef.current;
    if (!st || st.pointerId !== e.pointerId) return;
    dragStateRef.current = null;
    setDragFace(null);
    if (!st.moved) return;
    suppressChipClickRef.current = true;
    // The sentinel is a cross-unit coincidence, not an identity: dropIndex
    // counts gaps in the list WITHOUT the dragged tab, index is its item
    // slot -- hovering the chip's own slot makes them coincide, which is
    // the no-op case moveTab folds back to.
    if (st.dropIndex !== st.index) {
      setTabGroup((g) => moveTab(g, st.id, st.dropIndex));
    }
  }, []);

  // The cancel leg's DOM entry: the same pointerid guard as the commit leg
  // (an unrelated pointercancel must not retire a live drag).
  const handleStripPointerCancel = useCallback((e: PointerEvent<HTMLDivElement>) => {
    const st = dragStateRef.current;
    if (!st || st.pointerId !== e.pointerId) return;
    cancelChipDrag();
  }, [cancelChipDrag]);

  // The strip-empty fold (the guide model's empty-column posture, #1693):
  // closing the last CONTENT chip -- by hand or through the prune's
  // auto-close -- leaves the panel nothing to show, so it folds. The start
  // chip never empties the strip (its sole-tab close is withheld). The way
  // back is the header toggle, which lands on the start face. The fold
  // rides the TRANSITION (held open -> empty): an expand that lands on an
  // empty strip must not be folded back the same tick, so a standing
  // emptiness never folds -- only the departure does. (Defensive only since
  // #1724: every auto-expand opens its tab first, so no live landing
  // produces the empty-strip expand anymore.)
  const rightSidebarCollapsed = s.rightSidebarCollapsed;
  const collapseRightSidebar = s.collapseRightSidebar;
  const prevOpenCount = useRef(tabGroup.open.length);
  useEffect(() => {
    const count = tabGroup.open.length;
    const departed = !rightSidebarCollapsed && count === 0 && prevOpenCount.current > 0;
    prevOpenCount.current = count;
    if (!departed) return;
    collapseRightSidebar();
  }, [tabGroup.open.length, rightSidebarCollapsed, collapseRightSidebar]);

  // The fold commit mirrors the inert spec's own focus removal: jsdom does
  // not reflect inert, so when the commit lands after the hand-off frame
  // (focusLandedTab's rAF probing the attribute before React has committed
  // the fold), the Start pin keeps focus inside the now-inert section with
  // nothing to carry it out. One check on the commit -- a no-op in real
  // browsers, where focus has already left the inert subtree.
  useEffect(() => {
    if (!rightSidebarCollapsed) return;
    const holder = rightSidebarRef.current;
    const current = document.activeElement;
    if (holder !== null && current !== null && holder.contains(current)) {
      headerToggleRef.current?.focus();
    }
  }, [rightSidebarCollapsed]);

  // Issue #760: the WAI-ARIA APG tabs contract over the DYNAMIC set (every
  // open tab, start included as a member): ArrowLeft/Right wrap around and
  // activate on move (selection follows focus); Home/End jump to the ends.
  // The pointer can only be off-list while the list is empty, where the
  // handler never fires (nothing to focus), so the wrap formulas cover
  // every reachable state. Roving tabindex -- only the active tab holds
  // tabIndex 0 -- is set in the JSX.
  function handleTabKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    // The tablist owns ONLY the tabs (the toggle cluster lives on a
    // sibling inside the same visual row), so the guard below is
    // belt-and-suspenders -- but a future child must not silently re-arm
    // the arrow-key hijack: the handler preventDefaults and steals focus
    // on every Arrow/Home/End press, which is correct for a tab and a
    // no-op violation on anything else.
    if (!(e.target instanceof HTMLElement) || e.target.closest("[role='tab']") === null) return;
    const len = renderedTabs.length;
    if (len === 0) return;
    let nextIdx: number | null = null;
    if (e.key === "ArrowRight") nextIdx = (activeIdx + 1) % len;
    else if (e.key === "ArrowLeft") nextIdx = (activeIdx - 1 + len) % len;
    else if (e.key === "Home") nextIdx = 0;
    else if (e.key === "End") nextIdx = len - 1;
    if (nextIdx === null) return;
    e.preventDefault();
    const next = renderedTabs[nextIdx];
    if (tabKey(next) !== tabKey(activeId)) {
      setTabGroup((g) => openTab(g, next).group);
    }
    // Focus rides the DOM position (the handler lives on the tablist, so
    // the next tab is not guaranteed to be the event target); the
    // scroll follows through the reveal effect above, riding the pointer
    // move this activation just made. Role-scoped like the drag stream's
    // query -- the caret span would shift a positional index.
    const el = Array.from(
      tablistRef.current?.querySelectorAll<HTMLElement>("[role='tab']") ?? [],
    )[nextIdx] ?? null;
    el?.focus();
  }

  // The toggle lives at two mutually-exclusive mount sites (header while
  // folded, tab-row cluster while expanded -- see the JSX); activating it
  // always unmounts the focused instance. Handing focus to the surviving
  // instance keeps a keyboard toggle in place (the pre-diff single mount
  // never dropped focus). The swap commits after the handler returns, so
  // the focus hand-off waits one frame for the new mount.
  const rightSidebarToggleRef = useRef<HTMLButtonElement | null>(null);
  function handleToggleRightSidebar() {
    // On the fold -> expand leg, the guide model seeds the default page
    // ONLY into an empty strip -- a column that folded empty re-expands
    // onto its current default page, while a strip holding tabs expands
    // onto exactly what it folded with, no fresh start chip. Folding
    // preserves the group for the keep-alive return either way.
    if (s.rightSidebarCollapsed) {
      setTabGroup((g) => (g.open.length === 0 ? openTab(g, START_RIGHT_SIDEBAR_TAB).group : g));
    }
    s.handleToggleRightSidebar();
    // s.rightSidebarCollapsed is the pre-toggle render value: folded means the
    // expansion just started, so the tab-row instance is the survivor.
    const survivor = s.rightSidebarCollapsed ? rightSidebarToggleRef : headerToggleRef;
    requestAnimationFrame(() => survivor.current?.focus());
  }

  // --- Selection surface (#1573) ------------------------------------------
  // The conversation column is the surface root: the gesture machine scopes
  // its selections to the caller-marked prose containers below it, and the
  // toolbar mounts inside the column (position:fixed, non-portal). The
  // pane's active posture gates the machine -- a session switch dismisses.
  const conversationRef = useRef<HTMLDivElement | null>(null);
  const selection = useSelectionSurface(conversationRef, isActive);
  const { active: selectionActive, toolbarRef, dismiss: dismissSelection, clearSelection } = selection;
  const handleQuoteSelection = useCallback(() => {
    const text = selectionActive?.text;
    if (text === undefined) return;
    onStageQuote(sessionId, text);
    dismissSelection();
    clearSelection();
  }, [selectionActive, onStageQuote, sessionId, dismissSelection, clearSelection]);
  const handleCopySelection = useCallback(() => {
    const text = selectionActive?.text;
    if (text === undefined) return;
    // Success: the toast announces, the toolbar leaves, the selection
    // clears. Failure: log + the toolbar stays put --
    // nothing was copied, so nothing may close.
    navigator.clipboard
      .writeText(text)
      .then(() => {
        toast({
          title: intl.formatMessage({
            id: "thread.selectionSurface.copied",
            defaultMessage: "Copied to clipboard",
          }),
        });
        dismissSelection();
        clearSelection();
      })
      .catch((e: unknown) => {
        log.warn("SessionPane", "selection copy failed", e);
      });
  }, [selectionActive, dismissSelection, clearSelection, intl]);

  // ADR-0058 L2 partition retry: each region's onReset RESETS its slice of the
  // session query cache so the boundary's error-clear remount renders fresh
  // data -- NOT the stale page that crashed it. invalidateQueries would leave
  // the cache in place and let useQuery hand the remounted children the same
  // throwing data via its stale-then-refetch render; removeQueries drops the
  // cache but does not refetch the still-mounted observers (the region
  // boundary never unmounts useSessionState, so nothing drives a re-read).
  // resetQueries both drops the data and actively refetches.
  // The epoch bump is the second half of the contract: the query observers
  // live OUTSIDE the region boundary, so their change notifications (batched
  // onto a macrotask by TanStack's notifyManager, the systemSetTimeoutZero
  // default) land AFTER the boundary's synchronous error-clear re-render --
  // which would mount the children back
  // onto the parent's LAST JSX snapshot (still the stale array) and re-throw
  // straight into the fallback, deadlocking the card. The bump pulls this
  // component into the same React batch as the boundary's setState, and the
  // batch re-renders top-down: useQuery's getSnapshot reads the reset query
  // synchronously (status pending -> thread/[]/datasets empty), so the fresh
  // boundary instance (key) mounts the children on the clean snapshot.
  // Both region keys deliberately ride the one shared epoch: any retry
  // remounts both regions (their local state resets with it, per ADR-0058's
  // region-local posture); a per-region epoch is the narrowing lever if that
  // cross-region loss ever matters. Do not remove the keys on green tests
  // alone -- the notify macrotask fires between the test's act and its
  // assertions, so jsdom cannot distinguish keyed from unkeyed (ADR-0058
  // calibration).
  const [regionRetryEpoch, setRegionRetryEpoch] = useState(0);
  const resetSessionCache = () => {
    void queryClient.resetQueries({ queryKey: sessionKeys.all(sessionId) });
    setRegionRetryEpoch((e) => e + 1);
  };

  // The artifact face's retry (issue #1212): drop the file's two per-path
  // cache entries so the remounted ArtifactView re-reads instead of
  // re-throwing against the stale throwing payload. removeQueries (not
  // resetQueries): the throwing text entry's observer rides the boundary's
  // children, already unmounted at retry; the exists entry just re-checks
  // (its rail-row observers sit outside and the fact is idempotent). The
  // artifact keys are process-global (outside the session prefix), so
  // resetSessionCache never touches them.
  const resetArtifactCache = (path: string) => {
    queryClient.removeQueries({ queryKey: artifactKeys.exists(path) });
    queryClient.removeQueries({ queryKey: artifactKeys.textFamily(path) });
  };

  // Issue #758: the ask-again sink -- the stale banner's rerun and the rail's
  // Failed/Cancelled retry buttons all funnel here, firing the held question
  // as a fresh turn. Never through the composer draft; the queue-aware
  // handleAsk (issue #1503) fires direct outside a batch and enters the
  // pending slot inside one -- the bar's queued axis carries the feedback
  // (the pre-#1503 direct fire silently parked on the backend session lock).
  // It catches its own failures internally (session error state), the
  // `.catch` is the same defensive log the pendingQuestion path uses.
  // queuedHandleAsk is useCallback-stable inside useComposerQueue (its ask
  // dep is useCallback-stable inside useSessionState, while the `s` return
  // object is rebuilt every render), so depending on the method keeps
  // handleAskAgain identity-stable (the same pattern the approval callbacks
  // above use).
  const handleAskAgain = useCallback(
    (question: string) => {
      // The composer's empty-input twin: ask-again consumes a raw persisted
      // string (the only ask generator that does), so a blank question -- a
      // legacy or hand-edited session file -- must not fire a hollow turn.
      if (!question.trim()) return;
      void queuedHandleAsk(question).catch((e) =>
        log.error("SessionPane", "ask-again handleAsk threw unexpectedly", e),
      );
    },
    [queuedHandleAsk],
  );

  // ADR-0124 Decision 3 (#1689): the single stage's two faces -- the dataset
  // name for the result-link / preview-card active mirror, the file path for
  // the artifact-card row mirror. Exactly one is non-null at a time: the
  // mirror follows the ACTIVE TAB (a dataset management tab mirrors none of
  // the three -- it is not a result-shaped view).
  const viewedReference =
    activeId.kind === "result" ? activeId.referenceName : null;
  const viewedFile = activeId.kind === "file" ? activeId.path : null;
  // Issue #1093: the stage's third face -- the staged fence body, the
  // in-stream mirror's key.
  const viewedVizSpec = activeId.kind === "viz" ? activeId.spec : null;
  // Non-stale dataset labels for the rail's conditional active chip (ADR-0047):
  // a turn's question lights up a chip only when it explicitly names a dataset.
  // Stale datasets are excluded -- they cannot be the target of a new question.
  const datasetLabels = s.datasets.filter((d) => !d.stale);
  // Skill registry keyed by id (ADR-0086, issue #366): the turn card's drift
  // badge compares each invocation/provenance skill's pinned content_hash
  // against the registry's current hash (ADR-0119). The read rides the one
  // registry seam -- the registry is process-global (not per-session), so
  // every pane shares one IPC round-trip. A failed / loading read leaves the
  // projection undefined, so the drift check degrades to no badge -- the
  // timeline stays readable while the registry resolves.
  const { skillIndex, error: skillRegistryError } = useSkillsRegistry();
  // Observable honest-degrade: listSkills never rejects in practice, but a
  // transport failure would otherwise leave the rail silently enriched-less
  // with no signal. The settings SkillsSection surfaces its query
  // errors in the UI; the rail trades UI surfacing for readability, so the
  // log is the only trace (ADR-0029).
  useEffect(() => {
    if (skillRegistryError !== null) {
      log.warn("SessionPane", "skill registry query failed", skillRegistryError);
    }
  }, [skillRegistryError]);
  // Issue #763: a session query's fetch/refetch failure carries a visible
  // banner (rendered below the header); this log is the durable trace, the
  // same observable honest-degrade posture as the skill-registry warn above
  // (ADR-0029). That one is log-only because the rail trades UI surfacing
  // for readability; the session queries get the banner as well.
  // queryErrors is a useSessionState memo, so the effect fires once per
  // error-set change, not per render. The errors spread into individual
  // extras: the sink's describe() takes the stack branch only for a bare
  // Error, while an array extra stringifies to [{}] (message and stack are
  // non-enumerable).
  useEffect(() => {
    if (s.queryErrors.length > 0) {
      log.warn("SessionPane", "session query failed", ...s.queryErrors);
    }
  }, [s.queryErrors]);

  return (
    <div
      className={cn(
        "session-pane",
        s.rightSidebarCollapsed && "right-sidebar-collapsed",
        s.rightSidebarFullwidth && "right-sidebar-fullwidth",
      )}
    >
      {/* Session header (row 1): session name + management menu. ADR-0093
          (issue #512): the `⋯` management menu (Rename / Close / Delete)
          follows the name. The header now lives INSIDE the conversation
          column (see session-body below) so the column divider runs
          unbroken from the pane top -- full-height topology, no line break
          at the header row. The right-sidebar toggle (ADR-0083, issue #298)
          rides the right-sidebar tab row's far edge while the panel is
          expanded, and falls back to this header's right edge while folded
          -- a folded panel cannot host its own reopen control. */}
      {/* ADR-0058 L2 partition boundaries: Thread rail and ResultView each get
          their own ErrorBoundary so a render crash in one degrades only that
          block (the shell-level QuestionBar -- a session-skeleton element,
          ADR-0062 R1 -- is a sibling of the whole pane and always survives).
          The session-level isolation boundary lives one level up in <App>
          (wrapping each <SessionPane>) so a render crash elsewhere in the
          pane degrades only THAT session.
          KNOWN LIMITATION (React 19 + TanStack Query external store): in the
          real App tree the per-session boundary is an ANCESTOR of these region
          boundaries, so a Query-driven re-render throw inside Thread/ResultView
          can be caught by the outer session boundary first (degrading the whole
          pane) instead of the granular region boundary. First-render throws are
          caught by the region boundary as expected; the cross-boundary case
          surfaces only with external-store-driven updates and could not be
          reproduced in isolation, so black-box tests assert "degrade card
          visible + session isolated + retry" rather than "region boundary
          catches precisely". See memory: react19-nested-errorboundary-outer-
          catches. */}
      {/* session-body: grid container for the conversation column + right sidebar
          so both collapses animate via grid-template-columns (interpolatable).
          ADR-0092: the QuestionBar no longer lives inside session-conversation
          — it is a shell-level overlay above the pane host (issue #836), so
          the session-body fills the pane's full height and the rail's tail
          scrolls behind the bar (the rail's dynamic bottom padding keeps the
          last element readable above it). */}
      <div className="session-body">
        <div
          className="session-conversation"
          ref={conversationRef}
          // Issue #1685 fullwidth posture: the conversation track exits, so
          // the crushed column drops out of the Tab sequence + pointer hit
          // (the twin of the fold's inert on the right sidebar below).
          inert={s.rightSidebarFullwidth}
        >
          <div className="session-header" data-tauri-drag-region>
            <span className="min-w-0 font-semibold text-base truncate" data-tauri-drag-region>
              {sessionName ||
                intl.formatMessage({ id: "session.defaultName", defaultMessage: "New session" })}
            </span>
            <SessionHeaderMenu
              sessionName={sessionName}
              recipePath={recipePath}
              sessionId={sessionId}
              onRename={onRename}
              onClose={onClose}
              onDelete={onDelete}
              turnRunning={turnRunning}
              disabled={disabled}
            />
            <div className="flex-1" data-tauri-drag-region />
            {s.rightSidebarCollapsed && (
              <RightSidebarToggle collapsed={s.rightSidebarCollapsed} onToggle={handleToggleRightSidebar} ref={headerToggleRef} />
            )}
          </div>
          {s.queryErrors.length > 0 && (
            // Issue #763: the session-level data-channel error face, inside
            // the conversation column between the session header and the
            // rail (the disclosure follows the header into the column). The
            // three session queries coalesce through `data ??` empty
            // fallbacks, so a failed fetch or refetch (reachable via an
            // ADR-0058 region retry's resetQueries) used to render as a
            // pristine empty session. This is a NON-BLOCKING disclosure:
            // cached data keeps rendering, absent data keeps the
            // empty-state derivations, the composer stays live; Retry
            // refetches only the errored queries (useSessionState).
            // Destructive variant keeps the Alert's assertive "alert" role
            // default (alert-variants.ts).
            <Alert variant="destructive" className="mx-3 my-2">
              <AlertTitle>
                <FormattedMessage
                  id="session.queries.errorTitle"
                  defaultMessage="Session data failed to load"
                />
              </AlertTitle>
              <AlertDescription className="flex items-center justify-between gap-3">
                <p className="m-0">
                  <FormattedMessage
                    id="session.queries.errorDescription"
                    defaultMessage="Some session data could not be loaded; what is shown may be incomplete."
                  />
                </p>
                <Button variant="outline" size="sm" onClick={s.handleRetryQueries}>
                  <FormattedMessage
                    id="common.retry"
                    defaultMessage="Retry"
                  />
                </Button>
              </AlertDescription>
            </Alert>
          )}
          {/* --- Thread rail (ADR-0045/0047) ---------------------------------- */}
          {/* Issue #829: the rail ref feeds useRailFollow's stick-to-bottom
              machine; the section itself is unconditional within the pane, so
              the hook's mount-time listener attach sees its whole life. */}
          <section
            ref={railRef}
            className="session-rail"
            aria-label={intl.formatMessage({ id: "session.rail.ariaLabel", defaultMessage: "Conversation timeline" })}
          >
            {/* Issue #833: the rail is the full-width scroll container while the
                right sidebar is folded; this wrapper is the centered reading
                column that caps the thread's measure (.rail-reading-column in
                styles.css, capped at --reading-column-cap).
                useRailFollow's range observer watches this node as the rail's
                FIRST element child (its content-growth signal) -- keep it
                first, or teach the hook a selector, when adding rail
                children (#1307's follow pill avoided this by seating on the
                session-body, not the rail). */}
            <div className="rail-reading-column">
              <ErrorBoundary key={`thread-${regionRetryEpoch}`} name="thread" onReset={resetSessionCache}>
                <Thread
                  entries={s.thread}
                  selectedResult={viewedReference}
                  onSelectResult={handleSelectResult}
                  selectedFile={viewedFile}
                  onSelectFile={handleSelectFile}
                  onSelectViz={handleSelectViz}
                  selectedVizSpec={viewedVizSpec}
                  staleByReference={s.staleByReference}
                  datasetLabels={datasetLabels}
                  skillIndex={skillIndex}
                  // ADR-0078/0083 (issue #297; process face ADR-0151): the
                  // in-flight turn's live exchange (prose segments + the
                  // activity line + sealed folds) trails the recorded thread
                  // while a turn runs.
                  liveTurn={s.liveTurn}
                  ingestProgress={s.ingestProgress}
                  replaceProgress={replaceProgress}
                  onRespondApproval={handleRespondApproval}
                  onLoadApprovalParamValues={handleLoadApprovalParamValues}
                  onRetryTurn={handleAskAgain}
                  busy={s.loading}
                />
              </ErrorBoundary>
              {s.thread.length === 0 &&
                s.liveTurn === null &&
                s.ingestProgress === null &&
                replaceProgress === null && (
              // ADR-0067 (issue #185): the .rail-empty visual rule (font-size +
              // padding) + the .muted color rule retired onto utility; the class
              // hooks had no selector / test dependents and are dropped. Gated on
              // liveTurn too (issue #297): a brand-new session's FIRST in-flight
              // turn already renders the live card -- the "no conversations yet"
              // hint would contradict it. Gated on the ingest block too (#1485's
              // pane-level follow-up): an in-flight import renders its progress
              // card in the same rail -- "load data to begin" under a running
              // load is the same contradiction. And gated on the replace block
              // (#1512): an in-flight replace renders its progress line in the
              // same rail -- the identical contradiction for the other long IPC.
                <p className="text-[0.85rem] p-2 text-muted-foreground">
                  <FormattedMessage
                    id="session.rail.empty"
                    defaultMessage="No conversations yet. Ask a question below or load data to begin."
                  />
                </p>
              )}
            </div>
          </section>
          {selectionActive !== null && (
            // #1573: the selection toolbar rides the conversation column
            // (position:fixed, non-portal) -- it dies with the pane, and the
            // hook drives its viewport placement.
            <SelectionToolbar
              ref={toolbarRef}
              onQuote={handleQuoteSelection}
              onCopy={handleCopySelection}
            />
          )}
        </div>

        {/* --- Right sidebar (ADR-0045/0062 R2) ---------------------------- */}
        <section
          ref={rightSidebarRef}
          className="session-right-sidebar"
          aria-label={intl.formatMessage({ id: "session.rightSidebar.ariaLabel", defaultMessage: "Right sidebar" })}
          inert={s.rightSidebarCollapsed}
        >
          {/* ADR-0067 (issue #173): the .right-sidebar-tabs visual chrome (padding,
            border-bottom, background) + the [role=tab] base + .active
            primary-underline retired from styles.css onto this component as
            utility + ADR-0050 token. The .right-sidebar-tabs hook + bare "active"
            class stay for selector / test stability; twMerge picks
            border-b-primary over border-b-transparent when the tab is active. */}
          <div className="right-sidebar-tabs flex h-(--session-header-height) items-center gap-2 px-4 border-b">
            {/* The tablist owns ONLY the tabs (APG required ownership):
                the pin + toggle cluster are siblings inside the same
                visual row, so arrows on them stay a no-op instead of
                bubbling into the tab activation handler. The strip
                (#1689, the guide model) has no tab cap and no chevron
                pair: overflow rides horizontal scroll (the scrollbar
                stays hidden) and the hidden sides fade through the
                scroll-fade effect above. */}
            <div className="flex min-w-0 flex-1 items-center gap-0.5">
              <div
                ref={tablistRef}
                role="tablist"
                onKeyDown={handleTabKeyDown}
                onPointerMove={handleStripPointerMove}
                onPointerUp={endChipDrag}
                onPointerCancel={handleStripPointerCancel}
                className="session-tab-strip relative flex min-w-0 flex-initial items-center gap-2 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden"
              >
                {/* The drop caret (#1698): a 2px brand hair naming the gap a
                    release would open, absolutely positioned at every
                    targeted gap -- the end gaps included -- in the strip's
                    content coordinates (translateX only) so the row never
                    reflows under it: the chips stay put while it points. */}
                {dragFace !== null && (
                  <span
                    aria-hidden
                    data-drop-index={dragFace.dropIndex}
                    className="pointer-events-none absolute top-1 h-5 w-0.5 rounded-full bg-primary"
                    style={{ transform: `translateX(${dragFace.caretX}px)` }}
                  />
                )}
                {tabGroup.open.map((id, i) => {
                  const isActive = activeIdx === i;
                  const label = tabTitle(s.thread, s.datasets, id);
                  // The carried chip fades while the drag holds it -- the
                  // release (or cancel) restores the full fill (#1698).
                  const isCarried = dragFace?.key === tabKey(id);
                  // Truncation recovery rides the OS-native title (the
                  // WorkingSetList posture -- no popper to keep
                  // pointer-transparent); a result tab's tooltip carries the
                  // full question AND its reference, while the chip label is
                  // the node's display name (#1719).
                  const tabTip =
                    id.kind === "result"
                      ? [label.question, id.referenceName].filter(Boolean).join(" · ")
                      : label.title;
                  const isSoleTab = tabGroup.open.length === 1;
                  const chip = (
                    <button
                      type="button"
                      role="tab"
                      id={`${tabBaseId}-tab-${i + 1}`}
                      aria-selected={isActive}
                      aria-controls={
                        // The start chip controls the PERMANENT start panel
                        // (panel-0), not a positional panel -- the panel ids
                        // shift with the chip's slot, the start panel's does
                        // not.
                        id.kind === "start"
                          ? `${tabBaseId}-panel-0`
                          : `${tabBaseId}-panel-${i + 1}`
                      }
                      tabIndex={isActive ? 0 : -1}
                      className={cn(
                        // One fixed width per posture (narrow beside the
                        // conversation, wider in the #1685 fullwidth
                        // posture), a hairline border, the label truncating
                        // inside -- the fade then clips whole chips, never
                        // a naked label. select-none keeps a drag from
                        // smearing the label into a text selection (#1698)
                        // -- the tooltip already carries the full text.
                        "flex h-7 shrink-0 select-none items-center gap-1 rounded-md border px-2 text-sm text-muted-foreground transition-colors hover:bg-transit hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring",
                        s.rightSidebarFullwidth ? "w-40" : "w-24",
                        // A committed face rides the brand accent (the
                        // DESIGN.md tier rule: grey is transit, teal is
                        // committed -- a selected chip never greys out, so
                        // the fill must differ from the hover's).
                        isActive &&
                        "active bg-primary/10 text-primary border-primary/30 font-medium",
                        isCarried && "opacity-50",
                      )}
                      onPointerDown={(e) => handleChipPointerDown(id, i, e)}
                      onClick={() => {
                        // A drag's synthesized click dies here (the
                        // suppressor arms on release); an ordinary press
                        // falls through to activation.
                        if (suppressChipClickRef.current) {
                          suppressChipClickRef.current = false;
                          return;
                        }
                        openInstance(id);
                      }}
                      title={tabTip ?? undefined}
                    >
                      <span className="min-w-0 flex-1 truncate text-left">
                        {id.kind === "viz" ? (
                        // Generic-word tabs (viz / start): the identity has
                        // no title to take -- the extraction gate scans
                        // literal id attributes only (a conditional
                        // expression reads as an uncataloged dynamic id and
                        // fails the alignment guard), so each kind keeps its
                        // own literal <FormattedMessage>.
                          <FormattedMessage id="session.tab.viz" defaultMessage="Chart" />
                        ) : id.kind === "start" ? (
                          <FormattedMessage id="session.tab.start" defaultMessage="Start" />
                        ) : (
                          label.title
                        )}
                      </span>
                      {/* The close affordance: pointer-operable, aria-hidden
                        inside the tab (a nested interactive would break the
                        APG tab contract); the click stops short of the
                        tab's activation. Keyboard close rides the same
                        entry points that reopen a tab. Withheld while the
                        start chip is the strip's ONLY member: the index
                        never empties its own strip -- the fold is the
                        empty-column posture of a closed CONTENT chip, and
                        the "+" pin is the way back here. */}
                      {!(id.kind === "start" && isSoleTab) && (
                        <span
                          aria-hidden
                          className="flex h-4 w-4 shrink-0 cursor-pointer items-center justify-center rounded-sm text-muted-foreground/60 transition-colors hover:bg-transit hover:text-foreground"
                          onClick={(e) => {
                            e.stopPropagation();
                            handleCloseTab(id);
                          }}
                        >
                          <X className="h-3 w-3" />
                        </span>
                      )}
                    </button>
                  );
                  // The chip's context menu (#1698, the reference
                  // three-item shape): close / close the others / close to
                  // the right.
                  // The Radix trigger's preventDefault is the shell policy's
                  // exemption (ADR-0149), so no shell-side registration.
                  // The menu is also the keyboard's close path -- the inline
                  // x is pointer-only. Disabled faces: a sole start chip
                  // never closes itself (the same guard as the inline x), a
                  // sole member has no others, the rightmost has no right.
                  return (
                    <ContextMenu key={tabKey(id)}>
                      <ContextMenuTrigger asChild>{chip}</ContextMenuTrigger>
                      <ContextMenuContent>
                        <ContextMenuItem
                          disabled={id.kind === "start" && isSoleTab}
                          onSelect={() => handleCloseTab(id)}
                        >
                          <FormattedMessage id="session.tab.menu.close" defaultMessage="Close" />
                        </ContextMenuItem>
                        <ContextMenuItem
                          disabled={isSoleTab}
                          onSelect={() => handleCloseOtherTabs(id)}
                        >
                          <FormattedMessage
                            id="session.tab.menu.closeOthers"
                            defaultMessage="Close other tabs"
                          />
                        </ContextMenuItem>
                        <ContextMenuItem
                          disabled={i === tabGroup.open.length - 1}
                          onSelect={() => handleCloseRightTabs(id)}
                        >
                          <FormattedMessage
                            id="session.tab.menu.closeRight"
                            defaultMessage="Close tabs to the right"
                          />
                        </ContextMenuItem>
                      </ContextMenuContent>
                    </ContextMenu>
                  );
                })}
              </div>
              {/* The start chip's entry (the guide model's add control):
                  the fixed "+" pin AFTER the chips, at the strip's end, so
                  its slot never scrolls away. Drawn only while the start
                  chip is NOT open -- opening it joins the chips like any
                  tab, closing it brings the pin back; a plain button
                  OUTSIDE the tablist keeps APG ownership. */}
              {!hasStartTab && (
                <button
                  ref={startButtonRef}
                  type="button"
                  id={`${tabBaseId}-tab-add`}
                  aria-controls={`${tabBaseId}-panel-0`}
                  title={startLabel}
                  aria-label={startLabel}
                  className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-transit hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
                  onClick={() => openInstance(START_RIGHT_SIDEBAR_TAB)}
                >
                  <Plus className="h-3.5 w-3.5" aria-hidden />
                </button>
              )}
            </div>
            {/* The right cluster: the right-sidebar toggles, parked at the
                row's far edge by the container's single ml-auto. While the
                panel is folded the toggle falls back to the session header
                (see the conversation column's header), so this cluster
                renders empty in the folded posture (#1696 retired the
                always-on active chip that used to ride it). */}
            <div className="ml-auto flex items-center gap-2">
              {!s.rightSidebarCollapsed && (
                <>
                  {/* Issue #1685: the fullwidth posture toggle rides the
                      cluster ahead of the collapse toggle. Only rendered
                      while the panel is expanded (the folded shell has no
                      fullwidth posture); the button persists across its own
                      toggle, so keyboard focus stays on the control. The
                      collapse toggle sits the fullwidth posture out: folding
                      from fullwidth is not a path (the fold owns the
                      reset), so the exit-fullwidth toggle is the only way
                      back. */}
                  <RightSidebarFullwidthToggle
                    fullwidth={s.rightSidebarFullwidth}
                    onToggle={s.handleToggleRightSidebarFullwidth}
                  />
                  {!s.rightSidebarFullwidth && (
                    <RightSidebarToggle collapsed={s.rightSidebarCollapsed} onToggle={handleToggleRightSidebar} ref={rightSidebarToggleRef} />
                  )}
                </>
              )}
            </div>
          </div>

          {/* ADR-0067 (issue #173): the .right-sidebar-body visual rule (padding)
            retired from styles.css; the hook stays for selector / test
            stability AND as the staged fold/expand fade anchor (the
            transition + collapsed rules in styles.css). Issue #1060: the
            banners stay OUTSIDE both panels -- they belong to the session,
            not either tab -- and the start panel below stays always mounted
            while the content panels ride their content gates (contract at
            the tab-id comment above). overflow-y-auto
            rides the panels so each tab keeps its own scroll offset instead
            of clamping against the other tab's height on a shared container.
            The panels carry text-sm themselves -- they are the right sidebar's
            type roots (issue #864); the container keeps its own for the
            banner strip above them. */}
          <div className="right-sidebar-body flex min-h-0 flex-1 flex-col p-4 text-sm">
            {s.error && <ErrorBanner error={s.error} />}
            {s.haltedRemaining !== null && (
              // Issue #748: a terminally halted batch (user cancelled the
              // guidance / Error route) surfaces the skipped-file count here.
              // On an Error halt this shares the screen with the banner above;
              // on a cancel halt it is the only signal that files were left
              // unprocessed. Same disclosure pairing as the persist-warning
              // (alert-variants.ts): cautionary content -> warning variant +
              // role="status" (polite), not an assertive emergency.
              <Alert variant="warning" role="status" className="mt-1.5">
                <AlertDescription>
                  <p className="m-0">
                    <FormattedMessage
                      id="ingest.batchHalted"
                      defaultMessage="Import stopped — {count, plural, one {# file} other {# files}} not loaded."
                      values={{ count: s.haltedRemaining }}
                    />
                  </p>
                </AlertDescription>
              </Alert>
            )}
            {s.sourceNotices.length > 0 && (
              // ADR-0136: a watermark-hit resume opened even though a source
              // file is missing or changed since settle -- the working set IS
              // the ingest-time snapshot. Polite status surface (same posture
              // as the persist banner): informational, not interrupting.
              <Alert variant="warning" role="status" className="mt-1.5">
                <AlertDescription>
                  <p className="m-0">
                    <FormattedMessage
                      id="resume.sourceNotice"
                      defaultMessage="Source file changed or unavailable: {names}. The working set is the snapshot from ingest time."
                      values={{
                        names: intl.formatList(
                          s.sourceNotices.map((n) => n.data.reference_name),
                          { type: "conjunction" },
                        ),
                      }}
                    />
                  </p>
                </AlertDescription>
              </Alert>
            )}
            {s.persistError && (
              // ADR-0067 (issue #172): the bespoke .persist-warning container
              // (hardcoded amber #fff4e5 / #ffd9a0 / #8a5200) retired into a
              // shadcn Alert warning variant, which consumes the --warning token.
              // role="status" overrides the Alert's assertive "alert" default:
              // the disk fell behind but the in-memory work is intact, so it
              // reads as a polite caution, not an interrupting emergency.
              <Alert variant="warning" role="status" className="mt-1.5">
                <AlertDescription>
                  <p className="m-0">
                    <FormattedMessage
                      id="error.persist.banner"
                      defaultMessage="Auto-save failed: {reason} — your latest changes haven't been saved to the file; retry the save before closing the app."
                      values={{ reason: fmtError(s.persistError, intl) }}
                    />
                  </p>
                  <TechnicalDetailsFold detail={persistDetail} />
                </AlertDescription>
              </Alert>
            )}
            {s.pendingConflict && (
              // Issue #1715 (ADR-0035 D3): the conflict decision face --
              // same right-sidebar notice posture as the persist-error
              // banner above. role="status" for the same reason: the disk
              // diverged but the in-memory work is intact; the face asks
              // for a decision rather than interrupting as an emergency.
              // The banner text itself is the "not saved" honest signal:
              // while it is up, the pane must never read as auto-saved.
              <Alert variant="warning" role="status" className="mt-1.5">
                <AlertDescription>
                  <p className="m-0">
                    <FormattedMessage
                      id="error.conflict.banner"
                      defaultMessage="This session's file was changed outside the app: auto-save is paused and your changes since then are not saved to the file. Choose how to continue."
                    />
                  </p>
                  <div className="mt-2 flex flex-wrap gap-2">
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={() => onReloadConflict(s.pendingConflict!.path)}
                    >
                      <FormattedMessage
                        id="error.conflict.reload"
                        defaultMessage="Reload from file"
                      />
                    </Button>
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={() => void s.handleConflictKeepMine()}
                    >
                      <FormattedMessage
                        id="error.conflict.keepMine"
                        defaultMessage="Keep my changes"
                      />
                    </Button>
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={() => void handleConflictSaveAsNew()}
                    >
                      <FormattedMessage
                        id="error.conflict.saveAsNew"
                        defaultMessage="Save as new file"
                      />
                    </Button>
                  </div>
                </AlertDescription>
              </Alert>
            )}

            {/* ADR-0155: the start panel is always mounted (its chip may or
                may not be open). #1689: every instance panel mounts ONLY
                while its tab is active -- a same-session switch remounts
                (landing at the top), while the keep-alive session switch
                never remounts, so the active tab's scroll survives crossing
                sessions. */}
            <div
              id={`${tabBaseId}-panel-0`}
              role="tabpanel"
              aria-labelledby={startPanelLabelledBy}
              hidden={activeId.kind !== "start"}
              className={cn("min-h-0 flex-1 text-sm", EDGE_DOCKED_SCROLL_CLASS)}
            >
              <RightSidebarStart
                sessionId={sessionId}
                datasets={s.datasets}
                activeName={s.activeName}
                busy={s.loading}
                openResultTab={(referenceName) => openFromStart({ kind: "result", referenceName })}
                openDatasetTab={(referenceName) => openFromStart({ kind: "dataset", referenceName })}
                onRename={ws.handleRename}
                onReplace={ws.handleReplace}
                onDelete={ws.handleDelete}
                onDiscard={ws.handleDiscard}
                onAddFiles={ingestMany}
                onAddDirectory={ingestDirectoryTracked}
              />
            </div>
            {(activeId.kind === "result" || activeId.kind === "file" || activeId.kind === "viz") &&
              activeContent !== null && (
              <div
                id={`${tabBaseId}-panel-${activeIdx + 1}`}
                role="tabpanel"
                aria-labelledby={`${tabBaseId}-tab-${activeIdx + 1}`}
                className={cn(
                  "min-h-0 flex-1 text-sm",
                  activeContent.kind === "file"
                    ? FILE_STAGE_CLASS
                    : EDGE_DOCKED_SCROLL_CLASS,
                )}
              >
                <RightSidebarResult
                  key={`result-${regionRetryEpoch}`}
                  content={activeContent}
                  sessionId={sessionId}
                  datasets={s.datasets}
                  onResetRegion={resetSessionCache}
                  onResetArtifact={resetArtifactCache}
                  onRerun={handleAskAgain}
                  busy={s.loading}
                  resultViewMode={
                    activeContent.kind === "result"
                      ? resultViewModes[activeContent.referenceName] ?? "table"
                      : "table"
                  }
                  onResultViewModeChange={handleResultViewMode}
                  // ADR-0159 D6: a lineage result node opens (or focuses)
                  // that result's tab -- the same open + activate path the
                  // produced-tab continuation uses.
                  onOpenResult={handleProduced}
                />
              </div>
            )}
            {activeId.kind === "dataset" &&
              ws.shown !== null &&
              ws.shown.reference_name === activeId.referenceName && (
              <div
                id={`${tabBaseId}-panel-${activeIdx + 1}`}
                role="tabpanel"
                aria-labelledby={`${tabBaseId}-tab-${activeIdx + 1}`}
                // Same edge-docked posture as the result panel's scrolling
                // branch (the constant above carries the why).
                className={cn("min-h-0 flex-1 text-sm", EDGE_DOCKED_SCROLL_CLASS)}
              >
                {/* #1689: the dataset instance tab -- the retired
                    master-detail's detail face, alone at full width. The
                    seam data rides the pane (the pick IS this tab, so the
                    sample preview follows exactly the visible detail); the
                    privacy + preview contracts are unchanged. A transient
                    where the descriptor has not landed (a replace's cascade
                    window) renders nothing -- the prune effect owns the
                    real disappearance. */}
                <DatasetDetail
                  dataset={ws.shown}
                  sample={ws.sample}
                  sampleLoading={ws.sampleLoading}
                  sampleError={ws.sampleError}
                  loading={s.loading}
                  onPrivacyChange={ws.handlePrivacyChange}
                />
              </div>
            )}
          </div>
        </section>

        {/* The follow pill (#1307): the paused posture's visible exit; an
            absolute grid item on .session-body (styles.css owns the
            placement). Icon only; the accessible name carries the label
            (no tooltip). Issue #1685's fullwidth posture hides the pill
            outright: the conversation track collapses to zero width and
            goes inert, so the pill would overflow that track and float
            over the panel with nothing to scroll back to -- the exit
            fullwidth toggle is the way back, same family as the hidden
            collapse toggle. */}
        {!isFollowing && !s.rightSidebarFullwidth && (
          <Button
            type="button"
            variant="outline"
            size="icon"
            className="rail-follow-pill size-8 rounded-full shadow-md"
            aria-label="Jump to latest"
            onClick={scrollToBottom}
          >
            <ArrowDown className="size-4" aria-hidden />
          </Button>
        )}
      </div>

      {/* --- Dialogs (guidance) ------------------------------------------- */}
      {s.guidance && (
        // key={path} (#748): the batch auto-resume replaces the guidance with
        // the NEXT parked file; the dialog's `choices` init runs at mount
        // only, so the path key remounts it into clean choices instead of
        // carrying the previous workbook's picks onto the new one.
        <GuidedLoadDialog
          key={s.guidance.path}
          request={s.guidance.request}
          loading={s.loading}
          error={s.guidanceError}
          onSubmit={s.handleGuidedSubmit}
          onCancel={s.handleGuidedCancel}
          onFetchWindow={s.fetchGuidanceWindow}
        />
      )}
    </div>
  );
}

// The active instance tab's stage content: derived per tab (the active
// tab's identity mapped onto its ViewedResult shape, then resolved against
// the thread) via deriveRightSidebarContent. The hero empty state retired
// with ADR-0155: the pane renders this only for a resolved view (the
// active-only mount gates it), so the component takes the non-null content
// union directly.
function RightSidebarResult({
  content,
  sessionId,
  datasets,
  onResetRegion,
  onResetArtifact,
  onRerun,
  busy,
  resultViewMode,
  onResultViewModeChange,
  onOpenResult,
}: {
  content: RightSidebarContent;
  sessionId: string;
  /** #1719: the live working-set descriptors -- the result face resolves its
   *  node name from the same source as the instance tab strip. */
  datasets: ReadonlyArray<DatasetDescriptor>;
  /** ADR-0058 L2 result-partition retry: remove the session slice so a
   *  remounted ResultView re-fetches fresh rows instead of re-throwing against
   *  the stale page that crashed it. */
  onResetRegion: () => void;
  /** Issue #1212 artifact-partition retry: drop the viewed file's
   *  exists/text cache entries so a remounted ArtifactView re-reads fresh. */
  onResetArtifact: (path: string) => void;
  /** Issue #758: fires a question as a fresh turn -- the stale banner's
   *  rerun binds the viewed result's producing question onto it. */
  onRerun: (question: string) => void;
  /** Issue #758: the session busy gate (the composer's mirror) -- a turn or
   *  mutation in flight; the rerun button renders disabled until it clears. */
  busy: boolean;
  /** ADR-0159 D6: the active result tab's view (each tab keeps its own). */
  resultViewMode: ResultViewMode;
  /** Records a view switch against the result reference. */
  onResultViewModeChange: (referenceName: string, mode: ResultViewMode) => void;
  /** ADR-0159 D6: switches to a lineage result node's tab. */
  onOpenResult: (referenceName: string) => void;
}) {
  switch (content.kind) {
    case "result":
      // The chart + table for the viewed Materialized result (ADR-0062 R4).
      // ADR-0058 L2 result partition: a render crash inside ResultView (Vega's
      // own try/catch stays internal per ADR-0033/0058 L0; this catches the
      // rest) degrades only this block, not the Thread rail or QuestionBar.
      return (
        <ErrorBoundary name="result" onReset={onResetRegion}>
          <ResultView
            sessionId={sessionId}
            referenceName={content.referenceName}
            displayName={resultDisplayName(datasets, content.referenceName)}
            question={content.question}
            assumption={content.assumption}
            viz={content.viz}
            staleAnchor={content.staleAnchor}
            onRerun={() => onRerun(content.question)}
            rerunBusy={busy}
            viewMode={resultViewMode}
            onViewModeChange={(mode) => onResultViewModeChange(content.referenceName, mode)}
            onOpenResult={onOpenResult}
          />
        </ErrorBoundary>
      );
    case "file":
      // ADR-0124 Decision 3/4 (issue #1088): the artifact stage -- one file
      // at a time, rendered per the matrix (iframe shell / prose / face).
      // No history banner: the manifest is settle-frozen, a file view never
      // goes "stale" the way a past result does. The boundary scopes a render
      // crash to this face (the thread rail and composer keep rendering,
      // ADR-0058's face partition); its retry drops the file's exists/text
      // cache entries so the remount re-reads fresh. The key rides the
      // boundary -- NOT ArtifactView -- and carries the path identity twice
      // over: a file-to-file switch remounts, so one file's open-failure note
      // never rides another file's header (issue #1199), and the same remount
      // resets a crash degrade (with the key on the child, the boundary's
      // error state would survive the switch and pin file B to file A's
      // fallback card).
      return (
        <ErrorBoundary
          // The delivery rides the path identity: a re-delivery of the SAME
          // path (a regenerated file) remounts too -- the body re-reads the
          // file and a crash degrade never pins the new delivery to the old
          // card (the #1199 rationale, extended to the delivery axis).
          key={`${content.path}:${content.delivery}`}
          name="artifact"
          onReset={() => onResetArtifact(content.path)}
        >
          <ArtifactView
            artifact={{ path: content.path, file_name: content.fileName }}
            render={content.render}
            delivery={content.delivery}
          />
        </ErrorBoundary>
      );
    case "viz":
      // Issue #1093: the fence chart's own stage branch. The chart is the
      // whole view (no stale/question/assumption facts exist for a fence --
      // none are fabricated); the pane's scroll owns the height, and the
      // export pair rides the frame. No boundary here on purpose: a decode
      // failure degrades through the stage's own disclosure and a render
      // throw is scoped by the chart slot's internal boundary, so an outer
      // layer would be a defense for a throw that cannot escape.
      return <VizStageView spec={content.spec} />;
    default: {
      const unhandled: never = content;
      throw new Error(`unhandled right-sidebar content: ${JSON.stringify(unhandled)}`);
    }
  }
}
