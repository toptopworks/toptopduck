import { useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { GitBranch, PackagePlus, RefreshCw } from "lucide-react";

import { listPlugins, setPluginEnabled } from "../../api";
import { Switch } from "../ui/switch";
import { fmtError } from "../../lib/error-presentation";
import { PLUGINS_QUERY_KEY } from "../../lib/plugins-query";
import { invalidateSkills } from "../../skills/registry";
import {
  PluginInstallDialog,
  type PluginInstallSource,
} from "./PluginInstallDialog";
import { PluginGithubInstallDialog } from "./PluginGithubInstallDialog";
import {
  HeaderActionButton,
  NameBadge,
  PaneHeader,
  SettingsCard,
} from "./settings-chrome";

// Plugins settings pane (ADR-0161, issues #1754/#1756): install a plugin from
// a local folder or a public GitHub repository as one unit, list the installed
// records with their components, and show the record / per-plugin load
// diagnosis. The install record is the source of truth -- the pane lists
// records, never directory-derived guesses.

export function PluginsSection({
  onAppConfigChanged,
}: {
  /** Re-read the shell's app-config after an install wrote MCP servers in
   *  Rust (issue #1757); absent in isolated tests. */
  onAppConfigChanged?: () => void;
}) {
  const intl = useIntl();
  const queryClient = useQueryClient();
  const { data: listing, error, refetch, isFetching } = useQuery({
    queryKey: PLUGINS_QUERY_KEY,
    queryFn: listPlugins,
  });
  const [installSource, setInstallSource] = useState<PluginInstallSource | null>(
    null,
  );
  const [githubOpen, setGithubOpen] = useState(false);
  const [lastSkipped, setLastSkipped] = useState(0);
  // The master switch (ADR-0161 Decision 13). The command returns the fresh
  // listing, which replaces the shared cache: the skills pane (plugin rows
  // carry the master state) and the MCP pane (owned rows gate on it) both
  // read the same key.
  const toggleMutation = useMutation({
    mutationFn: ({ id, enabled }: { id: string; enabled: boolean }) =>
      setPluginEnabled(id, enabled),
    onSuccess: (fresh) => {
      queryClient.setQueryData(PLUGINS_QUERY_KEY, fresh);
      invalidateSkills(queryClient);
    },
  });
  // The listing read and the toggle write share one error line: the pane
  // never stacks two alerts for the same surface.
  const displayError = toggleMutation.error ?? error;

  async function pickFolder() {
    // Directory picker: `multiple: false` narrows the plugin's union return to
    // string | null in practice; the typeof guard is the defensive normalize
    // (parallel to ComposerContextPanel.pickFiles).
    const picked = await open({ directory: true, multiple: false });
    const path = typeof picked === "string" ? picked : null;
    if (path) setInstallSource({ kind: "local", dir: path });
  }

  return (
    <div>
      <PaneHeader
        title={<FormattedMessage id="settings.plugins.title" defaultMessage="Plugins" />}
        description={(
          <FormattedMessage
            id="settings.plugins.description"
            defaultMessage="Install skill bundles from a local folder. Installed skills appear in the skill list as plugin:skill."
          />
        )}
        action={(
          <div className="flex items-center gap-1">
            <HeaderActionButton
              label={intl.formatMessage({
                id: "settings.plugins.install",
                defaultMessage: "Install from folder…",
              })}
              icon={PackagePlus}
              onClick={() => void pickFolder()}
            />
            <HeaderActionButton
              label={intl.formatMessage({
                id: "settings.plugins.installGithub",
                defaultMessage: "Install from GitHub…",
              })}
              icon={GitBranch}
              onClick={() => setGithubOpen(true)}
            />
            <HeaderActionButton
              label={intl.formatMessage({
                id: "common.refresh",
                defaultMessage: "Refresh",
              })}
              icon={RefreshCw}
              spinning={isFetching}
              onClick={() => void refetch()}
            />
          </div>
        )}
      />

      {displayError !== null && (
        <p className="text-destructive mb-3 text-sm" role="alert">
          {fmtError(displayError, intl)}
        </p>
      )}
      {listing?.error !== null && listing?.error !== undefined && (
        <div className="mb-3">
          <p className="text-destructive text-sm" role="alert">
            <FormattedMessage
              id="settings.plugins.recordError"
              defaultMessage="Couldn't read the plugin install record: {detail}"
              values={{ detail: listing.error }}
            />
          </p>
          <p className="text-muted-foreground mt-1 text-sm">
            <FormattedMessage
              id="settings.plugins.recordErrorHint"
              defaultMessage="Remove installed.json from the plugins folder, then reinstall the affected plugins."
            />
          </p>
        </div>
      )}
      {lastSkipped > 0 && (
        <p className="text-muted-foreground mb-3 text-sm">
          <FormattedMessage
            id="settings.plugins.skippedAfterInstall"
            defaultMessage="{count, plural, one {# skill was skipped during install.} other {# skills were skipped during install.}}"
            values={{ count: lastSkipped }}
          />
        </p>
      )}

      {listing && listing.plugins.length === 0 && listing.error === null && (
        <SettingsCard className="px-4 py-6">
          <p className="text-sm font-medium">
            <FormattedMessage
              id="settings.plugins.empty"
              defaultMessage="No plugins installed yet."
            />
          </p>
          <p className="text-muted-foreground mt-1 text-sm">
            <FormattedMessage
              id="settings.plugins.emptyHint"
              defaultMessage="Install a plugin from a local folder or a public GitHub repository."
            />
          </p>
        </SettingsCard>
      )}

      {listing && listing.plugins.length > 0 && (
        <SettingsCard>
          {listing.plugins.map(({ plugin, load_error }) => (
            <div
              key={plugin.id}
              data-testid="plugin-row"
              className="flex items-start gap-3 px-4 py-3"
            >
              <PackagePlus
                className="text-muted-foreground mt-0.5 size-4 shrink-0"
                aria-hidden
              />
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2">
                  <span className="truncate text-sm font-medium">
                    {plugin.display_name}
                  </span>
                  <NameBadge>{plugin.slug}</NameBadge>
                  <NameBadge>
                    <FormattedMessage
                      id="settings.plugins.version"
                      defaultMessage="v{version}"
                      values={{ version: plugin.version }}
                    />
                  </NameBadge>
                  {!plugin.enabled && (
                    <NameBadge>
                      <FormattedMessage
                        id="common.disabled"
                        defaultMessage="Disabled"
                      />
                    </NameBadge>
                  )}
                </div>
                <p className="text-muted-foreground truncate text-xs">
                  <FormattedMessage
                    id="settings.plugins.components"
                    defaultMessage="Skills: {names}"
                    values={{
                      names: plugin.components.skills
                        .map((component) => component.name)
                        .join(", "),
                    }}
                  />
                </p>
                {load_error !== null && (
                  <p className="text-destructive mt-1 text-xs">
                    <FormattedMessage
                      id="settings.plugins.loadError"
                      defaultMessage="Couldn't read this plugin's files: {detail}"
                      values={{ detail: load_error }}
                    />
                  </p>
                )}
              </div>
              {/* The master switch (ADR-0161 Decision 13): off means every
                  component is dormant -- skills stay in the settings listing
                  gated (seed and invocation refuse them) and MCP servers
                  leave the turn's effective set. Component-level state is
                  preserved and returns on re-enable. */}
              <Switch
                className="mt-0.5"
                checked={plugin.enabled}
                disabled={
                  toggleMutation.isPending &&
                  toggleMutation.variables?.id === plugin.id
                }
                onCheckedChange={(enabled) =>
                  toggleMutation.mutate({ id: plugin.id, enabled })}
                aria-label={intl.formatMessage(
                  {
                    id: "settings.plugins.enabledLabel",
                    defaultMessage: "Enable plugin {name}",
                  },
                  { name: plugin.display_name },
                )}
              />
            </div>
          ))}
        </SettingsCard>
      )}

      {installSource !== null ? (
        <PluginInstallDialog
          source={installSource}
          onClose={() => setInstallSource(null)}
          onInstalled={(skipped) => {
            setInstallSource(null);
            setLastSkipped(skipped);
            void queryClient.invalidateQueries({ queryKey: PLUGINS_QUERY_KEY });
            invalidateSkills(queryClient);
            onAppConfigChanged?.();
          }}
        />
      ) : (
        githubOpen && (
          <PluginGithubInstallDialog
            onClose={() => setGithubOpen(false)}
            onPreview={(source) => {
              setGithubOpen(false);
              setInstallSource({ kind: "github", ...source });
            }}
          />
        )
      )}
    </div>
  );
}
