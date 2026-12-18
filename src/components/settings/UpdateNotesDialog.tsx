import { FormattedMessage, useIntl } from "react-intl";

import { Button } from "../ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../ui/dialog";
import { hasReleaseNotes, releaseNotesLang } from "./release-notes";
import { ReleaseNotes } from "./ReleaseNotes";

/** The update dialog opened from the About pane's update button: the release
 *  line, the height-capped release notes body (its own scroll region inside
 *  the modal, so the settings page behind stays put), and the confirm action.
 *  Presentation only -- the install state machine and its in-flight confirm
 *  gate stay in AboutSection's `useUpdateInstall`. */
export function UpdateNotesDialog({
  open,
  onOpenChange,
  version,
  currentVersion,
  notes,
  onUpdate,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  version: string;
  currentVersion: string;
  notes: string | null;
  onUpdate: () => void;
}) {
  const intl = useIntl();
  const notesBody =
    notes !== null && hasReleaseNotes(notes, releaseNotesLang(intl.locale))
      ? notes
      : null;
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="flex max-h-[85vh] flex-col gap-4 sm:max-w-xl">
        <DialogHeader className="shrink-0">
          <DialogTitle>
            <FormattedMessage
              id="settings.update.dialogTitle"
              defaultMessage="Software update"
            />
          </DialogTitle>
          <DialogDescription>
            <FormattedMessage
              id="settings.update.available"
              defaultMessage="Version {version} is available. You're on {current}."
              values={{ version, current: currentVersion }}
            />
          </DialogDescription>
        </DialogHeader>
        {notesBody !== null && (
          // Keyboard-reachable scroll region (#1363 posture): the tabindex
          // puts the height-capped body in the Tab order so arrow keys scroll
          // it instead of the page behind the modal.
          <div
            className="border-border max-h-[50vh] min-h-0 overflow-y-auto overscroll-contain rounded-md border p-4 outline-none focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
            tabIndex={0}
            role="region"
            aria-label={intl.formatMessage({
              id: "settings.update.notesTitle",
              defaultMessage: "What's new",
            })}
          >
            <ReleaseNotes notes={notesBody} />
          </div>
        )}
        <DialogFooter className="shrink-0">
          <Button
            type="button"
            variant="outline"
            size="sm"
            onClick={() => onOpenChange(false)}
          >
            <FormattedMessage id="common.cancel" defaultMessage="Cancel" />
          </Button>
          <Button type="button" size="sm" onClick={onUpdate}>
            <FormattedMessage
              id="settings.update.installNow"
              defaultMessage="Update now"
            />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
