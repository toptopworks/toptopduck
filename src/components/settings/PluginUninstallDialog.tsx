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
import type { PluginUninstallImpact } from "../../types/plugins";

// The uninstall confirmation face (ADR-0161 Decision 12, issue #1760): lists
// exactly what the hard delete removes (skills, plugin-owned MCP servers, the
// keychain account NAMES -- never values) and requires an explicit confirm.
// It stays open on failure so a retry needs no reopen: the confirm control is
// a plain Button, not AlertDialogAction, whose click auto-closes the dialog.

export function PluginUninstallDialog({
  impact,
  isPending,
  error,
  onConfirm,
  onCancel,
}: {
  impact: PluginUninstallImpact;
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
      <AlertDialogContent className="flex max-h-[85vh] flex-col gap-4">
        <AlertDialogHeader className="shrink-0">
          <AlertDialogTitle>
            <FormattedMessage
              id="settings.plugins.uninstallTitle"
              defaultMessage="Uninstall plugin {name}?"
              values={{ name: impact.display_name }}
            />
          </AlertDialogTitle>
          <AlertDialogDescription>
            <FormattedMessage
              id="settings.plugins.uninstallDescription"
              defaultMessage="Permanently deletes the plugin's files, MCP servers, and stored credentials. This cannot be undone."
            />
          </AlertDialogDescription>
        </AlertDialogHeader>

        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto pr-1">
          {impact.skills.length > 0 && (
            <section>
              <p className="text-muted-foreground mb-2 text-xs font-semibold uppercase tracking-[0.05em]">
                <FormattedMessage
                  id="settings.plugins.uninstallSkillsHeading"
                  defaultMessage="Skills that will be removed"
                />
                <span className="ml-1">({impact.skills.length})</span>
              </p>
              <ul className="border-border divide-border divide-y overflow-hidden rounded-md border">
                {impact.skills.map((skill) => (
                  <li key={skill} className="px-3 py-2 text-sm">
                    {skill}
                  </li>
                ))}
              </ul>
            </section>
          )}

          {impact.mcp_servers.length > 0 && (
            <section>
              <p className="text-muted-foreground mb-2 text-xs font-semibold uppercase tracking-[0.05em]">
                <FormattedMessage
                  id="settings.plugins.uninstallServersHeading"
                  defaultMessage="MCP servers and credentials that will be removed"
                />
                <span className="ml-1">({impact.mcp_servers.length})</span>
              </p>
              <ul className="border-border divide-border divide-y overflow-hidden rounded-md border">
                {impact.mcp_servers.map((server) => (
                  <li key={server.declared_name} className="px-3 py-2 text-sm">
                    <span className="font-medium">{server.declared_name}</span>
                    {server.env_keys.length > 0 && (
                      <span className="text-muted-foreground mt-0.5 block text-xs">
                        <FormattedMessage
                          id="settings.plugins.uninstallEnvKeys"
                          defaultMessage="Environment: {keys}"
                          values={{ keys: server.env_keys.join(", ") }}
                        />
                      </span>
                    )}
                    {server.header_keys.length > 0 && (
                      <span className="text-muted-foreground mt-0.5 block text-xs">
                        <FormattedMessage
                          id="settings.plugins.uninstallHeaderKeys"
                          defaultMessage="Headers: {keys}"
                          values={{ keys: server.header_keys.join(", ") }}
                        />
                      </span>
                    )}
                  </li>
                ))}
              </ul>
            </section>
          )}

          <p className="text-muted-foreground text-[0.82rem]">
            <FormattedMessage
              id="settings.plugins.uninstallKeep"
              defaultMessage="MCP servers you added yourself, account sessions, and skills outside this plugin are not affected."
            />
          </p>
        </div>

        {error !== null && (
          <p className="text-destructive shrink-0 text-sm" role="alert">
            {fmtError(error, intl)}
          </p>
        )}

        <AlertDialogFooter className="shrink-0">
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
