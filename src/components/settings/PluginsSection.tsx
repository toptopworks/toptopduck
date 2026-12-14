import { useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import {
  Check,
  GitBranch,
  History,
  PackagePlus,
  Plus,
  RefreshCw,
  Trash2,
} from "lucide-react";

import {
  checkPluginUpdate,
  listPlugins,
  repairPlugin,
  resetPluginRecord,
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
  PluginListing,
  PluginRecord,
  PluginUpdateCheck,
} from "../../types/plugins";
import {
  PluginInstallDialog,
  type PluginInstallSource,
} from "./PluginInstallDialog";
import { PluginUpdateDialog } from "./PluginUpdateDialog";
import { PluginUninstallDialog } from "./PluginUninstallDialog";
import { PluginAnomalyNotice } from "./PluginAnomalyNotice";
import { PluginComponentSummary } from "./PluginComponentSummary";
import {
  HeaderActionButton,
  NameBadge,
  PaneHeader,
  RowActionButton,
  SettingsCard,
} from "./settings-chrome";

// Plugins settings pane (ADR-0161, issues #1754/#1756): install a plugin from
// a local folder or a public GitHub repository as one unit, list the installed
// records with their components, and show the record / per-plugin load
// diagnosis. The install record is the source of truth -- the pane lists
// records, never directory-derived guesses.

/** Drop one keyed entry, returning a new record (issue #1775). */
function clearEntry<T>(record: Record<string, T>, id: string): Record<string, T> {
  const next = { ...record };
  delete next[id];
  return next;
}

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
  // One state owns the whole install flow (issue #1771): a null source means
  // the dialog opens on its GitHub source step; a set source goes straight to
  // the consent face.
  const [installFlow, setInstallFlow] = useState<{
    source: PluginInstallSource | null;
    replacePlugin?: PluginRecord;
  } | null>(null);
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
  // Hard-delete uninstall (issue #1760, simplified by #1781): one direct
  // confirmation. The row already shows the current version's component
  // sizes and credential slots (ADR-0161 Decision 12), and a plugin-owned
  // server's credentials are editable in the MCP pane, so no preview
  // round-trip precedes the confirm.
  const [uninstallTarget, setUninstallTarget] =
    useState<PluginRecord | null>(null);
  // Anomaly repair / replacement / record reset (issue #1761).
  const [reinstallChoice, setReinstallChoice] =
    useState<PluginRecord | null>(null);
  const [resetOpen, setResetOpen] = useState(false);
  // Row feedback is keyed by plugin id (issue #1775): one row's action must
  // not erase another row's in-flight check, up-to-date mark, repair spinner,
  // or error. Per-row icon actions make concurrent rows the normal workflow.
  // The post-update refresh is the deliberate exception: applying an update
  // clears every row's up-to-date mark, because those marks are transient
  // check feedback and the pane re-reads the listing right after.
  const [checkingIds, setCheckingIds] = useState<Record<string, true>>({});
  // Each mark carries the content digest the check matched (issue #1799): a
  // response that lands after a rollback writes the pre-rollback digest, which
  // no longer matches the row, so the mark stays hidden.
  const [upToDateIds, setUpToDateIds] = useState<Record<string, string>>({});
  const [repairingIds, setRepairingIds] = useState<Record<string, true>>({});
  const [rowErrors, setRowErrors] = useState<Record<string, string>>({});
  // The single pane-level error line reflects the most recent failed action
  // (issue #1775): a later rollback failure replaces an earlier toggle failure
  // instead of being masked by it. The listing read stays the fallback.
  const [paneError, setPaneError] = useState<unknown>(null);
  // The master switch (ADR-0161 Decision 13). The command returns the fresh
  // listing, which replaces the shared cache: the skills pane (plugin rows
  // carry the master state) and the MCP pane (owned rows gate on it) both
  // read the same key.
  const toggleMutation = useMutation({
    mutationFn: ({ id, enabled }: { id: string; enabled: boolean }) =>
      setPluginEnabled(id, enabled),
    onMutate: () => setPaneError(null),
    onSuccess: (fresh) => {
      queryClient.setQueryData(PLUGINS_QUERY_KEY, fresh);
      invalidateSkills(queryClient);
    },
    onError: (toggleError) => setPaneError(toggleError),
  });
  // Manual update check (ADR-0161 Decision 11): a source that differs opens
  // the review dialog; an unchanged source reports "up to date" on its row.
  const checkMutation = useMutation({
    mutationFn: checkPluginUpdate,
    onMutate: (id: string) => {
      setCheckingIds((prev) => ({ ...prev, [id]: true }));
      setUpToDateIds((prev) => clearEntry(prev, id));
      setRowErrors((prev) => clearEntry(prev, id));
      // The row's content digest at click time (issue #1801). Whatever swaps
      // the row's content mid-check -- a rollback (the issue's case), a
      // repair, a reinstall -- leaves the response describing the content
      // the check started on.
      return { rowDigestAtClick: findPlugin(id)?.content_digest };
    },
    onSuccess: (check, id, context) => {
      setCheckingIds((prev) => clearEntry(prev, id));
      const plugin = findPlugin(id);
      if (plugin === undefined) {
        // The listing was replaced between click and response and no longer
        // holds this plugin: give up explicitly and re-read the record, so the
        // finished check is accounted for instead of vanishing silently.
        void queryClient.invalidateQueries({ queryKey: PLUGINS_QUERY_KEY });
        return;
      }
      if (check.available) {
        // Any mid-check change to the row's content -- a rollback (the
        // issue's case), a repair, a reinstall -- leaves the row's digest
        // different from the one the check started on: the response's diff
        // and versions describe content the row no longer holds, so opening
        // the review face would understate the real change (issue #1801).
        // Discard silently -- the user re-runs the check to get a fresh one.
        if (context.rowDigestAtClick !== plugin.content_digest) return;
        setUpdateTarget({ plugin, check });
      } else {
        // The content digest the check matched, not the row's digest now: a
        // rollback that landed mid-check leaves the two different, and the
        // stale mark must not hide the fact that an update is still available.
        setUpToDateIds((prev) => ({ ...prev, [id]: check.digest }));
      }
    },
    onError: (checkError, id) => {
      setCheckingIds((prev) => clearEntry(prev, id));
      // The row may have been uninstalled while the check was in flight. A
      // rejection must not write feedback onto an id that no longer exists,
      // or a later install reusing the id would revive the stale error
      // (issue #1777). Mirrors the missing-plugin guard on the success path.
      if (findPlugin(id) === undefined) return;
      setRowErrors((prev) => ({ ...prev, [id]: fmtError(checkError, intl) }));
    },
  });
  const rollbackMutation = useMutation({
    mutationFn: rollbackPlugin,
    onMutate: () => setPaneError(null),
    onSuccess: (fresh, id) => {
      queryClient.setQueryData(PLUGINS_QUERY_KEY, fresh);
      invalidateSkills(queryClient);
      onAppConfigChanged?.();
      setRollbackTarget(null);
      // A rollback can keep the same version string while changing content
      // (a source that declares no version keeps the recorded one), so the
      // mark is cleared unconditionally rather than version-compared.
      setUpToDateIds((prev) => clearEntry(prev, id));
    },
    onError: (rollbackError) => setPaneError(rollbackError),
  });
  // Anomaly repair (issue #1761): one command reconciles drifted MCP servers
  // and re-materializes a broken version from the recorded source. A failure
  // lands on the row; the reinstall entry stays available beside it.
  const repairMutation = useMutation({
    mutationFn: repairPlugin,
    onMutate: (id: string) => {
      setRepairingIds((prev) => ({ ...prev, [id]: true }));
      setRowErrors((prev) => clearEntry(prev, id));
    },
    onSuccess: (fresh) => {
      queryClient.setQueryData(PLUGINS_QUERY_KEY, fresh);
      invalidateSkills(queryClient);
      onAppConfigChanged?.();
    },
    onError: (repairError, id) => {
      // The plugin may have been uninstalled while the repair was in flight;
      // a dead id must not collect an error a reinstall would revive
      // (issue #1777). Mirrors the check mutation's onError guard.
      if (findPlugin(id) === undefined) return;
      setRowErrors((prev) => ({ ...prev, [id]: fmtError(repairError, intl) }));
    },
    onSettled: (_data, _error, id) => {
      setRepairingIds((prev) => clearEntry(prev, id));
    },
  });
  // Record reset (issue #1761): the backend backs the record up and writes an
  // empty one; the page then reads the clean install.
  const resetMutation = useMutation({
    mutationFn: resetPluginRecord,
    onSuccess: (fresh) => {
      queryClient.setQueryData(PLUGINS_QUERY_KEY, fresh);
      invalidateSkills(queryClient);
      setResetOpen(false);
    },
  });
  // The row that opened the install flow in reinstall mode. The dialog keeps
  // the record identity; only the source's components replace the old ones.
  function startReinstall(target: PluginRecord) {
    setReinstallChoice(null);
    void pickFolder(target);
  }
  function startReinstallGithub(target: PluginRecord) {
    setReinstallChoice(null);
    setInstallFlow({ source: null, replacePlugin: target });
  }
  // Guards in mutation callbacks must see the listing as of *now*: a pending
  // mutation's options only refresh after the next commit, so a closure over
  // the rendered `listing` can lag a same-tick setQueryData (issue #1777).
  // The query cache is the synchronous source of truth.
  function findPlugin(id: string): PluginRecord | undefined {
    const cached = queryClient.getQueryData<PluginListing>(PLUGINS_QUERY_KEY);
    return cached?.plugins
      .map((entry) => entry.plugin)
      .find((entry) => entry.id === id);
  }
  const uninstallMutation = useMutation({
    mutationFn: uninstallPlugin,
    onSuccess: (fresh, id) => {
      queryClient.setQueryData(PLUGINS_QUERY_KEY, fresh);
      invalidateSkills(queryClient);
      onAppConfigChanged?.();
      setUninstallTarget(null);
      // Row feedback is keyed by plugin id, so an uninstall must drop every
      // slot for this id: a later reinstall reuses the same id and would
      // otherwise revive the old row's mark or error (issue #1777).
      setCheckingIds((prev) => clearEntry(prev, id));
      setUpToDateIds((prev) => clearEntry(prev, id));
      setRepairingIds((prev) => clearEntry(prev, id));
      setRowErrors((prev) => clearEntry(prev, id));
    },
    onError: () => {
      // The plugin directory may already be gone even though the record
      // survived; refresh the row's load diagnosis.
      void queryClient.invalidateQueries({ queryKey: PLUGINS_QUERY_KEY });
    },
  });
  function refreshAfterUpdate() {
    setUpdateTarget(null);
    setUpToDateIds({});
    void queryClient.invalidateQueries({ queryKey: PLUGINS_QUERY_KEY });
    invalidateSkills(queryClient);
    onAppConfigChanged?.();
  }

  // The listing read and the toggle / rollback writes share one error line:
  // the pane never stacks two alerts for the same surface, and the latest
  // failed write owns the line.
  const displayError = paneError ?? error;

  async function pickFolder(replace?: PluginRecord) {
    // A retry supersedes the previous failure, matching the mutations'
    // onMutate convention (issues #1775/#1777).
    if (replace) {
      setRowErrors((prev) => clearEntry(prev, replace.id));
    } else {
      setPaneError(null);
    }
    // Directory picker: `multiple: false` narrows the plugin's union return to
    // string | null in practice; the typeof guard is the defensive normalize
    // (parallel to pickDataDirectory). A picker failure lands on
    // the surface that opened it -- the row for an in-row reinstall, the pane
    // otherwise -- instead of escaping as an unhandled rejection (issue #1777).
    let picked: string | null;
    try {
      const result = await open({ directory: true, multiple: false });
      picked = typeof result === "string" ? result : null;
    } catch (pickError) {
      if (replace) {
        setRowErrors((prev) => ({
          ...prev,
          [replace.id]: fmtError(pickError, intl),
        }));
      } else {
        setPaneError(pickError);
      }
      return;
    }
    if (picked) {
      setInstallFlow({
        source: { kind: "local", dir: picked },
        replacePlugin: replace,
      });
    }
  }

  return (
    <div>
      <PaneHeader
        title={<FormattedMessage id="settings.plugins.title" defaultMessage="Plugins" />}
        description={(
          <FormattedMessage
            id="settings.plugins.description"
            defaultMessage="Install plugins from a local folder or a public GitHub repository. Installed skills appear in the skill list as plugin:skill."
          />
        )}
        action={(
          <div className="flex items-center gap-1">
            <HeaderActionButton
              label={intl.formatMessage({
                id: "settings.plugins.install",
                defaultMessage: "Install from folder…",
              })}
              icon={Plus}
              onClick={() => void pickFolder()}
            />
            <HeaderActionButton
              label={intl.formatMessage({
                id: "settings.plugins.installGithub",
                defaultMessage: "Install from GitHub…",
              })}
              icon={GitBranch}
              onClick={() => setInstallFlow({ source: null })}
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
              values={{ detail: listing.error.detail }}
            />
          </p>
          <p className="text-muted-foreground mt-1 text-sm">
            {listing.error.kind === "Corrupt" && (
              <FormattedMessage
                id="settings.plugins.recordCorruptHint"
                defaultMessage="Reset the record to start over. Plugin folders and MCP entries stay on disk and must be removed by hand."
              />
            )}
            {listing.error.kind === "UnsupportedVersion" && (
              <FormattedMessage
                id="settings.plugins.recordUnsupportedHint"
                defaultMessage="The record was written by a newer version of this app. Reset it to start over."
              />
            )}
            {listing.error.kind === "Missing" && (
              <FormattedMessage
                id="settings.plugins.recordMissingHint"
                defaultMessage="The install record is missing while plugin folders exist. Reset to create a new record, then reinstall the affected plugins."
              />
            )}
            {listing.error.kind === "Unreadable" && (
              <FormattedMessage
                id="settings.plugins.recordUnreadableHint"
                defaultMessage="The record file could not be read (permissions or a temporary file error). Retry; if it persists, check the plugins folder."
              />
            )}
          </p>
          {listing.error.kind !== "Unreadable" && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="mt-2"
              disabled={resetMutation.isPending}
              onClick={() => setResetOpen(true)}
            >
              <FormattedMessage
                id="settings.plugins.recordReset"
                defaultMessage="Reset install record…"
              />
            </Button>
          )}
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
          {listing.plugins.map(({ plugin, anomaly }) => {
            return (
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
                    {plugin.slug !== plugin.display_name && (
                      <NameBadge>{plugin.slug}</NameBadge>
                    )}
                    <span className="text-muted-foreground shrink-0 font-mono text-xs">
                      <FormattedMessage
                        id="settings.plugins.version"
                        defaultMessage="v{version}"
                        values={{ version: plugin.version }}
                      />
                    </span>
                    {!plugin.enabled && (
                      <NameBadge>
                        <FormattedMessage
                          id="common.disabled"
                          defaultMessage="Disabled"
                        />
                      </NameBadge>
                    )}
                  </div>
                  <PluginComponentSummary components={plugin.components} />
                  {anomaly !== null && (
                    <PluginAnomalyNotice
                      anomaly={anomaly}
                      repairing={repairingIds[plugin.id] === true}
                      onRepair={() => repairMutation.mutate(plugin.id)}
                      onReinstall={() => setReinstallChoice(plugin)}
                    />
                  )}
                  {checkingIds[plugin.id] === true && (
                    <p className="text-muted-foreground mt-1 text-xs">
                      <FormattedMessage
                        id="settings.plugins.checking"
                        defaultMessage="Checking for updates…"
                      />
                    </p>
                  )}
                  {upToDateIds[plugin.id] === plugin.content_digest && (
                    <p className="mt-1 text-xs">
                      <NameBadge variant="success">
                        <span className="inline-flex items-center gap-1">
                          <Check className="size-3" aria-hidden />
                          <FormattedMessage
                            id="settings.plugins.upToDate"
                            defaultMessage="Up to date"
                          />
                        </span>
                      </NameBadge>
                    </p>
                  )}
                  {rowErrors[plugin.id] !== undefined && (
                    <p className="text-destructive mt-1 text-xs" role="alert">
                      {rowErrors[plugin.id]}
                    </p>
                  )}
                </div>
                <div className="flex shrink-0 items-center gap-0.5">
                  {/* The master switch (ADR-0161 Decision 13): off means every
                      component is dormant -- skills stay in the settings listing
                      gated (seed and invocation refuse them) and MCP servers
                      leave the turn's effective set. Component-level state is
                      preserved and returns on re-enable. */}
                  <Switch
                    className="mt-0.5 mr-1.5"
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
                  <RowActionButton
                    disabled={checkingIds[plugin.id] === true}
                    spinning={checkingIds[plugin.id] === true}
                    label={intl.formatMessage(
                      {
                        id: "settings.plugins.checkUpdateLabel",
                        defaultMessage: "Check {name} for updates",
                      },
                      { name: plugin.display_name },
                    )}
                    icon={RefreshCw}
                    onClick={() => checkMutation.mutate(plugin.id)}
                  />
                  {plugin.previous !== null && (
                    <RowActionButton
                      disabled={rollbackMutation.isPending}
                      label={intl.formatMessage(
                        {
                          id: "settings.plugins.rollbackLabel",
                          defaultMessage: "Roll back {name}",
                        },
                        { name: plugin.display_name },
                      )}
                      icon={History}
                      onClick={() => setRollbackTarget(plugin)}
                    />
                  )}
                  <RowActionButton
                    destructive
                    disabled={uninstallMutation.isPending}
                    label={intl.formatMessage(
                      {
                        id: "settings.plugins.uninstallLabel",
                        defaultMessage: "Uninstall {name}",
                      },
                      { name: plugin.display_name },
                    )}
                    icon={Trash2}
                    onClick={() => {
                      // Drop any failure text left from a previous attempt
                      // before reopening.
                      uninstallMutation.reset();
                      setUninstallTarget(plugin);
                    }}
                  />
                </div>
              </div>
            );
          })}
        </SettingsCard>
      )}

      {installFlow !== null && (
        <PluginInstallDialog
          source={installFlow.source}
          replacePlugin={installFlow.replacePlugin}
          onClose={() => setInstallFlow(null)}
          onInstalled={(skipped) => {
            setInstallFlow(null);
            setLastSkipped(skipped);
            void queryClient.invalidateQueries({ queryKey: PLUGINS_QUERY_KEY });
            invalidateSkills(queryClient);
            onAppConfigChanged?.();
          }}
        />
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

      <AlertDialog
        open={reinstallChoice !== null}
        onOpenChange={(next) => {
          if (!next) setReinstallChoice(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              <FormattedMessage
                id="settings.plugins.anomaly.reinstallTitle"
                defaultMessage="Reinstall {name} from a new source"
                values={{ name: reinstallChoice?.display_name ?? "" }}
              />
            </AlertDialogTitle>
            <AlertDialogDescription>
              <FormattedMessage
                id="settings.plugins.anomaly.reinstallDescription"
                defaultMessage="The plugin keeps its name, slug, and switches; the new source replaces its files and MCP servers."
              />
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel onClick={() => setReinstallChoice(null)}>
              <FormattedMessage
                id="settings.plugins.anomaly.reinstallCancel"
                defaultMessage="Cancel"
              />
            </AlertDialogCancel>
            <AlertDialogAction
              onClick={() =>
                reinstallChoice && startReinstall(reinstallChoice)}
            >
              <FormattedMessage
                id="settings.plugins.anomaly.reinstallFolder"
                defaultMessage="From folder…"
              />
            </AlertDialogAction>
            <AlertDialogAction
              onClick={() =>
                reinstallChoice && startReinstallGithub(reinstallChoice)}
            >
              <FormattedMessage
                id="settings.plugins.anomaly.reinstallGithub"
                defaultMessage="From GitHub…"
              />
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog
        open={resetOpen}
        onOpenChange={(next) => {
          if (!next && !resetMutation.isPending) setResetOpen(false);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              <FormattedMessage
                id="settings.plugins.recordResetTitle"
                defaultMessage="Reset the plugin install record?"
              />
            </AlertDialogTitle>
            <AlertDialogDescription>
              <FormattedMessage
                id="settings.plugins.recordResetDescription"
                defaultMessage="The current record is backed up as installed.json.bak and replaced with an empty one. Plugin folders, MCP entries, and stored credentials are left behind and must be removed by hand."
              />
            </AlertDialogDescription>
          </AlertDialogHeader>
          {resetMutation.error !== null && (
            <p className="text-destructive text-sm" role="alert">
              {fmtError(resetMutation.error, intl)}
            </p>
          )}
          <AlertDialogFooter>
            <AlertDialogCancel
              disabled={resetMutation.isPending}
              onClick={() => setResetOpen(false)}
            >
              <FormattedMessage
                id="settings.plugins.recordResetCancel"
                defaultMessage="Cancel"
              />
            </AlertDialogCancel>
            <AlertDialogAction
              disabled={resetMutation.isPending}
              onClick={(event) => {
                // Keep the dialog open until the reset lands so its failure
                // can be read in place.
                event.preventDefault();
                resetMutation.mutate();
              }}
            >
              <FormattedMessage
                id="settings.plugins.recordResetConfirm"
                defaultMessage="Reset"
              />
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      {uninstallTarget !== null && (
        <PluginUninstallDialog
          displayName={uninstallTarget.display_name}
          isPending={uninstallMutation.isPending}
          error={uninstallMutation.error}
          onConfirm={() => uninstallMutation.mutate(uninstallTarget.id)}
          onCancel={() => setUninstallTarget(null)}
        />
      )}
    </div>
  );
}
