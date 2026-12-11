import { FormattedMessage, useIntl } from "react-intl";
import { AlertTriangle, ChevronRight } from "lucide-react";

import { Button } from "../ui/button";
import type { PluginAnomaly } from "../../types/plugins";

// One plugin row's diagnosis (issue #1761), folded to a single line (issue
// #1773): the summary names what is wrong, the body carries the incumbent
// detail, and the two recovery actions stay outside <summary> so folding the
// detail never hides them.
export function PluginAnomalyNotice({
  anomaly,
  repairing,
  onRepair,
  onReinstall,
}: {
  anomaly: PluginAnomaly;
  repairing: boolean;
  onRepair: () => void;
  onReinstall: () => void;
}) {
  const intl = useIntl();
  // Name the diagnoses present, joined with a middle dot. The full text
  // doubles as `title` so a narrow row can truncate the visible line without
  // losing the detail.
  const summary = [
    anomaly.version_unreadable !== null
      ? intl.formatMessage({
          id: "settings.plugins.anomaly.summary.unreadable",
          defaultMessage: "File unreadable",
        })
      : null,
    anomaly.ownership_drift.length > 0
      ? intl.formatMessage(
          {
            id: "settings.plugins.anomaly.summary.drift",
            defaultMessage:
              "{count, plural, one {# MCP server drifted} other {# MCP servers drifted}}",
          },
          { count: anomaly.ownership_drift.length },
        )
      : null,
  ]
    .filter((part): part is string => part !== null)
    .join(" · ");

  return (
    <div className="mt-1 flex items-start gap-2">
      <details className="min-w-0 flex-1">
        <summary className="hover:bg-transit focus-visible:outline-ring -mx-1 flex min-w-0 cursor-pointer list-none items-center gap-1.5 rounded-md px-1 py-0.5 text-[0.82rem] select-none focus-visible:outline-2 focus-visible:outline-offset-2 [&::-webkit-details-marker]:hidden">
          <AlertTriangle
            className="text-destructive size-3.5 shrink-0"
            aria-hidden
          />
          <span className="min-w-0 truncate" title={summary}>
            {summary}
          </span>
          <ChevronRight
            className="text-muted-foreground ml-auto size-3.5 shrink-0 transition-transform [details[open]_&]:rotate-90"
            aria-hidden
          />
        </summary>
        <div className="mt-1 space-y-1 text-xs">
          {anomaly.version_unreadable !== null && (
            <p className="text-destructive">
              <FormattedMessage
                id="settings.plugins.loadError"
                defaultMessage="Couldn't read this plugin's files: {detail}"
                values={{ detail: anomaly.version_unreadable }}
              />
            </p>
          )}
          {anomaly.ownership_drift.length > 0 && (
            <div>
              <p className="text-destructive font-medium">
                <FormattedMessage
                  id="settings.plugins.anomaly.ownershipHeading"
                  defaultMessage="MCP servers that no longer match the plugin record"
                />
              </p>
              <ul className="text-muted-foreground list-disc pl-4">
                {anomaly.ownership_drift.map((drift) => (
                  <li key={`${drift.declared_name}:${drift.kind}`}>
                    {drift.kind === "missing" && (
                      <FormattedMessage
                        id="settings.plugins.anomaly.drift.missing"
                        defaultMessage="Server {name} is missing from the MCP configuration."
                        values={{ name: drift.declared_name }}
                      />
                    )}
                    {drift.kind === "display_name_changed" && (
                      <FormattedMessage
                        id="settings.plugins.anomaly.drift.displayNameChanged"
                        defaultMessage="Server {name}'s display name differs from the plugin record."
                        values={{ name: drift.declared_name }}
                      />
                    )}
                    {drift.kind === "transport_changed" && (
                      <FormattedMessage
                        id="settings.plugins.anomaly.drift.transportChanged"
                        defaultMessage="Server {name}'s transport differs from the plugin record."
                        values={{ name: drift.declared_name }}
                      />
                    )}
                  </li>
                ))}
              </ul>
            </div>
          )}
        </div>
      </details>
      <Button
        type="button"
        variant="outline"
        size="sm"
        className="shrink-0"
        disabled={repairing}
        onClick={onRepair}
      >
        {repairing ? (
          <FormattedMessage
            id="settings.plugins.anomaly.repairing"
            defaultMessage="Repairing…"
          />
        ) : (
          <FormattedMessage
            id="settings.plugins.anomaly.repair"
            defaultMessage="Repair"
          />
        )}
      </Button>
      <Button
        type="button"
        variant="ghost"
        size="sm"
        className="shrink-0"
        onClick={onReinstall}
      >
        <FormattedMessage
          id="settings.plugins.anomaly.reinstall"
          defaultMessage="Reinstall…"
        />
      </Button>
    </div>
  );
}
