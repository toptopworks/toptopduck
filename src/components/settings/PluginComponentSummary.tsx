import { FormattedMessage } from "react-intl";

import type { PluginComponents } from "../../types/plugins";
import { NameBadge } from "./settings-chrome";

/** The plugin row's component summary: the skill count ahead of the
 *  single-line name list, the MCP server count when the plugin has no
 *  skills, and nothing when it has no components at all (#1779; #1781
 *  supersedes the exclusive line with a dual-line summary). */
export function PluginComponentSummary({
  components,
}: {
  components: PluginComponents;
}) {
  const { skills, mcp_servers: mcpServers } = components;

  if (skills.length === 0 && mcpServers.length === 0) {
    return null;
  }

  return (
    <p
      data-testid="plugin-summary"
      className="text-muted-foreground flex items-center gap-1.5 text-xs"
    >
      <NameBadge>
        {skills.length > 0 ? (
          <FormattedMessage
            id="settings.plugins.skillsCount"
            defaultMessage="{count, plural, one {# skill} other {# skills}}"
            values={{ count: skills.length }}
          />
        ) : (
          <FormattedMessage
            id="settings.plugins.mcpCount"
            defaultMessage="{count, plural, one {# MCP server} other {# MCP servers}}"
            values={{ count: mcpServers.length }}
          />
        )}
      </NameBadge>
      {skills.length > 0 && (
        <span className="min-w-0 truncate">
          {skills.map((component) => component.name).join(", ")}
        </span>
      )}
    </p>
  );
}
