import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import type { AppConfig } from "../types/app-config";
import type { ApprovalRequestPayload } from "../types/approval";

// App-level wiring pin (issue #1746): the composer "@" file-reference root.
// `activeSessionWorkspaceRoot` (App.tsx) joins the active open session to the
// persisted session list by recipe path and reads its workspace field -- the
// only bridge from a session's bound workspace to the picker's file source.
// The hook and panel layers carry dense test surfaces, but this join had zero
// observation points: a field-name or join-key regression degrades "@" to
// dataset rows only, silently. The test pins the full chain (live sweep
// activates the session -> persisted metadata resolves the root -> the
// composer's file search receives it) through the rendered shell.

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({
    onDragDropEvent: () => Promise.resolve(() => {}),
  }),
}));

const { platformMock } = vi.hoisted(() => ({ platformMock: vi.fn<() => string>() }));
vi.mock("@tauri-apps/plugin-os", () => ({ platform: platformMock }));

import { buildTauriWindowMock } from "./setup/tauriWindowMock";

// The shell stub keeps jsdom off the real window bridge; no test here drives
// window-control clicks.
vi.mock("@tauri-apps/api/window", () => {
  const { module } = buildTauriWindowMock();
  return module;
});

// The same inline-content dropdown mock as the sidebar wiring suite: the
// re-adopted session's pane chrome reaches Radix menus, and the pin asserts
// nothing inside them.
vi.mock("@/components/ui/dropdown-menu", () => {
  function DropdownMenu({ children }: { children: ReactNode }) {
    return <div data-testid="dropdown-menu-root">{children}</div>;
  }
  function DropdownMenuTrigger({
    children,
    onClick,
    ...rest
  }: React.ComponentProps<"button"> & { children: ReactNode }) {
    return (
      <button type="button" onClick={onClick} {...rest}>
        {children}
      </button>
    );
  }
  function DropdownMenuContent({ children }: { children: ReactNode }) {
    return <div role="menu">{children}</div>;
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
  function DropdownMenuLabel({ children }: { children: ReactNode }) {
    return <div>{children}</div>;
  }
  function DropdownMenuSeparator() {
    return <div role="separator" />;
  }
  // The posture cascade's second level (issue #1639: the built-in segment
  // renders the menu too, so App-level mounts reach these): pass-through
  // divs -- this pin asserts nothing inside them.
  function DropdownMenuSub({ children }: { children: ReactNode }) {
    return <div>{children}</div>;
  }
  function DropdownMenuSubTrigger({ children }: { children: ReactNode }) {
    return <div>{children}</div>;
  }
  function DropdownMenuSubContent({ children }: { children: ReactNode }) {
    return <div>{children}</div>;
  }
  function DropdownMenuRadioGroup({ children }: { children: ReactNode }) {
    return <div role="group">{children}</div>;
  }
  function DropdownMenuRadioItem({ children }: { children: ReactNode }) {
    return <div role="menuitemradio">{children}</div>;
  }
  return {
    DropdownMenu,
    DropdownMenuTrigger,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuSub,
    DropdownMenuSubTrigger,
    DropdownMenuSubContent,
    DropdownMenuRadioGroup,
    DropdownMenuRadioItem,
  };
});

const { approvalCaptor } = vi.hoisted(() => ({
  approvalCaptor: { current: null as null | ((ev: ApprovalRequestPayload) => void) },
}));

vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  // The full AppConfig shape (the sidebar wiring suite's fixture): the
  // composer's provider picker dereferences provider.profiles, so a partial
  // object crashes the shell render.
  function appConfig(): AppConfig {
    return {
      format_version: 2,
      theme: "system" as const,
      locale: "en-US",
      engine: { memory_limit: "512MB", threads: 1, row_cap: 100, extension_channel: "off" },
      privacy: { send_samples: true },
      provider: {
        profiles: [
          {
            id: "default",
            display_name: "Anthropic",
            protocol: "anthropic",
            base_url: "https://api.anthropic.com",
            model: "claude-sonnet-4-6",
          },
        ],
        active_profile: "default",
      },
      export: { last_dir: null, default_format: "csv" },
      tunables: { window_turns: 6, result_count_cap: 12 },
      shell: { sidebar_collapsed: false },
      cli_tools: { tools: [] },
      mcp_servers: { servers: [] },
      sessions_dir: null,
      default_runtime: { kind: "built_in" },
      last_model_postures: {},
      enabled_agents: [],
      materialized_builtin_agents: [],
      disabled_skills: [],
      memory_extraction_profile: null,
    };
  }
  return {
    ...actual,
    listLiveSessions: vi.fn(async () => []),
    closeSession: vi.fn(async () => false),
    listSessions: vi.fn(async () => []),
    // The composer reads this test pins (ADR-0160 D3/D4).
    listMentionDatasets: vi.fn(async () => []),
    listWorkspaceDatasets: vi.fn(async () => []),
    searchWorkspaceReferences: vi.fn(async () => []),
    // The re-adopted session mounts a SessionPane; its per-pane listeners and
    // composer reads must stay off the real Tauri bridge.
    onTurnProgress: vi.fn(async () => () => {}),
    onSessionNamed: vi.fn(async () => () => {}),
    getAuthorizationMode: vi.fn(async () => "per_call" as const),
    setAuthorizationMode: vi.fn(async () => {}),
    listSkills: vi.fn(async () => ({ skills: [], ignored: [] })),
    activeDataset: vi.fn(async () => null),
    conversation: vi.fn(async () => []),
    readRows: vi.fn(),
    getProviderConfig: vi.fn(async () => ({
      base_url: "https://api.anthropic.com",
      model: "claude-sonnet-4-6",
      has_key: false,
      keychain_fault: null,
    })),
    getAppConfig: vi.fn(async () => appConfig()),
    onApprovalRequest: vi.fn(async (cb: (ev: ApprovalRequestPayload) => void) => {
      approvalCaptor.current = cb;
      return () => {};
    }),
    onApprovalResolved: vi.fn(async () => () => {}),
    onApprovalAbandoned: vi.fn(async () => () => {}),
    respondToolApproval: vi.fn(async () => {}),
    onTrayOpenSession: vi.fn(async () => () => {}),
    onTrayNewSession: vi.fn(async () => () => {}),
  };
});

import App from "../App";
import {
  listLiveSessions,
  listMentionDatasets,
  listSessions,
  searchWorkspaceReferences,
} from "../api";
import type { LiveSessionEntry } from "../api";
import type { SessionMetadata } from "../types/session";

describe("App composer file-reference wiring (issue #1746)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    platformMock.mockReturnValue("windows");
    approvalCaptor.current = null;
    vi.stubGlobal("navigator", { language: "en-US" });
  });

  it("feeds the active session's bound workspace root to the @ file search", async () => {
    const recipePath = "/x/sess-1.recipe.json";
    vi.mocked(listLiveSessions).mockResolvedValue([
      {
        session_id: "sess-1",
        recipe_path: recipePath,
        session_name: "Wired one",
        in_flight: false,
      } satisfies LiveSessionEntry,
    ]);
    vi.mocked(listSessions).mockResolvedValue([
      {
        recipe_path: recipePath,
        display_name: "Wired one",
        last_modified_at: 0,
        source_summary: {
          first_source_name: null,
          source_count: 0,
          turn_count: 0,
        },
        format_version: 1,
        pinned: false,
        archived: false,
        workspace: "/bound/ws",
      } satisfies SessionMetadata,
    ]);
    render(<App />);

    // The re-adoption sweep activates the open session; its pane and
    // composer mount. The name shows in both the sidebar row and the pane
    // header, so the match set spans both (the sidebar suite's convention).
    await waitFor(() =>
      expect(screen.getAllByText("Wired one").length).toBeGreaterThan(0),
    );
    const textarea = screen.getByRole("textbox", { name: "Question" });
    fireEvent.change(textarea, {
      target: { value: "@", selectionStart: 1, selectionEnd: 1 },
    });

    // The picker's file source carries the persisted metadata's workspace --
    // the join by recipe path is the bridge under test.
    await waitFor(() =>
      expect(searchWorkspaceReferences).toHaveBeenCalledWith(
        "/bound/ws",
        "",
        50,
      ),
    );
  });

  it("keeps the file source closed when the active session has no workspace", async () => {
    vi.mocked(listLiveSessions).mockResolvedValue([
      {
        session_id: "sess-1",
        recipe_path: "/x/sess-1.recipe.json",
        session_name: "Pure chat",
        in_flight: false,
      } satisfies LiveSessionEntry,
    ]);
    vi.mocked(listSessions).mockResolvedValue([
      {
        recipe_path: "/x/sess-1.recipe.json",
        display_name: "Pure chat",
        last_modified_at: 0,
        source_summary: {
          first_source_name: null,
          source_count: 0,
          turn_count: 0,
        },
        format_version: 1,
        pinned: false,
        archived: false,
        workspace: null,
      } satisfies SessionMetadata,
    ]);
    render(<App />);

    const textarea = await screen.findByRole("textbox");
    fireEvent.change(textarea, {
      target: { value: "@", selectionStart: 1, selectionEnd: 1 },
    });

    // Dataset rows may load, but the file half never fires: a null root
    // keeps the picker on dataset candidates only (ADR-0160 D4). The dataset
    // read landing proves the "@" open actually ran before the negative.
    await waitFor(() => expect(listMentionDatasets).toHaveBeenCalled());
    expect(searchWorkspaceReferences).not.toHaveBeenCalled();
  });
});
