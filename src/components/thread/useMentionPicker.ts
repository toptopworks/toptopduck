import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
} from "react";

import {
  listMentionDatasets,
  listWorkspaceDatasets,
  searchWorkspaceReferences,
} from "../../api";
import { log } from "../../lib/log";
import type { MentionDatasetRow } from "../../types/dataset";
import { clampHighlight } from "./skillPickerLogic";
import {
  datasetCandidate,
  detectMentionContext,
  detectMentionTrigger,
  fileCandidate,
  filterMentionRows,
  insertMention,
  mentionRowInsertion,
  readMentionQuery,
  stripReferenceQuotes,
  type MentionRow,
  type MentionTrigger,
} from "./mentionPickerLogic";

/** Where the "@" candidates come from: an active session (its working set +
 *  unmounted shared entries, session-side aliases, plus the session's bound
 *  workspace root for file rows), the cold start's staged workspace (the
 *  shared manifest, with the staged directory itself as the file root), or
 *  nowhere (the surface never opens). */
export type MentionSource =
  | { kind: "session"; sessionId: string; workspaceRoot: string | null }
  | { kind: "workspace"; workspace: string }
  | null;

/** The picker's render-time state, one variant per panel posture (the same
 *  collapsed-shape contract as the skill picker's snapshot). */
export type MentionPickerState =
  | { status: "closed" }
  | {
    status: "open";
    /** Filtered candidates; empty while loading. */
    rows: MentionRow[];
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

/** File rows are fetched per query, debounced; the limit is the picker's
 *  display scale, not a workspace-wide count. */
const FILE_SEARCH_DEBOUNCE_MS = 150;
const FILE_SEARCH_LIMIT = 50;

/** The state half of the composer "@" reference picker (ADR-0160 D3/D4/D6):
 *  owns the trigger state, the query, the highlight, and the candidate
 *  reads. Dataset rows are fetched once per open (a session's working set,
 *  or the cold start's shared manifest); file rows are fetched per query
 *  with a debounce and a per-query sequence that drops stale replies. Both
 *  stream into one flat row list -- datasets first, then files -- so the
 *  panel groups by kind while the keyboard keeps one continuous index.
 *  No standing subscription: closing drops everything, and a source that
 *  goes null mid-read closes the panel with it. */
export function useMentionPicker({
  source,
  setValue,
}: UseMentionPickerOpts) {
  const [trigger, setTrigger] = useState<MentionTrigger | null>(null);
  const [query, setQuery] = useState("");
  const [highlight, setHighlight] = useState(0);
  /** null = the dataset read is in flight for this open. */
  const [datasetRows, setDatasetRows] = useState<MentionRow[] | null>(null);
  const [fileRows, setFileRows] = useState<MentionRow[]>([]);
  /** The caret to restore after a selection rewrites the draft. */
  const [caret, setCaret] = useState<number | null>(null);

  const clearCaret = useCallback(() => setCaret(null), []);

  /** Open/source epoch: a close or source switch invalidates every reply. */
  const requestRef = useRef(0);
  /** Per-query file-search sequence: a newer query drops older replies. */
  const fileRequestRef = useRef(0);
  const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // The latest query, read by the async replies (which close a query that
  // no row matches without waiting for another keystroke).
  const queryRef = useRef("");
  const sourceRef = useRef(source);
  useEffect(() => {
    sourceRef.current = source;
  }, [source]);
  // Settled-source mirrors for the close-on-empty decision: state setters
  // are async, and the effect/reply callbacks need the just-arrived values.
  const datasetRowsRef = useRef<MentionRow[] | null>(null);
  const fileRowsRef = useRef<MentionRow[]>([]);
  /** A file search for the current query is scheduled or in flight. */
  const filePendingRef = useRef(false);

  // A primitive identity for the effect: App may build the source object
  // inline, and an object dep would refire the fetch on every render. The
  // workspace root joins the key so a session switch to another workspace
  // refetches the file rows.
  const sourceKey =
    source === null
      ? ""
      : source.kind === "session"
        ? `session:${source.sessionId}:${source.workspaceRoot ?? ""}`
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
    const epoch = ++requestRef.current;
    cancelFileTimer();
    datasetRowsRef.current = null;
    setDatasetRows(null);
    fileRowsRef.current = [];
    setFileRows([]);
    filePendingRef.current = false;
    const root = fileRoot(current);
    if (root !== null) {
      scheduleFileSearch(root, queryRef.current, epoch, { immediate: true });
    }
    loadDatasets(current).then(
      (rows) => {
        if (requestRef.current !== epoch) return;
        const mapped = rows.map(datasetCandidate);
        datasetRowsRef.current = mapped;
        setDatasetRows(mapped);
        closeIfSettledEmpty(epoch);
      },
      (e: unknown) => {
        if (requestRef.current !== epoch) return;
        // Contract: a failed read closes the panel and is recorded.
        log.warn("useMentionPicker", "candidate read failed; closing", e);
        reset();
      },
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps -- the effect is keyed on the trigger and the source identity; the helpers close over refs (request epochs, timers) and are intentionally not deps.
  }, [trigger, sourceKey]);

  // No timer survives unmount (a landed reply after unmount is harmless,
  // but the pending timeout would still fire).
  useEffect(() => cancelFileTimer, []);

  const filtered = useMemo(() => {
    if (trigger === null) return [];
    const merged = [...(datasetRows ?? []), ...fileRows];
    return filterMentionRows(merged, stripReferenceQuotes(query));
  }, [trigger, datasetRows, fileRows, query]);

  const highlightIndex =
    filtered.length === 0 ? null : Math.min(highlight, filtered.length - 1);

  function cancelFileTimer(): void {
    if (debounceRef.current !== null) {
      clearTimeout(debounceRef.current);
      debounceRef.current = null;
    }
  }

  function reset(): void {
    // Invalidate any in-flight read: its reply must not reopen a closed
    // panel.
    requestRef.current += 1;
    fileRequestRef.current += 1;
    cancelFileTimer();
    queryRef.current = "";
    filePendingRef.current = false;
    datasetRowsRef.current = null;
    fileRowsRef.current = [];
    setTrigger(null);
    setQuery("");
    setHighlight(0);
    setDatasetRows(null);
    setFileRows([]);
  }

  /** A file reply is stale when its open epoch or its per-query sequence
   *  moved (close, source switch, or a newer query). */
  function isStaleFileReply(epoch: number, id: number): boolean {
    return requestRef.current !== epoch || fileRequestRef.current !== id;
  }

  /** Debounce one file search for the current open. The per-query sequence
   *  invalidates older replies; the open epoch drops replies after a close
   *  or source switch. Pending is marked at SCHEDULE time, so the
   *  close-on-empty decision waits for the reply instead of closing on the
   *  stale row set. */
  function scheduleFileSearch(
    root: string,
    text: string,
    epoch: number,
    { immediate = false }: { immediate?: boolean } = {},
  ): void {
    cancelFileTimer();
    const id = ++fileRequestRef.current;
    filePendingRef.current = true;
    const fire = () => {
      debounceRef.current = null;
      if (isStaleFileReply(epoch, id)) return;
      searchWorkspaceReferences(
        root,
        stripReferenceQuotes(text),
        FILE_SEARCH_LIMIT,
      ).then(
        (rows) => {
          if (isStaleFileReply(epoch, id)) return;
          const mapped = rows.map(fileCandidate);
          fileRowsRef.current = mapped;
          filePendingRef.current = false;
          setFileRows(mapped);
          closeIfSettledEmpty(epoch);
        },
        (e: unknown) => {
          if (isStaleFileReply(epoch, id)) return;
          log.warn(
            "useMentionPicker",
            "workspace reference search failed; closing",
            e,
          );
          reset();
        },
      );
    };
    if (immediate) {
      fire();
    } else {
      debounceRef.current = setTimeout(fire, FILE_SEARCH_DEBOUNCE_MS);
    }
  }

  /** No-match closes the panel (ADR-0160 D6) rather than showing an empty
   *  face: Enter must reach the bar's normal submit path. Only a settled
   *  pair of sources decides -- a pending file search or a loading dataset
   *  read suppresses the close. */
  function closeIfSettledEmpty(epoch: number): void {
    if (requestRef.current !== epoch) return;
    if (datasetRowsRef.current === null || filePendingRef.current) return;
    const merged = [...datasetRowsRef.current, ...fileRowsRef.current];
    const effective = stripReferenceQuotes(queryRef.current);
    if (filterMentionRows(merged, effective).length === 0) {
      reset();
    }
  }

  /** Feed every textarea change: opens on a freshly typed token-boundary
   *  "@" or on an edit landing inside an existing reference token (the
   *  directory drill), and recomputes / closes the query region. */
  function handleChange(value: string, cursor: number): void {
    // No data source (no active session and no staged workspace): "@" is
    // plain text and never opens the panel.
    if (sourceRef.current === null) return;
    if (trigger === null) {
      // A fresh "@" opens empty; an edit that lands inside an existing token
      // (deleting the separator after a directory pick) reopens with the
      // token's text as the query (ADR-0160 D6 directory drill).
      const next =
        detectMentionTrigger(value, cursor) ??
        detectMentionContext(value, cursor);
      if (next) {
        const initialQuery = readMentionQuery(value, next, cursor) ?? "";
        queryRef.current = initialQuery;
        setTrigger(next);
        setQuery(initialQuery);
        setHighlight(0);
      }
      return;
    }
    const next = readMentionQuery(value, trigger, cursor);
    if (next === null) {
      reset();
      return;
    }
    queryRef.current = next;
    setQuery(next);
    const root = fileRoot(sourceRef.current);
    if (root !== null) {
      scheduleFileSearch(root, next, requestRef.current);
    }
    closeIfSettledEmpty(requestRef.current);
  }

  /** Selection: consume the stored trigger span, rewrite the draft as free
   *  text, and report the caret back to the bar. The caret gates that it
   *  still sits inside the stored span; an out-of-span caret closes without
   *  picking and leaves the draft untouched (the skill picker's contract). */
  function select(row: MentionRow, value: string, cursor: number): void {
    if (trigger === null) return;
    const end = trigger.triggerIndex + 1 + query.length;
    if (cursor < trigger.triggerIndex || cursor > end) {
      reset();
      return;
    }
    const next = insertMention(
      value,
      trigger.triggerIndex,
      end,
      mentionRowInsertion(row),
    );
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
          // The quote-stripped needle: the panel highlights the bare path
          // the row spells, not the insertion's quote boundary.
          query: stripReferenceQuotes(query),
          highlightIndex,
          loading: datasetRows === null,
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

/** The workspace root file rows resolve against, or null when this source
 *  has no workspace (a pure-chat session, an old recipe without the field). */
function fileRoot(source: Exclude<MentionSource, null>): string | null {
  return source.kind === "workspace" ? source.workspace : source.workspaceRoot;
}

/** Map the source to dataset rows. The workspace face (cold start) reads the
 *  same `listWorkspaceDatasets` command the workspace panel lists through;
 *  every shared row is a manifest entry, so its origin is always "shared". */
async function loadDatasets(
  source: Exclude<MentionSource, null>,
): Promise<MentionDatasetRow[]> {
  if (source.kind === "session") {
    return listMentionDatasets(source.sessionId);
  }
  const rows = await listWorkspaceDatasets(source.workspace);
  return rows.map((row) => ({
    reference_name: row.reference_name,
    display_name: row.display_name,
    provenance: "shared",
    is_active: false,
    file_missing: row.file_missing,
  }));
}
