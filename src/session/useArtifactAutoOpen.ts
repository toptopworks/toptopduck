import { useEffect, useRef } from "react";
import { latestArtifactCandidate } from "./workspace";
import type { ThreadEntry } from "../types/thread";

// The artifact auto-open one-shot (ADR-0124 Decision 3, issue #1088): the
// latest turn carrying a manifest surfaces its primary file tab -- the
// delivered file is what the user asked to see. A turn that did BOTH opens
// both: the result tab stays on the strip (still one click away), the file
// tab takes the active pointer (the artifact takes the stage, #1724). The
// order is harmless either way -- the promotion opens its result tab at
// settle, the manifest lands with the turn-end refetch and moves the pointer
// after.
//
// Consumption is keyed by the candidate's signature (the owning turn's
// thread position + the manifest's paths) so the ONE candidate never fires
// twice however often it is re-seen -- a rerender, a refetch rebuilding the
// thread array, a late duplicate arrival -- while a fresh delivery re-arms,
// including a new turn re-delivering the same paths (a regenerated file:
// the position changes even though the paths don't). The consumption ref
// (not state): nothing renders off it, it only guards the transition -- the
// same shape as useRightSidebarCollapse's contentEverSeenRef.
//
// Resume posture mirrors #771: the first time the thread resolves WITH
// content, a session whose manifest already landed has nothing left to
// auto-open -- the one-shot spends silently, so a reopened session keeps its
// folded posture (the R5 resume landing is dataset-shaped only). A fresh
// session's optimistic append carries no manifest, so the init scan runs and
// spends nothing there -- the manifest lands with the turn-end refetch and
// auto-opens.
export function useArtifactAutoOpen(
  thread: ThreadEntry[],
  /** #1689: the composed delivery -- open the file's instance tab (and
   * surface the panel). The old selectFile + expand pair collapsed into one
   * seam when the view selection became the tab strip. */
  deliverFile: (path: string) => void,
): void {
  const consumedRef = useRef<string | null>(null);
  const initScanRef = useRef(false);

  useEffect(() => {
    if (initScanRef.current || thread.length === 0) return;
    initScanRef.current = true;
    const candidate = latestArtifactCandidate(thread);
    if (candidate !== null) {
      consumedRef.current = candidate.signature;
    }
  }, [thread]);

  useEffect(() => {
    const candidate = latestArtifactCandidate(thread);
    if (candidate === null) return;
    if (consumedRef.current === candidate.signature) return;
    consumedRef.current = candidate.signature;
    deliverFile(candidate.primaryPath);
  }, [thread, deliverFile]);
}
