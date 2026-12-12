import { FormattedMessage, useIntl } from "react-intl";

import { Button } from "../ui/button";
import {
  AlertDialog,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { fmtError } from "../../lib/error-presentation";

// The uninstall confirmation face (ADR-0161 Decision 12, issue #1760; #1781
// dropped the preview round-trip): a single confirmation. The plugin row now
// carries the current version's component sizes and credential slots
// (ADR-0161 Decision 12), and the MCP pane can edit a plugin-owned server's
// credentials in place, so the delete needs no impact list of its own. It
// stays open on failure so a retry needs no reopen: the confirm control is a
// plain Button, not AlertDialogAction, whose click auto-closes the dialog.

export function PluginUninstallDialog({
  displayName,
  isPending,
  error,
  onConfirm,
  onCancel,
}: {
  displayName: string;
  isPending: boolean;
  error: unknown;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const intl = useIntl();
  return (
    <AlertDialog
      open
      onOpenChange={(next) => {
        if (!next && !isPending) onCancel();
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>
            <FormattedMessage
              id="settings.plugins.uninstallTitle"
              defaultMessage="Uninstall plugin {name}?"
              values={{ name: displayName }}
            />
          </AlertDialogTitle>
          <AlertDialogDescription>
            {/* The inter-sentence space rides the en copy's trailing space;
                zh joins directly after the period (no Latin gap). */}
            <FormattedMessage
              id="settings.plugins.uninstallDescription"
              defaultMessage="Permanently deletes the plugin's files, MCP servers, and stored credentials. This cannot be undone. "
            />
            <FormattedMessage
              id="settings.plugins.uninstallKeep"
              defaultMessage="MCP servers you added yourself, account sessions, and skills outside this plugin are not affected."
            />
          </AlertDialogDescription>
        </AlertDialogHeader>

        {error !== null && (
          <p className="text-destructive text-sm" role="alert">
            {fmtError(error, intl)}
          </p>
        )}

        <AlertDialogFooter>
          <AlertDialogCancel disabled={isPending} onClick={onCancel}>
            <FormattedMessage
              id="settings.plugins.updateDialog.cancel"
              defaultMessage="Cancel"
            />
          </AlertDialogCancel>
          <Button
            type="button"
            variant="destructive"
            disabled={isPending}
            onClick={onConfirm}
          >
            {isPending ? (
              <FormattedMessage
                id="settings.plugins.uninstalling"
                defaultMessage="Uninstalling…"
              />
            ) : (
              <FormattedMessage
                id="settings.plugins.uninstallConfirm"
                defaultMessage="Uninstall"
              />
            )}
          </Button>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
