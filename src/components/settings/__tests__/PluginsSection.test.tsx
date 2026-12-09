import { describe, expect, it, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { IntlProvider } from "react-intl";

import { PluginsSection } from "../PluginsSection";
import { TooltipProvider } from "../../ui/tooltip";
import * as dialogPlugin from "@tauri-apps/plugin-dialog";
import {
  installPluginLocalDir,
  listPlugins,
  previewPluginLocalDir,
} from "../../../api";
import type { PluginListing, PluginPreview } from "../../../types/plugins";

// The pane drives everything through IPC + the directory picker; mock both so
// the test never touches Tauri.
vi.mock("../../../api", () => ({
  listPlugins: vi.fn(),
  previewPluginLocalDir: vi.fn(),
  installPluginLocalDir: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));

function renderPane() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={client}>
      <IntlProvider locale="en">
        <TooltipProvider>
          <PluginsSection />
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
          skills: [{ name: "sql-coach", description: "Coach SQL." }],
        },
        enabled: true,
      },
      load_error: null,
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
  conflicts: [],
};

describe("PluginsSection", () => {
  beforeEach(() => {
    vi.mocked(listPlugins).mockReset();
    vi.mocked(previewPluginLocalDir).mockReset();
    vi.mocked(installPluginLocalDir).mockReset();
    vi.mocked(dialogPlugin.open).mockReset();
  });

  it("renders the empty state when no plugin is installed", async () => {
    vi.mocked(listPlugins).mockResolvedValue(emptyListing);
    renderPane();
    expect(await screen.findByText("No plugins installed yet.")).toBeTruthy();
  });

  it("lists an installed plugin with its slug, version, and skill count", async () => {
    vi.mocked(listPlugins).mockResolvedValue(installedListing);
    renderPane();
    expect(await screen.findByText("Data Tools")).toBeTruthy();
    expect(screen.getByText("data-tools")).toBeTruthy();
    expect(screen.getByText("v0.1.0")).toBeTruthy();
    expect(screen.getByText("Skills: sql-coach")).toBeTruthy();
  });

  it("surfaces a corrupt install record instead of an empty install", async () => {
    vi.mocked(listPlugins).mockResolvedValue({
      plugins: [],
      error: "`installed.json` is not valid plugin JSON",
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

    expect(await screen.findByText("Will install")).toBeTruthy();
    expect(screen.getByText("sql-coach")).toBeTruthy();
    expect(screen.getByText("Will be skipped")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Install" }));

    await waitFor(() =>
      expect(vi.mocked(installPluginLocalDir)).toHaveBeenCalledWith(
        "/tmp/plugin",
        "plugin",
      ),
    );
    expect(
      await screen.findByText("1 skill was skipped during install."),
    ).toBeTruthy();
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
});
