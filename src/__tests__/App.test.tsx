import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { StrictMode } from "react";
import type { ReactElement, ReactNode } from "react";
import type { DatasetDescriptor, WorkingSetRow } from "../types/dataset";
import type { ThreadEntry, TurnOutcome } from "../types/thread";
import type { ComposerSessionFields } from "../session/useComposerState";

// The composer "+" context panel (the retired FileDropzone's successor, issue
// #351) touches Tauri APIs that don't exist under jsdom; stub them first.
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/api/webviewWindow", () => ({
  getCurrentWebviewWindow: () => ({
    onDragDropEvent: () => Promise.resolve(() => {}),
  }),
}));

// Radix Select's portal + animation model does not cooperate with jsdom's
// synchronous fireEvent (the dropdown portal never mounts before findByRole
// times out). Mock the primitives as plain <select>s (same convention as
// GuidedLoadDialog.test.tsx). The composer's auth/runtime chips also ride
// these primitives and stay mounted in every App render, so the mock carries
// no shared data-testid -- flows scope the select they drive, e.g. via
// within(dialog).getByRole("combobox").
vi.mock("../components/ui/select", () => ({
  Select: ({
    value,
    onValueChange,
    disabled,
    children,
  }: {
    value: string;
    onValueChange: (v: string) => void;
    disabled?: boolean;
    children: ReactNode;
  }) => (
    <select
      value={value}
      disabled={disabled}
      onChange={(e) => onValueChange(e.currentTarget.value)}
    >
      {children}
    </select>
  ),
  SelectTrigger: ({ children }: { children?: ReactNode }) => <>{children}</>,
  SelectContent: ({ children }: { children?: ReactNode }) => <>{children}</>,
  SelectItem: ({ value, children }: { value: string; children?: ReactNode }) => (
    <option value={value}>{children}</option>
  ),
  SelectValue: () => null,
}));

// Mutable working set the api mock reflects after a guided load (the dialog
// flow's end state). vi.hoisted keeps it alive across the hoisted vi.mock.
const state = vi.hoisted(() => ({
  workingSet: [] as DatasetDescriptor[],
  // The recorded thread the conversation mock reflects (issue #1088: the
  // turn-end refresh refetches the thread, so ask-flow tests must seed the
  // recorded row the backend would have committed before `ask` resolves).
  thread: [] as ThreadEntry[],
}));
// importOriginal keeps the real fmtError (a pure helper) while the Tauri invoke
// wrappers are stubbed.
vi.mock("../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../api")>();
  return {
    ...actual,
    // Issue #842: the startup re-adoption sweep fires on mount; an empty
    // reply keeps it a no-op.
    listLiveSessions: vi.fn(async () => []),
    closeSession: vi.fn(async () => false),
    createSession: vi.fn(async () => "sess-1"),
    ingestFile: vi.fn(),
    ingestDirectory: vi.fn(),
    ingestFileGuided: vi.fn(),
    // The guided dialog cancel fires the retention discard + the pager fetches
    // windows (issue #750); no-op stubs keep jsdom off the real invoke.
    discardGuidedRetention: vi.fn(async () => {}),
    guidanceWindow: vi.fn(async () => []),
    listWorkingSet: vi.fn(),
    activeDataset: vi.fn(async () => null),
    renameDataset: vi.fn(),
    replaceSource: vi.fn(),
    removeSource: vi.fn(),
    setDatasetPrivacy: vi.fn(),
    askQuestion: vi.fn(),
    conversation: vi.fn(async () => state.thread),
    // ADR-0059: the turn-progress listener mounts with every SessionPane.
    // Stub it (no-op unlisten) so jsdom doesn't hit the real Tauri listen.
    onTurnProgress: vi.fn(async () => () => {}),
    // Issue #1353: the shell-level session-named listener mounts with App;
    // inert no-op keeps jsdom off the real Tauri listen.
    onSessionNamed: vi.fn(async () => () => {}),
    // The tray channel (issue #1140) mounts with App; no App.test flow
    // drives tray events, so inert no-op listeners keep jsdom off the real
    // Tauri listen.
    onTrayOpenSession: vi.fn(async () => () => {}),
    onTrayNewSession: vi.fn(async () => () => {}),
    // The composer auth-mode chip queries the session's authorization posture
    // on mount (issue #352); no App.test flow exercises the toggle, so a
    // per_call default read + no-op write keep jsdom off the real invoke.
    getAuthorizationMode: vi.fn(async () => "per_call" as const),
    setAuthorizationMode: vi.fn(async () => {}),
    // Issue #1369: the auth chip's trust-management face. The read stays an
    // empty list (no badge, no panel section) and the resolution listener is
    // an inert no-op, keeping jsdom off the real Tauri invoke / listen.
    listSessionTrust: vi.fn(async () => []),
    revokeSessionTrust: vi.fn(async () => {}),
    onApprovalResolved: vi.fn(async () => () => {}),
    // The skill picker reads the registry (issue #365); no App.test flow
    // exercises skills beyond the empty read, keeping jsdom off the real
    // invoke.
    listSkills: vi.fn(async () => ({ skills: [], ignored: [] })),
    readRows: vi.fn(),
    getProviderConfig: vi.fn(async () => ({
      base_url: "https://api.anthropic.com",
      model: "claude-sonnet-4-6",
      has_key: false,
      keychain_fault: null,
    })),
  };
});

import { open } from "@tauri-apps/plugin-dialog";
import { SessionPane } from "../session/SessionPane";
import { catalogIntl, withIntlAt } from "../components/common/__tests__/helpers";
import type { UseApprovalEvents } from "../session/useApprovalEvents";
import type { SessionFlowKind } from "../types/error";
import { catalogFor, type EffectiveLocale } from "../i18n";
import {
  activeDataset,
  askQuestion,
  conversation,
  ingestDirectory,
  ingestFile,
  ingestFileGuided,
  listWorkingSet,
  readRows,
  removeSource,
  renameDataset,
  setDatasetPrivacy,
} from "../api";
import {
  cancelled,
  failed,
  materialized,
  recordedTurn,
} from "../session/__tests__/fixtures";
import { log } from "../lib/log";
import { flowFailedMessage } from "../lib/error-presentation";

// ADR-0093 (#512): the session-header management callback props are no-ops in
// every SessionPane render in this file (these tests exercise session-INTERNAL
// flows, not the shell management actions). Collected here so the three render
// sites share one source instead of repeating five identical lines each.
const HEADER_MGMT_PROPS = {
  recipePath: "/test/recipe.json",
  onRename: () => {},
  onClose: () => {},
  onDelete: () => {},
  onTurnRunningChange: () => {},
  onReloadConflict: () => {},
  onRecipeRebound: () => {},
} as const;

// Issue #81 cold start (ADR-0061): <App/> no longer auto-creates a session on
// mount, so these session-INTERNAL flows (guided load / rename / privacy / ask /
// delete-source) are driven through <SessionPane> directly -- the unit that owns
// them. The shell-level cold-start + multi-session behavior lives in
// Shell.test.tsx. Each render gets a fresh QueryClient (ADR-0051: test renders
// never share cache). zh-CN so the i18n'd chrome matches the assertions.
function renderPane(
  locale: EffectiveLocale = "zh-CN",
  sessionName = "Test session",
  isActive = true,
): void {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  // withIntlAt (the shared i18n test seam) carries the IntlProvider over the
  // real catalog plus the TooltipProvider mirroring the App ancestor: the
  // rail's turn cards carry the TruncatingTooltip question recovery
  // (ADR-0050), which crashes without the provider context once a turn
  // renders (an optimistic append or a thread mock).
  const wrap = (children: ReactElement) => (
    <QueryClientProvider client={queryClient}>{withIntlAt(locale, children)}</QueryClientProvider>
  );
  // An inert approval channel: these session-internal flows never exercise
  // approvals (the api mock has no approval listeners), so the pane reads an
  // empty map and the callbacks are no-ops.
  const approvalEvents: UseApprovalEvents = {
    approvalsBySession: new Map(),
    pendingApprovalSids: new Set(),
    respond: () => {},
    clearSession: () => {},
    settleSession: () => {},
  };
  // ADR-0092: SessionPane no longer renders QuestionBar. Capture the composer
  // fields (handleAsk etc.) so tests can trigger questions directly.
  capturedComposerFields = null;
  render(
    wrap(
      <SessionPane
        sessionId="sess-1"
        isActive={isActive}
        pendingIngestPaths={[]}
        pendingDirectories={[]}
        pendingSkillInvocations={[]}
        onIngestConsumed={() => {}}
        pendingQuestion={null}
        onQuestionConsumed={() => {}}
        onSeedDraft={() => {}}
        onSeedData={() => {}}
        onSeedInvocations={() => {}}
        onStageQuote={() => {}}
        onComposerFields={(_sid, fields) => {
          capturedComposerFields = fields;
        }}
        onComposerFieldsUnmount={() => {}}
        sessionName={sessionName}
        onFirstTurnSettled={() => {}}
        approvalEvents={approvalEvents}
        {...HEADER_MGMT_PROPS}
      />,
    ),
  );
}

// ADR-0092: captured composer fields from the last renderPane() call. Tests
// that need to submit a question wait for this to be non-null, then call
// handleAsk directly (the QuestionBar moved to the shell level).
let capturedComposerFields: ComposerSessionFields | null = null;

/** Wait for the SessionPane to report its composer fields, then call handleAsk. */
async function submitQuestion(question: string): Promise<void> {
  await waitFor(() => expect(capturedComposerFields).not.toBeNull());
  await act(async () => {
    await capturedComposerFields!.handleAsk(question);
  });
}

// Rail result-link click (findBy*: the thread query resolves async after the
// pane mounts, so the links appear a beat later than renderPane() returns).
// Shared by the #757 indicator flow and the #758 rerun provenance flow --
// both move the view onto an older result from the rail.
async function clickRailResultLink(name: string): Promise<void> {
  const rail = document.querySelector<HTMLElement>(".session-rail")!;
  fireEvent.click(await within(rail).findByRole("button", { name: `结果：${name}` }));
}

// The "{verb}失败：" prefix substring for the zh-CN test locale, composed by
// running the PRODUCTION banner composer with an empty message (issue #139
// locale-aware closeout): the regex tracks the verb wording and the failure
// template through the real code path, with no second verb -> id map here
// (issue #1100 retired the mirrored map). Mostly the negative -- asserting
// an operation's failure banner does NOT carry another operation's prefix
// (a rename rejection is never mislabelled a load failure). Positive uses
// (the privacy banner, the en-US locale-consistency arm) catch routing only:
// composer-built expectations flip with an errorVerb swap, so the verb -> id
// table is pinned in toAppError.test.
function failedPrefix(kind: SessionFlowKind): RegExp {
  return new RegExp(flowFailedMessage(catalogIntl("zh-CN"), kind, ""));
}

const guidedDataset: DatasetDescriptor = {
  reference_name: "people",
  display_name: "people",
  source_path: "/x/m.xlsx",
  row_count: 1,
  fingerprint: "ff".repeat(32),
  size_bytes: 0,
  source_kind: "file",
  columns: [
    { name: "id", canonical_type: "BIGINT" },
    { name: "name", canonical_type: "VARCHAR" },
  ],
  sample: [["1", "Alice"]],
  rectify: { kind: "User", data: { header_row: 2, skip_rows: [] } },
  privacy: { send_samples: true, type_only_columns: [] },
};

// A materialized result row (issue #1717): the start index splits on
// provenance, so a result carries it to land in the results section.
function materializedRow(referenceName: string): WorkingSetRow {
  return {
    ...guidedDataset,
    reference_name: referenceName,
    display_name: referenceName,
    provenance: "materialized",
  };
}

// A single-promotion Materialized ask outcome derived from the guided source;
// the ask-flow tests differ only in the result name.
function materializedOutcome(referenceName: string): TurnOutcome {
  return {
    kind: "Materialized",
    data: {
      promotions: [
        {
          // The unlabelled fallback posture (#1623): display starts equal to
          // the reference name; divergence is a later label/rename.
          dataset: {
            ...guidedDataset,
            reference_name: referenceName,
            display_name: referenceName,
            row_count: 1,
          },
          sql: "SELECT 1",
        },
      ],
      viz: null,
      body: null,
      assumption: null,
    },
  };
}

describe("App guided-load flow", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [];
    state.thread = [];
    vi.mocked(open).mockResolvedValue("/x/m.xlsx");
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
    vi.mocked(ingestFile).mockResolvedValue({
      kind: "NeedsGuidance",
      data: {
        source_path: "/x/m.xlsx",
        workbook_name: "m",
        sheets: [
          {
            name: "people",
            preview: [
              ["meta", "info"],
              ["id", "name"],
              ["1", "Alice"],
            ],
            total_rows: 3,
            state: { kind: "NeedsGuidance", data: { reason: "MultipleHeaderRows" } },
          },
        ],
      },
    });
    vi.mocked(ingestFileGuided).mockImplementation(async () => {
      state.workingSet = [guidedDataset];
      return { kind: "Loaded", data: guidedDataset } as never;
    });
  });

  it("opens the guided dialog on NeedsGuidance, then closes it after a guided load", async () => {
    renderPane();

    // Mount-time refresh (empty working set) settles before the flow starts.
    await waitFor(() => expect(listWorkingSet).toHaveBeenCalled());
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    // ADR-0092: the composer "+" Files button moved to the shell-level bar.
    // Trigger ingest directly via the captured composer fields.
    await waitFor(() => expect(capturedComposerFields).not.toBeNull());
    act(() => {
      capturedComposerFields!.handleIngestFiles(["/x/m.xlsx"]);
    });
    await waitFor(() => expect(screen.getByRole("dialog")).toBeInTheDocument());
    expect(screen.getByText(/导入 Excel：m/)).toBeInTheDocument();

    // The deferred sheet starts unticked (ADR-0148 default selection): tick
    // it, choose the real header (row 2), and submit -> guided ingest (AC3/AC7
    // seam). The mocked header-row Select is the only combobox INSIDE the
    // dialog (the composer's mocked selects live outside it).
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("checkbox", {
        name: "导入 people",
      }),
    );
    fireEvent.change(
      within(screen.getByRole("dialog")).getByRole("combobox"),
      { target: { value: "2" } },
    );
    fireEvent.click(screen.getByRole("button", { name: "加载" }));

    await waitFor(() =>
      expect(ingestFileGuided).toHaveBeenCalledWith("sess-1", "/x/m.xlsx", [
        { name: "people", rectify: { header_row: 2, skip_rows: [] } },
      ]),
    );
    await waitFor(() =>
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
    );
  });
});

// Drive the in-app rename dialog (#759): open via the row trigger, set the
// draft, submit the form (jsdom does not dispatch submit on a Save click).
function submitRename(triggerName: RegExp, value: string) {
  fireEvent.click(screen.getByRole("button", { name: triggerName }));
  const dialog = screen.getByRole("dialog");
  fireEvent.change(within(dialog).getByRole("textbox"), { target: { value } });
  fireEvent.submit(dialog.querySelector("form")!);
}

describe("App rename flow", () => {
  // Mocks (api rejections, prototype spies) must not leak between tests.
  afterEach(() => vi.restoreAllMocks());

  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [];
    state.thread = [];
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
  });

  it("keeps selection on the renamed dataset (ADR-0037 display/reference decoupling)", async () => {
    // One dataset loaded; the dataset tab keys off the stable reference name,
    // so a display rename must not drop the open tab's detail.
    state.workingSet = [guidedDataset];
    renderPane();

    // Mount refresh settles, then open the dataset's instance tab (#1689):
    // the start section's row click IS the open.
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: /^people/ }),
      ).toBeInTheDocument(),
    );
    fireEvent.click(screen.getByRole("button", { name: /^people/ }));
    // The dataset tab's detail shows the schema (BIGINT in the columns table
    // -- assert presence, not uniqueness).
    expect(screen.getAllByText("BIGINT").length).toBeGreaterThan(0);

    // Rename via the in-app dialog (#759) from the start index (the row pill
    // lives there; the dataset tab stays open in the strip); on refresh the
    // working set carries the new label. The guide model closed the start
    // tab behind the pick -- the "+" pin re-opens it.
    fireEvent.click(screen.getByRole("button", { name: "开始" }));
    vi.mocked(renameDataset).mockImplementation(async (_sid, ref, display) => {
      state.workingSet = state.workingSet.map((d) =>
        d.reference_name === ref ? { ...d, display_name: display } : d,
      );
      return { ...guidedDataset, display_name: display };
    });
    submitRename(/重命名/, "员工表");

    // The rename carries the stable reference name + the new display label.
    await waitFor(() =>
      expect(renameDataset).toHaveBeenCalledWith("sess-1", "people", "员工表"),
    );

    // The open survived (keyed by reference_name): the start section's row now
    // shows the new label, the tab re-labels with it, and re-entering the SAME
    // tab shows the same dataset's columns.
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: /^员工表/ }),
      ).toBeInTheDocument(),
    );
    fireEvent.click(screen.getByRole("tab", { name: /^员工表/ }));
    expect(screen.getAllByText("BIGINT").length).toBeGreaterThan(0);
  });

  it("labels a rename failure distinctly from a load failure (M2)", async () => {
    // A rejected rename surfaces the backend's message, but NOT under the
    // load-failure prefix -- the error context follows the operation that
    // produced it, so a rename rejection is never misread as a load failure.
    state.workingSet = [guidedDataset];
    renderPane();
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: /^people/ }),
      ).toBeInTheDocument(),
    );

    vi.mocked(renameDataset).mockRejectedValueOnce({
      kind: "RenameDataset",
      data: { kind: "DisplayTaken", data: "员工表" },
    });
    // Open the rename dialog (#759) and submit the new label.
    submitRename(/重命名/, "员工表");

    await waitFor(() =>
      expect(
        screen.getByText(/显示名「员工表」已被其他数据集使用/),
      ).toBeInTheDocument(),
    );
    // The rename rejection must not inherit the ingest flow's load prefix.
    expect(screen.queryByText(failedPrefix("load"))).not.toBeInTheDocument();
  });

  it("keeps the shell bar off the mutation domain while a rename is in flight (issue #865)", async () => {
    // The loading split: mutationLoading contributes to the row buttons'
    // gate, but the pane reports only turnLoading to the composer fields -- a
    // dataset mutation's in-flight window must not flip the bar's Ask/Stop
    // button. Suspend the rename IPC mid-flight and pin both halves of the
    // window: the captured fields stay loading:false while the row's action
    // buttons disable (reporting the union back would flip the first, and
    // dropping mutationLoading from the union would flip the second). The
    // trigger stays on the start tab (no dataset-tab open) so the row's pill
    // stays queryable throughout.
    state.workingSet = [guidedDataset];
    renderPane();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /^people/ })).toBeInTheDocument(),
    );

    let release!: (value: DatasetDescriptor) => void;
    vi.mocked(renameDataset).mockImplementation(
      () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    );
    submitRename(/重命名/, "员工表");
    await waitFor(() => expect(renameDataset).toHaveBeenCalled());

    // The mutation window: row actions disabled (the union), bar idle
    // (the turn domain alone). The registry only refreshes when its turn-domain
    // deps change (ADR-0092), so the fold toggle re-fires it mid-window --
    // the moment a union-valued report would leak the mutation into the bar.
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /重命名/ })).toBeDisabled(),
    );
    // The fold toggle's label flips with the collapsed state (cold start is
    // collapsed, ADR-0083), so match either form -- any fold change re-fires
    // the registry. (#1384: the panel placeholder reads 「右侧栏」.)
    fireEvent.click(screen.getByRole("button", { name: /右侧栏/ }));
    expect(capturedComposerFields?.loading).toBe(false);

    release({ ...guidedDataset, display_name: "员工表" });
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /重命名/ })).toBeEnabled(),
    );
  });
});

describe("App privacy flow", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [];
    state.thread = [];
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
  });

  it("labels a privacy failure distinctly from load/rename/replace failures (issue #9)", async () => {
    // A rejected privacy change surfaces the backend's message with the
    // "隐私设置失败：" prefix -- distinct from "加载失败：" / "重命名失败：" /
    // "换源失败：", so a privacy rejection is never misattributed.
    state.workingSet = [guidedDataset];
    renderPane();
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: /^people/ }),
      ).toBeInTheDocument(),
    );
    // Open the dataset's instance tab (#1689): the row click reveals
    // DatasetDetail with its PrivacyControls.
    fireEvent.click(screen.getByRole("button", { name: /^people/ }));

    vi.mocked(setDatasetPrivacy).mockRejectedValueOnce(
      "权限不足，无法修改隐私设置",
    );
    fireEvent.click(screen.getByLabelText(/向云端 LLM 发送样本值/));

    await waitFor(() =>
      expect(
        screen.getByText(/权限不足，无法修改隐私设置/),
      ).toBeInTheDocument(),
    );
    // Positive pin on the privacy verb so a verb-swap regression (privacy/ask
    // exchanged, etc.) is caught, not just the cross-operation mismatch below.
    expect(screen.getByText(failedPrefix("privacy"))).toBeInTheDocument();
    // The privacy rejection must not carry any other operation's prefix.
    expect(screen.queryByText(failedPrefix("load"))).not.toBeInTheDocument();
    expect(screen.queryByText(failedPrefix("rename"))).not.toBeInTheDocument();
    expect(screen.queryByText(failedPrefix("replace"))).not.toBeInTheDocument();
  });
});

describe("App error-prefix locale consistency (issue #139)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [guidedDataset];
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
  });
  // The savedRefreshFailed test spies on QueryClient.prototype (below);
  // restoreAllMocks (not just clearAllMocks) so the spy cannot leak into a
  // sibling describe's QueryClient and turn its refresh green red.
  afterEach(() => vi.restoreAllMocks());

  it("renders the rename-failure prefix in English under en-US", async () => {
    // ADR-0052 / issue #139: the "{verb} failed:" prefix and the underlying
    // catalog message must render in the SAME locale. Under en-US a rename
    // rejection shows "Rename failed: <english message>" -- no Chinese leak
    // from the prior hard-coded verb table.
    renderPane("en-US");
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: /^people/ }),
      ).toBeInTheDocument(),
    );

    vi.mocked(renameDataset).mockRejectedValueOnce({
      kind: "RenameDataset",
      data: { kind: "DisplayTaken", data: "员工表" },
    });
    // Open the rename dialog (#759) and submit the new label.
    submitRename(/^Rename/, "员工表");

    // Both the prefix and the underlying refusal (en-US catalog
    // error.dataset.displayTaken) render in English -- locale consistent.
    await waitFor(() =>
      expect(
        screen.getByText(/Rename failed: Display label/),
      ).toBeInTheDocument(),
    );
  });

  it("renders the refresh-failure template in English under en-US (issue #139)", async () => {
    // ADR-0052 / issue #139: the "{verb} saved, but refreshing the working set
    // failed:" template (refreshFailedMessage) must render in the active locale
    // too -- not just the "{verb} failed:" reject template. A rename that
    // succeeds server-side but whose post-mutation cache refresh rejects
    // surfaces under the en-US savedRefreshFailed template with the Rename verb
    // and the refresh error's message (fmtError -> e.message for a plain Error).
    // Spy on the prototype so every QueryClient instance's invalidateQueries
    // rejects; refreshServerState awaits Promise.all over three of them.
    vi.spyOn(QueryClient.prototype, "invalidateQueries").mockRejectedValue(
      new Error("refresh boom"),
    );
    renderPane("en-US");
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: /^people/ }),
      ).toBeInTheDocument(),
    );

    vi.mocked(renameDataset).mockResolvedValue({
      ...guidedDataset,
      display_name: "renamed",
    } as never);
    // Open the rename dialog (#759) and submit the new label.
    submitRename(/^Rename/, "renamed");

    // Rename persisted; only the cache refresh failed. The en-US
    // savedRefreshFailed template renders (Rename verb + refresh-error msg).
    await waitFor(() =>
      expect(
        screen.getByText(/Rename saved, but refreshing the working set failed/),
      ).toBeInTheDocument(),
    );
  });
});

describe("App ask flow", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [guidedDataset]; // a source is loaded
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
    vi.mocked(activeDataset).mockImplementation(async () => guidedDataset);
    vi.mocked(readRows).mockResolvedValue({
      columns: [],
      rows: [],
      total: 0,
      offset: 0,
      limit: 100,
    });
  });

  it("keeps the rail's scrollTop untouched while isActive is false through a submit (#829)", async () => {
    // The pane mounts hidden (the ADR-0051 keep-alive posture): the hook may
    // schedule frames, but the inactive gate must keep every one from
    // writing -- display:none collapses the extent to 0, and a write would
    // land scrollTop 0, corrupting even a paused pane's preserved position.
    const outcome829 = materializedOutcome("result_1");
    vi.mocked(askQuestion).mockResolvedValue(outcome829);
    state.thread = [recordedTurn("hidden pane question", outcome829)];
    renderPane("zh-CN", "Test session", false);
    const rail = document.querySelector<HTMLElement>(".session-rail")!;
    let writes = 0;
    Object.defineProperty(rail, "scrollTop", {
      configurable: true,
      get: () => 0,
      set: () => {
        writes += 1;
      },
    });

    await submitQuestion("hidden pane question");
    // The live bubble has rendered (liveTurn non-null) and a frame window
    // has passed; the write count must still be zero.
    await waitFor(() =>
      expect(within(rail).getByText("hidden pane question")).toBeTruthy(),
    );
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 50));
    });
    expect(writes).toBe(0);
  });

  it("submits a question and shows the materialized result (issue #22)", async () => {
    const outcome22 = materializedOutcome("result_1");
    vi.mocked(askQuestion).mockResolvedValue(outcome22);
    state.thread = [recordedTurn("总共几行", outcome22)];
    renderPane();
    await submitQuestion("总共几行");
    await waitFor(() =>
      expect(askQuestion).toHaveBeenCalledWith("sess-1", "总共几行", []),
    );
    // The settled Materialized turn opens + focuses its result tab (the
    // producing question is the tab's label, #1689)...
    await waitFor(() =>
      expect(
        screen.getByRole("tab", { name: "总共几行" }),
      ).toHaveAttribute("aria-selected", "true"),
    );
    // ...and the result pane appears (ResultView heading, titled with the
    // producing question, issue #772). The rail's turn card also shows the
    // question text, so target the heading role to assert the right sidebar
    // ResultView specifically.
    await waitFor(() =>
      expect(
        screen.getByRole("heading", { name: /总共几行/ }),
      ).toBeInTheDocument(),
    );
  });

  it("labels an ask failure distinctly from a load failure", async () => {
    vi.mocked(askQuestion).mockRejectedValueOnce("未配置有效的 LLM 提供方");
    renderPane();
    await submitQuestion("x");
    await waitFor(() =>
      expect(screen.getByText(/未配置有效的 LLM 提供方/)).toBeInTheDocument(),
    );
    // an ask failure must not inherit the load-flow prefix.
    expect(screen.queryByText(failedPrefix("load"))).not.toBeInTheDocument();
  });

  it("shows a textual outcome in the thread and opens no result pane (issue #23)", async () => {
    // ADR-0028: a non-result outcome is still always visible (in the thread),
    // occupies a slot, but produces no result_N -- so no result pane opens.
    renderPane();
    // Mount refresh has settled; queue what the turn produces (asked after mount
    // so the mount's own conversation() call doesn't consume the once-mock).
    // The recorded row rides state.thread (issue #1088): the turn-end
    // refresh refetches the thread, and the backend would have committed
    // this row before the ask resolved -- without it the refetch wipes the
    // optimistic append.
    const outcome23 = {
      kind: "Textual",
      data: {
        text_kind: "Clarify",
        body: "按产品名还是客户名汇总？",
        assumption: null,
      },
    } satisfies TurnOutcome;
    vi.mocked(askQuestion).mockResolvedValueOnce(outcome23);
    state.thread = [recordedTurn("哪个名字", outcome23)];
    await submitQuestion("哪个名字");

    // The clarify body is visible in the thread AND now also in the right sidebar
    // textual card, so assert at least one match rather than a unique one.
    await waitFor(() =>
      expect(
        screen.getAllByText("按产品名还是客户名汇总？").length,
      ).toBeGreaterThan(0),
    );
    // ...and no result pane opens for a non-result outcome.
    expect(screen.queryByText(/结果：result/)).not.toBeInTheDocument();
  });

  it("the rail empty hint yields to the live turn card on a first in-flight turn (issue #297)", async () => {
    // A brand-new session has an empty thread AND an in-flight first ask: the
    // live turn card occupies the rail, so the "尚无对话" hint must NOT render
    // alongside it (the two read as contradictory).
    renderPane();
    // The empty hint is up before any ask (the thread query settles empty).
    await waitFor(() =>
      expect(screen.getByText(/尚无对话/)).toBeInTheDocument(),
    );
    vi.mocked(askQuestion).mockImplementationOnce(
      () => new Promise<TurnOutcome>(() => {}), // stays in flight
    );
    // Fire handleAsk without awaiting — askQuestion never resolves (in-flight).
    await waitFor(() => expect(capturedComposerFields).not.toBeNull());
    act(() => {
      void capturedComposerFields!.handleAsk("第一问");
    });
    // The live card renders the asking question; the empty hint is gone.
    await waitFor(() =>
      expect(
        within(document.querySelector(".session-rail")!).getByText("第一问"),
      ).toBeInTheDocument(),
    );
    expect(screen.queryByText(/尚无对话/)).not.toBeInTheDocument();
  });
});

describe("App right-sidebar history indicator (issue #757)", () => {
  // The zh-CN catalog strings for the indicator + its exit (renderPane's
  // default locale), resolved from the catalog so the assertions track the
  // wording instead of duplicating literals (issue #139 convention).
  const HISTORY_MESSAGE = catalogFor("zh-CN")["session.historyResult.message"];
  const BACK_TO_LATEST = catalogFor("zh-CN")["session.historyResult.backToLatest"];
  const EXPAND_RIGHT_SIDEBAR = catalogFor("zh-CN")["rightSidebar.expand"];

  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [guidedDataset]; // a source is loaded
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
    vi.mocked(activeDataset).mockImplementation(async () => guidedDataset);
    vi.mocked(readRows).mockResolvedValue({
      columns: [],
      rows: [],
      total: 0,
      offset: 0,
      limit: 100,
    });
    // A resumed session's thread: two Materialized turns (the session
    // fixtures mint them). R5 lands the view on the latest primary
    // (result_2); the right sidebar starts folded (ADR-0083), so each flow
    // opens it via the header toggle or a rail selection. Seeded on
    // state.thread (not a frozen mockResolvedValue) so an ask-flow test's
    // turn-end refetch can return the recorded row too (issue #1088). The
    // explicit mockImplementation re-establishes the dynamic default: a
    // sibling test's mockResolvedValue clobber survives clearAllMocks
    // (which clears calls, not implementations).
    state.thread = [materialized("result_1"), materialized("result_2")];
    vi.mocked(conversation).mockImplementation(async () => state.thread);
  });

  it("shows no indicator when the active result tab is the latest primary", async () => {
    state.workingSet = [
      guidedDataset,
      materializedRow("result_1"),
      materializedRow("result_2"),
    ];
    renderPane();
    // Open the folded right sidebar (ADR-0083 cold-start posture). The resume
    // lands no view (#1689), so the user opens the latest result from the
    // start index -- its tab is the active result face.
    fireEvent.click(screen.getByRole("button", { name: EXPAND_RIGHT_SIDEBAR }));
    // Scope to the start index: the rail's preview button also names the
    // result in its aria-label.
    const sidebar = document.querySelector<HTMLElement>(".right-sidebar-body")!;
    fireEvent.click(await within(sidebar).findByRole("button", { name: /^result_2/ }));
    await waitFor(() =>
      expect(screen.getByRole("heading", { name: /q:result_2/ })).toBeInTheDocument(),
    );
    expect(screen.queryByText(HISTORY_MESSAGE)).not.toBeInTheDocument();
  });

  it("renders no instance tab (and no indicator surface) when nothing viewable resolves", async () => {
    // AC "(no result)": ADR-0155/#1689 -- the indicator rides the result
    // branch of the derivation, and an empty thread opens no instance tab
    // (the strip is the start tab alone).
    vi.mocked(conversation).mockResolvedValue([]);
    renderPane();
    fireEvent.click(screen.getByRole("button", { name: EXPAND_RIGHT_SIDEBAR }));
    await screen.findByRole("tab", { name: catalogFor("zh-CN")["session.tab.start"] });
    expect(screen.queryByText(HISTORY_MESSAGE)).not.toBeInTheDocument();
    expect(screen.getAllByRole("tab")).toHaveLength(1);
  });

  it("flags a history selection and the exit returns to the latest primary", async () => {
    renderPane();
    // Rail result-link click: moves the view onto the older result and opens
    // the right sidebar (dual-view linkage, ADR-0083).
    await clickRailResultLink("result_1");
    await waitFor(() =>
      expect(screen.getByRole("heading", { name: /q:result_1/ })).toBeInTheDocument(),
    );
    expect(screen.getByText(HISTORY_MESSAGE)).toBeInTheDocument();

    // "Back to latest" returns the view to the newest Materialized primary.
    fireEvent.click(screen.getByRole("button", { name: BACK_TO_LATEST }));
    await waitFor(() =>
      expect(screen.getByRole("heading", { name: /q:result_2/ })).toBeInTheDocument(),
    );
    expect(screen.queryByText(HISTORY_MESSAGE)).not.toBeInTheDocument();
  });

  it("the indicator yields when a new turn produces a result (produce = selected)", async () => {
    renderPane();
    await clickRailResultLink("result_1");
    await waitFor(() =>
      expect(screen.getByText(HISTORY_MESSAGE)).toBeInTheDocument(),
    );

    const outcome757 = materializedOutcome("result_3");
    vi.mocked(askQuestion).mockResolvedValueOnce(outcome757);
    // The recorded row the turn-end refetch returns (mock parity, #1088).
    state.thread = [...state.thread, recordedTurn("新一问", outcome757)];
    await submitQuestion("新一问");
    await waitFor(() =>
      expect(screen.getByRole("heading", { name: /新一问/ })).toBeInTheDocument(),
    );
    expect(screen.queryByText(HISTORY_MESSAGE)).not.toBeInTheDocument();
  });
});

describe("App right-sidebar rerun/retry actions (issue #758)", () => {
  // The zh-CN catalog accessible names for the three action buttons (issue
  // #139 convention: resolve from the catalog, never duplicate literals).
  const RERUN_LABEL = catalogFor("zh-CN")["disclosure.result.staleRerunLabel"];
  const RETRY_LABEL = catalogFor("zh-CN")["thread.outcome.retryLabel"];
  const EXPAND_RIGHT_SIDEBAR = catalogFor("zh-CN")["rightSidebar.expand"];

  // A working-set result descriptor marked stale by a source deletion (the
  // stale cascade). The right sidebar's stale anchor derives from this runtime
  // truth (ADR-0051), never from the thread snapshot.
  function staleResult(referenceName: string): WorkingSetRow {
    return {
      ...guidedDataset,
      reference_name: referenceName,
      display_name: referenceName,
      provenance: "materialized",
      stale: { reference_name: "people", display_name: "people", reason: "Deleted" },
    };
  }

  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(readRows).mockResolvedValue({
      columns: [],
      rows: [],
      total: 0,
      offset: 0,
      limit: 100,
    });
    // The shared wiring, centralized like the #757 and delete-source
    // describes above: a loaded source, the working-set mocks reading
    // state.workingSet lazily (the stale tests override the assignment), and
    // a never-settling ask baseline so every fired turn stays in flight for
    // the busy assertions; the recovery test overrides the FIRST call with
    // a deferred settle (once-implementations consume ahead of this).
    state.workingSet = [guidedDataset];
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
    vi.mocked(activeDataset).mockImplementation(async () => guidedDataset);
    vi.mocked(askQuestion).mockImplementation(
      () => new Promise<TurnOutcome>(() => {}),
    );
  });

  it("the stale banner's rerun fires the producing question and recovers the busy gate", async () => {
    // The viewed result is stale, so the banner's "ask again" advice is an
    // action: one click fires the question that produced the result as a
    // fresh turn -- direct, never through the composer draft. A deferred
    // settle makes BOTH halves of the busy gate observable (disabled while
    // the turn runs, re-enabled after it lands) plus the handler-level
    // guard, in one cycle.
    vi.mocked(conversation).mockResolvedValue([materialized("result_1")]);
    state.workingSet = [guidedDataset, staleResult("result_1")];
    let settleAsk!: (outcome: TurnOutcome) => void;
    vi.mocked(askQuestion).mockImplementationOnce(
      () => new Promise<TurnOutcome>((resolve) => { settleAsk = resolve; }),
    );
    renderPane();
    fireEvent.click(screen.getByRole("button", { name: EXPAND_RIGHT_SIDEBAR }));
    // The stale banner rides the result tab's stage -- open the tab from the
    // start index (the resume opens nothing; #1689).
    const startSidebar = document.querySelector<HTMLElement>(".right-sidebar-body")!;
    fireEvent.click(await within(startSidebar).findByRole("button", { name: /^result_1/ }));
    const rerun = await screen.findByRole("button", { name: RERUN_LABEL });
    fireEvent.click(rerun);
    await waitFor(() => expect(askQuestion).toHaveBeenCalledWith("sess-1", "q:result_1", []));
    // Busy gate: the fired turn is in flight, so the rerun disables until it
    // settles (the composer gate's mirror).
    expect(screen.getByRole("button", { name: RERUN_LABEL })).toBeDisabled();
    // Handler-level guard (belt-and-suspenders): no synthetic click pierces
    // a disabled button under React 19 (fireEvent and a native dispatchEvent
    // were both probed -- the framework drops both), so the guard is
    // verified at its own layer: a second direct handleAsk (the composer
    // path's fire, the same function ask-again funnels into) while the turn
    // is live is a no-op, not a double fire.
    await act(async () => {
      void capturedComposerFields!.handleAsk("q:result_1");
    });
    expect(askQuestion).toHaveBeenCalledTimes(1);
    // Settle as Textual (no working-set change, so the stale banner and its
    // rerun survive the landing) -- the gate reopens...
    await act(async () => {
      settleAsk({
        kind: "Textual",
        data: { text_kind: "Clarify", body: "done", assumption: null },
      });
    });
    await waitFor(() =>
      expect(screen.getByRole("button", { name: RERUN_LABEL })).toBeEnabled(),
    );
    // ...and the full cycle repeats: a second rerun fires again (the gate
    // recovers, not latches).
    fireEvent.click(screen.getByRole("button", { name: RERUN_LABEL }));
    await waitFor(() => expect(askQuestion).toHaveBeenCalledTimes(2));
  });

  it("the history-viewed stale banner's rerun fires the VIEWED result's question", async () => {
    // #757 x #758: the two features interleave at RightSidebarResult -- viewing
    // an older (stale) result must rerun THAT result's producing question,
    // never the latest turn's. The single-thread test above cannot tell the
    // two apart; this pins the provenance.
    vi.mocked(conversation).mockResolvedValue([
      materialized("result_1"),
      materialized("result_2"),
    ]);
    state.workingSet = [guidedDataset, staleResult("result_1")];
    renderPane();
    await clickRailResultLink("result_1");
    const rerun = await screen.findByRole("button", { name: RERUN_LABEL });
    fireEvent.click(rerun);
    await waitFor(() => expect(askQuestion).toHaveBeenCalledWith("sess-1", "q:result_1", []));
    expect(askQuestion).toHaveBeenCalledTimes(1);
  });

  it("the Failed card's retry fires that turn's question", async () => {
    vi.mocked(conversation).mockResolvedValue([failed("坏查询")]);
    renderPane();
    const retry = await screen.findByRole("button", { name: RETRY_LABEL });
    fireEvent.click(retry);
    await waitFor(() => expect(askQuestion).toHaveBeenCalledWith("sess-1", "坏查询", []));
    // Busy gate mirrors the rerun's: disabled while the fired turn runs.
    expect(screen.getByRole("button", { name: RETRY_LABEL })).toBeDisabled();
  });

  it("the Cancelled card's retry fires that turn's question", async () => {
    vi.mocked(conversation).mockResolvedValue([cancelled("中途取消")]);
    renderPane();
    const retry = await screen.findByRole("button", { name: RETRY_LABEL });
    fireEvent.click(retry);
    await waitFor(() => expect(askQuestion).toHaveBeenCalledWith("sess-1", "中途取消", []));
    // Busy gate mirrors the rerun/Failed siblings: disabled while in flight.
    expect(screen.getByRole("button", { name: RETRY_LABEL })).toBeDisabled();
  });
});

describe("App right-sidebar tab keyboard contract (issue #760, #1689 strip)", () => {
  // The zh-CN catalog accessible names (issue #139 convention: resolve from
  // the catalog, never duplicate literals).
  const EXPAND_RIGHT_SIDEBAR = catalogFor("zh-CN")["rightSidebar.expand"];
  const START_TAB = catalogFor("zh-CN")["session.tab.start"];
  // The rail's result card (NOT the start index's row -- the row is a
  // start-page pick and would replace the start tab).
  const RESULT_CARD = catalogFor("zh-CN")["result.title"].replace("{name}", "result_1");

  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [guidedDataset]; // a source is loaded
    // A materialized primary so the start index carries a result row; the
    // instance tabs are opened from those rows (#1689: resume opens nothing).
    state.thread = [materialized("result_1")];
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
    vi.mocked(activeDataset).mockImplementation(async () => guidedDataset);
    vi.mocked(readRows).mockResolvedValue({
      columns: [],
      rows: [],
      total: 0,
      offset: 0,
      limit: 100,
    });
    vi.mocked(conversation).mockImplementation(async () => state.thread);
  });

  /** Expand the folded right sidebar (ADR-0083 cold-start posture). The
   *  guide model: a start-page pick REPLACES the start tab, the "+" pin
   *  re-opens it, and the rail's result card opens beside the held tabs.
   *  The strip is then [people, start, result]; the keyboard tests begin at
   *  start. */
  async function openRightSidebarTabs(): Promise<{
    startTab: HTMLElement;
    resultTab: HTMLElement;
    datasetTab: HTMLElement;
  }> {
    fireEvent.click(screen.getByRole("button", { name: EXPAND_RIGHT_SIDEBAR }));
    // The pick replaces the start tab; the pin brings it back beside the
    // opened dataset (a fresh chip element -- query after the swap).
    fireEvent.click(await screen.findByRole("button", { name: /^people/ }));
    const datasetTab = await screen.findByRole("tab", { name: /^people/ });
    fireEvent.click(screen.getByRole("button", { name: START_TAB }));
    const startTab = await screen.findByRole("tab", { name: START_TAB });
    // The rail card is NOT a start-page pick: it opens without the replace.
    fireEvent.click(await screen.findByRole("button", { name: RESULT_CARD }));
    const resultTab = await screen.findByRole("tab", { name: /q:result_1/ });
    fireEvent.click(startTab);
    return { startTab, resultTab, datasetTab };
  }

  /** The per-tab tabpanel the tab's aria-controls points at (a child of
   *  .right-sidebar-body). Only the ACTIVE instance panel is mounted (#1689);
   *  the start panel is always mounted. */
  function panelOf(tab: HTMLElement): HTMLElement {
    return document.getElementById(tab.getAttribute("aria-controls")!)!;
  }

  it("keeps only the selected tab in the tab sequence (roving tabindex)", async () => {
    renderPane();
    const { startTab, resultTab, datasetTab } = await openRightSidebarTabs();
    // The manual open lands the start tab (ADR-0155): it holds tabindex 0,
    // the instance tabs are skipped.
    expect(startTab).toHaveAttribute("aria-selected", "true");
    expect(startTab).toHaveAttribute("tabindex", "0");
    expect(resultTab).toHaveAttribute("tabindex", "-1");
    expect(datasetTab).toHaveAttribute("tabindex", "-1");
    // Activating an instance tab moves the roving tabindex onto it.
    fireEvent.click(resultTab);
    expect(resultTab).toHaveAttribute("aria-selected", "true");
    expect(resultTab).toHaveAttribute("tabindex", "0");
    expect(startTab).toHaveAttribute("tabindex", "-1");
  });

  it("ArrowRight walks start -> result, then wraps to the head, moving focus, content follows", async () => {
    renderPane();
    const { startTab, resultTab, datasetTab } = await openRightSidebarTabs();
    startTab.focus();
    fireEvent.keyDown(startTab, { key: "ArrowRight" });

    // First stop: the result tab (the strip tail) -- the viewed result's
    // stage surfaces.
    expect(resultTab).toHaveAttribute("aria-selected", "true");
    expect(resultTab).toHaveFocus();
    expect(startTab).toHaveAttribute("tabindex", "-1");
    expect(resultTab).toHaveAttribute("tabindex", "0");
    expect(
      within(panelOf(resultTab)).getByRole("heading", { name: /q:result_1/ }),
    ).toBeInTheDocument();

    // Second stop: the wrap lands on the head -- the dataset tab, whose
    // detail surfaces.
    fireEvent.keyDown(resultTab, { key: "ArrowRight" });
    expect(datasetTab).toHaveAttribute("aria-selected", "true");
    expect(datasetTab).toHaveFocus();
    expect(
      within(panelOf(datasetTab)).getByRole("heading", { name: /^people/ }),
    ).toBeInTheDocument();
  });

  it("wraps over the rendered set when only one instance tab is open", async () => {
    // Datasets loaded, an empty thread (no result row to open): the pick
    // replaces the start tab, the pin re-opens it, and the rendered set is
    // [dataset, start]. The wrap rides the RENDERED tabs (ADR-0155/#1689) --
    // a regression back to indexing a fixed identity list would resolve a
    // phantom tab, clamp back with a null focus target, and strand the
    // keyboard user.
    state.thread = [];
    renderPane();
    fireEvent.click(screen.getByRole("button", { name: EXPAND_RIGHT_SIDEBAR }));
    await screen.findByRole("tab", { name: START_TAB });
    fireEvent.click(await screen.findByRole("button", { name: /^people/ }));
    const datasetTab = await screen.findByRole("tab", { name: /^people/ });
    fireEvent.click(screen.getByRole("button", { name: START_TAB }));
    // The pin's chip is a FRESH element (the pick unmounted the seeded one).
    const startTab = await screen.findByRole("tab", { name: START_TAB });
    expect(screen.getAllByRole("tab")).toHaveLength(2);

    startTab.focus();
    fireEvent.keyDown(startTab, { key: "ArrowRight" });
    expect(datasetTab).toHaveAttribute("aria-selected", "true");
    expect(datasetTab).toHaveFocus();
    fireEvent.keyDown(datasetTab, { key: "ArrowRight" });
    expect(startTab).toHaveAttribute("aria-selected", "true");
    expect(startTab).toHaveFocus();
    // From the head the strip's End lands on its tail (the start tab).
    fireEvent.click(datasetTab);
    datasetTab.focus();
    fireEvent.keyDown(datasetTab, { key: "End" });
    expect(startTab).toHaveAttribute("aria-selected", "true");
    expect(startTab).toHaveFocus();
  });

  it("ArrowLeft wraps from the first tab back to the last", async () => {
    renderPane();
    const { resultTab, datasetTab } = await openRightSidebarTabs();
    fireEvent.click(datasetTab);
    datasetTab.focus();
    fireEvent.keyDown(datasetTab, { key: "ArrowLeft" });

    expect(resultTab).toHaveAttribute("aria-selected", "true");
    expect(resultTab).toHaveFocus();
  });

  it("ArrowRight wraps from the last tab back to the first", async () => {
    renderPane();
    const { startTab, resultTab, datasetTab } = await openRightSidebarTabs();
    startTab.focus();
    // Three consecutive ArrowRights walk start -> result -> dataset,
    // then wrap from the last tab back to the first (a bare focus() on an
    // inactive tab would not -- the handler reads the tab state, so each
    // press moves from the tab it activated).
    fireEvent.keyDown(startTab, { key: "ArrowRight" });
    fireEvent.keyDown(resultTab, { key: "ArrowRight" });
    fireEvent.keyDown(datasetTab, { key: "ArrowRight" });

    expect(startTab).toHaveAttribute("aria-selected", "true");
    expect(startTab).toHaveFocus();
    // Pins the aria-selected toggle's inactive half on the keyboard path;
    // the mouse test carried it alone before.
    expect(datasetTab).toHaveAttribute("aria-selected", "false");
  });

  it("Home and End jump to the first and last tab", async () => {
    renderPane();
    const { startTab, resultTab, datasetTab } = await openRightSidebarTabs();
    startTab.focus();
    fireEvent.keyDown(startTab, { key: "Home" });
    expect(datasetTab).toHaveAttribute("aria-selected", "true");
    expect(datasetTab).toHaveFocus();

    fireEvent.keyDown(datasetTab, { key: "End" });
    expect(resultTab).toHaveFocus();
  });

  it("the start panel stays mounted; instance panels mount only while active (#1689)", async () => {
    renderPane();
    const { startTab, resultTab, datasetTab } = await openRightSidebarTabs();
    const startPanel = panelOf(startTab);
    const resultPanelId = resultTab.getAttribute("aria-controls")!;
    // After the helper, the start tab is active: the start panel shows and
    // BOTH instance panels are unmounted -- the issue #1060 keep-alive
    // retired with #1689 (active-only mounting: a same-session switch
    // remounts, landing at the top).
    expect(startPanel).toHaveAttribute("role", "tabpanel");
    expect(startPanel).not.toHaveAttribute("hidden");
    expect(document.getElementById(resultPanelId)).toBeNull();
    // Activating the result tab mounts ITS panel, labelled by its own tab;
    // the start panel stays put but hides.
    fireEvent.click(resultTab);
    const resultPanel = document.getElementById(resultPanelId)!;
    expect(resultPanel).toHaveAttribute("role", "tabpanel");
    expect(resultPanel.getAttribute("aria-labelledby")).toBe(resultTab.id);
    expect(startPanel).toHaveAttribute("hidden");
    // The mounted instance panel is the ONLY one: the dataset panel left
    // with its tab's deactivation.
    expect(
      document.getElementById(datasetTab.getAttribute("aria-controls")!),
    ).toBeNull();
    // Back to start: the start panel returns visible; the instance panel
    // unmounts.
    fireEvent.click(startTab);
    expect(startPanel).not.toHaveAttribute("hidden");
    expect(document.getElementById(resultPanelId)).toBeNull();
  });

  it("a dataset tab keeps its own detail across a tab roundtrip (#1689)", async () => {
    // A second source so the tab has somewhere to go; row_count 9
    // distinguishes its detail line (行数：9) from people's (行数：1). Set
    // before renderPane: the listWorkingSet mock reads state lazily. The old
    // working-set pick retired with #1689 -- the pick IS the active dataset
    // tab -- so this pins the replacement contract: each tab's detail
    // follows its own reference across switches.
    const orders: DatasetDescriptor = {
      ...guidedDataset,
      reference_name: "orders",
      display_name: "orders",
      row_count: 9,
      sample: [["1", "ord-1"]],
    };
    state.workingSet = [guidedDataset, orders];
    renderPane();
    const { startTab, resultTab } = await openRightSidebarTabs();
    fireEvent.click(startTab);
    fireEvent.click(await screen.findByRole("button", { name: /^orders/ }));
    const ordersTab = await screen.findByRole("tab", { name: /^orders/ });
    expect(
      await within(panelOf(ordersTab)).findByText(/行数：9/),
    ).toBeInTheDocument();

    // A roundtrip through the result tab unmounts the orders panel
    // (active-only mounting) yet the SAME dataset's detail returns -- the
    // tab's identity is the reference.
    fireEvent.click(resultTab);
    fireEvent.click(ordersTab);
    expect(within(panelOf(ordersTab)).getByText(/行数：9/)).toBeInTheDocument();
  });

  it("the session error banner stays visible from both tabs (issue #1060)", async () => {
    // The banners live ABOVE both panels -- they belong to the session, not
    // either tab -- so hiding a panel must never hide them. A rename
    // rejection surfaces through s.error (runSimpleMutation -> setError)
    // as the pane's right-sidebar ErrorBanner, rendered outside the tabpanels.
    vi.mocked(renameDataset).mockRejectedValueOnce({
      kind: "RenameDataset",
      data: { kind: "DisplayTaken", data: "员工表" },
    });
    renderPane();
    const { startTab, resultTab, datasetTab } = await openRightSidebarTabs();
    // The rename trigger lives on the working-set row (the start panel) --
    // the same door production uses, only reachable while the start panel
    // shows.
    fireEvent.click(startTab);
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: /^people/ }),
      ).toBeInTheDocument(),
    );
    submitRename(/重命名/, "员工表");
    const banner = await screen.findByText(
      /显示名「员工表」已被其他数据集使用/,
    );
    expect(banner).toBeVisible();
    fireEvent.click(resultTab);
    // The start panel is hidden now; the banner must not ride inside it.
    expect(banner).toBeVisible();
    fireEvent.click(datasetTab);
    expect(banner).toBeVisible();
  });

  it("a delete failure's verb-labelled banner stays visible from both tabs (issue #1060)", async () => {
    // The rename sample above pins the both-tabs shape; this one restores
    // the delete verb's end-to-end anchor: a typed RemoveSource refusal
    // (issue #121) renders under the 删源失败 prefix through the seam's
    // sink into the same pane-level strip, never mislabelled as another
    // operation's failure or a turn outcome (issue #125).
    vi.mocked(removeSource).mockRejectedValueOnce({
      kind: "RemoveSource",
      data: { kind: "NotFound", data: "people" },
    });
    renderPane();
    const { startTab, resultTab } = await openRightSidebarTabs();
    fireEvent.click(startTab);
    await waitFor(() =>
      expect(
        screen.getByRole("button", { name: /^people/ }),
      ).toBeInTheDocument(),
    );
    fireEvent.click(screen.getByRole("button", { name: /删除/ }));
    // Confirm at the in-app AlertDialog (#759): its Action's accessible
    // name is the bare 删除 (the row trigger carries "删除 people").
    fireEvent.click(screen.getByRole("button", { name: "删除" }));
    const banner = await screen.findByText(
      /删源失败：找不到引用名为「people」的数据集/,
    );
    expect(banner).toBeVisible();
    // No other operation's prefix, and no rail Failed card (issue #125).
    expect(screen.queryByText(failedPrefix("load"))).not.toBeInTheDocument();
    expect(screen.queryByText(failedPrefix("rename"))).not.toBeInTheDocument();
    expect(
      document.querySelector(".turn-outcome.failed"),
    ).not.toBeInTheDocument();
    // The strip is pane-level: hiding the start panel never hides it.
    fireEvent.click(resultTab);
    expect(banner).toBeVisible();
  });

  it("mouse clicks still switch tabs", async () => {
    renderPane();
    const { startTab, resultTab, datasetTab } = await openRightSidebarTabs();
    fireEvent.click(resultTab);
    expect(resultTab).toHaveAttribute("aria-selected", "true");
    expect(datasetTab).toHaveAttribute("aria-selected", "false");
    expect(
      within(panelOf(resultTab)).getByRole("heading", { name: /q:result_1/ }),
    ).toBeInTheDocument();
    fireEvent.click(datasetTab);
    expect(datasetTab).toHaveAttribute("aria-selected", "true");
    expect(resultTab).toHaveAttribute("aria-selected", "false");
    fireEvent.click(startTab);
    expect(startTab).toHaveAttribute("aria-selected", "true");
    expect(datasetTab).toHaveAttribute("aria-selected", "false");
  });

  it("pins the right-sidebar tabpanel base type to 14px (issue #864)", async () => {
    // The panel is the right sidebar's type root: every text node that does not
    // carry an explicit size inherits from here. Without the text-sm baseline
    // the bare inheritors render at the 16px document default (one step above
    // the body-md token) -- pin it so the baseline cannot silently drop.
    renderPane();
    const { resultTab } = await openRightSidebarTabs();
    fireEvent.click(resultTab);
    expect(panelOf(resultTab).className.split(/\s+/)).toContain("text-sm");
  });
});

describe("App working-set empty state (issue #792)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [];
    state.thread = [];
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
  });

  it("routes the start tab's add-data entry through the ingest pipeline", async () => {
    // AC2 (ADR-0155 re-homed): the all-empty library face's add-data menu
    // opens the file picker, and the picked path enters the SAME
    // handleIngestMany pipeline as the composer's + entry -- session identity
    // + path are the contract. The empty face lives on the start tab.
    vi.mocked(open).mockResolvedValue("/x/a.csv");
    vi.mocked(ingestFile).mockImplementation(async () => {
      state.workingSet = [guidedDataset];
      return { kind: "Loaded", data: guidedDataset };
    });
    renderPane();
    // The empty face sits in the folded start panel (jsdom clicks through
    // the inert tree); no tab exists to click -- the strip is empty. The
    // card's entry is one menu trigger (#1708): scoped to the sidebar body
    // (the composer's + trigger carries the same accessible name), opened
    // with the #1595 pointerdown gesture.
    const sidebar = document.querySelector<HTMLElement>(".right-sidebar-body")!;
    const trigger = within(sidebar).getByRole("button", { name: "添加数据" });
    fireEvent.pointerDown(trigger);
    fireEvent.click(trigger);
    fireEvent.click(await screen.findByRole("menuitem", { name: "添加数据文件" }));
    await waitFor(() => expect(ingestFile).toHaveBeenCalledWith("sess-1", "/x/a.csv"));
    // The load settles: the start face stops being the all-empty card and
    // becomes a real index (the dataset row + its section count surface).
    // Ingest opens NO instance tab (#1689) -- the strip stays empty.
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /^people/ })).toBeInTheDocument(),
    );
    expect(screen.getByRole("heading", { name: "数据源（1）" })).toBeInTheDocument();
    expect(screen.queryAllByRole("tab")).toHaveLength(0);
    expect(screen.queryByText(/这里还什么都没有/)).not.toBeInTheDocument();
  });

  it("auto-expands the folded panel onto the start tab on the first content landing", async () => {
    // ADR-0155's ingest leg of the landing semantics: a fresh session's
    // first dataset load expands the cold-start-folded panel, and ingest
    // opens nothing (#1689) -- the landing tab stays start.
    vi.mocked(open).mockResolvedValue("/x/a.csv");
    vi.mocked(ingestFile).mockImplementation(async () => {
      state.workingSet = [guidedDataset];
      return { kind: "Loaded", data: guidedDataset };
    });
    renderPane();
    const pane = document.querySelector(".session-pane")!;
    expect(pane.classList.contains("right-sidebar-collapsed")).toBe(true);
    // The all-empty face's menu trigger sits in the folded panel (mounted,
    // inert in production; jsdom clicks through) -- the landing posture is
    // what this pin owns, not the reach path. Scoped to the sidebar body
    // (the composer's + trigger carries the same accessible name, #1708).
    const sidebar = document.querySelector<HTMLElement>(".right-sidebar-body")!;
    const trigger = within(sidebar).getByRole("button", { name: "添加数据" });
    fireEvent.pointerDown(trigger);
    fireEvent.click(trigger);
    fireEvent.click(screen.getByRole("menuitem", { name: "添加数据文件" }));
    await waitFor(() =>
      expect(pane.classList.contains("right-sidebar-collapsed")).toBe(false),
    );
    // The landing expands onto the EMPTY strip: the start face is what
    // shows, held by the "+" pin -- no chip, no pointer to move.
    expect(screen.queryByRole("tab", { name: "开始" })).not.toBeInTheDocument();
    expect(screen.queryAllByRole("tab")).toHaveLength(0);
    expect(screen.getByRole("button", { name: "开始" })).toBeInTheDocument();
    // The landing opened no instance tab either.
  });
});

describe("App delete-source flow (issue #38)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [guidedDataset];
    vi.mocked(listWorkingSet).mockImplementation(async () => state.workingSet);
  });

  it("titles the start section with the dataset count (issue #790)", async () => {
    renderPane();
    // The list panel retired with #1689; the count now rides the start tab's
    // sources section title once the load settles (the guided source is an
    // upload, so #1717 splits it into the sources section).
    await waitFor(() =>
      expect(
        screen.getByRole("heading", { name: "数据源（1）" }),
      ).toBeInTheDocument(),
    );
  });
});

describe("App session-header name fallback (ADR-0060)", () => {
  // useShellSessions mints a new session with name "" until the backend's
  // display_name round-trip lands; the session-header must render the
  // localized "新会话" placeholder (zh-CN catalog) -- never an empty header
  // span. A regression that swaps `||` for `??` (which only catches null /
  // undefined) or drops the fallback leaves the header blank during the
  // new-session window.
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("renders the localized default name when sessionName is empty", async () => {
    renderPane("zh-CN", "");
    await waitFor(() => expect(screen.getByText("新会话")).toBeInTheDocument());
  });
});

describe("SessionPane pending-payload consumption (#500)", () => {
  // The cold-start submit carries BOTH pending payloads onto the minted
  // session: pendingIngestPaths (the "+" file queue) + pendingQuestion. The
  // pane consumes them in ONE coordinated effect -- files first, question
  // second, and a halted batch hands the question back to the bar draft via
  // onSeedDraft instead of firing it underneath the guidance / error.

  const loadedDataset: DatasetDescriptor = {
    reference_name: "people",
    display_name: "people",
    source_path: "/x/a.csv",
    row_count: 1,
    fingerprint: "ff".repeat(32),
    size_bytes: 0,
    source_kind: "file",
    columns: [{ name: "id", canonical_type: "BIGINT" }],
    sample: [["1"]],
    rectify: { kind: "NotApplicable" },
    privacy: { send_samples: true, type_only_columns: [] },
  };

  // The two park tests below start identically: first file loads, second needs
  // guidance, so the batch PARKS on the dialog (#748). One place builds the
  // mock chain so the payload can't drift between them.
  function mockBatchParksOnGuidance() {
    vi.mocked(ingestFile)
      .mockResolvedValueOnce({ kind: "Loaded", data: loadedDataset })
      .mockResolvedValueOnce({
        kind: "NeedsGuidance",
        data: {
          source_path: "/x/m.xlsx",
          workbook_name: "m.xlsx",
          sheets: [
            {
              name: "Sheet1",
              preview: [["a"]],
              total_rows: 1,
              state: { kind: "NeedsGuidance", data: { reason: "MultipleHeaderRows" } },
            },
          ],
        },
      });
  }

  interface PendingPayload {
    pendingIngestPaths?: string[];
    pendingDirectories?: string[];
    pendingQuestion?: string | null;
    pendingSkillInvocations?: string[];
    strictMode?: boolean;
  }

  function renderPaneWithPending(payload: PendingPayload): {
    onIngestConsumed: ReturnType<typeof vi.fn>;
    onQuestionConsumed: ReturnType<typeof vi.fn>;
    onSeedDraft: ReturnType<typeof vi.fn>;
    onSeedInvocations: ReturnType<typeof vi.fn>;
    rerender: (payload: PendingPayload) => void;
  } {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    const onIngestConsumed = vi.fn();
    const onQuestionConsumed = vi.fn();
    const onSeedDraft = vi.fn();
    const onSeedInvocations = vi.fn();
    const approvalEvents: UseApprovalEvents = {
      approvalsBySession: new Map(),
      pendingApprovalSids: new Set(),
      respond: () => {},
      clearSession: () => {},
      settleSession: () => {},
    };
    const pane = (
      <SessionPane
        sessionId="sess-1"
        isActive={true}
        pendingIngestPaths={payload.pendingIngestPaths ?? []}
        pendingDirectories={payload.pendingDirectories ?? []}
        pendingSkillInvocations={payload.pendingSkillInvocations ?? []}
        onIngestConsumed={onIngestConsumed}
        pendingQuestion={payload.pendingQuestion ?? null}
        onQuestionConsumed={onQuestionConsumed}
        onSeedDraft={onSeedDraft}
        onSeedData={() => {}}
        onSeedInvocations={onSeedInvocations}
        onStageQuote={() => {}}
        onComposerFields={() => {}}
        onComposerFieldsUnmount={() => {}}
        sessionName="pending"
        onFirstTurnSettled={() => {}}
        approvalEvents={approvalEvents}
        {...HEADER_MGMT_PROPS}
      />
    );
    const tree = (
      <QueryClientProvider client={queryClient}>
        {withIntlAt("zh-CN", pane)}
      </QueryClientProvider>
    );
    const view = render(
      payload.strictMode ? <StrictMode>{tree}</StrictMode> : tree,
    );
    const rerender = (next: PendingPayload) => {
      const nextPane = (
        <SessionPane
          sessionId="sess-1"
          isActive={true}
          pendingIngestPaths={next.pendingIngestPaths ?? []}
          pendingDirectories={next.pendingDirectories ?? []}
          pendingSkillInvocations={next.pendingSkillInvocations ?? []}
          onIngestConsumed={onIngestConsumed}
          pendingQuestion={next.pendingQuestion ?? null}
          onQuestionConsumed={onQuestionConsumed}
          onSeedDraft={onSeedDraft}
          onSeedData={() => {}}
          onSeedInvocations={onSeedInvocations}
          onStageQuote={() => {}}
          onComposerFields={() => {}}
          onComposerFieldsUnmount={() => {}}
          sessionName="pending"
          onFirstTurnSettled={() => {}}
          approvalEvents={approvalEvents}
          {...HEADER_MGMT_PROPS}
        />
      );
      const nextTree = (
        <QueryClientProvider client={queryClient}>
          {withIntlAt("zh-CN", nextPane)}
        </QueryClientProvider>
      );
      view.rerender(
        next.strictMode ? <StrictMode>{nextTree}</StrictMode> : nextTree,
      );
    };
    return {
      onIngestConsumed,
      onQuestionConsumed,
      onSeedDraft,
      onSeedInvocations,
      rerender,
    };
  }

  beforeEach(() => {
    vi.clearAllMocks();
    state.workingSet = [];
    state.thread = [];
    vi.mocked(listWorkingSet).mockResolvedValue([]);
    vi.mocked(activeDataset).mockResolvedValue(null);
    // The question fires through handleAsk; reject the turn so it settles
    // without appending a thread entry (the assertion targets the call order,
    // not the outcome).
    vi.mocked(askQuestion).mockRejectedValue(new Error("settle the turn"));
  });

  it("ingests the pending file list BEFORE firing the pending question", async () => {
    vi.mocked(ingestFile).mockResolvedValue({
      kind: "Loaded",
      data: loadedDataset,
    });
    const { onIngestConsumed, onQuestionConsumed } = renderPaneWithPending({
      pendingIngestPaths: ["/x/a.csv", "/x/b.csv"], pendingDirectories: [],
      pendingQuestion: "how many rows?",
    });

    await waitFor(() =>
      expect(askQuestion).toHaveBeenCalledWith("sess-1", "how many rows?", []),
    );
    expect(ingestFile).toHaveBeenCalledTimes(2);
    expect(ingestFile).toHaveBeenNthCalledWith(1, "sess-1", "/x/a.csv");
    expect(ingestFile).toHaveBeenNthCalledWith(2, "sess-1", "/x/b.csv");
    // Files landed strictly before the question fired.
    expect(vi.mocked(ingestFile).mock.invocationCallOrder[1]).toBeLessThan(
      vi.mocked(askQuestion).mock.invocationCallOrder[0],
    );
    // Both payloads clear upfront so a remount cannot re-fire either.
    expect(onIngestConsumed).toHaveBeenCalledTimes(1);
    expect(onQuestionConsumed).toHaveBeenCalledTimes(1);
  });

  it("fires the pending question alone when no files are pending", async () => {
    renderPaneWithPending({ pendingQuestion: "bare question" });
    await waitFor(() =>
      expect(askQuestion).toHaveBeenCalledWith("sess-1", "bare question", []),
    );
    expect(ingestFile).not.toHaveBeenCalled();
  });

  it("ingests a drop-to-create file without a question", async () => {
    vi.mocked(ingestFile).mockResolvedValue({
      kind: "Loaded",
      data: loadedDataset,
    });
    const { onIngestConsumed } = renderPaneWithPending({
      pendingIngestPaths: ["/x/drop.csv"], pendingDirectories: [],
    });
    await waitFor(() =>
      expect(ingestFile).toHaveBeenCalledWith("sess-1", "/x/drop.csv"),
    );
    expect(onIngestConsumed).toHaveBeenCalledTimes(1);
    expect(askQuestion).not.toHaveBeenCalled();
  });

  it("consumes a mint-carried directory through the commit chain (#1707)", async () => {
    // ADR-0157: a minted session carries staged directories on
    // pendingDirectories (the commit chain's leading leg). The mount
    // consumption runs it; no file batch, no question in this payload.
    vi.mocked(ingestDirectory).mockResolvedValue({
      kind: "Loaded",
      data: loadedDataset,
    });
    const { onIngestConsumed } = renderPaneWithPending({
      pendingDirectories: ["/x/ds"],
    });
    await waitFor(() =>
      expect(ingestDirectory).toHaveBeenCalledWith("sess-1", "/x/ds"),
    );
    expect(onIngestConsumed).toHaveBeenCalledTimes(1);
    // The chain consumes the directory exactly once (the dedup key guards a
    // remount re-fire); this payload has no file leg to call.
    expect(vi.mocked(ingestDirectory)).toHaveBeenCalledTimes(1);
  });

  it("holds the question fully pending while the batch parks on guidance, seeding the draft on cancel-halt (#500, #748)", async () => {
    // First file loads, second needs guidance -> the batch PARKS (#748): the
    // handleIngestMany Promise stays pending while the dialog is open, so the
    // auto-ask neither fires NOR seeds the draft underneath the dialog.
    // Cancelling the dialog cancel-halts the batch -- the question is then
    // seeded back into the session's draft so it is never silently lost.
    mockBatchParksOnGuidance();
    const { onSeedDraft } = renderPaneWithPending({
      pendingIngestPaths: ["/x/a.csv", "/x/m.xlsx"], pendingDirectories: [],
      pendingQuestion: "how many rows?",
    });

    // The guidance dialog owns the user's attention; the question is held
    // back entirely until the park resolves.
    await waitFor(() => expect(screen.getByRole("dialog")).toBeInTheDocument());
    expect(onSeedDraft).not.toHaveBeenCalled();
    expect(askQuestion).not.toHaveBeenCalled();

    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: /取消/ }),
    );
    await waitFor(() =>
      expect(onSeedDraft).toHaveBeenCalledWith("sess-1", "how many rows?"),
    );
    expect(askQuestion).not.toHaveBeenCalled();
  });

  it("fires the pending question after a guided load drains the parked batch (#500, #748)", async () => {
    // Same park, but the user resolves the guidance: the guided file loads,
    // the queued remainder drains, and the #500 gate releases the auto-ask.
    mockBatchParksOnGuidance();
    vi.mocked(ingestFileGuided).mockResolvedValueOnce({
      kind: "Loaded",
      data: loadedDataset,
    });
    renderPaneWithPending({
      pendingIngestPaths: ["/x/a.csv", "/x/m.xlsx"], pendingDirectories: [],
      pendingQuestion: "how many rows?",
    });

    await waitFor(() => expect(screen.getByRole("dialog")).toBeInTheDocument());
    expect(askQuestion).not.toHaveBeenCalled();
    // The deferred sheet starts unticked (ADR-0148): tick it before the submit
    // -- the dialog refuses an empty selection.
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("checkbox", {
        name: "导入 Sheet1",
      }),
    );
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "加载" }),
    );

    await waitFor(() =>
      expect(askQuestion).toHaveBeenCalledWith("sess-1", "how many rows?", []),
    );
    await waitFor(() =>
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
    );
  });

  it("holds the question back when the first file errors", async () => {
    vi.mocked(ingestFile).mockResolvedValue({
      kind: "Error",
      data: { kind: "Parse", data: { detail: "bad csv" } },
    });
    const { onSeedDraft } = renderPaneWithPending({
      pendingIngestPaths: ["/x/bad.csv"], pendingDirectories: [],
      pendingQuestion: "how many rows?",
    });

    await waitFor(() =>
      expect(onSeedDraft).toHaveBeenCalledWith("sess-1", "how many rows?"),
    );
    expect(askQuestion).not.toHaveBeenCalled();
  });

  it("re-seeds the staged invocations alongside the question when the first file errors (review I1, #991)", async () => {
    vi.mocked(ingestFile).mockResolvedValue({
      kind: "Error",
      data: { kind: "Parse", data: { detail: "bad csv" } },
    });
    const { onSeedDraft, onSeedInvocations } = renderPaneWithPending({
      pendingIngestPaths: ["/x/bad.csv"], pendingDirectories: [],
      pendingQuestion: "how many rows?",
      pendingSkillInvocations: ["charting", "sql-coach"],
    });

    await waitFor(() =>
      expect(onSeedDraft).toHaveBeenCalledWith("sess-1", "how many rows?"),
    );
    // The pick + the question are one atomic intent: the abort path
    // returns BOTH, never the question alone.
    expect(onSeedInvocations).toHaveBeenCalledWith("sess-1", [
      "charting",
      "sql-coach",
    ]);
    expect(askQuestion).not.toHaveBeenCalled();
  });

  it("consumes each payload exactly once under React.StrictMode (dev remount)", async () => {
    // StrictMode dev double-invokes effects on mount; the payload-key dedup
    // must hold so the files ingest + the question fires exactly once.
    vi.mocked(ingestFile).mockResolvedValue({
      kind: "Loaded",
      data: loadedDataset,
    });
    renderPaneWithPending({
      pendingIngestPaths: ["/x/a.csv"], pendingDirectories: [],
      pendingQuestion: "once only",
      strictMode: true,
    });

    await waitFor(() => expect(askQuestion).toHaveBeenCalledTimes(1));
    expect(ingestFile).toHaveBeenCalledTimes(1);
  });

  it("re-arms for a different pending payload on an already-mounted pane (#500)", async () => {
    // consumedPendingRef dedups by payload KEY (JSON.stringify of the
    // paths+question pair). A DIFFERENT payload on the same mounted pane must
    // produce a different key and consume again — a second drop onto an active
    // session must not be silently dropped by stale dedup.
    vi.mocked(ingestFile).mockResolvedValue({
      kind: "Loaded",
      data: loadedDataset,
    });
    const { rerender, onIngestConsumed } = renderPaneWithPending({
      pendingIngestPaths: ["/x/a.csv"], pendingDirectories: [],
    });

    // First payload consumed.
    await waitFor(() =>
      expect(ingestFile).toHaveBeenCalledWith("sess-1", "/x/a.csv"),
    );
    expect(onIngestConsumed).toHaveBeenCalledTimes(1);

    // Simulate the shell clearing the prop then a new drop landing.
    rerender({ pendingIngestPaths: [] });
    rerender({ pendingIngestPaths: ["/x/b.csv"] });

    // Second distinct payload consumed again — not blocked by stale dedup.
    await waitFor(() =>
      expect(ingestFile).toHaveBeenCalledWith("sess-1", "/x/b.csv"),
    );
    expect(onIngestConsumed).toHaveBeenCalledTimes(2);
    expect(ingestFile).toHaveBeenCalledTimes(2);
  });
});

describe("SessionPane session-query error banner (#763)", () => {
  // The three session queries (working set / active / thread) coalesce through
  // `data ??` empty fallbacks, so a fetch or refetch failure used to render as
  // a pristine empty session -- indistinguishable from a fresh one. The banner
  // is the shared error face for all three; it is a non-blocking disclosure
  // (derivations keep rendering, the composer stays live) with a retry that
  // refetches only the errored queries.
  const BANNER_TITLE = catalogFor("zh-CN")["session.queries.errorTitle"];
  const RETRY_LABEL = catalogFor("zh-CN")["common.retry"];
  const RAIL_EMPTY = catalogFor("zh-CN")["session.rail.empty"];

  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(listWorkingSet).mockResolvedValue([]);
    vi.mocked(activeDataset).mockResolvedValue(null);
    vi.mocked(conversation).mockResolvedValue([]);
  });

  it("renders no banner and logs nothing while all session queries are healthy", async () => {
    const warnSpy = vi.spyOn(log, "warn");
    renderPane();

    await waitFor(() => expect(conversation).toHaveBeenCalled());
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    // The warn belongs to the error-set effect, not to rendering: a healthy
    // pane stays silent.
    expect(warnSpy).not.toHaveBeenCalled();
  });

  it("renders one destructive banner with a retry when the thread query fails", async () => {
    vi.mocked(conversation).mockRejectedValue(new Error("ipc down"));
    renderPane();

    // The banner replaces the silent empty-session degradation.
    const banner = await screen.findByRole("alert");
    expect(banner).toHaveTextContent(BANNER_TITLE);
    expect(document.querySelectorAll("[data-slot=\"alert\"]")).toHaveLength(1);
    expect(screen.getByRole("button", { name: RETRY_LABEL })).toBeEnabled();
    // The disclosure's slot and severity: inside the conversation column,
    // between the session header and the rail, in the destructive variant.
    const header = document.querySelector(".session-header")!;
    const rail = document.querySelector(".session-rail")!;
    expect(
      banner.compareDocumentPosition(header) & Node.DOCUMENT_POSITION_PRECEDING,
    ).toBeTruthy();
    // banner precedes the rail: rail compared against the banner yields the
    // PRECEDING bit for the banner.
    expect(
      rail.compareDocumentPosition(banner) & Node.DOCUMENT_POSITION_PRECEDING,
    ).toBeTruthy();
    expect(banner.className).toContain("border-destructive/40");
    // Non-blocking: the thread fell back to EMPTY_THREAD, so the rail keeps
    // its fresh-session hint -- the error state does not blank the pane.
    expect(screen.getByText(RAIL_EMPTY)).toBeInTheDocument();
  });

  it("shows the same banner for a working-set failure (shared error face)", async () => {
    vi.mocked(listWorkingSet).mockRejectedValue(new Error("ws down"));
    renderPane();

    expect(await screen.findByText(BANNER_TITLE)).toBeInTheDocument();
  });

  it("shows the same banner for an active-dataset failure (shared error face)", async () => {
    // Each query's error branch feeds the aggregate independently; pin the
    // active branch too so a future narrowing of the memo cannot silently
    // drop it.
    vi.mocked(activeDataset).mockRejectedValue(new Error("active down"));
    renderPane();

    expect(await screen.findByText(BANNER_TITLE)).toBeInTheDocument();
  });

  it("renders exactly one banner when all three session queries fail, and Retry refetches every errored slice", async () => {
    const warnSpy = vi.spyOn(log, "warn");
    // The retry below fails again with FRESH Error identities (mockRejected
    // Value reuses one instance, which the error state holds across the
    // refetch, so the memo deps would never move): that is the identity
    // change the log's re-fire rides on.
    vi.mocked(listWorkingSet)
      .mockRejectedValueOnce(new Error("ws down"))
      .mockRejectedValueOnce(new Error("ws down again"));
    vi.mocked(activeDataset)
      .mockRejectedValueOnce(new Error("active down"))
      .mockRejectedValueOnce(new Error("active down again"));
    vi.mocked(conversation)
      .mockRejectedValueOnce(new Error("thread down"))
      .mockRejectedValueOnce(new Error("thread down again"));
    renderPane();

    await screen.findByRole("alert");
    expect(document.querySelectorAll("[data-slot=\"alert\"]")).toHaveLength(1);

    fireEvent.click(screen.getByRole("button", { name: RETRY_LABEL }));

    // Every errored branch refetches -- working set, active, AND thread: the
    // plural half of the retry contract, with no branch left unexecuted.
    await waitFor(() => expect(listWorkingSet).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(activeDataset).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(conversation).toHaveBeenCalledTimes(2));
    // The rejections land back in error state: the banner is not
    // optimistically cleared, and the log re-fires for the new error-set
    // identity.
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    await waitFor(() => expect(warnSpy).toHaveBeenCalledTimes(2));
  });

  it("keeps rendering thread-derived content alongside the banner (cached, non-blocking)", async () => {
    // The invalidate/refetch failure path can leave OTHER queries healthy:
    // a failed working-set read must not degrade the rail's thread view.
    vi.mocked(listWorkingSet).mockRejectedValue(new Error("ws down"));
    vi.mocked(conversation).mockResolvedValue([materialized("result_1")]);
    renderPane();

    await screen.findByText(BANNER_TITLE);
    const rail = document.querySelector<HTMLElement>(".session-rail")!;
    expect(
      await within(rail).findByRole("button", { name: "结果：result_1" }),
    ).toBeInTheDocument();
  });

  it("retry refetches the errored query only and clears the banner once healthy", async () => {
    vi.mocked(conversation)
      .mockRejectedValueOnce(new Error("ipc down"))
      .mockResolvedValueOnce([]);
    renderPane();

    fireEvent.click(await screen.findByRole("button", { name: RETRY_LABEL }));

    await waitFor(() => expect(conversation).toHaveBeenCalledTimes(2));
    await waitFor(() =>
      expect(screen.queryByRole("alert")).not.toBeInTheDocument(),
    );
    // Only the errored slice refetches: the healthy working-set + active
    // queries stay at their mount-time call counts.
    expect(listWorkingSet).toHaveBeenCalledTimes(1);
    expect(activeDataset).toHaveBeenCalledTimes(1);
  });

  it("logs a warning when a session query fails", async () => {
    const warnSpy = vi.spyOn(log, "warn");
    vi.mocked(conversation).mockRejectedValue(new Error("ipc down"));
    renderPane();

    // The visible banner carries the disclosure; log.warn carries the durable
    // trace (the skill-registry warn above is the log-only precedent). Each
    // Error arrives as its own extra -- the sink takes the stack branch only
    // for a bare Error, while an array extra stringifies to [{}].
    await waitFor(() =>
      expect(warnSpy).toHaveBeenCalledWith(
        "SessionPane",
        "session query failed",
        expect.any(Error),
      ),
    );
    // Once per error-set change, not per render: the pane re-renders several
    // times while settling, and the memo identity must absorb all of them.
    await waitFor(() => expect(warnSpy).toHaveBeenCalledTimes(1));
  });
});
