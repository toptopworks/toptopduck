import { KeyRound } from "lucide-react";
import { FormattedMessage } from "react-intl";

import type { PluginComponents } from "../../types/plugins";
import { NameBadge } from "./settings-chrome";

/** The plugin row's component summary (#1779, #1781): one line per component
 *  kind -- the count badge ahead of the single-line name list -- so a plugin
 *  carrying both skills and MCP servers shows both sizes. The MCP line ends
 *  with the declared credential-slot count (env + header keychain keys across
 *  its servers), its tooltip naming the `server: key` slots. Empty kinds render
 *  no line; a plugin with neither renders nothing. */
export function PluginComponentSummary({
  components,
}: {
  components: PluginComponents;
}) {
  const { skills, mcp_servers: mcpServers } = components;

  if (skills.length === 0 && mcpServers.length === 0) {
    return null;
  }

  // One comma-joined name line per kind, shared by the hover hint and the
  // row text.
  const skillNames = skills.map((component) => component.name).join(", ");
  const serverNames = mcpServers
    .map((component) => component.declared_name)
    .join(", ");
  // The declared credential slots, one `server: key` line per key. `resolved`
  // is null for a record written before the server config was retained; such a
  // server counts as zero slots.
  const credentialRows = mcpServers.flatMap((server) => {
    if (server.resolved === null) return [];
    return [
      ...server.resolved.keychain_env_keys,
      ...server.resolved.keychain_header_keys,
    ].map((key) => `${server.declared_name}: ${key}`);
  });

  return (
    <div
      data-testid="plugin-summary"
      className="text-muted-foreground mt-1 space-y-0.5 text-xs"
    >
      {skills.length > 0 && (
        <p className="flex items-center gap-1.5">
          <NameBadge>
            <FormattedMessage
              id="settings.plugins.skillsCount"
              defaultMessage="{count, plural, one {# skill} other {# skills}}"
              values={{ count: skills.length }}
            />
          </NameBadge>
          <span className="min-w-0 truncate font-mono" title={skillNames}>
            {skillNames}
          </span>
        </p>
      )}

      {mcpServers.length > 0 && (
        <p className="flex items-center gap-1.5">
          <NameBadge>
            <FormattedMessage
              id="settings.plugins.mcpCount"
              defaultMessage="{count, plural, one {# MCP server} other {# MCP servers}}"
              values={{ count: mcpServers.length }}
            />
          </NameBadge>
          <span className="min-w-0 truncate font-mono" title={serverNames}>
            {serverNames}
          </span>
          {credentialRows.length > 0 && (
            <span
              data-testid="plugin-credentials"
              className="flex shrink-0 items-center gap-1"
              title={credentialRows.join("\n")}
            >
              <KeyRound className="size-3" aria-hidden />
              <FormattedMessage
                id="settings.plugins.credentialsCount"
                defaultMessage="{count, plural, one {# credential} other {# credentials}}"
                values={{ count: credentialRows.length }}
              />
            </span>
          )}
        </p>
      )}
    </div>
  );
}
