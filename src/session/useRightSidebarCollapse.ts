import { useCallback, useEffect, useRef, useState } from "react";
import type { RightSidebarTab } from "./workspace";

export interface UseRightSidebarCollapse {
  /** True while the right sidebar is folded away (the rail owns the pane). */
  rightSidebarCollapsed: boolean;
  /** True while the expanded panel fills the main region (issue #1685's
   *  fullwidth posture). Session-ephemeral like the fold: never persisted,
   *  reset whenever the panel folds. */
  rightSidebarFullwidth: boolean;
  /** The requested tab (ADR-0155). Content-driven rendering clamps it at the
   *  render site via resolveActiveRightSidebarTab -- a content tab whose
   *  content vanished reads as the start tab without touching this state. */
  rightSidebarTab: RightSidebarTab;
  /** The session header / tab-row toggle (the manual fold-AND-unfold path).
   *  The manual open lands on start -- the permanent content index -- never
   *  a content tab the session may not even have. */
  toggleRightSidebar: () => void;
  /** The conversation-entry open: move the requested tab AND expand in one
   *  transition (the rail select twins, the artifact auto-open). */
  openRightSidebar: (tab: RightSidebarTab) => void;
  /** The tab-row cluster's fullwidth toggle (the manual enter/exit path). */
  toggleRightSidebarFullwidth: () => void;
  /** Content just landed (ADR-0155's single auto-expand rule, replacing the
   *  ADR-0083 init-scan + one-shot). The session's FIRST content expands a
   *  closed panel onto `landing`; an open panel keeps its posture and tab
   *  (the user is already looking at something), and later landings are
   *  no-ops. `landing` names where the content lives: "result" for a
   *  promotion settle, "start" for an ingest settle -- the working-set id is
   *  excluded at the type level (no landing seam ever expands onto it). */
  noteContentLanded: (landing: Exclude<RightSidebarTab, "workingSet">) => void;
}

export function useRightSidebarCollapse(hasContent: boolean): UseRightSidebarCollapse {
  // Cold start (app / session start) is always folded (ADR-0083).
  const [rightSidebarCollapsed, setRightSidebarCollapsed] = useState(true);
  // Issue #1685's fullwidth posture: session-ephemeral (never persisted),
  // and the fold owns the reset -- a folded shell has no fullwidth posture
  // to remember, so re-expanding starts from the negotiated width. The
  // reset rides the fold path below (the only transition onto collapsed),
  // not an effect.
  const [rightSidebarFullwidth, setRightSidebarFullwidth] = useState(false);
  // The requested tab. Starts on start: the manual open lands there, and a
  // content-driven session selects its content tabs explicitly.
  const [rightSidebarTab, setRightSidebarTab] = useState<RightSidebarTab>("start");
  // The first-content guard. The ref initialization pins the mount truth
  // (a resume opening onto materialized content starts spent, issue #771);
  // the effect below tracks the async landing a mount pin cannot see (the
  // resume's thread / descriptor queries resolve AFTER mount) -- it only
  // ever flips the ref forward, so a session is "contented" from the first
  // render where content exists onward. The landing seams read the ref
  // BEFORE their settle writes land in the query caches (useTurnFlow
  // appends the settled turn, then calls markProduced synchronously -- the
  // effect for that render has not run yet), so the read stays
  // pre-landing. No scan: the derivation is the caller's memo.
  const contentEverSeenRef = useRef(hasContent);
  useEffect(() => {
    if (hasContent) contentEverSeenRef.current = true;
  }, [hasContent]);

  const toggleRightSidebar = useCallback(() => {
    // Folding away resets the fullwidth posture (issue #1685).
    if (!rightSidebarCollapsed) setRightSidebarFullwidth(false);
    else setRightSidebarTab("start");
    setRightSidebarCollapsed((collapsed) => !collapsed);
  }, [rightSidebarCollapsed]);

  const openRightSidebar = useCallback((tab: RightSidebarTab) => {
    setRightSidebarTab(tab);
    setRightSidebarCollapsed(false);
  }, []);

  const toggleRightSidebarFullwidth = useCallback(() => {
    setRightSidebarFullwidth((fullwidth) => !fullwidth);
  }, []);

  const noteContentLanded = useCallback(
    (landing: Exclude<RightSidebarTab, "workingSet">) => {
      if (contentEverSeenRef.current) return;
      contentEverSeenRef.current = true;
      // Only a CLOSED panel opens (the rule's own condition); an open panel
      // keeps its posture and tab -- the user is already looking at it.
      if (!rightSidebarCollapsed) return;
      setRightSidebarTab(landing);
      setRightSidebarCollapsed(false);
    },
    [rightSidebarCollapsed],
  );

  return {
    rightSidebarCollapsed,
    rightSidebarFullwidth,
    rightSidebarTab,
    toggleRightSidebar,
    openRightSidebar,
    toggleRightSidebarFullwidth,
    noteContentLanded,
  };
}
