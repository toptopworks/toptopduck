import type { ReactNode } from "react";

import { findQueryMatches, normalizeSearchQuery } from "./searchMatcher";

/** Split `text` around every case-insensitive occurrence of the trimmed
 *  query, wrapping each hit in a foreground span. An empty query returns the
 *  plain string -- no spans, no dimming. The needle and the haystack-side
 *  case folding are the shared search core's, so highlighting moves with
 *  matching if the core ever changes. Shared by every picker panel (skills,
 *  @ datasets) so the two list faces cannot diverge on what a hit looks
 *  like. */
export function highlightMatches(text: string, query: string): ReactNode {
  const q = normalizeSearchQuery(query);
  if (q === null) return text;
  const parts: ReactNode[] = [];
  let cursor = 0;
  for (const at of findQueryMatches(text, q)) {
    if (at > cursor) parts.push(text.slice(cursor, at));
    parts.push(
      <span key={at} className="text-foreground">
        {text.slice(at, at + q.length)}
      </span>,
    );
    cursor = at + q.length;
  }
  parts.push(text.slice(cursor));
  return parts;
}
