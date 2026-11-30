import { useCallback, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { ArrowDown } from "lucide-react";
import { useIntl, FormattedMessage } from "react-intl";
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
import { consumePendingPayload } from "./pendingPayload";
import type { ComposerSessionFields } from "./useComposerState";
import type { ApprovalEntry, UseApprovalEvents } from "./useApprovalEvents";
import type { ApprovalResponse } from "../types/approval";
import { ErrorBanner } from "../components/common/ErrorBanner";
import { ErrorBoundary } from "../components/common/ErrorBoundary";
import { GuidedLoadDialog } from "../components/dataset/GuidedLoadDialog";
import { ArtifactView } from "../components/thread/ArtifactView";
import { ResultView } from "../components/thread/ResultView";
import { SelectionToolbar } from "../components/thread/SelectionToolbar";
import { TechnicalDetailsFold } from "../components/common/TechnicalDetailsFold";
import { Thread } from "../components/thread/Thread";
import { Alert, AlertDescription, AlertTitle } from "../components/ui/alert";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { toast } from "../components/ui/use-toast";
import { RightSidebarWorkingSet } from "../components/dataset/RightSidebarWorkingSet";
import {
  type ReplaceFlightInfo,
  type ReplaceProgress,
  type UseWorkingSetSurfaces,
} from "./useWorkingSet";
import { cn } from "@/lib/utils";
import type { ThreadEntry } from "../types/thread";
import {
  RIGHT_SIDEBAR_TABS,
  listRecentResults,
  resolveActiveRightSidebarTab,
  type RightSidebarContent,
  type RightSidebarTab,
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
  /** Pending data-file paths routed to this session's ingest (ADR-0061,
   *  #81 A1; issue #205; #500). Set by a cold-start drop (one path, ingested
   *  once on mount), a drop onto an already-active session (ingested when the
   *  prop changes), or a cold-start "+" file list carried onto the minted
   *  session by the first submit (#500). Empty once consumed or for sessions
   *  opened by any other action. */
  pendingIngestPaths: string[];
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
  /** Shell-wide busy gate: disables the header menu trigger during
   *  persistence / resume operations (ADR-0093, matching the sidebar's
   *  disabled={busy} contract). */
  disabled?: boolean;
}

// A frozen empty slice so a session with no approvals keeps a referentially
// stable prop for useSessionState / useTurnFlow (no every-render fresh []).
const NO_APPROVALS: ApprovalEntry[] = [];

// The right-sidebar tab identities (ADR-0155) live in workspace.ts next to
// the content-driven derivations (RIGHT_SIDEBAR_TABS / RightSidebarTab /
// resolveActiveRightSidebarTab); the pane is a thin caller.

// The tab identities' DOM-id slugs: the useId-scoped element ids are
// hand-written kebab (`${base}-working-set-tab`), the identities camelCase
// -- the keyboard handler resolves focus targets through this map so the
// two spellings never drift.
const RIGHT_SIDEBAR_TAB_SLUGS: Record<RightSidebarTab, string> = {
  start: "start",
  result: "result",
  workingSet: "working-set",
};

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

export function SessionPane({ sessionId, isActive, pendingIngestPaths, onIngestConsumed, pendingQuestion, pendingSkillInvocations, onQuestionConsumed, onSeedDraft, onSeedInvocations, onStageQuote, onComposerFields, onComposerFieldsUnmount, sessionName, onFirstTurnSettled, approvalEvents, recipePath, onRename, onClose, onDelete, onTurnRunningChange, disabled }: SessionPaneProps) {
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
  const s = useSessionState(
    sessionId,
    sessionApprovals,
    handleApprovalsSettled,
    onFirstTurnSettled,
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
  // separately, through armReplace below. The pendingPayload
  // chain's held question occupies the SAME slot (hold below), so the
  // session can never carry two pending questions and the bar honestly
  // shows the queued posture during the chain window. The wrapped
  // handleAsk is the fire for BOTH the bar and the ask-again sink (issue
  // #1503: a rail retry / banner rerun mid-batch enters the same slot
  // instead of silently parking on the backend session lock). onSeedDraft /
  // onSeedInvocations are useCallback-stable in the shell (the #991
  // atomic-rollback channels).
  const { queued, ingestMany, armWindow, handleAsk: queuedHandleAsk, hold } = useComposerQueue({
    sessionId,
    ingestMany: s.handleIngestMany,
    ask: s.handleAsk,
    onSeedDraft,
    onSeedInvocations,
    hasLiveTurn: s.hasLiveTurn,
  });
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

  // ADR-0092: lift this session's bar-relevant fields to the shell-level bar
  // (the composer registry owns the registry and its identity contract --
  // see composerRegistry.ts; the reported handlers must stay
  // useCallback-stable).
  // The payload is the pane-side selection: the TURN-domain turnLoading,
  // NOT the union `loading` (turn OR mutation, ADR-0040) -- a dataset
  // mutation's in-flight window must not flip the bar's Ask/Stop button (the
  // reported flicker). rightSidebarCollapsed (bar-shaping, ADR-0083 fold)
  // changes on the fold toggle + the first-content rule's single expansion
  // (ADR-0155: the first promotion or ingest landing opens a closed panel
  // once); the effect fires on those changes so the shell's registry entry
  // stays fresh for the active session.
  useEffect(() => {
    onComposerFields(sessionId, {
      loading: s.turnLoading,
      queued,
      handleAsk: queuedHandleAsk,
      handleCancel: s.handleCancel,
      handleIngestFiles: ingestMany,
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

  // ADR-0092 (#500): the pending payload consumption machine lives in pendingPayload.ts (consumePendingPayload).
  const consumedPendingRef = useRef<string | null>(null);
  useEffect(() => {
    void consumePendingPayload({
      paths: pendingIngestPaths,
      question: pendingQuestion,
      invocations: pendingSkillInvocations,
      consumedRef: consumedPendingRef,
      onIngestConsumed,
      onQuestionConsumed,
      ingestMany,
      hold,
      ask: s.handleAsk,
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- one-shot per payload key: the tracked ingestMany / hold / s.handleAsk are stable inside useSessionState + useComposerQueue, the consumed callbacks are useCallback-stable in useShellSessions
  }, [pendingIngestPaths, pendingQuestion, pendingSkillInvocations, sessionId, onSeedDraft, onSeedInvocations]);

  // Right-sidebar tabs (ADR-0155): the requested tab lives in the session
  // state (the select entries + the first-content rule command it from
  // inside useSessionState); this pane derives what RENDERS. Content-driven:
  // start is permanent, the result tab exists while a view resolves,
  // the working-set tab while the session holds datasets. The requested tab
  // clamps onto the rendered set at derive time -- a content tab whose
  // content vanished reads as the start tab without touching the requested
  // state (a derive-during-render, never an effect).
  const hasResult = s.rightSidebarContent !== null;
  const hasDatasets = s.datasets.length > 0;
  const activeTab = resolveActiveRightSidebarTab(s.rightSidebarTab, hasResult, hasDatasets);
  const setTab = s.handleOpenRightSidebar;
  const renderedTabs = RIGHT_SIDEBAR_TABS.filter((t) =>
    t === "start" ? true : t === "result" ? hasResult : hasDatasets,
  );
  const recentResults = useMemo(() => listRecentResults(s.thread), [s.thread]);
  // Issue #760: the WAI-ARIA APG tabs contract for the right-sidebar tab row.
  // useId-scoped stable ids wire each tab's aria-controls to its own panel.
  // Issue #1060 keep-alive, recalibrated by ADR-0155: the panels stay mounted
  // WHILE their content exists (a content-gated mount is the content-driven
  // model itself), and the inactive-but-present one carries the `hidden`
  // attribute, so the working set's detail pick and the result view state
  // survive tab roundtrips. When a tab's content disappears entirely the
  // panel unmounts with it -- there is nothing left to keep alive.
  const tabBaseId = useId();
  const startTabId = `${tabBaseId}-start-tab`;
  const resultTabId = `${tabBaseId}-result-tab`;
  const workingSetTabId = `${tabBaseId}-working-set-tab`;
  const startPanelId = `${tabBaseId}-start-panel`;
  const resultPanelId = `${tabBaseId}-result-panel`;
  const workingSetPanelId = `${tabBaseId}-working-set-panel`;

  // APG keyboard activation (the same contract the settings RuntimeSection
  // tablist implements): ArrowLeft/Right wrap around and activate on move
  // (selection follows focus); Home/End jump to the first/last tab. Roving
  // tabindex -- only the active tab holds tabIndex 0 -- is set in the JSX.
  // The wrap rides the RENDERED tabs (ADR-0155): the content tabs may be
  // absent, so the cycle is over renderedTabs, never the full identity list.
  function handleTabKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    // The tablist owns ONLY the tabs (the toggle cluster lives on a
    // sibling inside the same visual row), so the guard below is
    // belt-and-suspenders -- but a future child must not silently re-arm
    // the arrow-key hijack: the handler preventDefaults and steals focus
    // on every Arrow/Home/End press, which is correct for a tab and a
    // no-op violation on anything else.
    if (!(e.target instanceof HTMLElement) || e.target.closest("[role='tab']") === null) return;
    const idx = renderedTabs.indexOf(activeTab);
    let next: RightSidebarTab | null = null;
    if (e.key === "ArrowRight") next = renderedTabs[(idx + 1) % renderedTabs.length];
    else if (e.key === "ArrowLeft") next = renderedTabs[(idx - 1 + renderedTabs.length) % renderedTabs.length];
    else if (e.key === "Home") next = renderedTabs[0];
    else if (e.key === "End") next = renderedTabs[renderedTabs.length - 1];

    if (next) {
      e.preventDefault();
      setTab(next);
      // Focus rides the DOM id: the handler lives on the tablist, so the
      // next tab is not guaranteed to be the event target.
      document.getElementById(`${tabBaseId}-${RIGHT_SIDEBAR_TAB_SLUGS[next]}-tab`)?.focus();
    }
  }

  // The toggle lives at two mutually-exclusive mount sites (header while
  // folded, tab-row cluster while expanded -- see the JSX); activating it
  // always unmounts the focused instance. Handing focus to the surviving
  // instance keeps a keyboard toggle in place (the pre-diff single mount
  // never dropped focus). The swap commits after the handler returns, so
  // the focus hand-off waits one frame for the new mount.
  const headerToggleRef = useRef<HTMLButtonElement | null>(null);
  const rightSidebarToggleRef = useRef<HTMLButtonElement | null>(null);
  // The clamp focus hand-off below reads where focus lives at hand-off time,
  // so it needs the sidebar's own root (see the effect for the why).
  const rightSidebarRef = useRef<HTMLElement | null>(null);
  function handleToggleRightSidebar() {
    s.handleToggleRightSidebar();
    // s.rightSidebarCollapsed is the pre-toggle render value: folded means the
    // expansion just started, so the tab-row instance is the survivor.
    const survivor = s.rightSidebarCollapsed ? rightSidebarToggleRef : headerToggleRef;
    requestAnimationFrame(() => survivor.current?.focus());
  }

  // ADR-0155: when the requested content tab got clamped (its content
  // vanished), keyboard focus moves back to the start tab -- the roving
  // tabindex needs a focusable tab, and the button that held focus just
  // unmounted. Guarded on where focus actually lives: only a focus inside
  // the sidebar (or dropped to body by the very unmount that clamped the
  // tab) hands off -- a focus elsewhere, the composer mid-keystroke during
  // an ingest being the reachable case, keeps its caret (the unmount never
  // touched it). Firing while the clamp holds is harmless (focusing the
  // already-focused button is a no-op; the folded panel's inert content
  // refuses focus the same way).
  useEffect(() => {
    if (s.rightSidebarTab === activeTab) return;
    const holder = rightSidebarRef.current;
    const current = document.activeElement;
    const focusLivedHere =
      current === document.body || (holder !== null && current !== null && holder.contains(current));
    if (focusLivedHere) document.getElementById(startTabId)?.focus();
  }, [s.rightSidebarTab, activeTab, startTabId]);

  // ADR-0155: the working-set tab's detail pick, hoisted from
  // RightSidebarWorkingSet (ADR-0123 Decision 2 recalibrated): the start tab's
  // dataset rows command the pick (click a row -> the tab opens located on
  // that dataset), so the state must live above both surfaces. The pick's
  // semantics are unchanged -- the pane supplies the same picked/unpicked
  // pair the component used to own.
  const [workingSetPick, setWorkingSetPick] = useState<string | null>(null);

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

  // ADR-0124 Decision 3: the single stage's two faces -- the dataset name
  // for the result-link / preview-card active mirror, the file path for the
  // artifact-card row mirror. Exactly one is non-null at a time.
  const viewedReference =
    s.viewedResult?.kind === "dataset" ? s.viewedResult.referenceName : null;
  const viewedFile = s.viewedResult?.kind === "file" ? s.viewedResult.path : null;
  // Issue #1093: the stage's third face -- the staged fence body, the
  // in-stream mirror's key. Exactly one of the three is non-null at a time.
  const viewedVizSpec = s.viewedResult?.kind === "viz" ? s.viewedResult.spec : null;
  // Non-stale dataset labels for the rail's conditional active chip (ADR-0047):
  // a turn's question lights up a chip only when it explicitly names a dataset.
  // Stale datasets are excluded -- they cannot be the target of a new question.
  const datasetLabels = s.datasets.filter((d) => !d.stale);
  // Skill registry keyed by spec name (ADR-0086, issue #366): the thread rail's
  // Skill lifecycle markers look up their name here to flag a name the
  // registry no longer carries (resume drift). The read rides the one
  // registry seam -- the registry is process-global (not per-session), so
  // every pane shares one IPC round-trip. A failed / loading read leaves the
  // projection undefined, so the markers render the verb + name from the
  // event alone (no drift warning) -- the timeline stays readable while the
  // registry resolves.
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
                  onSelectResult={s.handleSelectResult}
                  selectedFile={viewedFile}
                  onSelectFile={s.handleSelectFile}
                  onSelectViz={s.handleSelectViz}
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
                the badge + toggle cluster is a sibling inside the same
                visual row, so arrows on the toggle stay a no-op instead of
                bubbling into the tab activation handler. */}
            <div
              role="tablist"
              onKeyDown={handleTabKeyDown}
              className="flex items-center gap-2"
            >
              {/* ADR-0155: the start tab is the permanent first tab -- the
                  session's content index and the manual toggle's landing.
                  The content tabs mount with their content; the labels keep
                  literal intl ids at the call sites (the extraction gate
                  scans those, so no shared label record). */}
              <button
                type="button"
                role="tab"
                id={startTabId}
                aria-selected={activeTab === "start"}
                aria-controls={startPanelId}
                tabIndex={activeTab === "start" ? 0 : -1}
                className={cn(
                  "px-3 py-1.5 text-sm border-b-2 border-b-transparent text-muted-foreground",
                  activeTab === "start" && "active text-primary border-b-primary font-semibold",
                )}
                onClick={() => setTab("start")}
              >
                <FormattedMessage id="session.tab.start" defaultMessage="Start" />
              </button>
              {hasResult && (
                <button
                  type="button"
                  role="tab"
                  id={resultTabId}
                  aria-selected={activeTab === "result"}
                  aria-controls={resultPanelId}
                  tabIndex={activeTab === "result" ? 0 : -1}
                  className={cn(
                    "px-3 py-1.5 text-sm border-b-2 border-b-transparent text-muted-foreground",
                    activeTab === "result" && "active text-primary border-b-primary font-semibold",
                  )}
                  onClick={() => setTab("result")}
                >
                  <FormattedMessage id="session.tab.result" defaultMessage="Results" />
                </button>
              )}
              {hasDatasets && (
                <button
                  type="button"
                  role="tab"
                  id={workingSetTabId}
                  aria-selected={activeTab === "workingSet"}
                  aria-controls={workingSetPanelId}
                  tabIndex={activeTab === "workingSet" ? 0 : -1}
                  className={cn(
                    "px-3 py-1.5 text-sm border-b-2 border-b-transparent text-muted-foreground",
                    activeTab === "workingSet" && "active text-primary border-b-primary font-semibold",
                  )}
                  onClick={() => setTab("workingSet")}
                >
                  <FormattedMessage id="session.tab.workingSet" defaultMessage="Working set" />
                </button>
              )}
            </div>
            {/* active (server truth, ADR-0051/0060) shown read-only here so the
                user sees what the next question targets by default. Naming it
                here, not in QuestionBar, keeps QuestionBar presentational. */}
            {/* The right cluster: the active chip ahead of the right-sidebar
                toggle, parked at the row's far edge by the container's single
                ml-auto -- the toggle stays pinned whether or not the chip
                renders. While the panel is folded the toggle falls back to
                the session header (see the conversation column's header), so
                only the chip rides this cluster. */}
            <div className="ml-auto flex items-center gap-2">
              {s.activeName && (
                <Badge
                  variant="default"
                  className="active-chip"
                  title={intl.formatMessage({
                    id: "session.activeChip.title",
                    defaultMessage: "The next question targets this table by default",
                  })}
                >
                  <FormattedMessage
                    id="session.activeChip.label"
                    defaultMessage="Targets {name}"
                    values={{
                      name:
                      s.datasets.find((d) => d.reference_name === s.activeName)?.display_name ??
                      s.activeName,
                    }}
                  />
                </Badge>
              )}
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

            {/* ADR-0155: the start panel is always mounted -- the permanent
                tab. The two content panels mount with their content (the
                keep-alive note at the tab-id comment above). */}
            <div
              id={startPanelId}
              role="tabpanel"
              aria-labelledby={startTabId}
              hidden={activeTab !== "start"}
              className={cn("min-h-0 flex-1 text-sm", EDGE_DOCKED_SCROLL_CLASS)}
            >
              <RightSidebarStart
                recentResults={recentResults}
                datasets={s.datasets}
                busy={s.loading}
                onViewResult={s.handleSelectResult}
                onOpenDataset={(referenceName) => {
                  setWorkingSetPick(referenceName);
                  s.handleOpenRightSidebar("workingSet");
                }}
                onAddFiles={ingestMany}
              />
            </div>
            {s.rightSidebarContent !== null && (
              <div
                id={resultPanelId}
                role="tabpanel"
                aria-labelledby={resultTabId}
                hidden={activeTab !== "result"}
                className={cn(
                  "min-h-0 flex-1 text-sm",
                  s.rightSidebarContent.kind === "file"
                    ? FILE_STAGE_CLASS
                    : EDGE_DOCKED_SCROLL_CLASS,
                )}
              >
                <RightSidebarResult
                  key={`result-${regionRetryEpoch}`}
                  content={s.rightSidebarContent}
                  sessionId={sessionId}
                  onResetRegion={resetSessionCache}
                  onResetArtifact={resetArtifactCache}
                  onJumpToLatest={s.handleJumpToLatest}
                  onRerun={handleAskAgain}
                  busy={s.loading}
                />
              </div>
            )}
            {hasDatasets && (
              <div
                id={workingSetPanelId}
                role="tabpanel"
                aria-labelledby={workingSetTabId}
                hidden={activeTab !== "workingSet"}
                // Same edge-docked posture as the result panel's scrolling
                // branch (the constant above carries the why).
                className={cn("min-h-0 flex-1 text-sm", EDGE_DOCKED_SCROLL_CLASS)}
              >
                {/* ADR-0123: the tab consumes the useWorkingSet seam itself;
                    the pane passes only session addressing, the execution-window
                    busy gate (the seam's mutations round-trip through the
                    pane-level union), the ingest entry, and the session-level
                    mutation reporting surfaces. The detail pick is hoisted to
                    the pane (ADR-0155): the start tab's dataset rows command it. */}
                <RightSidebarWorkingSet
                  sessionId={sessionId}
                  busy={s.loading}
                  selected={workingSetPick}
                  onSelectPick={setWorkingSetPick}
                  surfaces={workingSetSurfaces}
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

      {/* --- Dialogs (guidance + active-source delete) ---------------------- */}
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

// The results tab content: derived from (viewedResult, thread) via
// rightSidebarContent. The hero empty state retired with ADR-0155: the pane
// renders this only for a resolved view (the content-driven tab strip gates
// the mount), so the component takes the non-null content union directly.
function RightSidebarResult({
  content,
  sessionId,
  onResetRegion,
  onResetArtifact,
  onJumpToLatest,
  onRerun,
  busy,
}: {
  content: RightSidebarContent;
  sessionId: string;
  /** ADR-0058 L2 result-partition retry: remove the session slice so a
   *  remounted ResultView re-fetches fresh rows instead of re-throwing against
   *  the stale page that crashed it. */
  onResetRegion: () => void;
  /** Issue #1212 artifact-partition retry: drop the viewed file's
   *  exists/text cache entries so a remounted ArtifactView re-reads fresh. */
  onResetArtifact: (path: string) => void;
  /** Issue #757: the history indicator's "back to latest" exit (moves
   *  viewedResult to the latest Materialized turn's primary). */
  onJumpToLatest: () => void;
  /** Issue #758: fires a question as a fresh turn -- the stale banner's
   *  rerun binds the viewed result's producing question onto it. */
  onRerun: (question: string) => void;
  /** Issue #758: the session busy gate (the composer's mirror) -- a turn or
   *  mutation in flight; the rerun button renders disabled until it clears. */
  busy: boolean;
}) {
  switch (content.kind) {
    case "result":
      // The chart + table for the viewed Materialized result (ADR-0062 R4).
      // ADR-0058 L2 result partition: a render crash inside ResultView (Vega's
      // own try/catch stays internal per ADR-0033/0058 L0; this catches the
      // rest) degrades only this block, not the Thread rail or QuestionBar.
      return (
        <>
          {content.viewingHistory && (
            // Issue #757: the right sidebar is showing a past result, not the
            // latest Materialized primary -- a derived fact (ADR-0114), so the
            // indicator rides the derivation and adds no state. Informational,
            // not cautionary (the stale disclosure owns the warning surface),
            // so the default info Alert + role="note" pairing (alert.tsx). The
            // exit button shares the alert row; ResultView below is untouched.
            <Alert role="note" className="mb-2">
              <AlertDescription className="flex items-center justify-between gap-3">
                <p className="m-0">
                  <FormattedMessage
                    id="session.historyResult.message"
                    defaultMessage="Viewing a past result, not the latest one."
                  />
                </p>
                <Button variant="outline" size="sm" onClick={onJumpToLatest}>
                  <FormattedMessage
                    id="session.historyResult.backToLatest"
                    defaultMessage="Back to latest"
                  />
                </Button>
              </AlertDescription>
            </Alert>
          )}
          <ErrorBoundary name="result" onReset={onResetRegion}>
            <ResultView
              sessionId={sessionId}
              referenceName={content.referenceName}
              question={content.question}
              assumption={content.assumption}
              viz={content.viz}
              staleAnchor={content.staleAnchor}
              onRerun={() => onRerun(content.question)}
              rerunBusy={busy}
            />
          </ErrorBoundary>
        </>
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

// Re-exported for tests that want to assert on the thread type without reaching
// into ../types directly.
export type { ThreadEntry };
