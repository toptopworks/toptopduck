// Pure trigger/query/insert algebra for the composer "@" dataset picker
// (ADR-0160 D3/D6). The trigger boundary is a TOKEN boundary -- the text
// start or a whitespace before the "@" -- not the skill picker's line-start
// rule: "@" names something inside a sentence ("对比 @sales 和 @orders"),
// and an email-like "foo@bar" must never open the panel. The insertion is
// free text: it rewrites the trigger span only, no chip and no staging.
import { searchMatcher } from "../../lib/searchMatcher";
import type { MentionDatasetRow } from "../../types/dataset";

export const MENTION_TRIGGER = "@";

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

/** Case-insensitive substring filter over the display label and the
 *  reference name -- the shared search matcher, so the picker's filter and
 *  highlighting agree by construction. */
export function filterMentionRows(
  rows: readonly MentionDatasetRow[],
  query: string,
): MentionDatasetRow[] {
  const matches = searchMatcher(query);
  return rows.filter(
    (row) => matches(row.display_name) || matches(row.reference_name),
  );
}

/** Replace the trigger span with the `@<reference name>` token, appending a
 *  space only when non-whitespace text follows (so a mid-sentence pick keeps
 *  its trailing text separated without doubling an existing space, and a
 *  pick at the end adds nothing). Returns the new draft and the caret
 *  position right after the inserted token. */
export function insertMention(
  value: string,
  triggerIndex: number,
  end: number,
  referenceName: string,
): { value: string; cursor: number } {
  const token = `${MENTION_TRIGGER}${referenceName}`;
  const after = value.slice(end);
  const needsSpace = after !== "" && !/^\s/.test(after);
  const inserted = needsSpace ? `${token} ` : token;
  return {
    value: value.slice(0, triggerIndex) + inserted + after,
    cursor: triggerIndex + inserted.length,
  };
}
