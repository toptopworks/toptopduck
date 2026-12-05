// The result header's take-it-away affordances (issue #769): export the full
// result as CSV and copy the full result as TSV. Both pull every row through
// the core's full path (no display-page cap, no page stitching), both carry
// the header row, and both stay available on a stale result -- the rows are
// real, the staleness disclosure has already done its duty, and the payload
// is pure data with no status markers.
//
// Export opens the native save dialog first (the session-export precedent): a
// cancel is a quiet no-op -- no write, no error. Copy fetches the TSV text
// then writes the system clipboard, acknowledging in place with the shared
// copied-ack hook (CopyButton's glyph + tooltip flip, constant box, no
// toast). ONE busy flag covers both actions (no re-trigger, no concurrent
// full pulls; no progress bar by design). Failures surface through the
// caller's error lane (toAppError read semantics -> ResultView's ErrorBanner)
// -- never silent, never a fake ack, and logged to the plugin sink either
// way. A ResultActions instance is reused across result switches (the header
// remounts on nothing), so settle-time effects (the error lane, the copied
// ack) are dropped when the result they started from is no longer on screen
// -- a late failure lands on the result that started the pull, not whichever
// result the user switched to.
//
// Full-pull guardrails (issue #779): a pull over the backend confirm
// threshold refuses with TooLarge, which parks the confirm dialog here (the
// re-send passes confirmed, reusing the destination the user already chose
// for export); a pull stopped through the session's cancel token ends with
// Cancelled, a quiet no-op like the save-dialog cancel -- the user asked for
// it, so neither the error lane nor an ack fires. While a pull is busy both
// buttons become stop entries: the cancel token fires without the session
// lock (ADR-0021), so the stop lands even while the pull itself holds it,
// and the row loop observes the flag within one row.
//
// i18n (ADR-0052): the shared "Copied" flip reuses thread.copy.copied's id;
// the idle labels and the confirm dialog's title/body are this file's own
// literals for @formatjs/cli extract; the stop/cancel/continue labels reuse
// the shared common.* ids (removing this file does not retire those keys).

import { useEffect, useRef, useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";
import { save as saveDialog } from "@tauri-apps/plugin-dialog";
import { Check, Copy, Download, Square } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { useCopiedAck } from "./useCopiedAck";
import { useTooltipPointerLeg } from "./useTooltipPointerLeg";
import { cancelQuery, exportRowsCsv, readRowsTsv } from "../../api";
import { classifyFullPullRejection } from "../../lib/error-presentation";
import { log } from "../../lib/log";

// A TooLarge refusal parked on the confirm dialog (issue #779): which action
// to re-send with confirmed, the export destination (null for copy), and the
// row count the prompt quotes.
type PendingLargePull =
  | { action: "export"; dest: string; rowCount: number }
  | { action: "copy"; dest: null; rowCount: number };

export function ResultActions({
  sessionId,
  referenceName,
  onError,
  onBusyChange,
  visible = true,
}: {
  sessionId: string;
  referenceName: string;
  /** Failure lane: the caller wraps the reject with toAppError read semantics. */
  onError: (e: unknown) => void;
  /** Busy lift: the host keeps the group revealed while a pull runs so the
   * stop entry stays reachable off the table view. */
  onBusyChange?: (busy: boolean) => void;
  /** The group's actual visibility at the host: a copied ack landing while
   * hidden must not force its portal open from a collapsed anchor. */
  visible?: boolean;
}) {
  const intl = useIntl();
  // One busy flag covers both actions, so neither can re-trigger (or start
  // alongside the other) until the pull settles. Busy does NOT disable the
  // buttons: it flips them to stop entries (see stopPull).
  const [busy, setBusy] = useState(false);
  // The ack flag + hold timer live in the shared copied-ack hook; the copy
  // tooltip's natural open state (hover/focus intent) stays here, with the
  // copied ack ORing in to force it open for the hold window.
  const { copied, acknowledge } = useCopiedAck();
  const [tooltipOpen, setTooltipOpen] = useState(false);
  // The export tooltip is controlled with a pointer leg (the shared #1438
  // machine, useTooltipPointerLeg): the native save dialog and the TooLarge
  // confirm dialog both hand focus back to the trigger as a programmatic
  // focus, and Radix's tooltip opens on ANY focus -- without the leg the hint
  // pops back up after the overlay closes. A hover that re-enters fires
  // pointerenter and reopens the hint; one corner stays dark by design --
  // a pointer parked on the trigger through a keyboard-dismissed dialog never
  // re-enters and the pull-start clear has already falsified the marker, so
  // the hint returns only after the pointer actually leaves and comes back.
  // A keyboard-only focus never opens the hint (the sr-only span already
  // carries the same text as the tooltip, the ArtifactHeader precedent's
  // accepted cost).
  const [exportTipOpen, setExportTipOpen] = useState(false);
  const {
    attachTrigger: attachExportTrigger,
    onPointerEnter: onExportPointerEnter,
    isPointerOnTrigger: isExportPointerOnTrigger,
    clearPointer: clearExportPointer,
  } = useTooltipPointerLeg();
  // The parked TooLarge refusal awaiting the confirm dialog's decision.
  const [pendingLargePull, setPendingLargePull] = useState<PendingLargePull | null>(null);
  // Latest-props mirror: the handlers are async, so the props they closed over
  // at trigger time can go stale while a pull is in flight (the user switches
  // results under the reused instance); settle-time effects compare against
  // this mirror so a late failure or ack is dropped rather than misattributed.
  const currentRef = useRef({ sessionId, referenceName });
  useEffect(() => {
    currentRef.current = { sessionId, referenceName };
  });
  // The busy lift's report line: every busy transition tells the host, which
  // keeps the group revealed while a pull runs.
  useEffect(() => {
    onBusyChange?.(busy);
  }, [busy, onBusyChange]);
  const isStale = (at: { sessionId: string; referenceName: string }) =>
    currentRef.current.sessionId !== at.sessionId ||
    currentRef.current.referenceName !== at.referenceName;

  // One runner for both full pulls: busy flag, save dialog, stale guard,
  // TooLarge parking, cancel quieting, and the error lane live here once
  // (issue #769/#779). The export's save dialog runs on the first attempt
  // only -- a confirmed re-send reuses the destination the user already chose.
  // The picker phase deliberately carries no busy flag (the dialog is not a
  // pull), so this synchronous guard stands in for it: from the click until
  // the OS dialog's modality actually establishes, a second click would
  // otherwise start a second picker -- two stacked dialogs and, once both
  // resolve, two pulls.
  const pickerInFlightRef = useRef(false);

  async function runPull(action: "export" | "copy", confirmed: boolean, dest?: string | null) {
    if (pickerInFlightRef.current) return;
    const atStart = { sessionId, referenceName };
    // The overlay (save picker / TooLarge confirm) owns the pointer's truth
    // from here: a stale "on trigger" marker must not wave the close-time
    // focus restore through (the pointer can sit still over the trigger while
    // a keyboard-driven dialog closes).
    clearExportPointer();
    let target = dest ?? null;
    try {
      // Busy starts only once there is a pull to run: the save dialog is a
      // picker, not a pull. Flipping to the stop pair while the OS dialog is
      // up just showed two empty squares behind it -- and stopping would not
      // even dismiss that dialog.
      if (action === "export") {
        // Native save dialog; a cancel (null) is a quiet no-op -- no export,
        // no error surface.
        if (target === null) {
          pickerInFlightRef.current = true;
          try {
            target = await saveDialog({
              defaultPath: `${referenceName}.csv`,
              filters: [{ name: "CSV", extensions: ["csv"] }],
            });
          } finally {
            pickerInFlightRef.current = false;
          }
        }
        if (target === null) return;
        setBusy(true);
        await exportRowsCsv(atStart.sessionId, atStart.referenceName, target, confirmed);
      } else {
        setBusy(true);
        const tsv = await readRowsTsv(atStart.sessionId, atStart.referenceName, confirmed);
        await navigator.clipboard.writeText(tsv);
        if (!isStale(atStart)) acknowledge();
      }
    } catch (e) {
      const guardrail = classifyFullPullRejection(e);
      if (guardrail?.kind === "tooLarge") {
        log.info("ResultActions", "full-result pull refused by the confirm gate", e);
        if (action === "export") {
          if (target === null) {
            // Cannot happen: the export arm only pulls after a destination
            // resolved; the check keeps the parked type honest.
            return;
          }
          if (!isStale(atStart)) {
            setPendingLargePull({ action, dest: target, rowCount: guardrail.rowCount });
          }
        } else if (!isStale(atStart)) {
          setPendingLargePull({ action, dest: null, rowCount: guardrail.rowCount });
        }
      } else if (guardrail?.kind === "cancelled") {
        // Quiet end (the save-dialog cancel precedent): the user asked for
        // the stop, so neither the error lane nor an ack fires.
        log.info("ResultActions", `full-result ${action} cancelled`);
      } else {
        // Honest failure: the error lane carries the reason (the lane stays
        // diagnosable in the log sink too -- symmetric across both actions).
        log.warn("ResultActions", `full-result ${action} failed`, e);
        if (!isStale(atStart)) onError(e);
      }
    } finally {
      setBusy(false);
    }
  }

  // The confirm dialog's Continue: re-send with confirmed (issue #779). The
  // dialog is modal, so the result cannot have switched underneath it and
  // the current props are still the pull's own.
  function confirmLargePull() {
    const pending = pendingLargePull;
    setPendingLargePull(null);
    if (pending === null) return;
    void runPull(pending.action, true, pending.action === "export" ? pending.dest : null);
  }

  // Stop the in-flight pull: best-effort fire of the session's cancel token.
  // The token is read by the pull's row loop (within one row) and fires
  // without the session lock (ADR-0021), so this lands even while the pull
  // itself holds it. Either button works -- the session has one token, and
  // exactly one pull can be in flight.
  function stopPull() {
    cancelQuery(sessionId).catch((e) => {
      log.warn("ResultActions", "stopping the full-result pull failed", e);
    });
  }

  const exportLabel = intl.formatMessage({
    id: "result.action.exportCsv",
    defaultMessage: "Export CSV",
  });
  const copyLabel = intl.formatMessage({
    id: "result.action.copyAll",
    defaultMessage: "Copy all",
  });
  const copiedLabel = intl.formatMessage({
    id: "thread.copy.copied",
    defaultMessage: "Copied",
  });
  const stopLabel = intl.formatMessage({
    id: "common.stop",
    defaultMessage: "Stop",
  });
  return (
    <div className="flex shrink-0 gap-1">
      <Tooltip
        open={exportTipOpen}
        onOpenChange={(next) => {
          // Refuse every open intent that is not a real pointer re-entry:
          // the save / confirm dialog's close restores programmatic focus to
          // this trigger and Radix opens the hint on any focus.
          if (next && !isExportPointerOnTrigger()) return;
          setExportTipOpen(next);
        }}
      >
        <TooltipTrigger asChild>
          <Button
            ref={attachExportTrigger}
            type="button"
            variant="ghost"
            // Busy does not disable: the button becomes the pull's stop
            // entry (issue #779). Constant box (CopyButton's sizing): the
            // icon never widens the header row.
            onClick={() => {
              if (busy) {
                stopPull();
              } else {
                void runPull("export", false);
              }
            }}
            onPointerEnter={onExportPointerEnter}
            className="size-6 p-1 text-muted-foreground"
          >
            {busy ? (
              <Square aria-hidden="true" className="w-3.5 h-3.5" />
            ) : (
              <Download aria-hidden="true" className="w-3.5 h-3.5" />
            )}
            {/* The sr-only span carries the accessible name (NOT aria-label),
                matching the QuestionBar submit/stop precedent so getByLabelText
                stays scoped. */}
            <span className="sr-only">{busy ? stopLabel : exportLabel}</span>
          </Button>
        </TooltipTrigger>
        <TooltipContent>{busy ? stopLabel : exportLabel}</TooltipContent>
      </Tooltip>
      {/* A copied ack landing while the host has the group hidden must not
          force this portal open: the trigger's collapsed rect would float the
          acknowledgment detached from anything (issue #1730 review). */}
      <Tooltip open={visible && (copied || tooltipOpen)} onOpenChange={setTooltipOpen}>
        <TooltipTrigger asChild>
          <Button
            type="button"
            variant="ghost"
            onClick={() => {
              if (busy) {
                stopPull();
              } else {
                void runPull("copy", false);
              }
            }}
            className="size-6 p-1 text-muted-foreground"
          >
            {busy ? (
              <Square aria-hidden="true" className="w-3.5 h-3.5" />
            ) : copied ? (
              <Check aria-hidden="true" className="w-3.5 h-3.5" />
            ) : (
              <Copy aria-hidden="true" className="w-3.5 h-3.5" />
            )}
            <span className="sr-only">
              {busy ? stopLabel : copied ? copiedLabel : copyLabel}
            </span>
          </Button>
        </TooltipTrigger>
        <TooltipContent>{busy ? stopLabel : copied ? copiedLabel : copyLabel}</TooltipContent>
      </Tooltip>
      {pendingLargePull !== null && (
        // The confirm gate's prompt (issue #779): mounted only while a
        // TooLarge refusal is parked, defaultOpen-uncontrolled (the dataset
        // delete confirm precedent). ESC is guarded (issue #766):
        // abandoning a pull this large must be an explicit Cancel, not a
        // stray keypress -- though Cancel is safe either way (nothing ran).
        <AlertDialog defaultOpen>
          <AlertDialogContent onEscapeKeyDown={(e) => e.preventDefault()}>
            <AlertDialogHeader>
              <AlertDialogTitle>
                <FormattedMessage
                  id="result.action.confirmLarge.title"
                  defaultMessage="Large result"
                />
              </AlertDialogTitle>
              <AlertDialogDescription>
                <FormattedMessage
                  id="result.action.confirmLarge.body"
                  defaultMessage={
                    "This result has {rowCount, number} rows. Pulling all of them can take " +
                    "a while, and other actions on this session queue until it finishes. " +
                    "Continue?"
                  }
                  values={{ rowCount: pendingLargePull.rowCount }}
                />
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel onClick={() => setPendingLargePull(null)}>
                <FormattedMessage
                  id="common.cancel"
                  defaultMessage="Cancel"
                />
              </AlertDialogCancel>
              <AlertDialogAction onClick={confirmLargePull}>
                <FormattedMessage
                  id="common.continue"
                  defaultMessage="Continue"
                />
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      )}
    </div>
  );
}
