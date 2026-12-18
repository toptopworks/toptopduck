// The plugins pane's row feedback state machine (issue #1803). ONE module owns
// every per-row check / up-to-date / repair / error rule and the pane-level
// error line; the pane feeds it events and renders its slices. This header is
// the authoritative narrative for those rules.
//
// Keying: row feedback is keyed by plugin id (issue #1775). One row's action
// must not erase another row's in-flight check, up-to-date mark, repair
// spinner, or error -- per-row actions make concurrent rows the normal
// workflow. The deliberate exceptions are listed in the write ledger below.
//
// Digest generation (issues #1799/#1801): a check response describes the
// content the check started on. `checkLanded` carries the row digest captured
// at click time and the row digest current when the response landed. For an
// available response, a mismatch means the row's content changed mid-check, so
// the response is discarded and the review face must not open -- the user
// re-runs the check for a fresh one; `shouldOpenReview` holds that decision,
// and it is the Section's only question. For an unchanged response the mark is
// keyed to the digest the check matched, not the row's digest now: a rollback
// that landed mid-check leaves the two different, and the stale mark must stay
// hidden (the render compares the mark with the row's current digest) instead
// of hiding the fact that an update is still available.
//
// Dead ids (issue #1777): a rejection that lands after its plugin was
// uninstalled must not write feedback onto an id that no longer exists, or a
// later install reusing the id would revive the stale error. `checkFailed`
// and `repairFailed` therefore carry whether the plugin is still present.
// A vanished success response likewise writes nothing; the Section re-reads
// the listing instead.
//
// Write ledger (`writeLanded`): what a successful write does to row slots.
//   rollback  -- clear that row's up-to-date mark. Unconditional: a rollback
//                can keep the same version string while changing content, so a
//                version comparison would leave a lying mark.
//   uninstall -- clear all four slots for that id (check / mark / repair /
//                error): a reinstall reuses the same id and would otherwise
//                revive the old row's feedback.
//   update    -- clear EVERY row's up-to-date mark; the marks are transient
//                check feedback and the pane re-reads the listing right after.
//   toggle / repair / reset / install -- no row-slot change.
//
// This module is deliberately dependency-free (no react, no react-query, no
// api): the reducer and its predicate are plain functions tested directly.

export interface PluginRowState {
  /** Ids with a check in flight. */
  checking: Record<string, true>;
  /** Id -> the content digest the check matched (issues #1799/#1801). */
  upToDate: Record<string, string>;
  /** Ids with a repair in flight. */
  repairing: Record<string, true>;
  /** Id -> the row's failure text. */
  rowErrors: Record<string, string>;
  /** The pane-level error line: the most recent failed action owns it
   *  (issue #1775); the listing read is the fallback in the pane. */
  paneError: unknown;
}

export const initialPluginRowState: PluginRowState = {
  checking: {},
  upToDate: {},
  repairing: {},
  rowErrors: {},
  paneError: null,
};

export type PluginRowEvent =
  | { type: "checkStarted"; id: string }
  | {
    type: "checkLanded";
    id: string;
    /** The row's content digest when the check was clicked. */
    digestAtClick: string | undefined;
    /** The row's content digest when the response landed; undefined when
     *  the listing no longer holds the plugin. */
    currentDigest: string | undefined;
    available: boolean;
    /** The content digest the check matched. */
    checkDigest: string;
  }
  | { type: "checkFailed"; id: string; present: boolean; message: string }
  | { type: "repairStarted"; id: string }
  | { type: "repairFailed"; id: string; present: boolean; message: string }
  | { type: "repairSettled"; id: string }
  | { type: "writeLanded"; kind: "rollback" | "uninstall"; id: string }
  | {
    type: "writeLanded";
    kind: "toggle" | "update" | "repair" | "reset" | "install";
  }
  | { type: "paneWriteStarted" }
  | { type: "paneWriteFailed"; error: unknown }
  | { type: "rowErrorShown"; id: string; message: string }
  | { type: "rowErrorCleared"; id: string };

/** Drop one keyed entry, returning a new record. */
function clearEntry<T>(record: Record<string, T>, id: string): Record<string, T> {
  if (record[id] === undefined) return record;
  const next = { ...record };
  delete next[id];
  return next;
}

/** The one digest-generation comparison: both sides must hold a digest and
 *  they must be equal. */
function digestsMatch(
  digestAtClick: string | undefined,
  currentDigest: string | undefined,
): boolean {
  return digestAtClick !== undefined && digestAtClick === currentDigest;
}

/** Whether a landed, available check still describes the row's content and
 *  may open the review face (issues #1801). */
export function shouldOpenReview({
  available,
  digestAtClick,
  currentDigest,
}: Pick<
  Extract<PluginRowEvent, { type: "checkLanded" }>,
  "available" | "digestAtClick" | "currentDigest"
>): boolean {
  return available && digestsMatch(digestAtClick, currentDigest);
}

export function pluginRowReducer(
  state: PluginRowState,
  event: PluginRowEvent,
): PluginRowState {
  switch (event.type) {
    case "checkStarted":
      // Starting a check retires the row's previous result and failure.
      return {
        ...state,
        checking: { ...state.checking, [event.id]: true },
        upToDate: clearEntry(state.upToDate, event.id),
        rowErrors: clearEntry(state.rowErrors, event.id),
      };
    case "checkLanded": {
      const checking = clearEntry(state.checking, event.id);
      if (event.available || event.currentDigest === undefined) {
        // Whether the response may open the review face is
        // shouldOpenReview's call; row slots stay as they are. A vanished
        // row writes nothing either: the Section re-reads the listing.
        return { ...state, checking };
      }
      // Keyed to the digest the check matched, never the row's digest now.
      return {
        ...state,
        checking,
        upToDate: { ...state.upToDate, [event.id]: event.checkDigest },
      };
    }
    case "checkFailed":
      return {
        ...state,
        checking: clearEntry(state.checking, event.id),
        rowErrors: event.present
          ? { ...state.rowErrors, [event.id]: event.message }
          : state.rowErrors,
      };
    case "repairStarted":
      return {
        ...state,
        repairing: { ...state.repairing, [event.id]: true },
        rowErrors: clearEntry(state.rowErrors, event.id),
      };
    case "repairFailed":
      return {
        ...state,
        rowErrors: event.present
          ? { ...state.rowErrors, [event.id]: event.message }
          : state.rowErrors,
      };
    case "repairSettled":
      return { ...state, repairing: clearEntry(state.repairing, event.id) };
    case "writeLanded":
      switch (event.kind) {
        case "rollback":
          return { ...state, upToDate: clearEntry(state.upToDate, event.id) };
        case "uninstall":
          return {
            ...state,
            checking: clearEntry(state.checking, event.id),
            upToDate: clearEntry(state.upToDate, event.id),
            repairing: clearEntry(state.repairing, event.id),
            rowErrors: clearEntry(state.rowErrors, event.id),
          };
        case "update":
          return { ...state, upToDate: {} };
        default:
          return state;
      }
    case "paneWriteStarted":
      return { ...state, paneError: null };
    case "paneWriteFailed":
      return { ...state, paneError: event.error };
    case "rowErrorShown":
      return {
        ...state,
        rowErrors: { ...state.rowErrors, [event.id]: event.message },
      };
    case "rowErrorCleared":
      return { ...state, rowErrors: clearEntry(state.rowErrors, event.id) };
  }
}
