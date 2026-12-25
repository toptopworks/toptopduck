import { useMemo, useSyncExternalStore } from "react";

import type { StatsSnapshotPayload } from "../types/session";

// The in-flight turn's live stats channel (ADR-0164 Decision 7, issue #1890):
// the shell-level stats dock overlays the latest `StatsSnapshot` on the
// settled timeline sum, so the live value needs a per-session read/write store
// that reaches the dock without a second turn-progress listener. It rides its
// own module-level map -- NOT a TanStack Query cache leaf (the fake
// enabled:false query that used to serve as this channel coupled a transient
// event into the query cache and forced every reset path to drop it alongside
// the cache).
//
// Only the pane that owns a session writes its snapshot: useTurnFlow's phase
// listener filters `ev.session_id` and its liveRef guard drops late events,
// so the store is a plain last-write-wins slot per session. Clearing on
// submit / settle lives at the writer; teardown lives at the callers:
// `useShellSessions.unmountOpen` (close / delete), and App's error boundaries
// (shell reset -> clearAllLiveStats, session reset -> clearLiveStats). One
// deliberate exclusion: SessionPane's region retry resets the session query
// prefix but does NOT clear here -- mid-turn the snapshot is still true (the
// ask-end finally clears it), and the old prefix cleanup's overlay flicker
// was an accident of transport, not a contract.

const snapshots = new Map<string, StatsSnapshotPayload>();
const listeners = new Map<string, Set<() => void>>();

function notify(sessionId: string): void {
  const subs = listeners.get(sessionId);
  if (subs == null) return;
  // Copy: a listener may unsubscribe during notification.
  for (const cb of [...subs]) cb();
}

function subscribeSession(
  sessionId: string,
  onStoreChange: () => void,
): () => void {
  let subs = listeners.get(sessionId);
  if (subs == null) {
    subs = new Set();
    listeners.set(sessionId, subs);
  }
  subs.add(onStoreChange);
  return () => {
    const current = listeners.get(sessionId);
    if (current == null) return;
    current.delete(onStoreChange);
    if (current.size === 0) listeners.delete(sessionId);
  };
}

/** Overwrite the session's live snapshot and notify its subscribers. */
export function publishLiveStats(
  sessionId: string,
  snapshot: StatsSnapshotPayload,
): void {
  snapshots.set(sessionId, snapshot);
  notify(sessionId);
}

/** Drop the session's live snapshot and notify its subscribers. */
export function clearLiveStats(sessionId: string): void {
  snapshots.delete(sessionId);
  notify(sessionId);
}

/** Drop every session's live snapshot and notify all subscribers. */
export function clearAllLiveStats(): void {
  snapshots.clear();
  for (const sessionId of [...listeners.keys()]) notify(sessionId);
}

/** Read the current live snapshot; null session / absent reads null. */
export function getLiveStats(
  sessionId: string | null,
): StatsSnapshotPayload | null {
  if (sessionId == null) return null;
  return snapshots.get(sessionId) ?? null;
}

const NO_OP_SUBSCRIBE = () => () => {};
const NULL_SNAPSHOT = (): StatsSnapshotPayload | null => null;

/** Subscribe a component to one session's live snapshot. The null session
 *  reads null without registering a listener. */
export function useLiveStats(
  sessionId: string | null,
): StatsSnapshotPayload | null {
  const subscribe = useMemo(
    () =>
      sessionId == null
        ? NO_OP_SUBSCRIBE
        : (onStoreChange: () => void) =>
            subscribeSession(sessionId, onStoreChange),
    [sessionId],
  );
  const getSnapshot = useMemo(
    () =>
      sessionId == null
        ? NULL_SNAPSHOT
        : (): StatsSnapshotPayload | null => getLiveStats(sessionId),
    [sessionId],
  );
  return useSyncExternalStore(subscribe, getSnapshot);
}
