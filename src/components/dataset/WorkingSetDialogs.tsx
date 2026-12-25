import { useState, type ReactNode } from "react";
import { FormattedMessage } from "react-intl";
import { Button } from "../ui/button";
import { buttonVariants } from "../ui/button-variants";
import { DeleteImpactList } from "./DeleteImpactList";
import { DiscardImpactList } from "./DiscardImpactList";
import { Input } from "../ui/input";
import { Label } from "../ui/label";
import { Dialog, DialogContent, DialogFooter, DialogTitle } from "../ui/dialog";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import type { DatasetDescriptor } from "../../types/dataset";

// The working-set row dialogs (issue #759 lineage; discard added by #1712).
// Split out of WorkingSetList to keep that file under the repo's 800-line
// guidance (ECC common/coding-style.md) -- the list owns rows, the dialogs own
// confirmation copy and impact previews.

// Rename dialog (issue #759, ADR-0037): display label only -- the reference
// name is never touched, so selection / SQL / active references all stay
// valid. The shell is a Radix Dialog (issue #105 lineage): portal + focus-trap
// + scroll-lock + ESC + overlay-click dismiss come from the primitive, and ESC
// / overlay-click route to onCancel via onOpenChange. showCloseButton={false}
// lets Radix auto-focus the Input (the RenameSessionDialog pattern);
// aria-describedby={undefined} opts out of a Description (the visible Label
// already names the field), which also silences Radix's missing-description
// warning. The submit guard expresses the old window.prompt's blank / no-change
// ignore: Save stays disabled while the trimmed draft is blank or still the
// current display name, so onSubmit can only fire with a real, trimmed label.
// Submit closes immediately (the parent's async rename runs after; a backend
// rejection -- display-label collision -- surfaces via the existing error
// channel, same as the native prompt's "dialog gone, async after" shape).
export function WorkingSetRenameDialog({
  target,
  onCancel,
  onSubmit,
}: {
  target: DatasetDescriptor;
  onCancel: () => void;
  onSubmit: (newDisplay: string) => void;
}) {
  const [value, setValue] = useState(target.display_name);
  const trimmed = value.trim();
  const canSubmit = trimmed !== "" && trimmed !== target.display_name;
  return (
    <Dialog
      open
      onOpenChange={(o) => {
        if (!o) onCancel();
      }}
    >
      <DialogContent showCloseButton={false} aria-describedby={undefined}>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (canSubmit) onSubmit(trimmed);
          }}
          className="grid gap-4"
        >
          <DialogTitle>
            <FormattedMessage id="common.rename" defaultMessage="Rename" />
          </DialogTitle>
          <div className="grid gap-2">
            <Label htmlFor="working-set-rename-input">
              <FormattedMessage id="common.displayName" defaultMessage="Display name" />
            </Label>
            <Input
              id="working-set-rename-input"
              value={value}
              onChange={(e) => setValue(e.target.value)}
            />
          </div>
          <DialogFooter>
            <Button variant="outline" type="button" onClick={onCancel}>
              <FormattedMessage id="common.cancel" defaultMessage="Cancel" />
            </Button>
            <Button type="submit" disabled={!canSubmit}>
              <FormattedMessage id="common.save" defaultMessage="Save" />
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

// Delete dialog (issue #759, ADR-0040): the AlertDialog shell keeps the old
// window.confirm's semantics -- the title names the display name, confirm
// removes, cancel is a no-op -- and adds the irreversibility description
// (deletion drops the reference name from the shared namespace; any SQL FROM
// it will fail, and the file must be re-uploaded). Dismiss is explicit-only
// (issue #105 destructive-confirm intent):
// the AlertDialog primitive blocks pointer-outside interactions itself, and
// the onEscapeKeyDown guard below blocks ESC too (the primitive does NOT --
// an unguarded AlertDialog still closes on ESC). An irreversible removal must
// go through 取消 / 删除. The Action closes on click (Radix auto-close, NO
// preventDefault): the parent's async remove runs after the dialog is gone,
// and a backend refusal (unknown reference) surfaces via the existing error
// channel. The destructive variant
// marks the irreversible action (DESIGN.md).
export function WorkingSetDeleteDialog({
  sessionId,
  target,
  titleFor,
  onCancel,
  onConfirm,
}: {
  // Session addressing for the impact preview (issue #1063); the right-sidebar
  // panel has no session, and its confirm renders without the preview.
  sessionId?: string;
  target: DatasetDescriptor;
  // The confirm title's copy slot: the private face names the working set,
  // the right-sidebar panel overrides with its own neutral wording. A renderer
  // over the display name -- NOT a {id, defaultMessage} data shape, whose
  // dynamic id is invisible to the formatjs extractor and would leave the
  // catalog entry dangling as `extra` in the CI guard. Both faces therefore
  // spell their title as a static <FormattedMessage> literal at their own
  // call site.
  titleFor?: (name: string) => ReactNode;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  return (
    <AlertDialog defaultOpen>
      <AlertDialogContent onEscapeKeyDown={(e) => e.preventDefault()}>
        <AlertDialogHeader>
          <AlertDialogTitle>
            {titleFor !== undefined ? (
              titleFor(target.display_name)
            ) : (
              <FormattedMessage
                id="workingSet.delete.confirm"
                defaultMessage="Remove {name} from the working set?"
                values={{ name: target.display_name }}
              />
            )}
          </AlertDialogTitle>
          <AlertDialogDescription>
            {/* ADR-0156 D6: removing a reference-form dataset drops only the
                reference -- the external directory is untouched, so the
                copy-in wording (re-upload the file) must not render. */}
            {target.source_kind === "directory_view" ? (
              <FormattedMessage
                id="workingSet.delete.directoryDescription"
                defaultMessage="Only the reference is removed — the external directory and its files are untouched. Any SQL reading from it will fail; re-adding the directory restores it."
              />
            ) : (
              <FormattedMessage
                id="workingSet.delete.description"
                defaultMessage="The dataset is removed and its name is released — any SQL reading from it will fail. This cannot be undone; the file must be re-uploaded to restore it."
              />
            )}
          </AlertDialogDescription>
        </AlertDialogHeader>
        {/* The pre-delete impact preview (issue #1063); DeleteImpactList
            owns the rendering contract. Session-scoped: the right-sidebar
            panel's confirm (no session) renders without it. */}
        {sessionId !== undefined && (
          <DeleteImpactList sessionId={sessionId} referenceName={target.reference_name} />
        )}
        <AlertDialogFooter>
          <AlertDialogCancel onClick={onCancel}>
            <FormattedMessage id="common.cancel" defaultMessage="Cancel" />
          </AlertDialogCancel>
          <AlertDialogAction
            className={buttonVariants({ variant: "destructive" })}
            onClick={onConfirm}
          >
            <FormattedMessage id="common.delete" defaultMessage="Delete" />
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

// Discard dialog (issue #1712, ADR-0158): soft-invalidation, not removal. The
// confirmation names the downstream results that would also go stale and the
// table that would become the next question's default (or states that none
// would) -- the handoff comes from the backend's single `resolve_active` rule
// via `DiscardImpactList`. Dismiss is explicit-only, mirroring the delete
// confirm; the Action is NOT the destructive variant because the operation
// keeps the row, the history, and the physical table (ADR-0013).
export function WorkingSetDiscardDialog({
  sessionId,
  target,
  onCancel,
  onConfirm,
}: {
  sessionId?: string;
  target: DatasetDescriptor;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  return (
    <AlertDialog defaultOpen>
      <AlertDialogContent onEscapeKeyDown={(e) => e.preventDefault()}>
        <AlertDialogHeader>
          <AlertDialogTitle>
            <FormattedMessage
              id="workingSet.discard.confirm"
              defaultMessage="Discard {name}?"
              values={{ name: target.display_name }}
            />
          </AlertDialogTitle>
          <AlertDialogDescription>
            <FormattedMessage
              id="workingSet.discard.description"
              defaultMessage="The result and its dependent results become stale. They stay visible in the history, but new queries cannot reference them; the data is kept until cleanup."
            />
          </AlertDialogDescription>
        </AlertDialogHeader>
        {sessionId !== undefined && (
          <DiscardImpactList sessionId={sessionId} referenceName={target.reference_name} />
        )}
        <AlertDialogFooter>
          <AlertDialogCancel onClick={onCancel}>
            <FormattedMessage id="common.cancel" defaultMessage="Cancel" />
          </AlertDialogCancel>
          <AlertDialogAction className={buttonVariants()} onClick={onConfirm}>
            <FormattedMessage id="settings.discardNew.discard" defaultMessage="Discard" />
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
