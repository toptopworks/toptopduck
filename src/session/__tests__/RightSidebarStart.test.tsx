import { describe, expect, it, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { RightSidebarStart } from "../RightSidebarStart";
import type { RecentResult } from "../workspace";
import type { WorkingSetRow } from "../../types/dataset";
import { mockDataset } from "../../components/dataset/__tests__/helpers";
import { withIntl } from "../../components/common/__tests__/helpers";

// The start tab's index contract (ADR-0155, calibrated by #1689): the
// recent-results rows open (or focus) the row's result instance tab via
// openResultTab, the dataset rows are WorkingSetList rows verbatim --
// openDatasetTab on the select button, the management pill / context menu
// riding onRename / onReplace / onDelete -- each section caps at
// START_SECTION_LIMIT rows behind a view-more toggle, the section titles
// count the whole index, and a row already open as a tab stays indexed.
// The composition (the pane-hosted seam, the active-delete dialog) is
// pinned at the pane layer (SessionPane.test.tsx's instance-strip pins);
// this file pins the index's own face.

vi.mock("../../components/dataset/pickDataFiles", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../components/dataset/pickDataFiles")>();
  return { ...actual, pickDataFiles: vi.fn(), pickDataDirectory: vi.fn() };
});

const RESULTS: RecentResult[] = [
  { referenceName: "result_2", question: "q:result_2" },
  { referenceName: "result_1", question: "q:result_1" },
];

const ORDERS: WorkingSetRow = {
  ...mockDataset,
  reference_name: "orders",
  display_name: "orders",
  row_count: 9,
  provenance: "materialized",
};

// An ascending working set with distinct display names (the row's
// accessible name leads with the display name, so /^ds_N/ addresses one
// row unambiguously).
function rowSet(prefix: string, count: number): WorkingSetRow[] {
  return Array.from({ length: count }, (_, i) => ({
    ...mockDataset,
    reference_name: `${prefix}_${i + 1}`,
    display_name: `${prefix}_${i + 1}`,
    provenance: "materialized",
  }));
}

function renderStart(overrides: Partial<Parameters<typeof RightSidebarStart>[0]> = {}) {
  const openResultTab = vi.fn();
  const openDatasetTab = vi.fn();
  const onRename = vi.fn();
  const onReplace = vi.fn();
  const onDelete = vi.fn();
  const onDiscard = vi.fn();
  const onAddFiles = vi.fn();
  const onAddDirectory = vi.fn();
  const view = render(
    withIntl(
      <RightSidebarStart
        sessionId="sid-start"
        recentResults={RESULTS}
        datasets={[ORDERS]}
        activeName={null}
        openResultTab={openResultTab}
        openDatasetTab={openDatasetTab}
        onRename={onRename}
        onReplace={onReplace}
        onDelete={onDelete}
        onDiscard={onDiscard}
        onAddFiles={onAddFiles}
        onAddDirectory={onAddDirectory}
        {...overrides}
      />,
    ),
  );
  return {
    openResultTab,
    openDatasetTab,
    onRename,
    onReplace,
    onDelete,
    onAddFiles,
    onAddDirectory,
    ...view,
  };
}

beforeEach(() => {
  vi.clearAllMocks();
});

describe("RightSidebarStart", () => {
  it("indexes recent results newest-first with question label + reference meta", () => {
    renderStart();
    const rows = screen.getAllByRole("button").filter((b) => b.textContent?.includes("q:result"));
    expect(rows.map((r) => r.textContent)).toEqual([
      expect.stringContaining("q:result_2"),
      expect.stringContaining("q:result_1"),
    ]);
    expect(screen.getByText("result_2")).toBeInTheDocument();
    expect(screen.getByText("result_1")).toBeInTheDocument();
  });

  it("walks openResultTab with the row's reference name", () => {
    const { openResultTab } = renderStart();
    fireEvent.click(screen.getByText("q:result_1").closest("button")!);
    expect(openResultTab).toHaveBeenCalledWith("result_1");
  });

  it("indexes dataset rows with name + row count + provenance, click opens the dataset's tab", () => {
    const { openDatasetTab } = renderStart();
    expect(screen.getByText("orders")).toBeInTheDocument();
    expect(screen.getByText("9 行")).toBeInTheDocument();
    // The shared one-mapping's letter badge, with its sr-only label carrier.
    expect(screen.getByText("M", { selector: ".provenance-badge" })).toBeInTheDocument();
    expect(screen.getByText("物化结果", { selector: ".sr-only" })).toBeInTheDocument();
    // The management pill rides the row. A materialized result offers rename +
    // discard, never replace or delete (issue #1712).
    expect(screen.getByRole("button", { name: "重命名 orders" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "弃用 orders" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "换源 orders" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "删除 orders" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /^orders/ }));
    expect(openDatasetTab).toHaveBeenCalledWith("orders");
  });

  it("renders the sr-only provenance carrier for a shared row too", () => {
    renderStart({
      datasets: [{ ...ORDERS, reference_name: "s1", display_name: "s1", provenance: "shared" }],
    });
    expect(screen.getByText("S", { selector: ".provenance-badge" })).toBeInTheDocument();
    expect(screen.getByText("共享数据集", { selector: ".sr-only" })).toBeInTheDocument();
  });

  it("caps each section at START_SECTION_LIMIT rows behind a view-more toggle; titles count the whole index", () => {
    renderStart({
      recentResults: Array.from({ length: 10 }, (_, i) => ({
        referenceName: `result_${i + 1}`,
        question: `q:result_${i + 1}`,
      })).reverse(),
      datasets: rowSet("ds", 9),
    });
    // Section titles count the WHOLE index, not the shown slice.
    expect(screen.getByRole("region", { name: "最近结果（10）" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "工作集（9）" })).toBeInTheDocument();
    // START_SECTION_LIMIT rows per section; the tail rows stay folded
    // (ten newest-first results: the 8th shown is q:result_3, q:result_2/1
    // fold under the toggle).
    expect(screen.getByText("q:result_3")).toBeInTheDocument();
    expect(screen.queryByText("q:result_2")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^ds_8/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^ds_9/ })).not.toBeInTheDocument();

    // Each toggle names its folded count and expands to the full index; the
    // collapse leg (收起) stays reachable while expanded -- the toggle rides
    // the section overflowing the cap, not the hidden count.
    fireEvent.click(screen.getByRole("button", { name: "查看更多（2）" }));
    fireEvent.click(screen.getByRole("button", { name: "查看更多（1）" }));
    expect(screen.getByText("q:result_2")).toBeInTheDocument();
    expect(screen.getByText("q:result_1")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^ds_9/ })).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "收起" })).toHaveLength(2);

    // Collapse returns the cap on the toggled section; the other section
    // keeps its own expansion.
    fireEvent.click(screen.getAllByRole("button", { name: "收起" })[0]!);
    expect(screen.queryByText("q:result_2")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^ds_9/ })).toBeInTheDocument();
  });

  it("exempts the active row from the cap: beyond the window it takes the tail slot (#1696)", () => {
    // The active row is usually the newest result -- the deepest row in
    // insertion order -- so the tail cap would fold exactly the row the
    // teal icon marks. It takes the window's last slot instead; the
    // displaced row folds and the view-more arithmetic stays untouched.
    const first = renderStart({ datasets: rowSet("ds", 9), activeName: "ds_9" });
    expect(screen.getByRole("button", { name: /^ds_9/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^ds_8/ })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "查看更多（1）" })).toBeInTheDocument();
    first.unmount();

    // Within the cap the slice is the plain head.
    const second = renderStart({ datasets: rowSet("ds", 9), activeName: "ds_4" });
    expect(screen.getByRole("button", { name: /^ds_4/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^ds_8/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^ds_9/ })).not.toBeInTheDocument();
    second.unmount();

    // Expanded, the exemption stands down and the full list serves:
    // dropping the guard's collapsed-half would swap the expanded view
    // back to the truncated window and lose the displaced row mid-browse.
    renderStart({ datasets: rowSet("ds", 9), activeName: "ds_9" });
    fireEvent.click(screen.getByRole("button", { name: "查看更多（1）" }));
    expect(screen.getByRole("button", { name: /^ds_8/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^ds_9/ })).toBeInTheDocument();
  });

  // Radix dropdown opens on pointerdown (the #1595 posture).
  async function pickViaMenu(name: string): Promise<void> {
    const trigger = screen.getByRole("button", { name: "添加数据" });
    fireEvent.pointerDown(trigger);
    fireEvent.click(trigger);
    fireEvent.click(await screen.findByRole("menuitem", { name }));
  }

  it("collapses the working-set section to the unified add-data menu on an empty set (#1708)", async () => {
    const { onAddFiles, onAddDirectory } = renderStart({ datasets: [] });
    expect(screen.queryByText("orders")).not.toBeInTheDocument();
    const { pickDataFiles, pickDataDirectory } = await import(
      "../../components/dataset/pickDataFiles"
    );
    // The file leg rides the tracked ingestMany pipeline, unchanged.
    vi.mocked(pickDataFiles).mockResolvedValue(["/x/a.csv"]);
    await pickViaMenu("添加数据文件");
    await waitFor(() => expect(onAddFiles).toHaveBeenCalledWith(["/x/a.csv"]));
    // The directory leg forwards the picked root to the pane's verdict.
    vi.mocked(pickDataDirectory).mockResolvedValue("/x/sets");
    await pickViaMenu("添加数据目录");
    await waitFor(() => expect(onAddDirectory).toHaveBeenCalledWith("/x/sets"));
  });

  it("renders the all-empty face as the add-data card (issue #792 re-homed)", () => {
    renderStart({ recentResults: [], datasets: [] });
    expect(screen.getByText(/这里还什么都没有/)).toBeInTheDocument();
    // One menu trigger; both legs live behind it (#1708).
    expect(screen.getByRole("button", { name: "添加数据" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "添加数据文件" })).not.toBeInTheDocument();
    // No index sections at all.
    expect(screen.queryByText("q:result_2")).not.toBeInTheDocument();
  });

  it("renders the hover-revealed icon trigger on both title-row postures (#1708)", () => {
    // The populated and the partial-empty faces both take the icon branch:
    // the trigger carries no text content (only the plus glyph), unlike the
    // card's labeled button.
    const populated = renderStart();
    expect(screen.getByRole("button", { name: "添加数据" }).textContent).toBe("");
    populated.unmount();
    renderStart({ datasets: [] });
    expect(screen.getByRole("button", { name: "添加数据" }).textContent).toBe("");
  });

  it("offers the unified add-data menu on the non-empty working set (#1708)", async () => {
    const { onAddDirectory } = renderStart();
    expect(screen.getByRole("button", { name: "添加数据" })).toBeInTheDocument();
    const { pickDataDirectory } = await import("../../components/dataset/pickDataFiles");
    vi.mocked(pickDataDirectory).mockResolvedValue("/x/sets");
    await pickViaMenu("添加数据目录");
    await waitFor(() => expect(onAddDirectory).toHaveBeenCalledWith("/x/sets"));
  });

  it("disables the add-data trigger in all three postures while busy (ADR-0040)", () => {
    // All-empty face (the card).
    const empty = renderStart({ recentResults: [], datasets: [], busy: true });
    expect(screen.getByRole("button", { name: "添加数据" })).toBeDisabled();
    empty.unmount();
    // Partial-empty face (the title row).
    const partial = renderStart({ datasets: [], busy: true });
    expect(screen.getByRole("button", { name: "添加数据" })).toBeDisabled();
    partial.unmount();
    // Non-empty face (the working-set title row).
    renderStart({ busy: true });
    expect(screen.getByRole("button", { name: "添加数据" })).toBeDisabled();
  });
});
