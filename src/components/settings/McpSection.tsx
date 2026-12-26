import { useMemo, useRef, useState, type ReactNode } from "react";
import { FormattedMessage, useIntl } from "react-intl";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  AlertCircle,
  CheckCircle2,
  Download,
  MinusCircle,
  Pencil,
  Plus,
  Trash2,
  Zap,
} from "lucide-react";
import { Tooltip, TooltipContent, TooltipTrigger } from "../ui/tooltip";

import type {
  McpAuthStatus,
  McpProbeResult,
  McpServerConfig,
  McpToolInfo,
} from "../../types/mcp";
import {
  cancelMcpOAuth,
  clearMcpServerSecret,
  clearMcpServerHeaderSecret,
  deleteMcpServer,
  listMcpOAuthStatuses,
  listMcpServers,
  listPlugins,
  probeMcpServer,
  resetMcpRegistry,
  signInMcpOAuth,
  signOutMcpOAuth,
  upsertMcpServer,
} from "../../api";
import { errorDetail, fmtError } from "../../lib/error-presentation";
import {
  MCP_OAUTH_STATUSES_QUERY_KEY,
  MCP_SERVERS_QUERY_KEY,
} from "../../lib/mcp-query";
import { PLUGINS_QUERY_KEY } from "../../lib/plugins-query";
import { cn } from "../../lib/utils";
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
import { Switch } from "../ui/switch";
import {
  HeaderActionButton,
  NameBadge,
  PaneFilterBar,
  RowActionButton,
  RowFoldChevron,
  PaneHeader,
  SettingsCard,
} from "./settings-chrome";
import { useRegistryPane } from "./useRegistryPane";
import { McpImportDialog } from "./McpImportDialog";
import { McpServerForm } from "./McpServerForm";
import { upsertMirror } from "./mcp-mirror";
import { clearRemovedServerSecrets } from "./mcp-finalize";
import { TechnicalDetailsFold } from "../common/TechnicalDetailsFold";

// The pane's navigation name: the list header and the create/edit form share
// it -- the form keeps the name for section context, without the list-only
// action buttons.
const NAV_TITLE = (
  <FormattedMessage id="settings.nav.mcp" defaultMessage="MCP Servers" />
);

// The searchable projection the registry pane filters rows by: hoisted so
// its identity is stable across renders and the visible memo holds
// (issue #1126).
const SEARCHABLE = (s: McpServerConfig) => s.display_name;

// Stable empty list for the pre-load / error render (keeps the useMemo
// dependency identity steady while the query has no data).
const EMPTY_SERVERS: McpServerConfig[] = [];

/** Fold one probe outcome into the row's auth-status overrides: an explicit
 *  typed status wins; a successful probe with no OAuth state clears the row
 *  (not required); a failed probe without a status drops any stale override. */
function withProbeAuthOverride(
  prev: Record<string, McpAuthStatus>,
  serverId: string,
  probeResult: McpProbeResult,
): Record<string, McpAuthStatus> {
  const next = { ...prev };
  if (probeResult.auth_status) {
    next[serverId] = probeResult.auth_status;
  } else if (probeResult.connected) {
    next[serverId] = { kind: "not_required" };
  } else {
    delete next[serverId];
  }
  return next;
}

// MCP servers settings pane (issue #387 + #388). Two sub-views managed by local
// state: "list" shows every configured server with a connection status dot,
// expandable tool list, per-row Test/Edit/Delete buttons; "form" shows the
// add/edit form (Form/JSON dual-mode) for one server. The Add button and each
// row's Edit button switch to the form; the form's back link returns to the
// list. After save, the form hands the finalized config + probe result back so
// the list shows the new entry + its status dot immediately.

/** Per-server probe status held in local state (issue #387). The initial state
 *  is "untested" (gray); the Test button transitions through "testing" →
 *  "connected" (green) / "failed" (red). */
type ProbeState =
  | { kind: "idle" }
  | { kind: "testing" }
  | { kind: "done"; result: McpProbeResult };

type AuthBusy = "signing_in" | "signing_out" | "cancelling";

type DeleteTarget = {
  id: string;
  displayName: string;
  keychainEnvKeys: string[];
  keychainHeaderKeys: string[];
};

type FormTarget = {
  server: McpServerConfig;
  isEdit: boolean;
  /** Plugin-owned server (#1781): config read-only, credentials editable. */
  isCredentialsOnly?: boolean;
};

export function McpSection() {
  const intl = useIntl();
  const queryClient = useQueryClient();

  // Sub-view: "list" (server list) or "form" (add/edit one server).
  const [formTarget, setFormTarget] = useState<FormTarget | null>(null);

  // Probe state keyed by server id. Survives across re-renders; the form's
  // onSaved callback seeds the entry for a newly added/edited server.
  const [probeStates, setProbeStates] = useState<Record<string, ProbeState>>(
    {},
  );
  // OAuth authorization state (issue #1868): bulk stored status from the
  // backend, overlaid with the latest probe/sign-in/sign-out outcome.
  const [authOverrides, setAuthOverrides] = useState<
    Record<string, McpAuthStatus>
  >({});
  const [authBusy, setAuthBusy] = useState<Record<string, AuthBusy>>({});
  const cancelledSignIns = useRef<Set<string>>(new Set());
  const [expandedRows, setExpandedRows] = useState<Set<string>>(new Set());
  const [deleteTarget, setDeleteTarget] = useState<DeleteTarget | null>(null);
  const [importOpen, setImportOpen] = useState(false);
  // Monotonic counter that increments each time the import dialog opens, used
  // as the dialog's `key` so React creates a fresh instance (resetting all
  // internal step/state) without a setState-in-effect (react-hooks lint).
  const [importEpoch, setImportEpoch] = useState(0);
  const [resetting, setResetting] = useState(false);
  // The corrupt-registry reset confirms first (like the per-server delete):
  // overwriting the file destroys every configured server, so the raw
  // action never fires from a single click.
  const [resetOpen, setResetOpen] = useState(false);

  // The MCP list comes from its own IPC (ADR-0166), not the app-config
  // snapshot: a corrupt/unknown-version registry rejects here with the typed
  // McpRegistryUnreadable and surfaces as a local error + reset entry.
  const serversQuery = useQuery({
    queryKey: MCP_SERVERS_QUERY_KEY,
    queryFn: listMcpServers,
  });
  const servers = serversQuery.data ?? EMPTY_SERVERS;
  const oauthStatusesQuery = useQuery({
    queryKey: MCP_OAUTH_STATUSES_QUERY_KEY,
    queryFn: listMcpOAuthStatuses,
  });
  const storedAuthStatuses = oauthStatusesQuery.data ?? {};

  function setCachedServers(next: McpServerConfig[]) {
    queryClient.setQueryData(MCP_SERVERS_QUERY_KEY, next);
  }
  function upsertCached(finalized: McpServerConfig) {
    queryClient.setQueryData<McpServerConfig[]>(
      MCP_SERVERS_QUERY_KEY,
      (prev) => upsertMirror(prev ?? [], finalized),
    );
  }
  // Plugin ownership annotation (ADR-0161 Decision 6, #1757): the owner lives
  // in the plugin record's component list, never on McpServerConfig. The
  // listing shares its cache with the plugins pane, so an install refreshes
  // both. A listing failure leaves rows unannotated (their config still shows).
  const { data: pluginListing } = useQuery({
    queryKey: PLUGINS_QUERY_KEY,
    queryFn: listPlugins,
  });
  // The owning plugin per server, with its master switch (ADR-0161 Decision
  // 13): a server owned by a disabled plugin is dormant regardless of its own
  // config flag -- the backend drops it from the turn's effective set, and the
  // row shows the effective state with the component switch locked (its own
  // state is preserved and returns when the plugin is re-enabled).
  const owners = useMemo(() => {
    const map = new Map<
      string,
      { displayName: string; pluginEnabled: boolean }
    >();
    for (const entry of pluginListing?.plugins ?? []) {
      for (const server of entry.plugin.components.mcp_servers) {
        map.set(server.server_id, {
          displayName: entry.plugin.display_name,
          pluginEnabled: entry.plugin.enabled,
        });
      }
    }
    return map;
  }, [pluginListing]);
  const existingNames = useMemo(
    () => new Set(servers.map((s) => s.display_name)),
    [servers],
  );
  // The pane state machine (list filter + error face + write wrapper + the
  // two busy lanes) rides the shared hook (issue #1123). `deleting` stays
  // local: the confirm write itself is the hook's lane, but the keychain
  // sweep after a successful delete extends the dialog's busy gate past it.
  const {
    search,
    setSearch,
    filter,
    setFilter,
    visible: filteredServers,
    error,
    report,
    clearError,
    runCommit,
    togglingKey: togglingId,
    toggle,
    runConfirm,
  } = useRegistryPane(servers, SEARCHABLE);
  const [deleting, setDeleting] = useState(false);

  function handleAdd() {
    setFormTarget({
      server: {
        id: "",
        display_name: "",
        transport: { type: "stdio", command: "", args: [] },
        env: {},
        keychain_env_keys: [],
        keychain_header_keys: [],
        timeout_ms: null,
        // A new server saves enabled (ADR-0106 Decision 4 -- the form's save
        // is explicit intent); the row toggle is the only writer afterwards.
        enabled: true,
      },
      isEdit: false,
    });
  }

  function handleEdit(server: McpServerConfig, isCredentialsOnly: boolean) {
    setFormTarget({ server, isEdit: true, isCredentialsOnly });
  }

  /** ADR-0106: the row-level enable toggle. One field edit over the SAME
   *  upsert path the form uses (no dedicated switch IPC -- the toggle is an
   *  upsert, nothing more). Enabled = the server enters every session's
   *  effective tool surface; disabled = dormant (no connect, no spawn, no
   *  keychain secret read). Persists on disk, then updates the shared cache. */
  async function handleToggleEnabled(
    server: McpServerConfig,
    enabled: boolean,
  ) {
    await toggle(server.id, async () => {
      const finalized = await upsertMcpServer({ ...server, enabled });
      upsertCached(finalized);
      return null;
    });
  }

  /** Called by the form after its save — an upsert on a full save, none on
   *  a credentials-only one — plus secrets and probe. Stores the probe
   *  result, syncs a full save into the shared list cache in place (#659),
   *  and returns to the list. */
  async function handleFormSaved(
    finalized: McpServerConfig,
    probeResult: McpProbeResult,
  ) {
    setProbeStates((prev) => ({
      ...prev,
      [finalized.id]: { kind: "done", result: probeResult },
    }));
    setAuthOverrides((prev) =>
      withProbeAuthOverride(prev, finalized.id, probeResult),
    );
    void queryClient.invalidateQueries({ queryKey: MCP_OAUTH_STATUSES_QUERY_KEY });
    if (probeResult.connected) {
      setExpandedRows((prev) => new Set(prev).add(finalized.id));
    }
    // A credentials-only save (#1781) changed nothing in the config entry:
    // the keychain write and the probe are the whole write.
    if (formTarget?.isCredentialsOnly !== true) {
      upsertCached(finalized);
    }
    setFormTarget(null);
  }

  /** Called by the import dialog after batch upsert + probe complete. Syncs
   *  each finalized config into the shared list cache (row order preserved,
   *  #659) and stores probe results so the list shows the new entries +
   *  status dots immediately (issue #390). */
  async function handleImported(
    results: { config: McpServerConfig; probeResult: McpProbeResult }[],
  ) {
    // Seed probe states for all imported servers.
    setProbeStates((prev) => {
      const next = { ...prev };
      for (const { config, probeResult } of results) {
        next[config.id] = { kind: "done", result: probeResult };
      }
      return next;
    });
    // Auto-expand connected servers so the user sees the tools.
    setExpandedRows((prev) => {
      const next = new Set(prev);
      for (const { config, probeResult } of results) {
        if (probeResult.connected) next.add(config.id);
      }
      return next;
    });
    // Upsert semantics per entry: new ids append, existing ids replace in
    // place — an imported id that matches a configured row keeps its
    // position (#659).
    queryClient.setQueryData<McpServerConfig[]>(
      MCP_SERVERS_QUERY_KEY,
      (prev) =>
        results.reduce(
          (acc, r) => upsertMirror(acc, r.config),
          prev ?? [],
        ),
    );
    setAuthOverrides((prev) =>
      results.reduce(
        (acc, { config, probeResult }) =>
          withProbeAuthOverride(acc, config.id, probeResult),
        prev,
      ),
    );
    void queryClient.invalidateQueries({ queryKey: MCP_OAUTH_STATUSES_QUERY_KEY });
  }

  function toggleRow(id: string) {
    setExpandedRows((prev) => {
      const next = new Set(prev);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
  }

  async function handleProbe(server: McpServerConfig) {
    setProbeStates((prev) => ({ ...prev, [server.id]: { kind: "testing" } }));
    clearError();
    try {
      const result = await probeMcpServer(server);
      setProbeStates((prev) => ({
        ...prev,
        [server.id]: { kind: "done", result },
      }));
      setAuthOverrides((prev) =>
        withProbeAuthOverride(prev, server.id, result),
      );
      // Auto-expand the row so the user sees the tools immediately on success.
      if (result.connected) {
        setExpandedRows((prev) => new Set(prev).add(server.id));
      }
    } catch (e) {
      setProbeStates((prev) => ({
        ...prev,
        [server.id]: {
          kind: "done",
          result: { connected: false, tools: [], error: fmtError(e, intl) },
        },
      }));
    }
  }

  async function handleSignIn(server: McpServerConfig) {
    clearError();
    cancelledSignIns.current.delete(server.id);
    setAuthBusy((prev) => ({ ...prev, [server.id]: "signing_in" }));
    try {
      const result = await signInMcpOAuth(server.id);
      setProbeStates((prev) => ({
        ...prev,
        [server.id]: { kind: "done", result },
      }));
      setAuthOverrides((prev) => ({
        ...prev,
        [server.id]: result.auth_status ?? { kind: "authorized" },
      }));
      if (result.connected) {
        setExpandedRows((prev) => new Set(prev).add(server.id));
      }
    } catch (e) {
      if (!cancelledSignIns.current.has(server.id)) {
        report(e);
      }
    } finally {
      cancelledSignIns.current.delete(server.id);
      setAuthBusy((prev) => {
        const next = { ...prev };
        delete next[server.id];
        return next;
      });
    }
  }

  async function handleCancelSignIn(server: McpServerConfig) {
    cancelledSignIns.current.add(server.id);
    setAuthBusy((prev) => ({ ...prev, [server.id]: "cancelling" }));
    try {
      await cancelMcpOAuth(server.id);
    } catch (e) {
      cancelledSignIns.current.delete(server.id);
      report(e);
      setAuthBusy((prev) => ({ ...prev, [server.id]: "signing_in" }));
    }
  }

  async function handleSignOut(server: McpServerConfig) {
    clearError();
    setAuthBusy((prev) => ({ ...prev, [server.id]: "signing_out" }));
    try {
      const status = await signOutMcpOAuth(server.id);
      setAuthOverrides((prev) => ({ ...prev, [server.id]: status }));
      setProbeStates((prev) => ({ ...prev, [server.id]: { kind: "idle" } }));
    } catch (e) {
      report(e);
    } finally {
      setAuthBusy((prev) => {
        const next = { ...prev };
        delete next[server.id];
        return next;
      });
    }
  }

  async function handleResetRegistry() {
    setResetting(true);
    await runCommit(async () => {
      await resetMcpRegistry();
      await serversQuery.refetch();
      setAuthOverrides({});
      void queryClient.invalidateQueries({
        queryKey: MCP_OAUTH_STATUSES_QUERY_KEY,
      });
      return null;
    });
    setResetting(false);
    setResetOpen(false);
  }

  async function handleConfirmDelete() {
    if (!deleteTarget) return;
    setDeleting(true);
    // Remove the config entry first (the primary action). If this fails,
    // the server is still intact — secrets are preserved (reversed from
    // the original clear-then-remove order to avoid a partial-failure
    // window where secrets are wiped but the config persists).
    const err = await runConfirm(async () => {
      const next = await deleteMcpServer(deleteTarget.id);
      setCachedServers(next);
      return null;
    });
    if (err === null) {
      // Config removed — clean up local state for the removed server.
      const removedId = deleteTarget.id;
      const removedKeyFaces = {
        env: deleteTarget.keychainEnvKeys,
        header: deleteTarget.keychainHeaderKeys,
      };
      setProbeStates((prev) => {
        const next = { ...prev };
        delete next[removedId];
        return next;
      });
      setAuthOverrides((prev) => {
        const next = { ...prev };
        delete next[removedId];
        return next;
      });
      void queryClient.invalidateQueries({ queryKey: MCP_OAUTH_STATUSES_QUERY_KEY });
      setExpandedRows((prev) => {
        const next = new Set(prev);
        next.delete(removedId);
        return next;
      });
      setDeleteTarget(null);
      // Clear both keychain account families behind the removed server
      // through the SAME secret lifecycle species the form's save uses
      // (issue #1115) — no second divergent copy. Best-effort: the config
      // entry is already gone, but a failure is surfaced on the pane's
      // error banner (never a silent console.warn); an orphaned keychain
      // entry is inert — keyed by the removed server's uuid id, nothing
      // reads it.
      const warnings = await clearRemovedServerSecrets(
        removedId,
        removedKeyFaces,
        {
          ipc: { clearMcpServerSecret, clearMcpServerHeaderSecret },
          formatError: (e) => fmtError(e, intl),
        },
      );
      if (warnings.length > 0) {
        report(warnings.join("; "));
      }
    }
    // runConfirm never rejects, so the busy flag always clears (no finally
    // needed).
    setDeleting(false);
  }

  // --- Form view ----------------------------------------------------------
  if (formTarget) {
    return (
      <div>
        {/* The navigation name stays above the form (the section context);
            the list header's action buttons do not -- they are list-only. */}
        <PaneHeader title={NAV_TITLE} />
        <McpServerForm
          key={formTarget.server.id || "new"}
          initialServer={formTarget.server}
          isEdit={formTarget.isEdit}
          isCredentialsOnly={formTarget.isCredentialsOnly}
          onSaved={(finalized, probeResult) =>
            void handleFormSaved(finalized, probeResult)}
          onCancel={() => setFormTarget(null)}
        />
      </div>
    );
  }

  // --- List view ----------------------------------------------------------
  return (
    <div>
      <PaneHeader
        title={NAV_TITLE}
        description={(
          <FormattedMessage
            id="settings.mcp.description"
            defaultMessage="Add external tool servers the agent can use. Test a server to see the tools it provides."
          />
        )}
        action={serversQuery.isError ? undefined : (
          <div className="flex items-center gap-1.5">
            <HeaderActionButton
              label={intl.formatMessage({
                id: "settings.new",
                defaultMessage: "New",
              })}
              icon={Plus}
              onClick={handleAdd}
            />
            <HeaderActionButton
              label={intl.formatMessage({
                id: "common.import",
                defaultMessage: "Import",
              })}
              icon={Download}
              onClick={() => {
                setImportEpoch((n) => n + 1);
                setImportOpen(true);
              }}
            />
          </div>
        )}
      />

      {serversQuery.isError ? (
        <SettingsCard data-testid="mcp-server-list-error">
          <div className="px-4 py-6 text-sm">
            <p className="text-destructive">
              {fmtError(serversQuery.error, intl)}
            </p>
            <p className="text-muted-foreground mt-1">
              <FormattedMessage
                id="settings.mcp.loadErrorHint"
                defaultMessage="Other settings are unaffected. Reset the MCP server list to recover."
              />
            </p>
            {/* The typed read error's technical reason (parse error, unknown
                version, secret-named field, IO) folds below the localized
                title so the user can tell a one-character typo apart from a
                file written by a newer app before choosing to reset. */}
            <TechnicalDetailsFold detail={errorDetail(serversQuery.error)} />
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="mt-3"
              disabled={resetting}
              onClick={() => setResetOpen(true)}
            >
              <FormattedMessage
                id="settings.mcp.resetRegistry"
                defaultMessage="Reset MCP servers"
              />
            </Button>
          </div>
        </SettingsCard>
      ) : (
        <>
          {/* The search + status filter ride the shared list posture (the
              skills / agents pane row). */}
          <PaneFilterBar
            idPrefix="mcp"
            placeholder={intl.formatMessage({
              id: "settings.mcp.searchPlaceholder",
              defaultMessage: "Search servers…",
            })}
            search={search}
            onSearchChange={setSearch}
            filter={filter}
            onFilterChange={setFilter}
          />

          {servers.length > 0 && (
            <p className="mb-2 text-sm">
              <FormattedMessage
                id="settings.mcp.configuredCount"
                defaultMessage="Configured MCP servers <muted>{count}</muted>"
                values={{
                  count: servers.length,
                  muted: (chunks: ReactNode) => (
                    <span className="text-muted-foreground">{chunks}</span>
                  ),
                }}
              />
            </p>
          )}

          <SettingsCard data-testid="mcp-server-list">
            {servers.length === 0 ? (
              <div className="text-muted-foreground px-4 py-8 text-center text-sm">
                <FormattedMessage
                  id="settings.mcp.empty"
                  defaultMessage="No MCP servers configured yet. Click Add to set one up."
                />
              </div>
            ) : filteredServers.length === 0 ? (
              <div className="text-muted-foreground px-4 py-8 text-center text-sm">
                <FormattedMessage
                  id="settings.mcp.noResults"
                  defaultMessage="No servers match the current search and filter."
                />
              </div>
            ) : (
              filteredServers.map((server) => {
                const owner = owners.get(server.id);
                const probeState = probeStates[server.id] ?? { kind: "idle" };
                const probeAuth =
                  probeState.kind === "done"
                    ? probeState.result.auth_status
                    : undefined;
                const authStatus =
                  probeAuth ??
                  authOverrides[server.id] ??
                  storedAuthStatuses[server.id];
                return (
                  <McpServerRow
                    key={server.id}
                    server={server}
                    owner={owner?.displayName}
                    ownerDisabled={owner?.pluginEnabled === false}
                    probeState={probeState}
                    authStatus={authStatus}
                    authBusy={authBusy[server.id]}
                    expanded={expandedRows.has(server.id)}
                    toggling={togglingId === server.id}
                    onToggleRow={() => toggleRow(server.id)}
                    onToggleEnabled={(next) =>
                      void handleToggleEnabled(server, next)}
                    onProbe={() => void handleProbe(server)}
                    onSignIn={() => void handleSignIn(server)}
                    onSignOut={() => void handleSignOut(server)}
                    onCancelSignIn={() => void handleCancelSignIn(server)}
                    onEdit={() => handleEdit(server, owner !== undefined)}
                    onDelete={() =>
                      setDeleteTarget({
                        id: server.id,
                        displayName: server.display_name,
                        keychainEnvKeys: server.keychain_env_keys,
                        keychainHeaderKeys: server.keychain_header_keys,
                      })}
                  />
                );
              })
            )}
          </SettingsCard>
        </>
      )}

      {error && (
        <p className="settings-error mt-3 text-destructive text-sm">{error}</p>
      )}

      {deleteTarget && (
        <AlertDialog
          defaultOpen
          onOpenChange={(open) => {
            if (!open && !deleting) setDeleteTarget(null);
          }}
        >
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>
                <FormattedMessage
                  id="settings.mcp.confirmDeleteTitle"
                  defaultMessage="Delete MCP server {name}?"
                  values={{ name: deleteTarget.displayName }}
                />
              </AlertDialogTitle>
              <AlertDialogDescription>
                <FormattedMessage
                  id="settings.mcp.confirmDeleteBody"
                  defaultMessage="This permanently removes the server {name} and clears its stored secrets. This cannot be undone."
                  values={{ name: deleteTarget.displayName }}
                />
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel disabled={deleting}>
                <FormattedMessage
                  id="common.cancel"
                  defaultMessage="Cancel"
                />
              </AlertDialogCancel>
              <AlertDialogAction
                className="bg-destructive text-white hover:bg-destructive/90"
                disabled={deleting}
                onClick={(e) => {
                  // Prevent Radix AlertDialog auto-close so the deleting state
                  // can render while the IPC runs (cf. PR #136 pattern).
                  e.preventDefault();
                  void handleConfirmDelete();
                }}
              >
                {deleting ? (
                  <FormattedMessage
                    id="settings.deleting"
                    defaultMessage="Deleting…"
                  />
                ) : (
                  <FormattedMessage
                    id="common.delete"
                    defaultMessage="Delete"
                  />
                )}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      )}

      {resetOpen && (
        <AlertDialog
          defaultOpen
          onOpenChange={(open) => {
            if (!open && !resetting) setResetOpen(false);
          }}
        >
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>
                <FormattedMessage
                  id="settings.mcp.resetConfirmTitle"
                  defaultMessage="Reset the MCP server list?"
                />
              </AlertDialogTitle>
              <AlertDialogDescription>
                <FormattedMessage
                  id="settings.mcp.resetConfirmBody"
                  defaultMessage="This overwrites the MCP registry file with an empty list, removing every configured server. This cannot be undone."
                />
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel disabled={resetting}>
                <FormattedMessage
                  id="common.cancel"
                  defaultMessage="Cancel"
                />
              </AlertDialogCancel>
              <AlertDialogAction
                className="bg-destructive text-white hover:bg-destructive/90"
                disabled={resetting}
                onClick={(e) => {
                  // Prevent Radix auto-close so the resetting state renders
                  // while the IPC runs (the per-server delete pattern).
                  e.preventDefault();
                  void handleResetRegistry();
                }}
              >
                <FormattedMessage
                  id="settings.mcp.resetConfirmAction"
                  defaultMessage="Reset"
                />
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      )}

      <McpImportDialog
        key={importEpoch}
        open={importOpen}
        existingNames={existingNames}
        onClose={() => setImportOpen(false)}
        onImported={(results) => void handleImported(results)}
      />
    </div>
  );
}

type McpServerRowProps = {
  server: McpServerConfig;
  /** The owning plugin's display name, when a plugin installed this server. */
  owner?: string;
  /** The owning plugin's master switch is off (ADR-0161 Decision 13): the
   *  server is dormant regardless of its own flag; the switch shows the
   *  effective state and is locked. */
  ownerDisabled: boolean;
  probeState: ProbeState;
  /** OAuth authorization state for this row (issue #1868). */
  authStatus?: McpAuthStatus;
  authBusy?: AuthBusy;
  expanded: boolean;
  /** The row's enable-toggle write is in flight (ADR-0106): the switch is
   *  gated off so a second click cannot stack onto the pending upsert, and
   *  the row's Test/Edit/Delete buttons gate too -- an edit form opening on
   *  the pre-toggle snapshot could otherwise save the stale `enabled` back
   *  over the in-flight write. */
  toggling: boolean;
  onToggleRow: () => void;
  onToggleEnabled: (enabled: boolean) => void;
  onProbe: () => void;
  onSignIn: () => void;
  onSignOut: () => void;
  onCancelSignIn: () => void;
  onEdit: () => void;
  onDelete: () => void;
};

function McpServerRow({
  server,
  owner,
  ownerDisabled,
  probeState,
  authStatus,
  authBusy,
  expanded,
  toggling,
  onToggleRow,
  onToggleEnabled,
  onProbe,
  onSignIn,
  onSignOut,
  onCancelSignIn,
  onEdit,
  onDelete,
}: McpServerRowProps) {
  const intl = useIntl();
  // The effective state: the plugin master switch is absolute, so a component
  // enabled on its own still reads dormant while its plugin is off.
  const effectiveEnabled = server.enabled && !ownerDisabled;
  // A plugin-owned server's config is the plugin record's; only its declared
  // credential rows can be edited (#1781), and only when it has any. The
  // editable face follows the transport, matching the form's env / header
  // editor split: a remote row's env face is dormant, not editable.
  const hasCredentials =
    server.transport.type === "stdio"
      ? server.keychain_env_keys.length > 0
      : server.keychain_header_keys.length > 0;
  const canEdit = owner === undefined || hasCredentials;
  // One read feeds the two disabled-button tooltips: a plugin-owned row's grey
  // Edit / Delete answers itself on hover (the #1015 hoverable-inert posture),
  // replacing the explanation the row face used to carry permanently.
  const managedHint = intl.formatMessage({
    id: "settings.mcp.pluginManagedHint",
    defaultMessage: "Installed by a plugin; manage it from the Plugins page.",
  });
  // The row's second line: transport kind + endpoint. A stdio command carries
  // its args (the bare `npx` alone doesn't identify the server), and the whole
  // line rides the native title so a truncation still recovers on hover.
  const transportLine =
    "url" in server.transport
      ? server.transport.url
      : [server.transport.command, ...server.transport.args].join(" ");
  const subline = `${server.transport.type} · ${transportLine}`;
  return (
    <div
      data-testid={`mcp-server-row-${server.id}`}
      className="hover:bg-transit px-4 py-3"
    >
      <div className="flex items-center gap-3">
        <RowFoldChevron
          label={server.display_name}
          expanded={expanded}
          onToggle={onToggleRow}
        />

        <StatusDot probeState={probeState} />

        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <span
              className={cn(
                "text-sm font-medium truncate",
                // A disabled server is dormant (ADR-0106): the quieted name
                // keeps the row's state legible at a glance. A plugin-disabled
                // server is dormant even when its own flag is on.
                !effectiveEnabled && "text-muted-foreground",
              )}
            >
              {server.display_name}
            </span>
            {owner !== undefined && (
              <NameBadge>
                <FormattedMessage
                  id="common.plugin"
                  defaultMessage="Plugin"
                />
              </NameBadge>
            )}
            {!effectiveEnabled && (
              <NameBadge>
                <FormattedMessage id="common.disabled" defaultMessage="Disabled" />
              </NameBadge>
            )}
            {probeState.kind === "done" &&
              probeState.result.connected &&
              probeState.result.tools.length > 0 && (
              <NameBadge>
                <FormattedMessage
                  id="settings.mcp.toolCount"
                  defaultMessage="{count} tools"
                  values={{ count: probeState.result.tools.length }}
                />
              </NameBadge>
            )}
          </div>
          <div
            className="text-muted-foreground mt-1 truncate text-xs"
            title={subline}
          >
            {subline}
          </div>
          <McpAuthLine
            serverId={server.id}
            status={authStatus}
            busy={authBusy}
            onSignIn={onSignIn}
            onSignOut={onSignOut}
            onCancelSignIn={onCancelSignIn}
          />
        </div>

        <div className="flex shrink-0 items-center gap-0.5">
          {/* The enable toggle (ADR-0106): the row's machine-level state.
           * Sits BEFORE the action buttons so it reads as the row's primary
           * control, not an action (the agent row's bare Switch -- the
           * native switch semantics carry the state, no tooltip wrapper). */}
          <Switch
            className="mr-1.5"
            checked={effectiveEnabled}
            disabled={toggling || ownerDisabled}
            onCheckedChange={onToggleEnabled}
            aria-label={intl.formatMessage(
              {
                id: "settings.mcp.enableToggleLabel",
                defaultMessage: "Toggle server {name}",
              },
              { name: server.display_name },
            )}
          />

          <RowActionButton
            disabled={
              toggling || ownerDisabled || probeState.kind === "testing"
            }
            spinning={probeState.kind === "testing"}
            label={intl.formatMessage(
              {
                id: "settings.mcp.testLabel",
                defaultMessage: "Test server {name}",
              },
              { name: server.display_name },
            )}
            icon={Zap}
            onClick={onProbe}
          />

          <RowActionButton
            disabled={toggling || !canEdit}
            tooltip={!canEdit ? managedHint : undefined}
            label={intl.formatMessage(
              {
                id: "settings.mcp.editLabel",
                defaultMessage: "Edit server {name}",
              },
              { name: server.display_name },
            )}
            icon={Pencil}
            onClick={onEdit}
          />

          <RowActionButton
            destructive
            disabled={toggling || owner !== undefined}
            tooltip={owner !== undefined ? managedHint : undefined}
            label={intl.formatMessage(
              {
                id: "settings.mcp.deleteLabel",
                defaultMessage: "Delete server {name}",
              },
              { name: server.display_name },
            )}
            icon={Trash2}
            onClick={onDelete}
          />
        </div>
      </div>

      {expanded && <ToolList probeState={probeState} />}
    </div>
  );
}

/** The row's OAuth status line (issue #1868): shows the typed reason when the
 *  server needs authorization + the Sign in action, or Signed in + Sign out
 *  when a stored grant exists. Renders nothing for servers outside OAuth. */
function McpAuthLine({
  serverId,
  status,
  busy,
  onSignIn,
  onSignOut,
  onCancelSignIn,
}: {
  serverId: string;
  status?: McpAuthStatus;
  busy?: AuthBusy;
  onSignIn: () => void;
  onSignOut: () => void;
  onCancelSignIn: () => void;
}) {
  if (!status || status.kind === "not_required") return null;
  const needsAuth = status.kind !== "authorized";
  return (
    <div
      data-testid={`mcp-auth-status-${serverId}`}
      className="mt-1 flex items-center gap-2 text-xs"
    >
      {needsAuth ? (
        <>
          <AlertCircle
            className="size-3.5 shrink-0 text-destructive"
            aria-hidden
          />
          <span className="text-destructive">
            <AuthReasonText status={status} />
          </span>
          {busy === "signing_in" || busy === "cancelling" ? (
            <>
              {busy === "signing_in" && (
                <span className="text-muted-foreground">
                  <FormattedMessage
                    id="settings.mcp.auth.waitingForBrowser"
                    defaultMessage="Waiting for browser…"
                  />
                </span>
              )}
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-6 px-2 text-xs"
                disabled={busy === "cancelling"}
                onClick={onCancelSignIn}
              >
                {busy === "cancelling" ? (
                  <FormattedMessage
                    id="settings.mcp.auth.cancelling"
                    defaultMessage="Cancelling…"
                  />
                ) : (
                  <FormattedMessage id="common.cancel" defaultMessage="Cancel" />
                )}
              </Button>
            </>
          ) : (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="h-6 px-2 text-xs"
              disabled={busy === "signing_out"}
              onClick={onSignIn}
            >
              <FormattedMessage
                id="settings.mcp.auth.signIn"
                defaultMessage="Sign in"
              />
            </Button>
          )}
        </>
      ) : (
        <>
          <CheckCircle2
            className="size-3.5 shrink-0 text-green-500"
            aria-hidden
          />
          <span className="text-muted-foreground">
            <FormattedMessage
              id="settings.mcp.auth.authorized"
              defaultMessage="Signed in"
            />
          </span>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-6 px-2 text-xs"
            disabled={busy !== undefined}
            onClick={onSignOut}
          >
            {busy === "signing_out" ? (
              <FormattedMessage
                id="settings.mcp.auth.signingOut"
                defaultMessage="Signing out…"
              />
            ) : (
              <FormattedMessage
                id="settings.mcp.auth.signOut"
                defaultMessage="Sign out"
              />
            )}
          </Button>
        </>
      )}
    </div>
  );
}

/** Localized reason text for a needs-authorization status. */
function AuthReasonText({ status }: { status: McpAuthStatus }) {
  switch (status.kind) {
    case "unauthorized":
      return (
        <FormattedMessage
          id="settings.mcp.auth.reason.unauthorized"
          defaultMessage="Authorization required"
        />
      );
    case "expired":
      return (
        <FormattedMessage
          id="settings.mcp.auth.reason.expired"
          defaultMessage="Authorization expired"
        />
      );
    case "rejected":
      return (
        <FormattedMessage
          id="settings.mcp.auth.reason.rejected"
          defaultMessage="Authorization rejected"
        />
      );
    case "insufficient_scope": {
      const scope = status.data.required_scope;
      return scope ? (
        <FormattedMessage
          id="settings.mcp.auth.reason.insufficientScopeWith"
          defaultMessage="Additional permissions required ({scope})"
          values={{ scope }}
        />
      ) : (
        <FormattedMessage
          id="settings.mcp.auth.reason.insufficientScope"
          defaultMessage="Additional permissions required"
        />
      );
    }
    default:
      return null;
  }
}

/** The colored status dot reflecting the probe outcome. Uses `role="img"` +
 *  `aria-label` so screen readers announce the connection state (idle / testing
 *  / connected / failed); all four labels come from the locale catalog
 *  (issue #960). */
function StatusDot({ probeState }: { probeState: ProbeState }) {
  const intl = useIntl();
  const dotClass = "size-2.5 shrink-0 rounded-full";
  if (probeState.kind === "idle") {
    // One read feeds both slots: the aria label and the tooltip share the
    // catalog string instead of the same-id double-write.
    const notTested = intl.formatMessage({
      id: "settings.mcp.notTestedHint",
      defaultMessage: "Not tested",
    });
    return (
      <Tooltip>
        <TooltipTrigger asChild>
          <span
            role="img"
            aria-label={notTested}
            className={cn(dotClass, "bg-muted-foreground/40 cursor-help")}
          />
        </TooltipTrigger>
        <TooltipContent side="top">{notTested}</TooltipContent>
      </Tooltip>
    );
  }
  if (probeState.kind === "testing") {
    return (
      <span
        role="img"
        aria-label={intl.formatMessage({
          id: "settings.mcp.statusTesting",
          defaultMessage: "Testing",
        })}
        className={cn(dotClass, "bg-yellow-500 animate-pulse")}
      />
    );
  }
  if (probeState.result.connected) {
    return (
      <CheckCircle2
        role="img"
        aria-label={intl.formatMessage({
          id: "settings.mcp.statusConnected",
          defaultMessage: "Connected",
        })}
        className={cn("size-4 shrink-0 text-green-500")}
      />
    );
  }
  return (
    <AlertCircle
      role="img"
      aria-label={intl.formatMessage({
        id: "settings.mcp.statusConnectionFailed",
        defaultMessage: "Connection failed",
      })}
      className={cn("size-4 shrink-0 text-destructive")}
    />
  );
}

/** The expandable tool list section. */
function ToolList({ probeState }: { probeState: ProbeState }) {
  if (probeState.kind === "idle") {
    return (
      <div className="text-muted-foreground mt-3 pl-7 text-xs">
        <MinusCircle className="mr-1 inline size-3" aria-hidden />
        <FormattedMessage
          id="settings.mcp.notTested"
          defaultMessage="Not tested yet. Click Test to check connectivity."
        />
      </div>
    );
  }
  if (probeState.kind === "testing") {
    return (
      <div className="text-muted-foreground mt-3 pl-7 text-xs">
        <FormattedMessage id="common.testing" defaultMessage="Testing…" />
      </div>
    );
  }
  const { result } = probeState;
  if (!result.connected) {
    return (
      <div className="text-destructive mt-3 pl-7 text-xs">
        <FormattedMessage
          id="settings.mcp.probeFailed"
          defaultMessage="Connection failed: {error}"
          values={{ error: result.error ?? "unknown error" }}
        />
      </div>
    );
  }
  if (result.error) {
    // Connected, but a non-fatal post-save warning rode the probe result
    // (a keychain clear failure after a successful upsert, review I3): the
    // save itself committed; the row surfaces what did not land.
    return (
      <div className="text-destructive mt-3 pl-7 text-xs">
        <FormattedMessage
          id="settings.mcp.probeWarning"
          defaultMessage="Saved with a warning: {error}"
          values={{ error: result.error }}
        />
      </div>
    );
  }
  if (result.tools.length === 0) {
    return (
      <div className="text-muted-foreground mt-3 pl-7 text-xs">
        <FormattedMessage
          id="settings.mcp.noTools"
          defaultMessage="Connected, but the server reported no tools."
        />
      </div>
    );
  }
  return <ToolTable tools={result.tools} />;
}

function ToolTable({ tools }: { tools: McpToolInfo[] }) {
  return (
    <div className="border-border mt-3 ml-7 overflow-hidden rounded-md border">
      <table className="w-full table-fixed text-xs">
        <thead className="bg-muted/50">
          <tr>
            <th className="text-left font-medium px-2 py-1.5 w-2/5">
              <FormattedMessage
                id="settings.mcp.toolName"
                defaultMessage="Tool"
              />
            </th>
            <th className="text-left font-medium px-2 py-1.5">
              <FormattedMessage
                id="common.description"
                defaultMessage="Description"
              />
            </th>
          </tr>
        </thead>
        <tbody>
          {tools.map((tool) => (
            <tr key={tool.name} className="border-border border-t">
              <td className="font-mono px-2 py-1.5 truncate">{tool.name}</td>
              <td className="text-muted-foreground px-2 py-1.5">
                {tool.description ? (
                  // The one hoverable opt-out in the app: the scrollable
                  // body must stay open under the pointer (the shared
                  // Tooltip default is disableHoverableContent).
                  <Tooltip disableHoverableContent={false}>
                    <TooltipTrigger asChild>
                      <span className="block truncate">{tool.description}</span>
                    </TooltipTrigger>
                    <TooltipContent
                      side="top"
                      // pointer-events-auto overrides the display-only
                      // base: this body scrolls and stays open under
                      // the pointer.
                      className="max-w-sm max-h-40 overflow-y-auto pointer-events-auto"
                    >
                      {tool.description}
                    </TooltipContent>
                  </Tooltip>
                ) : (
                  "—"
                )}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
