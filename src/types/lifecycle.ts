// Source lifecycle shared kernel (issue #200): consumed across domains --
// thread (SourceLifecycleEvent in the timeline), dataset (StaleReason -- an
// independent union since the #1712 discard decoupling), and the UI
// (Thread.tsx render dispatch) -- so it lives as a shared leaf that neither
// dataset nor thread owns. Mirrors the Rust SourceLifecycleKind /
// SourceLifecycleEvent.

import type { RectifyProvenance, SourceKind } from "./dataset";

// Which kind of source lifecycle mutation produced an event (ADR-0040/0025).
// Mirrors the Rust SourceLifecycleKind as a bare variant string (like TextKind).
// Added = every ingest; Deleted = remove (issue #38); Replaced = re-upload
// under an existing reference name (issue #41, ADR-0025). A future kind that
// invalidates results must also gain its StaleReason arm by hand: the two
// unions are independent since #1712 (a discard is not a source event), so no
// derivation joins them.
export type SourceLifecycleKind = "Added" | "Deleted" | "Replaced";

// A source lifecycle event (ADR-0040): a user-driven mutation of the working
// set's source membership. Mirrors the Rust SourceLifecycleEvent. It is a
// first-class timeline slot but NOT a turn -- never enters the LLM window or
// advances result_N; the stale-cascade (ADR-0013) reads its kind to invalidate
// result_N entries.
export interface SourceLifecycleEvent {
  kind: SourceLifecycleKind;
  // Stable reference name (the identity SQL / recipe use).
  reference_name: string;
  // Readable label captured at event time, so a dataset can still be named
  // after it's removed (a Deleted event shows what was deleted).
  display_name: string;
  // The source's full spec at event time (ADR-0163 D3/D8): optional -- the v8
  // writer fills it on Added/Replaced/Deleted, migrated pre-v8 events omit it.
  // Data prerequisite for future branching; not rendered.
  source?: SourceRef;
}

// One source Dataset's portable reference (mirrors the Rust SourceRef, the
// source event's `source` snapshot and the recipe's `sources` entry).
export interface SourceRef {
  reference_name: string;
  display_name: string;
  source_path: string;
  relative_path?: string;
  rectify: RectifyProvenance;
  fingerprint: string;
  reader?: string;
  source_kind: SourceKind;
}
