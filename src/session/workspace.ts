// Pure right-sidebar-derivation helpers (ADR-0051 / ADR-0062 R2, calibrated by
// ADR-0114). Kept out of the component so the derivation rule (viewedResult
// -> what the right sidebar shows) is unit-testable without React, and so the
// SessionPane component stays a thin caller of these functions.
//
// Truth-source split (ADR-0051 "two sources, no overlap"):
//  - THREAD is the single source of truth for turn PAYLOADS (question / outcome
//    / viz / assumption / SQL). deriveRightSidebarContent + findMaterializedPayload
//    + findLatestMaterializedPrimary read only the thread.
//  - WORKING SET is the single source of truth for DATASET RUNTIME STATE
//    (stale / columns / rows / privacy). The stale anchor on a viewed result
//    is read from the descriptor by the caller, never from the thread snapshot.

import { fileBasename } from "../lib/basename";
import type { DatasetDescriptor, StaleAnchor } from "../types/dataset";
import type { ThreadEntry, TurnArtifact, VizSpec } from "../types/thread";

/** The right-sidebar tab identities (ADR-0155, calibrated by #1689 and
 * #1693: the strip is instance-driven with the start face as one chip
 * among them, openable and closable like any other; the "+" pin beside the
 * strip is its entry). Every identity is a chip candidate: one open tab
 * per (kind, key), openable in parallel -- a rerun produces a new
 * reference, hence a new tab, and the old tab stays. Identity is content
 * identity, not position: a result tab keys on the Materialized
 * reference, a dataset tab keys on the reference name (a replace
 * re-delivery refreshes it in place), a file tab on the manifest path
 * (a regeneration re-delivery likewise), a viz tab on the fence's raw
 * spec (self-contained per ADR-0120). */
export type RightSidebarTabId =
  | { kind: "start" }
  | { kind: "result"; referenceName: string }
  | { kind: "dataset"; referenceName: string }
  | { kind: "file"; path: string }
  | { kind: "viz"; spec: string };

/** The start identity's shared singleton. */
export const START_RIGHT_SIDEBAR_TAB: RightSidebarTabId = { kind: "start" };

/** The stable identity key for a tab: the open-list dedupe key and the
 * active-pointer comparator. Pure structural identity -- two tabs with the
 * same key ARE the same tab (same-identity focus does not reopen). */
export function tabKey(id: RightSidebarTabId): string {
  switch (id.kind) {
    case "start":
      return "start";
    case "result":
      return `result:${id.referenceName}`;
    case "dataset":
      return `dataset:${id.referenceName}`;
    case "file":
      return `file:${id.path}`;
    case "viz":
      return `viz:${id.spec}`;
  }
}

/** The tab group (ADR-0155 calibrated by #1689 and #1693's guide model):
 * the pane-side open list plus the active pointer. Plain state owned by
 * the session pane -- the pane is keyed + keep-alive per session, so the
 * group is session-scoped by construction (a session switch shows another
 * pane's group; a restart remounts and lands on the start face). Never
 * persisted. */
export interface RightSidebarTabGroup {
  /** The open tabs in open order, the start chip INCLUDED: the start face
   * is an openable, closable chip like any other -- the "+" pin beside the
   * strip is its entry, drawn only while it is not open. Readonly: the
   * operations build fresh arrays, and the module-level INITIAL_TAB_GROUP
   * below is shared as every pane's initial state -- a stray mutation must
   * not compile. */
  open: readonly RightSidebarTabId[];
  /** The active tab; null reads as start. Always a member of `open` when
   * non-null (the open/close/prune operations keep the invariant), and null
   * holds only while the list is empty -- the start face is the empty
   * strip's fallback view. */
  active: RightSidebarTabId | null;
}

export const INITIAL_TAB_GROUP: RightSidebarTabGroup = { open: [], active: null };

/** What a tab operation leaves behind: the new group plus the tab the focus
 * should land on (null = the start face with an empty strip). The caller
 * owns the actual focus hand-off (a rAF after the state commit), so the
 * strip's roving tabindex never strands. */
export interface TabGroupTransition {
  group: RightSidebarTabGroup;
  /** The tab to focus after the commit; null = the empty strip's start face. */
  focus: RightSidebarTabId | null;
}

/** Open (or focus) a tab: same identity already open focuses it in place; a
 * fresh identity appends at the strip's tail and activates. The start
 * identity joins the list like any other (the guide model) -- the strip's
 * "+" pin is its entry, and it disappears while the start tab is open. */
export function openTab(
  group: RightSidebarTabGroup,
  id: RightSidebarTabId,
): TabGroupTransition {
  const key = tabKey(id);
  if (group.open.some((t) => tabKey(t) === key)) {
    return { group: { open: group.open, active: id }, focus: id };
  }
  return { group: { open: [...group.open, id], active: id }, focus: id };
}

/** Close a tab: removal is unconditional; when the closed tab was active
 * the pointer follows the neighbor chain -- right neighbor, then left
 * neighbor, then null, the empty strip's start face (#1689). The miss
 * branch (no matching member) returns the group untouched -- load-bearing
 * for the replace-and-close path, whose start member may already be gone. */
export function closeTab(
  group: RightSidebarTabGroup,
  id: RightSidebarTabId,
): TabGroupTransition {
  const key = tabKey(id);
  const idx = group.open.findIndex((t) => tabKey(t) === key);
  if (idx === -1) return { group, focus: group.active };
  const open = group.open.filter((_, i) => i !== idx);
  if (group.active === null || tabKey(group.active) !== key) {
    return { group: { open, active: group.active }, focus: group.active };
  }
  const next =
    open[idx] ?? // right neighbor took the closed slot
    open[idx - 1] ?? // left neighbor
    null; // the empty strip's start face
  return { group: { open, active: next }, focus: next };
}

/** Move a tab to a new slot in the open list (the strip's drag reorder,
 * #1698). `toIndex` is the insertion slot counted against the list WITH the
 * tab already removed (0-based, clamped), so callers can speak in gaps:
 * 0 heads the list, `open.length - 1` tails it. The active pointer never
 * moves -- a reorder is layout, not selection. The miss branch (no matching
 * member) returns the group untouched, same contract as `closeTab`. */
export function moveTab(
  group: RightSidebarTabGroup,
  id: RightSidebarTabId,
  toIndex: number,
): RightSidebarTabGroup {
  const key = tabKey(id);
  const fromIndex = group.open.findIndex((t) => tabKey(t) === key);
  if (fromIndex === -1) return group;
  const rest = group.open.filter((_, i) => i !== fromIndex);
  const at = Math.min(Math.max(toIndex, 0), rest.length);
  return {
    open: [...rest.slice(0, at), group.open[fromIndex], ...rest.slice(at)],
    active: group.active,
  };
}

/** Close every tab except `id` (the context menu's "close other tabs",
 * #1698): the anchor is the survivor and the pointer lands on it -- the
 * strip shows exactly one chip, and showing it means selecting it. The
 * miss branch returns the group untouched. */
export function closeOtherTabs(
  group: RightSidebarTabGroup,
  id: RightSidebarTabId,
): TabGroupTransition {
  const key = tabKey(id);
  if (!group.open.some((t) => tabKey(t) === key)) {
    return { group, focus: group.active };
  }
  return { group: { open: [id], active: id }, focus: id };
}

/** Close every tab after `id` (the context menu's "close tabs to the
 * right", #1698). The pointer survives when it is on or left of the anchor
 * and lands on the anchor when the closure took it. The miss branch returns
 * the group untouched. */
export function closeRightTabs(
  group: RightSidebarTabGroup,
  id: RightSidebarTabId,
): TabGroupTransition {
  const key = tabKey(id);
  const idx = group.open.findIndex((t) => tabKey(t) === key);
  if (idx === -1) return { group, focus: group.active };
  const open = group.open.slice(0, idx + 1);
  const active = group.active;
  const next =
    active !== null && open.some((t) => tabKey(t) === tabKey(active))
      ? active
      : id;
  return { group: { open, active: next }, focus: next };
}

/** Auto-close every open tab whose content no longer resolves (a GC'd
 * result, a deleted dataset -- #1689). Pure: the caller supplies the
 * liveness predicate. The focus chain rides the SAME neighbor rule as a
 * manual close when the active tab dies; dying background tabs never move
 * the pointer. */
export function pruneTabs(
  group: RightSidebarTabGroup,
  isDead: (id: RightSidebarTabId) => boolean,
): TabGroupTransition {
  const deadKeys = new Set(
    group.open.filter(isDead).map((t) => tabKey(t)),
  );
  if (deadKeys.size === 0) return { group, focus: group.active };
  const open = group.open.filter((t) => !deadKeys.has(tabKey(t)));
  const active = group.active;
  if (active === null || !deadKeys.has(tabKey(active))) {
    return { group: { open, active }, focus: active };
  }
  // The active tab died: the pointer follows its neighbor chain, computed
  // against the pre-prune array (the slot it would have had among the
  // survivors).
  const activeKey = tabKey(active);
  const activeIdx = group.open.findIndex((t) => tabKey(t) === activeKey);
  const survivors = group.open
    .map((t, i) => ({ t, i }))
    .filter(({ t }) => !deadKeys.has(tabKey(t)));
  const next =
    survivors.find(({ i }) => i > activeIdx)?.t ??
    survivors.find(({ i }) => i < activeIdx)?.t ??
    null;
  return { group: { open, active: next }, focus: next };
}

/** Does the tab's content still resolve? The liveness half of the auto-close
 * rule (#1689): a result tab lives while a Materialized turn in the thread
 * produced its reference, a dataset tab while the working set still holds
 * it, a file tab while the manifest carries its path (the manifest is
 * settle-frozen and the thread append-only, so file tabs hold in practice --
 * the check stays for symmetry), a viz tab always (the spec is
 * self-contained). */
export function tabResolves(
  thread: ThreadEntry[],
  datasets: ReadonlyArray<DatasetDescriptor>,
  id: RightSidebarTabId,
): boolean {
  switch (id.kind) {
    case "start":
      return true;
    case "result":
      return findMaterializedPayload(thread, id.referenceName) !== null;
    case "dataset":
      return datasets.some((d) => d.reference_name === id.referenceName);
    case "file":
      return findArtifact(thread, id.path) !== null;
    case "viz":
      return true;
  }
}

/** The strip label facts for a tab identity. `title` is the raw label text;
 * null = the kind's generic word (viz: the spec has no title to take) which
 * the strip renders through i18n. Robust against transient races: a payload
 * / descriptor that has not landed yet falls back to the raw identity key
 * (the reference name / path basename), so the strip never blinks -- real
 * disappearances close the tab via `pruneTabs`, not a label change. */
export function tabTitle(
  thread: ThreadEntry[],
  datasets: ReadonlyArray<DatasetDescriptor>,
  id: RightSidebarTabId,
): { title: string | null; question: string | null } {
  switch (id.kind) {
    case "start":
      return { title: null, question: null };
    case "result": {
      const payload = findMaterializedPayload(thread, id.referenceName);
      return { title: payload?.question ?? id.referenceName, question: payload?.question ?? null };
    }
    case "dataset": {
      const d = datasets.find((row) => row.reference_name === id.referenceName);
      return { title: d ? d.display_name || d.reference_name : id.referenceName, question: null };
    }
    case "file": {
      const resolved = findArtifact(thread, id.path);
      const name = resolved?.artifact.file_name ?? fileBasename(id.path);
      return { title: name, question: null };
    }
    case "viz":
      return { title: null, question: null };
  }
}

/** Width of the strip's scroll fade at a hidden side (px); mirrors the
 * stylesheet's 24px mask gradient (#1693's scroll-fade chrome). */
export const STRIP_FADE_PX = 24;

/** The scroll delta that brings `chip` fully into `box`'s viewport with the
 * fade band cleared, so a revealed tab is never half-faded under the edge
 * (the active-chip-in-view rule): a chip past the right edge pulls its
 * overhang plus the band back in; a chip under the left edge backs off by
 * the band. Zero when the chip already sits clear of both edges -- the
 * strip's own free-scrolling is untouched. Pure geometry so the band
 * arithmetic has a runnable check. */
export function stripRevealDelta(
  box: { left: number; right: number },
  chip: { left: number; right: number },
  fadePx: number,
): number {
  if (chip.left < box.left) return chip.left - box.left - fadePx;
  if (chip.right > box.right) return chip.right - box.right + fadePx;
  return 0;
}

/** The drop slot for a chip drag at pointer `x` (#1698): the first sibling
 * whose midpoint sits right of the pointer claims the slot before it; the
 * pointer clearing every midpoint folds to the tail. `rects` are the
 * strip's chip rects in open-list order, `fromIndex` the dragged chip's
 * current slot; the result is a `moveTab` insertion index (counted against
 * the list with the dragged chip removed), and hovering the dragged chip's
 * own slot folds to that same slot -- a no-op feed into `moveTab`. Pure
 * geometry so the swap rule has a runnable check; the caller re-reads the
 * live rects per move event. */
export function dragDropIndex(
  rects: ReadonlyArray<{ left: number; right: number }>,
  fromIndex: number,
  x: number,
): number {
  for (let i = 0; i < rects.length; i++) {
    if (i === fromIndex) continue;
    const mid = (rects[i].left + rects[i].right) / 2;
    if (x < mid) return i > fromIndex ? i - 1 : i;
  }
  return rects.length - 1;
}

/** The user's right-sidebar view selection (ADR-0051, generalized by ADR-0124
 * Decision 3; the viz face is issue #1093): a thin reference to what a
 * result-shaped tab is showing -- a Materialized result, a
 * delivered artifact (file), or an in-stream fence chart (viz). Calibrated
 * by #1689: no longer a single slot -- every result-shaped instance tab
 * maps onto this shape and resolves its payload independently, so parallel
 * tabs never overwrite each other. A result view is NEVER the active
 * dataset (which is server truth) -- opening a past result moves only the
 * tab strip, never the backend active pointer. A file view names the
 * manifest entry by its absolute path (settle-frozen, never rewritten), so
 * the display facts (file name) re-derive from the thread like the result
 * payload does. A viz view carries the fence's raw body text: the spec is
 * self-contained (ADR-0120), so the reference needs no resolution. */
export type ViewedResult =
  | { kind: "result"; referenceName: string }
  | { kind: "file"; path: string }
  | { kind: "viz"; spec: string };

/** The payload a viewed Materialized result renders with (ADR-0051: derived
 * from the thread, not held as a fat snapshot). null when no turn in the thread
 * materialized that reference name (a race during optimistic append, or a stale
 * view pointing at a GC'd result). */
export interface ResultPayload {
  // No live agent source emits an assumption (#847); the field stays
  // reserved for a future provider, mirroring the Rust comment on the
  // outcome -- populated only on turns persisted before #847.
  assumption: string | null;
  viz: VizSpec | null;
  /** Issue #758: the question the matched turn asked -- the stale banner's
   *  rerun fires it as a fresh turn. Rides the payload so the result pane
   *  never re-scans the thread itself. */
  question: string;
}

/** Look up the Materialized turn that produced `referenceName` and return its
 * payload (assumption + viz + the producing question). Thread is the single
 * source of truth for turn payloads (ADR-0051), so a re-selected past result
 * re-renders its chart and assumption side-note without a separate snapshot. */
export function findMaterializedPayload(
  thread: ThreadEntry[],
  referenceName: string,
): ResultPayload | null {
  for (const entry of thread) {
    if (entry.entry !== "Turn") continue;
    const { outcome } = entry.data;
    // ADR-0084: a result turn carries a promotion chain; the viewed result
    // matches if ANY promotion produced it. The payload (assumption + viz) is
    // turn-level -- it rides the whole turn, not a single promotion.
    if (
      outcome.kind === "Materialized" &&
      outcome.data.promotions.some((p) => p.dataset.reference_name === referenceName)
    ) {
      return {
        assumption: outcome.data.assumption,
        viz: outcome.data.viz,
        question: entry.data.question,
      };
    }
  }
  return null;
}

/** The primary result of the latest Materialized turn (issue #757 "latest"):
 * scan tail-first for the last turn whose outcome is Materialized AND carries
 * a primary (the promotion chain's tail, ADR-0084). Trailing non-materialized
 * turns are skipped -- the right sidebar is inert to them (ADR-0114), so they
 * never age the viewed result -- as are promotion-less Materialized turns.
 * null when the thread materialized no primary. Shared by the first-content
 * memo and the "back to latest" / auto-open moves so they stay one scan,
 * never two drifting implementations. */
export function findLatestMaterializedPrimary(thread: ThreadEntry[]): string | null {
  for (let i = thread.length - 1; i >= 0; i--) {
    const entry = thread[i];
    if (entry.entry !== "Turn") continue;
    const { outcome } = entry.data;
    if (outcome.kind !== "Materialized") continue;
    const { promotions } = outcome.data;
    const primary = promotions[promotions.length - 1];
    if (!primary) continue;
    return primary.dataset.reference_name;
  }
  return null;
}

/** How a viewed artifact renders (ADR-0124 Decision 4's matrix, keyed by the
 * file's extension): HTML rides the sandboxed asset-protocol iframe, pdf rides
 * the asset-protocol iframe UNsandboxed (the WebView's built-in viewer is a
 * document renderer, not executable agent HTML), md rides the IPC text read +
 * the prose renderer, everything else (and every degrade) is the fallback
 * face under the stage's persistent file header. */
export type ArtifactRenderKind = "html" | "pdf" | "markdown" | "card";

/** The render kind for one artifact path (ADR-0124 Decision 4). Extension-
 * keyed off the path itself (the file_name is a display mirror); the
 * deliverable whitelist (pdf/docx/xlsx/pptx/html/htm/md) makes the
 * extension-less fallthrough unreachable in practice -- it degrades to the
 * fallback face, the honest shape for an unknown format. */
export function artifactRenderKind(path: string): ArtifactRenderKind {
  const dot = path.lastIndexOf(".");
  const ext = dot === -1 ? "" : path.slice(dot + 1).toLowerCase();
  if (ext === "html" || ext === "htm") return "html";
  if (ext === "pdf") return "pdf";
  if (ext === "md") return "markdown";
  return "card";
}

/** The view's resolved manifest entry plus the delivering turn's thread
 * position: `delivery` is the content identity a same-path re-delivery
 * (a regenerated file) re-keys the stage body by. */
export interface ResolvedArtifact {
  artifact: TurnArtifact;
  delivery: number;
}

/** Look up a manifest entry by its absolute path (the viewed file's thin
 * reference, ADR-0124 Decision 3). Tail-first like the result scans: the
 * same path re-delivered by a later turn resolves to that turn's entry --
 * the newest delivery owns the display facts. The owning turn's thread
 * position rides along as `delivery`. null when no turn in the thread
 * carries the path (the manifest is settle-frozen and the thread is
 * append-only, so this is a foreign view, not a GC race). */
export function findArtifact(
  thread: ThreadEntry[],
  path: string,
): ResolvedArtifact | null {
  for (let i = thread.length - 1; i >= 0; i--) {
    const entry = thread[i];
    if (entry.entry !== "Turn") continue;
    const hit = entry.data.artifacts?.find((a) => a.path === path);
    if (hit) return { artifact: hit, delivery: i };
  }
  return null;
}

/** The auto-open candidate (ADR-0124 Decision 3): the LATEST turn carrying a
 * non-empty manifest, scanned tail-first. Non-artifact turns are skipped
 * like the result scans -- a trailing turn that delivered nothing never
 * re-arms an older turn's auto-open. */
export interface ArtifactAutoOpenCandidate {
  /** The one-shot consumption key: the owning turn's thread position plus
   * the manifest's paths in order. The same candidate arriving again (a
   * rerender, a duplicate refetch) never re-consumes; a fresh delivery -- a
   * new turn, even one re-delivering the same paths (a regenerated file) --
   * does. */
  signature: string;
  /** The manifest's primary -- the first entry (#1090: derived order, never
   * a stored flag). */
  primaryPath: string;
  /** The candidate turn ALSO materialized a result: the existing promotion
   * semantics own the stage (the view follows the produced result), so the
   * artifact auto-open must not steal it. */
  turnMaterialized: boolean;
}

export function latestArtifactCandidate(
  thread: ThreadEntry[],
): ArtifactAutoOpenCandidate | null {
  for (let i = thread.length - 1; i >= 0; i--) {
    const entry = thread[i];
    if (entry.entry !== "Turn") continue;
    const artifacts = entry.data.artifacts;
    if (artifacts === undefined || artifacts.length === 0) continue;
    return {
      // The owning turn's thread position leads: the thread is append-only,
      // so the position is the delivery's stable identity -- a refetch
      // rebuilding the array keeps it (still deduped) while a fresh turn
      // re-delivering the same paths yields a new signature and re-arms.
      signature: `${i}:${artifacts.map((a) => a.path).join("\n")}`,
      primaryPath: artifacts[0].path,
      turnMaterialized: entry.data.outcome.kind === "Materialized",
    };
  }
  return null;
}

/** What the right sidebar "result" area shows (ADR-0062 R2 two-state, calibrated
 * by ADR-0114; extended by ADR-0124 Decision 3; the hero member retired with
 * ADR-0155 -- nothing viewable now derives null, the "no result tab" fact):
 *  - `result`: the user selected a Materialized result (now or in the past)
 *    and its payload resolves from the thread -- show its chart + table.
 *  - `file`: the user selected a delivered artifact and its manifest entry
 *    resolves from the thread -- show it per the render matrix (Decision 4).
 * Non-materialized turns (B/C/D) still never reach the right sidebar on their
 * own; their read surface is the rail (ADR-0103) -- an artifact they
 * delivered reaches it only through the view selection. */
export type RightSidebarContent =
  | {
    kind: "result";
    referenceName: string;
    assumption: string | null;
    viz: VizSpec | null;
    /** Issue #758: the question that produced this result -- the stale
     *  banner's rerun fires it. Always present on the result branch: the
     *  branch implies the payload resolved, and the payload carries it. */
    question: string;
    staleAnchor: StaleAnchor | null;
    /** Issue #757: the viewed result is not the latest Materialized turn's
     *  primary -- the user is looking at a past result. A derived fact, not a
     *  state (ADR-0114): a trailing B/C/D turn does not flag the view as
     *  historical, and a non-tail promotion of the latest turn does. */
    viewingHistory: boolean;
  }
  | {
    kind: "file";
    /** The manifest entry's absolute path -- the view's identity. */
    path: string;
    /** The entry's display name (ADR-0124 Decision 2). */
    fileName: string;
    /** The render matrix branch for this path (Decision 4). */
    render: ArtifactRenderKind;
    /** The delivering turn's thread position -- the stage's content
     *  identity: a re-delivery of the same path (a regenerated file) re-keys
     *  the stage so the body re-reads the file off disk. */
    delivery: number;
  }
  | {
    kind: "viz";
    /** The fence's raw body text (issue #1093) -- the view's identity and
     *  the chart's whole input (decoded by the stage view like a fence). */
    spec: string;
  };

/** The session's Materialized-result index (ADR-0155's start tab): one entry
 * per Materialized turn, newest first, carrying the turn's primary (the
 * promotion chain's tail, ADR-0084) and the producing question -- the
 * human-readable label the rail showed for the same turn. Promotion-less
 * Materialized turns are skipped (nothing to open); the row count is the
 * start tab's recent-results section's whole input, derived so it can never
 * drift from the thread. */
export interface RecentResult {
  referenceName: string;
  question: string;
}

export function listRecentResults(thread: ThreadEntry[]): RecentResult[] {
  const results: RecentResult[] = [];
  for (let i = thread.length - 1; i >= 0; i--) {
    const entry = thread[i];
    if (entry.entry !== "Turn") continue;
    const { outcome } = entry.data;
    if (outcome.kind !== "Materialized") continue;
    const primary = outcome.data.promotions[outcome.data.promotions.length - 1];
    if (!primary) continue;
    results.push({
      referenceName: primary.dataset.reference_name,
      question: entry.data.question,
    });
  }
  return results;
}

/** Derive what one result-shaped active tab shows (ADR-0062 R2, ADR-0114;
 * hero retired by ADR-0155; calibrated by #1689 -- the single viewed slot
 * became per-tab identity, so this derives ONE tab's stage content and the
 * caller maps its active tab onto `viewedResult`). Pure in (thread,
 * viewedResult, staleByReference) -- the caller supplies the stale map
 * derived from the working-set query (runtime truth, ADR-0051), so this
 * function reads no queries itself. null when the tab's target is missing
 * from the thread (optimistic append race, GC'd result) -- a transient the
 * panel answers by not mounting; the real disappearance closes the tab via
 * `pruneTabs`. */
export function deriveRightSidebarContent(
  thread: ThreadEntry[],
  viewedResult: ViewedResult | null,
  staleByReference: ReadonlyMap<string, StaleAnchor>,
): RightSidebarContent | null {
  if (viewedResult) {
    if (viewedResult.kind === "viz") {
      // Issue #1093: the fence chart's own stage branch. The spec body is
      // self-contained (ADR-0120), so the view resolves unconditionally --
      // there is no thread lookup that could miss, and no payload facts
      // (assumption / question / stale anchor) exist for a fence chart.
      return { kind: "viz", spec: viewedResult.spec };
    }
    if (viewedResult.kind === "file") {
      const resolved = findArtifact(thread, viewedResult.path);
      if (resolved) {
        return {
          kind: "file",
          path: resolved.artifact.path,
          fileName: resolved.artifact.file_name,
          render: artifactRenderKind(resolved.artifact.path),
          delivery: resolved.delivery,
        };
      }
      // The view names a path no turn in the thread carries (a foreign /
      // hand-set view). Fall through to null rather than render a file whose
      // manifest entry we cannot resolve.
    } else {
      const payload = findMaterializedPayload(thread, viewedResult.referenceName);
      if (payload) {
        return {
          kind: "result",
          referenceName: viewedResult.referenceName,
          assumption: payload.assumption,
          viz: payload.viz,
          question: payload.question,
          staleAnchor: staleByReference.get(viewedResult.referenceName) ?? null,
          // The result branch implies the thread materialized SOMETHING, so the
          // latest primary resolves; the comparison still holds when it
          // wouldn't (any non-null name !== null).
          viewingHistory: viewedResult.referenceName !== findLatestMaterializedPrimary(thread),
        };
      }
      // viewedResult points at a turn not currently in the thread (optimistic
      // append race, or the result was GC'd). Fall through to null rather than
      // render a result whose rows/viz we cannot resolve.
    }
  }
  return null;
}

/** The working-set detail target (issue #792): an explicit pick wins while
 * it still resolves; a pick that no longer does (the dataset was deleted)
 * falls back to the ACTIVE dataset (server truth, ADR-0051),
 * then to the first list item. While the list is non-empty the detail always
 * shows SOMETHING -- the empty working set is the empty-state card, never a
 * placeholder detail pane. Pure in (datasets, selected, activeName). */
// Generic over the row shape (issue #1597): the session face passes the
// provenance-carrying list rows, the manifest face passes plain descriptors --
// the resolution preserves whichever row type the caller holds.
export function resolveWorkingSetDetail<T extends DatasetDescriptor>(
  datasets: T[],
  selected: string | null,
  activeName: string | null,
): T | null {
  const byName = (name: string | null) =>
    name === null ? undefined : datasets.find((d) => d.reference_name === name);
  return byName(selected) ?? byName(activeName) ?? datasets[0] ?? null;
}
