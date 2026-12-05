import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { IntlProvider } from "react-intl";
import type { ReactElement } from "react";
import { TooltipProvider } from "../../ui/tooltip";
import { WorkingSetList } from "../WorkingSetList";
import type { DatasetDescriptor, StaleReason, WorkingSetRow } from "../../../types/dataset";
import { mockDataset, staleDataset } from "./helpers";
import { withIntl } from "../../common/__tests__/helpers";

// WorkingSetList's replace action opens the Tauri file dialog; stub it so the
// tests can drive the picker without the native bridge.
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

// Runs offline: the delete and discard impact previews (issues #1063/#1712)
// are the only api consumers in this component tree (partial mock,
// useWorkingSet.test pattern).
vi.mock("../../../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../api")>();
  return { ...actual, previewDeleteImpact: vi.fn(), previewDiscardImpact: vi.fn() };
});

import { open } from "@tauri-apps/plugin-dialog";
import { previewDeleteImpact, previewDiscardImpact } from "../../../api";

// The delete dialog mounts DeleteImpactList (issue #1063), a useQuery
// consumer -- every render gets a QueryClient ancestor (retry:false keeps a
// rejected preview single-shot). withIntl rides inside, so initial renders
// and rerenders share one wrapper with the full Intl + Tooltip context.
function withQuery(ui: ReactElement) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return (
    <QueryClientProvider client={client}>{withIntl(ui)}</QueryClientProvider>
  );
}

function renderList(ui: ReactElement) {
  return render(withQuery(ui));
}

describe("WorkingSetList", () => {
  // Spies must not leak between tests.
  afterEach(() => vi.restoreAllMocks());

  // Most tests here open no delete dialog, and the ones that do mostly
  // don't seed the impact preview; restore strips the mock's
  // implementation, so re-seed before each test -- an empty resolved list
  // keeps un-seeded dialogs out of the query library's undefined-data
  // error branch (owned by DeleteImpactList.test).
  beforeEach(() => {
    vi.mocked(previewDeleteImpact).mockResolvedValue([]);
    vi.mocked(previewDiscardImpact).mockResolvedValue({
      downstream: [],
      next_active: null,
    });
  });

  it("lists the datasets as selectable rows", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName="people"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    // The select button's accessible name starts with the display label; the
    // rename sibling's starts with "重命名" -- anchor on the leading label so
    // the two buttons never collide on a /people/ substring match. The active
    // marking itself is pinned by the className test below (#793 retired the
    // suffix text this test used to assert).
    expect(screen.getByRole("button", { name: /^people/ })).toBeInTheDocument();
  });

  it("bands the selected row -- the band follows the pick, not the active dataset", () => {
    // The accent band is the SELECTION state (which row's detail the right
    // pane shows) and must move with a management click; before this split
    // it was keyed to the active dataset, so picking another row left the
    // highlight stranded on the active one. The active dataset's leading
    // icon carries the teal -- since #793 retired the " · current table"
    // suffix and #1696 retired the header's Targets chip and then the label
    // weight, the icon's tint is the in-list active marker (the .active hook
    // stays a pure selector anchor).
    const orders: DatasetDescriptor = {
      ...mockDataset,
      reference_name: "orders",
      display_name: "orders",
    };
    const { rerender } = renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset, orders]}
        activeName="people"
        selectedName="orders"
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const ordersRow = screen.getByRole("button", { name: /^orders/ }).closest("li")!;
    expect(ordersRow.className.split(/\s+/)).toContain("bg-accent");
    expect(ordersRow.className.split(/\s+/)).toContain("selected");
    const peopleRow = screen.getByRole("button", { name: /^people/ }).closest("li")!;
    expect(peopleRow.className.split(/\s+/)).not.toContain("bg-accent");
    expect(peopleRow.className.split(/\s+/)).toContain("active");

    // The band follows the pick across rerenders (rows keep their keys, so
    // the li references stay live).
    rerender(
      withQuery(
        <WorkingSetList
          sessionId="s1"
          datasets={[mockDataset, orders]}
          activeName="people"
          selectedName="people"
          onSelect={() => {}}
          onRename={() => {}}
        />,
      ),
    );
    expect(peopleRow.className.split(/\s+/)).toContain("bg-accent");
    expect(ordersRow.className.split(/\s+/)).not.toContain("bg-accent");

    // No selection -> no band anywhere, even with an active dataset: the
    // active state never carries the band.
    rerender(
      withQuery(
        <WorkingSetList
          sessionId="s1"
          datasets={[mockDataset, orders]}
          activeName="people"
          selectedName={null}
          onSelect={() => {}}
          onRename={() => {}}
        />,
      ),
    );
    expect(peopleRow.className.split(/\s+/)).not.toContain("bg-accent");
    expect(peopleRow.className.split(/\s+/)).toContain("active");
  });

  // The empty-set face is no longer this list's concern: the start section
  // renders the single empty-state card instead (the working-set tab
  // retired, #1689), so the list mounts only for a non-empty set -- its
  // empty-branch test moved to the WorkingSetEmptyState suite.

  it("pins the row-count annotation to the 12px caption token (issue #864)", () => {
    // The right-sidebar body's 14px baseline (issue #864) inherits into the
    // annotation's parent chain, and the preflight small rule (80%) would
    // resolve an unsized small at 11.2px -- below the caption token, the
    // ladder's floor. text-xs pins 12px independent of that chain.
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName="people"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const small = screen
      .getByRole("button", { name: /^people/ })
      .querySelector("small");
    expect(small).not.toBeNull();
    expect(small!.className.split(/\s+/)).toContain("text-xs");
  });

  // --- Rename dialog (issue #759): the native window.prompt retired onto an
  // in-app Dialog + Input (ADR-0037 semantics unchanged -- display label only,
  // the reference name survives).

  it("opens the rename dialog with the current display name prefilled (issue #759)", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /重命名/ }));
    const dialog = screen.getByRole("dialog");
    expect(dialog).toHaveTextContent(/重命名/);
    // The input starts from the current display label so an edit builds on it.
    expect(screen.getByRole("textbox")).toHaveValue(mockDataset.display_name);
  });

  it("submits a valid rename through the dialog and closes it (ADR-0037, issue #759)", () => {
    const onRename = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={onRename}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /重命名/ }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "员工表" } });
    // jsdom does not dispatch form submit on a submit-button click; drive the
    // form's submit event directly (the SessionSidebar rename-test pattern).
    fireEvent.submit(screen.getByRole("dialog").querySelector("form")!);
    // Carries the stable reference name + the new display label; the reference
    // name is what the parent keys selection off, so it survives the rename.
    expect(onRename).toHaveBeenCalledWith("people", "员工表");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("keys the rename off the reference name after the display label diverges (ADR-0037, issue #759)", () => {
    // After any rename the two names diverge; every fixture in the flows above
    // keeps them equal, so a swap of the two at the call site passes those
    // identically. A diverged fixture pins the backend identity: the callback
    // must carry the stable reference name, never the (old or new) label.
    const onRename = vi.fn();
    const diverged: DatasetDescriptor = { ...mockDataset, display_name: "员工表" };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[diverged]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={onRename}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /重命名/ }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "人事表" } });
    fireEvent.submit(screen.getByRole("dialog").querySelector("form")!);
    expect(onRename).toHaveBeenCalledWith("people", "人事表");
  });

  it("keeps Save disabled for a blank or whitespace-only draft (issue #759)", () => {
    const onRename = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={onRename}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /重命名/ }));
    const save = screen.getByRole("button", { name: "保存" });
    for (const draft of ["", "   "]) {
      fireEvent.change(screen.getByRole("textbox"), { target: { value: draft } });
      expect(save).toBeDisabled();
    }
    fireEvent.submit(screen.getByRole("dialog").querySelector("form")!);
    expect(onRename).not.toHaveBeenCalled();
  });

  it("keeps Save disabled while the draft trims to the current display name (issue #759)", () => {
    // The dialog opens prefilled with the current name -> no change yet -> Save
    // disabled. A real edit re-enables it; walking the edit back to the
    // current name disables it again. This is the old prompt's no-change ignore
    // expressed as an un-submittable form.
    const onRename = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={onRename}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /重命名/ }));
    const save = screen.getByRole("button", { name: "保存" });
    expect(save).toBeDisabled();
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "员工表" } });
    expect(save).toBeEnabled();
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "  people  " } });
    expect(save).toBeDisabled();
    fireEvent.submit(screen.getByRole("dialog").querySelector("form")!);
    expect(onRename).not.toHaveBeenCalled();
  });

  it("trims surrounding whitespace before renaming (issue #759)", () => {
    const onRename = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={onRename}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /重命名/ }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "  员工表  " } });
    fireEvent.submit(screen.getByRole("dialog").querySelector("form")!);
    // trimmed before reaching the parent -> backend gets a clean label
    expect(onRename).toHaveBeenCalledWith("people", "员工表");
  });

  it("cancels the rename dialog without firing onRename (issue #759)", () => {
    const onRename = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={onRename}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /重命名/ }));
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(onRename).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("Escape closes the rename dialog without renaming and restores trigger focus (issue #759)", async () => {
    // Radix Dialog routes ESC through onOpenChange(false) -> cancel. The list
    // captures the opening trigger and re-focuses it on close (Radix's own
    // restore only targets a DialogTrigger ref), so the keyboard flow lands
    // back on the row's rename button.
    const onRename = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={onRename}
      />,
    );
    const trigger = screen.getByRole("button", { name: /重命名/ });
    // fireEvent.click does not move focus in jsdom; focus first so Radix has a
    // previously-focused trigger to restore to (a real click would focus it).
    trigger.focus();
    fireEvent.click(trigger);
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    await new Promise((r) => setTimeout(r, 0));
    expect(onRename).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
  });

  it("drops pointer enters inside the dialog-close suppression window (rowHints sequence 2)", async () => {
    // Closing a dialog makes Chromium re-dispatch a pointer enter at the
    // pointer's position; the suppression window drops those echoes, and
    // real pointer travel always arrives later. The wiring check pins the
    // component's routing: the row's pointer enters go through the gated
    // entry, not a raw open.
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const trigger = screen.getByRole("button", { name: /重命名/ });
    trigger.focus();
    fireEvent.click(trigger);
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    // The escape routes through closeDialog (stamping the window) and the
    // re-dispatched enter is still inside it -- the hint stays closed.
    fireEvent.pointerEnter(trigger, { pointerType: "mouse" });
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.queryByRole("tooltip")).not.toBeInTheDocument();
  });

  it("falls back to focusing the list when Save's loading gate disables the trigger (issue #759)", async () => {
    // The submit fires onRename before closing, and the parent's mutation runs
    // setMutationLoading(true) synchronously -- batched with the close into one commit,
    // so the deferred restore finds the row trigger disabled and focus() on a
    // disabled button is ignored. The restore must fall back to the list
    // container instead of dropping keyboard focus to <body>.
    const onRename = vi.fn();
    const utils = renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={onRename}
      />,
    );
    // Mirror the parent: the loading flip rides the same commit as the close.
    onRename.mockImplementation(() => {
      utils.rerender(
        withQuery(
          <WorkingSetList
            sessionId="s1"
            datasets={[mockDataset]}
            activeName={null}
            selectedName={null}
            onSelect={() => {}}
            onRename={onRename}
            loading={true}
          />,
        ),
      );
    });
    fireEvent.click(screen.getByRole("button", { name: /重命名/ }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "员工表" } });
    fireEvent.submit(screen.getByRole("dialog").querySelector("form")!);
    expect(onRename).toHaveBeenCalledWith("people", "员工表");
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.getByRole("list")).toHaveFocus();
  });

  it("disables the rename button while loading (prevents concurrent IPC)", () => {
    // A rename in flight locks the button: rapid double-clicks must not fire a
    // second IPC before the first settles (the backend would run its label-
    // collision check against stale state and reject a valid rename).
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        loading={true}
      />,
    );
    expect(screen.getByRole("button", { name: /重命名/ })).toBeDisabled();
  });

  it("picks a file and replaces the dataset via onReplace (issue #11)", async () => {
    // AC4: replace is a distinct entry from add. The per-row button opens a
    // structured-file picker (no xlsx) and forwards the choice with the stable
    // reference name -- the name the backend takes over.
    const onReplace = vi.fn();
    vi.mocked(open).mockResolvedValue("/x/new.csv");
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={onReplace}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /换源/ }));
    await waitFor(() => expect(onReplace).toHaveBeenCalledWith("people", "/x/new.csv"));
  });

  it("ignores a cancelled replace picker (issue #11)", async () => {
    const onReplace = vi.fn();
    vi.mocked(open).mockResolvedValue(null); // cancelled
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={onReplace}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /换源/ }));
    await waitFor(() => expect(vi.mocked(open)).toHaveBeenCalled());
    expect(onReplace).not.toHaveBeenCalled();
  });

  it("disables the replace button while loading (issue #11)", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        loading={true}
      />,
    );
    expect(screen.getByRole("button", { name: /换源/ })).toBeDisabled();
  });

  // --- Delete dialog (issue #759): the native window.confirm retired onto an
  // in-app AlertDialog. AlertDialog semantics (issue #105 precedent): ESC +
  // overlay click are deliberately inert -- an irreversible removal needs an
  // explicit 取消 / 删除.

  it("opens a delete AlertDialog naming the dataset (issue #38, #759)", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /删除/ }));
    const dialog = screen.getByRole("alertdialog");
    // The title carries the display name (workingSet.delete.confirm semantics).
    expect(dialog).toHaveTextContent(/确定从工作集删除「people」/);
    // The irreversibility description renders (workingSet.delete.description).
    expect(dialog).toHaveTextContent(/不可撤销/);
  });

  it("wording for a directory dataset says only the reference is removed (ADR-0156 D6)", () => {
    const directoryDataset: typeof mockDataset = {
      ...mockDataset,
      source_kind: "directory_view",
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[directoryDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /删除/ }));
    const dialog = screen.getByRole("alertdialog");
    // The directory description (workingSet.delete.directoryDescription):
    // the external directory is untouched, and the copy-in re-upload wording
    // must NOT render.
    expect(dialog).toHaveTextContent(/移除的只是引用/);
    expect(dialog).toHaveTextContent(/外部目录/);
    expect(dialog).not.toHaveTextContent(/不可撤销/);
  });

  it("shows the external-directory origin badge for a directory row (ADR-0156 D1)", () => {
    // The badge face rides the provenance axis (the #1062 pattern: the
    // label lives in the row's sr-only carrier, the badge shows the D
    // monogram); a flipped face mapping would leave the directory row
    // unbadged with no red.
    const directoryDataset: WorkingSetRow = {
      ...mockDataset,
      source_kind: "directory_view",
      provenance: "directory_view",
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[directoryDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={() => {}}
      />,
    );
    expect(screen.getByText("外部目录")).toBeInTheDocument();
  });

  it("confirms the delete and forwards the stable reference name (issue #38, #759)", () => {
    const onDelete = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={onDelete}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /删除/ }));
    // The Action's accessible name is the bare 删除 (common.delete); the
    // trigger carries "删除 people", so the exact match picks the dialog's
    // Action only -- the identity the backend removes is the reference name.
    fireEvent.click(screen.getByRole("button", { name: "删除" }));
    expect(onDelete).toHaveBeenCalledWith("people");
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  });

  it("keys the delete off the reference name after the display label diverges (issue #38, #759)", () => {
    // The dialog's title names the display label, but the backend identity is
    // the reference name -- with the two diverged, the callback must carry the
    // reference name (a swap regression would remove the wrong source).
    const onDelete = vi.fn();
    const diverged: DatasetDescriptor = { ...mockDataset, display_name: "员工表" };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[diverged]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={onDelete}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /删除/ }));
    expect(screen.getByRole("alertdialog")).toHaveTextContent(/员工表/);
    fireEvent.click(screen.getByRole("button", { name: "删除" }));
    expect(onDelete).toHaveBeenCalledWith("people");
  });

  it("reopens the delete dialog for the next row after a confirmed delete (issue #759)", () => {
    // The confirm path must clear the delete target: the AlertDialog is
    // uncontrolled (defaultOpen), so a stale target would leave it mounted
    // with the open consumed -- the next row's delete click would open
    // nothing. Two deletes in a row is the core working-set teardown flow.
    const onDelete = vi.fn();
    const orders: DatasetDescriptor = { ...mockDataset, reference_name: "orders", display_name: "orders" };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset, orders]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={onDelete}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "删除 people" }));
    fireEvent.click(screen.getByRole("button", { name: "删除" }));
    expect(onDelete).toHaveBeenCalledWith("people");
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    // Row B's delete click must open the dialog again, naming B.
    fireEvent.click(screen.getByRole("button", { name: "删除 orders" }));
    expect(screen.getByRole("alertdialog")).toHaveTextContent(/确定从工作集删除「orders」/);
  });

  it("cancels the delete dialog without firing onDelete and restores trigger focus (issue #38, #759)", async () => {
    // A cancel at the confirm gate never reaches the backend -- no IPC, no
    // removal; the keyboard flow lands back on the row's delete trigger.
    const onDelete = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={onDelete}
      />,
    );
    const trigger = screen.getByRole("button", { name: /删除/ });
    // fireEvent.click does not move focus in jsdom; focus first so the restore
    // has an opener to land on (a real click would focus the trigger).
    trigger.focus();
    fireEvent.click(trigger);
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(onDelete).not.toHaveBeenCalled();
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    await new Promise((r) => setTimeout(r, 0));
    expect(trigger).toHaveFocus();
  });

  it("falls back to focusing the list when the confirm's loading gate disables the trigger (issue #759)", async () => {
    // Same shape as the Save path: onDelete fires before the close and the
    // parent flips loading in the same commit, so the deferred restore meets a
    // disabled trigger -- the fallback keeps focus in the working-set region.
    const onDelete = vi.fn();
    const utils = renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={onDelete}
      />,
    );
    onDelete.mockImplementation(() => {
      utils.rerender(
        withQuery(
          <WorkingSetList
            sessionId="s1"
            datasets={[mockDataset]}
            activeName={null}
            selectedName={null}
            onSelect={() => {}}
            onRename={() => {}}
            onDelete={onDelete}
            loading={true}
          />,
        ),
      );
    });
    fireEvent.click(screen.getByRole("button", { name: /删除/ }));
    fireEvent.click(screen.getByRole("button", { name: "删除" }));
    expect(onDelete).toHaveBeenCalledWith("people");
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.getByRole("list")).toHaveFocus();
  });

  it("Escape does not close the delete dialog (AlertDialog semantics, issue #759)", () => {
    // Mirrors the dataset delete confirm ESC pin: the destructive confirm
    // intentionally blocks ESC dismiss -- ESC on the content is inert, so
    // onDelete never fires (no accidental dismiss of an irreversible removal).
    const onDelete = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={onDelete}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /删除/ }));
    fireEvent.keyDown(screen.getByRole("alertdialog"), { key: "Escape" });
    expect(screen.getByRole("alertdialog")).toBeInTheDocument();
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("overlay-click does not close the delete dialog (AlertDialog semantics, issue #759)", async () => {
    // Radix AlertDialog prevents onInteractOutside, so a pointer-down on the
    // overlay (outside the content) leaves the dialog open and fires onDelete
    // never -- the user must take an explicit 取消 / 删除.
    const onDelete = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={onDelete}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /删除/ }));
    // Radix attaches its pointerdown listener on a setTimeout(0) after mount;
    // flush it before the pointer events so the outside-click is observed.
    await new Promise((r) => setTimeout(r, 0));
    fireEvent.pointerDown(document.body, { button: 0 });
    fireEvent.pointerUp(document.body, { button: 0 });
    fireEvent.click(document.body);
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.getByRole("alertdialog")).toBeInTheDocument();
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("previews the cascade impact inside the delete dialog (issue #1063)", async () => {
    // The dialog's impact list rides the read-only preview command: the
    // affected results render ahead of the irreversible action, and the
    // confirm stays executable with the list shown (the preview never
    // blocks the delete).
    vi.mocked(previewDeleteImpact).mockResolvedValue([
      { reference_name: "result_1", display_name: "销量汇总", conservative: false },
    ]);
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={() => {}}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /删除/ }));
    await waitFor(() =>
      expect(screen.getByText("受影响的结果")).toBeInTheDocument(),
    );
    expect(screen.getByText("销量汇总")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "删除" })).toBeEnabled();
  });

  it("disables the delete button while loading (execution window, ADR-0040)", () => {
    // loading is true while any async op (incl. an in-flight turn) runs -- the
    // execution window disables source management so a mid-turn delete cannot
    // interleave with the query.
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={() => {}}
        loading={true}
      />,
    );
    expect(screen.getByRole("button", { name: /删除/ })).toBeDisabled();
  });

  it("renders a short stale chip; the Deleted causal sentence rides the Radix tooltip (issue #793, #865)", async () => {
    // #793 AC1: the row badge is the short "已失效" chip; the full causal
    // sentence -- with "已删除" for a Deleted anchor and "已更新" for a
    // Replaced one, from the workingSet.staleRow.hint ICU select -- rides the
    // tooltip, so a narrow column can no longer wrap the sentence inside the
    // chip. #865 moves it from the OS-native title to the theme-following
    // Radix tooltip. No action outlet rides the chip: the rerun path stays
    // with the result panel's stale banner (#758).
    const stale: DatasetDescriptor = {
      ...mockDataset,
      reference_name: "result_1",
      display_name: "count",
      stale: {
        reference_name: "people",
        display_name: "员工表",
        reason: "Deleted" as const,
      },
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[stale]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const chip = screen.getByText("已失效").closest(".stale-badge")!;
    expect(chip).not.toHaveAttribute("title");
    fireEvent.pointerMove(chip);
    expect(await screen.findByRole("tooltip")).toHaveTextContent("因「员工表」已删除而失效");
  });

  it("badges a shared row with the alias-to-entry sentence on the tooltip (issue #1597)", async () => {
    // The origin badge is the hardcoded "S" monogram pill after the label
    // (locale-neutral literal, no i18n key); the short 共享数据集 label rides
    // the tooltip AND the button's aria-describedby carrier (the #1062
    // one-source pattern), so the keyboard path and the hover path can never
    // drift apart. The aliased
    // fixture shape renders the same short label -- the alias cross-reference
    // retired with the letter swap (the full origin lives on the detail face).
    const aliased = {
      ...mockDataset,
      reference_name: "people_2",
      display_name: "员工表",
      provenance: "shared" as const,
      shared_entry_name: "people",
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[aliased]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const badge = screen.getByText("S").closest(".provenance-badge")!;
    // Plain, non-interactive span: no aria-label of its own -- the sentence
    // rides the select button's aria-describedby carrier (#1062).
    expect(badge).not.toHaveAttribute("aria-label");
    expect(badge).not.toHaveAttribute("tabindex");
    const carrier = screen.getByText("共享数据集", { selector: ".sr-only" });
    expect(carrier.id).toBe("people_2-origin-desc");
    expect(badge.closest("li")!.querySelector("button")!).toHaveAttribute(
      "aria-describedby",
      "people_2-origin-desc",
    );
    fireEvent.pointerMove(badge);
    expect(await screen.findByRole("tooltip")).toHaveTextContent("共享数据集");
  });

  it("badges a same-name shared row with the plain sentence (issue #1597)", async () => {
    // The alias-equals-entry arm (the common no-collision attach): the
    // tooltip and the described-by carrier carry the plain shared sentence
    // -- no alias cross-reference arm to render.
    const sameName = {
      ...mockDataset,
      reference_name: "people",
      display_name: "员工表",
      provenance: "shared" as const,
      shared_entry_name: "people",
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[sameName]}
        activeName="people"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const badge = screen.getByText("S").closest(".provenance-badge")!;
    const carrier = screen.getByText("共享数据集", { selector: ".sr-only" });
    expect(carrier.id).toBe("people-origin-desc");
    expect(badge.closest("li")!.querySelector("button")!).toHaveAttribute(
      "aria-describedby",
      "people-origin-desc",
    );
    fireEvent.pointerMove(badge);
    expect(await screen.findByRole("tooltip")).toHaveTextContent("共享数据集");
  });

  it("badges a materialized row and leaves an uploaded row quiet (issue #1597)", () => {
    // The three origins diverge: a materialized result carries the "M"
    // monogram pill (its sentence needs no cross-reference), an uploaded
    // source renders no badge at all -- the quiet default.
    const materialized = {
      ...mockDataset,
      reference_name: "result_1",
      display_name: "count",
      provenance: "materialized" as const,
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[materialized, mockDataset]}
        activeName="people"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    expect(screen.getByText("M")).toBeInTheDocument();
    expect(screen.queryByText("S")).toBeNull();
  });

  it("renders the row-count plural 'one' branch via the en defaultMessage (ADR-0052)", () => {
    // The zh-CN catalog collapses workingSet.rowCount to "{count} 行", so the
    // en {count, plural, ...} branches are reachable only via defaultMessage.
    // An empty English provider (the renderSettings pattern) routes FormattedMessage
    // to the canonical defaultMessage so the plural stays covered. The negative
    // assertion guards against a one/other swap or a stray "rows" in the one arm.
    // The TooltipProvider rides along (renderI18n carries it; this bare-en
    // render must hand-wrap -- the list's tooltips (#865) require it).
    render(
      <IntlProvider locale="en" messages={{}} onError={() => {}}>
        <TooltipProvider>
          <WorkingSetList
            sessionId="s1"
            datasets={[{ ...mockDataset, row_count: 1 }]}
            activeName={null}
            selectedName={null}
            onSelect={() => {}}
            onRename={() => {}}
          />
        </TooltipProvider>
      </IntlProvider>,
    );
    expect(screen.getByRole("button", { name: /1 row/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /1 rows/ })).not.toBeInTheDocument();
  });

  it("renders the row-count plural 'other' branch via the en defaultMessage (ADR-0052)", () => {
    render(
      <IntlProvider locale="en" messages={{}} onError={() => {}}>
        <TooltipProvider>
          <WorkingSetList
            sessionId="s1"
            datasets={[{ ...mockDataset, row_count: 5 }]}
            activeName={null}
            selectedName={null}
            onSelect={() => {}}
            onRename={() => {}}
          />
        </TooltipProvider>
      </IntlProvider>,
    );
    expect(screen.getByRole("button", { name: /5 rows/ })).toBeInTheDocument();
  });

  it("renders the stale chip copy via the en defaultMessage (issue #1062)", async () => {
    // The zh-CN catalog collapses workingSet.staleRow / .hint to 已失效 /
    // 因…, so the en defaultMessage fallback had no anchor: a stray edit to
    // either defaultMessage stayed green behind the zh hits. The empty
    // English provider (the rowCount plural precedent above) routes both
    // keys to the canonical copy -- chip label and causal sentence alike
    // (the described-by carrier shares the hint's formatted output).
    render(
      <IntlProvider locale="en" messages={{}} onError={() => {}}>
        <TooltipProvider>
          <WorkingSetList
            sessionId="s1"
            datasets={[staleDataset("Deleted")]}
            activeName={null}
            selectedName={null}
            onSelect={() => {}}
            onRename={() => {}}
          />
        </TooltipProvider>
      </IntlProvider>,
    );
    expect(screen.getByText("Stale")).toBeInTheDocument();
    const chip = screen.getByText("Stale").closest(".stale-badge")!;
    expect(chip).not.toHaveAttribute("aria-label");
    fireEvent.pointerMove(chip);
    expect(await screen.findByRole("tooltip")).toHaveTextContent(
      "Invalidated because people was deleted",
    );
  });

  it("renders the stale tooltip verb for a Replaced anchor (issue #41 AC4, #865)", async () => {
    // Pins the Replaced arm of the workingSet.staleRow.hint ICU select (the
    // Deleted arm is covered above) so a regression that drops the arm renders
    // an incomplete tooltip; mirrors the ResultView stale-verb coverage in the
    // Thread suite.
    const stale: DatasetDescriptor = {
      ...mockDataset,
      reference_name: "result_1",
      display_name: "count",
      stale: {
        reference_name: "people",
        display_name: "员工表",
        reason: "Replaced" as const,
      },
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[stale]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const chip = screen.getByText("已失效").closest(".stale-badge")!;
    fireEvent.pointerMove(chip);
    expect(await screen.findByRole("tooltip")).toHaveTextContent("因「员工表」已更新而失效");
  });

  it("carries the stale sentence through the row button's aria-describedby (issue #1062)", async () => {
    // #1062: hover was the only path to the causal sentence -- a span chip
    // neither tabs nor announces. The sentence now rides the row's select
    // button as its aria-describedby (an sr-only carrier span at the ROW
    // level, a button sibling so it never joins the button's accessible
    // name): focus lands on the button and the AT reads the description.
    // The badge itself stays a plain, non-interactive span -- a tabIndex
    // inside the button would be an invalid interactive descendant.
    // The neighboring stale fixtures carry a zh display name so the causal
    // sentence reads fully in zh.
    const stale: DatasetDescriptor = {
      ...staleDataset("Deleted"),
      stale: { reference_name: "people", display_name: "员工表", reason: "Deleted" },
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[stale]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const chip = screen.getByText("已失效").closest(".stale-badge")!;
    expect(chip).not.toHaveAttribute("tabindex");
    expect(chip).not.toHaveAttribute("aria-label");
    expect(chip).not.toHaveAttribute("title");
    const row = chip.closest("li")!;
    const button = row.querySelector("button")!;
    expect(button).toHaveAttribute("aria-describedby", "people-stale-desc");
    const carrier = row.querySelector("#people-stale-desc")!;
    expect(carrier).toHaveTextContent("因「员工表」已删除而失效");
    // The pointer path still opens the tooltip through the controlled slot.
    fireEvent.pointerMove(chip);
    expect(await screen.findByRole("tooltip")).toHaveTextContent("因「员工表」已删除而失效");
  });

  it("joins both carrier ids on the button when origin and stale coexist (issue #1062)", () => {
    // The common stale case is a materialized result (the rerun path), so a
    // row often carries BOTH sentences: the origin carrier and the stale
    // carrier ride the select button's aria-describedby together -- two
    // whitespace-free ids joined by one space, origin first (the
    // originDescIds build order), each carrier span a row-level sibling
    // after the label-tail wrapper.
    const row: WorkingSetRow = {
      ...mockDataset,
      reference_name: "result_1",
      display_name: "result_1",
      provenance: "materialized",
      stale: { reference_name: "people", display_name: "员工表", reason: "Deleted" },
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[row]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    // The action buttons' aria-labels embed the dataset name too, so the
    // row-scoped first button (the select button) is the safe query here.
    const button = screen.getByText("result_1").closest("li")!.querySelector("button")!;
    expect(button).toHaveAttribute(
      "aria-describedby",
      "result_1-origin-desc result_1-stale-desc",
    );
    const li = button.closest("li")!;
    // The wrapper plus the two sr-only carriers: the combined row's shape.
    expect(li.children).toHaveLength(3);
    expect(li.querySelector("#result_1-origin-desc")).toHaveTextContent("物化结果");
    expect(li.querySelector("#result_1-stale-desc")).toHaveTextContent(
      "因「员工表」已删除而失效",
    );
  });

  it("yields a held hint to the chip's hover open -- opens take the slot (rowHints sequence 1, issue #1062)", async () => {
    // The chip's pointer open takes the mutex slot from a pointer-opened
    // hint without an explicit close (reduceTip: opens take the slot), so
    // the two tooltips never coexist on one row. (The chip's focus leg
    // retired with the non-interactive badge -- the keyboard path is the
    // row button's aria-describedby carrier now, which opens no tooltip.)
    const stale: DatasetDescriptor = {
      ...staleDataset("Deleted"),
      stale: { reference_name: "people", display_name: "员工表", reason: "Deleted" },
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[stale]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const rename = screen.getByRole("button", { name: /重命名/ });
    fireEvent.pointerEnter(rename, { pointerType: "mouse" });
    expect(await screen.findByRole("tooltip")).toHaveTextContent("重命名");
    fireEvent.pointerMove(screen.getByText("已失效").closest(".stale-badge")!);
    // The chip's open rides Radix's delayed-open timer (setTimeout even at
    // delayDuration 0), and the rename tooltip still matches role=tooltip
    // during that window -- waitFor the TEXT, not the role.
    await waitFor(() =>
      expect(screen.getByRole("tooltip")).toHaveTextContent("因「员工表」已删除而失效"),
    );
    expect(screen.getAllByRole("tooltip")).toHaveLength(1);
  });

  it("opens a row hint on keyboard focus of an action button (rowHints sequence 3, issue #1062)", async () => {
    // The hints' focus-open path (onFocus -> focusOpen, :focus-visible
    // gated) landed with #1073 but had no component-level pin. jsdom cannot
    // emulate the keyboard-modality heuristic, so the selector engine is
    // stubbed for :focus-visible only: the pure layer stubs the whole
    // target (rowHints.test's focusVisibleTarget); here the real DOM button
    // drives the wiring, so only the selector's answer is faked.
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const rename = screen.getByRole("button", { name: /重命名/ });
    const nativeMatches = HTMLElement.prototype.matches;
    const matches = vi
      .spyOn(HTMLElement.prototype, "matches")
      .mockImplementation(function (this: HTMLElement, selector: string) {
        if (selector === ":focus-visible") return this.dataset.keyboardFocus === "true";
        return nativeMatches.call(this, selector);
      });
    try {
      rename.dataset.keyboardFocus = "true";
      fireEvent.focus(rename);
      expect(await screen.findByRole("tooltip")).toHaveTextContent("重命名");
    } finally {
      matches.mockRestore();
    }
  });

  it("exhausts every StaleReason variant in the workingSet.staleRow.hint select (ADR-0041)", () => {
    // Compile-time guard: the workingSet.staleRow.hint ICU {reason, select}
    // must name every StaleReason variant as an arm. Adding a variant without
    // extending this map fails tsc (mirrors Thread.tsx staleChipVerb's
    // never-guard), so the select's `other` arm stays unreachable instead of
    // silently masking a new case.
    const arms: Record<StaleReason, true> = {
      Deleted: true,
      Replaced: true,
      Discarded: true,
    };
    expect(Object.keys(arms).sort()).toEqual(["Deleted", "Discarded", "Replaced"]);
  });

  // --- Row layout (issue #790): each dataset renders as ONE horizontal row --
  // the select button plus the rename/replace/delete icon actions. The
  // actions ride an absolutely-positioned pill that floats over the label's
  // tail instead of reserving flow width. Icons follow the #774 hit-area
  // spec; their visibility form is the #865 hover-reveal (retiring the
  // #790/#251 weak-show).

  it("lays each dataset out as one flex row with the three icon actions in an overlay pill (issue #790)", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName="people"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
      />,
    );
    // The select button flexes to fill the row; the icon actions float above
    // its tail instead of sitting beside it in flow.
    const select = screen.getByRole("button", { name: /^people/ });
    const selectClasses = select.className.split(/\s+/);
    expect(selectClasses).toContain("flex-1");
    expect(selectClasses).toContain("min-w-0");
    // All four controls share one row <li>: the li is the flex container,
    // while the label-tail wrapper inside it owns the overlay pill's
    // positioning anchor.
    const row = select.closest("li")!;
    expect(row.querySelectorAll("button")).toHaveLength(4);
    const rowClasses = row.className.split(/\s+/);
    expect(rowClasses).toContain("flex");
    expect(rowClasses).toContain("relative");
  });

  it("renders lucide glyphs on 28px hit areas, retiring the text-character buttons (issue #790, #774 spec)", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
      />,
    );
    for (const name of [/重命名/, /换源/, /删除/]) {
      const action = screen.getByRole("button", { name });
      // 28px hit area (h-7 w-7) wrapping a decorative 14px lucide glyph
      // (h-3.5 w-3.5); the accessible name stays on the button's aria-label.
      const hitClasses = action.className.split(/\s+/);
      expect(hitClasses).toContain("h-7");
      expect(hitClasses).toContain("w-7");
      const glyph = action.querySelector("svg");
      expect(glyph).not.toBeNull();
      // svg.className is SVGAnimatedString, not a plain string -- read the
      // attribute instead.
      const glyphClasses = glyph!.getAttribute("class")!.split(/\s+/);
      expect(glyphClasses).toContain("h-3.5");
      expect(glyphClasses).toContain("w-3.5");
    }
    // The pre-#790 text-character glyphs are gone.
    expect(screen.queryByText("✎")).not.toBeInTheDocument();
    expect(screen.queryByText("↻")).not.toBeInTheDocument();
    expect(screen.queryByText("✕")).not.toBeInTheDocument();
  });

  it("hover-reveals the action pill: hidden and unhoverable until row hover / focus-visible (issue #865)", () => {
    // #865 retires the #790/#251 weak-visibility convention (opacity-60
    // always on) for the working-set rows: an un-hovered row reads as plain
    // data, with the action pill at opacity-0 + pointer-events-none. Row
    // hover and keyboard focus (any tabbed-into action, via the container's
    // has-[:focus-visible]) restore both display and hit area on the
    // CONTAINER -- the pill owns the visibility form now that it floats over
    // the label, since a button-level focus-visible class cannot light a
    // parent; focus-visible rather than focus-within keeps the dialog-close
    // programmatic focus restore from glowing the pill forever; `invisible`
    // stays rejected (it would drop the buttons from the a11y tree), and the
    // tab order / aria-labels are untouched.
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const rename = screen.getByRole("button", { name: /重命名/ });
    // Radix Tooltip renders no DOM wrapper, so the buttons' direct div parent
    // is the overlay pill.
    const pill = rename.closest("div")!;
    const classes = pill.className.split(/\s+/);
    expect(classes).toContain("absolute");
    // The pill anchors to the label-tail wrapper's trailing edge: right-1 +
    // z-10 float it over the row-count zone, whose small fades under the
    // revealed pill (see the DOM-order pin in the stale-chip layout test).
    expect(classes).toContain("right-1");
    expect(classes).toContain("z-10");
    // The pill carries no ground: the hover band underneath (the li's
    // transit tint) shows straight through, so the strip reads as part of
    // the row -- a translucent pill would double-tint the band, an opaque
    // one can never match an alpha band.
    expect(classes).not.toContain("bg-transit");
    expect(classes).not.toContain("bg-card");
    expect(classes).not.toContain("shadow-md");
    expect(classes).toContain("opacity-0");
    expect(classes).toContain("pointer-events-none");
    expect(classes).toContain("group-hover:opacity-100");
    expect(classes).toContain("group-hover:pointer-events-auto");
    expect(classes).toContain("has-[:focus-visible]:opacity-100");
    expect(classes).toContain("has-[:focus-visible]:pointer-events-auto");
    expect(classes).not.toContain("opacity-60");
    // The buttons themselves carry no visibility form -- the pill owns it.
    expect(rename.className.split(/\s+/)).not.toContain("opacity-0");
    // The row <li> carries the group hook the hover restore keys off.
    expect(rename.closest("li")!.className.split(/\s+/)).toContain("group");
  });

  it("tints the whole row on hover -- the li carries the band, switching instantly", () => {
    // The hover tint lives on the row <li>, not on the select button: the
    // pointer anywhere on the row (the floating action pill included) must
    // light the same full-height band, and the pill's accent ground merges
    // into it. The switch is intentionally NOT transitioned -- per-row 150ms
    // fades cross-fade two bands on every row-to-row crossing, which reads
    // as the strip flashing on a downward sweep.
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const select = screen.getByRole("button", { name: /^people/ });
    const rowClasses = select.closest("li")!.className.split(/\s+/);
    expect(rowClasses).toContain("hover:bg-accent");
    // bg-clip-content keeps a py-gutter between adjacent rows' bands (padding
    // carries the gap, not margin -- a margin gap is a hover dead zone).
    expect(rowClasses).toContain("bg-clip-content");
    expect(rowClasses).not.toContain("transition-colors");
    expect(rowClasses).toContain("rounded-md");
    expect(select.className.split(/\s+/)).not.toContain("hover:bg-accent");
  });

  it("rests the icon glyphs muted, highlights the hot icon, and stays clear of per-site cursor classes", () => {
    // The icon strip reads like the reference session list: each glyph rests
    // muted on the pill's transit ground and the hovered / keyboard-focused
    // icon highlights to foreground -- color alone marks the hot icon (a
    // background tint would be invisible on the pill's own transit). The hand
    // comes from the app.css base rule (button:not(:disabled)), so no row
    // button carries a per-site cursor class -- the not.toContain pins that
    // no scattered cursor-pointer patch creeps back in.
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
      />,
    );
    for (const name of [/重命名/, /换源/, /删除/]) {
      const classes = screen.getByRole("button", { name }).className.split(/\s+/);
      expect(classes).toContain("text-muted-foreground");
      expect(classes).toContain("hover:text-foreground");
      expect(classes).toContain("focus-visible:text-foreground");
      expect(classes).toContain("transition-colors");
      // The loading state signals on both channels, like every other action
      // surface: the progress cursor + the disabled dim (the pill container
      // owns visibility, so the dim only marks the one hovered row).
      expect(classes).toContain("disabled:cursor-progress");
      expect(classes).toContain("disabled:opacity-50");
      expect(classes).not.toContain("cursor-pointer");
      // Pin the arrow channel too: restoring the pre-#1434 icon-strip posture
      // would be a per-site cursor-default class, so absence is pinned both
      // ways (the base rule is the hand, not any local class).
      expect(classes).not.toContain("cursor-default");
      expect(classes).not.toContain("hover:bg-accent");
    }
    // The select button takes the same base hand as the strip -- its click
    // is the row's selection. The label's truncation-recovery affordance is
    // the OS-native title, which never touches the cursor, so the whole
    // button body is one continuous hand either side of the pill edge.
    const select = screen.getByRole("button", { name: /^people/ });
    expect(select.className.split(/\s+/)).not.toContain("cursor-pointer");
    expect(select.className.split(/\s+/)).not.toContain("cursor-default");
  });

  it("truncates the label but not the row-count note; the full name rides the native title (issue #790)", () => {
    const long: DatasetDescriptor = {
      ...mockDataset,
      display_name: "a-very-long-dataset-display-label",
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[long]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const select = screen.getByRole("button", { name: /^a-very-long/ });
    // The untruncated display name rides the OS-native title on the label
    // span: truncation recovery with no Radix machinery -- no mutex slot, no
    // open/close handlers, and no cursor interference (a native title never
    // touches the cursor, which the button's hand ruling depends on; the
    // action hints keep their Radix tooltips -- #865 rejected native chrome
    // for those, the name only surfaces its own text).
    expect(select.querySelector("span")).toHaveAttribute(
      "title",
      "a-very-long-dataset-display-label",
    );
    expect(select).not.toHaveAttribute("title");
    // Negative anchor: the span's pointer-enter must not light any Radix
    // tooltip -- the name's affordance is the OS title alone, so re-wrapping
    // the span in a Tooltip (the retired shape) fails here.
    fireEvent.pointerEnter(select.querySelector("span")!, { pointerType: "mouse" });
    expect(screen.queryByRole("tooltip")).toBeNull();
    // Truncation lives on the label span so the trailing row-count note stays
    // visible (shrink-0, never the elided part) at any column width.
    const label = select.querySelector(".truncate");
    expect(label).toHaveTextContent("a-very-long-dataset-display-label");
    const note = select.querySelector("small");
    expect(note!.className.split(/\s+/)).toContain("shrink-0");
  });

  it("keeps the native titles off the row controls; the action hints ride Radix tooltips (issue #865)", async () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
      />,
    );
    // All four row control BUTTONS stay free of the OS-native title (its
    // chrome follows the OS, not the theme tokens) -- their affordances ride
    // the theme-following Radix tooltips. The label span's title above is
    // the one deliberate native exception: the name's truncation recovery
    // went native with the hand-cursor ruling.
    for (const name of [/^people/, /重命名/, /换源/, /删除/]) {
      expect(screen.getByRole("button", { name })).not.toHaveAttribute("title");
    }
    // The hint copy moves into the theme-following Radix tooltip -- wire check
    // on the rename action (its siblings share the same wiring). The icon
    // hints open on our own pointer-ENTER handlers; the stale chip's tooltip
    // is controlled too but opens through Radix's pointer-move path (the
    // delayed open bridges through onOpenChange).
    // jsdom fires pointer events with an empty pointerType; the real mouse
    // carries "mouse", which the touch guard requires.
    fireEvent.pointerEnter(screen.getByRole("button", { name: /重命名/ }), {
      pointerType: "mouse",
    });
    expect(await screen.findByRole("tooltip")).toHaveTextContent("重命名");
  });

  // The mutex's transfer rules (opens take the slot, closes are keyed) are
  // pinned at the pure layer in rowHints.test. The retired #865 guard arm
  // ("an open action hint owns the slot against a direct non-hint open")
  // and the ghost-key shape a rejection branch would wedge are absorbed by
  // the opens-take-the-slot rule there (issue #1073 moved the protocol's
  // authority into that module).

  it("renders the stale chip inline inside the select button, retiring the wrapped second line (issue #790, #793)", () => {
    const stale: DatasetDescriptor = {
      ...mockDataset,
      stale: {
        reference_name: "people",
        display_name: "员工表",
        reason: "Deleted" as const,
      },
    };
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[stale]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
      />,
    );
    // jsdom has no layout engine, so the guard pins the DOM order and the
    // class contract the single-line layout depends on: the label-tail
    // wrapper (select button + the overlay pill with the icon actions
    // anchored inside it) is the row's only flow child, and the row's info
    // group (origin badge / stale chip / row count) rides INSIDE the select
    // button after the label -- the count is the group's last member and the
    // pill's cover target, so it fades under the same two reveal conditions
    // the pill has (row hover / focus inside the pill; the session sidebar's
    // actions-over-timestamp posture). The #790 shape (basis-full badge
    // wrapping onto its own line via flex-wrap) stays retired -- the chips
    // are shrink-0 inline peers that never compress, so the row stays one
    // flex line.
    const row = screen.getByRole("button", { name: /^people/ }).closest("li")!;
    const rowClasses = row.className.split(/\s+/);
    expect(rowClasses).toContain("flex");
    expect(rowClasses).not.toContain("flex-wrap");
    const children = [...row.children];
    // Two flow children: the wrapper, plus the #1062 sr-only sentence
    // carrier (a deliberate row SIBLING of the button -- see the stale
    // described-by test).
    expect(children).toHaveLength(2);
    expect(children[1].className.split(/\s+/)).toContain("sr-only");
    const wrapper = children[0];
    expect(wrapper.tagName).toBe("DIV");
    expect(wrapper.className.split(/\s+/)).toContain("flex-1");
    const button = wrapper.querySelector("button")!;
    const pill = wrapper.children[wrapper.children.length - 1];
    expect(pill.tagName).toBe("DIV");
    // The pill's hook class is what the count's has() hide leg scopes to.
    expect(pill.className.split(/\s+/)).toContain("working-set-row-actions");
    // This fixture carries no provenance (the manifest-face shape), so the
    // action matrix keeps its pre-#1712 set: rename + replace + delete.
    expect(pill.querySelectorAll("button")).toHaveLength(3);
    const badge = button.querySelector(".stale-badge")!;
    const badgeClasses = badge.className.split(/\s+/);
    expect(badgeClasses).toContain("shrink-0");
    expect(badgeClasses).not.toContain("basis-full");
    const count = button.querySelector("small")!;
    const countClasses = count.className.split(/\s+/);
    expect(countClasses).toContain("group-hover:opacity-0");
    expect(countClasses).toContain(
      "group-has-[.working-set-row-actions_:focus-visible]:opacity-0",
    );
    // The count owns the row tail alone (ml-auto) -- the pill's only cover
    // target on hover; the cover posture depends on this far-right pin.
    expect(countClasses).toContain("ml-auto");
    // The badge and the count both trail the label inside the button, count
    // last (the row's far right).
    const order = [...button.children];
    expect(order.indexOf(count)).toBeGreaterThan(order.indexOf(badge));
  });

  it("retires the ' · current table' suffix; the active fact rides the row icon's tint (issue #793)", () => {
    // AC2: active was stated three ways (row suffix + tab-row Targets badge +
    // row highlight). The suffix is deleted, the band moved to the selection,
    // and #1696 retired the header badge and then the label weight -- the
    // row icon's tint is the surface standing. The label pins to exactly the
    // display name so a
    // restored suffix fails in either locale: the zh catalog supplies the zh
    // word when the key exists, and the en defaultMessage covers the partial
    // revert where only the source hunk comes back and the catalog keys stay
    // deleted.
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName="people"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    const select = screen.getByRole("button", { name: /^people/ });
    expect(select.querySelector(".truncate")).toHaveTextContent(/^people$/);
    // No selection here, so no band: active alone carries NO accent -- the
    // in-list active fact is the leading icon's teal (+ the li's .active
    // hook); the band is the selection's.
    const rowClasses = select.closest("li")!.className.split(/\s+/);
    expect(rowClasses).toContain("active");
    expect(rowClasses).not.toContain("bg-accent");
    const classes = select.className.split(/\s+/);
    expect(classes).not.toContain("font-semibold");
    expect(classes).not.toContain("bg-accent");
  });

  it("tints the active row's leading icon and carries aria-current; inactive rows stay muted (#1696)", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[
          mockDataset,
          { ...mockDataset, reference_name: "result_1", display_name: "derivative" },
        ]}
        activeName="people"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    // The active row's leading table icon carries the teal; the inactive
    // row's stays muted. The button's aria-current is the assistive-tech
    // half of the same active fact.
    const active = screen.getByRole("button", { name: /^people/ });
    expect(active.querySelector("svg")).toHaveClass("text-primary");
    expect(active).toHaveAttribute("aria-current", "true");
    const inactive = screen.getByRole("button", { name: /^derivative/ });
    expect(inactive.querySelector("svg")).toHaveClass("text-muted-foreground");
    expect(inactive).not.toHaveAttribute("aria-current");
  });
});

// The row context menu (#1570, ADR-0149): right-click opens the row's
// management actions (rename / replace / delete) with the TARGET captured at
// open -- the menu acts on the right-clicked row while the selection (and the
// detail pane that follows it) stays untouched.
describe("WorkingSetList context menu", () => {
  // Spies must not leak between tests; the delete dialog's impact preview
  // needs the same empty seed as the main suite above.
  afterEach(() => vi.restoreAllMocks());
  beforeEach(() => {
    vi.mocked(previewDeleteImpact).mockResolvedValue([]);
    vi.mocked(previewDiscardImpact).mockResolvedValue({
      downstream: [],
      next_active: null,
    });
  });

  const ordersDataset = { ...mockDataset, reference_name: "orders", display_name: "orders" };

  function rightClickRow(name: RegExp): void {
    fireEvent.contextMenu(screen.getByRole("button", { name }));
  }

  it("opens the three-action menu on right-click", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName="people"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
      />,
    );
    rightClickRow(/^people/);
    expect(screen.getByRole("menu")).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "重命名" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "换源" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "删除" })).toBeInTheDocument();
  });

  it("targets the right-clicked row regardless of the selection", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset, ordersDataset]}
        activeName="people"
        selectedName="people"
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    rightClickRow(/^orders/);
    fireEvent.click(screen.getByRole("menuitem", { name: "重命名" }));
    // The rename dialog carries the CAPTURED target's display name: the
    // menu opened on the orders row while people held the selection.
    expect(screen.getByDisplayValue("orders")).toBeInTheDocument();
  });

  it("leaves the selection untouched on right-click", () => {
    const onSelect = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset, ordersDataset]}
        activeName="people"
        selectedName="people"
        onSelect={onSelect}
        onRename={() => {}}
      />,
    );
    // Resolve the rows BEFORE opening the menu: while the modal menu is open
    // Radix aria-hides the outside tree, so post-open role queries miss.
    const pickedRow = screen.getByRole("button", { name: /^people/ }).closest("li")!;
    const rightClickedRow = screen.getByRole("button", { name: /^orders/ }).closest("li")!;
    rightClickRow(/^orders/);
    expect(onSelect).not.toHaveBeenCalled();
    // The selection band stays on the picked row.
    expect(pickedRow.className.split(/\s+/)).toContain("bg-accent");
    expect(rightClickedRow.className.split(/\s+/)).not.toContain("bg-accent");
  });

  it("routes delete through the confirm dialog chain", () => {
    const onDelete = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[ordersDataset]}
        activeName="orders"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onDelete={onDelete}
      />,
    );
    rightClickRow(/^orders/);
    fireEvent.click(screen.getByRole("menuitem", { name: "删除" }));
    expect(screen.getByRole("alertdialog")).toBeInTheDocument();
    // Nothing is deleted until the dialog confirms.
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("offers only the actions that have handlers", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName="people"
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    rightClickRow(/^people/);
    expect(screen.getByRole("menuitem", { name: "重命名" })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "换源" })).not.toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "删除" })).not.toBeInTheDocument();
  });

  it("disables the actions while an operation is in flight", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[mockDataset]}
        activeName="people"
        selectedName={null}
        loading
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
        onOpenDetails={() => {}}
      />,
    );
    rightClickRow(/^people/);
    for (const name of ["详情", "重命名", "换源", "删除"]) {
      expect(screen.getByRole("menuitem", { name })).toHaveAttribute("data-disabled");
    }
  });
});

describe("WorkingSetList action matrix (issue #1712)", () => {
  afterEach(() => vi.restoreAllMocks());
  beforeEach(() => {
    vi.mocked(previewDeleteImpact).mockResolvedValue([]);
    vi.mocked(previewDiscardImpact).mockResolvedValue({
      downstream: [],
      next_active: null,
    });
  });

  const materialized: WorkingSetRow = {
    ...mockDataset,
    reference_name: "result_1",
    display_name: "result_1",
    provenance: "materialized",
  };

  it("offers discard instead of replace/delete on a live materialized row", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[materialized]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
        onDiscard={() => {}}
      />,
    );
    expect(screen.getByRole("button", { name: "弃用 result_1" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "换源 result_1" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "删除 result_1" })).not.toBeInTheDocument();
  });

  it("leaves only rename on a stale materialized row", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[
          {
            ...materialized,
            stale: {
              reference_name: "result_1",
              display_name: "result_1",
              reason: "Deleted",
            },
          },
        ]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
        onDiscard={() => {}}
      />,
    );
    expect(screen.getByRole("button", { name: "重命名 result_1" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "弃用 result_1" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "换源 result_1" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "删除 result_1" })).not.toBeInTheDocument();
  });

  it("offers the details action on the pill and the context menu when onOpenDetails is passed", () => {
    const onOpenDetails = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[materialized]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onOpenDetails={onOpenDetails}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "打开 result_1 的详情" }));
    expect(onOpenDetails).toHaveBeenCalledWith("result_1");
    // The menu leg wires the same callback: pill + menu = two activations.
    fireEvent.contextMenu(screen.getByRole("button", { name: /^result_1/ }));
    fireEvent.click(screen.getByRole("menuitem", { name: "详情" }));
    expect(onOpenDetails).toHaveBeenCalledTimes(2);
  });

  it("omits the details action when onOpenDetails is absent", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[materialized]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
      />,
    );
    expect(screen.queryByRole("button", { name: /的详情/ })).not.toBeInTheDocument();
    fireEvent.contextMenu(screen.getByRole("button", { name: /^result_1/ }));
    expect(screen.queryByRole("menuitem", { name: "详情" })).not.toBeInTheDocument();
  });

  it.each(["directory_view", "shared"] as const)(
    "keeps delete but drops replace/discard on a live %s row",
    (provenance) => {
      renderList(
        <WorkingSetList
          sessionId="s1"
          datasets={[{ ...mockDataset, provenance }]}
          activeName={null}
          selectedName={null}
          onSelect={() => {}}
          onRename={() => {}}
          onReplace={() => {}}
          onDelete={() => {}}
          onDiscard={() => {}}
        />,
      );
      expect(screen.getByRole("button", { name: "删除 people" })).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "换源 people" })).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "弃用 people" })).not.toBeInTheDocument();
    },
  );

  it("opening discard shows the handoff target and confirms via onDiscard", async () => {
    vi.mocked(previewDiscardImpact).mockResolvedValue({
      downstream: [{ reference_name: "result_2", display_name: "销量汇总", conservative: false }],
      next_active: { reference_name: "result_0", display_name: "上一个结果", conservative: false },
    });
    const onDiscard = vi.fn();
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[materialized]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
        onDiscard={onDiscard}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "弃用 result_1" }));

    expect(screen.getByText("弃用「result_1」？")).toBeInTheDocument();
    expect(
      await screen.findByText("下一个问题将默认使用「上一个结果」。"),
    ).toBeInTheDocument();
    expect(screen.getByText("销量汇总")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "弃用" }));
    expect(onDiscard).toHaveBeenCalledWith("result_1");
  });

  it("the materialized context menu offers discard, never replace or delete", () => {
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[materialized]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
        onDiscard={() => {}}
      />,
    );
    fireEvent.contextMenu(screen.getByRole("button", { name: /^result_1/ }));
    expect(screen.getByRole("menuitem", { name: "弃用" })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "换源" })).not.toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "删除" })).not.toBeInTheDocument();
  });

  it("the stale materialized context menu offers rename only", () => {
    // Review #1714 Important 4: the pill test alone left the menu's three
    // action conditionals unpinned for the stale-materialized cell -- a stale
    // result row must offer rename and nothing else.
    renderList(
      <WorkingSetList
        sessionId="s1"
        datasets={[
          {
            ...materialized,
            stale: {
              reference_name: "result_1",
              display_name: "result_1",
              reason: "Deleted",
            },
          },
        ]}
        activeName={null}
        selectedName={null}
        onSelect={() => {}}
        onRename={() => {}}
        onReplace={() => {}}
        onDelete={() => {}}
        onDiscard={() => {}}
      />,
    );
    fireEvent.contextMenu(screen.getByRole("button", { name: /^result_1/ }));
    expect(screen.getByRole("menuitem", { name: "重命名" })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "弃用" })).not.toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "换源" })).not.toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "删除" })).not.toBeInTheDocument();
  });
});
