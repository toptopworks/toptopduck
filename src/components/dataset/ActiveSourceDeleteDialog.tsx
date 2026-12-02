import { useState } from "react";
import { FormattedMessage } from "react-intl";
import type { DatasetDescriptor } from "../../types/dataset";
import { DeleteImpactList } from "./DeleteImpactList";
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

// Issue #39 / ADR-0035 confirm dialog: shown when the user removes the ACTIVE
// source while OTHER sources remain. Removing the active source would silently
// move the user's focus -- instead the user explicitly picks one of the
// remaining sources to continue with, or cancels (no IPC call, no change).
//
// `candidates` is the FULL remaining source set (AC5: every source but the one
// being removed). Exactly one must be chosen before Confirm is enabled; the
// first candidate is pre-selected so a single Confirm suffices for the common
// case (the user already chose to delete; picking a continuation is the path of
// least resistance, and they can re-pick any other). A Cancel is a no-op --
// nothing crosses IPC and the working set stays put (AC3).
//
// The shell is now a Radix AlertDialog (issue #105): role="alertdialog" +
// focus-trap + scroll-lock come from the primitive. The primitive blocks
// overlay/outside pointer dismiss itself but NOT ESC -- an unguarded
// AlertDialog still closes on ESC (issue #766) -- so the content carries an
// explicit onEscapeKeyDown preventDefault (same guard as the working-set
// delete confirm): the user must take an explicit 取消 / 继续 action, and the
// hand-written window ESC listener stays gone. The candidate list keeps
// native radios (the issue scope is the AlertDialog shell, not a
// form-control sweep; native radios keep toBeChecked reliable in the tests).
// defaultOpen keeps this uncontrolled: the
// parent mounts/unmounts via pendingActiveDelete. AlertDialogCancel owns its
// close (dismiss = cancel); AlertDialogAction preventDefault-defers close so
// the parent's async remove decides unmount on success (a failure leaves it
// open for retry), so no onOpenChange double-routing is needed.
export function ActiveSourceDeleteDialog({
  sessionId,
  target,
  candidates,
  onConfirm,
  onCancel,
}: {
  sessionId: string;
  target: DatasetDescriptor;
  candidates: DatasetDescriptor[];
  onConfirm: (continueWith: string) => void;
  onCancel: () => void;
}) {
  const [selected, setSelected] = useState(candidates[0]?.reference_name ?? "");

  return (
    <AlertDialog defaultOpen>
      <AlertDialogContent onEscapeKeyDown={(e) => e.preventDefault()}>
        <AlertDialogHeader>
          <AlertDialogTitle>
            <FormattedMessage
              id="activeSourceDelete.title"
              defaultMessage="Remove the current dataset {name}"
              values={{ name: target.display_name }}
            />
          </AlertDialogTitle>
          <AlertDialogDescription>
            <FormattedMessage
              id="activeSourceDelete.description"
              defaultMessage="This is the dataset your conversation is using. After removing it, pick one of the remaining datasets to continue (or cancel — the working set stays unchanged)."
            />
            {/* ADR-0156 D6: the reference-form removal drops only the
                reference -- one appended sentence keeps the continuation
                pick flow while naming what removal means for the external
                directory. */}
            {target.source_kind === "directory_view" && (
              <>
                {" "}
                <FormattedMessage
                  id="activeSourceDelete.directoryNote"
                  defaultMessage="Removing it only drops the reference — the external directory is untouched."
                />
              </>
            )}
          </AlertDialogDescription>
        </AlertDialogHeader>
        {/* The pre-delete impact preview (issue #1063); DeleteImpactList
            owns the rendering contract. */}
        <DeleteImpactList sessionId={sessionId} referenceName={target.reference_name} />
        <ul className="dialog-list">
          {candidates.map((d) => (
            <li key={d.reference_name}>
              <label>
                <input
                  type="radio"
                  name="active-delete-continue-with"
                  value={d.reference_name}
                  checked={selected === d.reference_name}
                  onChange={() => setSelected(d.reference_name)}
                />
                {d.display_name}
              </label>
            </li>
          ))}
        </ul>
        <AlertDialogFooter>
          <AlertDialogCancel onClick={onCancel}>
            <FormattedMessage id="common.cancel" defaultMessage="Cancel" />
          </AlertDialogCancel>
          <AlertDialogAction
            onClick={(e) => {
              if (selected) {
                // AlertDialogAction auto-closes on click (Radix
                // composeEventHandlers). preventDefault defers close so the
                // parent's async remove decides unmount -- a failure leaves
                // the dialog open for retry (useWorkingSet contract).
                e.preventDefault();
                onConfirm(selected);
              }
            }}
            disabled={!selected}
          >
            <FormattedMessage id="common.continue" defaultMessage="Continue" />
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
