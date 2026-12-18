import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { IntlProvider } from "react-intl";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import * as dialogPlugin from "@tauri-apps/plugin-dialog";

import {
  ComposerWorkspacePicker,
  type PendingWorkspace,
} from "../ComposerWorkspacePicker";
import { TooltipProvider } from "../../ui/tooltip";
import { createWorkspace, listWorkspaces } from "../../../api";

// ComposerWorkspacePicker tests (issues #1384 + #1393): the session-creation
// selector's two-state pill + popover (recent list top 10, folder browse,
// the bound-only "No workspace" undo), then the floating layer's content
// expansion -- the search filter (full-registry hits while typing), the
// aligned row faces, and the naming subview for a new workspace. Rendered
// inside an English IntlProvider so assertions anchor on stable English
// strings; the IPC surfaces (listWorkspaces, createWorkspace) and the system
// dialog are mocked so the view never hits Tauri.

vi.mock("../../../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../api")>();
  return { ...actual, listWorkspaces: vi.fn(), createWorkspace: vi.fn() };
});

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

function renderPicker(
  value: PendingWorkspace | null,
  onChange: (next: PendingWorkspace | null) => void = vi.fn(),
  // The production client pins staleTime: Infinity (ADR-0051 explicit
  // invalidation); the refetch pin passes Infinity so the per-query opt-out
  // is the thing under test, not the test client's default.
  staleTime: number = 0,
) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime } },
  });
  return render(
    <IntlProvider locale="en">
      <QueryClientProvider client={queryClient}>
        {/* App mounts the one app-wide provider; the rows' path tooltips
            need it here too. */}
        <TooltipProvider>
          <ComposerWorkspacePicker value={value} onChange={onChange} />
        </TooltipProvider>
      </QueryClientProvider>
    </IntlProvider>,
  );
}

function openPopover() {
  fireEvent.click(screen.getByRole("button"));
}

describe("ComposerWorkspacePicker (issue #1384)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("the unbound face prompts and the popover offers recent + browse only", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
      { path: "/w/beta", label: "beta", explicit: true, exists: true },
    ], degraded: false });
    renderPicker(null);
    expect(
      screen.getByRole("button", { name: "Select workspace" }),
    ).toBeInTheDocument();
    openPopover();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "beta" })).toBeInTheDocument(),
    );
    expect(
      screen.getByRole("button", { name: "Open local folder" }),
    ).toBeInTheDocument();
    // The unified collapsed-directory glyph rides the row and the browse
    // action (#1398's FolderClosed unification).
    expect(
      screen
        .getByRole("button", { name: "beta" })
        .querySelector(".lucide-folder-closed"),
    ).not.toBeNull();
    expect(
      screen
        .getByRole("button", { name: "Open local folder" })
        .querySelector(".lucide-folder-closed"),
    ).not.toBeNull();
    // The undo row is bound-state-only.
    expect(
      screen.queryByRole("button", { name: "No workspace" }),
    ).not.toBeInTheDocument();
  });

  it("lazily-minted default workspaces never surface (explicit filter)", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      // The App's auto-minted date workspace: implicit, never a user pick.
      { path: "/w/2026-12-06-10-30-28", label: "2026-12-06-10-30-28", explicit: false, exists: true },
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
    ], degraded: false });
    renderPicker(null);
    openPopover();
    expect(
      await screen.findByRole("button", { name: "alpha" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "2026-12-06-10-30-28" }),
    ).not.toBeInTheDocument();
    // The typed view widens to the full registry but stays on the explicit
    // set -- the date workspace never surfaces there either.
    const search = screen.getByPlaceholderText("Search workspaces");
    fireEvent.change(search, { target: { value: "2026" } });
    expect(
      await screen.findByText("No matching workspaces"),
    ).toBeInTheDocument();
  });

  it("hovering a row surfaces the workspace's full path, verbatim prefix stripped", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      // The canonical spelling Windows writes: the `\\?\` prefix is a machine
      // face the tooltip must not show.
      {
        path: "\\\\?\\C:\\Users\\me\\WorkBuddy\\test1",
        label: "test1",
        explicit: true,
        exists: true,
      },
    ], degraded: false });
    renderPicker(null);
    openPopover();
    const row = await screen.findByRole("button", { name: "test1" });
    fireEvent.pointerMove(row);
    expect(
      await screen.findByText("C:\\Users\\me\\WorkBuddy\\test1"),
    ).toBeInTheDocument();
  });

  it("a UNC workspace keeps the share spelling when the verbatim prefix strips", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      {
        path: "\\\\?\\UNC\\srv\\share\\data",
        label: "data",
        explicit: true,
        exists: true,
      },
    ], degraded: false });
    renderPicker(null);
    openPopover();
    fireEvent.pointerMove(await screen.findByRole("button", { name: "data" }));
    expect(
      await screen.findByText("\\\\srv\\share\\data"),
    ).toBeInTheDocument();
  });

  it("a plain-path row shows its path verbatim, no prefix to strip", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
    ], degraded: false });
    renderPicker(null);
    openPopover();
    fireEvent.pointerMove(await screen.findByRole("button", { name: "alpha" }));
    expect(
      await screen.findByText("/w/alpha"),
    ).toBeInTheDocument();
  });

  it("the bound face shows the label and the undo row clears the pending value", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [], degraded: false });
    const onChange = vi.fn();
    renderPicker({ path: "/w/alpha", label: "alpha" }, onChange);
    expect(
      screen.getByRole("button", { name: "Workspace: alpha" }),
    ).toBeInTheDocument();
    openPopover();
    fireEvent.click(await screen.findByRole("button", { name: "No workspace" }));
    expect(onChange).toHaveBeenCalledWith(null);
  });

  it("a recent row commits once and closes the popover", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
      { path: "/w/beta", label: "beta", explicit: true, exists: true },
    ], degraded: false });
    const onChange = vi.fn();
    renderPicker(null, onChange);
    openPopover();
    fireEvent.click(await screen.findByRole("button", { name: "beta" }));
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith({ path: "/w/beta", label: "beta", explicit: true, exists: true });
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Open local folder" }),
      ).not.toBeInTheDocument(),
    );
  });

  it("the recent list shows the freshest 10 only", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({
      workspaces: [
        // The lazily-minted date workspace rides the LRU head in the real
        // registry: the cap must slice the explicit set, not the raw
        // listing, or the tenth explicit row falls off the capped view.
        { path: "/w/2026-12-06-10-30-28", label: "2026-12-06-10-30-28", explicit: false, exists: true },
        ...Array.from({ length: 12 }, (_, i) => ({
          path: `/w/ws-${i + 1}`,
          label: `ws-${i + 1}`,
          explicit: true,
          exists: true,
        })),
      ],
      degraded: false,
    });
    renderPicker(null);
    openPopover();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "ws-10" })).toBeInTheDocument(),
    );
    expect(
      screen.queryByRole("button", { name: "ws-11" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "ws-12" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "2026-12-06-10-30-28" }),
    ).not.toBeInTheDocument();
  });

  it("a browse pick binds with the derived tail; a cancel changes nothing", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [], degraded: false });
    const onChange = vi.fn();
    renderPicker(null, onChange);
    openPopover();
    vi.mocked(dialogPlugin.open).mockResolvedValue(
      "C:\\Users\\me\\Projects\\demo",
    );
    fireEvent.click(await screen.findByRole("button", { name: "Open local folder" }));
    await waitFor(() => expect(onChange).toHaveBeenCalled());
    expect(onChange).toHaveBeenCalledWith({
      path: "C:\\Users\\me\\Projects\\demo",
      label: "demo",
    });
    // The system dialog cancelled: no commit, no state change.
    onChange.mockClear();
    openPopover();
    vi.mocked(dialogPlugin.open).mockResolvedValue(null);
    fireEvent.click(await screen.findByRole("button", { name: "Open local folder" }));
    await waitFor(() => expect(dialogPlugin.open).toHaveBeenCalledTimes(2));
    expect(onChange).not.toHaveBeenCalled();
  });

  it("every popover open refetches under the production Infinity staleTime", async () => {
    // No mutation path knows to invalidate this key, so the app client's
    // ADR-0051 default (Infinity) would pin the first fetch for the rest
    // of the run; the query opts out itself. Riding the same Infinity
    // default here pins the opt-out: reopen must fetch again.
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
    ], degraded: false });
    renderPicker(null, vi.fn(), Infinity);
    openPopover();
    await waitFor(() => expect(listWorkspaces).toHaveBeenCalledTimes(1));
    // Commit a row: the layer closes. Reopening must refetch.
    fireEvent.click(await screen.findByRole("button", { name: "alpha" }));
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Open local folder" }),
      ).not.toBeInTheDocument(),
    );
    openPopover();
    await waitFor(() => expect(listWorkspaces).toHaveBeenCalledTimes(2));
  });
});

describe("search, row faces, and the naming subview (issue #1393)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("typing widens to the full registry, matching label or path tail case-insensitively", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      ...Array.from({ length: 12 }, (_, i) => ({
        path: `/w/ws-${i + 1}`,
        label: `ws-${i + 1}`,
        explicit: true,
        exists: true,
      })),
      // A row whose label does not carry the term but whose path tail does.
      { path: "/w/somewhere/tail-hit", label: "Different Label", explicit: true, exists: true },
    ], degraded: false });
    renderPicker(null);
    openPopover();
    await screen.findByRole("button", { name: "ws-1" });
    const search = screen.getByPlaceholderText("Search workspaces");
    // Beyond the top-10 cap and off-case: the typed view hits it anyway.
    fireEvent.change(search, { target: { value: "WS-11" } });
    expect(
      await screen.findByRole("button", { name: "ws-11" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "ws-1" }),
    ).not.toBeInTheDocument();
    // The path tail is a second match face when the label misses.
    fireEvent.change(search, { target: { value: "tail-hit" } });
    expect(
      await screen.findByRole("button", { name: "Different Label" }),
    ).toBeInTheDocument();
  });

  it("a zero-match term shows the empty state; clearing restores the cap", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
    ], degraded: false });
    renderPicker(null);
    openPopover();
    const search = await screen.findByPlaceholderText("Search workspaces");
    fireEvent.change(search, { target: { value: "zzz" } });
    expect(
      await screen.findByText("No matching workspaces"),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "alpha" }),
    ).not.toBeInTheDocument();
    fireEvent.change(search, { target: { value: "" } });
    expect(
      await screen.findByRole("button", { name: "alpha" }),
    ).toBeInTheDocument();
  });

  it("dangling records never surface in the capped or the typed view (issue #1392)", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
      { path: "/w/gone", label: "gone", explicit: true, exists: false },
    ], degraded: false });
    renderPicker(null);
    openPopover();
    expect(
      await screen.findByRole("button", { name: "alpha" }),
    ).toBeInTheDocument();
    // The client-side exists filter (the backend listing is unfiltered
    // since #1392) keeps the dangling row out of the capped view...
    expect(
      screen.queryByRole("button", { name: "gone" }),
    ).not.toBeInTheDocument();
    // ...and out of the typed view (the recall channel widens to the full
    // registry, not to missing directories).
    const search = screen.getByPlaceholderText("Search workspaces");
    fireEvent.change(search, { target: { value: "gon" } });
    expect(
      await screen.findByText("No matching workspaces"),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "gone" }),
    ).not.toBeInTheDocument();
  });

  it("a layer close resets the search term for the next open", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
      { path: "/w/beta", label: "beta", explicit: true, exists: true },
    ], degraded: false });
    renderPicker(null);
    openPopover();
    const search = await screen.findByPlaceholderText("Search workspaces");
    fireEvent.change(search, { target: { value: "zzz" } });
    expect(
      await screen.findByText("No matching workspaces"),
    ).toBeInTheDocument();
    // Commit a row: the layer closes. Reopening starts unfiltered -- a
    // stale "alpha" term would keep beta hidden.
    fireEvent.change(search, { target: { value: "alpha" } });
    fireEvent.click(await screen.findByRole("button", { name: "alpha" }));
    await waitFor(() =>
      expect(
        screen.queryByPlaceholderText("Search workspaces"),
      ).not.toBeInTheDocument(),
    );
    openPopover();
    expect(
      await screen.findByRole("button", { name: "alpha" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "beta" }),
    ).toBeInTheDocument();
  });

  it("an empty registry hides the search box but keeps the new-workspace entry", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [], degraded: false });
    renderPicker(null);
    openPopover();
    expect(
      await screen.findByRole("button", { name: "New workspace" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByPlaceholderText("Search workspaces"),
    ).not.toBeInTheDocument();
  });

  it("the selected row rides the accent pair with the folder icon leading and the check trailing", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
      { path: "/w/beta", label: "beta", explicit: true, exists: true },
    ], degraded: false });
    renderPicker({ path: "/w/alpha", label: "alpha" });
    openPopover();
    const alpha = await screen.findByRole("button", { name: "alpha" });
    expect(alpha.className.split(/\s+/)).toContain("bg-accent");
    const kids = alpha.children;
    expect(kids.length).toBe(3);
    expect(kids[0]!.tagName.toLowerCase()).toBe("svg");
    expect(kids[1]!.textContent).toBe("alpha");
    expect(kids[2]!.tagName.toLowerCase()).toBe("svg");
    const beta = screen.getByRole("button", { name: "beta" });
    expect(beta.className.split(/\s+/)).not.toContain("bg-accent");
    expect(beta.children.length).toBe(2);
  });

  it("the naming modal guards the name and cancels without invoking", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
    ], degraded: false });
    renderPicker(null);
    openPopover();
    // The entry closes the layer and hands over to the naming modal.
    fireEvent.click(
      await screen.findByRole("button", { name: "New workspace" }),
    );
    expect(
      await screen.findByRole("dialog", { name: "New workspace" }),
    ).toBeInTheDocument();
    const input = await screen.findByPlaceholderText("Workspace name");
    const create = screen.getByRole("button", { name: "Create" });
    // Empty after trimming: disabled, and no hint until something is typed.
    expect(create).toBeDisabled();
    expect(screen.queryByText(/1-64 characters/)).not.toBeInTheDocument();
    // An illegal character: still disabled, now with the inline hint.
    fireEvent.change(input, { target: { value: "a/b" } });
    expect(create).toBeDisabled();
    expect(screen.getByText(/1-64 characters/)).toBeInTheDocument();
    // Over the cap: disabled too.
    fireEvent.change(input, { target: { value: "x".repeat(65) } });
    expect(create).toBeDisabled();
    // A trailing dot: disabled (dot-only names resolve to an ancestor, and
    // Win32 strips the dot at create time); an interior dot stays legal.
    fireEvent.change(input, { target: { value: "report." } });
    expect(create).toBeDisabled();
    fireEvent.change(input, { target: { value: "my.report" } });
    expect(create).toBeEnabled();
    // A legal name enables; cancel closes the modal with nothing invoked.
    fireEvent.change(input, { target: { value: "My Analysis" } });
    expect(create).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(
        screen.queryByPlaceholderText("Workspace name"),
      ).not.toBeInTheDocument(),
    );
    expect(createWorkspace).not.toHaveBeenCalled();
  });

  it("creating from the modal mints immediately and seats the reply as the pending selection", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
    ], degraded: false });
    vi.mocked(createWorkspace).mockResolvedValue({
      path: "/w/my-analysis",
      label: "my-analysis",
      explicit: true,
      exists: true,
    });
    const onChange = vi.fn();
    renderPicker(null, onChange);
    openPopover();
    fireEvent.click(
      await screen.findByRole("button", { name: "New workspace" }),
    );
    const input = await screen.findByPlaceholderText("Workspace name");
    fireEvent.change(input, { target: { value: "  my-analysis " } });
    // Enter rides the form's submit path -- the modal's commit gesture.
    fireEvent.submit(input.closest("form")!);
    await waitFor(() =>
      expect(onChange).toHaveBeenCalledWith({
        path: "/w/my-analysis",
        label: "my-analysis",
        explicit: true,
        exists: true,
      }),
    );
    // The trimmed spelling crosses IPC; the modal closes on the commit.
    expect(createWorkspace).toHaveBeenCalledWith("my-analysis");
    await waitFor(() =>
      expect(
        screen.queryByPlaceholderText("Workspace name"),
      ).not.toBeInTheDocument(),
    );
  });

  it("a backend refusal surfaces inline and keeps the modal open", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/alpha", label: "alpha", explicit: true, exists: true },
    ], degraded: false });
    vi.mocked(createWorkspace).mockRejectedValueOnce(
      new Error("workspace name contains a path-illegal character"),
    );
    const onChange = vi.fn();
    renderPicker(null, onChange);
    openPopover();
    fireEvent.click(
      await screen.findByRole("button", { name: "New workspace" }),
    );
    fireEvent.change(await screen.findByPlaceholderText("Workspace name"), {
      target: { value: "valid" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create" }));
    expect(
      await screen.findByText(
        "workspace name contains a path-illegal character",
      ),
    ).toBeInTheDocument();
    // The modal stays open for a retry; nothing was committed.
    expect(screen.getByRole("button", { name: "Create" })).toBeInTheDocument();
    expect(onChange).not.toHaveBeenCalled();
  });
});
