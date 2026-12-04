import { useCallback, useEffect, useRef, useState } from "react";

export interface UseRightSidebarCollapse {
  /** True while the right sidebar is folded away (the rail owns the pane). */
  rightSidebarCollapsed: boolean;
  /** True while the expanded panel fills the main region (issue #1685's
   *  fullwidth posture). Session-ephemeral like the fold: never persisted,
   *  reset whenever the panel folds. */
  rightSidebarFullwidth: boolean;
  /** The session header / tab-row toggle (the manual fold-AND-unfold path).
   *  The landing tab is the pane's tab-group concern: the pane seeds the
   *  start chip only into an empty strip, a strip holding tabs restores
   *  exactly what it folded with. */
  toggleRightSidebar: () => void;
  /** The conversation-entry expand: surface the panel in one transition
   *  (the rail select twins, the artifact auto-open). The landing tab is
   *  the pane's tab-group concern -- this only folds the panel open. */
  expandRightSidebar: () => void;
  /** The strip-empty fold (the guide model, #1693): closing the last
   *  CONTENT chip folds the panel (the empty-column posture) -- the start
   *  chip never reaches that state (its sole-tab close is withheld), so
   *  emptiness is always a real departure. The way back is the header
   *  toggle, which lands on the start face. */
  collapseRightSidebar: () => void;
  /** The tab-row cluster's fullwidth toggle (the manual enter/exit path). */
  toggleRightSidebarFullwidth: () => void;
  /** A materialized result just landed (ADR-0155's single auto-expand rule,
   *  replacing the ADR-0083 init-scan + one-shot; ingest stays silent,
   *  #1724). The session's FIRST result expands a closed panel; an open
   *  panel keeps its posture (the user is already looking at something), and
   *  later landings are no-ops. The landing tab itself is pane-side: the
   *  caller opens the tab first, this expands the fold around it. */
  noteResultLanded: () => void;
}

export function useRightSidebarCollapse(hasMaterializedResult: boolean): UseRightSidebarCollapse {
  // Cold start (app / session start) is always folded (ADR-0083).
  const [rightSidebarCollapsed, setRightSidebarCollapsed] = useState(true);
  // Issue #1685's fullwidth posture: session-ephemeral (never persisted),
  // and the fold owns the reset -- a folded shell has no fullwidth posture
  // to remember, so re-expanding starts from the negotiated width. The
  // reset rides the fold path below (the only transition onto collapsed),
  // not an effect.
  const [rightSidebarFullwidth, setRightSidebarFullwidth] = useState(false);
  // The first-result guard. The ref initialization pins the mount truth
  // (a resume opening onto a materialized result starts spent, issue #771);
  // the effect below tracks the async landing a mount pin cannot see (the
  // resume's thread query resolves AFTER mount) -- it only ever flips the
  // ref forward, so a session counts as result-seen from the first render
  // where a materialized result exists onward. The landing seams read the ref
  // BEFORE their settle writes land in the query caches (useTurnFlow
  // appends the settled turn, then calls markProduced synchronously -- the
  // effect for that render has not run yet), so the read stays
  // pre-landing. No scan: the derivation is the caller's memo.
  const resultEverSeenRef = useRef(hasMaterializedResult);
  useEffect(() => {
    if (hasMaterializedResult) resultEverSeenRef.current = true;
  }, [hasMaterializedResult]);

  // The fold owns the fullwidth reset (issue #1685) -- the single
  // transition onto collapsed, so both fold paths carry it once, here.
  const collapseRightSidebar = useCallback(() => {
    setRightSidebarFullwidth(false);
    setRightSidebarCollapsed(true);
  }, []);

  const expandRightSidebar = useCallback(() => {
    setRightSidebarCollapsed(false);
  }, []);

  const toggleRightSidebar = useCallback(() => {
    if (rightSidebarCollapsed) expandRightSidebar();
    else collapseRightSidebar();
  }, [rightSidebarCollapsed, expandRightSidebar, collapseRightSidebar]);

  const toggleRightSidebarFullwidth = useCallback(() => {
    setRightSidebarFullwidth((fullwidth) => !fullwidth);
  }, []);

  const noteResultLanded = useCallback(() => {
    if (resultEverSeenRef.current) return;
    resultEverSeenRef.current = true;
    // Only a CLOSED panel opens (the rule's own condition); an open panel
    // keeps its posture -- the user is already looking at it.
    if (!rightSidebarCollapsed) return;
    setRightSidebarCollapsed(false);
  }, [rightSidebarCollapsed]);

  return {
    rightSidebarCollapsed,
    rightSidebarFullwidth,
    toggleRightSidebar,
    expandRightSidebar,
    collapseRightSidebar,
    toggleRightSidebarFullwidth,
    noteResultLanded,
  };
}
