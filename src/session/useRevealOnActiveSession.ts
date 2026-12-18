// Reveal hook for active-session sidebar expansion (issue #1833): when the
// active session changes to one that lives in a known target (an explicit
// workspace), call `onReveal(target)` so the owning group / section opens.
//
// Keying rules:
// - The trigger is the ACTIVE SESSION ID, not the target. A manual fold while
//   the same session stays active holds, even when the target briefly reads
//   null (a workspace-listing refresh) and comes back.
// - Switching to another active session re-arms the reveal; returning to the
//   first session reveals again.
// - A target that resolves late (the workspace listing lands after the
//   activation) still reveals, because the effect re-runs on target changes
//   while the id is still unrevealed.
//
// `onReveal` must be identity-stable (wrap in useCallback) so the effect only
// runs on activation / target changes.
//
// StrictMode posture: the dev double-invoked effect single-fires -- the
// second run takes the revealed-id latch's early return -- and the pure
// updaters make the double call idempotent anyway. A true remount reveals
// again off its fresh refs, which the permanently mounted sidebar never
// does outside an error-boundary recovery, where a re-reveal is the face
// the recovering user wants.
import { useEffect, useRef } from "react";

export function useRevealOnActiveSession(
  activeSessionId: string | null,
  target: string | null,
  onReveal: (target: string) => void,
): void {
  const lastSessionRef = useRef<string | null>(null);
  const revealedSessionRef = useRef<string | null>(null);
  useEffect(() => {
    if (lastSessionRef.current !== activeSessionId) {
      lastSessionRef.current = activeSessionId;
      revealedSessionRef.current = null;
    }
    if (activeSessionId === null || target === null) return;
    if (revealedSessionRef.current === activeSessionId) return;
    revealedSessionRef.current = activeSessionId;
    onReveal(target);
  }, [activeSessionId, target, onReveal]);
}
