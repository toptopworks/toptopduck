import { useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { GitBranch, PackagePlus, RefreshCw } from "lucide-react";

import {
  checkPluginUpdate,
  listPlugins,
  previewPluginUninstall,
  rollbackPlugin,
  setPluginEnabled,
  uninstallPlugin,
} from "../../api";
import { Switch } from "../ui/switch";
import { Button } from "../ui/button";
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
import { fmtError } from "../../lib/error-presentation";
import { PLUGINS_QUERY_KEY } from "../../lib/plugins-query";
import { invalidateSkills } from "../../skills/registry";
import type {
  PluginRecord,
  PluginUninstallImpact,
  PluginUpdateCheck,
} from "../../types/plugins";
import {
  PluginInstallDialog,
  type PluginInstallSource,
} from "./PluginInstallDialog";
import { PluginUpdateDialog } from "./PluginUpdateDialog";
import { PluginUninstallDialog } from "./PluginUninstallDialog";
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
  // Update check / rollback state (issue #1759). The check is per row; the
  // dialog opens only when the source actually differs.
  const [updateTarget, setUpdateTarget] = useState<{
    plugin: PluginRecord;
    check: PluginUpdateCheck;
  } | null>(null);
  const [rollbackTarget, setRollbackTarget] = useState<PluginRecord | null>(
    null,
  );
  // Hard-delete uninstall (issue #1760): the confirm dialog opens only after
  // the backend returns the impact list, so the user reviews names before
  // anything is written.
  const [uninstallTarget, setUninstallTarget] = useState<{
    plugin: PluginRecord;
    impact: PluginUninstallImpact;
  } | null>(null);
  const [checkingId, setCheckingId] = useState<string | null>(null);
  const [upToDateId, setUpToDateId] = useState<string | null>(null);
  const [rowError, setRowError] = useState<{
    id: string;
    message: string;
  } | null>(null);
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
  // Manual update check (ADR-0161 Decision 11): a source that differs opens
  // the review dialog; an unchanged source reports "up to date" on its row.
  const checkMutation = useMutation({
    mutationFn: checkPluginUpdate,
    onMutate: (id: string) => {
      setCheckingId(id);
      setUpToDateId(null);
      setRowError(null);
    },
    onSuccess: (check) => {
      setCheckingId(null);
      const plugin = findPlugin(check.plugin_id);
      if (plugin === undefined) return;
      if (check.available) setUpdateTarget({ plugin, check });
      else setUpToDateId(check.plugin_id);
    },
    onError: (checkError, id) => {
      setCheckingId(null);
      setRowError({ id, message: fmtError(checkError, intl) });
    },
  });
  const rollbackMutation = useMutation({
    mutationFn: rollbackPlugin,
    onSuccess: (fresh) => {
      queryClient.setQueryData(PLUGINS_QUERY_KEY, fresh);
      invalidateSkills(queryClient);
      onAppConfigChanged?.();
      setRollbackTarget(null);
    },
  });
  function findPlugin(id: string): PluginRecord | undefined {
    return listing?.plugins
      .map((entry) => entry.plugin)
      .find((entry) => entry.id === id);
  }
  const uninstallMutation = useMutation({
    mutationFn: uninstallPlugin,
    onSuccess: (fresh) => {
      queryClient.setQueryData(PLUGINS_QUERY_KEY, fresh);
      invalidateSkills(queryClient);
      onAppConfigChanged?.();
      setUninstallTarget(null);
    },
    onError: () => {
      // The plugin directory may already be gone even though the record
      // survived; refresh the row's load diagnosis.
      void queryClient.invalidateQueries({ queryKey: PLUGINS_QUERY_KEY });
    },
  });
  // The uninstall preview is read-only; its failure lands on the row like a
  // failed check, while a delete failure stays inside the dialog so the user
  // can retry without reopening it.
  const previewUninstallMutation = useMutation({
    mutationFn: previewPluginUninstall,
    onMutate: () => setRowError(null),
    onSuccess: (impact) => {
      const plugin = findPlugin(impact.plugin_id);
      if (plugin === undefined) {
        setRowError({
          id: impact.plugin_id,
          message: intl.formatMessage({
            id: "error.plugin.pluginNotFound",
            defaultMessage: "This plugin is no longer installed",
          }),
        });
        void refetch();
        return;
      }
      // Drop any failure text left from a previous attempt before reopening.
      uninstallMutation.reset();
      setUninstallTarget({ plugin, impact });
    },
    onError: (previewError, id) => {
      setRowError({ id, message: fmtError(previewError, intl) });
    },
  });
  function refreshAfterUpdate() {
    setUpdateTarget(null);
    setUpToDateId(null);
    void queryClient.invalidateQueries({ queryKey: PLUGINS_QUERY_KEY });
    invalidateSkills(queryClient);
    onAppConfigChanged?.();
  }

  // The listing read and the toggle / rollback writes share one error line:
  // the pane never stacks two alerts for the same surface.
  const displayError = toggleMutation.error ?? rollbackMutation.error ?? error;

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
                {upToDateId === plugin.id && (
                  <p className="text-muted-foreground mt-1 text-xs">
                    <FormattedMessage
                      id="settings.plugins.upToDate"
                      defaultMessage="Up to date"
                    />
                  </p>
                )}
                {rowError !== null && rowError.id === plugin.id && (
                  <p className="text-destructive mt-1 text-xs" role="alert">
                    {rowError.message}
                  </p>
                )}
              </div>
              <div className="flex shrink-0 items-center gap-1">
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={checkingId === plugin.id}
                  onClick={() => checkMutation.mutate(plugin.id)}
                >
                  {checkingId === plugin.id ? (
                    <FormattedMessage
                      id="settings.plugins.checking"
                      defaultMessage="Checking…"
                    />
                  ) : (
                    <FormattedMessage
                      id="settings.plugins.checkUpdate"
                      defaultMessage="Check for updates"
                    />
                  )}
                </Button>
                {plugin.previous !== null && (
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={rollbackMutation.isPending}
                    onClick={() => setRollbackTarget(plugin)}
                  >
                    <FormattedMessage
                      id="settings.plugins.rollback"
                      defaultMessage="Roll back"
                    />
                  </Button>
                )}
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={
                    previewUninstallMutation.isPending ||
                    uninstallMutation.isPending
                  }
                  onClick={() => previewUninstallMutation.mutate(plugin.id)}
                >
                  <FormattedMessage
                    id="settings.plugins.uninstall"
                    defaultMessage="Uninstall…"
                  />
                </Button>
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

      {updateTarget !== null && (
        <PluginUpdateDialog
          plugin={updateTarget.plugin}
          check={updateTarget.check}
          onClose={() => setUpdateTarget(null)}
          onApplied={refreshAfterUpdate}
        />
      )}

      <AlertDialog
        open={rollbackTarget !== null}
        onOpenChange={(next) => {
          if (!next && !rollbackMutation.isPending) setRollbackTarget(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              <FormattedMessage
                id="settings.plugins.rollbackTitle"
                defaultMessage="Roll back plugin"
              />
            </AlertDialogTitle>
            <AlertDialogDescription>
              <FormattedMessage
                id="settings.plugins.rollbackDescription"
                defaultMessage="Switch {name} back to version {version}? The newer version stays on disk and can be switched back."
                values={{
                  name: rollbackTarget?.display_name ?? "",
                  version: rollbackTarget?.previous?.version ?? "",
                }}
              />
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel
              disabled={rollbackMutation.isPending}
              onClick={() => setRollbackTarget(null)}
            >
              <FormattedMessage
                id="settings.plugins.updateDialog.cancel"
                defaultMessage="Cancel"
              />
            </AlertDialogCancel>
            <AlertDialogAction
              disabled={rollbackMutation.isPending}
              onClick={() =>
                rollbackTarget && rollbackMutation.mutate(rollbackTarget.id)}
            >
              <FormattedMessage
                id="settings.plugins.rollbackConfirm"
                defaultMessage="Roll back"
              />
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      {uninstallTarget !== null && (
        <PluginUninstallDialog
          plugin={uninstallTarget.plugin}
          impact={uninstallTarget.impact}
          isPending={uninstallMutation.isPending}
          error={uninstallMutation.error}
          onConfirm={() => uninstallMutation.mutate(uninstallTarget.plugin.id)}
          onCancel={() => setUninstallTarget(null)}
        />
      )}
    </div>
  );
}
