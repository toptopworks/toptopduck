import type { RefObject } from "react";
import { log } from "../lib/log";

// ADR-0092 (#500) / ADR-0157: consume the pending payloads carried by a
// minted session from the cold-start bar submit. The consumed callbacks clear
// the shell props UPFRONT (onIngestConsumed / onQuestionConsumed) so a pane
// remount cannot re-fire; consumedRef dedups the payload KEY against a React
// StrictMode dev double-invoke / a re-render that lands before the clear
// does (the same shape as the retired useIngestFlow consumption effect --
// dedup-only, NO cleanup: a cleanup cancel would fire when the upfront clear
// flips the props and kill the in-flight consumption). Ordering is the
// contract: DIRECTORIES ingest FIRST (the reference-form face has no
// guidance branch; a directory failure stops the chain before the file
// batch and seeds the un-consumed staging back), then the file batch --
// so the first turn sees the loaded sources; the question fires only
// when the whole chain loaded. A NeedsGuidance PARKS the batch on the
// guidance dialog (#748): the window verdict stays pending until the queue
// drains or halts
// terminally, so the auto-ask cannot fire underneath the dialog. A terminal
// halt settles the verdict false and hands the question back to the bar
// draft via onSeedDraft so it is never silently lost. The #991 atomic
// rollback rides the same halt: the staged invocations seed back into the
// staging too, so a resubmit carries both (the question to the draft, the
// names to the staging), never the question alone. A directory-leg failure
// additionally seeds the failed and un-attempted directories AND the
// un-started files back into the composer staging through onSeedData --
// nothing of the submit is lost.
//
// Since #1500 the held question's EXIT is owned by the composer queue slot
// (useComposerQueue): the whole chain (directories + files) arms ONE queue
// window (runCommitChain below) and the held question occupies the slot at
// arming time (the slot's settle fires it on a full load and seeds it back
// through onSeedDraft / onSeedInvocations on a halt), so the chain itself
// neither awaits the verdict nor asks, and a bar submit during the chain
// window lands in the SAME single slot -- inert while occupied, so the
// session can never carry two pending questions at once. A files-only
// payload just arms the window (the empty slot's settle is a no-op exit). A
// bare question (no data) has no window to hold behind, so it asks directly.
// ask catches its own failures internally (sets the session error state)
// and never intentionally rejects; the `.catch` below is a defensive log so
// an unexpected throw surfaces instead of becoming an unhandled rejection.
export type PendingPayloadDeps = {
  /** The staged directories riding the mint (ADR-0157): the commit chain's
   *  leading leg, declared ahead of the file list to read in ingest order. */
  directories: string[];
  paths: string[];
  question: string | null;
  invocations: string[];
  /** One-shot dedup state, held by the caller (a React ref in the pane). */
  consumedRef: RefObject<string | null>;
  onIngestConsumed: () => void;
  onQuestionConsumed: () => void;
  /** The RAW multi-file ingest (useIngestFlow's handleIngestMany): the
   *  commit chain arms its own single window around directories + files,
   *  so the tracked wrapper must NOT be passed here (a nested arming would
   *  steal the window identity from the chain's flight). */
  ingestMany: (paths: string[]) => Promise<boolean>;
  /** The directory leg's boolean verdict (useIngestFlow's
   *  handleIngestDirectory) -- one directory per call. */
  ingestDirectories: (path: string) => Promise<boolean>;
  /** Occupy the queue slot with the held question (#1500): the settle exits
   *  fire it exactly like a bar submit, so the chain neither awaits the
   *  verdict nor asks itself. */
  hold: (question: string, invocations: string[]) => void;
  /** The queue's single arming entry (#1523): the chain arms the ONE window
   *  whose verdict runs directories-then-files. */
  armWindow: (verdict: () => Promise<boolean>) => void;
  /** The directory-leg failure's data seed-back (ADR-0157): the staged
   *  directories AND the un-started files return to the composer staging
   *  (merge-unique), so a resubmit carries the whole intent. */
  onSeedData: (directories: readonly string[], files: readonly string[]) => void;
  ask: (question: string, invocations: string[]) => Promise<void>;
};

/** The commit chain (ADR-0157): directories first (no guidance branch; a
 *  false verdict stops the chain -- the banner owns the face, the data
 *  seeds back, the file batch never starts), then the raw file batch inside
 *  the SAME window (its park-on-guidance keeps the verdict pending, its
 *  halt resolves false). The question, when present, holds into the queue
 *  slot synchronously at arming -- the slot owns the exit (auto-send on a
 *  full load, seed-back on a halt), the chain neither awaits nor asks.
 *  Shared by BOTH arming routes: the minted session's mount consumption
 *  (consumePendingPayload) and the in-session submit's
 *  ComposerSessionFields.handleDataCommit -- one body, one ordering
 *  contract. The arming and the hold are adjacent synchronous statements:
 *  the slot is occupied before any settle continuation can run. */
export function runCommitChain(deps: {
  directories: readonly string[];
  files: readonly string[];
  question: string | null;
  invocations: string[];
  /** The SINGLE-directory ingest (useIngestFlow's handleIngestDirectory):
   *  the chain runs the directories sequentially -- the session lock
   *  serializes them anyway. */
  ingestDirectories: (path: string) => Promise<boolean>;
  ingestMany: (paths: string[]) => Promise<boolean>;
  armWindow: (verdict: () => Promise<boolean>) => void;
  hold: (question: string, invocations: string[]) => void;
  /** The directory-leg failure's seed-back: the FAILED directory and every
   *  un-attempted one return (succeeded directories stay consumed -- they
   *  are working-set assets now), plus the whole un-started file list.
   *  Keeping the failed directory staged is the AC's shape: the user removes
   *  the problem chip and resubmits. */
  onSeedData: (directories: readonly string[], files: readonly string[]) => void;
}): void {
  const {
    directories, files, question, invocations,
    ingestDirectories, ingestMany, armWindow, hold, onSeedData,
  } = deps;
  if (directories.length === 0 && files.length === 0) return;
  const verdict = async (): Promise<boolean> => {
    for (let i = 0; i < directories.length; i += 1) {
      const dirsLoaded = await ingestDirectories(directories[i]);
      if (!dirsLoaded) {
        // Directory leg failed (zero parquet / schema mismatch / IPC
        // reject): the chain stops HERE -- the banner is already up
        // (useIngestFlow's Error routing), the file batch never starts,
        // and the failed directory + the rest of the staging return for a
        // corrected resubmit.
        onSeedData(directories.slice(i), files);
        return false;
      }
    }
    if (files.length > 0) return await ingestMany([...files]);
    return true;
  };
  armWindow(verdict);
  if (question !== null && question !== "") hold(question, invocations);
}

export async function consumePendingPayload(deps: PendingPayloadDeps): Promise<void> {
  const {
    directories, paths, question, invocations, consumedRef,
    onIngestConsumed, onQuestionConsumed,
    ingestDirectories, ingestMany, armWindow, hold, onSeedData, ask,
  } = deps;
  if (paths.length === 0 && directories.length === 0 && question === null) return;
  // JSON.stringify makes the (paths, directories, question, invocations)
  // tuple collision-free without an ad-hoc separator character.
  const key = JSON.stringify([paths, directories, question, invocations]);
  if (consumedRef.current === key) return;
  consumedRef.current = key;
  if (paths.length > 0 || directories.length > 0) onIngestConsumed();
  if (question !== null) onQuestionConsumed();
  if (paths.length > 0 || directories.length > 0) {
    // The unified commit chain (ADR-0157): directories -> files -> held
    // question, one queue window. A question-less payload arms the window
    // alone (the empty slot's settle is a no-op exit).
    runCommitChain({
      directories, files: paths, question, invocations,
      ingestDirectories, ingestMany, armWindow, hold, onSeedData,
    });
    return;
  }
  if (question !== null) {
    // ADR-0119: the staged names are the first ask's user invocations --
    // they ride the ask itself (submit-time materialization), so the
    // minted session's first turn carries the picks with no per-session
    // state.
    void ask(question, invocations).catch((e) =>
      log.error("pendingPayload", "pendingQuestion ask threw unexpectedly", e),
    );
  }
}
