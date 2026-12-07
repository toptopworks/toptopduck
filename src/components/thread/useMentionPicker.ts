import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";

import { listMentionDatasets, listWorkspaceDatasets } from "../../api";
import { log } from "../../lib/log";
import type { MentionDatasetRow } from "../../types/dataset";
import { clampHighlight } from "./skillPickerLogic";
import {
  detectMentionTrigger,
  filterMentionRows,
  insertMention,
  readMentionQuery,
  type MentionTrigger,
} from "./mentionPickerLogic";

/** Where the "@" candidates come from: an active session (its working set +
 *  unmounted shared entries, session-side aliases), the cold start's staged
 *  workspace (the shared manifest), or nowhere (the surface never opens). */
export type MentionSource =
  | { kind: "session"; sessionId: string }
  | { kind: "workspace"; workspace: string }
  | null;

/** The picker's render-time state, one variant per panel posture (the same
 *  collapsed-shape contract as the skill picker's snapshot). */
export type MentionPickerState =
  | { status: "closed" }
  | {
    status: "open";
    /** Filtered candidates; empty while loading. */
    rows: MentionDatasetRow[];
    query: string;
    /** null = no highlighted row (loading or empty filtered list). */
    highlightIndex: number | null;
    loading: boolean;
  };

export interface UseMentionPickerOpts {
  /** A null source is the whole surface's off switch: "@" stays plain text
   *  and no read fires. */
  source: MentionSource;
  /** Draft setter: a selection rewrites the trigger span through it. */
  setValue: (value: string) => void;
}

/** The state half of the composer "@" dataset picker (ADR-0160 D3/D6): owns
 *  the trigger state, the query, the highlight, and the candidate read.
 *  Candidates are fetched once per open and dropped on close -- no standing
 *  subscription; an in-flight reply for a closed/reopened panel is ignored
 *  by request id, and a source that goes null mid-read closes the panel
 *  with it. The workspace face rides the same `listWorkspaceDatasets`
 *  command the workspace panel uses (one listing path, no second source). */
export function useMentionPicker({
  source,
  setValue,
}: UseMentionPickerOpts) {
  const [trigger, setTrigger] = useState<MentionTrigger | null>(null);
  const [query, setQuery] = useState("");
  const [highlight, setHighlight] = useState(0);
  /** null = loading (a fetch is in flight for this open). */
  const [candidates, setCandidates] = useState<MentionDatasetRow[] | null>(null);
  /** The caret to restore after a selection rewrites the draft. */
  const [caret, setCaret] = useState<number | null>(null);

  const clearCaret = useCallback(() => setCaret(null), []);

  const requestRef = useRef(0);
  // The latest query, read by the async load reply (which closes a query
  // that no row matches without waiting for another keystroke).
  const queryRef = useRef("");
  const sourceRef = useRef(source);
  useEffect(() => {
    sourceRef.current = source;
  }, [source]);
  // A primitive identity for the effect: App may build the source object
  // inline, and an object dep would refire the fetch on every render.
  const sourceKey =
    source === null
      ? ""
      : source.kind === "session"
        ? `session:${source.sessionId}`
        : `workspace:${source.workspace}`;

  useEffect(() => {
    if (trigger === null) return;
    const current = sourceRef.current;
    if (current === null) {
      // The source died mid-read (session switched away, staged workspace
      // reset): close the panel and invalidate the in-flight reply
      // together. The stale guard alone would let the dead rows mount and
      // freeze the panel -- typing on a null source reaches no close path.
      reset();
      return;
    }
    const id = ++requestRef.current;
    setCandidates(null);
    loadCandidates(current).then(
      (rows) => {
        if (requestRef.current !== id) return;
        // No match for the query typed while loading: close (ADR-0160 D6).
        if (filterMentionRows(rows, queryRef.current).length === 0) {
          setTrigger(null);
          setCandidates(null);
          return;
        }
        setCandidates(rows);
      },
      (e: unknown) => {
        if (requestRef.current !== id) return;
        // Contract: a failed read closes the panel and is recorded.
        log.warn("useMentionPicker", "candidate read failed; closing", e);
        setTrigger(null);
        setCandidates(null);
      },
    );
  }, [trigger, sourceKey]);

  const filtered = useMemo(
    () => (trigger !== null && candidates !== null
      ? filterMentionRows(candidates, query)
      : []),
    [trigger, candidates, query],
  );

  const highlightIndex =
    filtered.length === 0 ? null : Math.min(highlight, filtered.length - 1);

  function reset(): void {
    // Invalidate any in-flight read: its reply must not reopen a closed panel.
    requestRef.current += 1;
    queryRef.current = "";
    setTrigger(null);
    setQuery("");
    setHighlight(0);
    setCandidates(null);
  }

  /** Feed every textarea change: opens on a freshly typed token-boundary
   *  "@" and recomputes / closes the query region. */
  function handleChange(value: string, cursor: number): void {
    // No data source (no active session and no staged workspace): "@" is
    // plain text and never opens the panel.
    if (sourceRef.current === null) return;
    if (trigger === null) {
      const next = detectMentionTrigger(value, cursor);
      if (next) {
        queryRef.current = "";
        setTrigger(next);
        setQuery("");
        setHighlight(0);
      }
      return;
    }
    const next = readMentionQuery(value, trigger, cursor);
    if (next === null) {
      reset();
      return;
    }
    // No-match closes the panel (ADR-0160 D6) rather than showing an empty
    // face: Enter must reach the bar's normal submit path. The loading face
    // is exempt -- the query may still narrow once the rows arrive, and the
    // load reply closes it then.
    if (
      candidates !== null &&
      filterMentionRows(candidates, next).length === 0
    ) {
      reset();
      return;
    }
    queryRef.current = next;
    setQuery(next);
  }

  /** Selection: consume the stored trigger span, rewrite the draft as free
   *  text, and report the caret back to the bar. The caret gates that it
   *  still sits inside the stored span; an out-of-span caret closes without
   *  picking and leaves the draft untouched (the skill picker's contract). */
  function select(row: MentionDatasetRow, value: string, cursor: number): void {
    if (trigger === null) return;
    const end = trigger.triggerIndex + 1 + query.length;
    if (cursor < trigger.triggerIndex || cursor > end) {
      reset();
      return;
    }
    const next = insertMention(value, trigger.triggerIndex, end, row.reference_name);
    setValue(next.value);
    setCaret(next.cursor);
    reset();
  }

  /** Route the panel's keys from the textarea. Returns true when consumed. */
  function handleKeyDown(e: KeyboardEvent<HTMLTextAreaElement>): boolean {
    if (trigger === null) return false;
    if (e.nativeEvent.isComposing) return false;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      if (highlightIndex === null) return true;
      setHighlight(
        clampHighlight(
          highlightIndex,
          e.key === "ArrowDown" ? 1 : -1,
          filtered.length,
        ),
      );
      return true;
    }
    if (e.key === "Enter" && !e.shiftKey) {
      // Panel open: Enter never submits (ADR-0160 D6). With no row to pick
      // (still loading, or the null-highlight face) it is a plain consumed
      // no-op; the no-match face has already closed the panel, where Enter
      // falls through to the bar's normal submit.
      e.preventDefault();
      if (highlightIndex !== null) {
        select(
          filtered[highlightIndex],
          e.currentTarget.value,
          e.currentTarget.selectionStart ?? e.currentTarget.value.length,
        );
      }
      return true;
    }
    if (e.key === "Escape") {
      // Esc keeps the trigger text (no draft mutation on close).
      e.preventDefault();
      reset();
      return true;
    }
    return false;
  }

  const state: MentionPickerState =
    trigger === null
      ? { status: "closed" }
      : {
          status: "open",
          rows: filtered,
          query,
          highlightIndex,
          loading: candidates === null,
        };

  return {
    state,
    caret,
    clearCaret,
    handleChange,
    handleKeyDown,
    select,
    setHighlight,
    close: reset,
  };
}

/** Map the source to picker rows. The workspace face (cold start) reads the
 *  same `listWorkspaceDatasets` command the workspace panel lists through;
 *  every shared row is a manifest entry, so its origin is always "shared". */
async function loadCandidates(source: Exclude<MentionSource, null>): Promise<MentionDatasetRow[]> {
  if (source.kind === "session") return listMentionDatasets(source.sessionId);
  const rows = await listWorkspaceDatasets(source.workspace);
  return rows.map((row) => ({
    reference_name: row.reference_name,
    display_name: row.display_name,
    provenance: "shared",
    is_active: false,
    file_missing: row.file_missing,
  }));
}
