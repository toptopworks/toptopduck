// Pure trigger/query/insert algebra for the composer "@" reference picker
// (ADR-0160 D3/D4/D6). The trigger boundary is a TOKEN boundary -- the text
// start or a whitespace before the "@" -- not the skill picker's line-start
// rule: "@" names something inside a sentence ("对比 @sales 和 @orders"),
// and an email-like "foo@bar" must never open the panel. The insertion is
// free text: it rewrites the trigger span only, no chip and no staging.
import { searchMatcher } from "../../lib/searchMatcher";
import type { MentionDatasetRow } from "../../types/dataset";
import type { WorkspaceReferenceRow } from "../../types/workspace-reference";

export const MENTION_TRIGGER = "@";

/** A dataset candidate: the session-side reference name is the insertion. */
export type MentionDatasetCandidate = MentionDatasetRow & { kind: "dataset" };

/** A workspace file/directory candidate: the relative path is the insertion. */
export type MentionFileCandidate = WorkspaceReferenceRow & { kind: "file" };

export type MentionRow = MentionDatasetCandidate | MentionFileCandidate;

export function datasetCandidate(
  row: MentionDatasetRow,
): MentionDatasetCandidate {
  return { ...row, kind: "dataset" };
}

export function fileCandidate(
  row: WorkspaceReferenceRow,
): MentionFileCandidate {
  return { ...row, kind: "file" };
}

export interface MentionTrigger {
  /** Index of the "@" inside the draft value. */
  triggerIndex: number;
}

/** Detect a freshly typed "@": the char at `cursor - 1` must be "@" and sit
 *  at a token boundary (text start, or right after whitespace). */
export function detectMentionTrigger(
  value: string,
  cursor: number,
): MentionTrigger | null {
  if (cursor <= 0) return null;
  const index = cursor - 1;
  if (value[index] !== MENTION_TRIGGER) return null;
  if (index > 0 && !/\s/.test(value[index - 1])) return null;
  return { triggerIndex: index };
}

/** Recompute the filter query while the panel is open: the text between the
 *  trigger and the caret. Returns null to CLOSE the panel -- the trigger was
 *  deleted, the caret moved before it, or the region crossed a newline (the
 *  query is single-line by contract). */
export function readMentionQuery(
  value: string,
  trigger: MentionTrigger,
  cursor: number,
): string | null {
  if (value[trigger.triggerIndex] !== MENTION_TRIGGER) return null;
  if (cursor <= trigger.triggerIndex) return null;
  const query = value.slice(trigger.triggerIndex + 1, cursor);
  if (query.includes("\n")) return null;
  return query;
}

/** The free text a pick inserts, after the "@": a dataset's reference name,
 *  or a file path -- quoted when it contains whitespace, with a trailing
 *  slash for directories (the path is a boundary the model reads, not a
 *  structured payload). */
export function mentionRowInsertion(row: MentionRow): string {
  if (row.kind === "dataset") return row.reference_name;
  const body = row.is_dir ? `${row.path}/` : row.path;
  return /\s/.test(row.path) ? `"${body}"` : body;
}

/** Case-insensitive substring filter over the display label and the
 *  reference name (datasets) or the basename and the relative path (files)
 *  -- the shared search matcher, so the picker's filter and highlighting
 *  agree by construction. */
export function filterMentionRows(
  rows: readonly MentionRow[],
  query: string,
): MentionRow[] {
  const matches = searchMatcher(query);
  return rows.filter((row) =>
    row.kind === "dataset"
      ? matches(row.display_name) || matches(row.reference_name)
      : matches(row.name) || matches(row.path),
  );
}

/** Replace the trigger span with the `@<insertion>` token and one trailing
 *  space -- the pick is a word the user keeps typing after, so a pick at the
 *  end of the draft must leave a separator too. An existing whitespace right
 *  after the span is not doubled. Returns the new draft and the caret
 *  position right after the inserted token and its space. */
export function insertMention(
  value: string,
  triggerIndex: number,
  end: number,
  insertion: string,
): { value: string; cursor: number } {
  const token = `${MENTION_TRIGGER}${insertion}`;
  const after = value.slice(end);
  const inserted = /^\s/.test(after) ? token : `${token} `;
  return {
    value: value.slice(0, triggerIndex) + inserted + after,
    cursor: triggerIndex + inserted.length,
  };
}
