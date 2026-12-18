import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { IntlProvider } from "react-intl";
import {
  createContext,
  useContext,
  type ComponentProps,
  type ReactElement,
  type ReactNode,
} from "react";
import { SessionSidebar } from "../SessionSidebar";
import { CloseRunningSessionDialog, DeleteSessionDialog } from "../SessionDialogs";
import type { OpenSession } from "../sidebarModel";
import type { SessionMetadata } from "../../types/session";
import type { ProviderConfig } from "../../types/provider";
import { TooltipProvider } from "@/components/ui/tooltip";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

// The sidebar's workspace section queries the registry listing (issue
// #1392) and its menu fires the rename/remove/create IPCs; the shell tests
// are display-contract tests, so the listing is an empty registry and the
// mutations resolve unless a test overrides them. The footer's UpdateIndicator
// drags the update-chain imports (check + install) through this mock too.
vi.mock("../../api", () => ({
  listWorkspaces: vi.fn().mockResolvedValue({ workspaces: [], degraded: false }),
  renameWorkspace: vi.fn().mockResolvedValue(undefined),
  removeWorkspace: vi.fn().mockResolvedValue(undefined),
  createWorkspace: vi.fn().mockResolvedValue(undefined),
  registerWorkspaceDirectory: vi.fn().mockResolvedValue(undefined),
  checkForUpdates: vi.fn(),
  installUpdate: vi.fn(),
  listLiveSessions: vi.fn().mockResolvedValue([]),
  onUpdateDownloadProgress: vi.fn(async () => vi.fn()),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn().mockResolvedValue(null),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({
  openPath: vi.fn().mockResolvedValue(undefined),
}));
import { open } from "@tauri-apps/plugin-dialog";
import { openPath } from "@tauri-apps/plugin-opener";
import {
  createWorkspace,
  listWorkspaces,
  registerWorkspaceDirectory,
  removeWorkspace,
  renameWorkspace,
} from "../../api";
import { SIDEBAR_EXPANSION_KEY } from "../sidebarExpansion";
import { updateKeys } from "../queryKeys";

// Radix DropdownMenu's pointer-event handling recurses under jsdom (the
// SessionHeaderMenu suite's known limitation), so the dropdown-menu module is
// mocked as a simple controlled shape: the trigger is a plain <button> and the
// content always renders inline. The row-menu tests verify SessionSidebar's
// LOGIC -- which items per row state, which callbacks, which dialog state --
// not Radix's portal/focus-trap internals. The content's onCloseAutoFocus is
// captured where tests can fire it (the mocked shape has no close machinery
// of its own).
const menuClose = vi.hoisted(() => ({
  current: null as null | ((e: { preventDefault: () => void }) => void),
}));
vi.mock("@/components/ui/dropdown-menu", () => {
  // The root's open intent rides context so the trigger can mirror Radix's
  // contract (a trigger click fires onOpenChange(true)) without an open
  // state machine -- the menu tests that care wire their assertions to it.
  const MenuOpenCtx = createContext<{
    onOpenChange?: (open: boolean) => void;
  }>({});
  function DropdownMenu({
    children,
    onOpenChange,
  }: {
    children: ReactNode;
    onOpenChange?: (open: boolean) => void;
  }) {
    return (
      <MenuOpenCtx.Provider value={{ onOpenChange }}>
        <div data-testid="dropdown-menu-root">{children}</div>
      </MenuOpenCtx.Provider>
    );
  }
  function DropdownMenuTrigger({
    children,
    onClick,
    ...rest
  }: ComponentProps<"button"> & { children: ReactNode }) {
    const { onOpenChange } = useContext(MenuOpenCtx);
    return (
      <button
        type="button"
        onClick={(e) => {
          onClick?.(e);
          onOpenChange?.(true);
        }}
        {...rest}
      >
        {children}
      </button>
    );
  }
  function DropdownMenuContent({
    children,
    onCloseAutoFocus,
  }: {
    children: ReactNode;
    onCloseAutoFocus?: (e: { preventDefault: () => void }) => void;
  }) {
    menuClose.current = onCloseAutoFocus ?? null;
    return (
      <div role="menu">
        {children}
      </div>
    );
  }
  function DropdownMenuItem({
    children,
    onSelect,
    variant,
  }: {
    children: ReactNode;
    onSelect?: () => void;
    variant?: "default" | "destructive";
  }) {
    return (
      <div
        role="menuitem"
        data-variant={variant ?? "default"}
        onClick={onSelect}
        style={{ cursor: "pointer" }}
      >
        {children}
      </div>
    );
  }
  function DropdownMenuSeparator() {
    return <div role="separator" />;
  }
  return {
    DropdownMenu,
    DropdownMenuTrigger,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuSeparator,
  };
});

// Shell-skeleton tests assert className contracts, not chrome. An empty English
// provider + onError keeps the render quiet (missing-message warnings are
// expected -- the catalog is intentionally empty). Named renderShell (not
// renderSettings) to avoid a cross-domain name clash with the settings
// domain's renderSettings helper. TooltipProvider mirrors the App ancestor
// (the connection footer's dual-state gear carries a Tooltip, issue #282).
// The full provider stack, shared by renderShell AND the rerender calls:
// RTL's rerender replaces the WHOLE tree, so the wrappers (the QueryClient
// included -- the workspace listing query reads it, issue #1392) must ride
// along. A fresh client per tree keeps the query cache test-local.
function shellTree(ui: ReactElement) {
  return (
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <TooltipProvider>
        <IntlProvider locale="en" messages={{}} onError={() => {}}>{ui}</IntlProvider>
      </TooltipProvider>
    </QueryClientProvider>
  );
}

function renderShell(ui: ReactElement) {
  return render(shellTree(ui));
}

// Two never-saved open sessions: the active one carries .active.open; the other
// carries .open:not(.active). Both land at the top of the Recent list
// (buildSidebarModel stamps `now` for unsaved sessions).
function twoOpenSessions(): OpenSession[] {
  return [
    { sid: "sess-active", name: "Active", path: "/sessions/sess-active/recipe.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    { sid: "sess-bg", name: "Background", path: "/sessions/sess-bg/recipe.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
  ];
}

describe("SessionSidebar shell-skeleton visuals (ADR-0067, issue #171)", () => {
  it("session-entry.active lifts bg-accent + text-accent-foreground + aria-current (ADR-0093, issue #511)", () => {
    const { container } = renderShell(
      <SessionSidebar
        collapsed={false}
        sessions={[]}
        sessionsLoaded={true}
        openSessions={twoOpenSessions()}
        activeSessionId="sess-active"
        disabled={false}
        loadError={null}
        onNew={() => {}}
        onNewInWorkspace={() => {}}
        onActivate={() => {}}
        onOpenPersisted={() => {}}
        archivedSessions={[]}
        showArchived={false}
        onToggleArchived={() => {}}
        onSetPinned={() => {}}
        onArchive={() => {}}
        onDelete={() => {}}
        onRename={() => {}}
        onClose={() => {}}
        onOpenSearch={() => {}}
        provider={null}
        onOpenSettings={() => {}}
      />,
    );
    const activeLi = container.querySelector(".session-entry.active");
    expect(activeLi).not.toBeNull();
    expect(activeLi?.className.split(/\s+/)).toContain("bg-accent");
    const active = container.querySelector(".session-entry.active .session-entry-main");
    expect(active).not.toBeNull();
    const classes = active?.className.split(/\s+/);
    expect(classes).toContain("text-accent-foreground");
    // ADR-0093 (issue #511): the inset shadow left bar is retired — active
    // state is expressed solely via the accent background.
    expect(classes).not.toContain("shadow-[inset_2px_0_var(--primary)]");
    expect(classes).not.toContain("bg-primary");
    // The tint is decorative; aria-current is the active row's AT signal.
    expect(active).toHaveAttribute("aria-current", "true");
  });

  it("session-entry.open:not(.active) carries no inset bar and no accent tint (ADR-0093, issue #511)", () => {
    const { container } = renderShell(
      <SessionSidebar
        collapsed={false}
        sessions={[]}
        sessionsLoaded={true}
        openSessions={twoOpenSessions()}
        activeSessionId="sess-active"
        disabled={false}
        loadError={null}
        onNew={() => {}}
        onNewInWorkspace={() => {}}
        onActivate={() => {}}
        onOpenPersisted={() => {}}
        archivedSessions={[]}
        showArchived={false}
        onToggleArchived={() => {}}
        onSetPinned={() => {}}
        onArchive={() => {}}
        onDelete={() => {}}
        onRename={() => {}}
        onClose={() => {}}
        onOpenSearch={() => {}}
        provider={null}
        onOpenSettings={() => {}}
      />,
    );
    const bg = container.querySelector(".session-entry.open:not(.active) .session-entry-main");
    expect(bg).not.toBeNull();
    const classes = bg?.className.split(/\s+/);
    // ADR-0093 (issue #511): no inset shadow on any row — active-only tint.
    expect(classes).not.toContain("shadow-[inset_2px_0_var(--primary)]");
    expect(classes).not.toContain("bg-accent");
    expect(classes).not.toContain("text-accent-foreground");
    // Only the active row carries aria-current.
    expect(bg).not.toHaveAttribute("aria-current");
  });

  it("session-entry-main renders a primary status dot for open sessions (ADR-0093, issue #511)", () => {
    const { container } = renderShell(
      <SessionSidebar
        collapsed={false}
        sessions={[]}
        sessionsLoaded={true}
        openSessions={twoOpenSessions()}
        activeSessionId="sess-active"
        disabled={false}
        loadError={null}
        onNew={() => {}}
        onNewInWorkspace={() => {}}
        onActivate={() => {}}
        onOpenPersisted={() => {}}
        archivedSessions={[]}
        showArchived={false}
        onToggleArchived={() => {}}
        onSetPinned={() => {}}
        onArchive={() => {}}
        onDelete={() => {}}
        onRename={() => {}}
        onClose={() => {}}
        onOpenSearch={() => {}}
        provider={null}
        onOpenSettings={() => {}}
      />,
    );
    const rows = container.querySelectorAll(".session-entry-main");
    expect(rows.length).toBe(2);
    // Both open sessions carry a primary-colored status dot on the right edge;
    // no MessageSquare icon anymore.
    rows.forEach((row) => {
      const dot = row.querySelector(".sidebar-status-dot");
      expect(dot).not.toBeNull();
      expect(dot?.className.split(/\s+/)).toContain("bg-primary");
      expect(dot).toHaveAttribute("aria-hidden", "true");
      // No lucide icon remains.
      expect(row.querySelector("svg.lucide-message-square")).toBeNull();
    });
  });

  it("session-entry-main has no status dot for a not-open persisted entry (ADR-0093, issue #511)", () => {
    const persisted: SessionMetadata = {
      recipe_path: "/x/closed.json",
      display_name: "Closed",
      last_modified_at: Date.now(),
      source_summary: { first_source_name: null, source_count: 0 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace: null,
    };
    const { container } = renderShell(
      <SessionSidebar
        collapsed={false}
        sessions={[persisted]}
        sessionsLoaded={true}
        openSessions={[]}
        activeSessionId={null}
        disabled={false}
        loadError={null}
        onNew={() => {}}
        onNewInWorkspace={() => {}}
        onActivate={() => {}}
        onOpenPersisted={() => {}}
        archivedSessions={[]}
        showArchived={false}
        onToggleArchived={() => {}}
        onSetPinned={() => {}}
        onArchive={() => {}}
        onDelete={() => {}}
        onRename={() => {}}
        onClose={() => {}}
        onOpenSearch={() => {}}
        provider={null}
        onOpenSettings={() => {}}
      />,
    );
    // A not-open row has no status dot (ADR-0093: dot only when open).
    expect(container.querySelector(".sidebar-status-dot")).toBeNull();
  });

  it("session-entry-main keeps appearance-none reset + hover:bg-transit + rounded-md on the default row", () => {
    const persisted: SessionMetadata = {
      recipe_path: "/x/default.json",
      display_name: "Default",
      last_modified_at: Date.now(),
      source_summary: { first_source_name: null, source_count: 0 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace: null,
    };
    const { container } = renderShell(
      <SessionSidebar
        collapsed={false}
        sessions={[persisted]}
        sessionsLoaded={true}
        openSessions={[]}
        activeSessionId={null}
        disabled={false}
        loadError={null}
        onNew={() => {}}
        onNewInWorkspace={() => {}}
        onActivate={() => {}}
        onOpenPersisted={() => {}}
        archivedSessions={[]}
        showArchived={false}
        onToggleArchived={() => {}}
        onSetPinned={() => {}}
        onArchive={() => {}}
        onDelete={() => {}}
        onRename={() => {}}
        onClose={() => {}}
        onOpenSearch={() => {}}
        provider={null}
        onOpenSettings={() => {}}
      />,
    );
    const row = container.querySelector(".session-entry");
    expect(row?.className.split(/\s+/)).toContain("hover:bg-transit");
    expect(row?.className.split(/\s+/)).toContain("rounded-md");
    const main = container.querySelector(".session-entry-main");
    expect(main).not.toBeNull();
    const classes = main?.className.split(/\s+/);
    expect(classes).toContain("appearance-none");
    // The row li owns the hover background + radius (the absolute action
    // pill intercepts the pointer over the row tail); the main button keeps
    // only the reset + busy gating.
    expect(classes).not.toContain("hover:bg-transit");
    expect(classes).not.toContain("rounded-md");
    expect(classes).toContain("disabled:opacity-50");
    expect(classes).toContain("disabled:cursor-progress");
    // Default row is not open and not active — no accent tint, no inset bar
    // (ADR-0093 retired inset bars entirely).
    expect(classes).not.toContain("bg-primary");
    expect(classes).not.toContain("bg-accent");
    expect(classes).not.toContain("shadow-[inset_2px_0_var(--primary)]");
    // No title attribute (ADR-0093 retired the native tooltip).
    expect(main).not.toHaveAttribute("title");
  });

  // ADR-0093 (issue #511): the session-menu popover + danger item tests are
  // retired — the ⋯ context menu moved to .session-header (slice 2, #512).

  // ADR-0072 (issue #250): brand title row (product name left + circular
  // search magnifier right) replaces the ADR-0060 full-width solid teal New
  // button; the New button itself de-surfaced to ghost in the transit-shell
  // calibration (the bg-secondary fill sat same-value on the muted rail).
  // ADR-0072 (issue #252) wires the magnifier to the Ctrl/⌘+K modal.
  it("sidebar-brand-row shows TOPTOPDuck brand + circular search button that opens the modal on click (ADR-0072, issue #250/#252)", () => {
    const onOpenSearch = vi.fn();
    const { container } = renderShell(
      <SessionSidebar
        collapsed={false}
        sessions={[]}
        sessionsLoaded={true}
        openSessions={[]}
        activeSessionId={null}
        disabled={false}
        loadError={null}
        onNew={() => {}}
        onNewInWorkspace={() => {}}
        onActivate={() => {}}
        onOpenPersisted={() => {}}
        archivedSessions={[]}
        showArchived={false}
        onToggleArchived={() => {}}
        onSetPinned={() => {}}
        onArchive={() => {}}
        onDelete={() => {}}
        onRename={() => {}}
        onClose={() => {}}
        onOpenSearch={onOpenSearch}
        provider={null}
        onOpenSettings={() => {}}
      />,
    );
    const brandRow = container.querySelector(".sidebar-brand-row");
    expect(brandRow).not.toBeNull();
    // Brand name on the left (FormattedMessage -> TOPTOPDuck).
    const brand = brandRow?.querySelector(".sidebar-brand");
    expect(brand).not.toBeNull();
    expect(brand).toHaveTextContent("TOPTOPDuck");
    // Circular search button on the right; enabled (modal is wired). Clicking
    // fires onOpenSearch -- the same shell-owned open state the global Ctrl/⌘+K
    // keydown routes to (ADR-0072).
    const searchBtn = brandRow?.querySelector(".sidebar-search-button");
    expect(searchBtn).not.toBeNull();
    expect(searchBtn?.tagName).toBe("BUTTON");
    expect(searchBtn).not.toBeDisabled();
    expect(searchBtn?.className.split(/\s+/)).toContain("rounded-full");
    fireEvent.click(searchBtn as HTMLButtonElement);
    expect(onOpenSearch).toHaveBeenCalledOnce();
    const searchIcon = searchBtn?.querySelector("svg");
    expect(searchIcon).not.toBeNull();
    expect(searchIcon).toHaveClass("lucide-search");
    expect(searchIcon).toHaveAttribute("aria-hidden", "true");
  });

  it("sidebar-search-button is disabled when the shell is busy (issue #250)", () => {
    // busy shell -> disabled propagates to the search button (parity with the
    // New button / context-menu): the modal must not open
    // mid-resume / mid-save.
    const onOpenSearch = vi.fn();
    const { container } = renderShell(
      <SessionSidebar
        collapsed={false}
        sessions={[]}
        sessionsLoaded={true}
        openSessions={[]}
        activeSessionId={null}
        disabled={true}
        loadError={null}
        onNew={() => {}}
        onNewInWorkspace={() => {}}
        onActivate={() => {}}
        onOpenPersisted={() => {}}
        archivedSessions={[]}
        showArchived={false}
        onToggleArchived={() => {}}
        onSetPinned={() => {}}
        onArchive={() => {}}
        onDelete={() => {}}
        onRename={() => {}}
        onClose={() => {}}
        onOpenSearch={onOpenSearch}
        provider={null}
        onOpenSettings={() => {}}
      />,
    );
    const searchBtn = container.querySelector(".sidebar-search-button") as HTMLButtonElement;
    expect(searchBtn).toBeDisabled();
    fireEvent.click(searchBtn);
    expect(onOpenSearch).not.toHaveBeenCalled();
  });

  it("sidebar-new-button is a surface-less ghost SquarePen with the transit hover, not solid primary (ADR-0072, issue #250)", () => {
    const { container } = renderShell(
      <SessionSidebar
        collapsed={false}
        sessions={[]}
        sessionsLoaded={true}
        openSessions={[]}
        activeSessionId={null}
        disabled={false}
        loadError={null}
        onNew={() => {}}
        onNewInWorkspace={() => {}}
        onActivate={() => {}}
        onOpenPersisted={() => {}}
        archivedSessions={[]}
        showArchived={false}
        onToggleArchived={() => {}}
        onSetPinned={() => {}}
        onArchive={() => {}}
        onDelete={() => {}}
        onRename={() => {}}
        onClose={() => {}}
        onOpenSearch={() => {}}
        provider={null}
        onOpenSettings={() => {}}
      />,
    );
    const newBtn = container.querySelector(".sidebar-new-button");
    expect(newBtn).not.toBeNull();
    const classes = newBtn?.className.split(/\s+/);
    // ADR-0072 retires the ADR-0060 solid primary look; the surface-less
    // ghost form (no resting fill -- it sat same-value on the muted rail
    // anyway) + the shared transit hover band.
    expect(classes).not.toContain("bg-secondary");
    expect(classes).toContain("hover:bg-transit");
    expect(classes).not.toContain("bg-primary");
    expect(classes).not.toContain("text-primary-foreground");
    expect(classes).not.toContain("border-primary");
    // SquarePen leading icon + the "New session" label text.
    const icon = newBtn?.querySelector("svg");
    expect(icon).not.toBeNull();
    expect(icon).toHaveClass("lucide-square-pen");
    expect(icon).toHaveAttribute("aria-hidden", "true");
    expect(newBtn).toHaveTextContent("New session");
  });
});

describe("SessionSidebar settings footer (issue #282)", () => {
  // The sidebar footer carries a single settings gear (the connection row was
  // removed from both views). The gear stays absent until app-config resolves.
  const footerProvider: ProviderConfig = {
    profiles: [
      {
        id: "default",
        display_name: "Anthropic",
        protocol: "anthropic",
        base_url: "https://api.anthropic.com",
        model: "claude-sonnet",
      },
    ],
    active_profile: "default",
  };

  function renderWithFooter({
    provider = footerProvider,
    onOpenSettings = vi.fn(),
  }: {
    provider?: ProviderConfig | null;
    onOpenSettings?: () => void;
  } = {}) {
    const result = renderShell(
      <SessionSidebar
        collapsed={false}
        sessions={[]}
        sessionsLoaded={true}
        openSessions={[]}
        activeSessionId={null}
        disabled={false}
        loadError={null}
        onNew={() => {}}
        onNewInWorkspace={() => {}}
        onActivate={() => {}}
        onOpenPersisted={() => {}}
        archivedSessions={[]}
        showArchived={false}
        onToggleArchived={() => {}}
        onSetPinned={() => {}}
        onArchive={() => {}}
        onDelete={() => {}}
        onRename={() => {}}
        onClose={() => {}}
        onOpenSearch={() => {}}
        provider={provider}
        onOpenSettings={onOpenSettings}
      />,
    );
    return { ...result, onOpenSettings };
  }

  it("renders the settings gear with the correct accessible name + icon", () => {
    renderWithFooter();
    const gear = screen.getByRole("button", { name: "Settings" });
    const icon = gear.querySelector("svg");
    expect(icon).not.toBeNull();
    expect(icon).toHaveClass("lucide-settings");
  });

  it("opens settings on gear click", () => {
    const { onOpenSettings } = renderWithFooter();
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(onOpenSettings).toHaveBeenCalledOnce();
  });

  it("stays absent until app-config resolves (provider null; C1 render-when-ready)", () => {
    // The retired topbar gear carried a settingsDisabled gate; the footer
    // replaces it with absence -- no settings entry exists to open the
    // white-screen state (settings-mode shell + unmounted SettingsView) while
    // appConfig is null.
    const { container } = renderWithFooter({ provider: null });
    expect(container.querySelector(".sidebar-footer")).toBeNull();
    expect(screen.queryByRole("button", { name: "Settings" })).toBeNull();
  });

  it("mounts the update indicator in the footer once an update is known (#1509)", () => {
    // The mount-point pin: the indicator (and with it the startup auto-check
    // it exclusively owns) lives in the sidebar footer beside the gear --
    // removing the mount reddens here, not silently in production.
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    queryClient.setQueryData(updateKeys.check(), {
      version: "0.6.0",
      notes: null,
      currentVersion: "0.4.0",
    });
    render(
      <QueryClientProvider client={queryClient}>
        <TooltipProvider>
          <IntlProvider locale="en" messages={{}} onError={() => {}}>
            <SessionSidebar
              collapsed={false}
              sessions={[]}
              sessionsLoaded={true}
              openSessions={[]}
              activeSessionId={null}
              disabled={false}
              loadError={null}
              onNew={() => {}}
              onNewInWorkspace={() => {}}
              onActivate={() => {}}
              onOpenPersisted={() => {}}
              archivedSessions={[]}
              showArchived={false}
              onToggleArchived={() => {}}
              onSetPinned={() => {}}
              onArchive={() => {}}
              onDelete={() => {}}
              onRename={() => {}}
              onClose={() => {}}
              onOpenSearch={() => {}}
              provider={footerProvider}
              onOpenSettings={() => {}}
            />
          </IntlProvider>
        </TooltipProvider>
      </QueryClientProvider>,
    );
    expect(
      screen.getByRole("button", { name: "New version 0.6.0 available" }),
    ).toBeInTheDocument();
  });
});

describe("SessionSidebar pending-approval coloring (ADR-0083, issue #297)", () => {
  function baseProps() {
    return {
      collapsed: false,
      sessions: [] as SessionMetadata[],
      sessionsLoaded: true,
      openSessions: twoOpenSessions(),
      activeSessionId: "sess-active",
      disabled: false,
      loadError: null,
      onNew: () => {},
      onNewInWorkspace: () => {},
      onActivate: () => {},
      onOpenPersisted: () => {},
      archivedSessions: [],
      showArchived: false,
      onToggleArchived: () => {},
      onSetPinned: () => {},
      onArchive: () => {},
      onDelete: () => {},
      onRename: () => {},
      onClose: () => {},
      onOpenSearch: () => {},
      provider: null,
      onOpenSettings: () => {},
    };
  }

  it("tints the entry of a session with an unanswered approval (warning dot + sr-only + data hook)", () => {
    const { container } = renderShell(
      <SessionSidebar
        {...baseProps()}
        pendingApprovalSids={new Set(["sess-bg"])}
      />,
    );
    const entry = container.querySelector(".session-entry[data-pending-approval=\"true\"]");
    expect(entry).not.toBeNull();
    expect(entry?.className.split(/\s+/)).toContain("pending-approval");
    // The background session's row -- not the active one -- carries the mark.
    expect(entry?.querySelector(".session-name")?.textContent).toContain("Background");
    // ADR-0093 (issue #511): the status dot flips to warning color (was a
    // separate inline dot + inset bar; both replaced by the status dot).
    const dot = entry?.querySelector(".sidebar-status-dot");
    expect(dot).not.toBeNull();
    expect(dot?.className.split(/\s+/)).toContain("bg-warning");
    // The sr-only pending-approval text stays for assistive tech.
    expect(entry?.querySelector(".sr-only")?.textContent).toContain("awaiting approval");
    // No inset shadow on any row (ADR-0093 retired bars).
    const main = entry?.querySelector(".session-entry-main");
    expect(main?.className.split(/\s+/)).not.toContain("shadow-[inset_2px_0_var(--warning)]");
    // The active session has no pending approval: no mark on its row.
    expect(container.querySelector(".session-entry.active[data-pending-approval]")).toBeNull();
  });

  it("leaves every row unmarked when no session has a pending approval (default)", () => {
    const { container } = renderShell(<SessionSidebar {...baseProps()} />);
    expect(container.querySelector("[data-pending-approval]")).toBeNull();
    expect(container.querySelector(".bg-warning")).toBeNull();
  });
});

describe("SessionSidebar turn-failed coloring (issue #1005)", () => {
  function baseProps() {
    return {
      collapsed: false,
      sessions: [] as SessionMetadata[],
      sessionsLoaded: true,
      openSessions: twoOpenSessions(),
      activeSessionId: "sess-active",
      disabled: false,
      loadError: null,
      onNew: () => {},
      onNewInWorkspace: () => {},
      onActivate: () => {},
      onOpenPersisted: () => {},
      archivedSessions: [],
      showArchived: false,
      onToggleArchived: () => {},
      onSetPinned: () => {},
      onArchive: () => {},
      onDelete: () => {},
      onRename: () => {},
      onClose: () => {},
      onOpenSearch: () => {},
      provider: null,
      onOpenSettings: () => {},
    };
  }

  it("marks the entry of a session whose latest turn failed (destructive dot + sr-only + data hook)", () => {
    const { container } = renderShell(
      <SessionSidebar {...baseProps()} turnFailedSids={new Set(["sess-bg"])} />,
    );
    const entry = container.querySelector(".session-entry[data-turn-failed=\"true\"]");
    expect(entry).not.toBeNull();
    expect(entry?.className.split(/\s+/)).toContain("turn-failed");
    // The background session's row -- not the active one -- carries the mark.
    expect(entry?.querySelector(".session-name")?.textContent).toContain("Background");
    const dot = entry?.querySelector(".sidebar-status-dot");
    expect(dot?.className.split(/\s+/)).toContain("bg-destructive");
    // The sr-only failure text stays for assistive tech.
    expect(entry?.querySelector(".sr-only")?.textContent).toContain("last turn failed");
    // This set does not name the active session, so its row stays unmarked.
    expect(container.querySelector(".session-entry.active[data-turn-failed]")).toBeNull();
  });

  it("does not exempt the active row: a failed active session lights like any other", () => {
    const { container } = renderShell(
      <SessionSidebar {...baseProps()} turnFailedSids={new Set(["sess-active"])} />,
    );
    expect(
      container.querySelector(".session-entry.active[data-turn-failed=\"true\"]"),
    ).not.toBeNull();
  });

  it("gives the approval tint priority (classes coexist; the dot + label take the highest)", () => {
    const { container } = renderShell(
      <SessionSidebar
        {...baseProps()}
        pendingApprovalSids={new Set(["sess-bg"])}
        turnFailedSids={new Set(["sess-bg"])}
      />,
    );
    const entry = container.querySelector(".session-entry[data-turn-failed=\"true\"]");
    expect(entry).not.toBeNull();
    // Both state classes ride the row -- they are not mutually exclusive.
    const classes = entry?.className.split(/\s+/);
    expect(classes).toContain("pending-approval");
    expect(classes).toContain("turn-failed");
    // The dot + sr-only label take the higher-priority approval state.
    const dot = entry?.querySelector(".sidebar-status-dot");
    expect(dot?.className.split(/\s+/)).toContain("bg-warning");
    expect(dot?.className.split(/\s+/)).not.toContain("bg-destructive");
    expect(entry?.querySelector(".sr-only")?.textContent).toContain("awaiting approval");
  });

  it("leaves every row unmarked when no session's latest turn failed (default)", () => {
    const { container } = renderShell(<SessionSidebar {...baseProps()} />);
    expect(container.querySelector("[data-turn-failed]")).toBeNull();
    expect(container.querySelector(".bg-destructive")).toBeNull();
  });

  it("clears all three marks together once the latest turn settles non-Failed", () => {
    // The full state flip in one row: class + dot + sr-only label + data
    // hook all ride the same prop, so the extinguish is one render away.
    const view = renderShell(
      <SessionSidebar {...baseProps()} turnFailedSids={new Set(["sess-bg"])} />,
    );
    expect(view.container.querySelector(".session-entry[data-turn-failed]")).not.toBeNull();
    view.rerender(shellTree(<SessionSidebar {...baseProps()} />));
    expect(view.container.querySelector("[data-turn-failed]")).toBeNull();
    expect(view.container.querySelector(".turn-failed")).toBeNull();
    expect(view.container.querySelector(".bg-destructive")).toBeNull();
    expect(view.container.querySelector(".sr-only")).toBeNull();
  });
});

// The running-turn state (issue #1629): same row-state posture as the failure
// set above, one priority slot lower than the approval tint.
describe("SessionSidebar running-turn state (issue #1629)", () => {
  function baseProps() {
    return {
      collapsed: false,
      sessions: [] as SessionMetadata[],
      sessionsLoaded: true,
      openSessions: twoOpenSessions(),
      activeSessionId: "sess-active",
      disabled: false,
      loadError: null,
      onNew: () => {},
      onNewInWorkspace: () => {},
      onActivate: () => {},
      onOpenPersisted: () => {},
      archivedSessions: [],
      showArchived: false,
      onToggleArchived: () => {},
      onSetPinned: () => {},
      onArchive: () => {},
      onDelete: () => {},
      onRename: () => {},
      onClose: () => {},
      onOpenSearch: () => {},
      provider: null,
      onOpenSettings: () => {},
    };
  }

  it("marks the entry of a session with a turn in flight (breathing dot + sr-only + data hook)", () => {
    const { container } = renderShell(
      <SessionSidebar {...baseProps()} runningSids={new Set(["sess-bg"])} />,
    );
    const entry = container.querySelector(".session-entry[data-turn-running=\"true\"]");
    expect(entry).not.toBeNull();
    expect(entry?.className.split(/\s+/)).toContain("turn-running");
    expect(entry?.querySelector(".session-name")?.textContent).toContain("Background");
    const dot = entry?.querySelector(".sidebar-status-dot");
    expect(dot?.className.split(/\s+/)).toContain("sidebar-running-dot");
    expect(dot?.className.split(/\s+/)).toContain("bg-primary");
    expect(entry?.querySelector(".sr-only")?.textContent).toContain("running");
    expect(container.querySelector(".session-entry.active[data-turn-running]")).toBeNull();
  });

  it("gives the approval tint priority over running (dot + label take the highest)", () => {
    const { container } = renderShell(
      <SessionSidebar
        {...baseProps()}
        pendingApprovalSids={new Set(["sess-bg"])}
        runningSids={new Set(["sess-bg"])}
      />,
    );
    const entry = container.querySelector(".session-entry[data-turn-running=\"true\"]");
    expect(entry).not.toBeNull();
    const dot = entry?.querySelector(".sidebar-status-dot");
    expect(dot?.className.split(/\s+/)).toContain("bg-warning");
    expect(dot?.className.split(/\s+/)).not.toContain("sidebar-running-dot");
    expect(entry?.querySelector(".sr-only")?.textContent).toContain("awaiting approval");
  });

  it("gives running priority over the failed terminal state when both hold", () => {
    const { container } = renderShell(
      <SessionSidebar
        {...baseProps()}
        turnFailedSids={new Set(["sess-bg"])}
        runningSids={new Set(["sess-bg"])}
      />,
    );
    const entry = container.querySelector(".session-entry[data-turn-running=\"true\"]");
    expect(entry).not.toBeNull();
    const dot = entry?.querySelector(".sidebar-status-dot");
    expect(dot?.className.split(/\s+/)).toContain("sidebar-running-dot");
    expect(dot?.className.split(/\s+/)).not.toContain("bg-destructive");
    expect(entry?.querySelector(".sr-only")?.textContent).toContain("running");
  });

  it("extinguishes the running mark when the set drops the sid", () => {
    const view = renderShell(
      <SessionSidebar {...baseProps()} runningSids={new Set(["sess-bg"])} />,
    );
    expect(view.container.querySelector(".session-entry[data-turn-running]")).not.toBeNull();
    view.rerender(shellTree(<SessionSidebar {...baseProps()} />));
    expect(view.container.querySelector("[data-turn-running]")).toBeNull();
    expect(view.container.querySelector(".turn-running")).toBeNull();
    expect(view.container.querySelector(".sidebar-running-dot")).toBeNull();
  });

  it("leaves every row unmarked when no session is running (default)", () => {
    const { container } = renderShell(<SessionSidebar {...baseProps()} />);
    // Would-render baseline first: the absence assertions below only mean
    // something if the rows themselves rendered.
    expect(
      container.querySelectorAll(".session-entry").length,
    ).toBeGreaterThan(0);
    expect(container.querySelector("[data-turn-running]")).toBeNull();
    expect(container.querySelector(".sidebar-running-dot")).toBeNull();
  });

  it("forwards turnRunning down the row menu to the delete dialog's running body (issue #1629)", async () => {
    const { container } = renderShell(
      <SessionSidebar {...baseProps()} runningSids={new Set(["sess-bg"])} />,
    );
    // The running row's own menu lands the running variant -- the full
    // renderRows -> RowActionsMenu -> DeleteSessionDialog chain, not just the
    // dialog in isolation.
    const runningRow = container.querySelector(
      ".session-entry[data-turn-running=\"true\"]",
    );
    expect(runningRow).not.toBeNull();
    fireEvent.click(
      within(runningRow as HTMLElement).getByRole("menuitem", {
        name: /^Delete$/,
      }),
    );
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog.textContent).toContain("still working");
  });
});

describe("SessionSidebar hover card content (ADR-0093, issue #513)", () => {
  // Radix HoverCard opens on pointerEnter / focus after openDelay (300 ms). The
  // content renders inside a Radix Portal (document.body); React context
  // (IntlProvider) is preserved, so FormattedMessage + useIntl resolve to the
  // English defaultMessage (the test's IntlProvider carries an empty catalog).
  // Fake timers advance the 300 ms openDelay deterministically.

  afterEach(() => {
    vi.useRealTimers();
  });

  function sidebarProps(overrides: Partial<React.ComponentProps<typeof SessionSidebar>> = {}) {
    return {
      collapsed: false,
      sessions: [] as SessionMetadata[],
      sessionsLoaded: true,
      openSessions: [] as OpenSession[],
      activeSessionId: null,
      disabled: false,
      loadError: null,
      onNew: () => {},
      onNewInWorkspace: () => {},
      onActivate: () => {},
      onOpenPersisted: () => {},
      archivedSessions: [],
      showArchived: false,
      onToggleArchived: () => {},
      onSetPinned: () => {},
      onArchive: () => {},
      onDelete: () => {},
      onRename: () => {},
      onClose: () => {},
      onOpenSearch: () => {},
      provider: null,
      onOpenSettings: () => {},
      ...overrides,
    };
  }

  it("shows source summary when sourceCount > 0", async () => {
    const persisted: SessionMetadata = {
      recipe_path: "/x/sourced.json",
      display_name: "With Sources",
      last_modified_at: Date.now() - 3 * 3600_000,
      source_summary: { first_source_name: "data.csv", source_count: 3 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace: null,
    };
    vi.useFakeTimers();
    const { container } = renderShell(<SessionSidebar {...sidebarProps({ sessions: [persisted] })} />);
    fireEvent.pointerEnter(container.querySelector(".session-entry")!);
    await act(async () => {
      vi.advanceTimersByTime(350);
    });

    // Data source label + the pluralized summary (defaultMessage fallback).
    expect(screen.getByText("Data source")).toBeInTheDocument();
    expect(screen.getByText(/data\.csv/)).toBeInTheDocument();
    expect(screen.getByText(/3 sources/)).toBeInTheDocument();
  });

  it("shows em-dash fallback for data source when sourceCount === 0", async () => {
    const persisted: SessionMetadata = {
      recipe_path: "/x/empty.json",
      display_name: "No Sources",
      last_modified_at: Date.now(),
      source_summary: { first_source_name: null, source_count: 0 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace: null,
    };
    vi.useFakeTimers();
    const { container } = renderShell(<SessionSidebar {...sidebarProps({ sessions: [persisted] })} />);
    fireEvent.pointerEnter(container.querySelector(".session-entry")!);
    await act(async () => {
      vi.advanceTimersByTime(350);
    });

    // Data source value falls back to em-dash (the false arm of the ternary).
    expect(screen.getByText("Data source")).toBeInTheDocument();
    expect(screen.getByText("—")).toBeInTheDocument();
  });

  it("holds the card through the leave grace, cancels the close on card enter, closes on card leave", async () => {
    // Wiring pin (issue #1325): the row's pointerleave runs the 200 ms close
    // grace; a pointer sweeping onto the card itself cancels the pending
    // close (read-only per ADR-0127, but the pointer may rest there to
    // read); leaving the CARD schedules its own close -- the row-leave guard
    // cannot serve that path, the row's leave already ran.
    const persisted: SessionMetadata = {
      recipe_path: "/x/grace.json",
      display_name: "Grace Card",
      last_modified_at: Date.now() - 3 * 3600_000,
      source_summary: { first_source_name: null, source_count: 0 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace: null,
    };
    vi.useFakeTimers();
    const { container } = renderShell(<SessionSidebar {...sidebarProps({ sessions: [persisted] })} />);
    const row = container.querySelector<HTMLElement>(".session-entry")!;
    fireEvent.pointerEnter(row);
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(screen.getByText("Data source")).toBeInTheDocument();
    // Inside the 200 ms grace the card stays up.
    fireEvent.pointerLeave(row);
    await act(async () => {
      vi.advanceTimersByTime(199);
    });
    expect(screen.getByText("Data source")).toBeInTheDocument();
    // Sweeping onto the card cancels the pending close.
    const card = screen.getByText("Data source").closest("[data-state=\"open\"]")!;
    fireEvent.pointerEnter(card);
    await act(async () => {
      vi.advanceTimersByTime(500);
    });
    expect(screen.getByText("Data source")).toBeInTheDocument();
    // Leaving the CARD schedules its own close.
    fireEvent.pointerLeave(card);
    await act(async () => {
      vi.advanceTimersByTime(200);
    });
    expect(screen.queryByText("Data source")).toBeNull();
  });

  it("closes the card when the pointer leaves the whole list (backstop)", async () => {
    // Wiring pin (issue #1325): a pointerleave lost to the pill's
    // pointer-events toggling never reaches the row; the list-level leave is
    // the final backstop.
    const persisted: SessionMetadata = {
      recipe_path: "/x/backstop.json",
      display_name: "Backstop Card",
      last_modified_at: Date.now() - 3 * 3600_000,
      source_summary: { first_source_name: null, source_count: 0 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace: null,
    };
    vi.useFakeTimers();
    const { container } = renderShell(<SessionSidebar {...sidebarProps({ sessions: [persisted] })} />);
    const row = container.querySelector<HTMLElement>(".session-entry")!;
    const list = container.querySelector<HTMLElement>(".session-list")!;
    fireEvent.pointerEnter(row);
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(screen.getByText("Data source")).toBeInTheDocument();
    fireEvent.pointerLeave(list);
    await act(async () => {
      vi.advanceTimersByTime(200);
    });
    expect(screen.queryByText("Data source")).toBeNull();
  });

  it("opening the row menu retires the hover metadata card", async () => {
    // The pointer necessarily dwelt on the row to reach the menu trigger,
    // so the card is necessarily open when the menu opens -- the two
    // row-tail overlays must not stack. The mocked trigger fires the
    // root's onOpenChange(true) (Radix's real contract), and the parent
    // machine answers by dropping the card.
    const persisted: SessionMetadata = {
      recipe_path: "/x/menudismiss.json",
      display_name: "Menu Dismiss",
      last_modified_at: Date.now() - 3 * 3600_000,
      source_summary: { first_source_name: "data.csv", source_count: 1 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace: null,
    };
    vi.useFakeTimers();
    const { container } = renderShell(<SessionSidebar {...sidebarProps({ sessions: [persisted] })} />);
    const row = container.querySelector<HTMLElement>(".session-entry")!;
    fireEvent.pointerEnter(row);
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(screen.getByText("Data source")).toBeInTheDocument();

    fireEvent.click(within(row).getByRole("button", { name: "Row actions" }));
    expect(screen.queryByText("Data source")).not.toBeInTheDocument();
  });

  it("menu-trigger focus never re-opens the card (bridge exclusion)", async () => {
    // Real browsers focus the trigger on click, and Radix re-focuses it on
    // menu close; both bubble to the li, where the HoverCard wiring would
    // re-arm the 300 ms dwell and pop the card back over the open menu.
    // The trigger's own focus is a pill intent and must stop there.
    const persisted: SessionMetadata = {
      recipe_path: "/x/focusgate.json",
      display_name: "Focus Gate",
      last_modified_at: Date.now() - 3 * 3600_000,
      source_summary: { first_source_name: "data.csv", source_count: 1 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace: null,
    };
    vi.useFakeTimers();
    const { container } = renderShell(<SessionSidebar {...sidebarProps({ sessions: [persisted] })} />);
    const row = container.querySelector<HTMLElement>(".session-entry")!;
    fireEvent.pointerEnter(row);
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    const trigger = within(row).getByRole("button", { name: "Row actions" });
    fireEvent.click(trigger);
    expect(screen.queryByText("Data source")).not.toBeInTheDocument();

    // The close-restore (or click) focus lands here: no card may return.
    fireEvent.focus(trigger);
    await act(async () => {
      vi.advanceTimersByTime(400);
    });
    expect(screen.queryByText("Data source")).not.toBeInTheDocument();
  });

  it("pointer-driven menu close strands no focus; keyboard close restores it", () => {
    // The mocked content captures onCloseAutoFocus (no close machinery of
    // its own). The close classification rides usePointerCloseIntent's
    // window-level capture: a pointerdown anywhere before the close marks
    // it pointer-driven -> the close-restore focus is refused; jsdom's
    // synthetic clicks fire no pointerdown, so without one the default
    // (keyboard) restore stands. (The Escape-clears-the-mark leg is pinned
    // by usePointerCloseIntent's own specs -- keydown clears, in either
    // order -- and is not re-pinned here.)
    const persisted: SessionMetadata = {
      recipe_path: "/x/closegate.json",
      display_name: "Close Gate",
      last_modified_at: Date.now(),
      source_summary: { first_source_name: null, source_count: 0 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace: null,
    };
    const { container } = renderShell(
      <SessionSidebar {...sidebarProps({ sessions: [persisted] })} />,
    );
    const trigger = within(
      container.querySelector<HTMLElement>(".session-entry")!,
    ).getByRole("button", { name: "Row actions" });

    // Keyboard close first: jsdom's synthetic click fires no pointerdown
    // -> restore stands.
    fireEvent.click(trigger);
    const preventDefault = vi.fn();
    menuClose.current?.({ preventDefault });
    expect(preventDefault).not.toHaveBeenCalled();

    // Pointer close: a pointerdown (window capture -- a menu item select,
    // an outside dismiss, the trigger itself) arms it -> refused.
    fireEvent.pointerDown(window);
    menuClose.current?.({ preventDefault });
    expect(preventDefault).toHaveBeenCalled();
  });
});

describe("DeleteSessionDialog ESC routing (issue #258)", () => {
  // AlertDialog blocks overlay-click dismiss (destructive guard) but ESC is a
  // deliberate keyboard signal; onOpenChange bridges ESC -> onCancel so parent
  // pendingAction stays in sync instead of dangling after Radix visually closes.
  it("routes ESC to onCancel so pendingAction does not dangle (issue #258)", () => {
    const onCancel = vi.fn();
    renderShell(
      <DeleteSessionDialog
        name="Session"
        onCancel={onCancel}
        onConfirm={() => {}}
      />,
    );
    const dialog = screen.getByRole("alertdialog");
    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(onCancel).toHaveBeenCalledTimes(1);
  });
});

// The running-turn guard dialogs (issue #1629).
describe("running-turn dialogs (issue #1629)", () => {
  it("DeleteSessionDialog's running body names the stop cost beside the delete cost", () => {
    renderShell(
      <DeleteSessionDialog name="S" turnRunning onCancel={() => {}} onConfirm={() => {}} />,
    );
    expect(screen.getByRole("alertdialog").textContent).toContain("still working");
  });

  it("CloseRunningSessionDialog routes ESC to onCancel", () => {
    const onCancel = vi.fn();
    renderShell(<CloseRunningSessionDialog name="S" onCancel={onCancel} onConfirm={() => {}} />);
    const dialog = screen.getByRole("alertdialog");
    expect(dialog.textContent).toContain("still working");
    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("CloseRunningSessionDialog routes the action to onConfirm", () => {
    const onConfirm = vi.fn();
    renderShell(<CloseRunningSessionDialog name="S" onCancel={() => {}} onConfirm={onConfirm} />);
    fireEvent.click(
      within(screen.getByRole("alertdialog")).getByRole("button", {
        name: "Stop and close",
      }),
    );
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });
});
// --- ADR-0127 (issue #1175): pin / archive organization surface --------------

describe("SessionSidebar organization (ADR-0127, issue #1175)", () => {
  function orgProps(overrides: Record<string, unknown> = {}) {
    return {
      collapsed: false,
      sessions: [],
      sessionsLoaded: true,
      openSessions: [],
      activeSessionId: null,
      disabled: false,
      loadError: null,
      onNew: () => {},
      onNewInWorkspace: () => {},
      onActivate: () => {},
      onOpenPersisted: () => {},
      archivedSessions: [],
      showArchived: false,
      onToggleArchived: () => {},
      onSetPinned: () => {},
      onArchive: () => {},
      onDelete: () => {},
      onRename: () => {},
      onClose: () => {},
      onOpenSearch: () => {},
      provider: null,
      onOpenSettings: () => {},
      ...overrides,
    };
  }

  function pinnedMeta(): SessionMetadata[] {
    // Server order: the pinned block rides first (array position = MRU), so
    // Pin Old (older mtime) precedes Pin New; the body follows mtime-desc.
    return [
      { recipe_path: "/x/p1.json", display_name: "Pin Old", last_modified_at: Date.now() - 3 * 86_400_000, source_summary: { first_source_name: null, source_count: 0 }, format_version: 1, pinned: true, archived: false, workspace: null },
      { recipe_path: "/x/p2.json", display_name: "Pin New", last_modified_at: Date.now() - 86_400_000, source_summary: { first_source_name: null, source_count: 0 }, format_version: 1, pinned: true, archived: false, workspace: null },
      { recipe_path: "/x/plain.json", display_name: "Plain", last_modified_at: Date.now(), source_summary: { first_source_name: null, source_count: 0 }, format_version: 1, pinned: false, archived: false, workspace: null },
    ];
  }

  function sectionNames(container: HTMLElement): string[] {
    return Array.from(
      container.querySelectorAll<HTMLElement>(".session-list > .session-group"),
    ).map((li) => li.dataset.section ?? "");
  }

  it("renders the pinned section above the recent body, server order (ADR-0127 Decision 5)", () => {
    const { container } = renderShell(
      <SessionSidebar {...orgProps({ sessions: pinnedMeta() })} />,
    );
    const sections = container.querySelectorAll<HTMLElement>(
      ".session-list > .session-group",
    );
    expect(sections[0].dataset.section).toBe("pinned");
    // Array order (Pin Old before Pin New), NOT mtime order.
    const names = Array.from(
      sections[0].querySelectorAll(".session-name"),
    ).map((n) => n.textContent);
    expect(names).toEqual(["Pin Old", "Pin New"]);
    // The permanent workspaces head sits between pinned and the body.
    expect(sections[1].dataset.section).toBe("workspaces");
    // The body keeps its own first section; the pinned rows are gone from it.
    expect(sections[2].dataset.section).not.toBe("pinned");
    const bodyNames = Array.from(
      sections[2].querySelectorAll(".session-name"),
    ).map((n) => n.textContent);
    expect(bodyNames).toEqual(["Plain"]);
  });

  it("omits the pinned section when no rows are pinned (empty-collection rule)", () => {
    const sessions: SessionMetadata[] = [
      { recipe_path: "/x/plain.json", display_name: "Plain", last_modified_at: Date.now(), source_summary: { first_source_name: null, source_count: 0 }, format_version: 1, pinned: false, archived: false, workspace: null },
    ];
    const { container } = renderShell(
      <SessionSidebar {...orgProps({ sessions })} />,
    );
    expect(sectionNames(container)).toEqual(["workspaces", "recent"]);
  });

  it("row-menu actions fire their callbacks WITHOUT activating the row (sibling trigger)", () => {
    const onActivate = vi.fn();
    const onOpenPersisted = vi.fn();
    const onSetPinned = vi.fn();
    const onArchive = vi.fn();
    const { container } = renderShell(
      <SessionSidebar
        {...orgProps({
          sessions: pinnedMeta(),
          sessionsLoaded: true,
          onActivate,
          onOpenPersisted,
          onSetPinned,
          onArchive,
        })}
      />,
    );
    const rows = container.querySelectorAll<HTMLElement>(".session-entry");
    const plainRow = rows[rows.length - 1];
    // Pin the unpinned row; unpin the already-pinned row (item label flips).
    fireEvent.click(within(plainRow).getByRole("menuitem", { name: "Pin" }));
    expect(onSetPinned).toHaveBeenCalledWith("/x/plain.json", true);
    fireEvent.click(within(rows[0]).getByRole("menuitem", { name: "Unpin" }));
    expect(onSetPinned).toHaveBeenCalledWith("/x/p1.json", false);
    fireEvent.click(within(plainRow).getByRole("menuitem", { name: "Archive" }));
    expect(onArchive).toHaveBeenCalledWith("/x/plain.json", true, null);
    // The main activate button never fired from any item click.
    expect(onActivate).not.toHaveBeenCalled();
    expect(onOpenPersisted).not.toHaveBeenCalled();
  });

  it("reveals the action group on hover OR focus-within (keyboard reachability)", () => {
    const { container } = renderShell(
      <SessionSidebar {...orgProps({ sessions: pinnedMeta() })} />,
    );
    const actions = container.querySelector(".session-entry-actions");
    expect(actions).not.toBeNull();
    const classes = actions?.className.split(/\s+/);
    // The WorkingSetList ROW_ACTIONS_OVERLAY posture: an absolute pill with
    // zero flex footprint (no squeezing the truncating session name), hidden
    // via opacity-0 + pointer-events-none, revealed on row hover or
    // focus-visible (opacity keeps the buttons in the tab order, unlike
    // visibility:hidden).
    expect(classes).toContain("absolute");
    expect(classes).toContain("opacity-0");
    expect(classes).toContain("pointer-events-none");
    expect(classes).toContain("group-hover/row:opacity-100");
    expect(classes).toContain("has-[:focus-visible]:opacity-100");
    // The complementary half: the inline relative-time label hides under the
    // SAME two conditions -- the pill's opaque ground is narrower than the
    // label, so the label would peek out beside the trigger otherwise.
    const time = container.querySelector<HTMLElement>(
      ".session-entry .tabular-nums",
    );
    expect(time).not.toBeNull();
    const timeClasses = time?.className.split(/\s+/);
    expect(timeClasses).toContain("group-hover/row:opacity-0");
    expect(timeClasses).toContain(
      "group-has-[.session-entry-actions_:focus-visible]/row:opacity-0",
    );
  });

  it("archived toggle carries aria-pressed and fires onToggleArchived", () => {
    const onToggleArchived = vi.fn();
    const { rerender } = renderShell(
      <SessionSidebar {...orgProps({ onToggleArchived })} />,
    );
    const toggle = screen.getByRole("button", {
      name: "Show archived sessions",
    });
    expect(toggle).toHaveAttribute("aria-pressed", "false");
    fireEvent.click(toggle);
    expect(onToggleArchived).toHaveBeenCalledTimes(1);
    rerender(
      shellTree(
        <SessionSidebar {...orgProps({ showArchived: true, onToggleArchived })} />,
      ),
    );
    expect(
      screen.getByRole("button", { name: "Show archived sessions" }),
    ).toHaveAttribute("aria-pressed", "true");
  });

  it("archived section (visible): rows are greyed + non-activatable; restore + delete act; delete goes through the strong-confirm dialog", async () => {
    const onOpenPersisted = vi.fn();
    const onActivate = vi.fn();
    const onArchive = vi.fn();
    const onDelete = vi.fn();
    const archived: SessionMetadata[] = [
      { recipe_path: "/x/arch.json", display_name: "Archived One", last_modified_at: Date.now() - 86_400_000, source_summary: { first_source_name: null, source_count: 0 }, format_version: 1, pinned: false, archived: true, workspace: null },
    ];
    const { container } = renderShell(
      <SessionSidebar
        {...orgProps({
          sessions: pinnedMeta(),
          sessionsLoaded: true,
          archivedSessions: archived,
          showArchived: true,
          onOpenPersisted,
          onActivate,
          onArchive,
          onDelete,
        })}
      />,
    );
    // The archived section rides BELOW the main sections.
    const names = sectionNames(container);
    expect(names.at(-1)).toBe("archived");
    const row = container.querySelector<HTMLElement>(
      ".session-group[data-section=\"archived\"] .session-entry",
    );
    expect(row?.classList.contains("archived")).toBe(true);
    // Non-activatable: the main button carries aria-disabled (NOT the
    // disabled attribute -- that would kill the HoverCard's pointer events in
    // real browsers) + a click does nothing.
    const main = row?.querySelector<HTMLButtonElement>(".session-entry-main");
    expect(main).toHaveAttribute("aria-disabled", "true");
    expect(main?.disabled).toBe(false);
    fireEvent.click(main!);
    expect(onOpenPersisted).not.toHaveBeenCalled();
    expect(onActivate).not.toHaveBeenCalled();
    // The HoverCard stays available on the archived row (ADR-0127 Decision 7:
    // read-only viewing is not activation). The trigger is the row li, so the
    // probe targets it (pointerenter does not bubble from the button).
    vi.useFakeTimers();
    fireEvent.pointerEnter(row!);
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(screen.getByText("Data source")).toBeInTheDocument();
    vi.useRealTimers();
    // Restore takes the pure path (no sid to close).
    fireEvent.click(within(row!).getByRole("menuitem", { name: "Restore" }));
    expect(onArchive).toHaveBeenCalledWith("/x/arch.json", false, null);
    // Delete opens the strong-confirm dialog; only a confirm fires the mutation.
    fireEvent.click(within(row!).getByRole("menuitem", { name: "Delete" }));
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText(/Archived One/)).toBeInTheDocument();
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(onDelete).not.toHaveBeenCalled();
    fireEvent.click(within(row!).getByRole("menuitem", { name: "Delete" }));
    const dialog2 = await screen.findByRole("alertdialog");
    fireEvent.click(
      within(dialog2).getByRole("button", { name: "Delete permanently" }),
    );
    expect(onDelete).toHaveBeenCalledWith("/x/arch.json", null);
  });

  it("anchors the archived toggle on the RECENT section head when recent exists (issue #1437 re-anchor)", () => {
    // The re-anchor's own placement decision: the control rides the
    // section whose body it governs. With recent rows present the anchor
    // must be the recent head -- NOT the first section (pinned here),
    // which only takes the toggle when recent is absent.
    const { container } = renderShell(
      <SessionSidebar {...orgProps({ sessions: pinnedMeta() })} />,
    );
    const toggle = screen.getByRole("button", {
      name: "Show archived sessions",
    });
    const anchor = toggle.closest<HTMLElement>(".session-group");
    expect(anchor?.dataset.section).toBe("recent");
    // Pinned renders first, so the assertion above discriminates: a revert
    // to the pre-#1437 first-section anchor lands the toggle on "pinned".
    expect(sectionNames(container)[0]).toBe("pinned");
  });

  it("keeps the chrome row on an empty sidebar so the archived view stays reachable (all-archived escape)", () => {
    // With every session archived the default list is empty; without a
    // chrome anchor the archived toggle would be unfindable and the hidden
    // rows stranded behind it forever.
    const { container } = renderShell(<SessionSidebar {...orgProps()} />);
    expect(
      screen.getByRole("button", { name: "Show archived sessions" }),
    ).toBeInTheDocument();
    expect(container.querySelector(".session-empty")).not.toBeNull();
  });
});

// --- ADR-0133 (issue #1319): the row-end actions menu -------------------------

describe("SessionSidebar row actions menu (ADR-0133, issue #1319)", () => {
  function menuProps(overrides: Record<string, unknown> = {}) {
    return {
      collapsed: false,
      sessionsLoaded: true,
      // One open row (bound via openSessions) + one cold persisted row: the
      // item sets and the sid-bearing callbacks diverge between the two.
      sessions: [
        { recipe_path: "/x/open.json", display_name: "Open One", last_modified_at: Date.now(), source_summary: { first_source_name: null, source_count: 1 }, format_version: 1, pinned: false, archived: false, workspace: null },
        { recipe_path: "/x/cold.json", display_name: "Cold One", last_modified_at: Date.now() - 86_400_000, source_summary: { first_source_name: null, source_count: 0 }, format_version: 1, pinned: false, archived: false, workspace: null },
      ],
      openSessions: [
        { sid: "sess-1", name: "Open One", path: "/x/open.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
      ],
      activeSessionId: null,
      disabled: false,
      loadError: null,
      onNew: () => {},
      onNewInWorkspace: () => {},
      onActivate: () => {},
      onOpenPersisted: () => {},
      archivedSessions: [],
      showArchived: false,
      onToggleArchived: () => {},
      onSetPinned: () => {},
      onArchive: () => {},
      onDelete: () => {},
      onRename: () => {},
      onClose: () => {},
      onOpenSearch: () => {},
      provider: null,
      onOpenSettings: () => {},
      ...overrides,
    };
  }

  function rowBy(container: HTMLElement, name: string) {
    const row = Array.from(
      container.querySelectorAll<HTMLElement>(".session-entry"),
    ).find((r) => r.querySelector(".session-name")?.textContent === name);
    expect(row).toBeDefined();
    return row!;
  }

  // The mock renders every row's menu content inline (always open), so the
  // queries are scoped per row.
  const itemNames = (row: HTMLElement) =>
    Array.from(within(row).getAllByRole("menuitem")).map(
      (item) => item.textContent,
    );

  it("open row carries Pin, Rename, Close, Archive, Delete; the persisted row drops Close", () => {
    const { container } = renderShell(<SessionSidebar {...menuProps()} />);
    expect(itemNames(rowBy(container, "Open One"))).toEqual([
      "Pin",
      "Rename",
      "Close",
      "Archive",
      "Delete",
    ]);
    expect(itemNames(rowBy(container, "Cold One"))).toEqual([
      "Pin",
      "Rename",
      "Archive",
      "Delete",
    ]);
    // The destructive variant is the destructive styling's only net (the
    // module mock does not render Radix's variant classes).
    expect(
      within(rowBy(container, "Open One")).getByRole("menuitem", {
        name: "Delete",
      }),
    ).toHaveAttribute("data-variant", "destructive");
  });

  it("archived row carries only Restore + Delete", () => {
    const archived: SessionMetadata[] = [
      { recipe_path: "/x/arch.json", display_name: "Archived One", last_modified_at: Date.now() - 86_400_000, source_summary: { first_source_name: null, source_count: 0 }, format_version: 1, pinned: false, archived: true, workspace: null },
    ];
    const { container } = renderShell(
      <SessionSidebar
        {...menuProps({ archivedSessions: archived, showArchived: true })}
      />,
    );
    expect(itemNames(rowBy(container, "Archived One"))).toEqual([
      "Restore",
      "Delete",
    ]);
  });

  it("Close fires the shell callback with the sid directly (no dialog)", () => {
    const onClose = vi.fn();
    const { container } = renderShell(
      <SessionSidebar {...menuProps({ onClose })} />,
    );
    fireEvent.click(
      within(rowBy(container, "Open One")).getByRole("menuitem", {
        name: "Close",
      }),
    );
    expect(onClose).toHaveBeenCalledWith("sess-1");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("Archive on an open row passes the sid so the shell closes it (ADR-0127 close-on-archive)", () => {
    const onArchive = vi.fn();
    const { container } = renderShell(
      <SessionSidebar {...menuProps({ onArchive })} />,
    );
    fireEvent.click(
      within(rowBy(container, "Open One")).getByRole("menuitem", {
        name: "Archive",
      }),
    );
    expect(onArchive).toHaveBeenCalledWith("/x/open.json", true, "sess-1");
  });

  it("Rename opens the dialog and submits with the row's path + open sid", async () => {
    const onRename = vi.fn();
    const { container } = renderShell(
      <SessionSidebar {...menuProps({ onRename })} />,
    );
    fireEvent.click(
      within(rowBy(container, "Open One")).getByRole("menuitem", {
        name: "Rename",
      }),
    );
    const input = await screen.findByLabelText("Session name");
    expect((input as HTMLInputElement).value).toBe("Open One");
    fireEvent.change(input, { target: { value: "Renamed" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(onRename).toHaveBeenCalledWith("/x/open.json", "sess-1", "Renamed");
  });

  it("Rename on a persisted row submits with a null sid", async () => {
    const onRename = vi.fn();
    const { container } = renderShell(
      <SessionSidebar {...menuProps({ onRename })} />,
    );
    fireEvent.click(
      within(rowBy(container, "Cold One")).getByRole("menuitem", {
        name: "Rename",
      }),
    );
    const input = await screen.findByLabelText("Session name");
    fireEvent.change(input, { target: { value: "Cold Renamed" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(onRename).toHaveBeenCalledWith("/x/cold.json", null, "Cold Renamed");
  });

  it("Delete goes through the strong-confirm dialog and passes the open sid", async () => {
    const onDelete = vi.fn();
    const { container } = renderShell(
      <SessionSidebar {...menuProps({ onDelete })} />,
    );
    fireEvent.click(
      within(rowBy(container, "Open One")).getByRole("menuitem", {
        name: "Delete",
      }),
    );
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText(/Open One/)).toBeInTheDocument();
    fireEvent.click(
      within(dialog).getByRole("button", { name: "Delete permanently" }),
    );
    expect(onDelete).toHaveBeenCalledWith("/x/open.json", "sess-1");
  });

  it("Delete cancel fires nothing", async () => {
    const onDelete = vi.fn();
    const { container } = renderShell(
      <SessionSidebar {...menuProps({ onDelete })} />,
    );
    fireEvent.click(
      within(rowBy(container, "Cold One")).getByRole("menuitem", {
        name: "Delete",
      }),
    );
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("the busy gate disables the trigger (busy parity with the retired pill)", () => {
    const { container } = renderShell(
      <SessionSidebar {...menuProps({ disabled: true })} />,
    );
    expect(
      within(rowBy(container, "Open One")).getByRole("button", {
        name: "Row actions",
      }),
    ).toBeDisabled();
  });
});

// --- ADR-0127 (issue #1175): the archived section's render gating -------------

describe("SessionSidebar archived-view gating (issue #1175)", () => {
  it("renders the archived section only while showArchived is true, independent of the rows prop", () => {
    // Component-contract guard: the section's visibility is the component's
    // own gate on showArchived -- it must not depend on the caller keeping
    // archivedSessions empty while hidden.
    const archived: SessionMetadata = {
      recipe_path: "/x/arch.json",
      display_name: "Archived One",
      last_modified_at: Date.now(),
      source_summary: { first_source_name: null, source_count: 0 },
      format_version: 1,
      pinned: false,
      archived: true,
      workspace: null,
    };
    const props = (showArchived: boolean) => ({
      collapsed: false,
      sessions: [] as SessionMetadata[],
      sessionsLoaded: true,
      openSessions: [] as OpenSession[],
      activeSessionId: null,
      disabled: false,
      loadError: null,
      onNew: () => {},
      onNewInWorkspace: () => {},
      onActivate: () => {},
      onOpenPersisted: () => {},
      archivedSessions: [archived],
      showArchived,
      onToggleArchived: () => {},
      onSetPinned: () => {},
      onArchive: () => {},
      onDelete: () => {},
      onRename: () => {},
      onClose: () => {},
      onOpenSearch: () => {},
      provider: null,
      onOpenSettings: () => {},
    });
    const view = renderShell(<SessionSidebar {...props(false)} />);
    // Rows are present in the props but the view is hidden: no section.
    expect(view.container.querySelector("[data-section=\"archived\"]")).toBeNull();
    expect(screen.queryByText("Archived One")).toBeNull();
    // Flipping the toggle alone surfaces them (also pins the non-empty
    // collection's section rule).
    view.rerender(shellTree(<SessionSidebar {...props(true)} />));
    expect(view.container.querySelector("[data-section=\"archived\"]")).not.toBeNull();
    expect(screen.getByText("Archived One")).toBeInTheDocument();
  });
});

describe("SessionSidebar workspace section (issue #1392)", () => {
  // The section folds + subtree expansion persist to localStorage now
  // (issue #1404): every test starts from -- and leaves behind -- an empty
  // store, so one test's toggles cannot leak into the next mount's
  // initial state (jsdom storage survives across tests).
  beforeEach(() => {
    localStorage.removeItem(SIDEBAR_EXPANSION_KEY);
  });
  afterEach(() => {
    localStorage.removeItem(SIDEBAR_EXPANSION_KEY);
  });

  function metaRow(
    path: string,
    name: string,
    workspace: string | null = null,
  ): SessionMetadata {
    return {
      recipe_path: path,
      display_name: name,
      last_modified_at: Date.now(),
      source_summary: { first_source_name: null, source_count: 0 },
      format_version: 1,
      pinned: false,
      archived: false,
      workspace,
    };
  }

  function wsProps(
    overrides: Record<string, unknown> = {},
  ): ComponentProps<typeof SessionSidebar> {
    return {
      collapsed: false,
      sessions: [],
      sessionsLoaded: true,
      openSessions: [],
      activeSessionId: null,
      disabled: false,
      loadError: null,
      archivedSessions: [],
      showArchived: false,
      onNew: () => {},
      onNewInWorkspace: vi.fn(),
      onActivate: () => {},
      onOpenPersisted: () => {},
      onToggleArchived: () => {},
      onSetPinned: () => {},
      onArchive: () => {},
      onDelete: () => {},
      onRename: () => {},
      onClose: () => {},
      onOpenSearch: () => {},
      provider: null,
      onOpenSettings: () => {},
      ...overrides,
    } as ComponentProps<typeof SessionSidebar>;
  }

  function openRow(sid: string, name: string, path: string): OpenSession {
    return {
      sid,
      name,
      path,
      pendingIngestPaths: [],
      pendingDirectories: [],
      pendingQuestion: null,
      pendingSkillInvocations: [],
    };
  }

  it("renders explicit groups under a counted section head; implicit records never surface", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
      { path: "/w/implicit", label: "implicit", explicit: false, exists: true },
    ], degraded: false });
    const { container } = renderShell(
      <SessionSidebar {...wsProps()} />,
    );
    // The section head is permanent now, so waiting on IT would race the
    // listing query -- wait on the group row the record produces.
    await waitFor(() =>
      expect(
        container.querySelector("[data-workspace-group=\"/w/explicit\"]"),
      ).not.toBeNull(),
    );
    const section = container.querySelector(
      "[data-section=\"workspaces\"]",
    ) as HTMLElement;
    expect(section.textContent).toContain("explicit");
    expect(section.textContent).toContain("(1)");
    expect(section.textContent).not.toContain("implicit");
  });

  it("keeps a missing-directory group with the not-found hint", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/gone", label: "gone", explicit: true, exists: false },
    ], degraded: false });
    const { container } = renderShell(
      <SessionSidebar {...wsProps()} />,
    );
    await waitFor(() =>
      expect(
        container.querySelector("[data-workspace-group=\"/w/gone\"]"),
      ).not.toBeNull(),
    );
    expect(container.querySelector("[data-section=\"workspaces\"]")?.textContent).toContain(
      "Folder not found",
    );
  });

  it("expands the subtree into the SAME session rows the recent body renders", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const { container } = renderShell(
      <SessionSidebar
        {...wsProps({ sessions: [metaRow("/a.json", "alpha", "/w/explicit")] })}
      />,
    );
    // The listing lands async: before it does, the row rides the recent
    // body; after, the bound row leaves the recent body entirely (the
    // subtree is its only face).
    const group = await waitFor(() => {
      const el = container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
      );
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    // Collapsed by default: the member row is absent until the group row
    // (aria-expanded) toggles it open.
    expect(container.querySelector(".session-entry-main")).toBeNull();
    fireEvent.click(group);
    const row = container.querySelector(".session-entry-main .session-name");
    expect(row?.textContent).toContain("alpha");
  });

  it("keeps a session bound to a non-explicit workspace in the recent body", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
      { path: "/w/implicit", label: "implicit", explicit: false, exists: true },
    ], degraded: false });
    const { container } = renderShell(
      <SessionSidebar
        {...wsProps({
          sessions: [
            metaRow("/a.json", "alpha", "/w/explicit"),
            metaRow("/i.json", "impl-row", "/w/implicit"),
          ],
        })}
      />,
    );
    // Waiting on the explicit group row means the listing query has landed:
    // the bound-to-explicit row left the recent body for its group, while
    // the non-explicit binding keeps its recent face (the partition's
    // implicit-workspace clause -- no group buckets it, ever).
    await waitFor(() => {
      const el = container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
      );
      expect(el).not.toBeNull();
    });
    const recent = container.querySelector(
      "[data-section=\"recent\"]",
    ) as HTMLElement;
    expect(recent.textContent).not.toContain("alpha");
    expect(recent.textContent).toContain("impl-row");
    expect(container.textContent).not.toContain("implicit");
  });

  it("an open bound session rides its group only; the refetch-window open stays recent", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const view = renderShell(
      <SessionSidebar
        {...wsProps({
          sessions: [metaRow("/a.json", "alpha", "/w/explicit")],
          sessionsLoaded: true,
          openSessions: [
            openRow("sid-a", "alpha", "/a.json"),
            openRow("sid-b", "freshie", "/fresh.json"),
          ],
        })}
      />,
    );
    const { container } = view;
    const group = await waitFor(() => {
      const el = container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
      );
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    // The bound open session's ONLY face is its workspace group: the recent
    // body must not resurrect it via the not-yet-persisted open loop (the
    // open-lifetime duplicate bug).
    const recent = container.querySelector(
      "[data-section=\"recent\"]",
    ) as HTMLElement;
    expect(recent.textContent).not.toContain("alpha");
    // The refetch-window open (its persisted scan hasn't landed) stays recent.
    expect(recent.textContent).toContain("freshie");
    // Collapsed by default: toggling reveals the group's face of alpha.
    fireEvent.click(group);
    expect(container.textContent).toContain("alpha");
    // The persisted scan lands with freshie bound: it leaves the recent
    // body for its group (the partition's transition half).
    view.rerender(
      shellTree(
        <SessionSidebar
          {...wsProps({
            sessions: [
              metaRow("/a.json", "alpha", "/w/explicit"),
              metaRow("/fresh.json", "freshie", "/w/explicit"),
            ],
            openSessions: [
              openRow("sid-a", "alpha", "/a.json"),
              openRow("sid-b", "freshie", "/fresh.json"),
            ],
          })}
        />,
      ),
    );
    await waitFor(() => {
      // The recent body is now empty: its content-driven section is gone
      // entirely (freshie left it for the group -- the departure half), and
      // the landed row arrived on its group face (the arrival half).
      expect(
        view.container.querySelector("[data-section=\"recent\"]"),
      ).toBeNull();
      expect(
        view.container.querySelector(
          "[data-workspace-group=\"/w/explicit\"]",
        )?.textContent,
      ).toContain("freshie");
    });
  });

  it("a session landing in a workspace opens its group", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const view = renderShell(<SessionSidebar {...wsProps()} />);
    const group = await waitFor(() => {
      const el = view.container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
      );
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(group).toHaveAttribute("aria-expanded", "false");
    expect(group.querySelector(".lucide-folder-closed")).not.toBeNull();
    // The listing lands with a new bound member: the group fans open on its
    // own -- the landed row visible without a manual toggle.
    view.rerender(
      shellTree(
        <SessionSidebar
          {...wsProps({ sessions: [metaRow("/a.json", "alpha", "/w/explicit")] })}
        />,
      ),
    );
    await waitFor(() =>
      expect(
        view.container.querySelector(
          "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
        ),
      ).toHaveAttribute("aria-expanded", "true"),
    );
    expect(
      view.container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] .session-entry-main",
      ),
    ).not.toBeNull();
    expect(group.querySelector(".lucide-folder-open")).not.toBeNull();
  });

  it("a cold start's scan arrival keeps the groups collapsed", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    // Pre-scan: the persisted list is still empty and not yet loaded.
    const view = renderShell(
      <SessionSidebar {...wsProps({ sessionsLoaded: false })} />,
    );
    const group = await waitFor(() => {
      const el = view.container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
      );
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(group).toHaveAttribute("aria-expanded", "false");
    // The scan lands with the persisted rows: a baseline, not a landing --
    // every group stays collapsed and no row renders.
    view.rerender(
      shellTree(
        <SessionSidebar
          {...wsProps({
            sessionsLoaded: true,
            sessions: [metaRow("/a.json", "alpha", "/w/explicit")],
          })}
        />,
      ),
    );
    await waitFor(() =>
      expect(
        view.container.querySelector(
          "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
        ),
      ).toHaveAttribute("aria-expanded", "false"),
    );
    expect(
      view.container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] .session-entry-main",
      ),
    ).toBeNull();
  });

  it("a landing fans its landed groups; a manual fold holds", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/one", label: "one", explicit: true, exists: true },
      { path: "/w/two", label: "two", explicit: true, exists: true },
      { path: "/w/three", label: "three", explicit: true, exists: true },
    ], degraded: false });
    const view = renderShell(<SessionSidebar {...wsProps()} />);
    const head = (path: string) =>
      view.container.querySelector(
        `[data-workspace-group="${path}"] [aria-expanded]`,
      );
    await waitFor(() => expect(head("/w/two")).not.toBeNull());
    // A real manual fold: open two, then close it.
    fireEvent.click(head("/w/two") as HTMLElement);
    await waitFor(() =>
      expect(head("/w/two")).toHaveAttribute("aria-expanded", "true"),
    );
    fireEvent.click(head("/w/two") as HTMLElement);
    await waitFor(() =>
      expect(head("/w/two")).toHaveAttribute("aria-expanded", "false"),
    );
    // Two rows land in one pass: one and three fan open on their own;
    // the manually folded two stays folded.
    view.rerender(
      shellTree(
        <SessionSidebar
          {...wsProps({
            sessions: [
              metaRow("/a.json", "alpha", "/w/one"),
              metaRow("/c.json", "gamma", "/w/three"),
            ],
          })}
        />,
      ),
    );
    await waitFor(() =>
      expect(head("/w/one")).toHaveAttribute("aria-expanded", "true"),
    );
    expect(head("/w/three")).toHaveAttribute("aria-expanded", "true");
    expect(head("/w/two")).toHaveAttribute("aria-expanded", "false");
  });

  it("a row archived away and returning does not re-fan its group", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/one", label: "one", explicit: true, exists: true },
    ], degraded: false });
    const view = renderShell(<SessionSidebar {...wsProps()} />);
    const head = () =>
      view.container.querySelector(
        "[data-workspace-group=\"/w/one\"] [aria-expanded]",
      );
    await waitFor(() => expect(head()).not.toBeNull());
    const alpha = [metaRow("/a.json", "alpha", "/w/one")];
    view.rerender(
      shellTree(<SessionSidebar {...wsProps({ sessions: alpha })} />),
    );
    await waitFor(() =>
      expect(head()).toHaveAttribute("aria-expanded", "true"),
    );
    // Fold it back; the row archives away, then returns -- a seen path is
    // not a second landing, so the fold holds.
    fireEvent.click(head() as HTMLElement);
    await waitFor(() =>
      expect(head()).toHaveAttribute("aria-expanded", "false"),
    );
    view.rerender(shellTree(<SessionSidebar {...wsProps()} />));
    view.rerender(
      shellTree(<SessionSidebar {...wsProps({ sessions: alpha })} />),
    );
    expect(head()).toHaveAttribute("aria-expanded", "false");
  });

  it("an activated workspace session (tray / search open) expands its group", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const bound = [metaRow("/a.json", "alpha", "/w/explicit")];
    const activeOpen = openRow("sid-a", "alpha", "/a.json");
    const view = renderShell(
      <SessionSidebar {...wsProps({ sessions: bound })} />,
    );
    const groupHead = () =>
      view.container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
      );
    await waitFor(() => expect(groupHead()).not.toBeNull());
    expect(groupHead()).toHaveAttribute("aria-expanded", "false");
    expect(view.container.querySelector(".session-entry-main")).toBeNull();
    // The tray click activates the already-persisted session: nothing lands,
    // yet its group opens so the active row is visible.
    view.rerender(
      shellTree(
        <SessionSidebar
          {...wsProps({
            sessions: bound,
            openSessions: [activeOpen],
            activeSessionId: "sid-a",
          })}
        />,
      ),
    );
    await waitFor(() =>
      expect(groupHead()).toHaveAttribute("aria-expanded", "true"),
    );
    const activeRow = view.container.querySelector(
      ".session-entry.active .session-entry-main",
    );
    expect(activeRow).not.toBeNull();
    expect(activeRow).toHaveAttribute("aria-current", "true");
    expect(activeRow?.textContent).toContain("alpha");
    // The reveal itself never rewrites the persisted layout faces (a later
    // user toggle snapshots the in-memory face).
    expect(
      JSON.parse(localStorage.getItem(SIDEBAR_EXPANSION_KEY) as string)
        .expandedWorkspaces,
    ).toEqual([]);
    // A manual fold while the session stays active holds: a re-render with
    // the same active session (e.g. a list refresh) does not re-open it.
    fireEvent.click(groupHead() as HTMLElement);
    await waitFor(() =>
      expect(groupHead()).toHaveAttribute("aria-expanded", "false"),
    );
    view.rerender(
      shellTree(
        <SessionSidebar
          {...wsProps({
            sessions: bound,
            openSessions: [activeOpen],
            activeSessionId: "sid-a",
          })}
        />,
      ),
    );
    expect(groupHead()).toHaveAttribute("aria-expanded", "false");
    const stored = JSON.parse(
      localStorage.getItem(SIDEBAR_EXPANSION_KEY) as string,
    );
    expect(stored.expandedWorkspaces).toEqual([]);
  });

  it("unfolds a folded Workspaces section on open; a new active session re-reveals the group", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    localStorage.setItem(
      SIDEBAR_EXPANSION_KEY,
      JSON.stringify({
        collapsedSections: ["workspaces"],
        expandedWorkspaces: [],
        seenWorkspaces: [],
      }),
    );
    const bound = [
      metaRow("/a.json", "alpha", "/w/explicit"),
      metaRow("/b.json", "beta", "/w/explicit"),
    ];
    const view = renderShell(
      <SessionSidebar {...wsProps({ sessions: bound })} />,
    );
    const sectionHead = await screen.findByRole("button", {
      name: "Workspaces(1)",
    });
    expect(sectionHead).toHaveAttribute("aria-expanded", "false");
    const groupHead = () =>
      view.container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
      );
    // The tray open unfolds the section and the active session's group.
    view.rerender(
      shellTree(
        <SessionSidebar
          {...wsProps({
            sessions: bound,
            openSessions: [openRow("sid-a", "alpha", "/a.json")],
            activeSessionId: "sid-a",
          })}
        />,
      ),
    );
    const openSection = () =>
      screen.getByRole("button", { name: "Workspaces(1)" });
    await waitFor(() =>
      expect(openSection()).toHaveAttribute("aria-expanded", "true"),
    );
    await waitFor(() =>
      expect(groupHead()).toHaveAttribute("aria-expanded", "true"),
    );
    // The reveal itself never rewrites the persisted fold faces.
    const stored = JSON.parse(
      localStorage.getItem(SIDEBAR_EXPANSION_KEY) as string,
    );
    expect(stored.collapsedSections).toEqual(["workspaces"]);
    expect(stored.expandedWorkspaces).toEqual([]);
    // Manual folds at both levels hold for the same active session: fold the
    // group, fold the section, re-render with sid-a unchanged.
    fireEvent.click(groupHead() as HTMLElement);
    await waitFor(() =>
      expect(groupHead()).toHaveAttribute("aria-expanded", "false"),
    );
    fireEvent.click(openSection());
    await waitFor(() =>
      expect(openSection()).toHaveAttribute("aria-expanded", "false"),
    );
    view.rerender(
      shellTree(
        <SessionSidebar
          {...wsProps({
            sessions: bound,
            openSessions: [openRow("sid-a", "alpha", "/a.json")],
            activeSessionId: "sid-a",
          })}
        />,
      ),
    );
    expect(openSection()).toHaveAttribute("aria-expanded", "false");
    // Opening another session in the SAME workspace (tray click on beta) is a
    // new active session, so both levels reveal again.
    view.rerender(
      shellTree(
        <SessionSidebar
          {...wsProps({
            sessions: bound,
            openSessions: [
              openRow("sid-a", "alpha", "/a.json"),
              openRow("sid-b", "beta", "/b.json"),
            ],
            activeSessionId: "sid-b",
          })}
        />,
      ),
    );
    await waitFor(() =>
      expect(openSection()).toHaveAttribute("aria-expanded", "true"),
    );
    await waitFor(() =>
      expect(groupHead()).toHaveAttribute("aria-expanded", "true"),
    );
  });

  it("reveals on initial mount when an active workspace session is already present", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const view = renderShell(
      <SessionSidebar
        {...wsProps({
          sessions: [metaRow("/a.json", "alpha", "/w/explicit")],
          openSessions: [openRow("sid-a", "alpha", "/a.json")],
          activeSessionId: "sid-a",
        })}
      />,
    );
    await waitFor(() =>
      expect(
        view.container.querySelector(
          "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
        ),
      ).toHaveAttribute("aria-expanded", "true"),
    );
  });

  it("reveals when the workspace listing resolves after the activation", async () => {
    // The late-target leg, deterministically: the activation lands while the
    // listing is still in flight (the target reads null -- no group exists
    // yet), so the reveal must ride the target's late arrival through the
    // effect's dependency, not the activation render.
    let resolveList!: (value: Awaited<ReturnType<typeof listWorkspaces>>) => void;
    vi.mocked(listWorkspaces).mockImplementation(
      () => new Promise((resolve) => { resolveList = resolve; }),
    );
    const view = renderShell(
      <SessionSidebar
        {...wsProps({
          sessions: [metaRow("/a.json", "alpha", "/w/explicit")],
          openSessions: [openRow("sid-a", "alpha", "/a.json")],
          activeSessionId: "sid-a",
        })}
      />,
    );
    const groupHead = () =>
      view.container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
      );
    expect(groupHead()).toBeNull();
    await act(async () => {
      resolveList({ workspaces: [
        { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
      ], degraded: false });
    });
    await waitFor(() =>
      expect(groupHead()).toHaveAttribute("aria-expanded", "true"),
    );
    expect(
      view.container.querySelector(".session-entry.active .session-entry-main"),
    ).not.toBeNull();
  });

  it("heads the action buttons with tooltips and the diagonal expand glyphs", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const { container } = renderShell(<SessionSidebar {...wsProps()} />);
    await waitFor(() =>
      expect(
        container.querySelector("[data-workspace-group=\"/w/explicit\"]"),
      ).not.toBeNull(),
    );
    // Collapsed face: the outward 45° diagonal (Maximize2). The tooltip reuses
    // the aria-label entry -- the hover channel is the Radix pointer pair
    // (jsdom needs pointerType set explicitly; bare mouseEnter does not
    // trigger it -- the LocalCliTab pattern).
    const toggle = screen.getByRole("button", { name: "Expand all workspaces" });
    expect(toggle.querySelector(".lucide-maximize-2")).not.toBeNull();
    fireEvent.pointerEnter(toggle, { pointerType: "mouse" });
    fireEvent.pointerMove(toggle, { pointerType: "mouse" });
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "Expand all workspaces",
    );
    // Expand-all flips both faces: the inward diagonal (Minimize2) rides the
    // button and the tooltip re-labels to the collapse entry.
    fireEvent.click(toggle);
    const expanded = screen.getByRole("button", { name: "Collapse all workspaces" });
    expect(expanded.querySelector(".lucide-minimize-2")).not.toBeNull();
    expect(expanded.querySelector(".lucide-maximize-2")).toBeNull();
    // The tooltip re-labels with the flipped face (leave first: the click
    // left the old one open on focus).
    fireEvent.pointerLeave(expanded, { pointerType: "mouse" });
    await waitFor(() => expect(screen.queryByRole("tooltip")).toBeNull());
    fireEvent.pointerEnter(expanded, { pointerType: "mouse" });
    fireEvent.pointerMove(expanded, { pointerType: "mouse" });
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "Collapse all workspaces",
    );
    // The New workspace head button carries its own tooltip on the same
    // channel -- opening it hands the slot over (the provider's peers
    // self-close on the broadcast), so the content swaps in place.
    const newWorkspace = screen.getByRole("button", { name: "New workspace" });
    fireEvent.pointerEnter(newWorkspace, { pointerType: "mouse" });
    fireEvent.pointerMove(newWorkspace, { pointerType: "mouse" });
    await waitFor(() =>
      expect(screen.getByRole("tooltip")).toHaveTextContent("New workspace"),
    );
  });

  it("caps the subtree preview at 5 and expands the rest via Show more (N)", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/big", label: "big", explicit: true, exists: true },
    ], degraded: false });
    const members = Array.from({ length: 7 }, (_, i) =>
      metaRow(`/m${i}.json`, `m${i}`, "/w/big"),
    );
    const { container } = renderShell(
      <SessionSidebar {...wsProps({ sessions: members })} />,
    );
    const group = await waitFor(() => {
      const el = container.querySelector(
        "[data-workspace-group=\"/w/big\"] [aria-expanded]",
      );
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    fireEvent.click(group);
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(5);
    fireEvent.click(screen.getByText("Show more (2)"));
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(7);
  });

  it("collapse resets the preview: re-expanding shows the cap again", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/big", label: "big", explicit: true, exists: true },
    ], degraded: false });
    const members = Array.from({ length: 7 }, (_, i) =>
      metaRow(`/m${i}.json`, `m${i}`, "/w/big"),
    );
    const { container } = renderShell(
      <SessionSidebar {...wsProps({ sessions: members })} />,
    );
    const toggle = await waitFor(() => {
      const el = container.querySelector(
        "[data-workspace-group=\"/w/big\"] [aria-expanded]",
      );
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    fireEvent.click(toggle); // expand -> preview
    fireEvent.click(screen.getByText("Show more (2)")); // full list
    fireEvent.click(toggle); // collapse
    fireEvent.click(toggle); // expand again -> the preview, NOT the full list
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(5);
    expect(screen.getByText("Show more (2)")).toBeInTheDocument();
  });

  it("caps the recent-body preview at 5 with the Show more tail, freshest first", async () => {
    // Descending mtimes (r0 freshest) pin the flat Recent body's row order
    // under the cap; the model test pins the sort itself.
    const members = Array.from({ length: 7 }, (_, i) => ({
      ...metaRow(`/r${i}.json`, `r${i}`),
      last_modified_at: Date.now() - i * 60_000,
    }));
    const { container } = renderShell(
      <SessionSidebar {...wsProps({ sessions: members })} />,
    );
    const cappedRows = [...container.querySelectorAll(".session-entry-main")];
    expect(cappedRows).toHaveLength(5);
    ["r0", "r1", "r2", "r3", "r4"].forEach((name, i) => {
      expect(cappedRows[i].textContent).toContain(name);
    });
    fireEvent.click(screen.getByText("Show more (2)"));
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(7);
  });

  it("wires the menu three-piece and the same-workspace new-session shortcut", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const onNewInWorkspace = vi.fn();
    const { container } = renderShell(
      <SessionSidebar {...wsProps({ onNewInWorkspace })} />,
    );
    await waitFor(() =>
      expect(
        container.querySelector("[data-workspace-group=\"/w/explicit\"]"),
      ).not.toBeNull(),
    );
    // The menu rides the row-end pill; the mocked dropdown renders its
    // items inline, so the three pieces are queryable directly. The rename
    // modal goes LAST: an open Radix dialog hides the outside tree from
    // accessible queries (the portaled content is the only face).
    fireEvent.click(screen.getByRole("menuitem", { name: "Open folder" }));
    expect(openPath).toHaveBeenCalledWith("/w/explicit");
    vi.mocked(removeWorkspace).mockClear();
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove from list" }));
    // The staged confirm: the mutation waits for the dialog's Action, and
    // the body names the ledger-only consequence.
    expect(
      await screen.findByText("Remove explicit?"),
    ).toBeInTheDocument();
    expect(
      screen.getByText(
        "This only removes the workspace from the app. The folder and its sessions on your computer are not deleted.",
      ),
    ).toBeInTheDocument();
    expect(removeWorkspace).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Remove" }));
    await waitFor(() =>
      expect(removeWorkspace).toHaveBeenCalledWith("/w/explicit"),
    );
    // The pill's plus stages the binding on the shell channel.
    fireEvent.click(
      screen.getByRole("button", { name: "New session in this workspace" }),
    );
    expect(onNewInWorkspace).toHaveBeenCalledWith("/w/explicit", "explicit");
    // Rename opens the modal pre-filled with the current label.
    fireEvent.click(screen.getByRole("menuitem", { name: "Rename" }));
    const input = await screen.findByRole("textbox", {
      name: "Workspace name",
    });
    expect(input).toHaveValue("explicit");
  });

  it("remove stages the strong-confirm; cancel keeps the record", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    vi.mocked(removeWorkspace).mockClear();
    const { container } = renderShell(
      <SessionSidebar {...wsProps()} />,
    );
    await waitFor(() =>
      expect(
        container.querySelector("[data-workspace-group=\"/w/explicit\"]"),
      ).not.toBeNull(),
    );
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove from list" }));
    expect(await screen.findByText("Remove explicit?")).toBeInTheDocument();
    // Cancel (Radix auto-focuses it): the dialog drops, the record stays.
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(removeWorkspace).not.toHaveBeenCalled();
    await waitFor(() =>
      expect(screen.queryByText("Remove explicit?")).toBeNull(),
    );
    // Re-opening the menu re-stages the confirm and the Action fires it.
    fireEvent.click(screen.getByRole("menuitem", { name: "Remove from list" }));
    await screen.findByText("Remove explicit?");
    fireEvent.click(screen.getByRole("button", { name: "Remove" }));
    await waitFor(() =>
      expect(removeWorkspace).toHaveBeenCalledWith("/w/explicit"),
    );
  });

  it("folds the section from its head; the zero-group face shows the empty hint", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const { container } = renderShell(
      <SessionSidebar {...wsProps()} />,
    );
    const head = await screen.findByRole("button", { name: "Workspaces(1)" });
    fireEvent.click(head);
    expect(head).toHaveAttribute("aria-expanded", "false");
    expect(
      container.querySelector("[data-workspace-group=\"/w/explicit\"]"),
    ).toBeNull();
    fireEvent.click(head);
    expect(
      container.querySelector("[data-workspace-group=\"/w/explicit\"]"),
    ).not.toBeNull();
  });

  it("a zero-group section still renders the head with the empty hint", () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [], degraded: false });
    renderShell(<SessionSidebar {...wsProps()} />);
    expect(
      screen.getByRole("button", { name: "Workspaces(0)" }),
    ).toBeInTheDocument();
    expect(screen.getByText("No sessions")).toBeInTheDocument();
  });

  it("collapsing the recent section resets its Show-more preview", () => {
    const members = Array.from({ length: 7 }, (_, i) =>
      metaRow(`/r${i}.json`, `r${i}`),
    );
    const { container } = renderShell(
      <SessionSidebar {...wsProps({ sessions: members })} />,
    );
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(5);
    fireEvent.click(screen.getByText("Show more (2)"));
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(7);
    const head = screen.getByRole("button", { name: "Recent(7)" });
    fireEvent.click(head); // collapse
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(0);
    fireEvent.click(head); // expand again -> the cap, NOT the full list
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(5);
    expect(screen.getByText("Show more (2)")).toBeInTheDocument();
  });

  it("collapse-all resets every group's Show-more preview", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/big", label: "big", explicit: true, exists: true },
    ], degraded: false });
    const members = Array.from({ length: 7 }, (_, i) =>
      metaRow(`/m${i}.json`, `m${i}`, "/w/big"),
    );
    const { container } = renderShell(
      <SessionSidebar {...wsProps({ sessions: members })} />,
    );
    const group = await waitFor(() => {
      const el = container.querySelector(
        "[data-workspace-group=\"/w/big\"] [aria-expanded]",
      );
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    fireEvent.click(group);
    fireEvent.click(screen.getByText("Show more (2)"));
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(7);
    // The bulk collapse must apply the same reset the single toggle does.
    fireEvent.click(
      screen.getByRole("button", { name: "Collapse all workspaces" }),
    );
    fireEvent.click(group);
    expect(container.querySelectorAll(".session-entry-main")).toHaveLength(5);
    expect(screen.getByText("Show more (2)")).toBeInTheDocument();
  });

  it("the rename modal surfaces a refusal, guards Save, and submits the trimmed title", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const { container } = renderShell(
      <SessionSidebar {...wsProps()} />,
    );
    await waitFor(() =>
      expect(
        container.querySelector("[data-workspace-group=\"/w/explicit\"]"),
      ).not.toBeNull(),
    );
    fireEvent.click(screen.getByRole("menuitem", { name: "Rename" }));
    const input = await screen.findByRole("textbox", {
      name: "Workspace name",
    });
    // A backend refusal lands inline and keeps the modal open.
    vi.mocked(renameWorkspace).mockRejectedValueOnce(
      new Error("no workspace record for /w/explicit"),
    );
    fireEvent.change(input, { target: { value: "  renamed  " } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(
      await screen.findByText("no workspace record for /w/explicit"),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Save" })).toBeInTheDocument();
    // The shared guard keeps the Save button honest.
    fireEvent.change(input, { target: { value: "a/b" } });
    expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
    // Back to a valid name: the retry (now resolving) submits the TRIMMED
    // title and the success closes the modal.
    fireEvent.change(input, { target: { value: "  renamed  " } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() =>
      expect(renameWorkspace).toHaveBeenCalledWith("/w/explicit", "renamed"),
    );
    expect(
      screen.queryByRole("button", { name: "Save" }),
    ).not.toBeInTheDocument();
  });

  it("the head's New workspace modal creates with the trimmed name and the group lands via the listing", async () => {
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
    ], degraded: false });
    const { container } = renderShell(
      <SessionSidebar {...wsProps()} />,
    );
    await waitFor(() =>
      expect(
        container.querySelector("[data-workspace-group=\"/w/explicit\"]"),
      ).not.toBeNull(),
    );
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    const input = await screen.findByRole("textbox", {
      name: "Workspace name",
    });
    fireEvent.change(input, { target: { value: "  fresh  " } });
    // The post-create refetch returns the grown registry -- the group must
    // arrive through the invalidation channel, not local state.
    vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [
      { path: "/w/explicit", label: "explicit", explicit: true, exists: true },
      { path: "/w/fresh", label: "fresh", explicit: true, exists: true },
    ], degraded: false });
    fireEvent.click(screen.getByRole("button", { name: "Create" }));
    await waitFor(() => expect(createWorkspace).toHaveBeenCalledWith("fresh"));
    await waitFor(() =>
      expect(
        container.querySelector("[data-workspace-group=\"/w/fresh\"]"),
      ).not.toBeNull(),
    );
  });

  it("the source-folder branch registers the picked directory with a blank name allowed", async () => {
    // Issue #1477: picking a folder flips the modal to the register path --
    // the blank name is legal (the label falls back to the directory tail),
    // the call goes to registerWorkspaceDirectory, never the mint.
    vi.mocked(createWorkspace).mockClear();
    vi.mocked(registerWorkspaceDirectory).mockClear();
    vi.mocked(open).mockResolvedValueOnce("/w/picked");
    renderShell(<SessionSidebar {...wsProps()} />);
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    fireEvent.click(
      await screen.findByRole("button", { name: "Local folder (optional)" }),
    );
    // The dual-intent faces: title + submit label flip, submit stays enabled
    // on the blank name (the register path's exemption).
    expect(await screen.findByText("Add workspace")).toBeInTheDocument();
    const submit = screen.getByRole("button", { name: "Add" });
    expect(submit).not.toBeDisabled();
    fireEvent.click(submit);
    await waitFor(() =>
      expect(registerWorkspaceDirectory).toHaveBeenCalledWith(
        "/w/picked",
        null,
      ),
    );
    expect(createWorkspace).not.toHaveBeenCalled();
    // The success closes the modal.
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Add" })).not.toBeInTheDocument(),
    );
  });

  it("the source-folder branch carries a non-blank name through the full guard as the title", async () => {
    // A non-blank name keeps the full guard on the register path too --
    // the illegal shape disables the submit, the valid trimmed shape rides
    // as the title.
    vi.mocked(registerWorkspaceDirectory).mockClear();
    vi.mocked(open).mockResolvedValueOnce("/w/picked");
    renderShell(<SessionSidebar {...wsProps()} />);
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    fireEvent.click(await screen.findByRole("button", { name: "Local folder (optional)" }));
    const input = await screen.findByRole("textbox", {
      name: "Workspace name",
    });
    fireEvent.change(input, { target: { value: "a/b" } });
    expect(screen.getByRole("button", { name: "Add" })).toBeDisabled();
    fireEvent.change(input, { target: { value: "  fresh  " } });
    fireEvent.click(screen.getByRole("button", { name: "Add" }));
    await waitFor(() =>
      expect(registerWorkspaceDirectory).toHaveBeenCalledWith(
        "/w/picked",
        "fresh",
      ),
    );
  });

  it("clearing the source folder falls back to the mint face", async () => {
    // The clear control restores the mint branch: title and submit label
    // flip back, and the blank name is illegal again there.
    vi.mocked(open).mockResolvedValueOnce("/w/picked");
    renderShell(<SessionSidebar {...wsProps()} />);
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    fireEvent.click(await screen.findByRole("button", { name: "Local folder (optional)" }));
    fireEvent.click(
      await screen.findByRole("button", { name: "Clear local folder" }),
    );
    expect(await screen.findByText("New workspace")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Create" })).toBeDisabled();
  });

  it("a register refusal lands inline and keeps the create modal open", async () => {
    // The register branch's strict String channel (a folder deleted between
    // pick and submit, a registry write refusal, a backend name rejection)
    // surfaces through the create modal's inline error face -- the refusal
    // keeps the modal open, the retry is the user's call.
    vi.mocked(open).mockResolvedValueOnce("/w/picked");
    vi.mocked(registerWorkspaceDirectory).mockRejectedValueOnce(
      new Error("workspace directory unavailable: no such path"),
    );
    renderShell(<SessionSidebar {...wsProps()} />);
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    fireEvent.click(
      await screen.findByRole("button", { name: "Local folder (optional)" }),
    );
    expect(await screen.findByText("Add workspace")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Add" }));
    expect(
      await screen.findByText(
        "workspace directory unavailable: no such path",
      ),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add" })).toBeInTheDocument();
  });

  it("cancelling with a picked folder resets the source on reopen", async () => {
    // A cancel must not smuggle the picked folder into the next open: the
    // reopen starts on the mint face (a stale register path would silently
    // submit a wrong persistent registration).
    vi.mocked(open).mockResolvedValueOnce("/w/picked");
    renderShell(<SessionSidebar {...wsProps()} />);
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    fireEvent.click(
      await screen.findByRole("button", { name: "Local folder (optional)" }),
    );
    expect(await screen.findByText("Add workspace")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Cancel" }),
      ).not.toBeInTheDocument(),
    );
    fireEvent.click(screen.getByRole("button", { name: "New workspace" }));
    expect(await screen.findByText("New workspace")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Create" })).toBeDisabled();
  });

  describe("sidebar expansion persistence (issue #1404)", () => {
    // The store cleanup rides the host describe's beforeEach/afterEach.
    // Seed the persisted document with a partial patch: the missing faces
    // default to empty arrays (the read validates the whole document, so the
    // fixtures always carry all three fields).
    function seedStore(patch: {
      collapsedSections?: string[];
      expandedWorkspaces?: string[];
      seenWorkspaces?: string[];
    }) {
      localStorage.setItem(
        SIDEBAR_EXPANSION_KEY,
        JSON.stringify({
          collapsedSections: [],
          expandedWorkspaces: [],
          seenWorkspaces: [],
          ...patch,
        }),
      );
    }

    function storedDocument(): {
      collapsedSections: string[];
      expandedWorkspaces: string[];
      seenWorkspaces: string[];
    } {
      return JSON.parse(localStorage.getItem(SIDEBAR_EXPANSION_KEY) as string);
    }

    const explicitGroup = {
      path: "/w/explicit",
      label: "explicit",
      explicit: true,
      exists: true,
    };
    const groupHead = (container: HTMLElement) =>
      container.querySelector(
        "[data-workspace-group=\"/w/explicit\"] [aria-expanded]",
      ) as HTMLElement;

    it("restores a persisted section fold on mount", async () => {
      vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [explicitGroup], degraded: false });
      seedStore({ collapsedSections: ["workspaces"] });
      const { container } = renderShell(
        <SessionSidebar {...wsProps()} />,
      );
      // findByRole: the head's count needs the listing to resolve first.
      expect(
        await screen.findByRole("button", { name: "Workspaces(1)" }),
      ).toHaveAttribute("aria-expanded", "false");
      // The fold holds after the listing resolves: the group row never
      // renders while its section is folded.
      expect(
        container.querySelector("[data-workspace-group]"),
      ).toBeNull();
    });

    it("writes a section fold back to the persisted document", () => {
      vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [], degraded: false });
      renderShell(<SessionSidebar {...wsProps()} />);
      fireEvent.click(screen.getByRole("button", { name: "Workspaces(0)" }));
      expect(storedDocument().collapsedSections).toEqual(["workspaces"]);
    });

    it("falls back to the expanded default on a corrupt document", () => {
      vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [], degraded: false });
      localStorage.setItem(SIDEBAR_EXPANSION_KEY, "{corrupt");
      renderShell(<SessionSidebar {...wsProps()} />);
      expect(
        screen.getByRole("button", { name: "Workspaces(0)" }),
      ).toHaveAttribute("aria-expanded", "true");
    });

    it("restores a persisted subtree expansion", async () => {
      vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [explicitGroup], degraded: false });
      seedStore({ expandedWorkspaces: ["/w/explicit"] });
      const { container } = renderShell(
        <SessionSidebar
          {...wsProps({ sessions: [metaRow("/a.json", "alpha", "/w/explicit")] })}
        />,
      );
      await waitFor(() =>
        expect(groupHead(container)).toHaveAttribute("aria-expanded", "true"),
      );
      // The bound row renders without a manual toggle.
      expect(container.textContent).toContain("alpha");
    });

    it("writes a subtree toggle back to the persisted document", async () => {
      vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [explicitGroup], degraded: false });
      const { container } = renderShell(
        <SessionSidebar
          {...wsProps({ sessions: [metaRow("/a.json", "alpha", "/w/explicit")] })}
        />,
      );
      const head = await waitFor(() => {
        const el = groupHead(container);
        expect(el).not.toBeNull();
        return el;
      });
      fireEvent.click(head); // expand
      expect(storedDocument().expandedWorkspaces).toEqual(["/w/explicit"]);
      fireEvent.click(head); // fold again
      expect(storedDocument().expandedWorkspaces).toEqual([]);
    });

    it("the persisted seen baseline keeps existing rows from fanning on a cold start", async () => {
      vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [explicitGroup], degraded: false });
      seedStore({ seenWorkspaces: ["/a.json"] });
      const view = renderShell(
        <SessionSidebar {...wsProps({ sessionsLoaded: false })} />,
      );
      const head = await waitFor(() => {
        const el = groupHead(view.container);
        expect(el).not.toBeNull();
        return el;
      });
      // The scan lands with a row the baseline already knows: a baseline, not
      // a landing -- the group stays folded and no row renders.
      view.rerender(
        shellTree(
          <SessionSidebar
            {...wsProps({
              sessionsLoaded: true,
              sessions: [metaRow("/a.json", "alpha", "/w/explicit")],
            })}
          />,
        ),
      );
      await waitFor(() =>
        expect(groupHead(view.container)).toBe(head),
      );
      expect(head).toHaveAttribute("aria-expanded", "false");
      expect(
        view.container.querySelector(
          "[data-workspace-group=\"/w/explicit\"] .session-entry-main",
        ),
      ).toBeNull();
    });

    it("a fresh store folds the first scan's bound rows into the seen baseline (upgrade face)", async () => {
      vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [explicitGroup], degraded: false });
      const view = renderShell(
        <SessionSidebar {...wsProps({ sessionsLoaded: false })} />,
      );
      await waitFor(() => expect(groupHead(view.container)).not.toBeNull());
      // No store on this first launch: the scan's bound rows join the
      // baseline instead of fanning (the existing rows never fan), and the
      // baseline is persisted for the next start.
      view.rerender(
        shellTree(
          <SessionSidebar
            {...wsProps({
              sessionsLoaded: true,
              sessions: [metaRow("/a.json", "alpha", "/w/explicit")],
            })}
          />,
        ),
      );
      await waitFor(() =>
        expect(storedDocument().seenWorkspaces).toEqual(["/a.json"]),
      );
      expect(groupHead(view.container)).toHaveAttribute("aria-expanded", "false");
    });

    it("fans a newly landed session once and records it in the persisted baseline", async () => {
      vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [explicitGroup], degraded: false });
      seedStore({ seenWorkspaces: ["/old.json"] });
      const view = renderShell(
        <SessionSidebar {...wsProps({ sessionsLoaded: false })} />,
      );
      await waitFor(() => expect(groupHead(view.container)).not.toBeNull());
      // The first loaded scan records the baseline (the stored memory only):
      // an empty bound set lands nothing.
      view.rerender(
        shellTree(<SessionSidebar {...wsProps({ sessionsLoaded: true })} />),
      );
      // A session minted AFTER that scan is a real landing: the group fans
      // once and the baseline grows for the next start.
      view.rerender(
        shellTree(
          <SessionSidebar
            {...wsProps({
              sessionsLoaded: true,
              sessions: [
                metaRow("/new.json", "newbie", "/w/explicit"),
              ],
            })}
          />,
        ),
      );
      await waitFor(() =>
        expect(groupHead(view.container)).toHaveAttribute("aria-expanded", "true"),
      );
      expect(view.container.textContent).toContain("newbie");
      expect(storedDocument().seenWorkspaces).toEqual([
        "/old.json",
        "/new.json",
      ]);
      // The fan-out is informational: the persisted expansion stays empty
      // (the no-write-back ruling, pinned).
      expect(storedDocument().expandedWorkspaces).toEqual([]);
    });

    it("the head bulk toggle persists the resolved group set", async () => {
      const second = {
        path: "/w/second",
        label: "second",
        explicit: true,
        exists: true,
      };
      vi.mocked(listWorkspaces).mockResolvedValue({ workspaces: [explicitGroup, second], degraded: false });
      const { container } = renderShell(
        <SessionSidebar
          {...wsProps({ sessions: [metaRow("/a.json", "alpha", "/w/explicit")] })}
        />,
      );
      // Wait for the listing before clicking: the head action renders on
      // the always-mounted section, so its presence alone does not mean
      // the groups resolved (the pending-window guard would rightly eat
      // an early click).
      await waitFor(() =>
        expect(
          container.querySelector("[data-workspace-group=\"/w/explicit\"]"),
        ).not.toBeNull(),
      );
      const toggle = await screen.findByRole("button", {
        name: "Expand all workspaces",
      });
      fireEvent.click(toggle);
      expect(storedDocument().expandedWorkspaces).toEqual([
        "/w/explicit",
        "/w/second",
      ]);
      fireEvent.click(
        screen.getByRole("button", { name: "Collapse all workspaces" }),
      );
      expect(storedDocument().expandedWorkspaces).toEqual([]);
    });

    it("an expand-all while the listing is pending leaves the persisted expansion alone", () => {
      // The head action is busy-gated only; the listing's in-flight window
      // is clickable and an empty groups array must not wipe the store.
      vi.mocked(listWorkspaces).mockImplementation(
        () => new Promise<Awaited<ReturnType<typeof listWorkspaces>>>(() => {}),
      );
      seedStore({ expandedWorkspaces: ["/w/explicit"] });
      renderShell(<SessionSidebar {...wsProps()} />);
      fireEvent.click(
        screen.getByRole("button", { name: "Expand all workspaces" }),
      );
      expect(storedDocument().expandedWorkspaces).toEqual(["/w/explicit"]);
    });
  });
});
