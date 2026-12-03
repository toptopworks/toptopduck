import { describe, expect, it, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { RightSidebarStart } from "../RightSidebarStart";
import type { WorkingSetRow } from "../../types/dataset";
import { mockDataset } from "../../components/dataset/__tests__/helpers";
import { withIntl } from "../../components/common/__tests__/helpers";

// The start tab's index contract (ADR-0155, calibrated by #1689 and #1717):
// the index splits on provenance -- the results section indexes the
// materialized rows, the sources section indexes every other origin, so one
// reference never appears twice. Both sections reuse the working-set row
// component: a result row's click opens its result tab and the row's details
// action opens the dataset tab; a source row's click opens its dataset tab.
// Management actions ride the shared rowActions mapping (results: rename +
// discard; sources: rename + the source-removal set). Each section caps at
// START_SECTION_LIMIT rows behind a view-more toggle, the titles count the
// whole index independently, and the active result row is exempt from the
// results-section cap. The composition (the pane-hosted seam, the
// active-delete dialog) is pinned at the pane layer (SessionPane.test.tsx);
// this file pins the index's own face.

vi.mock("../../components/dataset/pickDataFiles", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../components/dataset/pickDataFiles")>();
  return { ...actual, pickDataFiles: vi.fn(), pickDataDirectory: vi.fn() };
});

function row(overrides: Partial<WorkingSetRow> & { reference_name: string }): WorkingSetRow {
  return { ...mockDataset, display_name: overrides.reference_name, ...overrides };
}

const resultRow = (n: number): WorkingSetRow =>
  row({ reference_name: `result_${n}`, provenance: "materialized" });
const UPLOAD = row({ reference_name: "orders", provenance: "uploaded" });
const SHARED = row({ reference_name: "shared_1", provenance: "shared" });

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
        datasets={[resultRow(1), resultRow(2)]}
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
    onDiscard,
    onAddFiles,
    onAddDirectory,
    ...view,
  };
}

beforeEach(() => {
  vi.clearAllMocks();
});

describe("RightSidebarStart", () => {
  it("splits the index by provenance: one reference appears in exactly one section", () => {
    renderStart({
      datasets: [resultRow(1), UPLOAD, resultRow(2), SHARED],
    });
    const results = screen.getByRole("region", { name: "结果（2）" });
    const sources = screen.getByRole("region", { name: "数据源（2）" });

    expect(within(results).getByRole("button", { name: /^result_1/ })).toBeInTheDocument();
    expect(within(results).getByRole("button", { name: /^result_2/ })).toBeInTheDocument();
    expect(within(results).queryByRole("button", { name: /^orders/ })).not.toBeInTheDocument();
    expect(within(results).queryByRole("button", { name: /^shared_1/ })).not.toBeInTheDocument();

    expect(within(sources).getByRole("button", { name: /^orders/ })).toBeInTheDocument();
    expect(within(sources).getByRole("button", { name: /^shared_1/ })).toBeInTheDocument();
    expect(within(sources).queryByRole("button", { name: /^result_/ })).not.toBeInTheDocument();
  });

  it("orders both sections newest-first (registration order reversed)", () => {
    renderStart({ datasets: [resultRow(1), resultRow(2), UPLOAD, SHARED] });
    const results = screen.getByRole("region", { name: "结果（2）" });
    const sources = screen.getByRole("region", { name: "数据源（2）" });

    const resultNames = within(results)
      .getAllByRole("button", { name: /^result_/ })
      .map((b) => b.textContent?.match(/^result_\d/)?.[0]);
    expect(resultNames).toEqual(["result_2", "result_1"]);

    const sourceNames = within(sources)
      .getAllByRole("button", { name: /^(orders|shared_1)/ })
      .map((b) => b.textContent?.match(/^(orders|shared_1)/)?.[0]);
    expect(sourceNames).toEqual(["shared_1", "orders"]);
  });

  it("opens the result tab from a result row click and the dataset tab from its details action", () => {
    const { openResultTab, openDatasetTab } = renderStart({ datasets: [resultRow(1), resultRow(2)] });
    fireEvent.click(screen.getByRole("button", { name: /^result_2/ }));
    expect(openResultTab).toHaveBeenCalledWith("result_2");
    expect(openDatasetTab).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "打开 result_2 的详情" }));
    expect(openDatasetTab).toHaveBeenCalledWith("result_2");
  });

  it("opens the dataset tab from a source row click and offers no details action there", () => {
    const { openResultTab, openDatasetTab } = renderStart({ datasets: [UPLOAD] });
    fireEvent.click(screen.getByRole("button", { name: /^orders/ }));
    expect(openDatasetTab).toHaveBeenCalledWith("orders");
    expect(openResultTab).not.toHaveBeenCalled();
    expect(screen.queryByRole("button", { name: "打开 orders 的详情" })).not.toBeInTheDocument();
  });

  it("keeps rename + discard on live results, rename on stale results", () => {
    renderStart({
      datasets: [
        resultRow(1),
        row({
          reference_name: "result_2",
          provenance: "materialized",
          stale: {
            reference_name: "orders",
            display_name: "orders",
            reason: "Deleted",
          },
        }),
      ],
    });
    expect(screen.getByRole("button", { name: "重命名 result_1" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "弃用 result_1" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "换源 result_1" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "删除 result_1" })).not.toBeInTheDocument();

    // The stale materialized row keeps the unconditional rename only.
    expect(screen.getByRole("button", { name: "重命名 result_2" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "弃用 result_2" })).not.toBeInTheDocument();
  });

  it("keeps rename + replace + delete on a source row", () => {
    renderStart({ datasets: [UPLOAD] });
    expect(screen.getByRole("button", { name: "重命名 orders" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "换源 orders" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "删除 orders" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "弃用 orders" })).not.toBeInTheDocument();
  });

  it("caps each section at START_SECTION_LIMIT behind its own view-more; titles count the whole index", () => {
    const results = Array.from({ length: 10 }, (_, i) => resultRow(i + 1));
    const sources = Array.from({ length: 9 }, (_, i) =>
      row({ reference_name: `ds_${i + 1}`, provenance: "uploaded" }),
    );
    renderStart({ datasets: [...results, ...sources] });

    expect(screen.getByRole("region", { name: "结果（10）" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "数据源（9）" })).toBeInTheDocument();
    // Newest-first: the 8th shown is result_3; result_2 / result_1 fold.
    // The sources section reverses too: ds_9 heads the window, ds_1 folds.
    expect(screen.getByRole("button", { name: /^result_3/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^result_2/ })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^ds_9/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^ds_1/ })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "查看更多（2）" }));
    fireEvent.click(screen.getByRole("button", { name: "查看更多（1）" }));
    // The row label span (the button's accessible name swallows the count
    // annotation, so anchor on the label's own text node).
    expect(screen.getByText("result_1", { selector: "span" })).toBeInTheDocument();
    expect(screen.getByText("ds_1", { selector: "span" })).toBeInTheDocument();
    expect(screen.getAllByRole("button", { name: "收起" })).toHaveLength(2);

    // The collapse leg returns the cap on the toggled section alone; the
    // other section keeps its own expansion.
    fireEvent.click(screen.getAllByRole("button", { name: "收起" })[0]!);
    expect(screen.queryByText("result_1", { selector: "span" })).not.toBeInTheDocument();
    expect(screen.getByText("ds_1", { selector: "span" })).toBeInTheDocument();
  });

  it("exempts the active result row from the results-section cap (#1696)", () => {
    // Nine results in registration order; the active row is the OLDEST
    // (result_1), which newest-first lands beyond the window -- it takes the
    // window's last slot, and the displaced row folds.
    const results = Array.from({ length: 9 }, (_, i) => resultRow(i + 1));
    const first = renderStart({ datasets: results, activeName: "result_1" });
    expect(screen.getByRole("button", { name: /^result_1/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^result_2/ })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "查看更多（1）" })).toBeInTheDocument();
    first.unmount();

    // Within the window the slice stays the plain head: the guard must NOT
    // rebuild it. A regression here duplicates the active row into the
    // window's last slot and displaces the folded-count row -- the #1712
    // discard handover makes a mid-window active a real state.
    const second = renderStart({ datasets: results, activeName: "result_4" });
    expect(screen.getAllByRole("button", { name: /^result_4/ })).toHaveLength(1);
    expect(screen.getByRole("button", { name: /^result_2/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^result_1/ })).not.toBeInTheDocument();
    second.unmount();

    // Expanded, the exemption stands down and the full list serves.
    renderStart({ datasets: results, activeName: "result_1" });
    fireEvent.click(screen.getByRole("button", { name: "查看更多（1）" }));
    expect(screen.getByRole("button", { name: /^result_1/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^result_2/ })).toBeInTheDocument();
  });

  it("renders the all-empty face as the add-data card", () => {
    renderStart({ datasets: [] });
    expect(screen.getByText(/这里还什么都没有/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "添加数据" })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: /结果/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("region", { name: /数据源/ })).not.toBeInTheDocument();
  });

  it("renders a title + add trigger for an empty sources section beside results", () => {
    renderStart({ datasets: [resultRow(1)] });
    expect(screen.getByRole("region", { name: "结果（1）" })).toBeInTheDocument();
    const sources = screen.getByRole("region", { name: "数据源（0）" });
    expect(within(sources).getByRole("button", { name: "添加数据" })).toBeInTheDocument();
  });

  it("hides the results section when no result is materialized", () => {
    renderStart({ datasets: [UPLOAD] });
    expect(screen.queryByRole("region", { name: /结果/ })).not.toBeInTheDocument();
    expect(screen.getByRole("region", { name: "数据源（1）" })).toBeInTheDocument();
  });

  // Radix dropdown opens on pointerdown (the #1595 posture).
  async function pickViaMenu(name: string): Promise<void> {
    const trigger = screen.getByRole("button", { name: "添加数据" });
    fireEvent.pointerDown(trigger);
    fireEvent.click(trigger);
    fireEvent.click(await screen.findByRole("menuitem", { name }));
  }

  it("collapses the sources section to the unified add-data menu on an empty set (#1708)", async () => {
    const { onAddFiles, onAddDirectory } = renderStart({ datasets: [] });
    const { pickDataFiles, pickDataDirectory } = await import(
      "../../components/dataset/pickDataFiles"
    );
    vi.mocked(pickDataFiles).mockResolvedValue(["/x/a.csv"]);
    await pickViaMenu("添加数据文件");
    await waitFor(() => expect(onAddFiles).toHaveBeenCalledWith(["/x/a.csv"]));
    vi.mocked(pickDataDirectory).mockResolvedValue("/x/sets");
    await pickViaMenu("添加数据目录");
    await waitFor(() => expect(onAddDirectory).toHaveBeenCalledWith("/x/sets"));
  });

  it("offers the unified add-data menu on the non-empty sources section (#1708)", async () => {
    const { onAddDirectory } = renderStart({ datasets: [UPLOAD] });
    const { pickDataDirectory } = await import("../../components/dataset/pickDataFiles");
    vi.mocked(pickDataDirectory).mockResolvedValue("/x/sets");
    await pickViaMenu("添加数据目录");
    await waitFor(() => expect(onAddDirectory).toHaveBeenCalledWith("/x/sets"));
  });

  it("renders the hover-revealed icon trigger on both sources-title postures (#1708)", () => {
    const populated = renderStart({ datasets: [UPLOAD] });
    expect(screen.getByRole("button", { name: "添加数据" }).textContent).toBe("");
    populated.unmount();
    renderStart({ datasets: [resultRow(1)] });
    expect(screen.getByRole("button", { name: "添加数据" }).textContent).toBe("");
  });

  it("disables the add-data trigger while busy (ADR-0040)", () => {
    const empty = renderStart({ datasets: [], busy: true });
    expect(screen.getByRole("button", { name: "添加数据" })).toBeDisabled();
    empty.unmount();
    const partial = renderStart({ datasets: [resultRow(1)], busy: true });
    expect(screen.getByRole("button", { name: "添加数据" })).toBeDisabled();
    partial.unmount();
    renderStart({ datasets: [UPLOAD], busy: true });
    expect(screen.getByRole("button", { name: "添加数据" })).toBeDisabled();
  });
});
