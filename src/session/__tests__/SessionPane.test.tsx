import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { IntlProvider } from "react-intl";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { SessionPane } from "../SessionPane";
import { artifactKeys, sessionKeys } from "../queryKeys";
import {
  artifactExists,
  askQuestion,
  activeDataset,
  conflictKeepMine,
  conflictSaveAsNew,
  conversation,
  getApprovalParamValues,
  ingestDirectory,
  ingestFile,
  listSkills,
  listWorkingSet,
  peekPendingConflict,
  readRows,
  replaceSource,
  resultLineage,
  takeSourceNotices,
} from "../../api";
import { TooltipProvider } from "../../components/ui/tooltip";
import { pickDataDirectory, pickDataFiles } from "../../components/dataset/pickDataFiles";
import { embedOk } from "../../components/common/__tests__/helpers";
import { open, save as saveDialog } from "@tauri-apps/plugin-dialog";
import embed from "vega-embed";
import { artifactTurn, failed, materialized, src, textual } from "./fixtures";
import { log } from "../../lib/log";
import type { ComposerSessionFields } from "../useComposerState";
import type { ApprovalEntry } from "../useApprovalEvents";
import type { ThreadEntry, TurnRecord } from "../../types/thread";
import type { DatasetDescriptor, LoadOutcome } from "../../types/dataset";
import type { PendingConflict } from "../../types/session";

// The pane-level approval wiring pins (issue #1009 review, PR #1010): both
// approval callbacks live ONLY on the pane -- the respond callback binds the
// pane's sessionId onto the approval channel's respond, and the loader
// closes it over getApprovalParamValues. Thread-level tests hand the props
// in directly, so nothing else observed this pass-through: a dropped prop
// or a mis-bound id would silently degrade the card (the no-loader branch
// renders exactly the #672 capped behavior with no error note).
//
// Issue #1422: the suite runs the REAL useSessionState (Thread-suite
// posture -- the api layer is mocked, the hook is not). The pending card
// therefore rides the live turn the real useTurnFlow builds while an ask is
// in flight: askQuestion is mocked to a never-settling promise, the ask is
// fired through the pane's own reported handleAsk (the ADR-0092 composer
// fields), and the pane's approvals prop carries the pending entry the hook
// merges into the live rows.

// Capture-free onTurnProgress stub: jsdom has no Tauri event bus, and the
// never-settling ask alone keeps the live turn in flight -- no test needs to
// emit phases (the useTurnFlow suite owns the event-stream pins).
vi.mock("../../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../api")>();
  return {
    ...actual,
    askQuestion: vi.fn(),
    replaceSource: vi.fn(),
    readRows: vi.fn(),
    // The runtime read defaults to the failed-read degrade (no marker
    // stamped) -- the same default the useTurnFlow suite pins against.
    getSessionRuntime: vi.fn(async () => undefined),
    cancelQuery: vi.fn(async () => {}),
    ingestFile: vi.fn(),
    ingestDirectory: vi.fn(),
    conversation: vi.fn(),
    listWorkingSet: vi.fn(),
    activeDataset: vi.fn(),
    takeSourceNotices: vi.fn(),
    takePersistError: vi.fn(async () => null),
    peekPendingConflict: vi.fn(async () => null),
    conflictKeepMine: vi.fn(),
    conflictSaveAsNew: vi.fn(),
    getApprovalParamValues: vi.fn(),
    listSkills: vi.fn(),
    artifactExists: vi.fn(),
    resultLineage: vi.fn(),
    onTurnProgress: vi.fn(async () => () => {}),
  };
});

// The OS file dialog never opens in jsdom: the picker is module-mocked so
// the working-set card's add path can arm a batch with chosen paths.
vi.mock("../../components/dataset/pickDataFiles", () => ({
  pickDataFiles: vi.fn(),
  pickDataDirectory: vi.fn(),
}));

// The row's replace path opens the plugin dialog directly (it never rides
// pickDataFiles), so the same stubbing applies to it (#1512).
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(), save: vi.fn() }));

// A fence chart may ride a turn prose body; jsdom cannot run vega-embed --
// stub it like the Thread suite so the fence's stage-link host stays
// mounted for the click (the chart draw itself is out of jsdom's reach).
vi.mock("vega-embed", () => ({ default: vi.fn() }));

// Hoisted so the ArtifactView mock factory below can read it at import time.
// The probe's recovered flag lets a test flip the crash off, so the
// post-retry remount renders the stub instead of re-throwing.
const { BAD_ARTIFACT_PATH, artifactProbe } = vi.hoisted(() => ({
  BAD_ARTIFACT_PATH: "C:/artifacts/out/bad.md",
  artifactProbe: { recovered: false },
}));

// The artifact stage is replaced with a crash probe (issue #1212): the real
// ArtifactView degrades every data-level failure internally (the render
// matrix's fallback face), so only a mocked render throw can exercise the
// pane's face boundary. The matching path throws until the probe recovers;
// every other file renders a stub the assertions can anchor on.
vi.mock("../../components/thread/ArtifactView", () => ({
  ArtifactView: function ArtifactView({
    artifact,
  }: {
    artifact: { path: string; file_name: string };
  }) {
    if (artifact.path === BAD_ARTIFACT_PATH && !artifactProbe.recovered) {
      throw new Error("artifact render crash");
    }
    return <div data-testid="artifact-stub">{artifact.file_name}</div>;
  },
}));

const SID = "sid-1";

// The pending approval entry riding the app-level approval channel (the map
// slice the pane hands the real hook as its approvals prop): req-1 suspended
// on the gate with one capped broadcast param value. useTurnFlow merges it
// into the live turn's trailing rows, so the card renders inside the rail.
function pendingApprovalEntry(): ApprovalEntry {
  return {
    requestId: "req-1",
    server: "CLI",
    tool: "code-runner",
    operationKind: "execute",
    summary: "run /tmp/x.py",
    paramValues: [{ param: "code", content: "print(1)" }],
    receivedAt: 0,
    status: { kind: "pending" },
  };
}

const noop = () => {};

// The default session-api posture every describe re-stamps: an empty session
// (no thread, no working set, no notices, every artifact present) with an
// ask that never settles. Re-stamping in each beforeEach also drops a prior
// test's conversation override.
function stubSessionApis() {
  vi.mocked(conversation).mockResolvedValue([]);
  vi.mocked(listWorkingSet).mockResolvedValue([]);
  vi.mocked(activeDataset).mockResolvedValue(null);
  vi.mocked(takeSourceNotices).mockResolvedValue([]);
  vi.mocked(peekPendingConflict).mockResolvedValue(null);
  vi.mocked(listSkills).mockResolvedValue({
    skills: [],
    ignored: [],
    root_error: null,
  });
  vi.mocked(artifactExists).mockResolvedValue(true);
  vi.mocked(getApprovalParamValues).mockResolvedValue([]);
  vi.mocked(askQuestion).mockImplementation(() => new Promise(() => {}));
  // The lineage read is mounted with every result face; default it to a
  // precise empty closure so no test reaches the Tauri bridge.
  vi.mocked(resultLineage).mockResolvedValue({ precision: "precise", upstream: [] });
}

// Empty-catalog English IntlProvider (the TraceView test convention):
// FormattedMessage falls back to defaultMessage, so assertions anchor on
// stable English strings.
function renderPane(opts?: {
  approvals?: ApprovalEntry[];
  thread?: ThreadEntry[];
  pendingIngestPaths?: string[];
  pendingDirectories?: string[];
  onSeedDraft?: (sid: string, question: string) => void;
  onSeedInvocations?: (sid: string, names: string[]) => void;
  onStageQuote?: (sid: string, text: string) => void;
  onTurnRunningChange?: (sid: string, running: boolean) => void;
  onReloadConflict?: (recipePath: string) => void;
  onRecipeRebound?: (newRecipePath: string) => void;
}) {
  if (opts?.thread) {
    vi.mocked(conversation).mockResolvedValue(opts.thread);
  }
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const respond = vi.fn();
  const approvalEvents = {
    approvalsBySession: new Map([[SID, opts?.approvals ?? []]]),
    pendingApprovalSids: new Set<string>(),
    respond,
    clearSession: vi.fn(),
    settleSession: vi.fn(),
  };
  // The ADR-0092 composer-fields report: capturing the reported handlers
  // lets a test fire the pane's OWN handleAsk (the bar's real fire path is
  // shell-level, out of this tree).
  let composerFields: ComposerSessionFields | null = null;
  // A factory, not an element: a rerender must hand React a FRESH element --
  // re-rendering the same element reference bails out at the root (identical
  // props), and the hook's state would never be re-consulted.
  const ui = () => (
    <QueryClientProvider client={queryClient}>
      {/* TooltipProvider mounts at the App level above the panes in the real
          tree (the rail card truncation sites use Radix Tooltip). */}
      <TooltipProvider>
        <IntlProvider locale="en" messages={{}} onError={() => {}}>
          <SessionPane
            sessionId={SID}
            isActive
            pendingIngestPaths={opts?.pendingIngestPaths ?? []}
            pendingDirectories={opts?.pendingDirectories ?? []}
            onIngestConsumed={noop}
            pendingQuestion={null}
            pendingSkillInvocations={[]}
            onQuestionConsumed={noop}
            onSeedDraft={opts?.onSeedDraft ?? noop}
            onSeedData={() => {}}
            onSeedInvocations={opts?.onSeedInvocations ?? noop}
            onStageQuote={opts?.onStageQuote ?? noop}
            onComposerFields={(_sid, fields) => {
              composerFields = fields;
            }}
            onComposerFieldsUnmount={noop}
            sessionName=""
            onFirstTurnSettled={noop}
            approvalEvents={approvalEvents}
            recipePath="C:/sessions/sid-1.json"
            onRename={noop}
            onClose={noop}
            onDelete={noop}
            onTurnRunningChange={opts?.onTurnRunningChange ?? noop}
            onReloadConflict={opts?.onReloadConflict ?? noop}
            onRecipeRebound={opts?.onRecipeRebound ?? noop}
          />
        </IntlProvider>
      </TooltipProvider>
    </QueryClientProvider>
  );
  // The ask fires the pane's reported handleAsk while askQuestion hangs, so
  // the live turn mounts and stays in flight (void: the promise never
  // settles; act flushes the synchronous commitLive render).
  const ask = () => {
    void composerFields!.handleAsk("q");
  };
  return { ...render(ui()), ui, queryClient, respond, ask, getComposerFields: () => composerFields };
}

// Open a delivered file through its rail artifact card (the real selection
// path: the click moves viewedResult + expands the right sidebar).
async function openArtifact(fileName: string) {
  const name = `Open ${fileName} in the right sidebar`;
  fireEvent.click(await screen.findByRole("button", { name }));
}

// The shell-facing running report (issue #1629): the ask flips the flag (the
// hanging askQuestion keeps the turn in flight), the settle flips it back
// while the pane stays mounted, and the unmount cleanup reports false -- a
// close mid-turn cannot strand the sidebar row lit. All three faces ride the
// same effect-deps flip, and each has its own pin.
describe("SessionPane turn-running report (issue #1629)", () => {
  beforeEach(stubSessionApis);

  it("reports (sid, true) when a turn goes in flight and (sid, false) on unmount", async () => {
    const onTurnRunningChange = vi.fn();
    const view = renderPane({ onTurnRunningChange });
    await waitFor(() => expect(view.getComposerFields()).not.toBeNull());
    view.ask();
    await waitFor(() =>
      expect(onTurnRunningChange).toHaveBeenCalledWith(SID, true),
    );
    view.unmount();
    expect(onTurnRunningChange).toHaveBeenLastCalledWith(SID, false);
  });

  it("reports (sid, false) when the turn settles while the pane stays mounted", async () => {
    // Resolve on a macrotask: an already-resolved promise settles inside the
    // act batch and React merges the true edge away (a real IPC turn always
    // crosses an async boundary, so the true report lands).
    vi.mocked(askQuestion).mockImplementation(
      () =>
        new Promise((resolve) =>
          setTimeout(() => resolve((textual("done").data as TurnRecord).outcome), 0),
        ),
    );
    const onTurnRunningChange = vi.fn();
    const view = renderPane({ onTurnRunningChange });
    await waitFor(() => expect(view.getComposerFields()).not.toBeNull());
    view.ask();
    await waitFor(() =>
      expect(onTurnRunningChange).toHaveBeenCalledWith(SID, true),
    );
    await waitFor(() =>
      expect(onTurnRunningChange).toHaveBeenLastCalledWith(SID, false),
    );
  });
});

describe("SessionPane pending-conflict decision face (issue #1715)", () => {
  const CONFLICT: PendingConflict = {
    path: "C:/sessions/sid-1.json",
    expected_hash: "hash-expected",
    found_hash: "hash-found",
  };

  beforeEach(() => {
    stubSessionApis();
    // The decision mocks are not in stubSessionApis' reset set -- reset
    // them here so a prior test's resolution outcome cannot leak in.
    vi.mocked(conflictKeepMine).mockReset();
    vi.mocked(conflictSaveAsNew).mockReset();
    vi.mocked(saveDialog).mockReset();
  });

  it("renders the decision face with all three actions when a conflict is pending", async () => {
    vi.mocked(peekPendingConflict).mockResolvedValue(CONFLICT);
    renderPane({});
    await waitFor(() =>
      expect(screen.getByText(/changed outside the app/i)).toBeInTheDocument(),
    );
    expect(
      screen.getByRole("button", { name: "Reload from file" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Keep my changes" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Save as new file" }),
    ).toBeInTheDocument();
  });

  it("renders no decision face on the clean path", async () => {
    const view = renderPane({});
    await waitFor(() => expect(view.getComposerFields()).not.toBeNull());
    expect(
      screen.queryByRole("button", { name: "Keep my changes" }),
    ).toBeNull();
  });

  it("fires onReloadConflict with the conflict path on Reload", async () => {
    vi.mocked(peekPendingConflict).mockResolvedValue(CONFLICT);
    const onReloadConflict = vi.fn();
    renderPane({ onReloadConflict });
    fireEvent.click(
      await screen.findByRole("button", { name: "Reload from file" }),
    );
    expect(onReloadConflict).toHaveBeenCalledWith(CONFLICT.path);
  });

  it("clears the face when Keep Mine resolves", async () => {
    vi.mocked(peekPendingConflict).mockResolvedValue(CONFLICT);
    vi.mocked(conflictKeepMine).mockResolvedValue(null);
    renderPane({});
    fireEvent.click(
      await screen.findByRole("button", { name: "Keep my changes" }),
    );
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Keep my changes" }),
      ).toBeNull(),
    );
  });

  it("keeps the face up and lands a failed resolution on the persist-error banner", async () => {
    vi.mocked(peekPendingConflict).mockResolvedValue(CONFLICT);
    vi.mocked(conflictKeepMine).mockResolvedValue({
      kind: "Io",
      data: "disk full",
    });
    renderPane({});
    fireEvent.click(
      await screen.findByRole("button", { name: "Keep my changes" }),
    );
    await waitFor(() =>
      expect(screen.getByText(/Auto-save failed/i)).toBeInTheDocument(),
    );
    expect(
      screen.getByRole("button", { name: "Keep my changes" }),
    ).toBeInTheDocument();
  });

  it("runs the native save dialog for Save As New and rebinds on landing", async () => {
    vi.mocked(peekPendingConflict).mockResolvedValue(CONFLICT);
    vi.mocked(saveDialog).mockResolvedValue("C:/sessions/new.json");
    vi.mocked(conflictSaveAsNew).mockResolvedValue(null);
    const onRecipeRebound = vi.fn();
    renderPane({ onRecipeRebound });
    fireEvent.click(
      await screen.findByRole("button", { name: "Save as new file" }),
    );
    await waitFor(() =>
      expect(vi.mocked(conflictSaveAsNew)).toHaveBeenCalledWith(
        SID,
        "C:/sessions/new.json",
      ),
    );
    expect(onRecipeRebound).toHaveBeenCalledWith("C:/sessions/new.json");
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Save as new file" }),
      ).toBeNull(),
    );
  });

  it("keeps the conflict pending when the save dialog is cancelled", async () => {
    vi.mocked(peekPendingConflict).mockResolvedValue(CONFLICT);
    vi.mocked(saveDialog).mockResolvedValue(null);
    renderPane({});
    fireEvent.click(
      await screen.findByRole("button", { name: "Save as new file" }),
    );
    expect(vi.mocked(conflictSaveAsNew)).not.toHaveBeenCalled();
    expect(
      screen.getByRole("button", { name: "Save as new file" }),
    ).toBeInTheDocument();
  });

  it("keeps the face up and skips the rebind when save-as-new fails", async () => {
    vi.mocked(peekPendingConflict).mockResolvedValue(CONFLICT);
    vi.mocked(saveDialog).mockResolvedValue("C:/sessions/new.json");
    vi.mocked(conflictSaveAsNew).mockResolvedValue({
      kind: "Io",
      data: "disk full",
    });
    const onRecipeRebound = vi.fn();
    renderPane({ onRecipeRebound });
    fireEvent.click(
      await screen.findByRole("button", { name: "Save as new file" }),
    );
    await waitFor(() =>
      expect(screen.getByText(/Auto-save failed/i)).toBeInTheDocument(),
    );
    expect(
      screen.getByRole("button", { name: "Save as new file" }),
    ).toBeInTheDocument();
    expect(onRecipeRebound).not.toHaveBeenCalled();
  });

  it("surfaces a mid-session conflict through the settle-point poll, not just the mount poll", async () => {
    // The mount poll reads null; the face must arrive through the poll that
    // rides the persist-error channel at the turn's settle. Deleting the
    // ride-along leg in useSessionState leaves this test red.
    let armed = false;
    vi.mocked(peekPendingConflict).mockImplementation(async () =>
      armed ? CONFLICT : null,
    );
    vi.mocked(askQuestion).mockImplementation(
      () =>
        new Promise((resolve) =>
          setTimeout(
            () => resolve((textual("done").data as TurnRecord).outcome),
            0,
          ),
        ),
    );
    const view = renderPane({});
    await waitFor(() => expect(view.getComposerFields()).not.toBeNull());
    // The mount poll has landed (null) -- the pane reads clean.
    expect(
      screen.queryByRole("button", { name: "Keep my changes" }),
    ).toBeNull();
    // Arm the backend conflict, then settle one turn: only the
    // settle-point peek can surface it now.
    armed = true;
    view.ask();
    expect(
      await screen.findByText(/changed outside the app/i),
    ).toBeInTheDocument();
  });

  it("drops a stale in-flight peek that resolves after a decision cleared the face", async () => {
    // The epoch guard pin: a peek dispatched BEFORE the keep-mine click
    // captures the pre-decision epoch; resolving it after the decision must
    // not resurrect the cleared face. Removing the epoch equality check in
    // useSessionState leaves this test red.
    let releaseStalePeek: (value: PendingConflict | null) => void = () => {};
    const stalePeek = new Promise<PendingConflict | null>((resolve) => {
      releaseStalePeek = resolve;
    });
    let call = 0;
    vi.mocked(peekPendingConflict).mockImplementation(() => {
      call += 1;
      // Call 1: the mount poll arms the face. Call 2: the settle-point poll
      // hangs on the gate -- the in-flight peek the decision must outrun.
      return call === 1 ? Promise.resolve(CONFLICT) : stalePeek;
    });
    vi.mocked(askQuestion).mockImplementation(
      () =>
        new Promise((resolve) =>
          setTimeout(
            () => resolve((textual("done").data as TurnRecord).outcome),
            0,
          ),
        ),
    );
    vi.mocked(conflictKeepMine).mockResolvedValue(null);
    const view = renderPane({});
    const keepMine = await screen.findByRole("button", {
      name: "Keep my changes",
    });
    // Dispatch the settle-point peek and wait until it is in flight.
    view.ask();
    await waitFor(() =>
      expect(vi.mocked(peekPendingConflict).mock.calls.length).toBeGreaterThanOrEqual(2),
    );
    // The decision resolves first (the face clears); the stale peek then
    // resolves after it, carrying the pre-decision snapshot.
    fireEvent.click(keepMine);
    await waitFor(() =>
      expect(
        screen.queryByRole("button", { name: "Keep my changes" }),
      ).toBeNull(),
    );
    await act(async () => {
      releaseStalePeek(CONFLICT);
    });
    expect(
      screen.queryByRole("button", { name: "Keep my changes" }),
    ).toBeNull();
  });
});

describe("SessionPane approval wiring", () => {
  beforeEach(stubSessionApis);
  it("threads the full-view loader to the pending card with the pane's session id", async () => {
    vi.mocked(getApprovalParamValues).mockResolvedValue([
      { param: "code", content: "print(1); print(2)" },
    ]);
    const view = renderPane({ approvals: [pendingApprovalEntry()] });
    await act(async () => {
      view.ask();
    });
    // The delivery rides the summary expand: the fold toggle is the
    // disclosure now.
    fireEvent.click(document.querySelector(".summary-fold-toggle")!);
    expect(getApprovalParamValues).toHaveBeenCalledWith(SID, "req-1");
    expect(await screen.findByText("print(1); print(2)")).toBeInTheDocument();
  });

  it("binds the respond callback to the pane's session id", async () => {
    const view = renderPane({ approvals: [pendingApprovalEntry()] });
    await act(async () => {
      view.ask();
    });
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }));
    expect(view.respond).toHaveBeenCalledWith(SID, "req-1", "allow_once");
  });
});

// The artifact stage's render-crash partition (issue #1212): the file face
// carries its own ErrorBoundary so a crash inside the stage degrades ONLY
// that face, and the boundary rides the path key so switching files resets a
// crash degrade instead of pinning the next file to the previous one's card.
describe("SessionPane artifact stage boundary", () => {
  beforeEach(() => {
    stubSessionApis();
    artifactProbe.recovered = false;
  });

  it("degrades only the artifact face when its render crashes -- the thread rail keeps rendering", async () => {
    renderPane({
      thread: [artifactTurn([BAD_ARTIFACT_PATH])],
    });
    await openArtifact("bad.md");

    const card = screen.getByRole("alert");
    expect(card).toHaveAttribute("data-region", "artifact");
    // The artifact card rides the same rail: the crash did not reach it.
    expect(
      screen.getByRole("button", { name: "Open bad.md in the right sidebar" }),
    ).toBeInTheDocument();
  });

  it("renders another artifact normally after a crash -- the path key resets the boundary", async () => {
    renderPane({
      thread: [artifactTurn([BAD_ARTIFACT_PATH, "C:/artifacts/out/good.md"])],
    });
    await openArtifact("bad.md");
    expect(screen.getByRole("alert")).toHaveAttribute("data-region", "artifact");

    // Selecting the other delivered file remounts the keyed boundary: file
    // B renders and file A's degrade card is gone (with the key left on the
    // child, the boundary's error state would survive the switch and pin B
    // to A's card).
    await openArtifact("good.md");

    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByTestId("artifact-stub")).toHaveTextContent("good.md");
  });

  it("drops the file's exists/text cache entries on retry and remounts clean", async () => {
    const { queryClient } = renderPane({
      thread: [artifactTurn([BAD_ARTIFACT_PATH])],
    });
    await openArtifact("bad.md");
    // Seed both per-path entries so the drop assertion discriminates: an
    // unseeded cache is already empty and the removal would pass vacuously.
    queryClient.setQueryData(artifactKeys.exists(BAD_ARTIFACT_PATH), true);
    queryClient.setQueryData(artifactKeys.text(BAD_ARTIFACT_PATH, 0), "# poisoned");
    // A retired delivery's entry rides the same drop: seeding a second
    // delivery discriminates the family sweep from a single-delivery key.
    queryClient.setQueryData(artifactKeys.text(BAD_ARTIFACT_PATH, 1), "# poisoned too");

    // Flip the probe BEFORE the click: the boundary's retry runs onReset
    // (the synchronous cache drop) before clearing the error, so the
    // remounted view must find the entries already gone and render.
    artifactProbe.recovered = true;
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));

    expect(
      queryClient.getQueryState(artifactKeys.exists(BAD_ARTIFACT_PATH)),
    ).toBeUndefined();
    expect(
      queryClient.getQueryState(artifactKeys.text(BAD_ARTIFACT_PATH, 0)),
    ).toBeUndefined();
    expect(
      queryClient.getQueryState(artifactKeys.text(BAD_ARTIFACT_PATH, 1)),
    ).toBeUndefined();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByTestId("artifact-stub")).toHaveTextContent("bad.md");
  });

  it("renders after a same-path re-delivery -- the delivery key resets the boundary", async () => {
    // A regenerated file arrives as a fresh turn re-presenting the SAME
    // path. The boundary key carries the delivering turn's position, so the
    // re-delivery remounts -- a crash degrade never pins the new delivery
    // (the #1199 file-to-file reset, extended to the delivery axis).
    const { queryClient } = renderPane({ thread: [artifactTurn([BAD_ARTIFACT_PATH])] });
    await openArtifact("bad.md");
    expect(screen.getByRole("alert")).toHaveAttribute("data-region", "artifact");

    // The turn-end refetch lands the second round's manifest (same path,
    // new turn) and the regenerated file renders clean.
    artifactProbe.recovered = true;
    await act(async () => {
      queryClient.setQueryData(sessionKeys.thread(SID), [
        artifactTurn([BAD_ARTIFACT_PATH]),
        artifactTurn([BAD_ARTIFACT_PATH]),
      ]);
    });

    // The cache write lands through the notify manager's scheduled batch, so
    // the remount arrives on a later tick -- findBy waits it out (an inline
    // not.toBeInTheDocument would race the notification).
    expect(await screen.findByTestId("artifact-stub")).toHaveTextContent("bad.md");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });
});

// The follow pill's pane face (#1307): the paused posture's visible exit.
// The hook-level pins (useRailFollow suite) cover the machine's re-arm; here
// the pill's render gate rides the real rail element -- jsdom has no layout,
// so the pause is staged by stubbing the rail's geometry and dispatching the
// scroll event by hand (the same rig the hook suite uses).
describe("SessionPane right-sidebar panel postures", () => {
  beforeEach(stubSessionApis);

  // #1323: the file-kind panel retires as a scroll container (the stage
  // scrolls internally); every other kind keeps the edge-docked scrolling
  // posture. jsdom does no layout, so the pin is the class itself -- the
  // rendered-DOM utility convention, not the rejected CSS-rule seam.
  it("gives the file stage the overflow-hidden breakout posture", async () => {
    renderPane({
      thread: [artifactTurn(["C:/artifacts/out/report.md"])],
    });
    await openArtifact("report.md");

    expect(screen.getByRole("tabpanel").className).toContain("overflow-hidden");
  });

  it("keeps non-file content on the scrolling breakout posture", () => {
    renderPane();

    expect(screen.getByRole("tabpanel").className).toContain("overflow-y-auto");
  });
});

describe("SessionPane follow pill", () => {
  beforeEach(stubSessionApis);

  // The hook's align write lands inside a rAF callback; awaiting one frame
  // flushes every queued align deterministically (the hook suite stubs the
  // scheduler outright -- here the real jsdom timer is close enough, since
  // only ordering matters).
  async function flushAlign() {
    await act(async () => {
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
  }

  function stageRailGeometry(rail: HTMLElement) {
    // scrollHeight=1000, clientHeight=300 -> maxScroll=700 (bottom).
    const geo = { scrollHeight: 1000, clientHeight: 300 };
    Object.defineProperty(rail, "scrollHeight", {
      configurable: true,
      get: () => geo.scrollHeight,
    });
    Object.defineProperty(rail, "clientHeight", {
      configurable: true,
      get: () => geo.clientHeight,
    });
    let top = 0;
    Object.defineProperty(rail, "scrollTop", {
      configurable: true,
      get: () => top,
      set: (v: number) => {
        top = v;
      },
    });
    return {
      userScrollTo: (v: number) => {
        top = v;
      },
      scrollTop: (): number => top,
    };
  }

  it("is absent while following and appears when the rail pauses", async () => {
    renderPane();
    const rail = document.querySelector(".session-rail") as HTMLElement;
    const rig = stageRailGeometry(rail);
    await flushAlign();

    const pill = screen.queryByRole("button", { name: "Jump to latest" });
    expect(pill).not.toBeInTheDocument();

    // Wheel up past the band: the machine pauses, the pill is the exit.
    rig.userScrollTo(100);
    act(() => {
      rail.dispatchEvent(new Event("scroll"));
    });
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeInTheDocument();
  });

  it("lands the bottom on click and the machine resumes (the pill leaves)", async () => {
    renderPane();
    const rail = document.querySelector(".session-rail") as HTMLElement;
    const rig = stageRailGeometry(rail);
    await flushAlign();

    rig.userScrollTo(100);
    act(() => {
      rail.dispatchEvent(new Event("scroll"));
    });
    expect(screen.getByRole("button", { name: "Jump to latest" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Jump to latest" }));
    await flushAlign();
    expect(rig.scrollTop()).toBe(700);
    expect(screen.queryByRole("button", { name: "Jump to latest" })).not.toBeInTheDocument();
  });
});

// The #1485 pane-level regression: the rail's fresh-session hint gated only on
// thread/liveTurn, so a large file mid-import kept the hint under the
// executing import's progress card -- "load data to begin" while a load IS
// running. The same contradiction #297 fixed for the live turn; the hint now
// gates on the ingest block too.
describe("SessionPane rail hint vs an in-flight ingest", () => {
  const RAIL_EMPTY =
    "No conversations yet. Ask a question below or load data to begin.";
  const loadedDataset: DatasetDescriptor = {
    reference_name: "people",
    display_name: "people",
    source_path: "/x/big.csv",
    row_count: 1,
    fingerprint: "ff".repeat(32),
    size_bytes: 0,
    source_kind: "file",
    columns: [{ name: "id", canonical_type: "BIGINT" }],
    sample: [["1"]],
    rectify: { kind: "NotApplicable" },
    privacy: { send_samples: true, type_only_columns: [] },
  };

  beforeEach(() => {
    stubSessionApis();
    vi.mocked(ingestFile).mockResolvedValue({ kind: "Loaded", data: loadedDataset });
  });

  it("hides the hint while the import executes and restores it once the batch settles", async () => {
    // The executing window: a deferred ingestFile holds the batch in flight,
    // so the progress block is mounted with a still-empty thread.
    let resolveIngest!: (outcome: { kind: "Loaded"; data: DatasetDescriptor }) => void;
    vi.mocked(ingestFile).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveIngest = resolve;
        }),
    );
    renderPane({ pendingIngestPaths: ["/x/big.csv"] });

    const block = await screen.findByRole("status");
    expect(block).toHaveTextContent("big.csv");
    expect(screen.queryByText(RAIL_EMPTY)).not.toBeInTheDocument();

    // Settle the file: the block clears in the segment's exit path and the
    // hint legitimately returns -- the load finished, the thread is still
    // empty (the ingest never appends to it).
    await act(async () => {
      resolveIngest({ kind: "Loaded", data: loadedDataset });
    });
    expect(await screen.findByText(RAIL_EMPTY)).toBeInTheDocument();
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });
});

// Issue #1500: the composer question's queue behind an in-flight ingest
// batch, exercised through the real wiring -- the shell-reported fields
// (handleIngestFiles = the tracked ingestMany, handleAsk = the queue-aware
// fire) and the pane's own seed-back props.
describe("SessionPane composer queue behind an in-flight ingest (#1500)", () => {
  const heldQuestion = "queued while loading";
  const loadedDataset: DatasetDescriptor = {
    reference_name: "people",
    display_name: "people",
    source_path: "/x/big.csv",
    row_count: 1,
    fingerprint: "ff".repeat(32),
    size_bytes: 0,
    source_kind: "file",
    columns: [{ name: "id", canonical_type: "BIGINT" }],
    sample: [["1"]],
    rectify: { kind: "NotApplicable" },
    privacy: { send_samples: true, type_only_columns: [] },
  };

  beforeEach(() => {
    stubSessionApis();
    // The shared api mocks keep call history across this file's describes
    // (stubSessionApis re-stamps implementations, not the call log) -- drop
    // the earlier describes' askQuestion calls before the not-called asserts.
    vi.mocked(askQuestion).mockClear();
    vi.mocked(ingestFile).mockResolvedValue({ kind: "Loaded", data: loadedDataset });
  });

  it("queues the submit while the batch runs and auto-sends the held question on full load", async () => {
    // The executing window: a deferred ingestFile holds the batch in flight.
    let resolveIngest!: (outcome: { kind: "Loaded"; data: DatasetDescriptor }) => void;
    vi.mocked(ingestFile).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveIngest = resolve;
        }),
    );
    const view = renderPane();

    // Arm the batch through the shell-reported manual path, then submit
    // through the bar's fire.
    act(() => {
      void view.getComposerFields()!.handleIngestFiles(["/x/big.csv"]);
    });
    await act(async () => {
      void view.getComposerFields()!.handleAsk(heldQuestion);
    });

    // The queued posture rides the report; the ask has not fired.
    expect(view.getComposerFields()!.queued).toBe(true);
    expect(askQuestion).not.toHaveBeenCalled();

    // The batch fully loads -> the held question auto-sends as a turn.
    await act(async () => {
      resolveIngest({ kind: "Loaded", data: loadedDataset });
    });
    await waitFor(() => expect(askQuestion).toHaveBeenCalledWith(SID, heldQuestion, []));
    expect(view.getComposerFields()!.queued).toBe(false);
  });

  it("seeds the held question and invocations back when the batch halts", async () => {
    const onSeedDraft = vi.fn();
    const onSeedInvocations = vi.fn();
    // A deferred ingestFile holds the batch in flight across the submit --
    // an immediately-resolving mock would settle the batch inside the arming
    // act, before the submit could land in the slot.
    let rejectIngest!: (outcome: LoadOutcome) => void;
    vi.mocked(ingestFile).mockImplementation(
      () =>
        new Promise((resolve) => {
          rejectIngest = resolve;
        }),
    );
    const view = renderPane({ onSeedDraft, onSeedInvocations });

    act(() => {
      void view.getComposerFields()!.handleIngestFiles(["/x/bad.csv"]);
    });
    await act(async () => {
      void view.getComposerFields()!.handleAsk(heldQuestion, ["skill-a"]);
    });
    expect(view.getComposerFields()!.queued).toBe(true);

    // The file errors -> terminal halt -> the #991 atomic rollback channels:
    // the question AND the staged names return; nothing auto-sends.
    await act(async () => {
      rejectIngest({ kind: "Error", data: { kind: "Parse", data: { detail: "bad csv" } } });
    });
    await waitFor(() => expect(onSeedDraft).toHaveBeenCalledWith(SID, heldQuestion));
    expect(onSeedInvocations).toHaveBeenCalledWith(SID, ["skill-a"]);
    expect(askQuestion).not.toHaveBeenCalled();
    expect(view.getComposerFields()!.queued).toBe(false);
  });

  it("queues a submit behind a batch armed from the working-set tab's add entry", async () => {
    // Review Important 1 (#1500): the empty working-set card's add entry
    // must arm the TRACKED batch -- a submit during that window queues
    // visibly, never the pre-fix silent backend-lock queue.
    let resolveIngest!: (outcome: { kind: "Loaded"; data: DatasetDescriptor }) => void;
    vi.mocked(ingestFile).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveIngest = resolve;
        }),
    );
    vi.mocked(pickDataFiles).mockResolvedValue(["/x/big.csv"]);
    const view = renderPane();

    // Arm through the real card path: the all-empty face lives on the
    // start face, and a fresh mount IS the empty strip (the "+" pin is its
    // entry); pick through the card's menu there -- scoped to the sidebar
    // body, since the composer's + trigger carries the same accessible
    // name (#1708), opened with the #1595 pointerdown gesture.
    const sidebar = document.querySelector<HTMLElement>(".right-sidebar-body")!;
    await act(async () => {
      const trigger = within(sidebar).getByRole("button", { name: "Add data" });
      fireEvent.pointerDown(trigger);
      fireEvent.click(trigger);
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: "Add data file" }));
    });

    // The submit lands in the slot; the ask has not fired.
    await act(async () => {
      void view.getComposerFields()!.handleAsk(heldQuestion);
    });
    expect(view.getComposerFields()!.queued).toBe(true);
    expect(askQuestion).not.toHaveBeenCalled();

    // The batch fully loads -> the held question auto-sends as a turn.
    await act(async () => {
      resolveIngest({ kind: "Loaded", data: loadedDataset });
    });
    await waitFor(() => expect(askQuestion).toHaveBeenCalledWith(SID, heldQuestion, []));
    expect(view.getComposerFields()!.queued).toBe(false);
  });

  it("queues a submit behind a directory ingest armed from the working-set add entry (#1708)", async () => {
    // The directory leg's twin of the file-leg pin above: both legs must arm
    // the SAME queue window, or a submit during the (longer) directory IPC
    // races the backend session lock.
    let resolveDirectory!: (outcome: LoadOutcome) => void;
    vi.mocked(ingestDirectory).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveDirectory = resolve;
        }),
    );
    vi.mocked(pickDataDirectory).mockResolvedValue("/x/sets");
    const view = renderPane();

    const sidebar = document.querySelector<HTMLElement>(".right-sidebar-body")!;
    await act(async () => {
      const trigger = within(sidebar).getByRole("button", { name: "Add data" });
      fireEvent.pointerDown(trigger);
      fireEvent.click(trigger);
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitem", { name: "Add data directory" }));
    });

    // The submit lands in the slot; the ask has not fired.
    await act(async () => {
      void view.getComposerFields()!.handleAsk(heldQuestion);
    });
    expect(view.getComposerFields()!.queued).toBe(true);
    expect(askQuestion).not.toHaveBeenCalled();

    // The directory fully loads -> the held question auto-sends as a turn.
    await act(async () => {
      resolveDirectory({ kind: "Loaded", data: loadedDataset });
    });
    await waitFor(() => expect(askQuestion).toHaveBeenCalledWith(SID, heldQuestion, []));
    expect(view.getComposerFields()!.queued).toBe(false);
  });
});

// ADR-0157's in-session commit entry (#1707): the shell's submit hands a
// non-empty data staging to the pane's reported handleDataCommit, which
// assembles the commit chain. The wiring is asserted here -- severing it
// (falling back to a bare ask) leaves the directories and files un-ingested
// and turns this red.
describe("SessionPane data commit chain (ADR-0157, #1707)", () => {
  const loadedDataset = src("big");

  beforeEach(() => {
    stubSessionApis();
    // The shared mocks keep call history and implementations across this
    // file's describes; reset before the ordering and not-called assertions.
    vi.mocked(askQuestion).mockClear();
    vi.mocked(ingestDirectory).mockReset();
    vi.mocked(ingestFile).mockReset();
  });

  it("runs the directory leg before the file batch, then asks the held question", async () => {
    let resolveDirectory!: (outcome: LoadOutcome) => void;
    vi.mocked(ingestDirectory).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveDirectory = resolve;
        }),
    );
    vi.mocked(ingestFile).mockResolvedValue({ kind: "Loaded", data: loadedDataset });
    const view = renderPane();
    await waitFor(() => expect(view.getComposerFields()).not.toBeNull());

    act(() => {
      view.getComposerFields()!.handleDataCommit(
        ["/x/ds"],
        ["/x/a.csv"],
        "commit q",
        [],
      );
    });

    await waitFor(() => expect(ingestDirectory).toHaveBeenCalledWith(SID, "/x/ds"));
    // Directories ingest FIRST (ADR-0157): the file batch waits on the
    // directory verdict, and the question stays in the queue slot until the
    // whole chain settles.
    expect(ingestFile).not.toHaveBeenCalled();
    expect(askQuestion).not.toHaveBeenCalled();

    await act(async () => {
      resolveDirectory({ kind: "Loaded", data: loadedDataset });
    });
    await waitFor(() => expect(ingestFile).toHaveBeenCalledWith(SID, "/x/a.csv"));
    expect(vi.mocked(ingestDirectory).mock.invocationCallOrder[0]).toBeLessThan(
      vi.mocked(ingestFile).mock.invocationCallOrder[0],
    );
    await waitFor(() =>
      expect(askQuestion).toHaveBeenCalledWith(SID, "commit q", []),
    );
  });
});

// Issue #1512: a source replace is the other long IPC that holds the backend
// session lock, so its verdict flight arms the SAME queue window -- armed
// through the pane's armReplace composition when the working-set seam
// fires. The rail's replace progress line rides the same flight.
describe("SessionPane composer queue behind an in-flight replace (#1512)", () => {
  const heldQuestion = "queued while replacing";
  const replaceDataset: DatasetDescriptor = {
    reference_name: "people",
    display_name: "people",
    source_path: "/x/big.csv",
    row_count: 1,
    fingerprint: "ff".repeat(32),
    size_bytes: 0,
    source_kind: "file",
    columns: [{ name: "id", canonical_type: "BIGINT" }],
    sample: [["1"]],
    rectify: { kind: "NotApplicable" },
    privacy: { send_samples: true, type_only_columns: [] },
  };
  const EMPTY_PAGE = {
    columns: [{ name: "id", canonical_type: "BIGINT" }],
    rows: [],
    total: 0,
    offset: 0,
    limit: 20,
  };
  // The rail's empty-thread hint text: the tests below pin that the replace
  // line's conjunct hides it (the #297 contradiction, replace half of the
  // ingest twin's pin above). Same string as the ingest describe.
  const RAIL_EMPTY =
    "No conversations yet. Ask a question below or load data to begin.";

  beforeEach(() => {
    stubSessionApis();
    vi.mocked(askQuestion).mockClear();
    // The replace targets an EXISTING row, so the panel renders the working
    // set with it (and its preview query must answer instead of crashing on
    // the un-stubbed read).
    vi.mocked(listWorkingSet).mockResolvedValue([replaceDataset]);
    vi.mocked(activeDataset).mockResolvedValue(replaceDataset);
    vi.mocked(readRows).mockResolvedValue(EMPTY_PAGE);
  });

  it("queues the submit behind the replace flight, shows the rail line, and auto-sends on Loaded", async () => {
    let resolveReplace!: (outcome: LoadOutcome) => void;
    vi.mocked(replaceSource).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveReplace = resolve;
        }),
    );
    vi.mocked(open).mockResolvedValue("/x/new.csv");
    const view = renderPane();

    // Positive control for the empty-rail assert below: the thread starts
    // empty, so the hint IS rendering before the replace arms.
    expect(await screen.findByText(RAIL_EMPTY)).toBeInTheDocument();

    // Arm through the real row path: the dataset rows live on the start
    // index now (#1689), so fire the row's replace action in place.
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Replace source people" })),
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Replace source people" }));
    });

    // The rail names the swap and the clock while the flight holds.
    expect(screen.getByRole("status")).toHaveTextContent(
      "Replacing people with new.csv…",
    );
    // The replace line's conjunct keeps the empty-thread hint hidden for its
    // whole flight (the #297 contradiction, pinned for the other long IPC at
    // the ingest describe above).
    expect(screen.queryByText(RAIL_EMPTY)).not.toBeInTheDocument();

    await act(async () => {
      void view.getComposerFields()!.handleAsk(heldQuestion);
    });
    expect(view.getComposerFields()!.queued).toBe(true);
    expect(askQuestion).not.toHaveBeenCalled();

    // The swap lands -> the flight verdict true -> auto-send, and the rail
    // line clears with the settle (asserted by text).
    await act(async () => {
      resolveReplace({ kind: "Loaded", data: replaceDataset });
    });
    await waitFor(() => expect(askQuestion).toHaveBeenCalledWith(SID, heldQuestion, []));
    expect(view.getComposerFields()!.queued).toBe(false);
    await waitFor(() =>
      expect(screen.queryByText("Replacing people with new.csv…")).toBeNull(),
    );
  });

  it("seeds the held question back when the replace errors", async () => {
    let resolveReplace!: (outcome: LoadOutcome) => void;
    const onSeedDraft = vi.fn();
    const onSeedInvocations = vi.fn();
    vi.mocked(replaceSource).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveReplace = resolve;
        }),
    );
    vi.mocked(open).mockResolvedValue("/x/new.csv");
    const view = renderPane({ onSeedDraft, onSeedInvocations });

    // The start index's working-set section renders once the descriptor
    // query lands (#1689: the rows left the retired working-set tab).
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Replace source people" })),
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Replace source people" }));
    });
    await act(async () => {
      void view.getComposerFields()!.handleAsk(heldQuestion, ["skill-a"]);
    });
    expect(view.getComposerFields()!.queued).toBe(true);

    // The swap errors -> the verdict false -> the halt exit returns the
    // question AND the staged invocations; nothing auto-sends.
    await act(async () => {
      resolveReplace({ kind: "Error", data: { kind: "Parse", data: { detail: "bad csv" } } });
    });
    await waitFor(() => expect(onSeedDraft).toHaveBeenCalledWith(SID, heldQuestion));
    expect(onSeedInvocations).toHaveBeenCalledWith(SID, ["skill-a"]);
    expect(askQuestion).not.toHaveBeenCalled();
    expect(view.getComposerFields()!.queued).toBe(false);
    // The failure settle clears the rail line too (the failure-clear half of
    // the brief's settle-clear acceptance).
    await waitFor(() =>
      expect(screen.queryByText("Replacing people with new.csv…")).toBeNull(),
    );
    // And with the line cleared and the thread still empty, the hint
    // legitimately returns (the settle half of the empty-rail gate).
    expect(await screen.findByText(RAIL_EMPTY)).toBeInTheDocument();
  });
});

// Issue #1503: the ask-again sink (the rail's Failed/Cancelled retry, the
// stale banner's rerun) routes through the queue-aware fire. Outside a batch
// that IS the direct fire -- bit-identical to the pre-#1503 behavior
// (handleAsk normalizes the invocations to [] on both paths, so the
// askQuestion layer cannot tell them apart). Mid-batch the UI's busy gate
// holds the buttons, so the in-slot semantics live in the useComposerQueue
// suite; this pin keeps the pane's wiring on the queue-aware sink.
describe("SessionPane ask-again fire path (#1503)", () => {
  beforeEach(() => {
    stubSessionApis();
    vi.mocked(askQuestion).mockClear();
  });

  it("fires the rail retry as the direct fire when no batch is in flight", async () => {
    const view = renderPane({ thread: [failed("坏查询")] });

    // The thread query is async -- wait for the Failed card's retry action,
    // then fire: the ask carries the verbatim question, no slot engaged.
    fireEvent.click(await screen.findByRole("button", { name: "Retry this question" }));
    await waitFor(() => expect(askQuestion).toHaveBeenCalledWith(SID, "坏查询", []));
    expect(view.getComposerFields()!.queued).toBe(false);
  });
});

// The toggle's two posture mounts (the transit-shell PR's core conditional
// rendering): folded -> the session header's right edge; expanded -> the
// tab-row's right cluster. Exactly one instance exists at any time, and a
// keyboard toggle keeps focus across the swap (the focus hand-off to the
// surviving instance) -- the pre-calibration single mount never dropped it.
// Placement pins ride document order, the same shape as the error-banner
// relocation pin in App.test.tsx.
describe("right-sidebar toggle placement", () => {
  it("mounts in the session header while folded and moves into the tab row when expanded, exactly one at a time, keeping focus", async () => {
    const { container } = renderPane();
    const header = container.querySelector(".session-header");
    const tabRow = container.querySelector(".right-sidebar-tabs");
    expect(header).not.toBeNull();
    expect(tabRow).not.toBeNull();

    // Folded cold start: the toggle lives in the header.
    const foldedToggle = screen.getByRole("button", { name: "Expand right sidebar" });
    expect(header!.contains(foldedToggle)).toBe(true);
    expect(tabRow!.contains(foldedToggle)).toBe(false);

    // Expand: the fresh instance lands in the tab-row cluster.
    fireEvent.click(foldedToggle);
    const expandedToggle = await screen.findByRole("button", { name: "Collapse right sidebar" });
    expect(tabRow!.contains(expandedToggle)).toBe(true);
    expect(header!.contains(expandedToggle)).toBe(false);
    expect(container.querySelectorAll(".right-sidebar-toggle")).toHaveLength(1);

    // Fold back: the focus follows the surviving header instance.
    fireEvent.click(expandedToggle);
    const refoldedToggle = await screen.findByRole("button", { name: "Expand right sidebar" });
    await waitFor(() => expect(refoldedToggle).toHaveFocus());
    expect(container.querySelectorAll(".right-sidebar-toggle")).toHaveLength(1);
  });

  it("seeds the start tab into an empty strip on expand; held tabs expand untouched", async () => {
    // The guide model's expand rule: a column that folded empty re-expands
    // onto its current default page -- a column holding tabs restores
    // exactly what it folded with, never a fresh start tab.
    renderPane({ thread: [materialized("result_1")] });
    // The empty leg: a cold start's first expand seeds the start tab.
    fireEvent.click(screen.getByRole("button", { name: "Expand right sidebar" }));
    const startChip = await screen.findByRole("tab", { name: "Start" });
    expect(startChip).toHaveAttribute("aria-selected", "true");

    // Open a result beside it, fold, and re-expand: the strip is exactly
    // what it folded with.
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    await screen.findByRole("tab", { name: "result_1" });
    fireEvent.click(screen.getByRole("button", { name: "Collapse right sidebar" }));
    fireEvent.click(await screen.findByRole("button", { name: "Expand right sidebar" }));
    await screen.findByRole("tab", { name: "result_1" });
    expect(screen.getAllByRole("tab", { name: "Start" })).toHaveLength(1);
    expect(screen.getByRole("tab", { name: "result_1" })).toHaveAttribute("aria-selected", "true");
  });
});

describe("selection toolbar copy (#1573)", () => {
  beforeEach(stubSessionApis);

  afterEach(() => {
    document.getSelection()?.removeAllRanges();
  });

  // Stage a live selection over the thread's marked prose and release the
  // gesture (the release path requires the window to have seen a
  // selectionchange -- the machine harness's shape), then hand back the
  // toolbar.
  function appearToolbar(): HTMLElement | null {
    const prose = document.querySelector(".round-text");
    if (prose === null) return null;
    const range = document.createRange();
    range.selectNodeContents(prose);
    const selection = document.getSelection();
    selection?.removeAllRanges();
    selection?.addRange(range);
    const conversation = document.querySelector(".session-conversation");
    if (conversation === null) return null;
    fireEvent.pointerDown(conversation, { button: 0 });
    fireEvent(document, new Event("selectionchange"));
    fireEvent.pointerUp(conversation, { button: 0 });
    return document.querySelector("[data-selection-toolbar]");
  }

  function copyButton(toolbar: HTMLElement): HTMLElement {
    const button = [...toolbar.querySelectorAll("button")].find((candidate) =>
      candidate.textContent?.includes("Copy"),
    );
    return button as HTMLElement;
  }

  it("copies on success: writes, then dismisses and clears the selection", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    renderPane({ thread: [textual("copy this passage")] });
    await screen.findByText("copy this passage");
    const toolbar = appearToolbar();
    expect(toolbar).not.toBeNull();
    fireEvent.click(copyButton(toolbar as HTMLElement));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("copy this passage"));
    // The success leg carries the shape: the toolbar leaves and the
    // selection clears.
    expect(document.querySelector("[data-selection-toolbar]")).toBeNull();
    expect(document.getSelection()?.isCollapsed ?? true).toBe(true);
  });

  it("keeps the toolbar when the clipboard write fails", async () => {
    const writeText = vi.fn().mockRejectedValue(new Error("denied"));
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    const warn = vi.spyOn(log, "warn").mockImplementation(() => {});
    renderPane({ thread: [textual("failing passage")] });
    await screen.findByText("failing passage");
    const toolbar = appearToolbar();
    expect(toolbar).not.toBeNull();
    fireEvent.click(copyButton(toolbar as HTMLElement));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("failing passage"));
    await waitFor(() => expect(warn).toHaveBeenCalled());
    // Nothing was copied, so nothing may close.
    expect(document.querySelector("[data-selection-toolbar]")).not.toBeNull();
    warn.mockRestore();
  });
});

// The #1689 instance strip at the pane level. The pure tab-model pins
// (openTab / closeTab / pruneTabs identities, liveness, labels) live in
// workspace.test.ts; these pin the pane's WIRING: the auto-open seams
// (settled production, artifact delivery, ingest silence), the prune
// effect's auto-close + neighbor fallback, the active-only panel mounting,
// the APG keyboard contract, and the strip's no-kind-chips shape. The
// ADR-0155 derive-time clamp this describe used to pin is retired: a
// vanished tab now auto-closes instead of clamping the pointer to start.
describe("SessionPane instance strip (#1689)", () => {
  const dataset: DatasetDescriptor = {
    reference_name: "people",
    display_name: "people",
    source_path: "/x/big.csv",
    row_count: 1,
    fingerprint: "ff".repeat(32),
    size_bytes: 0,
    source_kind: "file",
    columns: [{ name: "id", canonical_type: "BIGINT" }],
    sample: [["1"]],
    rectify: { kind: "NotApplicable" },
    privacy: { send_samples: true, type_only_columns: [] },
  };
  const orders: DatasetDescriptor = {
    ...dataset,
    reference_name: "orders",
    display_name: "orders",
    source_path: "/x/orders.csv",
    fingerprint: "0f".repeat(32),
  };
  const REPORT = "C:/artifacts/out/report.md";

  beforeEach(() => {
    stubSessionApis();
    vi.mocked(askQuestion).mockClear();
    vi.mocked(listWorkingSet).mockResolvedValue([dataset]);
    vi.mocked(activeDataset).mockResolvedValue(dataset);
    vi.mocked(readRows).mockResolvedValue({
      columns: [{ name: "id", canonical_type: "BIGINT" }],
      rows: [],
      total: 0,
      offset: 0,
      limit: 20,
    });
  });

  it("auto-opens the produced result's tab and makes it active on a settled Materialized turn", async () => {
    // A fresh session asks; the settle continuation opens the primary's tab
    // (open + jump) synchronously beside the first-result note, before the
    // turn-end refetch lands the authoritative row.
    vi.mocked(askQuestion).mockImplementation(
      () =>
        new Promise((resolve) =>
          setTimeout(() => resolve((materialized("result_1").data as TurnRecord).outcome), 0),
        ),
    );
    const view = renderPane();
    // The turn-end refetch must land the committed turn, or the prune
    // effect would close the fresh tab as unresolvable (mock thread state).
    vi.mocked(conversation).mockResolvedValue([materialized("result_1")]);
    view.ask();

    const resultTab = await screen.findByRole("tab", { name: "result_1" });
    expect(resultTab).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("button", { name: "Start" })).not.toHaveClass("active");
  });

  it("remembers each result tab's table / lineage view across tab switches (ADR-0159 D6)", async () => {
    // The face's view state is pane-owned and keyed by the result reference:
    // an inactive result tab unmounts its view, so a local state would reset
    // on every switch. Open two result tabs, flip the second to lineage,
    // visit the first (default table) and come back (lineage retained).
    renderPane({ thread: [materialized("result_1"), materialized("result_2")] });

    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    await screen.findByRole("tab", { name: "result_1" });
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_2/ }));
    expect(await screen.findByRole("tab", { name: "result_2" })).toHaveAttribute("aria-selected", "true");

    fireEvent.click(screen.getByRole("button", { name: "Lineage" }));
    expect(screen.getByRole("button", { name: "Lineage" })).toHaveAttribute("aria-pressed", "true");

    fireEvent.click(screen.getByRole("tab", { name: "result_1" }));
    expect(screen.getByRole("button", { name: "Table" })).toHaveAttribute("aria-pressed", "true");

    fireEvent.click(screen.getByRole("tab", { name: "result_2" }));
    expect(screen.getByRole("button", { name: "Lineage" })).toHaveAttribute("aria-pressed", "true");
  });

  it("opens a lineage result node's tab from the graph (ADR-0159 D6)", async () => {
    // The pane wires onOpenResult to the produced-tab path: a live result
    // card in the lineage graph opens (and activates) that result's tab --
    // the same continuation the produced entries use.
    vi.mocked(resultLineage).mockResolvedValue({
      precision: "precise",
      upstream: [
        {
          reference_name: "result_2",
          display_name: "Revenue",
          precision: "precise",
          kind: "result",
          upstream: [],
        },
      ],
    });
    renderPane({ thread: [materialized("result_1"), materialized("result_2")] });

    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    await screen.findByRole("tab", { name: "result_1" });

    fireEvent.click(screen.getByRole("button", { name: "Lineage" }));
    fireEvent.click(screen.getByRole("button", { name: "Open result \"Revenue\"" }));

    expect(await screen.findByRole("tab", { name: "result_2" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
  });

  it("opens a later produced tab without lifting the fold", async () => {
    // ADR-0155's single rule: the fold follows the FIRST content only; the
    // tab jump is unconditional. The resume mount starts spent, so the
    // panel stays folded -- and the produced entry must move the tab group
    // ONLY (unifying it with the manual open, which composes the expand,
    // would steal the fold on every background arrival).
    const view = renderPane({ thread: [materialized("result_1")] });
    expect(view.container.querySelector(".right-sidebar-collapsed")).not.toBeNull();
    await screen.findByRole("button", { name: /Result: result_1/ });

    vi.mocked(conversation).mockResolvedValue([
      materialized("result_1"),
      materialized("result_2"),
    ]);
    vi.mocked(askQuestion).mockImplementation(
      () =>
        new Promise((resolve) =>
          setTimeout(() => resolve((materialized("result_2").data as TurnRecord).outcome), 0),
        ),
    );
    view.ask();

    const secondTab = await screen.findByRole("tab", { name: "result_2" });
    expect(secondTab).toHaveAttribute("aria-selected", "true");
    expect(view.container.querySelector(".right-sidebar-collapsed")).not.toBeNull();
  });

  it("opens a second tab on a rerun's fresh reference and keeps the first", async () => {
    const view = renderPane({ thread: [materialized("result_1")] });
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    const firstTab = await screen.findByRole("tab", { name: "result_1" });

    // The rerun: a fresh turn materializes a NEW reference beside the old
    // tab -- the old one is retained, not replaced.
    vi.mocked(conversation).mockResolvedValue([
      materialized("result_1"),
      materialized("result_2"),
    ]);
    vi.mocked(askQuestion).mockImplementation(
      () =>
        new Promise((resolve) =>
          setTimeout(() => resolve((materialized("result_2").data as TurnRecord).outcome), 0),
        ),
    );
    view.ask();

    const secondTab = await screen.findByRole("tab", { name: "result_2" });
    expect(secondTab).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tab", { name: "result_1" })).toBe(firstTab);
    expect(screen.getAllByRole("tab")).toHaveLength(2);
  });

  it("one-shot opens a delivered file's tab; a mount-time manifest stays silent (resume)", async () => {
    // Resume face: the delivered manifest is in the thread at mount -- the
    // auto-open's init scan consumes it, no tab (#771 posture).
    const view = renderPane({ thread: [artifactTurn([REPORT])] });
    await screen.findByRole("button", { name: "Open report.md in the right sidebar" });
    expect(screen.queryByRole("tab", { name: "report.md" })).not.toBeInTheDocument();

    // Delivery face: a fresh turn's manifest (new signature) opens the
    // file's tab one-shot and makes it active.
    await act(async () => {
      view.queryClient.setQueryData(sessionKeys.thread(SID), [
        artifactTurn([REPORT]),
        artifactTurn([REPORT]),
      ]);
    });
    const fileTab = await screen.findByRole("tab", { name: "report.md" });
    expect(fileTab).toHaveAttribute("aria-selected", "true");
  });

  it("a both-present turn moves the pointer onto the artifact tab and keeps the result tab", async () => {
    // #1724: the artifact is the explicit delivery -- it takes the active
    // pointer; the settle-opened result tab stays on the strip, clickable.
    vi.mocked(askQuestion).mockImplementation(
      () =>
        new Promise((resolve) =>
          setTimeout(() => resolve((materialized("result_1").data as TurnRecord).outcome), 0),
        ),
    );
    const view = renderPane();
    // The settle refetch lands the manifest-less materialized row: the
    // promotion opens + activates the result tab, and the auto-open's init
    // scan arms (non-empty thread, no manifest).
    vi.mocked(conversation).mockResolvedValue([materialized("result_1")]);
    view.ask();
    const resultTab = await screen.findByRole("tab", { name: "result_1" });
    expect(resultTab).toHaveAttribute("aria-selected", "true");

    // The same turn's recorded row then carries the manifest (the turn-end
    // refetch lands it): the artifact takes the active pointer.
    const both = artifactTurn(
      ["C:/artifacts/out/page.html", "C:/artifacts/out/report.pdf"],
      (materialized("result_1").data as TurnRecord).outcome,
    );
    await act(async () => {
      view.queryClient.setQueryData(sessionKeys.thread(SID), [both]);
    });

    const fileTab = await screen.findByRole("tab", { name: "page.html" });
    expect(fileTab).toHaveAttribute("aria-selected", "true");
    expect(
      screen.getByRole("tab", { name: "result_1" }),
    ).not.toHaveAttribute("aria-selected", "true");
    // Only the primary auto-opens; the second delivered file waits for its
    // rail card's row entry.
    expect(screen.queryByRole("tab", { name: "report.pdf" })).not.toBeInTheDocument();
  });

  it("keeps ONE file tab across a same-path re-delivery (a regeneration dedupes)", async () => {
    const view = renderPane({ thread: [artifactTurn([REPORT])] });
    // The mount fetch must land first, or its late resolve would overwrite
    // the cache write below back to the already-consumed single turn.
    await screen.findByRole("button", { name: "Open report.md in the right sidebar" });
    await act(async () => {
      view.queryClient.setQueryData(sessionKeys.thread(SID), [
        artifactTurn([REPORT]),
        artifactTurn([REPORT]),
      ]);
    });
    await screen.findByRole("tab", { name: "report.md" });

    // A third turn re-delivers the SAME path: the identity dedupes -- the
    // tab focuses in place instead of reopening.
    await act(async () => {
      view.queryClient.setQueryData(sessionKeys.thread(SID), [
        artifactTurn([REPORT]),
        artifactTurn([REPORT]),
        artifactTurn([REPORT]),
      ]);
    });
    expect(await screen.findAllByRole("tab", { name: "report.md" })).toHaveLength(1);
    expect(screen.getAllByRole("tab")).toHaveLength(1);
  });

  it("wires the in-stream fence to a Chart tab: open, activate, mount the panel", async () => {
    // The viz wiring: fence click -> the pane's select entry -> the
    // spec-keyed instance tab -> the generic-word label -> the active
    // panel. The stage link is the ONLY path to a viz tab (no auto-open
    // face exists for viz), so this pin owns the whole chain.
    vi.mocked(embed).mockResolvedValue(embedOk());
    const BODY = JSON.stringify({ mark: "bar" });
    renderPane({
      thread: [materialized("result_1", "```vega-lite\n" + BODY + "\n```")],
    });
    const host = await screen.findByRole("button", { name: "View chart in the results pane" });
    expect(screen.queryByRole("tab", { name: "Chart" })).not.toBeInTheDocument();
    fireEvent.click(host);

    const chartTab = await screen.findByRole("tab", { name: "Chart" });
    expect(chartTab).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("button", { name: "Start" })).not.toHaveClass("active");
    // The active tab's panel mounts -- the aria-controls target resolves.
    expect(document.getElementById(chartTab.getAttribute("aria-controls")!)).not.toBeNull();
  });

  it("loading data stays silent: no tab opens and start keeps the pointer", async () => {
    vi.mocked(ingestFile).mockResolvedValue({ kind: "Loaded", data: dataset });
    const view = renderPane();

    // Arm a real batch through the tracked ingestMany; the Loaded cascade
    // lands the descriptor -- and opens nothing (#1689).
    await act(async () => {
      void view.getComposerFields()!.handleIngestFiles(["/x/big.csv"]);
    });
    await screen.findByRole("button", { name: /^people/ });

    expect(screen.queryAllByRole("tab")).toHaveLength(0);
    // The empty strip's start face: the "+" pin is its entry.
    expect(screen.getByRole("button", { name: "Start" })).toBeInTheDocument();
  });

  it("auto-closes a GC'd result's tab; with no neighbor the pointer falls back to start", async () => {
    const view = renderPane({ thread: [materialized("result_1")] });
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    await screen.findByRole("tab", { name: "result_1" });

    // The backend GC'd the result: the turn-end refetch lands without the
    // producing turn, and the prune effect closes the tab.
    await act(async () => {
      view.queryClient.setQueryData(sessionKeys.thread(SID), []);
    });
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: "result_1" })).not.toBeInTheDocument(),
    );

    // The neighbor chain's floor: the strip empties and the panel folds
    // (the empty-column posture); the hand-off lands on the header toggle
    // -- the way back -- because the fold puts the section under inert,
    // where the pin cannot take focus.
    expect(screen.queryAllByRole("tab")).toHaveLength(0);
    const paneEl = document.querySelector(".session-pane") as HTMLElement;
    await waitFor(() =>
      expect(paneEl.classList.contains("right-sidebar-collapsed")).toBe(true),
    );
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Expand right sidebar" })).toHaveFocus(),
    );
  });

  it("keeps the tab group through the cache-reset window; a real GC still closes", async () => {
    // The prune gate (#1689 review): the region retry's resetQueries drops
    // the snapshots to the EMPTY fallback while the refetch is in flight --
    // the gate skips that transient instead of reading it as a GC and
    // wiping the group. When the truth lands empty for real, the tab
    // closes through the same pass.
    const view = renderPane({ thread: [materialized("result_1")] });
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    expect(await screen.findByRole("tab", { name: "result_1" })).toBeInTheDocument();

    // The reset window: resetQueries drops the data and refetches -- hold
    // that refetch in flight with a deferred promise (a refetchQueries leg
    // here dedupes against the in-flight fetch instead of cancelling it,
    // so the window closes by resolving the held fetch itself).
    let release!: () => void;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let refetchCalls = 0;
    vi.mocked(conversation).mockImplementation(() => {
      refetchCalls += 1;
      if (refetchCalls === 1) return held.then(() => [] as ThreadEntry[]);
      return Promise.resolve([]);
    });
    await act(async () => {
      void view.queryClient.resetQueries({ queryKey: sessionKeys.thread(SID) });
    });
    // The tab SURVIVES the window (the gate); its label falls back to the
    // bare reference while the question payload is unresolvable -- anchor
    // the identity, not the window's label.
    expect(screen.getByRole("tab", { name: /result_1/ })).toBeInTheDocument();

    // The truth lands empty for real: the same pass closes the tab.
    release();
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: /result_1/ })).not.toBeInTheDocument(),
    );
    expect(screen.getByRole("button", { name: "Start" })).toBeInTheDocument();
  });

  it("refreshes an open dataset tab in place when a replace re-delivers the source", async () => {
    // #1512 under #1689: the replace flight re-delivers the SAME reference,
    // so the open tab keys steady and its detail re-derives onto the fresh
    // snapshot -- the cascade's landed descriptor is what the refetch
    // writes, written straight into the cache here.
    const view = renderPane();
    fireEvent.click(await screen.findByRole("button", { name: /^people/ }));
    const tab = await screen.findByRole("tab", { name: "people" });
    expect(tab).toHaveAttribute("aria-selected", "true");
    // The path rides an Intl interpolation (two text nodes) -- substring
    // match, the rich-text query posture.
    await screen.findByText("/x/big.csv", { exact: false });

    const replaced: DatasetDescriptor = {
      ...dataset,
      source_path: "/x/big-v2.csv",
      fingerprint: "aa".repeat(32),
    };
    await act(async () => {
      view.queryClient.setQueryData(sessionKeys.workingSet(SID), [replaced]);
    });

    // The tab neither closes nor duplicates (same identity) and the detail
    // follows the new snapshot in place.
    expect(screen.getAllByRole("tab", { name: "people" })).toHaveLength(1);
    expect(screen.getByRole("tab", { name: "people" })).toHaveAttribute("aria-selected", "true");
    await screen.findByText("/x/big-v2.csv", { exact: false });
  });

  it("lands a fresh mount on start: seeded content opens nothing", async () => {
    // Restart posture (#1689): the tab group is never persisted, so a pane
    // mounting onto already-materialized content shows the start tab alone
    // (the resume init scans spend silently, #771).
    renderPane({ thread: [materialized("result_1")] });
    await screen.findByRole("button", { name: /Result: result_1/ });
    expect(screen.queryAllByRole("tab")).toHaveLength(0);
    expect(screen.getByRole("button", { name: "Start" })).toBeInTheDocument();
  });

  it("guards the close focus hand-off: an outside focus keeps its caret, a body focus lands on the pin", async () => {
    // The #1686 rule re-homed onto the close path (#1689): the rAF hand-off
    // moves focus only when focus lived in the sidebar (or on body) at
    // hand-off time -- a focus outside (the rail here, the composer in real
    // flows) must keep its caret through a close. A close onto the empty
    // strip lands on the "+" pin (the start face's entry).
    renderPane({ thread: [artifactTurn([REPORT])] });
    const closeX = () =>
      screen.getByRole("tab", { name: "report.md" }).querySelector("span[aria-hidden]")!;

    // Deny leg: focus parked on the rail card (outside the sidebar)
    // survives the close.
    const railCard = await screen.findByRole("button", {
      name: "Open report.md in the right sidebar",
    });
    fireEvent.click(railCard);
    await screen.findByRole("tab", { name: "report.md" });
    railCard.focus();
    fireEvent.click(closeX());
    expect(screen.queryByRole("tab", { name: "report.md" })).not.toBeInTheDocument();
    await act(async () => {
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    expect(railCard).toHaveFocus();

    // Allow leg: focus back on body (jsdom route: blur the holder -- what
    // the tab unmount itself leaves in real flows) hands off through the
    // empty-strip landing on the next close: the fold puts the section
    // under inert, so the landing is the header toggle (the way back),
    // not the pin inside the inert subtree.
    railCard.blur();
    fireEvent.click(
      screen.getByRole("button", { name: "Open report.md in the right sidebar" }),
    );
    await screen.findByRole("tab", { name: "report.md" });
    fireEvent.click(closeX());
    await act(async () => {
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    expect(screen.queryAllByRole("tab")).toHaveLength(0);
    expect(screen.getByRole("button", { name: "Expand right sidebar" })).toHaveFocus();
  });

  it("auto-closes a deleted dataset's tab and falls back to start when it was the last", async () => {
    const view = renderPane();
    // The dataset tab opens from the start index's row.
    fireEvent.click(await screen.findByRole("button", { name: /^people/ }));
    await screen.findByRole("tab", { name: "people" });

    // The delete lands: the working-set cascade refetches without the
    // descriptor -- the tab no longer resolves and drops.
    await act(async () => {
      view.queryClient.setQueryData(sessionKeys.workingSet(SID), []);
    });
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: "people" })).not.toBeInTheDocument(),
    );
    expect(screen.getByRole("button", { name: "Start" })).toBeInTheDocument();
  });

  it("mounts only the active instance's panel; a same-session switch unmounts the outgoing one", async () => {
    renderPane({ thread: [artifactTurn([REPORT])] });
    fireEvent.click(
      await screen.findByRole("button", { name: "Open report.md in the right sidebar" }),
    );
    expect(await screen.findByTestId("artifact-stub")).toBeInTheDocument();
    // Two mounted panels while the file tab is active: the always-mounted
    // start panel (hidden) + the file stage.
    expect(screen.getAllByRole("tabpanel", { hidden: true })).toHaveLength(2);

    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    expect(screen.queryByTestId("artifact-stub")).not.toBeInTheDocument();
    // The start tab joined the chips and took the pointer; the pin is gone
    // while it is open (the add-control rule).
    expect(screen.getByRole("tab", { name: "Start" })).toHaveAttribute("aria-selected", "true");
    expect(screen.queryByRole("button", { name: "Start" })).not.toBeInTheDocument();
    expect(screen.getAllByRole("tabpanel", { hidden: true })).toHaveLength(1);
  });

  it("walks the APG keys over the whole strip (start included): wrap on the ends, Home/End jump", async () => {
    renderPane({ thread: [materialized("result_1"), materialized("result_2")] });
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_2/ }));

    // The "+" pin opens the start tab: it joins the chips as a member.
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    const startChip = await screen.findByRole("tab", { name: "Start" });
    const firstTab = screen.getByRole("tab", { name: "result_1" });

    // The move rides the ACTIVE tab (the roving tabindex's reality): the
    // arrows wrap across the WHOLE strip -- start is a member now, so the
    // tail wraps to the head and back.
    fireEvent.keyDown(startChip, { key: "ArrowRight" });
    expect(firstTab).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(firstTab, { key: "ArrowLeft" });
    expect(startChip).toHaveAttribute("aria-selected", "true");
    // Home jumps to the head, End back to the tail.
    fireEvent.keyDown(startChip, { key: "Home" });
    expect(firstTab).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(firstTab, { key: "End" });
    expect(startChip).toHaveAttribute("aria-selected", "true");
  });

  it("keeps the pin hidden while the start tab sits open in the background", async () => {
    // The add-control rule rides OPEN-ness, not activation: the start tab
    // open behind a result tab still withholds the "+" pin.
    renderPane({ thread: [materialized("result_1")] });
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await screen.findByRole("tab", { name: "Start" });
    fireEvent.click(screen.getByRole("tab", { name: "result_1" }));

    expect(screen.getByRole("tab", { name: "result_1" })).toHaveAttribute("aria-selected", "true");
    expect(screen.queryByRole("button", { name: "Start" })).not.toBeInTheDocument();
  });

  it("replaces the start tab with a start-page pick (the replace-and-close guide)", async () => {
    // A pick inside the start tab hands the strip over: the picked tab
    // opens (or reveals) and the start tab closes itself -- the strip shows
    // the content alone and the pin returns for the way back.
    renderPane({ thread: [materialized("result_1")] });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await screen.findByRole("tab", { name: "Start" });

    fireEvent.click(await screen.findByRole("button", { name: /^people/ }));
    const peopleTab = await screen.findByRole("tab", { name: "people" });
    expect(peopleTab).toHaveAttribute("aria-selected", "true");
    expect(screen.getAllByRole("tab")).toHaveLength(1);
    expect(screen.getByRole("button", { name: "Start" })).toBeInTheDocument();
  });

  it("replaces the start tab with an ALREADY-open pick, focusing it in place", async () => {
    // The composed replace path: openTab's dedupe branch (focus the open
    // identity) + closeTab(start) in one updater -- no duplicate, no
    // reorder, the pointer lands on the picked chip, the pin returns.
    renderPane({ thread: [materialized("result_1")] });
    fireEvent.click(await screen.findByRole("button", { name: /^people/ }));
    const peopleTab = await screen.findByRole("tab", { name: "people" });
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    const startChip = await screen.findByRole("tab", { name: "Start" });
    // The strip is [people, start] with start active.
    expect(startChip).toHaveAttribute("aria-selected", "true");
    expect(peopleTab).not.toHaveAttribute("aria-selected", "true");

    // Picking the already-open people row inside the start face swaps the
    // pointer back and closes the start chip in the same commit.
    fireEvent.click(await screen.findByRole("button", { name: /^people/ }));
    expect(screen.getAllByRole("tab")).toHaveLength(1);
    expect(screen.getByRole("tab", { name: "people" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    expect(screen.getByRole("button", { name: "Start" })).toBeInTheDocument();
  });

  it("hands focus to the new start chip when the pin activates", async () => {
    // The pin unmounts itself the moment the start tab joins the strip --
    // a keyboard activation would strand focus on body without the
    // openInstance hand-off (the roving tabindex would be unreachable).
    renderPane({ thread: [materialized("result_1")] });
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    await screen.findByRole("tab", { name: "result_1" });
    const pin = screen.getByRole("button", { name: "Start" });
    pin.focus();
    fireEvent.click(pin);

    const startChip = await screen.findByRole("tab", { name: "Start" });
    await act(async () => {
      await new Promise((resolve) => requestAnimationFrame(resolve));
    });
    expect(screen.queryByRole("button", { name: "Start" })).not.toBeInTheDocument();
    expect(startChip).toHaveFocus();
  });

  it("withholds the sole start tab's close; closing the last content tab folds the panel", async () => {
    // The close-withhold rule: the guide standing alone never empties its
    // own strip (no close drawn, no pin beside it) -- only a content close
    // can reach emptiness, and that emptiness folds the panel.
    renderPane({ thread: [materialized("result_1")] });
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    await screen.findByRole("tab", { name: "Start" });

    // Close the content behind it: the start chip stands ALONE -- selected,
    // close withheld, no pin.
    fireEvent.click(
      screen.getByRole("tab", { name: "result_1" }).querySelector("span[aria-hidden]")!,
    );
    const startChip = screen.getByRole("tab", { name: "Start" });
    expect(startChip).toHaveAttribute("aria-selected", "true");
    expect(startChip.querySelector("span[aria-hidden]")).toBeNull();
    expect(screen.queryByRole("button", { name: "Start" })).not.toBeInTheDocument();

    // A pick inside the start tab REPLACES it: [people] alone, pin back.
    fireEvent.click(await screen.findByRole("button", { name: /^people/ }));
    expect(screen.getAllByRole("tab")).toHaveLength(1);
    expect(screen.getByRole("button", { name: "Start" })).toBeInTheDocument();
    // Closing that last content tab empties the strip and folds the panel.
    fireEvent.click(
      screen.getByRole("tab", { name: "people" }).querySelector("span[aria-hidden]")!,
    );
    const view = { container: document.querySelector(".session-pane") as HTMLElement };
    await waitFor(() =>
      expect(view.container.classList.contains("right-sidebar-collapsed")).toBe(true),
    );
    expect(screen.queryAllByRole("tab")).toHaveLength(0);
  });

  it("carries no kind chips: the strip is one tab per open instance beside the start pin", async () => {
    renderPane({ thread: [materialized("result_1")] });
    // The dataset row first (the start panel is visible while start is
    // active), then the rail's result link.
    fireEvent.click(await screen.findByRole("button", { name: /^people/ }));
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));

    const tabs = await screen.findAllByRole("tab");
    expect(tabs.map((t) => t.textContent)).toEqual(["people", "result_1"]);
    // The start pin sits OUTSIDE the tablist (APG ownership; the pin never
    // scrolls away with the strip).
    const startPin = screen.getByRole("button", { name: "Start" });
    expect(tabs[0].parentElement).not.toBe(startPin.parentElement);
    // The retired chips' labels never come back as tabs.
    expect(screen.queryByRole("tab", { name: "Results" })).not.toBeInTheDocument();
    expect(screen.queryByRole("tab", { name: "Working set" })).not.toBeInTheDocument();
  });

  it("opens the dataset tab located on the clicked start-index row", async () => {
    // The click opens the clicked dataset's own instance tab -- not the
    // seam's active ?? first fallback (people is both active and first
    // here, so the assertion rides orders to make the pick matter).
    vi.mocked(listWorkingSet).mockResolvedValue([dataset, orders]);
    renderPane({ thread: [] });

    fireEvent.click(await screen.findByRole("button", { name: /^orders/ }));

    const datasetTab = await screen.findByRole("tab", { name: "orders" });
    expect(datasetTab).toHaveAttribute("aria-selected", "true");
    expect(document.querySelector(".session-pane")!.classList.contains("right-sidebar-collapsed")).toBe(false);
    // The old accent-band leg retired with the start page's unreachable
    // pick (#1696): the band could only render in this keep-alive panel
    // while it is hidden, never on a visible surface.
  });
});

// A right-click at the chip claims the trigger's contextmenu event (the
// ADR-0149 policy exemption posture); the menu opens in a portal.
function triggerContextMenu(target: Element): boolean {
  let prevented = false;
  act(() => {
    const event = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
    prevented = !target.dispatchEvent(event);
  });
  return prevented;
}

describe("SessionPane chip context menu + drag reorder (#1698)", () => {
  beforeEach(stubSessionApis);

  // Two result tabs via the start index: open [q:result_1, q:result_2],
  // the second active (openFromStart lands on the picked tab). The second
  // row rides hidden:true -- the first open flips the start panel to its
  // hidden keep-alive posture, and role queries exclude hidden surfaces.
  async function openTwoResultTabs() {
    const view = renderPane({ thread: [materialized("result_1"), materialized("result_2")] });
    fireEvent.click(await screen.findByRole("button", { name: /Result: result_1/ }));
    fireEvent.click(screen.getByRole("button", { name: /Result: result_2/, hidden: true }));
    await screen.findByRole("tab", { name: "result_1" });
    await screen.findByRole("tab", { name: "result_2" });
    return view;
  }

  // Fixed-width chip rects in the CURRENT DOM order, bound per element so
  // every handler re-read answers the same geometry in jsdom (no layout).
  // The strip's own rect and viewport width join the stub: the caret x
  // subtracts the former and clamps against the latter (jsdom reports 0).
  function stubChipRects(width = 100) {
    const strip = screen.getByRole("tablist");
    vi.spyOn(strip, "getBoundingClientRect").mockReturnValue({
      left: 0,
      right: 2 * width,
      top: 0,
      bottom: 28,
      width: 2 * width,
      height: 28,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    } as DOMRect);
    vi.spyOn(strip, "clientWidth", "get").mockReturnValue(2 * width);
    const tabs = screen.getAllByRole("tab");
    tabs.forEach((el, i) => {
      vi.spyOn(el, "getBoundingClientRect").mockReturnValue({
        left: i * width,
        right: (i + 1) * width,
        top: 0,
        bottom: 28,
        width,
        height: 28,
        x: i * width,
        y: 0,
        toJSON: () => ({}),
      } as DOMRect);
    });
    return tabs;
  }

  it("opens the three-item close menu on a chip's contextmenu and claims the event", async () => {
    await openTwoResultTabs();
    const prevented = triggerContextMenu(screen.getByRole("tab", { name: "result_1" }));
    expect(prevented).toBe(true);
    expect(screen.getByRole("menuitem", { name: "Close" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Close other tabs" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Close tabs to the right" })).toBeInTheDocument();
  });

  it("close other tabs keeps only the anchor and lands the pointer on it", async () => {
    await openTwoResultTabs();
    triggerContextMenu(screen.getByRole("tab", { name: "result_1" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Close other tabs" }));
    await waitFor(() => expect(screen.getAllByRole("tab")).toHaveLength(1));
    expect(screen.getByRole("tab", { name: "result_1" })).toHaveAttribute("aria-selected", "true");
    // The focus hand-off rides the transition's landing: the anchor
    // receives focus, the same pin the single close carries.
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: "result_1" })).toHaveFocus(),
    );
  });

  it("close to the right drops the right side; the pointer falls to the anchor when taken", async () => {
    await openTwoResultTabs();
    // The tail (q:result_2) is active; anchoring the head takes it.
    triggerContextMenu(screen.getByRole("tab", { name: "result_1" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Close tabs to the right" }));
    await waitFor(() => expect(screen.getAllByRole("tab")).toHaveLength(1));
    expect(screen.getByRole("tab", { name: "result_1" })).toHaveAttribute("aria-selected", "true");
  });

  it("a sole start chip disables every menu item", async () => {
    renderPane({ thread: [] });
    // The empty strip's start face shows the "+" pin; opening it joins the
    // start chip as the strip's sole member.
    fireEvent.click(await screen.findByRole("button", { name: "Start" }));
    await screen.findByRole("tab", { name: "Start" });

    triggerContextMenu(screen.getByRole("tab", { name: "Start" }));
    // The close face withholds on the sole start chip -- the same guard as
    // the inline x -- and a sole member has no others and no right side.
    expect(screen.getByRole("menuitem", { name: "Close" })).toHaveAttribute("data-disabled");
    expect(screen.getByRole("menuitem", { name: "Close other tabs" })).toHaveAttribute("data-disabled");
    expect(screen.getByRole("menuitem", { name: "Close tabs to the right" })).toHaveAttribute("data-disabled");
  });

  it("the rightmost chip disables close-to-the-right; the others stay live", async () => {
    await openTwoResultTabs();
    triggerContextMenu(screen.getByRole("tab", { name: "result_2" }));
    expect(screen.getByRole("menuitem", { name: "Close tabs to the right" })).toHaveAttribute("data-disabled");
    expect(screen.getByRole("menuitem", { name: "Close other tabs" })).not.toHaveAttribute("data-disabled");
    expect(screen.getByRole("menuitem", { name: "Close" })).not.toHaveAttribute("data-disabled");
  });

  it("drag previews through a drop caret and commits once on release; the drag's click dies", async () => {
    await openTwoResultTabs();
    const tabs = stubChipRects();
    expect(tabs.map((t) => t.textContent)).toEqual(["result_1", "result_2"]);

    // Press the head; inside the sibling's left half (mid 150) the target
    // folds back to the chip's own slot -- the row holds still, but the
    // caret still points at the gap right of the dragged chip (the pointer
    // crossed its own midpoint).
    const drag = tabs[0];
    fireEvent.pointerDown(drag, { button: 0, pointerId: 1, clientX: 50 });
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 120, buttons: 1 });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_1", "result_2"]);
    const selfCaret = document.querySelector<HTMLElement>("[data-drop-index]")!;
    expect(selfCaret).toHaveAttribute("data-drop-index", "0");
    expect(selfCaret.style.transform).toBe("translateX(100px)");
    // The carried chip fades while the drag holds it.
    expect(screen.getByRole("tab", { name: "result_1" })).toHaveClass("opacity-50");

    // Clearing the midpoint (160) names the tail gap: the caret moves to the
    // sibling's right edge, clamped into the 200px viewport (198), and the
    // row STILL never moves.
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 160, buttons: 1 });
    const caret = document.querySelector<HTMLElement>("[data-drop-index]")!;
    expect(caret).toHaveAttribute("data-drop-index", "1");
    expect(caret.style.transform).toBe("translateX(198px)");
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_1", "result_2"]);

    // The release commits ONCE: the swap lands, the caret and the fade go.
    fireEvent.pointerUp(screen.getByRole("tablist"), { pointerId: 1 });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_2", "result_1"]);
    expect(document.querySelector("[data-drop-index]")).toBeNull();
    expect(screen.getByRole("tab", { name: "result_1" })).not.toHaveClass("opacity-50");
    // The reorder is layout, not selection: q:result_2 stays active.
    expect(screen.getByRole("tab", { name: "result_2" })).toHaveAttribute("aria-selected", "true");

    // Dragging the tail back left names the head gap from its LEFT edge
    // (the mirror branch of the caret x), and its release commits too.
    stubChipRects();
    const tail = screen.getByRole("tab", { name: "result_1" });
    fireEvent.pointerDown(tail, { button: 0, pointerId: 2, clientX: 150 });
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 2, clientX: 40, buttons: 1 });
    const leftCaret = document.querySelector<HTMLElement>("[data-drop-index]")!;
    expect(leftCaret).toHaveAttribute("data-drop-index", "0");
    expect(leftCaret.style.transform).toBe("translateX(0px)");
    fireEvent.pointerUp(screen.getByRole("tablist"), { pointerId: 2 });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_1", "result_2"]);

    // The end gaps name themselves too: past the head the caret sits on the
    // first edge, past the tail it clamps to the viewport's inner edge (the
    // probe's live case: a strip a few px under its content buries the last
    // gap) -- feedback all the way out, always inside the clip.
    stubChipRects();
    const head = screen.getByRole("tab", { name: "result_1" });
    fireEvent.pointerDown(head, { button: 0, pointerId: 3, clientX: 50 });
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 3, clientX: -50, buttons: 1 });
    expect(document.querySelector<HTMLElement>("[data-drop-index]")!.style.transform).toBe("translateX(0px)");
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 3, clientX: 500, buttons: 1 });
    expect(document.querySelector<HTMLElement>("[data-drop-index]")!.style.transform).toBe("translateX(198px)");
    expect(document.querySelector("[data-drop-index]")!.getAttribute("data-drop-index")).toBe("1");
    // Releasing past the tail is a no-op: the chip already lives in the
    // slot the caret named (dropIndex == its own), so the order holds.
    fireEvent.pointerUp(screen.getByRole("tablist"), { pointerId: 3 });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_2", "result_1"]);

    // The release's synthesized click is eaten (one-shot suppressor)...
    fireEvent.click(screen.getByRole("tab", { name: "result_1" }));
    expect(screen.getByRole("tab", { name: "result_2" })).toHaveAttribute("aria-selected", "true");
    // ...and the NEXT click activates again.
    fireEvent.click(screen.getByRole("tab", { name: "result_1" }));
    expect(screen.getByRole("tab", { name: "result_1" })).toHaveAttribute("aria-selected", "true");

    // A fresh PRESS also disarms: re-arm through another drag's release,
    // then press the sibling (no bare click first) -- the press must leave
    // the click live, the leak path being a release whose synthesized
    // click never reaches a chip (a release on an open menu item).
    stubChipRects();
    const again = screen.getByRole("tab", { name: "result_1" });
    fireEvent.pointerDown(again, { button: 0, pointerId: 4, clientX: 50 });
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 4, clientX: 160, buttons: 1 });
    fireEvent.pointerUp(screen.getByRole("tablist"), { pointerId: 4 });
    const sibling = screen.getByRole("tab", { name: "result_2" });
    fireEvent.pointerDown(sibling, { button: 0, pointerId: 5, clientX: 150 });
    fireEvent.click(sibling);
    expect(screen.getByRole("tab", { name: "result_2" })).toHaveAttribute("aria-selected", "true");
  });

  it("a press under the drag threshold stays an ordinary click", async () => {
    await openTwoResultTabs();
    const tabs = stubChipRects();
    const drag = tabs[0];
    fireEvent.pointerDown(drag, { button: 0, pointerId: 1, clientX: 50 });
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 52, buttons: 1 });
    fireEvent.pointerUp(screen.getByRole("tablist"), { pointerId: 1 });

    // No swap, no caret, no suppression: the release activates the chip.
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_1", "result_2"]);
    expect(document.querySelector("[data-drop-index]")).toBeNull();
    expect(drag).not.toHaveClass("opacity-50");
    fireEvent.click(drag);
    expect(screen.getByRole("tab", { name: "result_1" })).toHaveAttribute("aria-selected", "true");
  });

  it("a cancelled drag commits nothing and leaves the next click alive", async () => {
    await openTwoResultTabs();
    const tabs = stubChipRects();
    const drag = tabs[0];
    fireEvent.pointerDown(drag, { button: 0, pointerId: 1, clientX: 50 });
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 160, buttons: 1 });
    expect(document.querySelector("[data-drop-index]")).not.toBeNull();

    // The cancel retires the preview without the commit, and since a
    // cancelled pointer synthesizes no click, the suppressor stays unarmed.
    fireEvent.pointerCancel(screen.getByRole("tablist"), { pointerId: 1 });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_1", "result_2"]);
    expect(document.querySelector("[data-drop-index]")).toBeNull();
    expect(drag).not.toHaveClass("opacity-50");
    fireEvent.click(drag);
    expect(screen.getByRole("tab", { name: "result_1" })).toHaveAttribute("aria-selected", "true");
  });

  it("a buttonless move retires the drag: a lost terminal up strands no phantom caret", async () => {
    await openTwoResultTabs();
    const tabs = stubChipRects();
    const drag = tabs[0];
    fireEvent.pointerDown(drag, { button: 0, pointerId: 1, clientX: 50 });
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 160, buttons: 1 });
    expect(document.querySelector("[data-drop-index]")).not.toBeNull();

    // The capture died (an unmounted chip released it) and the release
    // landed outside the strip: the next move carries no buttons, and the
    // drag must retire instead of letting the hover drive a phantom caret.
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 120 });
    expect(document.querySelector("[data-drop-index]")).toBeNull();
    expect(screen.getByRole("tab", { name: "result_1" })).not.toHaveClass("opacity-50");
    // A later release on the strip commits nothing -- the state is gone.
    fireEvent.pointerUp(screen.getByRole("tablist"), { pointerId: 1 });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_1", "result_2"]);
  });

  it("a mid-drag prune re-resolves the slot instead of indexing stale rects", async () => {
    const view = await openTwoResultTabs();
    stubChipRects();
    const drag = screen.getByRole("tab", { name: "result_2" });
    fireEvent.pointerDown(drag, { button: 0, pointerId: 1, clientX: 150 });
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 120, buttons: 1 });
    expect(document.querySelector("[data-drop-index]")).not.toBeNull();

    // The head's result is GC'd under the held pointer. The dragged tab
    // survives, and its slot must re-read from the group -- a frozen index
    // would read past the shortened rects and throw on every move.
    await act(async () => {
      view.queryClient.setQueryData(sessionKeys.thread(SID), [materialized("result_2")]);
    });
    await waitFor(() => expect(screen.getAllByRole("tab")).toHaveLength(1));
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 40, buttons: 1 });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_2"]);
    fireEvent.pointerUp(screen.getByRole("tablist"), { pointerId: 1 });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_2"]);
  });

  it("a mid-drag prune of the dragged tab itself cancels the drag", async () => {
    const view = await openTwoResultTabs();
    stubChipRects();
    const drag = screen.getByRole("tab", { name: "result_2" });
    fireEvent.pointerDown(drag, { button: 0, pointerId: 1, clientX: 150 });
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 120, buttons: 1 });
    expect(document.querySelector("[data-drop-index]")).not.toBeNull();

    // The dragged tab is GC'd under the held pointer: the next move finds
    // no slot for it, cancels the drag, and the release has nothing to
    // commit.
    await act(async () => {
      view.queryClient.setQueryData(sessionKeys.thread(SID), [materialized("result_1")]);
    });
    await waitFor(() => expect(screen.getAllByRole("tab")).toHaveLength(1));
    fireEvent.pointerMove(screen.getByRole("tablist"), { pointerId: 1, clientX: 60, buttons: 1 });
    expect(document.querySelector("[data-drop-index]")).toBeNull();
    fireEvent.pointerUp(screen.getByRole("tablist"), { pointerId: 1 });
    expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual(["result_1"]);
  });

  it("the menu is the keyboard's close path: Enter on an item closes the tab", async () => {
    await openTwoResultTabs();
    triggerContextMenu(screen.getByRole("tab", { name: "result_2" }));
    fireEvent.keyDown(screen.getByRole("menuitem", { name: "Close" }), { key: "Enter" });
    await waitFor(() => expect(screen.getAllByRole("tab")).toHaveLength(1));
    // The closed tail was active; the neighbor chain lands on the head.
    expect(screen.getByRole("tab", { name: "result_1" })).toHaveAttribute("aria-selected", "true");
  });
});

describe("result face node identity (#1719)", () => {
  beforeEach(stubSessionApis);

  it("distinguishes same-turn siblings in the strip AND the heading", async () => {
    // ADR-0084: one turn promotes several results that share one question.
    // The labels alone cannot tell them apart, so each node takes its own
    // display name -- in the strip and in the result face's heading.
    vi.mocked(listWorkingSet).mockResolvedValue([
      { ...src("scratch_1"), display_name: "Scratch", provenance: "materialized" },
      { ...src("result_1"), display_name: "Revenue", provenance: "materialized" },
    ]);
    const multiPromotion: ThreadEntry = {
      entry: "Turn",
      data: {
        question: "q",
        outcome: {
          kind: "Materialized",
          data: {
            promotions: [
              { dataset: src("scratch_1"), sql: "SELECT 1" },
              { dataset: src("result_1"), sql: "SELECT 2" },
            ],
            viz: null,
            body: null,
            assumption: null,
          },
        },
        trace: [], provenance: { skills: [] },
      },
    };
    renderPane({ thread: [multiPromotion] });
    fireEvent.click(screen.getByRole("button", { name: "Expand right sidebar" }));

    // Open the chain antecedent from the start index; its tab and heading
    // carry its own display name.
    fireEvent.click(await screen.findByRole("button", { name: /^Scratch/ }));
    await screen.findByRole("tab", { name: "Scratch" });
    await waitFor(() =>
      expect(screen.getByRole("heading", { name: "Scratch" })).toBeInTheDocument(),
    );

    // The start panel is now the hidden keep-alive posture; the sibling row
    // still opens its own tab and heading.
    fireEvent.click(screen.getByRole("button", { name: /^Revenue/, hidden: true }));
    await screen.findByRole("tab", { name: "Revenue" });
    await waitFor(() =>
      expect(screen.getByRole("heading", { name: "Revenue" })).toBeInTheDocument(),
    );
  });
});
