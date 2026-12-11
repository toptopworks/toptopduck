import { useState, type ReactNode } from "react";
import { FormattedMessage, useIntl } from "react-intl";

import { updatePlugin } from "../../api";
import { fmtError } from "../../lib/error-presentation";
import type {
  PluginDiff,
  PluginRecord,
  PluginUpdateCheck,
} from "../../types/plugins";
import { Button } from "../ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../ui/dialog";
import { McpConfigRequestList } from "./McpConfigRequestList";
import { requestKey, transportSummary } from "./plugin-consent";

// Update dialog (ADR-0161 Decision 11, issue #1759): show what an update adds,
// changes, and removes, and require an explicit review when the capability
// surface changed. The apply command pins the previewed digest, so a source
// that moved while this dialog was open comes back as a fresh check.

function DiffRows({
  heading,
  diff,
}: {
  heading: ReactNode;
  diff: { added: string[]; changed: string[]; removed: string[] };
}) {
  const { added, changed, removed } = diff;
  if (added.length === 0 && changed.length === 0 && removed.length === 0) {
    return null;
  }
  return (
    <div>
      <p className="mb-1 text-sm font-medium">{heading}</p>
      <ul className="space-y-1">
        {added.map((name) => (
          <li key={`added:${name}`} className="text-sm">
            <span className="text-muted-foreground">
              <FormattedMessage
                id="settings.plugins.updateDialog.added"
                defaultMessage="Added"
              />
              {": "}
            </span>
            {name}
          </li>
        ))}
        {changed.map((name) => (
          <li key={`changed:${name}`} className="text-sm">
            <span className="text-muted-foreground">
              <FormattedMessage
                id="settings.plugins.updateDialog.changed"
                defaultMessage="Changed"
              />
              {": "}
            </span>
            {name}
          </li>
        ))}
        {removed.map((name) => (
          <li key={`removed:${name}`} className="text-sm">
            <span className="text-muted-foreground">
              <FormattedMessage
                id="settings.plugins.updateDialog.removed"
                defaultMessage="Removed"
              />
              {": "}
            </span>
            {name}
          </li>
        ))}
      </ul>
    </div>
  );
}

function skillGroups(diff: PluginDiff) {
  return {
    added: diff.skills_added,
    changed: diff.skills_changed,
    removed: diff.skills_removed,
  };
}

function mcpGroups(diff: PluginDiff) {
  return {
    added: diff.mcp_added,
    changed: diff.mcp_changed,
    removed: diff.mcp_removed,
  };
}

export function PluginUpdateDialog({
  plugin,
  check: initialCheck,
  onClose,
  onApplied,
}: {
  plugin: PluginRecord;
  check: PluginUpdateCheck;
  onClose: () => void;
  onApplied: () => void;
}) {
  const intl = useIntl();
  const [check, setCheck] = useState(initialCheck);
  const [envReads, setEnvReads] = useState<Set<string>>(new Set());
  const [consented, setConsented] = useState(false);
  const [stale, setStale] = useState(false);
  const [busy, setBusy] = useState(false);
  const [applyError, setApplyError] = useState<string | null>(null);

  const configRequests = check.consent_servers.flatMap((server) => server.config);
  const emptyDiff =
    check.diff.skills_added.length === 0 &&
    check.diff.skills_changed.length === 0 &&
    check.diff.skills_removed.length === 0 &&
    check.diff.mcp_added.length === 0 &&
    check.diff.mcp_changed.length === 0 &&
    check.diff.mcp_removed.length === 0;
  const canApply = !busy && (!check.requires_consent || consented);

  async function apply() {
    setBusy(true);
    setApplyError(null);
    const reads = configRequests
      .filter((request) => envReads.has(requestKey(request)))
      .map((request) => ({
        server: request.server,
        face: request.face,
        key: request.key,
        var: request.var,
      }));
    try {
      const outcome = await updatePlugin(
        plugin.id,
        check.digest,
        consented,
        reads,
      );
      if (outcome.outcome === "applied" || outcome.outcome === "no_update") {
        onApplied();
        return;
      }
      // A moved source (or a consent race) must be reviewed again.
      setCheck(outcome.check);
      setEnvReads(new Set());
      setConsented(false);
      setStale(true);
    } catch (e) {
      setApplyError(fmtError(e, intl));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog open onOpenChange={(next) => !next && !busy && onClose()}>
      <DialogContent className="flex max-h-[85vh] flex-col gap-4 sm:max-w-xl">
        <DialogHeader className="shrink-0">
          <DialogTitle>
            <FormattedMessage
              id="settings.plugins.updateDialog.title"
              defaultMessage="Update plugin"
            />
          </DialogTitle>
          <DialogDescription>
            <FormattedMessage
              id="settings.plugins.updateDialog.description"
              defaultMessage="Review the changes before switching {name} from version {from} to version {to}."
              values={{
                name: plugin.display_name,
                from: check.current_version,
                to: check.new_version,
              }}
            />
          </DialogDescription>
        </DialogHeader>

        {stale && (
          <p className="text-muted-foreground shrink-0 text-sm" role="status">
            <FormattedMessage
              id="settings.plugins.updateDialog.sourceChanged"
              defaultMessage="The source changed while this dialog was open. Review the refreshed changes."
            />
          </p>
        )}

        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto pr-1">
          {emptyDiff ? (
            <p className="text-muted-foreground text-sm">
              <FormattedMessage
                id="settings.plugins.updateDialog.noComponentChanges"
                defaultMessage="No component changes; only the package content changes."
              />
            </p>
          ) : (
            <>
              <DiffRows
                heading={(
                  <FormattedMessage
                    id="settings.plugins.updateDialog.skillsHeading"
                    defaultMessage="Skills"
                  />
                )}
                diff={skillGroups(check.diff)}
              />
              <DiffRows
                heading={(
                  <FormattedMessage
                    id="settings.plugins.updateDialog.mcpHeading"
                    defaultMessage="MCP servers"
                  />
                )}
                diff={mcpGroups(check.diff)}
              />
            </>
          )}

          {check.requires_consent && (
            <div>
              <p className="mb-1 text-sm font-medium">
                <FormattedMessage
                  id="settings.plugins.updateDialog.consentHeading"
                  defaultMessage="Needs your review"
                />
              </p>
              <p className="text-muted-foreground mb-1 text-sm">
                <FormattedMessage
                  id="settings.plugins.updateDialog.consentHint"
                  defaultMessage="The plugin's MCP servers changed. Nothing is read from your environment by default; check a variable to read it from the host environment for this update."
                />
              </p>
              <ul className="space-y-1">
                {check.consent_servers.map((server) => (
                  <li key={server.name} className="text-sm">
                    <span className="font-medium">{server.name}</span>
                    <span className="text-muted-foreground">
                      {" — "}
                      <span className="font-mono text-xs">
                        {transportSummary(server.transport)}
                      </span>
                    </span>
                  </li>
                ))}
              </ul>
              {configRequests.length > 0 && (
                <div className="mt-2">
                  <McpConfigRequestList
                    requests={configRequests}
                    selected={envReads}
                    disabled={busy}
                    onToggle={(key, checked) => {
                      setEnvReads((prev) => {
                        const next = new Set(prev);
                        if (checked) next.add(key);
                        else next.delete(key);
                        return next;
                      });
                    }}
                  />
                </div>
              )}
              <label className="mt-2 flex cursor-pointer items-start gap-2 text-sm">
                <input
                  type="checkbox"
                  className="mt-0.5 size-4 shrink-0 cursor-pointer"
                  checked={consented}
                  disabled={busy}
                  onChange={(event) => setConsented(event.target.checked)}
                />
                <span>
                  <FormattedMessage
                    id="settings.plugins.updateDialog.consentCheckbox"
                    defaultMessage="I reviewed these changes and want to update."
                  />
                </span>
              </label>
            </div>
          )}
        </div>

        {applyError !== null && (
          <p className="text-destructive shrink-0 text-sm" role="alert">
            {applyError}
          </p>
        )}

        <DialogFooter className="shrink-0">
          <Button
            type="button"
            variant="outline"
            disabled={busy}
            onClick={onClose}
          >
            <FormattedMessage
              id="settings.plugins.updateDialog.cancel"
              defaultMessage="Cancel"
            />
          </Button>
          <Button type="button" disabled={!canApply} onClick={() => void apply()}>
            {busy ? (
              <FormattedMessage
                id="settings.plugins.updateDialog.updating"
                defaultMessage="Updating…"
              />
            ) : (
              <FormattedMessage
                id="settings.plugins.updateDialog.confirm"
                defaultMessage="Update"
              />
            )}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
