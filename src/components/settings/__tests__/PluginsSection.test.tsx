import { describe, expect, it, vi, beforeEach } from "vitest";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { IntlProvider } from "react-intl";

import { PluginsSection } from "../PluginsSection";
import { PluginUninstallDialog } from "../PluginUninstallDialog";
import { TooltipProvider } from "../../ui/tooltip";
import * as dialogPlugin from "@tauri-apps/plugin-dialog";
import {
  checkPluginUpdate,
  installPluginGithub,
  installPluginLocalDir,
  listPlugins,
  previewPluginGithub,
  previewPluginLocalDir,
  repairPlugin,
  reinstallPluginGithub,
  reinstallPluginLocalDir,
  resetPluginRecord,
  rollbackPlugin,
  setPluginEnabled,
  uninstallPlugin,
  updatePlugin,
} from "../../../api";
import { invalidateSkills } from "../../../skills/registry";
import type {
  PluginAnomaly,
  PluginDiff,
  PluginListing,
  PluginPreview,
  PluginRecord,
  PluginUpdateCheck,
} from "../../../types/plugins";
import { renderSettings } from "./helpers";

// The pane drives everything through IPC + the directory picker; mock both so
// the test never touches Tauri.
vi.mock("../../../api", () => ({
  listPlugins: vi.fn(),
  previewPluginLocalDir: vi.fn(),
  installPluginLocalDir: vi.fn(),
  previewPluginGithub: vi.fn(),
  installPluginGithub: vi.fn(),
  setPluginEnabled: vi.fn(),
  checkPluginUpdate: vi.fn(),
  updatePlugin: vi.fn(),
  rollbackPlugin: vi.fn(),
  uninstallPlugin: vi.fn(),
  repairPlugin: vi.fn(),
  reinstallPluginGithub: vi.fn(),
  reinstallPluginLocalDir: vi.fn(),
  resetPluginRecord: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));
// The toggle's only coupling to the skills pane is the registry invalidation
// (#1758): spy it so a dropped call fails this suite instead of leaving the
// skills registry stale.
vi.mock("../../../skills/registry", async (importOriginal) => {
  const actual =
    await importOriginal<typeof import("../../../skills/registry")>();
  return { ...actual, invalidateSkills: vi.fn() };
});

function renderPane(props: { onAppConfigChanged?: () => void } = {}) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={client}>
      <IntlProvider locale="en">
        <TooltipProvider>
          <PluginsSection {...props} />
        </TooltipProvider>
      </IntlProvider>
    </QueryClientProvider>,
  );
}

const emptyListing: PluginListing = { plugins: [], error: null };

const installedListing: PluginListing = {
  plugins: [
    {
      plugin: {
        id: "opaque",
        slug: "data-tools",
        display_name: "Data Tools",
        source: { kind: "local", data: "/tmp/data-tools" },
        version: "0.1.0",
        active_version: "0.1.0",
        components: {
          skills: [
            { name: "sql-coach", description: "Coach SQL.", digest: "digest-a" },
          ],
          mcp_servers: [],
        },
        enabled: true,
        content_digest: "package-digest",
        previous: null,
      },
      anomaly: null,
    },
  ],
  error: null,
};

const preview: PluginPreview = {
  suggested_name: "plugin",
  slug: "plugin",
  slug_error: null,
  skills: [
    { dir: "sql", name: "sql-coach", description: "Coach SQL.", skip_reason: null },
    { dir: "bad", name: null, description: null, skip_reason: "invalid name" },
  ],
  mcp_servers: [],
  unsupported: [],
  conflicts: [],
};

describe("PluginsSection", () => {
  beforeEach(() => {
    vi.mocked(listPlugins).mockReset();
    vi.mocked(previewPluginLocalDir).mockReset();
    vi.mocked(installPluginLocalDir).mockReset();
    vi.mocked(previewPluginGithub).mockReset();
    vi.mocked(installPluginGithub).mockReset();
    vi.mocked(setPluginEnabled).mockReset();
    vi.mocked(checkPluginUpdate).mockReset();
    vi.mocked(updatePlugin).mockReset();
    vi.mocked(rollbackPlugin).mockReset();
    vi.mocked(uninstallPlugin).mockReset();
    vi.mocked(repairPlugin).mockReset();
    vi.mocked(reinstallPluginGithub).mockReset();
    vi.mocked(reinstallPluginLocalDir).mockReset();
    vi.mocked(resetPluginRecord).mockReset();
    vi.mocked(invalidateSkills).mockReset();
    vi.mocked(dialogPlugin.open).mockReset();
  });

  const emptyDiff: PluginDiff = {
    skills_added: [],
    skills_removed: [],
    skills_changed: [],
    mcp_added: [],
    mcp_removed: [],
    mcp_changed: [],
  };

  // getByText matches an element's direct text nodes only, so a grouped diff
  // line (label span + names) needs the full textContent of the row.
  function diffLine(dialog: HTMLElement, text: string) {
    return within(dialog).getByText(
      (_content, node) => node?.tagName === "LI" && node.textContent === text,
    );
  }

  function updateCheck(
    overrides: Partial<PluginUpdateCheck> = {},
  ): PluginUpdateCheck {
    return {
      plugin_id: "opaque",
      current_version: "0.1.0",
      new_version: "1.1.0",
      available: true,
      requires_consent: false,
      digest: "candidate-digest",
      diff: emptyDiff,
      consent_servers: [],
      ...overrides,
    };
  }

  // One installed row, for the multi-row concurrency cases (issue #1775).
  function pluginEntry(
    id: string,
    displayName: string,
    overrides: {
      plugin?: Partial<PluginRecord>;
      anomaly?: PluginAnomaly | null;
    } = {},
  ): PluginListing["plugins"][number] {
    return {
      plugin: {
        id,
        slug: id,
        display_name: displayName,
        source: { kind: "local", data: `/tmp/${id}` },
        version: "0.1.0",
        active_version: "0.1.0",
        components: {
          skills: [
            {
              name: `${id}-skill`,
              description: "Skill.",
              digest: `digest-${id}`,
            },
          ],
          mcp_servers: [],
        },
        enabled: true,
        content_digest: `package-${id}`,
        previous: null,
        ...overrides.plugin,
      },
      anomaly: overrides.anomaly ?? null,
    };
  }

  // The single installed row carrying a rollback target (#1759).
  function listingWithPrevious(): PluginListing {
    const listing: PluginListing = structuredClone(installedListing);
    listing.plugins[0].plugin.previous = {
      version: "0.0.9",
      dir: "0.0.9",
      content_digest: "old-digest",
      components: { skills: [], mcp_servers: [] },
    };
    return listing;
  }

  // Attach a rejection listener around an interaction so a silent `void
  // pickFolder(...)` regression fails here instead of escaping the suite.
  // `process` is untyped here (no @types/node), hence the structural cast.
  async function withoutUnhandledRejections(run: () => Promise<void>) {
    const nodeProcess = (
      globalThis as unknown as {
        process: {
          on(event: "unhandledRejection", fn: (reason: unknown) => void): void;
          off(event: "unhandledRejection", fn: (reason: unknown) => void): void;
        };
      }
    ).process;
    const seen: unknown[] = [];
    const onRejection = (reason: unknown) => seen.push(reason);
    nodeProcess.on("unhandledRejection", onRejection);
    try {
      await run();
      await new Promise((resolve) => setTimeout(resolve, 0));
    } finally {
      nodeProcess.off("unhandledRejection", onRejection);
    }
    expect(seen).toEqual([]);
  }

  it("renders the empty state when no plugin is installed", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    renderPane();
    expect(await screen.findByText("No plugins installed yet.")).toBeTruthy();
    // The description names both install sources (#1787).
    expect(
      screen.getByText(
        "Install plugins from a local folder or a public GitHub repository." +
        " Installed skills appear in the skill list as plugin:skill.",
      ),
    ).toBeTruthy();
  });

  it("lists an installed plugin with its slug, version, and skill count", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    renderPane();
    expect(await screen.findByText("Data Tools")).toBeTruthy();
    expect(screen.getByText("data-tools")).toBeTruthy();
    expect(screen.getByText("v0.1.0")).toBeTruthy();
    expect(screen.getByText("1 skill")).toBeTruthy();
    expect(screen.getByText("sql-coach")).toBeTruthy();
  });

  it("hides the slug chip when it repeats the display name (#1785)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [pluginEntry("github", "github")],
      error: null,
    });
    renderPane();
    expect(await screen.findByText("github")).toBeTruthy();
    // A chip would duplicate the name verbatim; only the title span
    // carries it.
    expect(screen.getAllByText("github")).toHaveLength(1);
  });

  it("shows skills and MCP servers on separate lines (#1779, #1781)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("multi", "Multi", {
          plugin: {
            components: {
              skills: [
                { name: "alpha-skill", description: "A.", digest: "digest-a" },
                { name: "beta-skill", description: "B.", digest: "digest-b" },
              ],
              mcp_servers: [
                {
                  declared_name: "web-search",
                  server_id: "server-a",
                  declaration: null,
                  resolved: null,
                },
              ],
            },
          },
        }),
      ],
      error: null,
    });
    renderPane();

    const summary = await screen.findByTestId("plugin-summary");
    expect(summary).toHaveTextContent("2 skills");
    expect(screen.getByText("alpha-skill, beta-skill")).toBeTruthy();
    // Both component kinds get their own line (#1781).
    expect(summary).toHaveTextContent("1 MCP server");
    expect(screen.getByText("web-search")).toBeTruthy();
  });

  it("sums the declared credential slots and names them in the tooltip (#1781)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("creds", "Creds", {
          plugin: {
            components: {
              skills: [],
              mcp_servers: [
                {
                  declared_name: "web-search",
                  server_id: "server-a",
                  declaration: null,
                  resolved: {
                    id: "server-a",
                    display_name: "Creds / web-search",
                    transport: { type: "stdio", command: "npx", args: [] },
                    env: {},
                    keychain_env_keys: ["API_KEY"],
                    keychain_header_keys: ["X-TOKEN"],
                    timeout_ms: null,
                    enabled: true,
                  },
                },
                {
                  // No retained config: counts as zero slots.
                  declared_name: "fetch",
                  server_id: "server-b",
                  declaration: null,
                  resolved: null,
                },
              ],
            },
          },
        }),
      ],
      error: null,
    });
    renderPane();

    const badge = await screen.findByText("2 credentials");
    expect(
      badge.closest("[data-testid='plugin-credentials']"),
    ).toHaveAttribute(
      "title",
      "web-search: API_KEY\nweb-search: X-TOKEN",
    );
  });

  it("summarizes a pure MCP plugin by server count (#1779)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("mcp-only", "MCP Only", {
          plugin: {
            components: {
              skills: [],
              mcp_servers: [
                {
                  declared_name: "web-search",
                  server_id: "server-a",
                  declaration: null,
                  resolved: null,
                },
                {
                  declared_name: "fetch",
                  server_id: "server-b",
                  declaration: null,
                  resolved: null,
                },
              ],
            },
          },
        }),
      ],
      error: null,
    });
    renderPane();

    const summary = await screen.findByTestId("plugin-summary");
    expect(summary).toHaveTextContent("2 MCP servers");
    // No credential slots (resolved = null) -> no credential badge.
    expect(
      summary.querySelector("[data-testid='plugin-credentials']"),
    ).toBeNull();
    expect(screen.queryByText(/credential/)).toBeNull();
  });

  it("renders the singular MCP server count (#1779)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("mcp-solo", "MCP Solo", {
          plugin: {
            components: {
              skills: [],
              mcp_servers: [
                {
                  declared_name: "web-search",
                  server_id: "server-a",
                  declaration: null,
                  resolved: null,
                },
              ],
            },
          },
        }),
      ],
      error: null,
    });
    renderPane();

    const summary = await screen.findByTestId("plugin-summary");
    expect(summary).toHaveTextContent("1 MCP server");
  });

  it("renders no component summary when the plugin is empty (#1779)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("bare", "Bare Plugin", {
          plugin: { components: { skills: [], mcp_servers: [] } },
        }),
      ],
      error: null,
    });
    renderPane();

    expect(await screen.findByText("Bare Plugin")).toBeTruthy();
    expect(screen.queryByTestId("plugin-summary")).toBeNull();
  });

  it("keeps the row tail to the switch and icon actions (#1773)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    renderPane();

    expect(
      await screen.findByRole("switch", { name: "Enable plugin Data Tools" }),
    ).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Check Data Tools for updates" }),
    ).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Uninstall Data Tools" }),
    ).toBeTruthy();
    expect(
      screen.queryByRole("button", { name: "Roll back Data Tools" }),
    ).toBeNull();
  });

  it("reports an in-flight check on the row status line (#1773)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    let resolveCheck!: (check: PluginUpdateCheck) => void;
    vi.mocked(checkPluginUpdate).mockReturnValue(
      new Promise((resolve) => {
        resolveCheck = resolve;
      }),
    );

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );

    expect(await screen.findByText("Checking for updates…")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Check Data Tools for updates" }),
    ).toBeDisabled();

    resolveCheck(
      updateCheck({
        available: false,
        new_version: "0.1.0",
        digest: "package-digest",
      }),
    );
    expect(await screen.findByText("Up to date")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Check Data Tools for updates" }),
    ).not.toBeDisabled();
  });

  it("renders the up-to-date result as a success chip and clears it on the next check (#1780)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    let resolveFirst!: (check: PluginUpdateCheck) => void;
    let resolveSecond!: (check: PluginUpdateCheck) => void;
    vi.mocked(checkPluginUpdate)
      .mockReturnValueOnce(
        new Promise((resolve) => {
          resolveFirst = resolve;
        }),
      )
      .mockReturnValueOnce(
        new Promise((resolve) => {
          resolveSecond = resolve;
        }),
      );

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );
    resolveFirst(
      updateCheck({
        available: false,
        new_version: "0.1.0",
        digest: "package-digest",
      }),
    );

    const upToDate = await screen.findByText("Up to date");
    const chip = upToDate.closest("[data-slot='name-badge']");
    expect(chip).not.toBeNull();
    // The success variant's green face is the state, not just any chip.
    expect(chip).toHaveClass("bg-green-500/10");
    expect(chip?.querySelector("svg")).toHaveClass("lucide-check");
    // Keep the status slot's 16px line box aligned with the sibling checking/error lines.
    expect(chip?.parentElement).toHaveClass("text-xs");

    // The next check retires the chip while it runs.
    fireEvent.click(
      screen.getByRole("button", { name: "Check Data Tools for updates" }),
    );
    await waitFor(() => expect(screen.queryByText("Up to date")).toBeNull());
    expect(screen.getByText("Checking for updates…")).toBeTruthy();
    resolveSecond(
      updateCheck({
        available: false,
        new_version: "0.1.0",
        digest: "package-digest",
      }),
    );
    expect(await screen.findByText("Up to date")).toBeTruthy();
  });

  it("surfaces a failed update check on the row error line (#1773)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(checkPluginUpdate).mockRejectedValue(
      new Error("source unreachable"),
    );

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );

    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.queryByText("Checking for updates…")).toBeNull();
  });

  it("keeps each row's in-flight check independent (#1775)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("alpha", "Alpha Tools"),
        pluginEntry("beta", "Beta Tools"),
      ],
      error: null,
    });
    const pending = new Map<string, (check: PluginUpdateCheck) => void>();
    vi.mocked(checkPluginUpdate).mockImplementation(
      (id) =>
        new Promise((resolve) => {
          pending.set(id, resolve);
        }),
    );

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Alpha Tools for updates" }),
    );
    fireEvent.click(
      screen.getByRole("button", { name: "Check Beta Tools for updates" }),
    );

    // Row B's check must not erase row A's in-flight state or re-enable its
    // button (a second concurrent request for A would then be possible).
    await waitFor(() =>
      expect(screen.getAllByText("Checking for updates…")).toHaveLength(2),
    );
    expect(
      screen.getByRole("button", { name: "Check Alpha Tools for updates" }),
    ).toBeDisabled();
    expect(
      screen.getByRole("button", { name: "Check Beta Tools for updates" }),
    ).toBeDisabled();

    pending.get("alpha")?.(
      updateCheck({
        plugin_id: "alpha",
        available: false,
        new_version: "0.1.0",
        digest: "package-alpha",
      }),
    );
    await waitFor(() =>
      expect(screen.getAllByText("Checking for updates…")).toHaveLength(1),
    );
    expect(
      screen.getByRole("button", { name: "Check Alpha Tools for updates" }),
    ).not.toBeDisabled();
    expect(
      screen.getByRole("button", { name: "Check Beta Tools for updates" }),
    ).toBeDisabled();
  });

  it("keeps a same-row in-flight check when the row starts a repair (#1775)", async () => {
    const anomaly: PluginAnomaly = {
      version_unreadable: "unreadable",
      ownership_drift: [],
    };
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [pluginEntry("alpha", "Alpha Tools", { anomaly })],
      error: null,
    });
    vi.mocked(checkPluginUpdate).mockReturnValue(
      new Promise<PluginUpdateCheck>(() => {}),
    );
    vi.mocked(repairPlugin).mockReturnValue(
      new Promise<PluginListing>(() => {}),
    );

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Alpha Tools for updates" }),
    );
    expect(await screen.findByText("Checking for updates…")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Repair" }));

    // A repair on the same row must not lift the check's in-flight guard:
    // the line stays and a second concurrent check stays impossible.
    expect(screen.getByText("Checking for updates…")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Check Alpha Tools for updates" }),
    ).toBeDisabled();
  });

  it("keeps a row's error when another row acts (#1775)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("alpha", "Alpha Tools"),
        pluginEntry("beta", "Beta Tools"),
      ],
      error: null,
    });
    vi.mocked(checkPluginUpdate)
      .mockRejectedValueOnce(new Error("alpha source unreachable"))
      .mockImplementation(() => new Promise<PluginUpdateCheck>(() => {}));

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Alpha Tools for updates" }),
    );
    expect(await screen.findByText("alpha source unreachable")).toBeTruthy();

    fireEvent.click(
      screen.getByRole("button", { name: "Check Beta Tools for updates" }),
    );
    expect(screen.getByText("alpha source unreachable")).toBeTruthy();
  });

  it("keeps two rows' repair indicators independent (#1775)", async () => {
    const anomaly: PluginAnomaly = {
      version_unreadable: "unreadable",
      ownership_drift: [],
    };
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("alpha", "Alpha Tools", { anomaly }),
        pluginEntry("beta", "Beta Tools", { anomaly }),
      ],
      error: null,
    });
    vi.mocked(repairPlugin).mockImplementation(
      () => new Promise<PluginListing>(() => {}),
    );

    renderPane();
    const [alphaRepair, betaRepair] = await screen.findAllByRole("button", {
      name: "Repair",
    });
    fireEvent.click(alphaRepair);
    fireEvent.click(betaRepair);

    await waitFor(() =>
      expect(screen.getAllByText("Repairing…")).toHaveLength(2),
    );
  });

  it("gives up explicitly when the checked plugin left the listing (#1775)", async () => {
    vi.mocked(listPlugins)
      .mockResolvedValueOnce(installedListing)
      .mockResolvedValueOnce(emptyListing)
      .mockResolvedValue(installedListing);
    let resolveCheck!: (check: PluginUpdateCheck) => void;
    vi.mocked(checkPluginUpdate).mockReturnValue(
      new Promise((resolve) => {
        resolveCheck = resolve;
      }),
    );

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );
    expect(await screen.findByText("Checking for updates…")).toBeTruthy();

    // Replace the listing while the check is still in flight.
    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    await waitFor(() => expect(screen.queryByText("Data Tools")).toBeNull());

    resolveCheck(
      updateCheck({
        plugin_id: "opaque",
        available: false,
        digest: "package-digest",
      }),
    );

    // The give-up re-reads the record: the row comes back without its
    // in-flight line stuck on it and without a stray alert.
    expect(await screen.findByText("Data Tools")).toBeTruthy();
    expect(screen.queryByText("Checking for updates…")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("shows the latest failure instead of a stale toggle error (#1775)", async () => {
    const withPrevious = listingWithPrevious();
    vi.mocked(listPlugins).mockResolvedValue(withPrevious);
    vi.mocked(setPluginEnabled).mockRejectedValue(new Error("toggle failed"));
    vi.mocked(rollbackPlugin).mockRejectedValue(new Error("rollback failed"));

    renderPane();
    fireEvent.click(
      await screen.findByRole("switch", { name: "Enable plugin Data Tools" }),
    );
    expect(await screen.findByText("toggle failed")).toBeTruthy();

    fireEvent.click(
      screen.getByRole("button", { name: "Roll back Data Tools" }),
    );
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Roll back" }));

    // A rollback failure replaces the earlier toggle failure on the single
    // pane-level line instead of being masked by it.
    expect(await screen.findByText("rollback failed")).toBeTruthy();
    expect(screen.queryByText("toggle failed")).toBeNull();
  });

  it("settles one row's repair without touching the other row (#1775)", async () => {
    const anomaly: PluginAnomaly = {
      version_unreadable: "unreadable",
      ownership_drift: [],
    };
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("alpha", "Alpha Tools", { anomaly }),
        pluginEntry("beta", "Beta Tools", { anomaly }),
      ],
      error: null,
    });
    const pending = new Map<
      string,
      {
        resolve: (listing: PluginListing) => void;
        reject: (error: Error) => void;
      }
    >();
    vi.mocked(repairPlugin).mockImplementation(
      (id) =>
        new Promise<PluginListing>((resolve, reject) => {
          pending.set(id, { resolve, reject });
        }),
    );

    renderPane();
    const [alphaRepair, betaRepair] = await screen.findAllByRole("button", {
      name: "Repair",
    });
    fireEvent.click(alphaRepair);
    fireEvent.click(betaRepair);
    await waitFor(() =>
      expect(screen.getAllByText("Repairing…")).toHaveLength(2),
    );

    pending.get("alpha")?.resolve({
      plugins: [
        pluginEntry("alpha", "Alpha Tools"),
        pluginEntry("beta", "Beta Tools", { anomaly }),
      ],
      error: null,
    });

    // Alpha's success clears only alpha's indicator; beta keeps repairing.
    await waitFor(() =>
      expect(screen.getAllByText("Repairing…")).toHaveLength(1),
    );
    expect(screen.queryByText("beta repair failed")).toBeNull();

    pending.get("beta")?.reject(new Error("beta repair failed"));

    // The failure lands on beta's row error line and clears its indicator.
    expect(await screen.findByText("beta repair failed")).toBeTruthy();
    expect(screen.queryByText("Repairing…")).toBeNull();
  });

  it("clears the pane error when a later write succeeds (#1775)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(setPluginEnabled)
      .mockRejectedValueOnce(new Error("toggle failed"))
      .mockResolvedValueOnce({
        ...installedListing,
        plugins: [
          {
            ...installedListing.plugins[0],
            plugin: { ...installedListing.plugins[0].plugin, enabled: false },
          },
        ],
      });

    renderPane();
    fireEvent.click(
      await screen.findByRole("switch", { name: "Enable plugin Data Tools" }),
    );
    expect(await screen.findByText("toggle failed")).toBeTruthy();

    fireEvent.click(
      screen.getByRole("switch", { name: "Enable plugin Data Tools" }),
    );
    // The successful retry clears the stale failure off the shared line
    // instead of leaving it on the pane.
    await waitFor(() =>
      expect(screen.queryByText("toggle failed")).toBeNull(),
    );
  });

  it("clears every row's up-to-date mark when an update applies (#1775)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        pluginEntry("alpha", "Alpha Tools"),
        pluginEntry("opaque", "Data Tools"),
      ],
      error: null,
    });
    vi.mocked(checkPluginUpdate).mockImplementation((id) =>
      id === "alpha"
        ? Promise.resolve(
            updateCheck({
              plugin_id: "alpha",
              available: false,
              new_version: "0.1.0",
              digest: "package-alpha",
            }),
          )
        : Promise.resolve(updateCheck()),
    );
    vi.mocked(updatePlugin).mockResolvedValue({
      outcome: "applied",
      plugin: pluginEntry("opaque", "Data Tools").plugin,
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", {
        name: "Check Alpha Tools for updates",
      }),
    );
    expect(await screen.findByText("Up to date")).toBeTruthy();

    fireEvent.click(
      screen.getByRole("button", { name: "Check Data Tools for updates" }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Update" }));
    await waitFor(() =>
      expect(vi.mocked(updatePlugin)).toHaveBeenCalledWith(
        "opaque",
        "candidate-digest",
        false,
        [],
      ),
    );
    await waitFor(() =>
      expect(screen.queryByText("Update plugin")).toBeNull(),
    );
    // Applying the update deliberately resets the pane's transient marks:
    // alpha's untouched up-to-date line goes with it.
    expect(screen.queryByText("Up to date")).toBeNull();
  });

  it("folds anomaly diagnostics into a one-line summary (#1773)", async () => {
    const cases: Array<{ anomaly: PluginAnomaly; summary: string; expanded: RegExp[] }> = [
      {
        anomaly: {
          version_unreadable: "skills directory is unreadable",
          ownership_drift: [],
        },
        summary: "File unreadable",
        expanded: [/Couldn't read this plugin's files/],
      },
      {
        anomaly: {
          version_unreadable: null,
          ownership_drift: [
            { declared_name: "github", kind: "missing" },
            { declared_name: "search", kind: "transport_changed" },
          ],
        },
        summary: "2 MCP servers drifted",
        expanded: [/MCP servers that no longer match the plugin record/],
      },
      {
        anomaly: {
          version_unreadable: "skills directory is unreadable",
          ownership_drift: [{ declared_name: "github", kind: "missing" }],
        },
        summary: "File unreadable · 1 MCP server drifted",
        expanded: [
          /Couldn't read this plugin's files/,
          /MCP servers that no longer match the plugin record/,
        ],
      },
    ];

    for (const entry of cases) {
      vi.mocked(listPlugins).mockResolvedValue({
        plugins: [
          { ...installedListing.plugins[0], anomaly: entry.anomaly },
        ],
        error: null,
      });
      const { unmount } = renderPane();

      const summaryText = await screen.findByText(entry.summary);
      const details = summaryText.closest("details") as HTMLDetailsElement;
      expect(details.open).toBe(false);
      // The recovery actions stay usable while the fold is collapsed.
      expect(screen.getByRole("button", { name: "Repair" })).toBeTruthy();
      expect(screen.getByRole("button", { name: "Reinstall…" })).toBeTruthy();

      fireEvent.click(summaryText.closest("summary")!);
      expect(details.open).toBe(true);
      for (const text of entry.expanded) {
        expect(screen.getByText(text)).toBeTruthy();
      }

      unmount();
    }
  });

  it("flips the plugin master switch and renders the returned listing (#1758)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(setPluginEnabled).mockResolvedValue({
      ...installedListing,
      plugins: [
        {
          ...installedListing.plugins[0],
          plugin: { ...installedListing.plugins[0].plugin, enabled: false },
        },
      ],
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("switch", { name: "Enable plugin Data Tools" }),
    );

    await waitFor(() =>
      expect(vi.mocked(setPluginEnabled)).toHaveBeenCalledWith("opaque", false),
    );
    expect(await screen.findByText("Disabled")).toBeTruthy();
    // The skills pane learns about the flip only through this invalidation;
    // dropping it was a surviving mutant before this pin.
    expect(vi.mocked(invalidateSkills)).toHaveBeenCalledTimes(1);
  });

  it("surfaces a corrupt install record instead of an empty install", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [],
      error: { kind: "Corrupt", detail: "`installed.json` is not valid plugin JSON" },
    });
    renderPane();
    expect(
      await screen.findByText(/Couldn't read the plugin install record/),
    ).toBeTruthy();
  });

  it("previews a chosen folder and installs it under the confirmed name", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/plugin");
    vi.mocked(previewPluginLocalDir).mockResolvedValue(preview);
    vi.mocked(installPluginLocalDir).mockResolvedValue({
      plugin: installedListing.plugins[0].plugin,
      skipped: [{ dir: "bad", reason: "invalid name" }],
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );

    expect(await screen.findByText("Skills")).toBeTruthy();
    expect(screen.getByText("sql-coach")).toBeTruthy();
    expect(screen.getByText("Will be skipped")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Install" }));

    await waitFor(() =>
      expect(vi.mocked(installPluginLocalDir)).toHaveBeenCalledWith(
        "/tmp/plugin",
        "plugin",
        [],
      ),
    );
    expect(
      await screen.findByText("1 skill was skipped during install."),
    ).toBeTruthy();
  });

  it("installs an MCP-only plugin and sends only the checked environment reads (#1757)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/plugin");
    vi.mocked(previewPluginLocalDir).mockResolvedValue({
      ...preview,
      skills: [],
      mcp_servers: [
        {
          name: "github",
          transport: {
            kind: "stdio",
            command: "npx",
            args: ["-y", "gh"],
            cwd: "./work",
          },
          config: [
            {
              server: "github",
              face: "env",
              key: "GITHUB_TOKEN",
              var: "TOKEN",
              secret: true,
              // A secret key ignores its `:-` default at install (the key is
              // declared empty in the keychain), so the row must not promise
              // one (#1791) -- the assertion below pins the bare form.
              default: "literal-default",
            },
            {
              server: "github",
              face: "header",
              key: "X-Trace",
              var: "TRACE",
              secret: false,
            },
            {
              server: "github",
              face: "field",
              key: "args",
              var: "PORT",
              secret: false,
              default: "8080",
            },
          ],
        },
      ],
    });
    vi.mocked(installPluginLocalDir).mockResolvedValue({
      plugin: installedListing.plugins[0].plugin,
      skipped: [],
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );

    expect(await screen.findByText("Needs configuration")).toBeTruthy();
    expect(screen.getByText(/npx -y gh/)).toBeTruthy();
    // The section hint and each row carry the shortened copy: the hint
    // states the default, and every row leads with the variable it reads
    // with the server/key metadata and the secret tail trailing muted
    // (#1785).
    expect(
      screen.getByText(
        "Nothing is read by default; a checked variable is read only during install.",
      ),
    ).toBeTruthy();
    expect(screen.getByLabelText(/GITHUB_TOKEN/).closest("label")?.textContent).toBe(
      "$TOKEN · for github: GITHUB_TOKEN · stored in the system credential store",
    );
    expect(screen.getByLabelText(/X-Trace/).closest("label")?.textContent).toBe(
      "$TRACE · for github: X-Trace",
    );
    // #1791: a `:-` default row states the value that silently applies when
    // unchecked; a row without one keeps the bare form above.
    expect(screen.getByLabelText(/\$PORT/).closest("label")?.textContent).toBe(
      "$PORT · for github: args · defaults to 8080 if left unchecked",
    );

    // The install button is enabled on an MCP-only package, and only the
    // checked request travels to the backend.
    fireEvent.click(screen.getByLabelText(/GITHUB_TOKEN/));
    fireEvent.click(screen.getByRole("button", { name: "Install" }));

    await waitFor(() =>
      expect(vi.mocked(installPluginLocalDir)).toHaveBeenCalledWith(
        "/tmp/plugin",
        "plugin",
        [
          {
            server: "github",
            face: "env",
            key: "GITHUB_TOKEN",
            var: "TOKEN",
          },
        ],
      ),
    );
  });

  it("lists the components the source does not import", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/plugin");
    vi.mocked(previewPluginLocalDir).mockResolvedValue({
      ...preview,
      suggested_name: "Data Tools",
      slug: "data-tools",
      unsupported: [
        { kind: "command", name: "review" },
        { kind: "agent", name: "helper" },
        { kind: "hook", name: "hooks.json" },
      ],
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );

    expect(await screen.findByText("Not supported yet")).toBeTruthy();
    expect(
      screen.getByText("Commands are not imported or executed."),
    ).toBeTruthy();
    expect(screen.getByText("Agents are not imported or executed.")).toBeTruthy();
    expect(screen.getByText("Hooks are not imported or executed.")).toBeTruthy();
    expect(screen.getByText("hooks.json")).toBeTruthy();
  });

  it("refuses install when the preview reports duplicate skill names", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/plugin");
    vi.mocked(previewPluginLocalDir).mockResolvedValue({
      ...preview,
      conflicts: ["same-name"],
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );

    expect(await screen.findByText("Duplicate skill names")).toBeTruthy();
    const install = screen.getByRole("button", { name: "Install" });
    expect((install as HTMLButtonElement).disabled).toBe(true);
  });

  it("refuses install when the default name has no usable slug", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/plugin");
    vi.mocked(previewPluginLocalDir).mockResolvedValue({
      ...preview,
      slug: "",
      slug_error: "`x y` must be kebab-case",
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );

    expect(await screen.findByText(/This name cannot be used/)).toBeTruthy();
    const install = screen.getByRole("button", { name: "Install" });
    expect((install as HTMLButtonElement).disabled).toBe(true);
  });

  it("installs under the edited name, not the suggested one", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/plugin");
    vi.mocked(previewPluginLocalDir).mockResolvedValue(preview);
    vi.mocked(installPluginLocalDir).mockResolvedValue({
      plugin: installedListing.plugins[0].plugin,
      skipped: [],
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );
    // The consent face echoes the picked folder (#1787); the hover title
    // carries the full text past the CSS truncation.
    const folderCaption = await screen.findByText("Folder: /tmp/plugin");
    expect(folderCaption).toHaveAttribute("title", "Folder: /tmp/plugin");
    const nameInput = await screen.findByLabelText("Plugin name");
    fireEvent.change(nameInput, { target: { value: "Renamed Tools" } });
    fireEvent.click(screen.getByRole("button", { name: "Install" }));

    await waitFor(() =>
      expect(vi.mocked(installPluginLocalDir)).toHaveBeenCalledWith(
        "/tmp/plugin",
        "Renamed Tools",
        [],
      ),
    );
  });

  it("previews a GitHub repository and installs it with its ref and subdirectory", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(previewPluginGithub).mockResolvedValue({
      ...preview,
      suggested_name: "hello-world",
      slug: "hello-world",
    });
    vi.mocked(installPluginGithub).mockResolvedValue({
      plugin: {
        ...installedListing.plugins[0].plugin,
        slug: "hello-world",
        display_name: "hello-world",
      },
      skipped: [],
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from GitHub…" }),
    );
    fireEvent.change(await screen.findByLabelText("Repository URL"), {
      target: { value: "https://github.com/octocat/Hello-World" },
    });
    fireEvent.change(
      screen.getByLabelText("Branch, tag, or commit (optional)"),
      { target: { value: "main" } },
    );
    fireEvent.change(screen.getByLabelText("Subdirectory (optional)"), {
      target: { value: "plugins/demo" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Review install" }));

    expect(await screen.findByText("Skills")).toBeTruthy();
    // The consent face echoes the repository plus the non-empty ref and
    // subdir, with the full text in the hover title.
    const repositoryCaption = screen.getByText(
      "Repository: https://github.com/octocat/Hello-World · main · plugins/demo",
    );
    expect(repositoryCaption).toHaveAttribute(
      "title",
      "Repository: https://github.com/octocat/Hello-World · main · plugins/demo",
    );
    await waitFor(() =>
      expect(vi.mocked(previewPluginGithub)).toHaveBeenCalledWith(
        "https://github.com/octocat/Hello-World",
        "main",
        "plugins/demo",
      ),
    );

    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(vi.mocked(installPluginGithub)).toHaveBeenCalledWith(
        "https://github.com/octocat/Hello-World",
        "main",
        "plugins/demo",
        "hello-world",
        [],
      ),
    );
  });

  it("keeps the GitHub source fields editable after a preview rejection (#1771)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(previewPluginGithub).mockRejectedValue({
      kind: "InvalidGithubSource",
      data: "not a repository",
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from GitHub…" }),
    );
    fireEvent.change(await screen.findByLabelText("Repository URL"), {
      target: { value: "octocat/Hello-World" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Review install" }));

    expect(
      await screen.findByText(
        "Check the GitHub URL, ref, and subdirectory: not a repository",
      ),
    ).toBeTruthy();
    // The same dialog keeps the source step mounted after the rejection, so
    // the URL can be corrected and previewed again without reopening.
    expect(screen.getByText("Install from GitHub")).toBeTruthy();
    const url = screen.getByLabelText("Repository URL") as HTMLInputElement;
    expect(url.value).toBe("octocat/Hello-World");
    expect(url.disabled).toBe(false);
  });

  it("retries the same rejected GitHub preview into the consent face (#1771)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(previewPluginGithub)
      .mockRejectedValueOnce({
        kind: "InvalidGithubSource",
        data: "not a repository",
      })
      .mockResolvedValue(preview);

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from GitHub…" }),
    );
    fireEvent.change(await screen.findByLabelText("Repository URL"), {
      target: { value: "https://github.com/octocat/Hello-World" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Review install" }));

    expect(
      await screen.findByText(
        "Check the GitHub URL, ref, and subdirectory: not a repository",
      ),
    ).toBeTruthy();

    // Retrying identical inputs must refetch: the attempt counter in the
    // query key is what turns the resubmission into a new query entry.
    fireEvent.click(screen.getByRole("button", { name: "Review install" }));

    expect(await screen.findByText("Skills")).toBeTruthy();
    expect(screen.getByText("Install plugin")).toBeTruthy();
    // Empty ref and subdir segments are omitted, not rendered as separators.
    expect(
      screen.getByText("Repository: https://github.com/octocat/Hello-World"),
    ).toBeTruthy();
    await waitFor(() =>
      expect(vi.mocked(previewPluginGithub)).toHaveBeenCalledTimes(2),
    );
    expect(vi.mocked(previewPluginGithub)).toHaveBeenNthCalledWith(
      2,
      "https://github.com/octocat/Hello-World",
      "",
      "",
    );
  });

  it("keeps the GitHub source step visible while fetching the repository (#1787)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    let resolvePreview: (value: PluginPreview) => void = () => {};
    vi.mocked(previewPluginGithub).mockReturnValue(
      new Promise((resolve) => {
        resolvePreview = resolve;
      }),
    );

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from GitHub…" }),
    );
    fireEvent.change(await screen.findByLabelText("Repository URL"), {
      target: { value: "https://github.com/octocat/Hello-World" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Review install" }));

    // The source step stays mounted and names the in-flight action instead of
    // flipping to the consent face before the first render.
    expect(await screen.findByText("Fetching repository…")).toBeTruthy();
    expect(screen.getByRole("status")).toHaveTextContent(
      "Fetching repository…",
    );
    await act(async () => {
      resolvePreview(preview);
    });
    expect(await screen.findByText("Skills")).toBeTruthy();
  });

  it("shows the preview reading state on the consent face (#1787)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/plugin");
    let resolvePreview: (value: PluginPreview) => void = () => {};
    vi.mocked(previewPluginLocalDir).mockReturnValue(
      new Promise((resolve) => {
        resolvePreview = resolve;
      }),
    );

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );

    expect(await screen.findByText("Loading preview…")).toBeTruthy();
    expect(screen.getByRole("status")).toHaveTextContent("Loading preview…");
    await act(async () => {
      resolvePreview(preview);
    });
    expect(await screen.findByText("Skills")).toBeTruthy();
  });

  it("renders an install rejection inside the dialog without closing it", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/plugin");
    vi.mocked(previewPluginLocalDir).mockResolvedValue(preview);
    vi.mocked(installPluginLocalDir).mockRejectedValue({
      kind: "SlugConflict",
      data: "plugin",
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );
    // Wait for the preview face before clicking: the Install button mounts
    // disabled while the preview query is in flight.
    expect(await screen.findByText("Skills")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Install" }));

    // The typed rejection renders inside the still-open consent face, so
    // the user can rename and retry.
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByText("Install plugin")).toBeTruthy();
    expect(screen.getByText("Skills")).toBeTruthy();
  });

  it("reports an unchanged source as up to date (#1759)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(checkPluginUpdate).mockResolvedValue(
      updateCheck({
        available: false,
        new_version: "0.1.0",
        digest: "package-digest",
      }),
    );

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );

    expect(await screen.findByText("Up to date")).toBeTruthy();
    expect(screen.queryByText("Update plugin")).toBeNull();
  });

  it("opens the diff preview and applies with the pinned digest (#1759)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(checkPluginUpdate).mockResolvedValue(
      updateCheck({
        diff: {
          ...emptyDiff,
          skills_added: ["new-skill", "helper-skill"],
          skills_changed: ["sql-coach"],
        },
      }),
    );
    vi.mocked(updatePlugin).mockResolvedValue({
      outcome: "applied",
      plugin: installedListing.plugins[0].plugin,
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );
    expect(await screen.findByText("Update plugin")).toBeTruthy();
    const dialog = screen.getByRole("dialog");
    // Each component section keeps its heading (#1787).
    expect(within(dialog).getByText("Skills")).toBeTruthy();
    // One line per category: label, count, and comma-joined names (#1787).
    expect(
      diffLine(dialog, "Added (2): new-skill, helper-skill"),
    ).toBeTruthy();
    expect(diffLine(dialog, "Changed (1): sql-coach")).toBeTruthy();
    // Empty categories stay off the list.
    expect(within(dialog).queryByText(/^Removed/)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Update" }));

    await waitFor(() =>
      expect(updatePlugin).toHaveBeenCalledWith(
        "opaque",
        "candidate-digest",
        false,
        [],
      ),
    );
    expect(invalidateSkills).toHaveBeenCalled();
  });

  it("gates a capability-surface update behind the review checkbox (#1759)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(checkPluginUpdate).mockResolvedValue(
      updateCheck({
        requires_consent: true,
        diff: { ...emptyDiff, mcp_added: ["github"] },
        consent_servers: [
          {
            name: "github",
            transport: {
              kind: "stdio",
              command: "npx",
              args: ["-y", "srv"],
              cwd: null,
            },
            config: [],
          },
        ],
      }),
    );
    vi.mocked(updatePlugin).mockResolvedValue({
      outcome: "applied",
      plugin: installedListing.plugins[0].plugin,
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );
    const confirm = await screen.findByRole("button", { name: "Update" });
    expect(confirm).toBeDisabled();

    fireEvent.click(
      screen.getByRole("checkbox", {
        name: /I reviewed these changes and want to update/,
      }),
    );
    expect(confirm).not.toBeDisabled();
    fireEvent.click(confirm);

    await waitFor(() =>
      expect(updatePlugin).toHaveBeenCalledWith(
        "opaque",
        "candidate-digest",
        true,
        [],
      ),
    );
  });

  it("surfaces a moved source as a stale banner without closing (#1759)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(checkPluginUpdate).mockResolvedValue(
      updateCheck({
        diff: { ...emptyDiff, skills_changed: ["sql-coach"] },
      }),
    );
    const moved = updateCheck({
      new_version: "2.0.0",
      digest: "moved-digest",
      diff: {
        ...emptyDiff,
        skills_changed: ["sql-coach"],
        skills_removed: ["old-skill"],
      },
    });
    vi.mocked(updatePlugin).mockResolvedValue({
      outcome: "source_changed",
      check: moved,
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );
    await screen.findByText("Update plugin");

    fireEvent.click(screen.getByRole("button", { name: "Update" }));

    expect(
      await screen.findByText(
        "The source changed while this dialog was open. Review the refreshed changes.",
      ),
    ).toBeTruthy();
    expect(
      diffLine(screen.getByRole("dialog"), "Removed (1): old-skill"),
    ).toBeTruthy();
    expect(
      screen.getByText("Update plugin"),
      "the dialog stays open for the refreshed review",
    ).toBeTruthy();
    expect(screen.queryByText("Updating…")).toBeNull();
  });

  it("confirms a rollback before switching versions (#1759)", async () => {
    const withPrevious = listingWithPrevious();
    vi.mocked(listPlugins).mockResolvedValue(withPrevious);
    vi.mocked(rollbackPlugin).mockResolvedValue(installedListing);

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Roll back Data Tools" }),
    );

    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText("Roll back plugin")).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Roll back" }));

    await waitFor(() =>
      expect(rollbackPlugin).toHaveBeenCalledWith("opaque", expect.anything()),
    );
  });

  it("clears the up-to-date chip after a successful rollback (#1797)", async () => {
    const withPrevious = listingWithPrevious();
    vi.mocked(listPlugins).mockResolvedValue(withPrevious);
    vi.mocked(checkPluginUpdate).mockResolvedValue(
      updateCheck({
        available: false,
        new_version: "0.1.0",
        digest: "package-digest",
      }),
    );
    vi.mocked(rollbackPlugin).mockResolvedValue(withPrevious);

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );
    expect(await screen.findByText("Up to date")).toBeTruthy();

    fireEvent.click(
      screen.getByRole("button", { name: "Roll back Data Tools" }),
    );
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Roll back" }));

    // The clear is unconditional by design: the mock resolves with the same
    // listing, so a version-comparison clear would leave this test red.
    await waitFor(() => expect(screen.queryByText("Up to date")).toBeNull());
    // Pin the row's survival: an empty-listing regression unloading the row
    // would clear the chip vacuously.
    expect(
      screen.getByRole("button", { name: "Roll back Data Tools" }),
    ).toBeInTheDocument();
  });

  it("keeps the up-to-date chip when a rollback fails (#1797)", async () => {
    const withPrevious = listingWithPrevious();
    vi.mocked(listPlugins).mockResolvedValue(withPrevious);
    vi.mocked(checkPluginUpdate).mockResolvedValue(
      updateCheck({
        available: false,
        new_version: "0.1.0",
        digest: "package-digest",
      }),
    );
    vi.mocked(rollbackPlugin).mockRejectedValue(new Error("rollback failed"));

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );
    expect(await screen.findByText("Up to date")).toBeTruthy();

    fireEvent.click(
      screen.getByRole("button", { name: "Roll back Data Tools" }),
    );
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Roll back" }));

    expect(await screen.findByText("rollback failed")).toBeTruthy();
    // Nothing changed, so the mark still tells the truth.
    expect(screen.getByText("Up to date")).toBeTruthy();
  });

  it("ignores a late up-to-date check that lands after a rollback (#1799)", async () => {
    const withPrevious = listingWithPrevious();
    // A rollback can keep the version string when the source declares none
    // (kept_version); only the content digest tells the snapshots apart.
    const afterRollback = listingWithPrevious();
    afterRollback.plugins[0].plugin.content_digest = "previous-package-digest";
    afterRollback.plugins[0].plugin.previous = {
      version: "0.1.0",
      dir: "0.1.0",
      content_digest: "package-digest",
      components: { skills: [], mcp_servers: [] },
    };
    vi.mocked(listPlugins).mockResolvedValue(withPrevious);
    let resolveCheck!: (check: PluginUpdateCheck) => void;
    vi.mocked(checkPluginUpdate).mockReturnValue(
      new Promise((resolve) => {
        resolveCheck = resolve;
      }),
    );
    vi.mocked(rollbackPlugin).mockResolvedValue(afterRollback);

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );

    fireEvent.click(
      screen.getByRole("button", { name: "Roll back Data Tools" }),
    );
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Roll back" }));

    // The rollback lands first (its success closes the confirm); the check
    // then resolves with the content digest it saw before the switch.
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    resolveCheck(
      updateCheck({
        available: false,
        new_version: "0.1.0",
        digest: "package-digest",
      }),
    );

    // Wait for the check's success commit before asserting: the first waitFor
    // callback runs synchronously, before the mutation's microtask, and would
    // pass vacuously.
    await waitFor(() =>
      expect(screen.queryByText("Checking for updates…")).toBeNull(),
    );
    // The mark is keyed to the checked content digest while the rollback row
    // carries a different one, so the late response must not revive the chip.
    expect(screen.queryByText("Up to date")).toBeNull();
    // Pin the row's survival: an empty listing would make the absence vacuous.
    expect(
      screen.getByRole("button", { name: "Roll back Data Tools" }),
    ).toBeInTheDocument();
  });

  it("ignores a late available check that lands after a rollback (#1801)", async () => {
    const withPrevious = listingWithPrevious();
    const afterRollback = listingWithPrevious();
    afterRollback.plugins[0].plugin.content_digest = "previous-package-digest";
    afterRollback.plugins[0].plugin.previous = {
      version: "0.1.0",
      dir: "0.1.0",
      content_digest: "package-digest",
      components: { skills: [], mcp_servers: [] },
    };
    vi.mocked(listPlugins).mockResolvedValue(withPrevious);
    let resolveCheck!: (check: PluginUpdateCheck) => void;
    vi.mocked(checkPluginUpdate).mockReturnValue(
      new Promise((resolve) => {
        resolveCheck = resolve;
      }),
    );
    vi.mocked(rollbackPlugin).mockResolvedValue(afterRollback);

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Check Data Tools for updates" }),
    );

    fireEvent.click(
      screen.getByRole("button", { name: "Roll back Data Tools" }),
    );
    const confirm = await screen.findByRole("alertdialog");
    fireEvent.click(within(confirm).getByRole("button", { name: "Roll back" }));

    // The rollback lands first (its success closes the confirm); the check
    // then resolves with the diff it computed against the pre-rollback
    // content, while the row now holds different content.
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    resolveCheck(
      updateCheck({
        digest: "candidate-digest",
        diff: { ...emptyDiff, skills_changed: ["sql-coach"] },
      }),
    );

    await waitFor(() =>
      expect(screen.queryByText("Checking for updates…")).toBeNull(),
    );
    // The response describes content the row no longer holds, so the review
    // face must not open.
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByText("Update plugin")).toBeNull();
    // Pin the row's survival: an empty listing would make the absence vacuous.
    expect(
      screen.getByRole("button", { name: "Roll back Data Tools" }),
    ).toBeInTheDocument();
  });

  it("confirms uninstall directly and deletes only after confirmation (#1781)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(uninstallPlugin).mockResolvedValue(emptyListing);

    const onAppConfigChanged = vi.fn();
    renderPane({ onAppConfigChanged });
    fireEvent.click(
      await screen.findByRole("button", { name: "Uninstall Data Tools" }),
    );

    // The confirm opens immediately: no preview IPC precedes it.
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText("Uninstall plugin Data Tools?")).toBeTruthy();
    expect(uninstallPlugin).not.toHaveBeenCalled();

    fireEvent.click(within(dialog).getByRole("button", { name: "Uninstall" }));

    await waitFor(() =>
      expect(uninstallPlugin).toHaveBeenCalledWith("opaque", expect.anything()),
    );
    await waitFor(() => expect(invalidateSkills).toHaveBeenCalled());
    await waitFor(() => expect(onAppConfigChanged).toHaveBeenCalled());
    expect(await screen.findByText("No plugins installed yet.")).toBeTruthy();
  });

  it("renders the uninstall description as one paragraph from the en catalog (#1785)", () => {
    // The catalog is the shipped carrier: its en copy ends in the space that
    // joins warning and reassurance, so the pin reads the real en-US wording.
    renderSettings(
      <PluginUninstallDialog
        displayName="Data Tools"
        isPending={false}
        error={null}
        onConfirm={vi.fn()}
        onCancel={vi.fn()}
      />,
    );
    const dialog = screen.getByRole("alertdialog");
    const description = within(dialog).getByText(/Permanently deletes the plugin's files/);
    expect(description.tagName).toBe("P");
    expect(description.textContent).toBe(
      "Permanently deletes the plugin's files, MCP servers, and stored credentials. This cannot be undone. MCP servers you added yourself, account sessions, and skills outside this plugin are not affected.",
    );
    // The reassurance rides the same paragraph, not a second one beside it.
    expect(dialog.querySelectorAll("p")).toHaveLength(1);
  });

  it("writes nothing when the uninstall confirmation is canceled (#1760)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Uninstall Data Tools" }),
    );

    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));

    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(uninstallPlugin).not.toHaveBeenCalled();
  });

  it("keeps the uninstall dialog open when a credential clear fails (#1760)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(uninstallPlugin).mockRejectedValue({
      kind: "CredentialClear",
      data: "GITHUB_TOKEN",
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Uninstall Data Tools" }),
    );

    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Uninstall" }));

    expect(await within(dialog).findByRole("alert")).toBeTruthy();
    expect(
      within(dialog).getByText(/Couldn't clear a stored credential/),
    ).toBeTruthy();
    expect(screen.getByRole("alertdialog")).toBeTruthy();
  });

  it("repairs a plugin whose active version is unreadable (#1761)", async () => {
    const broken: PluginListing = {
      plugins: [
        {
          ...installedListing.plugins[0],
          anomaly: {
            version_unreadable: "skills directory `/tmp/opaque/versions/0.1.0/skills` is unreadable",
            ownership_drift: [],
          },
        },
      ],
      error: null,
    };
    vi.mocked(listPlugins).mockResolvedValue(broken);
    vi.mocked(repairPlugin).mockResolvedValue(installedListing);

    renderPane();
    expect(
      await screen.findByText(/Couldn't read this plugin's files/),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Repair" }));

    await waitFor(() => expect(repairPlugin).toHaveBeenCalledWith("opaque", expect.anything()));
    await waitFor(() =>
      expect(screen.queryByText(/Couldn't read this plugin's files/)).toBeNull(),
    );
    expect(screen.queryByRole("button", { name: "Repair" })).toBeNull();
  });

  it("names ownership drift and repairs it from the record (#1761)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          ...installedListing.plugins[0],
          anomaly: {
            version_unreadable: null,
            ownership_drift: [{ declared_name: "github", kind: "missing" }],
          },
        },
      ],
      error: null,
    });
    vi.mocked(repairPlugin).mockResolvedValue(installedListing);

    renderPane();
    expect(
      await screen.findByText("MCP servers that no longer match the plugin record"),
    ).toBeTruthy();
    expect(
      screen.getByText("Server github is missing from the MCP configuration."),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Repair" }));
    await waitFor(() => expect(repairPlugin).toHaveBeenCalledWith("opaque", expect.anything()));
  });

  it("opens the reinstall source choice for an anomalous plugin (#1761)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          ...installedListing.plugins[0],
          anomaly: {
            version_unreadable: "skills directory is unreadable",
            ownership_drift: [],
          },
        },
      ],
      error: null,
    });
    vi.mocked(dialogPlugin.open).mockResolvedValue(null);

    renderPane();
    fireEvent.click(await screen.findByRole("button", { name: "Reinstall…" }));

    const dialog = await screen.findByRole("alertdialog");
    expect(
      within(dialog).getByText(/Reinstall Data Tools from a new source/),
    ).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "From folder…" }));
    await waitFor(() => expect(dialogPlugin.open).toHaveBeenCalled());

    // A cancel resolves to null: no error line, and no install flow opens
    // (issue #1777 acceptance).
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("resets a corrupt install record from the page (#1761)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [],
      error: { kind: "Corrupt", detail: "`installed.json` is not valid plugin JSON" },
    });
    vi.mocked(resetPluginRecord).mockResolvedValue(emptyListing);

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", { name: "Reset install record…" }),
    );

    const dialog = await screen.findByRole("alertdialog");
    expect(
      within(dialog).getByText(/backed up as installed.json.bak/),
    ).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Reset" }));

    await waitFor(() => expect(resetPluginRecord).toHaveBeenCalledTimes(1));
    expect(await screen.findByText("No plugins installed yet.")).toBeTruthy();
  });

  it("reinstalls an anomalous plugin from a folder keeping its record (#1761)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          ...installedListing.plugins[0],
          anomaly: {
            version_unreadable: "skills directory is unreadable",
            ownership_drift: [],
          },
        },
      ],
      error: null,
    });
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/replacement");
    vi.mocked(previewPluginLocalDir).mockResolvedValue(preview);
    vi.mocked(reinstallPluginLocalDir).mockResolvedValue({
      plugin: installedListing.plugins[0].plugin,
      skipped: [],
    });

    renderPane();
    fireEvent.click(await screen.findByRole("button", { name: "Reinstall…" }));
    fireEvent.click(
      within(await screen.findByRole("alertdialog")).getByRole("button", {
        name: "From folder…",
      }),
    );

    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/Replacing Data Tools/)).toBeTruthy();
    expect(
      within(dialog).queryByLabelText("Plugin name"),
    ).toBeNull();
    fireEvent.click(within(dialog).getByRole("button", { name: "Reinstall" }));

    await waitFor(() =>
      expect(vi.mocked(reinstallPluginLocalDir)).toHaveBeenCalledWith(
        "opaque",
        "/tmp/replacement",
        [],
      ),
    );
    expect(vi.mocked(installPluginLocalDir)).not.toHaveBeenCalled();
  });

  it("reinstalls an anomalous plugin from GitHub keeping its record (#1761)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          ...installedListing.plugins[0],
          anomaly: {
            version_unreadable: "skills directory is unreadable",
            ownership_drift: [],
          },
        },
      ],
      error: null,
    });
    vi.mocked(previewPluginGithub).mockResolvedValue(preview);
    vi.mocked(reinstallPluginGithub).mockResolvedValue({
      plugin: installedListing.plugins[0].plugin,
      skipped: [],
    });

    renderPane();
    fireEvent.click(await screen.findByRole("button", { name: "Reinstall…" }));
    fireEvent.click(
      within(await screen.findByRole("alertdialog")).getByRole("button", {
        name: "From GitHub…",
      }),
    );

    fireEvent.change(await screen.findByLabelText("Repository URL"), {
      target: { value: "https://github.com/octocat/Hello-World" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Review install" }));

    expect(await screen.findByText(/Replacing Data Tools/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Reinstall" }));

    await waitFor(() =>
      expect(vi.mocked(reinstallPluginGithub)).toHaveBeenCalledWith(
        "opaque",
        "https://github.com/octocat/Hello-World",
        "",
        "",
        [],
      ),
    );
    expect(vi.mocked(installPluginGithub)).not.toHaveBeenCalled();
  });

  it("words each record state and gates the reset action (#1761)", async () => {
    const cases = [
      {
        kind: "UnsupportedVersion",
        hint: /written by a newer version/,
        reset: true,
      },
      {
        kind: "Missing",
        hint: /missing while plugin folders exist/,
        reset: true,
      },
      {
        kind: "Unreadable",
        hint: /permissions or a temporary file error/,
        reset: false,
      },
    ] as const;
    for (const state of cases) {
      vi.mocked(listPlugins).mockResolvedValue({
        plugins: [],
        error: { kind: state.kind, detail: "diagnostic" },
      });
      const { unmount } = renderPane();

      expect(await screen.findByText(state.hint)).toBeTruthy();
      const reset = screen.queryByRole("button", {
        name: "Reset install record…",
      });
      if (state.reset) {
        expect(reset).toBeTruthy();
      } else {
        expect(reset).toBeNull();
      }
      unmount();
    }
  });

  it("words display-name and transport drift from their kinds (#1761)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          ...installedListing.plugins[0],
          anomaly: {
            version_unreadable: null,
            ownership_drift: [
              { declared_name: "github", kind: "display_name_changed" },
              { declared_name: "search", kind: "transport_changed" },
            ],
          },
        },
      ],
      error: null,
    });

    renderPane();
    expect(
      await screen.findByText(
        "Server github's display name differs from the plugin record.",
      ),
    ).toBeTruthy();
    expect(
      screen.getByText(
        "Server search's transport differs from the plugin record.",
      ),
    ).toBeTruthy();
  });

  it("clears row status when an uninstalled plugin returns under the same id (#1777)", async () => {
    let current = installedListing;
    vi.mocked(listPlugins).mockImplementation(async () => current);
    vi.mocked(checkPluginUpdate).mockResolvedValue(
      updateCheck({
        available: false,
        new_version: "0.1.0",
        digest: "package-digest",
      }),
    );
    vi.mocked(uninstallPlugin).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/data-tools");
    vi.mocked(previewPluginLocalDir).mockResolvedValue(preview);
    vi.mocked(installPluginLocalDir).mockResolvedValue({
      plugin: installedListing.plugins[0].plugin,
      skipped: [],
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", {
        name: "Check Data Tools for updates",
      }),
    );
    expect(await screen.findByText("Up to date")).toBeTruthy();

    fireEvent.click(
      screen.getByRole("button", { name: "Uninstall Data Tools" }),
    );
    const confirm = await screen.findByRole("alertdialog");
    fireEvent.click(within(confirm).getByRole("button", { name: "Uninstall" }));
    expect(await screen.findByText("No plugins installed yet.")).toBeTruthy();

    // Reinstall the same install id from a folder; the row must come back
    // clean rather than reviving the previous row's marks.
    current = installedListing;
    fireEvent.click(
      screen.getByRole("button", { name: "Install from folder…" }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Install" }));

    expect(await screen.findByText("Data Tools")).toBeTruthy();
    expect(screen.queryByText("Up to date")).toBeNull();
  });

  it("surfaces a directory-picker failure on the pane error line (#1777)", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    vi.mocked(dialogPlugin.open).mockRejectedValueOnce(
      new Error("picker failed"),
    );
    vi.mocked(previewPluginLocalDir).mockResolvedValue(preview);

    await withoutUnhandledRejections(async () => {
      renderPane();
      fireEvent.click(
        await screen.findByRole("button", { name: "Install from folder…" }),
      );

      const alert = await screen.findByRole("alert");
      expect(alert.textContent).toBe("picker failed");

      // A retry supersedes the failure instead of leaving it on the pane.
      vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/plugin");
      fireEvent.click(
        screen.getByRole("button", { name: "Install from folder…" }),
      );
      expect(await screen.findByText("Skills")).toBeTruthy();
      expect(screen.queryByText("picker failed")).toBeNull();
    });
  });

  it("surfaces a directory-picker failure on the reinstall row (#1777)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [
        {
          ...installedListing.plugins[0],
          anomaly: {
            version_unreadable: "skills directory is unreadable",
            ownership_drift: [],
          },
        },
      ],
      error: null,
    });
    vi.mocked(dialogPlugin.open).mockRejectedValueOnce(
      new Error("picker failed"),
    );
    vi.mocked(previewPluginLocalDir).mockResolvedValue(preview);

    await withoutUnhandledRejections(async () => {
      renderPane();
      fireEvent.click(await screen.findByRole("button", { name: "Reinstall…" }));
      fireEvent.click(
        within(await screen.findByRole("alertdialog")).getByRole("button", {
          name: "From folder…",
        }),
      );

      const alert = await screen.findByRole("alert");
      expect(alert.textContent).toBe("picker failed");

      // Retrying the row picker clears its error and opens the dialog.
      vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/replacement");
      fireEvent.click(screen.getByRole("button", { name: "Reinstall…" }));
      fireEvent.click(
        within(await screen.findByRole("alertdialog")).getByRole("button", {
          name: "From folder…",
        }),
      );
      expect(await screen.findByText(/Replacing Data Tools/)).toBeTruthy();
      expect(screen.queryByText("picker failed")).toBeNull();
    });
  });

  it("drops an in-flight check failure once its plugin is uninstalled (#1777)", async () => {
    let current = installedListing;
    vi.mocked(listPlugins).mockImplementation(async () => current);
    let rejectCheck!: (error: Error) => void;
    vi.mocked(checkPluginUpdate).mockReturnValue(
      new Promise((_resolve, reject) => {
        rejectCheck = reject;
      }),
    );
    vi.mocked(uninstallPlugin).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/data-tools");
    vi.mocked(previewPluginLocalDir).mockResolvedValue(preview);
    vi.mocked(installPluginLocalDir).mockResolvedValue({
      plugin: installedListing.plugins[0].plugin,
      skipped: [],
    });

    renderPane();
    fireEvent.click(
      await screen.findByRole("button", {
        name: "Check Data Tools for updates",
      }),
    );

    // Uninstall while the check is still in flight.
    fireEvent.click(
      screen.getByRole("button", { name: "Uninstall Data Tools" }),
    );
    const confirm = await screen.findByRole("alertdialog");
    fireEvent.click(within(confirm).getByRole("button", { name: "Uninstall" }));
    expect(await screen.findByText("No plugins installed yet.")).toBeTruthy();

    rejectCheck(new Error("source unreachable"));
    await waitFor(() =>
      expect(screen.queryByText("Checking for updates…")).toBeNull(),
    );

    current = installedListing;
    fireEvent.click(
      screen.getByRole("button", { name: "Install from folder…" }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Install" }));

    expect(await screen.findByText("Data Tools")).toBeTruthy();
    expect(screen.queryByText("source unreachable")).toBeNull();
  });

  it("drops an in-flight repair failure once its plugin is uninstalled (#1777)", async () => {
    let current: PluginListing = {
      plugins: [
        {
          ...installedListing.plugins[0],
          anomaly: {
            version_unreadable: "skills directory is unreadable",
            ownership_drift: [],
          },
        },
      ],
      error: null,
    };
    vi.mocked(listPlugins).mockImplementation(async () => current);
    let rejectRepair!: (error: Error) => void;
    vi.mocked(repairPlugin).mockReturnValue(
      new Promise((_resolve, reject) => {
        rejectRepair = reject;
      }),
    );
    vi.mocked(uninstallPlugin).mockResolvedValue(emptyListing);
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/data-tools");
    vi.mocked(previewPluginLocalDir).mockResolvedValue(preview);
    vi.mocked(installPluginLocalDir).mockResolvedValue({
      plugin: installedListing.plugins[0].plugin,
      skipped: [],
    });

    renderPane();
    fireEvent.click(await screen.findByRole("button", { name: "Repair" }));

    // Uninstall while the repair is still in flight, and settle the repair
    // before the post-uninstall render: the guard must consult the cache the
    // uninstall's setQueryData just wrote, not the pre-uninstall closure.
    fireEvent.click(
      screen.getByRole("button", { name: "Uninstall Data Tools" }),
    );
    const confirm = await screen.findByRole("alertdialog");
    fireEvent.click(within(confirm).getByRole("button", { name: "Uninstall" }));
    rejectRepair(new Error("repair unreachable"));
    expect(await screen.findByText("No plugins installed yet.")).toBeTruthy();

    current = installedListing;
    fireEvent.click(
      screen.getByRole("button", { name: "Install from folder…" }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Install" }));

    expect(await screen.findByText("Data Tools")).toBeTruthy();
    expect(screen.queryByText("repair unreachable")).toBeNull();
  });
});
