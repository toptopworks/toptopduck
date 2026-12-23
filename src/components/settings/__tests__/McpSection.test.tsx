import { describe, expect, it, vi, beforeEach } from "vitest";
import { fireEvent, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render } from "@testing-library/react";
import { IntlProvider } from "react-intl";
import { TooltipProvider } from "../../ui/tooltip";

import { McpSection } from "../McpSection";
import { upsertMirror } from "../mcp-mirror";
import { chooseOption, openSelect } from "./helpers";
import {
  cancelMcpOAuth,
  clearMcpServerHeaderSecret,
  clearMcpServerSecret,
  deleteMcpServer,
  discoverMcpServers,
  listMcpOAuthStatuses,
  listMcpServers,
  listPlugins,
  probeMcpServer,
  resetMcpRegistry,
  setMcpServerHeaderSecret,
  setMcpServerSecret,
  signInMcpOAuth,
  signOutMcpOAuth,
  upsertMcpServer,
} from "../../../api";
import { MCP_SERVERS_QUERY_KEY } from "../../../lib/mcp-query";
import type { PluginListing } from "../../../types/plugins";
import type {
  DiscoveredServer,
  McpServerConfig,
  McpProbeResult,
} from "../../../types/mcp";

// The pane drives everything through IPC; mock the API so the test never
// touches Tauri.
vi.mock("../../../api", () => ({
  cancelMcpOAuth: vi.fn(async () => undefined),
  clearMcpServerSecret: vi.fn(),
  clearMcpServerHeaderSecret: vi.fn(),
  deleteMcpServer: vi.fn(),
  discoverMcpServers: vi.fn(),
  listMcpOAuthStatuses: vi.fn(async () => ({})),
  listMcpServers: vi.fn(),
  // The pane reads the plugin listing to annotate plugin-installed servers
  // (#1757); an empty listing leaves every row unannotated.
  listPlugins: vi.fn(async () => ({ plugins: [], error: null })),
  probeMcpServer: vi.fn(),
  resetMcpRegistry: vi.fn(),
  signInMcpOAuth: vi.fn(),
  signOutMcpOAuth: vi.fn(),
  upsertMcpServer: vi.fn(),
  setMcpServerSecret: vi.fn(),
  setMcpServerHeaderSecret: vi.fn(),
}));

function makeServer(overrides: Partial<McpServerConfig> = {}): McpServerConfig {
  return {
    id: "srv-1",
    display_name: "My Server",
    transport: { type: "stdio", command: "/bin/mcp-server", args: [] },
    env: {},
    keychain_env_keys: [],
    keychain_header_keys: [],
    timeout_ms: null,
    enabled: true,
    ...overrides,
  };
}

function makeProbeResult(overrides: Partial<McpProbeResult> = {}): McpProbeResult {
  return { connected: true, tools: [], error: null, ...overrides };
}

/** A listing whose one plugin owns `srv-1` under the display name "Data
 *  Tools": the #1757 ownership annotation the MCP rows read. */
function ownedListing(): PluginListing {
  return {
    plugins: [
      {
        plugin: {
          id: "p",
          slug: "data-tools",
          display_name: "Data Tools",
          source: { kind: "local", data: "/tmp/x" },
          version: "0.1.0",
          active_version: "0.1.0",
          components: {
            skills: [],
            mcp_servers: [
              {
                declared_name: "github",
                server_id: "srv-1",
                declaration: null,
                resolved: null,
              },
            ],
          },
          enabled: true,
          content_digest: "",
          previous: null,
        },
        anomaly: null,
      },
    ],
    error: null,
  };
}

// The lock reason the greyed Edit / Delete carry on hover (#1785).
const MANAGED_HINT =
  "Installed by a plugin; manage it from the Plugins page.";

// Empty-catalog English IntlProvider + QueryClient (retry: false) +
// TooltipProvider (mirrors App ancestor — McpServerRow now uses Tooltip).
// `renderSection` seeds the shared MCP server-list cache with the test's
// servers so the pane renders synchronously; `staleTime: Infinity` mirrors
// the production client (explicit invalidation/refetch only). `retry:
// false` is test-only -- production retries once (queryClient.ts).
function renderSection(servers: McpServerConfig[] = []) {
  vi.mocked(listMcpServers).mockResolvedValue(servers);
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  });
  queryClient.setQueryData(MCP_SERVERS_QUERY_KEY, servers);
  const result = render(
    <QueryClientProvider client={queryClient}>
      <TooltipProvider>
        <IntlProvider locale="en" messages={{}} onError={() => {}}>
          <McpSection />
        </IntlProvider>
      </TooltipProvider>
    </QueryClientProvider>,
  );
  return { ...result, queryClient };
}

describe("upsertMirror (#659)", () => {
  it("replaces an existing id in place", () => {
    const a = makeServer({ id: "srv-a" });
    const b = makeServer({ id: "srv-b" });
    const c = makeServer({ id: "srv-c" });
    const edited = makeServer({ id: "srv-b", display_name: "B edited" });

    expect(upsertMirror([a, b, c], edited).map((s) => s.id)).toEqual([
      "srv-a",
      "srv-b",
      "srv-c",
    ]);
    expect(upsertMirror([a, b, c], edited)[1].display_name).toBe("B edited");
  });

  it("appends a new id at the end", () => {
    const a = makeServer({ id: "srv-a" });
    const fresh = makeServer({ id: "srv-new" });

    expect(upsertMirror([a], fresh).map((s) => s.id)).toEqual([
      "srv-a",
      "srv-new",
    ]);
  });

  it("batch upsert keeps existing ids in place and appends new ids", () => {
    // The import path folds a batch through upsertMirror: an imported id
    // matching a configured row replaces it in place, unseen ids append —
    // mirroring the backend registry's per-entry upsert semantics.
    const a = makeServer({ id: "srv-a" });
    const b = makeServer({ id: "srv-b" });
    const c = makeServer({ id: "srv-c" });
    const bEdited = makeServer({ id: "srv-b", display_name: "B imported" });
    const fresh = makeServer({ id: "srv-new" });

    const batch = [bEdited, fresh].reduce(
      (acc, next) => upsertMirror(acc, next),
      [a, b, c],
    );
    expect(batch.map((s) => s.id)).toEqual(["srv-a", "srv-b", "srv-c", "srv-new"]);
    expect(batch[1].display_name).toBe("B imported");
  });
});

describe("McpSection (issue #387)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(listPlugins).mockResolvedValue({ plugins: [], error: null });
  });

  it("badges a plugin-installed server with the shared plugin chip (#1757)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          plugin: {
            id: "p",
            slug: "data-tools",
            display_name: "Data Tools",
            source: { kind: "local", data: "/tmp/x" },
            version: "0.1.0",
            active_version: "0.1.0",
            components: {
              skills: [],
              mcp_servers: [
                {
                  declared_name: "github",
                  server_id: "srv-1",
                  declaration: null,
                  resolved: null,
                },
              ],
            },
            enabled: true,
            content_digest: "",
            previous: null,
          },
          anomaly: null,
        },
      ],
      error: null,
    });
    renderSection([makeServer({ id: "srv-1" })]);
    expect(await screen.findByText("Plugin")).toBeInTheDocument();
  });

  it("locks edit and delete for a plugin-owned server (#1761)", async () => {
    // Ownership consistency (ADR-0161 Decision 6): the plugin page is the only
    // place that may replace an owned server; the MCP pane keeps the enable
    // switch but not the edit / delete paths.
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          plugin: {
            id: "p",
            slug: "data-tools",
            display_name: "Data Tools",
            source: { kind: "local", data: "/tmp/x" },
            version: "0.1.0",
            active_version: "0.1.0",
            components: {
              skills: [],
              mcp_servers: [
                {
                  declared_name: "github",
                  server_id: "srv-1",
                  declaration: null,
                  resolved: null,
                },
              ],
            },
            enabled: true,
            content_digest: "",
            previous: null,
          },
          anomaly: null,
        },
      ],
      error: null,
    });
    renderSection([makeServer({ id: "srv-1" })]);
    expect(await screen.findByText("Plugin")).toBeInTheDocument();
    // The locked Edit / Delete ride the #1015 hoverable-inert posture: the
    // guidance tooltip keeps them hoverable, so the lock reads aria-disabled.
    expect(
      screen.getByRole("button", { name: "Edit server My Server" }),
    ).toHaveAttribute("aria-disabled", "true");
    expect(
      screen.getByRole("button", { name: "Delete server My Server" }),
    ).toHaveAttribute("aria-disabled", "true");
    expect(
      screen.getByRole("switch", { name: "Toggle server My Server" }),
    ).not.toBeDisabled();
    // The collapsed row face stays clean: name, ownership chip, transport.
    expect(screen.getByTestId("mcp-server-row-srv-1")).toHaveTextContent(
      /^My ServerPluginstdio · \/bin\/mcp-server$/,
    );
    // The lock reason rides the hoverable-inert tooltip (#1015 posture):
    // Radix opens on pointermove, delayDuration is 0 under the provider.
    fireEvent.pointerMove(
      screen.getByRole("button", { name: "Delete server My Server" }),
      { pointerType: "mouse" },
    );
    expect(await screen.findByText(MANAGED_HINT)).toBeInTheDocument();
  });

  it("edits a plugin-owned server's credentials without touching its config (#1781)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          plugin: {
            id: "p",
            slug: "data-tools",
            display_name: "Data Tools",
            source: { kind: "local", data: "/tmp/x" },
            version: "0.1.0",
            active_version: "0.1.0",
            components: {
              skills: [],
              mcp_servers: [
                {
                  declared_name: "github",
                  server_id: "srv-1",
                  declaration: null,
                  resolved: null,
                },
              ],
            },
            enabled: true,
            content_digest: "",
            previous: null,
          },
          anomaly: null,
        },
      ],
      error: null,
    });
    vi.mocked(probeMcpServer).mockResolvedValue(makeProbeResult());
    renderSection([
      makeServer({ id: "srv-1", keychain_env_keys: ["API_KEY"] }),
    ]);

    await screen.findByText("Plugin");
    // A stored credential slot re-enables the edit path, in credentials mode.
    fireEvent.click(
      screen.getByRole("button", { name: "Edit server My Server" }),
    );
    expect(await screen.findByText("Edit stored credentials")).toBeInTheDocument();

    fireEvent.change(screen.getByLabelText("Variable value (row 1)"), {
      target: { value: "sk-new" },
    });
    fireEvent.click(screen.getByText("Save"));

    await waitFor(() =>
      expect(setMcpServerSecret).toHaveBeenCalledWith(
        "srv-1",
        "API_KEY",
        "sk-new",
      ),
    );
    // The plugin record stays the config authority: no upsert.
    expect(upsertMcpServer).not.toHaveBeenCalled();
  });

  it("keeps a plugin-owned remote server locked while only its dormant env face holds credentials (#1781)", async () => {
    // The editable face follows the transport: a remote row's env face is
    // dormant (#901), so it alone must not open the credential editor.
    vi.mocked(listPlugins).mockResolvedValue(ownedListing());
    renderSection([
      makeServer({
        transport: { type: "http", url: "https://example.com/mcp", headers: {} },
        keychain_env_keys: ["LEGACY_TOKEN"],
      }),
    ]);
    expect(await screen.findByText("Plugin")).toBeInTheDocument();
    // Locked = the #1015 hoverable-inert posture (aria-disabled), since the
    // grey Edit explains itself on hover.
    const edit = screen.getByRole("button", { name: "Edit server My Server" });
    expect(edit).toHaveAttribute("aria-disabled", "true");
    fireEvent.pointerMove(edit, { pointerType: "mouse" });
    expect(await screen.findByText(MANAGED_HINT)).toBeInTheDocument();
  });

  it("edits a plugin-owned remote server's header credentials without touching its config (#1781)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(ownedListing());
    vi.mocked(probeMcpServer).mockResolvedValue(makeProbeResult());
    renderSection([
      makeServer({
        transport: { type: "http", url: "https://example.com/mcp", headers: {} },
        keychain_env_keys: ["LEGACY_TOKEN"],
        keychain_header_keys: ["Authorization"],
      }),
    ]);
    await screen.findByText("Plugin");
    fireEvent.click(
      screen.getByRole("button", { name: "Edit server My Server" }),
    );
    expect(await screen.findByText("Edit stored credentials")).toBeInTheDocument();
    // Only the header face is on screen; the dormant env face never shows.
    expect(screen.getByText("Stored request-header credentials")).toBeInTheDocument();
    expect(
      screen.queryByText("Stored environment credentials"),
    ).not.toBeInTheDocument();
    expect(screen.getByLabelText("URL")).toBeDisabled();

    fireEvent.change(screen.getByLabelText("Header value (row 1)"), {
      target: { value: "Bearer new" },
    });
    fireEvent.click(screen.getByText("Save"));

    await waitFor(() =>
      expect(setMcpServerHeaderSecret).toHaveBeenCalledWith(
        "srv-1",
        "Authorization",
        "Bearer new",
      ),
    );
    // The dormant env credential never writes; the config never upserts.
    expect(setMcpServerSecret).not.toHaveBeenCalled();
    expect(upsertMcpServer).not.toHaveBeenCalled();
  });

  it("shows a plugin-owned server as dormant while the owning plugin is off (#1758)", async () => {
    // ADR-0161 Decision 13: the plugin master switch is absolute -- the row
    // shows the effective state and the component switch is locked, while the
    // component's own config flag stays untouched underneath.
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          plugin: {
            id: "p",
            slug: "data-tools",
            display_name: "Data Tools",
            source: { kind: "local", data: "/tmp/x" },
            version: "0.1.0",
            active_version: "0.1.0",
            components: {
              skills: [],
              mcp_servers: [
                {
                  declared_name: "github",
                  server_id: "srv-1",
                  declaration: null,
                  resolved: null,
                },
              ],
            },
            enabled: false,
            content_digest: "",
            previous: null,
          },
          anomaly: null,
        },
      ],
      error: null,
    });
    renderSection([makeServer({ id: "srv-1" })]);
    // Plugin ownership reads first, then the dormant state it implies.
    const pluginChip = await screen.findByText("Plugin");
    const disabledChip = screen.getByText("Disabled");
    const order = pluginChip.compareDocumentPosition(disabledChip);
    expect(order & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(
      screen.getByRole("switch", { name: "Toggle server My Server" }),
    ).toBeDisabled();
    // A dormant server has nothing to probe: Test gates with the switch.
    expect(
      screen.getByRole("button", { name: "Test server My Server" }),
    ).toBeDisabled();
  });

  it("renders the empty state when no servers are configured", () => {
    renderSection([]);

    expect(
      screen.getByText("No MCP servers configured yet. Click Add to set one up."),
    ).toBeInTheDocument();
  });

  it("lists configured servers with display name", () => {
    const server = makeServer({ id: "srv-1", display_name: "GitHub MCP" });
    renderSection([server]);

    expect(screen.getByText("GitHub MCP")).toBeInTheDocument();
    // Transport type + command on the second line, separated by "·".
    expect(screen.getByText(/stdio.*\/bin\/mcp-server/)).toBeInTheDocument();
  });

  it("shows the stdio command's args on the row face", () => {
    const server = makeServer({
      id: "srv-1",
      transport: {
        type: "stdio",
        command: "npx",
        args: ["-y", "firebase-tools", "mcp"],
      },
    });
    renderSection([server]);

    // The bare command alone ("npx") doesn't identify the server.
    const subline = screen.getByText("stdio · npx -y firebase-tools mcp");
    // The native title recovers the full line once truncation clips it.
    expect(subline).toHaveAttribute(
      "title",
      "stdio · npx -y firebase-tools mcp",
    );
  });

  it("keeps the url row's joined subline with its truncation title (#1797)", () => {
    const server = makeServer({
      id: "srv-1",
      transport: {
        type: "http",
        url: "https://example.com/mcp",
        headers: {},
      },
    });
    renderSection([server]);

    const subline = screen.getByText("http · https://example.com/mcp");
    expect(subline).toHaveAttribute(
      "title",
      "http · https://example.com/mcp",
    );
  });

  it("filters servers through the status select", () => {
    renderSection([
      makeServer({ id: "srv-1", display_name: "On Server", enabled: true }),
      makeServer({ id: "srv-2", display_name: "Off Server", enabled: false }),
    ]);
    expect(screen.getByText("On Server")).toBeInTheDocument();
    expect(screen.getByText("Off Server")).toBeInTheDocument();
    // Radix Select opens on a pointer sequence and commits on an option
    // click (the skills / agents filter posture).
    openSelect(screen.getByLabelText("Filter by status"));
    chooseOption("Enabled");
    expect(screen.getByText("On Server")).toBeInTheDocument();
    expect(screen.queryByText("Off Server")).toBeNull();
  });

  it("shows the cause-neutral no-results copy on a filter-only miss", () => {
    renderSection([
      makeServer({ id: "srv-1", display_name: "On Server", enabled: true }),
    ]);
    openSelect(screen.getByLabelText("Filter by status"));
    chooseOption("Disabled");
    // Cause-neutral: an empty search must not take the blame for a
    // filter-only miss (no empty-query interpolation).
    expect(
      screen.getByText("No servers match the current search and filter."),
    ).toBeInTheDocument();
  });

  it("composes the search with the status filter", () => {
    renderSection([
      makeServer({ id: "srv-1", display_name: "On Server", enabled: true }),
      makeServer({ id: "srv-2", display_name: "Off Server", enabled: false }),
    ]);
    fireEvent.change(screen.getByPlaceholderText("Search servers…"), {
      target: { value: "server" },
    });
    openSelect(screen.getByLabelText("Filter by status"));
    chooseOption("Enabled");
    // The predicates compose: both rows match the search, only the
    // enabled one survives the filter.
    expect(screen.getByText("On Server")).toBeInTheDocument();
    expect(screen.queryByText("Off Server")).toBeNull();
    expect(
      screen.queryByText("No servers match the current search and filter."),
    ).toBeNull();
  });

  it("shows the untested hint in expanded row before testing", () => {
    const server = makeServer({ id: "srv-1", display_name: "My Server" });
    renderSection([server]);

    // Click the expand chevron.
    fireEvent.click(screen.getByRole("button", { name: "My Server" }));

    expect(
      screen.getByText("Not tested yet. Click Test to check connectivity."),
    ).toBeInTheDocument();
    // The idle dot announces its state from the locale catalog.
    expect(
      screen.getByRole("img", { name: "Not tested" }),
    ).toBeInTheDocument();
  });

  it("shows tool list after a successful probe", async () => {
    const server = makeServer({ id: "srv-1", display_name: "My Server" });
    const probeResult: McpProbeResult = {
      connected: true,
      tools: [
        { name: "search", description: "Search the web" },
        { name: "fetch", description: "Fetch a URL" },
      ],
      error: null,
    };
    vi.mocked(probeMcpServer).mockResolvedValue(probeResult);

    renderSection([server]);

    // Click the Test button.
    fireEvent.click(screen.getByRole("button", { name: /Test/ }));

    await waitFor(() => {
      expect(screen.getByText("search")).toBeInTheDocument();
      expect(screen.getByText("Search the web")).toBeInTheDocument();
      expect(screen.getByText("fetch")).toBeInTheDocument();
    });
    // The connected dot announces its state from the locale catalog.
    expect(
      screen.getByRole("img", { name: "Connected" }),
    ).toBeInTheDocument();
  });

  it("shows error message after a failed probe", async () => {
    const server = makeServer({ id: "srv-1", display_name: "My Server" });
    const probeResult: McpProbeResult = {
      connected: false,
      tools: [],
      error: "spawn failed: ENOENT",
    };
    vi.mocked(probeMcpServer).mockResolvedValue(probeResult);

    renderSection([server]);

    // Click the expand chevron first to see the expanded content.
    fireEvent.click(screen.getByRole("button", { name: "My Server" }));
    // Click the Test button.
    fireEvent.click(screen.getByRole("button", { name: /Test/ }));

    await waitFor(() => {
      expect(
        screen.getByText("Connection failed: spawn failed: ENOENT"),
      ).toBeInTheDocument();
    });
    // The failed dot announces its state from the locale catalog.
    expect(
      screen.getByRole("img", { name: "Connection failed" }),
    ).toBeInTheDocument();
  });

  it("announces the testing state on the status dot while a probe runs", () => {
    const server = makeServer({ id: "srv-1", display_name: "My Server" });
    // A never-resolving probe keeps the row in the testing state.
    vi.mocked(probeMcpServer).mockImplementation(() => new Promise(() => {}));

    renderSection([server]);

    fireEvent.click(screen.getByRole("button", { name: /Test/ }));

    expect(
      screen.getByRole("img", { name: "Testing" }),
    ).toBeInTheDocument();
  });

  it("opens delete confirmation dialog on delete button click", () => {
    const server = makeServer({ id: "srv-1", display_name: "My Server" });
    renderSection([server]);

    // The delete button has aria-label "Delete server My Server".
    fireEvent.click(screen.getByRole("button", { name: "Delete server My Server" }));

    expect(
      screen.getByText("Delete MCP server My Server?"),
    ).toBeInTheDocument();
  });

  it("removes server config then clears keychain secrets on delete confirm", async () => {
    const server = makeServer({
      id: "srv-1",
      display_name: "My Server",
      transport: { type: "http", url: "https://example.com/mcp", headers: {} },
      keychain_env_keys: ["API_KEY", "WEBHOOK_SECRET"],
      keychain_header_keys: ["X-Test-Token"],
    });
    vi.mocked(clearMcpServerSecret).mockResolvedValue(undefined);
    vi.mocked(clearMcpServerHeaderSecret).mockResolvedValue(undefined);
    vi.mocked(deleteMcpServer).mockResolvedValue([]);

    const { queryClient } = renderSection([server]);

    // Open the delete dialog.
    fireEvent.click(screen.getByRole("button", { name: "Delete server My Server" }));

    // Confirm deletion.
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));

    // The delete IPC removes the registry entry and returns the updated list.
    await waitFor(() => {
      expect(deleteMcpServer).toHaveBeenCalledWith("srv-1");
      expect(
        queryClient.getQueryData<McpServerConfig[]>(MCP_SERVERS_QUERY_KEY),
      ).toEqual([]);
    });

    // Keychain secrets are cleared after the config removal succeeds --
    // both account families (env and header, issue #901).
    await waitFor(() => {
      expect(clearMcpServerSecret).toHaveBeenCalledWith("srv-1", "API_KEY");
      expect(clearMcpServerSecret).toHaveBeenCalledWith("srv-1", "WEBHOOK_SECRET");
      expect(clearMcpServerHeaderSecret).toHaveBeenCalledWith("srv-1", "X-Test-Token");
    });
  });

  it("keeps dialog open and shows error when the delete IPC fails", async () => {
    const server = makeServer({
      id: "srv-1",
      display_name: "My Server",
      keychain_env_keys: ["API_KEY"],
    });
    vi.mocked(deleteMcpServer).mockRejectedValue(new Error("disk write failed"));

    renderSection([server]);

    // Open + confirm delete.
    fireEvent.click(screen.getByRole("button", { name: "Delete server My Server" }));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));

    await waitFor(() => {
      expect(screen.getByText("disk write failed")).toBeInTheDocument();
    });

    // Dialog should still be visible (deleteTarget not cleared).
    expect(screen.getByText("Delete MCP server My Server?")).toBeInTheDocument();
    // Keychain secret should NOT have been cleared (config removal failed) --
    // either family (env or header, issue #901).
    expect(clearMcpServerSecret).not.toHaveBeenCalled();
    expect(clearMcpServerHeaderSecret).not.toHaveBeenCalled();
  });

  it("proceeds with config removal and surfaces a keychain clear failure (issue #1115)", async () => {
    const server = makeServer({
      id: "srv-1",
      display_name: "My Server",
      keychain_env_keys: ["API_KEY"],
    });
    vi.mocked(clearMcpServerSecret).mockRejectedValue(new Error("keychain locked"));
    vi.mocked(deleteMcpServer).mockResolvedValue([]);

    renderSection([server]);

    // Open + confirm delete.
    fireEvent.click(screen.getByRole("button", { name: "Delete server My Server" }));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));

    // Config removal should succeed and clear should have been attempted.
    await waitFor(() => {
      expect(deleteMcpServer).toHaveBeenCalledWith("srv-1");
      expect(clearMcpServerSecret).toHaveBeenCalledWith("srv-1", "API_KEY");
    });

    // The cleanup failure is surfaced on the pane's error banner, named by
    // its key — the same user-visible posture the save path has (#1115),
    // never swallowed.
    expect(
      await screen.findByText("API_KEY: keychain locked"),
    ).toBeInTheDocument();
  });

  it("clicking Add switches to the form view (issue #388)", () => {
    renderSection([]);

    fireEvent.click(screen.getByRole("button", { name: /New/ }));

    expect(screen.getByTestId("mcp-server-form")).toBeInTheDocument();
    expect(screen.getByText("New MCP server")).toBeInTheDocument();
  });

  it("clicking Edit on a server row switches to a pre-filled form (issue #388)", () => {
    const server = makeServer({ id: "srv-1", display_name: "My Server" });
    renderSection([server]);

    fireEvent.click(screen.getByRole("button", { name: "Edit server My Server" }));

    expect(screen.getByTestId("mcp-server-form")).toBeInTheDocument();
    expect(screen.getByText("Edit MCP server")).toBeInTheDocument();
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe(
      "My Server",
    );
  });

  it("back link in the form returns to the list view (issue #388)", () => {
    renderSection([]);

    // Enter the form.
    fireEvent.click(screen.getByRole("button", { name: /New/ }));
    expect(screen.getByTestId("mcp-server-form")).toBeInTheDocument();
    // The list header's action buttons are list-only: neither the New nor
    // the Import button renders on the form page.
    expect(screen.queryByRole("button", { name: "New" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Import" })).toBeNull();

    // Go back.
    // The form page keeps the section's navigation name above it.
    expect(screen.getByText("MCP Servers")).toBeInTheDocument();
    fireEvent.click(screen.getByText("Back to MCP list"));

    expect(screen.queryByTestId("mcp-server-form")).not.toBeInTheDocument();
    expect(screen.getByTestId("mcp-server-list")).toBeInTheDocument();
  });

  it("Add button is now enabled (no longer a placeholder)", () => {
    renderSection([]);

    const addButton = screen.getByRole("button", { name: /New/ });
    expect(addButton).not.toBeDisabled();
  });

  // --- Review fix tests (PR #393 review) ------------------------------------

  it("syncs saved server into list and seeds probe state on save (H4)", async () => {
    const finalized = makeServer({ id: "srv-new", display_name: "Brand New" });
    const probeResult = makeProbeResult({
      connected: true,
      tools: [{ name: "search", description: "Search" }],
    });
    vi.mocked(upsertMcpServer).mockResolvedValue(finalized);
    vi.mocked(probeMcpServer).mockResolvedValue(probeResult);

    const { queryClient } = renderSection([]);

    // Enter the form.
    fireEvent.click(screen.getByRole("button", { name: /New/ }));

    // Fill required fields so the Add button is enabled.
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Brand New" } });
    fireEvent.change(screen.getByLabelText("Command"), { target: { value: "/bin/mcp" } });

    fireEvent.click(screen.getByText("Add"));

    await waitFor(() => {
      // Form closed — back to the list view.
      expect(screen.getByTestId("mcp-server-list")).toBeInTheDocument();
    });

    // The finalized server was folded into the shared list cache.
    const cached = queryClient.getQueryData<McpServerConfig[]>(
      MCP_SERVERS_QUERY_KEY,
    );
    expect(cached).toHaveLength(1);
    expect(cached?.[0].id).toBe("srv-new");
  });

  it("row enable switch writes via upsert and syncs the mirror (ADR-0106)", async () => {
    const server = makeServer();
    vi.mocked(upsertMcpServer).mockResolvedValue({ ...server, enabled: false });
    const { queryClient } = renderSection([server]);

    // The row renders an on switch; flipping it issues an upsert carrying the
    // flipped flag -- the toggle IS an upsert, no dedicated IPC exists.
    const toggle = screen.getByRole("switch", { name: "Toggle server My Server" });
    expect(toggle).toHaveAttribute("aria-checked", "true");
    fireEvent.click(toggle);

    await waitFor(() =>
      expect(upsertMcpServer).toHaveBeenCalledWith({ ...server, enabled: false }),
    );
    // The shared cache replaces the entry with the finalized (disabled) server.
    await waitFor(() => {
      const cached = queryClient.getQueryData<McpServerConfig[]>(
        MCP_SERVERS_QUERY_KEY,
      );
      expect(cached?.[0].enabled).toBe(false);
    });
  });

  it("row enable switch surfaces the error when the upsert rejects (ADR-0106)", async () => {
    const server = makeServer();
    vi.mocked(upsertMcpServer).mockRejectedValue(new Error("disk full"));
    renderSection([server]);

    fireEvent.click(screen.getByRole("switch", { name: "Toggle server My Server" }));
    expect(await screen.findByText("disk full")).toBeInTheDocument();
  });

  it("quiets the display name of a disabled row (ADR-0106)", () => {
    renderSection([
      makeServer({ id: "off-1", display_name: "Dormant", enabled: false }),
      makeServer({ id: "on-2", display_name: "Live", enabled: true }),
    ]);

    // A disabled server is dormant: the quieted name keeps the row's state
    // legible at a glance; an enabled row keeps the normal weight.
    expect(screen.getByText("Dormant").className).toContain(
      "text-muted-foreground",
    );
    expect(screen.getByText("Live").className).not.toContain(
      "text-muted-foreground",
    );
    // The Disabled badge rides the quieted row; the enabled row has none
    // (getByText's single match is that discrimination).
    expect(screen.getByText("Disabled")).toBeVisible();
  });

  it("gates the row's action buttons while the enable toggle is in flight (ADR-0106)", async () => {
    // The edit form bakes the mount-time `enabled` into every save, so an
    // Edit opening inside the toggle's in-flight window could write the
    // stale value back over it -- Test/Edit/Delete gate alongside the switch.
    const server = makeServer();
    let resolveUpsert: (value: McpServerConfig) => void = () => {};
    vi.mocked(upsertMcpServer).mockImplementation(
      () =>
        new Promise<McpServerConfig>((resolve) => {
          resolveUpsert = resolve;
        }),
    );
    renderSection([server]);

    fireEvent.click(
      screen.getByRole("switch", { name: "Toggle server My Server" }),
    );
    expect(
      screen.getByRole("button", { name: "Test server My Server" }),
    ).toBeDisabled();
    expect(
      screen.getByRole("button", { name: "Edit server My Server" }),
    ).toBeDisabled();
    expect(
      screen.getByRole("button", { name: "Delete server My Server" }),
    ).toBeDisabled();

    resolveUpsert({ ...server, enabled: false });
  });

  it("keeps row order when editing an existing server (#659)", async () => {
    // The registry's upsert replaces in place (order preserved on disk), so
    // the React mirror must not shuffle the edited row to the end -- a
    // restart would otherwise snap the row back to its disk position.
    const a = makeServer({ id: "srv-a", display_name: "A" });
    const b = makeServer({ id: "srv-b", display_name: "B" });
    const c = makeServer({ id: "srv-c", display_name: "C" });
    const finalized = makeServer({ id: "srv-b", display_name: "B edited" });
    vi.mocked(upsertMcpServer).mockResolvedValue(finalized);
    vi.mocked(probeMcpServer).mockResolvedValue(makeProbeResult());

    const { queryClient } = renderSection([a, b, c]);

    // Edit B, rename it, save.
    fireEvent.click(screen.getByRole("button", { name: "Edit server B" }));
    fireEvent.change(screen.getByLabelText("Name"), {
      target: { value: "B edited" },
    });
    fireEvent.click(screen.getByText("Save"));

    await waitFor(() => {
      const cached = queryClient.getQueryData<McpServerConfig[]>(
        MCP_SERVERS_QUERY_KEY,
      );
      expect(cached?.map((s) => s.id)).toEqual(["srv-a", "srv-b", "srv-c"]);
      expect(cached?.[1].display_name).toBe("B edited");
    });
  });

  // --- Import button (issue #390) -----------------------------------------

  it("shows an Import button in the header", () => {
    renderSection([]);

    expect(screen.getByRole("button", { name: /Import/ })).toBeInTheDocument();
  });

  it("opens the import dialog on Import button click", async () => {
    vi.mocked(discoverMcpServers).mockResolvedValue({ servers: [], config_path: null });

    renderSection([]);

    fireEvent.click(screen.getByRole("button", { name: /Import/ }));

    // The import dialog is open (title is always rendered).
    await waitFor(() => {
      expect(screen.getByText("Import MCP servers")).toBeInTheDocument();
    });
  });

  it("keeps row order when importing — existing ids replace in place, new ids append (#659)", async () => {
    // The import path folds every finalized config through upsertMirror:
    // a finalized id matching a configured row replaces it in place
    // (mirroring the backend registry), an unseen id appends — the old
    // filter+append would shuffle the replaced row to the end while disk
    // kept its position, snapping back on restart.
    const a = makeServer({ id: "srv-a", display_name: "A" });
    const b = makeServer({ id: "srv-b", display_name: "B" });
    const c = makeServer({ id: "srv-c", display_name: "C" });
    const discoveredB: DiscoveredServer = {
      display_name: "Imported B",
      transport: { type: "stdio", command: "/bin/imported-b", args: [] },
      env: {},
      keychain_env_keys: [],
      keychain_header_keys: [],
    };
    const discoveredNew: DiscoveredServer = {
      display_name: "Brand New",
      transport: { type: "stdio", command: "/bin/imported-new", args: [] },
      env: {},
      keychain_env_keys: [],
      keychain_header_keys: [],
    };
    // Discovery only reports Claude Desktop (the dialog dedupes nothing
    // here — these display names are not yet configured).
    vi.mocked(discoverMcpServers).mockImplementation(async (src) =>
      src === "claude_desktop"
        ? { servers: [discoveredB, discoveredNew], config_path: "/home/u/.claude.json" }
        : { servers: [], config_path: null },
    );
    // The IPC boundary's finalized configs: the first lands on the EXISTING
    // srv-b id (replace in place), the second on a fresh id (append).
    vi.mocked(upsertMcpServer)
      .mockResolvedValueOnce(makeServer({ id: "srv-b", display_name: "Imported B" }))
      .mockResolvedValueOnce(makeServer({ id: "srv-new", display_name: "Brand New" }));
    vi.mocked(probeMcpServer).mockResolvedValue(makeProbeResult());

    const { queryClient } = renderSection([a, b, c]);

    // Open the dialog, wait for discovery, select the source's servers,
    // import.
    fireEvent.click(screen.getByRole("button", { name: /Import/ }));
    fireEvent.click(
      await screen.findByRole("checkbox", { name: "Claude Desktop" }),
    );
    fireEvent.click(screen.getByTestId("import-action"));

    await waitFor(() => {
      const cached = queryClient.getQueryData<McpServerConfig[]>(
        MCP_SERVERS_QUERY_KEY,
      );
      expect(cached?.map((s) => s.id)).toEqual([
        "srv-a",
        "srv-b",
        "srv-c",
        "srv-new",
      ]);
      expect(cached?.[1].display_name).toBe("Imported B");
    });
  });

  it("surfaces a corrupt MCP registry with a reset entry that recovers", async () => {
    // ADR-0166: a corrupt / unknown-version registry rejects listMcpServers
    // with the typed McpRegistryUnreadable; the pane shows the error + reset
    // entry, and reset overwrites the file + refetches the clean list.
    vi.mocked(listMcpServers)
      .mockRejectedValueOnce({
        kind: "McpRegistryUnreadable",
        data: "parse error: expected value",
      })
      .mockResolvedValueOnce([]);
    vi.mocked(resetMcpRegistry).mockResolvedValue([]);

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    render(
      <QueryClientProvider client={queryClient}>
        <TooltipProvider>
          <IntlProvider locale="en" messages={{}} onError={() => {}}>
            <McpSection />
          </IntlProvider>
        </TooltipProvider>
      </QueryClientProvider>,
    );

    expect(
      await screen.findByText("Couldn't read the MCP server configuration"),
    ).toBeInTheDocument();
    expect(screen.getByTestId("mcp-server-list-error")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Reset MCP servers" }));

    // The destructive overwrite confirms first -- the card button alone
    // must not reset the registry.
    fireEvent.click(await screen.findByRole("button", { name: "Reset" }));

    await waitFor(() => expect(resetMcpRegistry).toHaveBeenCalledTimes(1));
    expect(
      await screen.findByText(
        "No MCP servers configured yet. Click Add to set one up.",
      ),
    ).toBeInTheDocument();
    expect(listMcpServers).toHaveBeenCalledTimes(2);
  });
});

describe("McpSection OAuth authorization (issue #1868)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(listPlugins).mockResolvedValue({ plugins: [], error: null });
    vi.mocked(listMcpOAuthStatuses).mockResolvedValue({});
  });

  const httpServer = (overrides: Partial<McpServerConfig> = {}) =>
    makeServer({
      id: "srv-1",
      transport: {
        type: "http",
        url: "https://mcp.example.test/mcp",
        headers: {},
      },
      ...overrides,
    });

  it("renders the stored auth reason and drives sign-in then sign-out", async () => {
    vi.mocked(listMcpOAuthStatuses).mockResolvedValue({
      "srv-1": { kind: "expired" },
    });
    vi.mocked(signInMcpOAuth).mockResolvedValue(
      makeProbeResult({
        connected: true,
        auth_status: { kind: "authorized" },
      }),
    );
    vi.mocked(signOutMcpOAuth).mockResolvedValue({ kind: "unauthorized" });

    renderSection([httpServer()]);
    expect(await screen.findByText("Authorization expired")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => expect(signInMcpOAuth).toHaveBeenCalledWith("srv-1"));
    expect(await screen.findByText("Signed in")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    await waitFor(() => expect(signOutMcpOAuth).toHaveBeenCalledWith("srv-1"));
    expect(await screen.findByText("Authorization required")).toBeInTheDocument();
  });

  it("renders the typed reason returned by a probe", async () => {
    vi.mocked(probeMcpServer).mockResolvedValue(
      makeProbeResult({
        connected: false,
        error: "MCP server authorization required",
        auth_status: {
          kind: "insufficient_scope",
          data: { required_scope: "admin:write" },
        },
      }),
    );
    renderSection([httpServer({ id: "srv-2" })]);

    fireEvent.click(
      screen.getByRole("button", { name: "Test server My Server" }),
    );
    expect(
      await screen.findByText("Additional permissions required (admin:write)"),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Sign in" })).toBeInTheDocument();
  });

  it("cancels an in-flight sign-in without surfacing a cancel error", async () => {
    vi.mocked(listMcpOAuthStatuses).mockResolvedValue({
      "srv-1": { kind: "unauthorized" },
    });
    let rejectFlow: ((error: unknown) => void) | undefined;
    vi.mocked(signInMcpOAuth).mockImplementation(
      () =>
        new Promise((_, reject) => {
          rejectFlow = reject;
        }),
    );

    renderSection([httpServer()]);
    expect(await screen.findByText("Authorization required")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    expect(await screen.findByText("Waiting for browser…")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(cancelMcpOAuth).toHaveBeenCalledWith("srv-1"));
    rejectFlow?.({ kind: "McpOAuthFailed", data: "OAuth sign-in was cancelled" });
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: "Sign in" }),
      ).toBeInTheDocument(),
    );
    expect(screen.queryByText(/MCP authorization failed/)).not.toBeInTheDocument();
  });
});
