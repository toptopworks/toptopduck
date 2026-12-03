import type { DatasetProvenance, StaleAnchor } from "../../types/dataset";

// Which row actions are available (issue #1712): the single mapping both the
// hover pill and the context menu read, so the two surfaces can never diverge.
// Rename is intentionally absent -- every row keeps it, so the surfaces render
// that action unconditionally. The gated actions derive from the row's
// provenance -- the same runtime-truth origin the badge uses
// (`provenanceFace`) -- plus its stale flag:
//
//   uploaded         live: replace + delete
//                    stale: delete (no replace)
//   materialized     live: discard (no replace/delete)
//                    stale: nothing (rename only)
//   directory_view   delete only (never replace; stale keeps delete)
//   shared           delete only (never replace; stale keeps delete)
//   undefined        replace + delete -- the workspace manifest face carries
//                    no provenance and no stale concept; its delete is a
//                    manifest edit, and its behaviour stays unchanged.
//
// `delete` means the source-removal path (`remove_source`); `discard` is the
// result soft-invalidation path (`discard_result`). A row never carries both.
export interface RowActions {
  replace: boolean;
  delete: boolean;
  discard: boolean;
}

export function rowActions(d: {
  provenance?: DatasetProvenance;
  stale?: StaleAnchor;
}): RowActions {
  const stale = d.stale !== undefined;
  switch (d.provenance) {
    case undefined:
      // The workspace manifest face: no origin and no stale axis, so the
      // pre-#1712 action set is the contract (spec: 维持现状).
      return { replace: true, delete: true, discard: false };
    case "uploaded":
      return stale
        ? { replace: false, delete: true, discard: false }
        : { replace: true, delete: true, discard: false };
    case "materialized":
      return stale
        ? { replace: false, delete: false, discard: false }
        : { replace: false, delete: false, discard: true };
    case "directory_view":
    case "shared":
      return { replace: false, delete: true, discard: false };
    default: {
      // Exhaustiveness guard (the provenanceFace posture): a future provenance
      // variant is a compile error instead of a silently action-less row.
      const unhandled: never = d.provenance;
      throw new Error(`Unhandled DatasetProvenance: ${JSON.stringify(unhandled)}`);
    }
  }
}
