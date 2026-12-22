import { useState } from "react";
import { beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import * as dialogPlugin from "@tauri-apps/plugin-dialog";
import { SettingsView } from "../SettingsView";
import {
  listProviderProfiles,
  setProfileKey,
  testProfile,
  setSessionsDir,
  getSessionsDir,
  getAppConfig,
  setDefaultRuntime,
  listAdapters,
  rescanAdapters,
  listSkills,
  getSkillsDir,
  rescanBuiltinCliTools,
  previewPluginLocalDir,
  installPluginLocalDir,
  listPlugins,
} from "../../../api";
import type { AppConfig } from "../../../types/app-config";
import type { InstallReport, PluginPreview } from "../../../types/plugins";
import type { AdapterEntry } from "../../../types/runtime";
import type { SettingsSection, WorkspaceExitIntent } from "../sections";
import { chooseOption, openSelect, renderSettings } from "./helpers";
import { baseAppConfig, scanResult } from "../../../test-fixtures";

// SettingsView reaches the per-profile keychain surface (issue #153); mock the
// IPC functions so the view never hits Tauri. listProviderProfiles feeds the
// Profiles pane key-status overlay; setProfileKey feeds the immediate key IPC
// (ADR-0029 one-shot); testProfile feeds the add-mode probe (issue #735 --
// asserted at the integration level, one hop above ProviderFields' own pins).
// listAdapters / rescanAdapters feed the Runtime section's Local CLI tab
// (issue #489) -- always mounted, so must resolve in every test.
vi.mock("../../../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../api")>();
  return {
    ...actual,
    listProviderProfiles: vi.fn(),
    setProfileKey: vi.fn(),
    clearProfileKey: vi.fn(),
    testProfile: vi.fn(),
    setSessionsDir: vi.fn(),
    getSessionsDir: vi.fn(),
    getAppConfig: vi.fn(),
    setDefaultRuntime: vi.fn(),
    listAdapters: vi.fn(),
    rescanAdapters: vi.fn(),
    // The skills pane's mount reads (issue #1039's New-exit render-through
    // pin): bare mocks -- the pane mounts on demand, so a test that visits
    // it resolves these itself (today only the New-exit pin does).
    listSkills: vi.fn(),
    getSkillsDir: vi.fn(),
    rescanBuiltinCliTools: vi.fn(),
    // The MCP pane reads the plugin listing for owner annotations (#1757);
    // a bare mock keeps an unvisited pane from touching Tauri.
    listPlugins: vi.fn(),
    // The plugins pane's install flow (issue #1757 refresh guard tests).
    previewPluginLocalDir: vi.fn(),
    installPluginLocalDir: vi.fn(),
  };
});

// The sessions-dir row uses the directory picker + opener plugins (issue #452).
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({
  revealItemInDir: vi.fn(),
  openPath: vi.fn(),
}));

// The single write path the view awaits; typed so a commit mock is assignable to
// the onCommitAppConfig prop and its .mock.calls stay typed.
type CommitFn = (cfg: AppConfig) => Promise<void>;

// Controlled-section harness (issue #288): owns the section the way the shell
// does (useState + onSectionChange), so the controlled section prop is exercised
// exactly as in production. initialSection seeds the first render.
function SettingsViewHarness({
  appConfig,
  onCommitAppConfig,
  onReplaceAppConfig,
  onSessionsDirChanged,
  onDefaultRuntimeChanged,
  onCliToolsChanged,
  onClose,
  initialSection,
}: {
  appConfig: AppConfig;
  onCommitAppConfig: Mock<CommitFn>;
  onReplaceAppConfig: (cfg: AppConfig) => void;
  onSessionsDirChanged: (cfg: AppConfig) => void;
  onDefaultRuntimeChanged: (cfg: AppConfig) => void;
  onCliToolsChanged: (cfg: AppConfig) => void;
  onClose: () => void;
  initialSection: SettingsSection;
}) {
  const [section, setSection] = useState<SettingsSection>(initialSection);
  return (
    <SettingsView
      collapsed={false}
      appConfig={appConfig}
      section={section}
      onSectionChange={setSection}
      onCommitAppConfig={onCommitAppConfig}
      onReplaceAppConfig={onReplaceAppConfig}
      onSessionsDirChanged={onSessionsDirChanged}
      onDefaultRuntimeChanged={onDefaultRuntimeChanged}
      onCliToolsChanged={onCliToolsChanged}
      onClose={onClose}
    />
  );
}

describe("SettingsView (ADR-0075 per-control persistence + rail chrome)", () => {
  const baseConfig = baseAppConfig({
    engine: { memory_limit: "512MB", threads: 2, row_cap: 1000, extension_channel: "off" },
    provider: {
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
    },
    tunables: { window_turns: 10, result_count_cap: 30 },
  });
  const profileKeysDefault = [{ profile_id: "default", has_key: false, keychain_fault: null }];

  const twoProfileConfig: AppConfig = {
    ...baseConfig,
    provider: {
      profiles: [
        baseConfig.provider.profiles[0],
        {
          id: "second",
          display_name: "GLM",
          protocol: "openai",
          base_url: "https://open.bigmodel.cn/api/paas/v4",
          model: "glm-4",
        },
      ],
      active_profile: "default",
    },
  };
  const twoProfileKeys = [
    { profile_id: "default", has_key: false, keychain_fault: null },
    { profile_id: "second", has_key: false, keychain_fault: null },
  ];

  // ADR-0098 Decision 1: the zero-profile state is a legal persisted posture.
  const zeroProfileConfig: AppConfig = {
    ...baseConfig,
    provider: { profiles: [], active_profile: null },
  };

  // Fixture adapters for the Local CLI tab (issue #489). Always mounted, so
  // every test must have the mock resolve.
  const mockAdapters: AdapterEntry[] = [
    { id: "qwen-code", display_name: "qwen-code", detected: true, binary_path: "/usr/local/bin/qwen", stream_format: "acp" },
    { id: "antigravity-cli", display_name: "antigravity-cli", detected: false, binary_path: null, stream_format: "acp" },
  ];

  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(listProviderProfiles).mockResolvedValue(profileKeysDefault);
    vi.mocked(getSessionsDir).mockResolvedValue("/home/user/Documents/TOPTOPDuck/sessions");
    vi.mocked(listAdapters).mockResolvedValue(mockAdapters);
    vi.mocked(rescanAdapters).mockResolvedValue(mockAdapters);
    vi.mocked(testProfile).mockResolvedValue({ kind: "Ok", data: { models: [] } });
  });

  // Shared render harness: SettingsView requires a controlled section (issue
  // #288: the section is shell-owned so the back/forward history can restore
  // it; SettingsViewHarness owns it with useState the way the shell does).
  // Returns the RTL result + the seam mocks.
  function renderView({
    appConfig = baseConfig,
    onCommitAppConfig = vi.fn<CommitFn>().mockResolvedValue(undefined),
    onReplaceAppConfig = vi.fn(),
    onSessionsDirChanged = vi.fn(),
    onDefaultRuntimeChanged = vi.fn(),
    onCliToolsChanged = vi.fn(),
    onClose = vi.fn(),
    initialSection = "general",
  }: {
    appConfig?: AppConfig;
    onCommitAppConfig?: Mock<CommitFn>;
    onReplaceAppConfig?: (cfg: AppConfig) => void;
    onSessionsDirChanged?: (cfg: AppConfig) => void;
    onDefaultRuntimeChanged?: (cfg: AppConfig) => void;
    onCliToolsChanged?: (cfg: AppConfig) => void;
    onClose?: (intent?: WorkspaceExitIntent) => void;
    initialSection?: SettingsSection;
  } = {}) {
    const result = renderSettings(
      <SettingsViewHarness
        appConfig={appConfig}
        onCommitAppConfig={onCommitAppConfig}
        onReplaceAppConfig={onReplaceAppConfig}
        onSessionsDirChanged={onSessionsDirChanged ?? (() => undefined)}
        onDefaultRuntimeChanged={onDefaultRuntimeChanged}
        onCliToolsChanged={onCliToolsChanged}
        onClose={onClose}
        initialSection={initialSection}
      />,
    );
    return { ...result, onCommitAppConfig, onClose };
  }

  // openSelect / chooseOption (Radix jsdom interaction) live in ./helpers,
  // shared with the DefaultRuntimeControl + RuntimeSection suites.

  // The runtime pane may carry more than one Save row (profiles + default
  // runtime); the enabled one is the row under test.
  function enabledSave(): HTMLButtonElement {
    return screen.getAllByRole("button", { name: "Save" }).find(
      (b) => !(b as HTMLButtonElement).disabled,
    ) as HTMLButtonElement;
  }

  // The General pane carries three Save-named buttons since the Tunables card
  // (#1449): the two field saves plus the sessions-dir draft commit. The
  // sessions-dir one lives in the row that owns the Browse… trigger.
  function sessionsDirSave(): HTMLButtonElement {
    const row = screen.getByText("Browse…").closest(
      "[data-slot='settings-row']",
    ) as HTMLElement;
    return within(row).getByRole("button", { name: "Save" });
  }

  // A tunables field's Save, scoped by the row's input so the other
  // Save-named buttons on the pane stay out of the query.
  function tunablesSave(field: HTMLElement): HTMLButtonElement {
    const row = field.closest("[data-slot='settings-row']") as HTMLElement;
    return within(row).getByRole("button", { name: "Save" });
  }

  // --- General pane: immediate-commit selects (no Save) --------------------

  it("renders theme + language selects on the General pane", async () => {
    renderView();
    expect(await screen.findByRole("combobox", { name: "Theme" })).toBeInTheDocument();
    expect(screen.getByRole("combobox", { name: "Language" })).toBeInTheDocument();
  });

  it("selecting a theme commits immediately (no Save button, ADR-0075 case a)", async () => {
    const { onCommitAppConfig } = renderView();
    openSelect(screen.getByRole("combobox", { name: "Theme" }));
    chooseOption("Dark");
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    expect(onCommitAppConfig.mock.calls[0][0].theme).toBe("dark");
    // The rest of the config round-trips unchanged.
    expect(onCommitAppConfig.mock.calls[0][0].engine).toEqual(baseConfig.engine);
    // The theme row itself has no Save button (ADR-0075 case a): the Save
    // buttons on this pane belong to the sessions-dir row and the Tunables
    // card, neither of which lives inside the theme row.
    const themeRow = screen.getByRole("combobox", { name: "Theme" }).closest(
      "[data-slot='settings-row']",
    ) as HTMLElement;
    expect(within(themeRow).queryByRole("button", { name: "Save" })).not.toBeInTheDocument();
  });

  it("a failed immediate commit surfaces an inline error (revert-on-fail)", async () => {
    // The commit rejects once; the compensating revert write then succeeds,
    // keeping this test on the single-failure path (the double-failure
    // branch is pinned separately below).
    const onCommitAppConfig = vi
      .fn<CommitFn>()
      .mockRejectedValueOnce(new Error("disk full"))
      .mockResolvedValue(undefined);
    renderView({ onCommitAppConfig });
    openSelect(screen.getByRole("combobox", { name: "Theme" }));
    chooseOption("Dark");
    expect(await screen.findByText("disk full")).toBeInTheDocument();
    // Single failure: the compensating write landed, so the disk re-read
    // must not fire.
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(2));
    expect(vi.mocked(getAppConfig)).not.toHaveBeenCalled();
  });

  it("a double-failed commit re-reads the disk truth instead of diverging (#659)", async () => {
    // Both the commit and its compensating write reject: the disk value is
    // then unknown (the first write may have landed despite rejecting), so
    // the view re-reads it and feeds the disk config through
    // onReplaceAppConfig -- the control shows what is stored, not a
    // silently divergent pre-commit snapshot.
    const diskConfig = {
      ...baseConfig,
      theme: "dark" as const,
      // A field the pre-commit snapshot does NOT carry, so the third
      // commit's payload can prove which config it derived from.
      engine: { ...baseConfig.engine, threads: 8 },
    };
    let calls = 0;
    const onCommitAppConfig = vi.fn<CommitFn>().mockImplementation(() => {
      calls += 1;
      return calls <= 2
        ? Promise.reject(new Error("write broken"))
        : Promise.resolve();
    });
    vi.mocked(getAppConfig).mockResolvedValue(diskConfig);
    const onReplaceAppConfig = vi.fn();

    renderView({ onCommitAppConfig, onReplaceAppConfig });

    openSelect(screen.getByRole("combobox", { name: "Theme" }));
    chooseOption("Dark");

    // The commit + its compensating revert both fired (and both rejected).
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(2));
    await waitFor(() =>
      expect(onReplaceAppConfig).toHaveBeenCalledWith(diskConfig),
    );
    // The surfaced error stays the user-facing signal.
    expect(await screen.findByText("write broken")).toBeInTheDocument();

    // The re-read re-syncs the commit chain's mirror too: the NEXT commit
    // derives from the disk config (threads 8), not the stale pre-commit
    // snapshot (threads 2) -- deleting the latestRef sync would pass every
    // assertion above while reintroducing the divergence.
    openSelect(screen.getByRole("combobox", { name: "Theme" }));
    chooseOption("Light");
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(3));
    expect(onCommitAppConfig.mock.calls[2][0].theme).toBe("light");
    expect(onCommitAppConfig.mock.calls[2][0].engine.threads).toBe(8);
  });

  // --- Post-install config refresh guard (issue #1757) ---------------------

  const pluginPreviewFixture: PluginPreview = {
    suggested_name: "Data Tools",
    slug: "data-tools",
    slug_error: null,
    skills: [
      {
        dir: "sql",
        name: "sql-coach",
        description: "Coach SQL.",
        skip_reason: null,
      },
    ],
    mcp_servers: [],
    unsupported: [],
    conflicts: [],
  };

  const installReportFixture: InstallReport = {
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
    skipped: [],
  };

  it("derives the next commit from disk after a failed post-install re-read (#1757)", async () => {
    // The install IPC succeeded but the config re-read behind it failed:
    // the in-memory snapshot lags disk. A commit derived from that snapshot
    // would write the stale FULL config back and delete the freshly
    // installed components -- the guard must re-read disk before deriving.
    const diskConfig = {
      ...baseConfig,
      theme: "dark" as const,
      // A field the stale snapshot does NOT carry, proving which config
      // the commit payload derived from.
      engine: { ...baseConfig.engine, threads: 8 },
    };
    vi.mocked(listPlugins).mockResolvedValue({ plugins: [], error: null });
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/data-tools");
    vi.mocked(previewPluginLocalDir).mockResolvedValue(pluginPreviewFixture);
    vi.mocked(installPluginLocalDir).mockResolvedValue(installReportFixture);
    vi.mocked(getAppConfig)
      .mockRejectedValueOnce(new Error("read failed after install"))
      .mockResolvedValue(diskConfig);
    const onCommitAppConfig = vi.fn<CommitFn>().mockResolvedValue(undefined);

    renderView({ onCommitAppConfig, initialSection: "plugins" });
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );
    await within(await screen.findByRole("dialog")).findByText("Skills");
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(vi.mocked(installPluginLocalDir)).toHaveBeenCalled(),
    );
    // The post-install re-read failed and flagged the snapshot stale.
    await waitFor(() =>
      expect(vi.mocked(getAppConfig)).toHaveBeenCalledTimes(1),
    );

    fireEvent.click(screen.getByRole("button", { name: "General" }));
    openSelect(screen.getByRole("combobox", { name: "Theme" }));
    chooseOption("Dark");

    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    expect(onCommitAppConfig.mock.calls[0][0].theme).toBe("dark");
    // The payload carries the disk-only field: the commit derived from the
    // re-read config, not the stale pre-install snapshot (threads 2).
    expect(onCommitAppConfig.mock.calls[0][0].engine.threads).toBe(8);
  });

  it("refuses a commit while the post-install re-read keeps failing (#1757)", async () => {
    vi.mocked(listPlugins).mockResolvedValue({ plugins: [], error: null });
    vi.mocked(dialogPlugin.open).mockResolvedValue("/tmp/data-tools");
    vi.mocked(previewPluginLocalDir).mockResolvedValue(pluginPreviewFixture);
    vi.mocked(installPluginLocalDir).mockResolvedValue(installReportFixture);
    vi.mocked(getAppConfig).mockRejectedValue(
      new Error("read failed after install"),
    );
    const onCommitAppConfig = vi.fn<CommitFn>().mockResolvedValue(undefined);

    renderView({ onCommitAppConfig, initialSection: "plugins" });
    fireEvent.click(
      await screen.findByRole("button", { name: "Install from folder…" }),
    );
    await within(await screen.findByRole("dialog")).findByText("Skills");
    fireEvent.click(screen.getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(vi.mocked(getAppConfig)).toHaveBeenCalledTimes(1),
    );

    fireEvent.click(screen.getByRole("button", { name: "General" }));
    openSelect(screen.getByRole("combobox", { name: "Theme" }));
    chooseOption("Dark");

    // The re-read still fails: the commit is refused instead of deriving
    // from a snapshot that may lag disk, and the error is surfaced.
    expect(
      await screen.findByText("read failed after install"),
    ).toBeInTheDocument();
    expect(onCommitAppConfig).not.toHaveBeenCalled();
  });

  // --- Sessions directory row (issue #452) ---------------------------------

  it("displays the backend-resolved sessions directory on mount", async () => {
    renderView();
    expect(
      await screen.findByText("/home/user/Documents/TOPTOPDuck/sessions"),
    ).toBeInTheDocument();
  });

  it("Save is disabled until Browse picks a directory", async () => {
    renderView();
    await screen.findByText("/home/user/Documents/TOPTOPDuck/sessions");
    expect(sessionsDirSave()).toBeDisabled();
  });

  it("Browse + Save calls setSessionsDir and syncs state", async () => {
    const onSessionsDirChanged = vi.fn();
    const updatedConfig: AppConfig = { ...baseConfig, sessions_dir: "/new/sessions" };
    vi.mocked(dialogPlugin.open).mockResolvedValue("/new/sessions");
    vi.mocked(setSessionsDir).mockResolvedValue(updatedConfig);

    renderView({ onSessionsDirChanged });
    await screen.findByText("/home/user/Documents/TOPTOPDuck/sessions");

    fireEvent.click(screen.getByRole("button", { name: "Browse…" }));
    await waitFor(() => expect(vi.mocked(dialogPlugin.open)).toHaveBeenCalled());
    // Save becomes enabled after picking a directory.
    expect(sessionsDirSave()).not.toBeDisabled();

    fireEvent.click(sessionsDirSave());
    await waitFor(() => expect(vi.mocked(setSessionsDir)).toHaveBeenCalledWith("/new/sessions"));
    await waitFor(() => expect(onSessionsDirChanged).toHaveBeenCalledWith(updatedConfig));
  });

  it("a failed Save surfaces an inline error and keeps the draft for retry", async () => {
    vi.mocked(dialogPlugin.open).mockResolvedValue("/bad/path");
    vi.mocked(setSessionsDir).mockRejectedValue(new Error("not writable"));

    renderView();
    await screen.findByText("/home/user/Documents/TOPTOPDuck/sessions");

    fireEvent.click(screen.getByRole("button", { name: "Browse…" }));
    await waitFor(() => expect(vi.mocked(dialogPlugin.open)).toHaveBeenCalled());
    fireEvent.click(sessionsDirSave());
    expect(await screen.findByText("not writable")).toBeInTheDocument();
    // Draft is retained so the user can retry.
    expect(sessionsDirSave()).not.toBeDisabled();
  });

  it("ESC is blocked while a sessions-dir Save IPC is in flight", async () => {
    const updatedConfig: AppConfig = { ...baseConfig, sessions_dir: "/new/sessions" };
    vi.mocked(dialogPlugin.open).mockResolvedValue("/new/sessions");

    let resolveSave!: (cfg: AppConfig) => void;
    vi.mocked(setSessionsDir).mockImplementation(
      () => new Promise<AppConfig>((resolve) => { resolveSave = resolve; }),
    );

    const { onClose } = renderView();
    await screen.findByText("/home/user/Documents/TOPTOPDuck/sessions");
    fireEvent.click(screen.getByRole("button", { name: "Browse…" }));
    await waitFor(() => expect(vi.mocked(dialogPlugin.open)).toHaveBeenCalled());
    fireEvent.click(sessionsDirSave());
    await waitFor(() => expect(vi.mocked(setSessionsDir)).toHaveBeenCalled());

    // ESC must be blocked while the sessions-dir IPC is in flight (I-2).
    fireEvent.keyDown(window, { key: "Escape" });
    await new Promise((r) => setTimeout(r, 0));
    expect(onClose).not.toHaveBeenCalled();

    // Once the IPC settles, ESC closes.
    resolveSave(updatedConfig);
    await new Promise((r) => setTimeout(r, 0));
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  // --- General pane: Tunables card (issue #1449) -----------------------------

  it("tunables fields save independently through the shared commit path", async () => {
    const { onCommitAppConfig } = renderView();
    // The card renders on the General pane seeded from the stored config.
    const windowTurns = screen.getByRole("spinbutton", { name: "Recent-turn window" });
    const cap = screen.getByRole("spinbutton", { name: "Data result cap" });
    expect(windowTurns).toHaveValue(10);
    expect(cap).toHaveValue(30);
    fireEvent.change(cap, { target: { value: "5" } });
    fireEvent.change(windowTurns, { target: { value: "7" } });
    // Each field's Save commits only that field, read-modify-write over the
    // latest config (the Engine pane precedent) via the same onCommit path —
    // the unsaved sibling draft (5) must not smuggle along with the save.
    fireEvent.click(tunablesSave(windowTurns));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    const committed = onCommitAppConfig.mock.calls[0][0];
    expect(committed.tunables.window_turns).toBe(7);
    expect(committed.tunables.result_count_cap).toBe(30);
    expect(committed.theme).toBe(baseConfig.theme);
  });

  it("invalid tunables saves clamp to 1 and floor fractions at the save boundary", async () => {
    const { onCommitAppConfig } = renderView();
    const cap = screen.getByRole("spinbutton", { name: "Data result cap" });
    // The field stays clearable while editing; only the commit clamps.
    fireEvent.change(cap, { target: { value: "" } });
    expect((cap as HTMLInputElement).value).toBe("");
    for (const [i, [raw, expected]] of [["", 1], ["0", 1], ["-3", 1], ["2.7", 2]].entries()) {
      fireEvent.change(cap, { target: { value: raw } });
      fireEvent.click(tunablesSave(cap));
      await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(i + 1));
      expect(onCommitAppConfig.mock.calls[i][0].tunables.result_count_cap).toBe(expected);
    }
  });

  it("an in-flight tunables save locks the card and swaps only its own label", async () => {
    let resolveCommit: () => void = () => {};
    const onCommitAppConfig = vi.fn<CommitFn>().mockImplementation(
      () => new Promise<void>((resolve) => { resolveCommit = resolve; }),
    );
    renderView({ onCommitAppConfig });
    const windowTurns = screen.getByRole("spinbutton", { name: "Recent-turn window" });
    const cap = screen.getByRole("spinbutton", { name: "Data result cap" });
    const windowRow = windowTurns.closest("[data-slot='settings-row']") as HTMLElement;
    const capRow = cap.closest("[data-slot='settings-row']") as HTMLElement;
    fireEvent.change(windowTurns, { target: { value: "7" } });
    fireEvent.click(tunablesSave(windowTurns));
    // While the commit is pending the whole card is locked; only the
    // in-flight field's button swaps to Saving (the sibling keeps Save).
    expect(windowTurns).toBeDisabled();
    expect(cap).toBeDisabled();
    expect(within(windowRow).getByRole("button", { name: "Saving…" })).toBeDisabled();
    expect(within(capRow).getByRole("button", { name: "Save" })).toBeDisabled();
    // The manual resolver only binds once the pending commit has actually
    // reached the mock, so let the click's microtasks run before resolving.
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    resolveCommit();
    await waitFor(() =>
      expect(within(windowRow).getByRole("button", { name: "Save" })).toBeEnabled());
  });

  it("a failed tunables save surfaces an inline error and keeps the draft", async () => {
    const onCommitAppConfig = vi.fn<CommitFn>().mockRejectedValue(new Error("read-only"));
    const { onClose } = renderView({ onCommitAppConfig });
    const windowTurns = screen.getByRole("spinbutton", { name: "Recent-turn window" });
    fireEvent.change(windowTurns, { target: { value: "7" } });
    fireEvent.click(tunablesSave(windowTurns));
    expect(await screen.findByText("read-only")).toBeInTheDocument();
    // The typed draft survives for retry (the committed value was never
    // touched) and the failure never closes the view.
    expect(windowTurns).toHaveValue(7);
    expect(onClose).not.toHaveBeenCalled();
  });

  it("a failed tunables save recovers for a retry that clears the error", async () => {
    const onCommitAppConfig = vi.fn<CommitFn>()
      .mockRejectedValueOnce(new Error("read-only"))
      .mockResolvedValue(undefined);
    renderView({ onCommitAppConfig });
    const windowTurns = screen.getByRole("spinbutton", { name: "Recent-turn window" });
    fireEvent.change(windowTurns, { target: { value: "7" } });
    fireEvent.click(tunablesSave(windowTurns));
    expect(await screen.findByText("read-only")).toBeInTheDocument();
    // The card unlocks after the failure: the same Save is clickable again
    // and the successful retry clears the error surface.
    fireEvent.click(tunablesSave(windowTurns));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(screen.queryByText("read-only")).not.toBeInTheDocument());
    expect(windowTurns).toBeEnabled();
  });

  it("tunables drafts re-seed from the stored config on every pane mount", async () => {
    renderView();
    const windowTurns = screen.getByRole("spinbutton", { name: "Recent-turn window" });
    // An unsaved edit is local draft state only: leaving the pane unmounts
    // it, and returning re-seeds from the stored config.
    fireEvent.change(windowTurns, { target: { value: "7" } });
    fireEvent.click(screen.getByRole("button", { name: "Analysis Engine" }));
    fireEvent.click(screen.getByRole("button", { name: "General" }));
    expect(screen.getByRole("spinbutton", { name: "Recent-turn window" })).toHaveValue(10);
    expect(screen.getByRole("spinbutton", { name: "Data result cap" })).toHaveValue(30);
  });

  it("the Tunables rows carry their semantics as persistent description lines", async () => {
    renderView();
    // Each row's semantics stays as its description line (the Engine pane's
    // posture); there is no separate disclosure line under the card.
    expect(screen.getByText(/earlier turns fold into a question summary/)).toBeInTheDocument();
    expect(screen.getByText(/the oldest unused ones are cleaned up/)).toBeInTheDocument();
    // The pane description covers the pane's actual contents (#1449 rider).
    expect(screen.getByText(/language, and system settings/)).toBeInTheDocument();
  });

  // --- Default runtime row (issue #571) -------------------------------------

  it("a default-runtime Save calls setDefaultRuntime and feeds the returned config through onDefaultRuntimeChanged", async () => {
    // Pins the SettingsView wiring: the shell callback receives the config
    // the write IPC returned, through the latestRef-syncing wrapper (same
    // seam the sessions-dir Browse + Save test pins for its callback).
    const onDefaultRuntimeChanged = vi.fn();
    const updatedConfig: AppConfig = {
      ...baseConfig,
      default_runtime: { kind: "external", data: "qwen-code" },
    };
    vi.mocked(setDefaultRuntime).mockResolvedValue(updatedConfig);

    renderView({ initialSection: "runtime", onDefaultRuntimeChanged });
    const combobox = await screen.findByRole("combobox", { name: "Default runtime" });
    await waitFor(() => expect(combobox).toHaveTextContent("Built-in"));

    openSelect(combobox);
    chooseOption("qwen-code");
    fireEvent.click(enabledSave());

    await waitFor(() =>
      expect(vi.mocked(setDefaultRuntime)).toHaveBeenCalledWith({
        kind: "external",
        data: "qwen-code",
      }),
    );
    await waitFor(() => expect(onDefaultRuntimeChanged).toHaveBeenCalledWith(updatedConfig));
  });

  it("ESC is blocked while a default-runtime Save IPC is in flight", async () => {
    // Pins the defaultRuntime busy-channel registration in the close guard
    // (ADR-0075): while the write IPC is in flight, ESC must not close.
    let resolveSave!: (cfg: AppConfig) => void;
    vi.mocked(setDefaultRuntime).mockImplementation(
      () => new Promise<AppConfig>((resolve) => { resolveSave = resolve; }),
    );

    const { onClose } = renderView({ initialSection: "runtime" });
    const combobox = await screen.findByRole("combobox", { name: "Default runtime" });
    await waitFor(() => expect(combobox).toHaveTextContent("Built-in"));
    openSelect(combobox);
    chooseOption("qwen-code");
    fireEvent.click(enabledSave());
    await waitFor(() => expect(vi.mocked(setDefaultRuntime)).toHaveBeenCalled());

    fireEvent.keyDown(window, { key: "Escape" });
    await new Promise((r) => setTimeout(r, 0));
    expect(onClose).not.toHaveBeenCalled();

    // Once the IPC settles, ESC closes.
    resolveSave({ ...baseConfig, default_runtime: { kind: "external", data: "qwen-code" } });
    await new Promise((r) => setTimeout(r, 0));
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  it("overlapping commits serialize: a failed commit's revert lands before the next commit", async () => {
    // The first commit hangs until the test rejects it; the second change is
    // issued while the first is still in flight. The single-flight chain makes
    // the FIRST commit's compensating revert land as the second write and the
    // queued light commit as the third (concurrent commits could otherwise
    // diverge UI from disk when one fails mid-overlap).
    let rejectFirst!: (e: Error) => void;
    let first = true;
    const onCommitAppConfig = vi.fn<CommitFn>().mockImplementation(() => {
      if (first) {
        first = false;
        return new Promise<void>((_resolve, reject) => {
          rejectFirst = reject;
        });
      }
      return Promise.resolve();
    });
    renderView({ onCommitAppConfig });
    openSelect(screen.getByRole("combobox", { name: "Theme" }));
    chooseOption("Dark");
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    // A second change while the first commit is still pending.
    openSelect(screen.getByRole("combobox", { name: "Theme" }));
    chooseOption("Light");
    rejectFirst(new Error("disk full"));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(3));
    expect(onCommitAppConfig.mock.calls[0][0].theme).toBe("dark");
    // The compensating revert of the failed commit comes BEFORE the queued
    // light commit, which then reads the reverted (original) config.
    expect(onCommitAppConfig.mock.calls[1][0].theme).toBe("system");
    expect(onCommitAppConfig.mock.calls[2][0].theme).toBe("light");
    // The queued light commit succeeds, so the pane settles error-free on the
    // last successful value -- UI and disk converge (no split state).
    await waitFor(() => expect(screen.queryByText("disk full")).not.toBeInTheDocument());
  });

  // --- Engine pane: per-field explicit Save (ADR-0075 case c) --------------

  it("each engine field has its own Save that commits only that field", async () => {
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Analysis Engine" }));
    // The pane copy stays truthful (issue #741 flipped the #739 statement):
    // saved values now reach sessions -- as the snapshot taken at session
    // creation, so only sessions created after a change see it.
    expect(screen.getByText(/apply to sessions created afterwards/)).toBeInTheDocument();
    // Three independent Save buttons (memory limit / threads / row cap).
    expect(screen.getAllByRole("button", { name: "Save" })).toHaveLength(3);
    // Edit the threads input (the second spinbutton) and save just that field.
    fireEvent.change(screen.getAllByRole("spinbutton")[1], { target: { value: "8" } });
    fireEvent.click(screen.getAllByRole("button", { name: "Save" })[1]);
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    const committed = onCommitAppConfig.mock.calls[0][0];
    expect(committed.engine.threads).toBe(8);
    // The sibling fields are carried over from the latest config, untouched.
    expect(committed.engine.memory_limit).toBe("512MB");
    expect(committed.engine.row_cap).toBe(1000);
  });

  it("a failed engine save shows an inline error without closing", async () => {
    const onCommitAppConfig = vi.fn<CommitFn>().mockRejectedValue(new Error("read-only"));
    const { onClose } = renderView({ onCommitAppConfig });
    fireEvent.click(screen.getByRole("button", { name: "Analysis Engine" }));
    fireEvent.click(screen.getAllByRole("button", { name: "Save" })[0]);
    expect(await screen.findByText("read-only")).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });

  // --- Close / ESC contract (ADR-0075) -------------------------------------

  it("ESC closes when not busy", async () => {
    const { onClose } = renderView();
    await screen.findByRole("combobox", { name: "Theme" });
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(onClose).toHaveBeenCalled());
  });

  it("ESC is blocked while a commit is in flight", async () => {
    const onCommitAppConfig = vi
      .fn<CommitFn>()
      .mockImplementation(() => new Promise<void>(() => {}));
    const { onClose } = renderView({ onCommitAppConfig });
    fireEvent.click(screen.getByRole("button", { name: "Analysis Engine" }));
    fireEvent.click(screen.getAllByRole("button", { name: "Save" })[0]);
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    fireEvent.keyDown(window, { key: "Escape" });
    await new Promise((r) => setTimeout(r, 0));
    expect(onClose).not.toHaveBeenCalled();
  });

  it("ESC yields to the open delete-confirm dialog (view stays open)", async () => {
    vi.mocked(listProviderProfiles).mockResolvedValue(twoProfileKeys);
    const { onClose } = renderView({ appConfig: twoProfileConfig });
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "GLM" }));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await screen.findByRole("alertdialog");
    // ESC through the document so BOTH the dialog's dismiss handler and the
    // view's window listener receive it (bubbling, like a real keydown): the
    // dialog cancels the delete, the view must NOT also close (ADR-0075: a
    // confirm dialog owns window ESC).
    fireEvent.keyDown(document.body, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument());
    expect(onClose).not.toHaveBeenCalled();
    // A second ESC -- no dialog open any more -- closes the view.
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  it("ESC with a dirty invalid edit stays open on the flush error", async () => {
    const { onClose } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    const baseUrl = await screen.findByLabelText("Base URL");
    fireEvent.change(baseUrl, { target: { value: "ftp://nope" } });
    // ESC flushes the still-dirty draft; validation fails, so the view must
    // stay open on the surfaced error instead of unmounting it.
    fireEvent.keyDown(window, { key: "Escape" });
    expect(await screen.findByText("Base URL must use http or https.")).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("a key IPC started before a section switch still blocks ESC until it settles", async () => {
    // A deferred key IPC the test resolves, so a pane switch can happen
    // mid-flight: the Profiles pane -- and its local busy state -- unmounts,
    // but the close guard must keep blocking until the orphaned IPC settles
    // (ADR-0075: close blocked while ANY in-flight IPC).
    let resolveKey!: (value: boolean) => void;
    vi.mocked(setProfileKey).mockImplementation(
      () =>
        new Promise<boolean>((resolve) => {
          resolveKey = resolve;
        }),
    );
    const { onClose } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    await screen.findAllByText("Anthropic");
    fireEvent.change(screen.getByPlaceholderText("sk-ant-api03-…"), {
      target: { value: "sk-test-281" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Set key" }));
    await waitFor(() => expect(vi.mocked(setProfileKey)).toHaveBeenCalled());
    // Switch panes mid-IPC: the pane's controlsRef is cleared on unmount.
    fireEvent.click(screen.getByRole("button", { name: "General" }));
    fireEvent.keyDown(window, { key: "Escape" });
    await new Promise((r) => setTimeout(r, 0));
    expect(onClose).not.toHaveBeenCalled();
    // Once the IPC settles (its finally reports upward from the unmounted
    // pane), ESC closes.
    resolveKey(true);
    await new Promise((r) => setTimeout(r, 0));
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  });

  // --- Rail chrome: nav, footer gear ---------------------------------------

  it("switches panes via the icon rail nav", async () => {
    renderView();
    await screen.findByRole("combobox", { name: "Theme" });
    fireEvent.click(screen.getByRole("button", { name: "Analysis Engine" }));
    expect(screen.getAllByRole("button", { name: "Save" }).length).toBeGreaterThan(0);
    fireEvent.click(screen.getByRole("button", { name: "Privacy" }));
    expect(screen.getByRole("note")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    expect(await screen.findByRole("button", { name: "New profile" })).toBeInTheDocument();
  });

  it("the rail-top back button closes the view", async () => {
    const { onClose, container } = renderView();
    await screen.findByRole("combobox", { name: "Theme" });
    // The rail-top back button carries the settings-back hook class (distinct
    // from the gear, which shares its accessible name).
    fireEvent.click(container.querySelector(".settings-back") as HTMLElement);
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    // A plain exit carries no intent -- only the skills pane's New does
    // (issue #1040), and the shell must not stage from a plain exit.
    expect(onClose).toHaveBeenCalledWith(undefined);
  });

  // Focus restore (ADR-0065) + its pointer close exception: the opener is a
  // sidebar-gear stand-in focused before the overlay mounts, captured by the
  // view as the restore target. The harness never unmounts on close (the shell
  // owns that), so each test unmounts manually to fire the cleanup under test.
  function focusOpener(): HTMLElement {
    const opener = document.createElement("button");
    document.body.appendChild(opener);
    opener.focus();
    return opener;
  }

  it("a keyboard close restores focus to the opener on unmount", async () => {
    const opener = focusOpener();
    const { container, unmount } = renderView();
    await screen.findByRole("combobox", { name: "Theme" });
    fireEvent.click(container.querySelector(".settings-back") as HTMLElement);
    unmount();
    expect(document.activeElement).toBe(opener);
    opener.remove();
  });

  it("a pointer-initiated close skips the focus restore", async () => {
    // Radix Tooltip opens on any focus not mid-pointerdown, so refocusing a
    // tooltip-trigger opener after a mouse close strands its tooltip open
    // with no hover. The pointerdown (which jsdom's synthetic clicks never
    // fire) is what classifies the gesture as pointer-initiated.
    const opener = focusOpener();
    const { container, unmount } = renderView();
    await screen.findByRole("combobox", { name: "Theme" });
    const back = container.querySelector(".settings-back") as HTMLElement;
    fireEvent.pointerDown(back);
    fireEvent.click(back);
    unmount();
    // The commit's stated end state: the skipped restore leaves focus at
    // body, not merely off the opener.
    expect(document.activeElement).toBe(document.body);
    opener.remove();
  });

  // --- Skills pane: the New exit (issue #1033) ------------------------------

  it("New on the skills pane closes the overlay through the single close path, carrying the create intent", async () => {
    // The render-through pin (issue #1039): the prop-level call is pinned in
    // SkillsSection.test, but the SettingsView wiring itself -- render the
    // skills pane, click New, the busy-gated requestClose reaches onClose --
    // had no guard, so a wiring regression dodged every suite. Issue #1040
    // adds the intent payload: the shell stages skill-creator only from this
    // exit, so the intent must survive the busy-gated path.
    vi.mocked(listSkills).mockResolvedValue({ skills: [], ignored: [], root_error: null });
    vi.mocked(getSkillsDir).mockResolvedValue("/roots/skills");
    vi.mocked(rescanBuiltinCliTools).mockResolvedValue(scanResult());
    const { onClose } = renderView({ initialSection: "skills" });
    fireEvent.click(await screen.findByRole("button", { name: "New" }));
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
    expect(onClose).toHaveBeenCalledWith("new-skill");
  });

  // --- Profiles pane: auto-persist + structural ops (ADR-0075) -------------

  it("lists profiles with the Active badge", async () => {
    renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    // "Anthropic" appears in both the connection row and the list; the Active
    // badge is the list-level signal under test.
    await screen.findAllByText("Anthropic");
    expect(screen.getByText("Active")).toBeInTheDocument();
  });

  it("commit-on-blur persists an edited endpoint (no Save button)", async () => {
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    const baseUrl = await screen.findByLabelText("Base URL");
    fireEvent.change(baseUrl, { target: { value: "https://my-gw.example/v1" } });
    // Blur to a target outside the edit form fires the commit.
    fireEvent.blur(baseUrl, { relatedTarget: document.body });
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    const committed = onCommitAppConfig.mock.calls[0][0];
    expect(committed.provider.profiles[0].base_url).toBe("https://my-gw.example/v1");
    // Endpoint edit mode has no Save button of its own (commit-on-blur). The
    // only Save on this pane is the default-runtime row's (issue #571), which
    // stays disabled while it has no draft -- so no enabled Save is present.
    const saveButtons = screen.getAllByRole("button", { name: "Save" });
    expect(saveButtons.length).toBeGreaterThan(0);
    for (const b of saveButtons) expect(b).toBeDisabled();
  });

  it("an invalid base URL blocks the blur commit with a validation error", async () => {
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    const baseUrl = await screen.findByLabelText("Base URL");
    fireEvent.change(baseUrl, { target: { value: "ftp://nope" } });
    fireEvent.blur(baseUrl, { relatedTarget: document.body });
    expect(await screen.findByText("Base URL must use http or https.")).toBeInTheDocument();
    expect(onCommitAppConfig).not.toHaveBeenCalled();
  });

  it("reverting a bad edit to its committed value clears the field error on the follow-up blur", async () => {
    // Issue #735 review finding: commitDraft's clean-draft early return
    // skipped the field-error clearing, so a bad edit that was reverted kept
    // its error message and aria-invalid after the follow-up blur.
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    const baseUrl = await screen.findByLabelText("Base URL");
    fireEvent.change(baseUrl, { target: { value: "ftp://nope" } });
    fireEvent.blur(baseUrl, { relatedTarget: document.body });
    expect(await screen.findByText("Base URL must use http or https.")).toBeInTheDocument();
    // Back to the committed value -> blur -> the early return fires with the
    // draft clean: the error (and its aria-invalid) must not linger, and no
    // commit happens (nothing changed).
    fireEvent.change(baseUrl, { target: { value: "https://api.anthropic.com" } });
    fireEvent.blur(baseUrl, { relatedTarget: document.body });
    await waitFor(() =>
      expect(screen.queryByText("Base URL must use http or https.")).not.toBeInTheDocument(),
    );
    expect(baseUrl).not.toHaveAttribute("aria-invalid");
    expect(onCommitAppConfig).not.toHaveBeenCalled();
  });

  it("an empty model commits as the unpinned state with no field error (ADR-0154)", async () => {
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    const model = await screen.findByLabelText("Model (optional)");
    fireEvent.change(model, { target: { value: "" } });
    fireEvent.blur(model, { relatedTarget: document.body });
    // The optional model is no longer validated: clearing it commits the
    // profile with model null -- the honest "no pinned default" state the
    // turn resolves through a posture selection.
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    expect(onCommitAppConfig.mock.calls[0][0].provider.profiles[0].model).toBeNull();
    expect(model).not.toHaveAttribute("aria-invalid");
    expect(screen.queryByText("Model is required.")).not.toBeInTheDocument();
  });

  it("an open preset dropdown holds back the blur commit until the select closes", async () => {
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    const baseUrl = await screen.findByLabelText("Base URL");
    fireEvent.change(baseUrl, { target: { value: "https://my-gw.example/v1" } });
    // The listbox is portalized OUTSIDE the edit form's DOM subtree, so a blur
    // through it reads as a focus exit -- only the selectOpen guard holds the
    // commit back (ADR-0075: the endpoint fields are one commit unit, and the
    // user has not picked anything yet).
    const preset = screen.getByRole("combobox", { name: "Provider preset" });
    openSelect(preset);
    fireEvent.blur(baseUrl, { relatedTarget: document.body });
    expect(onCommitAppConfig).not.toHaveBeenCalled();
    // Closing the dropdown re-arms the capture; a genuine blur then commits.
    // Escape-dismiss rather than a re-pick: choosing the current preset name
    // APPLIES the preset (existing semantics), which would overwrite the
    // hand-typed base_url under test. Exactly one commit lands, carrying the
    // dirty value -- without the guard the held-back blur fires first.
    fireEvent.keyDown(screen.getByRole("listbox"), { key: "Escape" });
    fireEvent.blur(baseUrl, { relatedTarget: document.body });
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    const committed = onCommitAppConfig.mock.calls[0][0];
    expect(committed.provider.profiles[0].base_url).toBe("https://my-gw.example/v1");
  });

  it("an open delete-confirm dialog holds back the blur commit", async () => {
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    const baseUrl = await screen.findByLabelText("Base URL");
    fireEvent.change(baseUrl, { target: { value: "https://my-gw.example/v1" } });
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("alertdialog");
    // Focus moving into the portalized dialog reads as a form exit; the
    // confirmDeleteId guard holds the commit while the dialog owns the flow.
    fireEvent.blur(baseUrl, {
      relatedTarget: within(dialog).getByRole("button", { name: "Delete" }),
    });
    expect(onCommitAppConfig).not.toHaveBeenCalled();
    // Dismissing the dialog re-arms the capture; a genuine blur then commits.
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    fireEvent.blur(baseUrl, { relatedTarget: document.body });
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
  });

  it("Escape while a dropdown is open closes the dropdown, not the whole view", async () => {
    const { onClose } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    const preset = await screen.findByRole("combobox", { name: "Provider preset" });
    openSelect(preset);
    // Radix's DismissableLayer only preventDefaults the Escape it consumes
    // (never stopPropagation), so the keydown still reaches the window close
    // handler -- the pane's dialogOpen (folded with selectOpen) must yield.
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).not.toHaveBeenCalled();
  });

  it("add mode holds the profile in memory until the Create button commits it", async () => {
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    // Add mode: the create button appears and nothing is committed yet.
    const create = screen.getByRole("button", { name: "Create profile" });
    expect(onCommitAppConfig).not.toHaveBeenCalled();
    fireEvent.click(create);
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    const committed = onCommitAppConfig.mock.calls[0][0];
    expect(committed.provider.profiles).toHaveLength(2);
    expect(committed.provider.profiles[1].id).toBeTruthy();
    expect(committed.provider.profiles[1].protocol).toBe("anthropic");
  });

  it("add mode buffers the key; Create commits the profile first, then writes the key", async () => {
    vi.mocked(setProfileKey).mockResolvedValue(true);
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    // Typing the key fires NO keychain IPC before Create (the deferred posture
    // has no Set key button either).
    fireEvent.change(screen.getByPlaceholderText("sk-ant-api03-…"), {
      target: { value: "sk-with-create" },
    });
    expect(vi.mocked(setProfileKey)).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: "Set key" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Create profile" }));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    // The profile commit landed; the key write follows against its minted id.
    await waitFor(() =>
      expect(vi.mocked(setProfileKey)).toHaveBeenCalledWith(
        expect.any(String),
        "sk-with-create",
      ),
    );
    // Ordering invariant: commit FIRST, key write SECOND -- the reverse would
    // strand an orphaned keychain entry when the commit fails.
    expect(onCommitAppConfig.mock.invocationCallOrder[0]).toBeLessThan(
      vi.mocked(setProfileKey).mock.invocationCallOrder[0],
    );
  });

  it("an add-mode Test connection probes with the buffered draft key (issue #735)", async () => {
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    const keyInput = screen.getByPlaceholderText("sk-ant-api03-…");
    fireEvent.change(keyInput, {
      target: { value: " sk-add-probe " },
    });
    // Row order follows the dependency (issue #1654): the key row renders
    // before the model row, so a top-down add reads base URL -> key -> model.
    const modelInput = screen.getByLabelText("Model (optional)");
    expect(
      keyInput.compareDocumentPosition(modelInput) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Test connection" }));
    // The profile has no keychain entry yet, so the probe's only reachable
    // key is the buffered draft -- passed by ProfilesSection straight into
    // ProviderModelField, RAW (trim normalization is Rust-side,
    // resolve_probe_key). Edit mode's undefined fifth argument is pinned one
    // hop down in ProviderFields.test.tsx.
    await waitFor(() =>
      expect(vi.mocked(testProfile)).toHaveBeenCalledWith(
        expect.any(String),
        "anthropic",
        "https://api.anthropic.com",
        "claude-sonnet-4-6",
        " sk-add-probe ",
      ),
    );
    expect(onCommitAppConfig).not.toHaveBeenCalled();
  });

  it("cancelling an add with a typed key never writes the keychain (no orphaned entry)", async () => {
    renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    fireEvent.change(screen.getByPlaceholderText("sk-ant-api03-…"), {
      target: { value: "sk-then-cancel" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    // Back in edit mode with the profile list intact; nothing hit the keychain.
    expect(await screen.findByRole("button", { name: "New profile" })).toBeEnabled();
    expect(vi.mocked(setProfileKey)).not.toHaveBeenCalled();
  });

  it("a failed key write after a successful create keeps the profile selected and surfaces the error", async () => {
    vi.mocked(setProfileKey).mockRejectedValue(new Error("keychain locked"));
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    fireEvent.change(screen.getByPlaceholderText("sk-ant-api03-…"), {
      target: { value: "sk-fail-write" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create profile" }));
    // The profile commit landed exactly once; the failed key write neither
    // retries nor reverts it. The error surfaces at the pane bottom.
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(vi.mocked(setProfileKey)).toHaveBeenCalledTimes(1));
    expect(await screen.findByText("keychain locked")).toBeInTheDocument();
    // The created profile stays selected in edit mode, so the retry path is
    // the immediate edit-mode Set key (add mode has exited).
    expect(screen.getByRole("button", { name: "Delete" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Create profile" })).not.toBeInTheDocument();
    expect(onCommitAppConfig).toHaveBeenCalledTimes(1);
  });

  it("a typed key rides the stashed add draft: browse away and back keeps it", async () => {
    vi.mocked(setProfileKey).mockResolvedValue(true);
    const { onCommitAppConfig } = renderView({ appConfig: twoProfileConfig });
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    fireEvent.change(screen.getByPlaceholderText("sk-ant-api03-…"), {
      target: { value: "sk-stashed" },
    });
    // Browse away to an existing profile (the add draft stashes), then return.
    fireEvent.click(screen.getByRole("button", { name: "GLM" }));
    await waitFor(() =>
      expect(screen.getByLabelText("Base URL")).toHaveValue(
        twoProfileConfig.provider.profiles[1].base_url,
      ),
    );
    fireEvent.click(screen.getByRole("button", { name: "New profile" }));
    fireEvent.click(screen.getByRole("button", { name: "Create profile" }));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    // The stashed key survives the round trip and lands with the create.
    await waitFor(() =>
      expect(vi.mocked(setProfileKey)).toHaveBeenCalledWith(expect.any(String), "sk-stashed"),
    );
  });

  it("a fresh add after Cancel starts with an empty key buffer", async () => {
    vi.mocked(setProfileKey).mockResolvedValue(true);
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    fireEvent.change(screen.getByPlaceholderText("sk-ant-api03-…"), {
      target: { value: "sk-cancelled" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    // Re-entering add mode after an explicit Cancel is a FRESH start: the
    // buffered key is dropped, and creating without re-typing writes no key.
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    expect(screen.getByPlaceholderText("sk-ant-api03-…")).toHaveValue("");
    fireEvent.click(screen.getByRole("button", { name: "Create profile" }));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalledTimes(1));
    expect(vi.mocked(setProfileKey)).not.toHaveBeenCalled();
  });

  it("closing a key-only add confirms discard (the buffered key is unsaved input)", async () => {
    const { onClose, container } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    fireEvent.change(screen.getByPlaceholderText("sk-ant-api03-…"), {
      target: { value: "sk-key-only" },
    });
    fireEvent.click(container.querySelector(".settings-back") as HTMLElement);
    // The endpoint fields are pristine but the typed key is unsaved input --
    // the discard confirm appears instead of a silent close-and-drop.
    expect(await screen.findByRole("alertdialog")).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("picking Custom from the preset list enters hand-fill mode in the editor", async () => {
    renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    await screen.findAllByText("Anthropic");
    // The default profile sits on the anthropic preset; the Custom action
    // entry resets the endpoint for hand-fill.
    const preset = screen.getByRole("combobox", { name: "Provider preset" });
    openSelect(preset);
    chooseOption("Custom");
    expect(preset).toHaveTextContent("Custom");
    expect((screen.getByLabelText("Base URL") as HTMLInputElement).value).toBe("");
    // The protocol radio appears only once the endpoint reads as custom.
    expect(screen.getByRole("radio", { name: /Anthropic/ })).toBeInTheDocument();
    expect(screen.getByRole("radio", { name: /OpenAI/ })).toBeInTheDocument();
    // The model unpins too: a custom endpoint's model list is unknown here,
    // and an empty model is the legal no-pinned-default state (ADR-0154).
    expect((screen.getByLabelText("Model (optional)") as HTMLInputElement).value).toBe("");
  });

  it("zero profiles: empty state shows, New profile prefills defaults, Create commits 0 → 1 (issue #570)", async () => {
    const { onCommitAppConfig } = renderView({ appConfig: zeroProfileConfig });
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    // Empty state (not an empty list), and no misleading "select a profile on
    // the left" prompt while there is nothing to select.
    expect(
      await screen.findByText("No profiles yet. Click “New profile” to add one."),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("Select a profile on the left to edit it, or create a new one."),
    ).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "New profile" }));
    // The add form prefills the interaction-layer defaults (anthropic + the
    // direct endpoint + the default model, ADR-0098 Decision 1 -- prefill is
    // UI-layer only; the store never seeds a skeleton).
    expect(
      ((await screen.findByLabelText("Base URL")) as HTMLInputElement).value,
    ).toBe("https://api.anthropic.com");
    expect(
      ((screen.getByLabelText("Model (optional)")) as HTMLInputElement).value,
    ).toBe("claude-sonnet-4-6");
    fireEvent.click(screen.getByRole("button", { name: "Create profile" }));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    const committed = onCommitAppConfig.mock.calls[0][0];
    expect(committed.provider.profiles).toHaveLength(1);
    expect(committed.provider.profiles[0].protocol).toBe("anthropic");
    expect(committed.provider.profiles[0].base_url).toBe("https://api.anthropic.com");
    expect(committed.provider.profiles[0].model).toBe("claude-sonnet-4-6");
    // Create appends without repointing the pointer (creation is not
    // activation): the commit lands "1 profile + null active" -- the legal
    // nullable-active posture, left to Set as active to move.
    expect(committed.provider.active_profile).toBeNull();
  });

  it("delete confirms then commits immediately", async () => {
    vi.mocked(listProviderProfiles).mockResolvedValue(twoProfileKeys);
    const { onCommitAppConfig } = renderView({ appConfig: twoProfileConfig });
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    // Select the second profile (GLM) for editing. Scope to the list row button:
    // "GLM" also appears as a preset <option> (getByText matches option text).
    fireEvent.click(await screen.findByRole("button", { name: "GLM" }));
    // Trash lives at the edit-form header; confirm then delete.
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    const committed = onCommitAppConfig.mock.calls[0][0];
    expect(committed.provider.profiles).toHaveLength(1);
    expect(committed.provider.profiles[0].id).toBe("default");
  });

  it("deleting the ACTIVE profile repoints the pointer at the first survivor", async () => {
    // ADR-0098: normalize nulls a dangling pointer (no first-profile fallback),
    // so the delete write itself must stay self-consistent -- deleting the
    // active profile must repoint the pointer, not leave it dangling.
    vi.mocked(listProviderProfiles).mockResolvedValue(twoProfileKeys);
    const { onCommitAppConfig } = renderView({ appConfig: twoProfileConfig });
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    // Select the active profile (Anthropic) for editing. Regex name match:
    // the row button's accessible name is the display name with the "Active"
    // badge text concatenated whitespace-free ("AnthropicActive"), and the
    // display name also appears as a preset <option> text (not a button).
    fireEvent.click(await screen.findByRole("button", { name: /^Anthropic/ }));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    const committed = onCommitAppConfig.mock.calls[0][0];
    expect(committed.provider.profiles).toHaveLength(1);
    expect(committed.provider.profiles[0].id).toBe("second");
    expect(committed.provider.active_profile).toBe("second");
  });

  it("the last profile's delete is enabled; deleting to zero commits an empty set (ADR-0098)", async () => {
    // Zero profiles is a legal persisted state, so the last-profile delete
    // guard is gone (ADR-0098 Decision 1): the write lands profiles: [] with
    // a null active pointer -- self-consistent, no dangling id.
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    await screen.findAllByText("Anthropic");
    expect(screen.getByRole("button", { name: "Delete" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    const dialog = await screen.findByRole("alertdialog");
    // The body copy states the zero-profile landing (no active profile after
    // the last delete), matching the self-consistent commit below.
    expect(
      within(dialog).getByText(/switches to the next remaining one, or none if this was the last/),
    ).toBeInTheDocument();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    const committed = onCommitAppConfig.mock.calls[0][0];
    expect(committed.provider.profiles).toHaveLength(0);
    expect(committed.provider.active_profile).toBeNull();
  });

  it("set-active commits immediately and refreshes key status", async () => {
    vi.mocked(listProviderProfiles).mockResolvedValue(twoProfileKeys);
    const { onCommitAppConfig } = renderView({
      appConfig: twoProfileConfig,
    });
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "GLM" }));
    fireEvent.click(await screen.findByRole("button", { name: "Set as active" }));
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    expect(onCommitAppConfig.mock.calls[0][0].provider.active_profile).toBe("second");
  });

  it("set key is immediate IPC and reports upward (ADR-0029 one-shot)", async () => {
    vi.mocked(setProfileKey).mockResolvedValue(true);
    renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    await screen.findAllByText("Anthropic");
    fireEvent.change(screen.getByPlaceholderText("sk-ant-api03-…"), {
      target: { value: "sk-test-281" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Set key" }));
    await waitFor(() =>
      expect(vi.mocked(setProfileKey)).toHaveBeenCalledWith("default", "sk-test-281"),
    );
  });

  it("closing with a dirty new profile confirms discard", async () => {
    const { onClose, container } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    // Make the add-mode form dirty.
    fireEvent.change(screen.getByLabelText("Display name"), {
      target: { value: "Half typed" },
    });
    // Attempt to close via the rail-top back button.
    fireEvent.click(container.querySelector(".settings-back") as HTMLElement);
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: "Discard" }));
    await waitFor(() => expect(onClose).toHaveBeenCalled());
  });

  it("selecting another profile stashes the add draft; New profile restores it", async () => {
    vi.mocked(listProviderProfiles).mockResolvedValue(twoProfileKeys);
    renderView({ appConfig: twoProfileConfig });
    fireEvent.click(screen.getByRole("button", { name: "Runtime" }));
    fireEvent.click(await screen.findByRole("button", { name: "New profile" }));
    fireEvent.change(screen.getByLabelText("Display name"), {
      target: { value: "Half typed" },
    });
    // Selecting an existing profile leaves add mode WITHOUT a confirm or loss:
    // the draft is stashed (retained on addingProfile) and the form switches.
    fireEvent.click(screen.getByRole("button", { name: "GLM" }));
    await waitFor(() =>
      expect(screen.getByLabelText("Base URL")).toHaveValue(
        twoProfileConfig.provider.profiles[1].base_url,
      ),
    );
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    // Re-entering add mode restores the stashed draft verbatim.
    fireEvent.click(screen.getByRole("button", { name: "New profile" }));
    expect(await screen.findByLabelText("Display name")).toHaveValue("Half typed");
  });

  it("a numeric engine field can be cleared; an empty save clamps to the minimum", async () => {
    const { onCommitAppConfig } = renderView();
    fireEvent.click(screen.getByRole("button", { name: "Analysis Engine" }));
    const threads = screen.getAllByRole("spinbutton")[1];
    fireEvent.change(threads, { target: { value: "" } });
    // The field stays clearable (no snap back to 1). RTL's toHaveValue reads an
    // empty number input as null, so assert on the DOM value directly.
    expect((threads as HTMLInputElement).value).toBe("");
    fireEvent.click(screen.getAllByRole("button", { name: "Save" })[1]);
    await waitFor(() => expect(onCommitAppConfig).toHaveBeenCalled());
    // An explicit save is not a correctness gate: an empty value clamps to 1.
    expect(onCommitAppConfig.mock.calls[0][0].engine.threads).toBe(1);
  });
});
