import { describe, expect, it, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { RightSidebarStart } from "../RightSidebarStart";
import type { RecentResult } from "../workspace";
import type { WorkingSetRow } from "../../types/dataset";
import { mockDataset } from "../../components/dataset/__tests__/helpers";
import { withIntl } from "../../components/common/__tests__/helpers";

// The start tab's row-level render contract (ADR-0155): the recent-results
// rows walk onViewResult with the row's reference name, the dataset rows
// walk onOpenDataset, an empty working set collapses the section to its
// add-data entry, and an all-empty session renders the add-data card. The
// composition (the select twins via useSessionState, the pick hoist in the
// pane) is pinned at the pane layer (SessionPane.test.tsx's dataset-row
// pin); this file pins the index's own face.

vi.mock("../../components/dataset/pickDataFiles", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../components/dataset/pickDataFiles")>();
  return { ...actual, pickDataFiles: vi.fn() };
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

function renderStart(overrides: Partial<Parameters<typeof RightSidebarStart>[0]> = {}) {
  const onViewResult = vi.fn();
  const onOpenDataset = vi.fn();
  const onAddFiles = vi.fn();
  const view = render(
    withIntl(
      <RightSidebarStart
        recentResults={RESULTS}
        datasets={[ORDERS]}
        onViewResult={onViewResult}
        onOpenDataset={onOpenDataset}
        onAddFiles={onAddFiles}
        {...overrides}
      />,
    ),
  );
  return { onViewResult, onOpenDataset, onAddFiles, ...view };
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

  it("walks onViewResult with the row's reference name", () => {
    const { onViewResult } = renderStart();
    fireEvent.click(screen.getByText("q:result_1").closest("button")!);
    expect(onViewResult).toHaveBeenCalledWith("result_1");
  });

  it("indexes datasets with name + row count + provenance badge, click locates the pick", () => {
    const { onOpenDataset } = renderStart();
    expect(screen.getByText("orders")).toBeInTheDocument();
    expect(screen.getByText("9")).toBeInTheDocument();
    // The shared one-mapping's letter, with its sr-only label carrier.
    expect(screen.getByText("M", { selector: "[aria-hidden]" })).toBeInTheDocument();
    expect(screen.getByText("物化结果", { selector: ".sr-only" })).toBeInTheDocument();
    fireEvent.click(screen.getByText("orders").closest("button")!);
    expect(onOpenDataset).toHaveBeenCalledWith("orders");
  });

  it("renders the sr-only provenance carrier for a shared row too", () => {
    renderStart({
      datasets: [{ ...ORDERS, reference_name: "s1", display_name: "s1", provenance: "shared" }],
    });
    expect(screen.getByText("S", { selector: "[aria-hidden]" })).toBeInTheDocument();
    expect(screen.getByText("共享数据集", { selector: ".sr-only" })).toBeInTheDocument();
  });

  it("collapses the working-set section to the add-data entry on an empty set", async () => {
    const { onAddFiles } = renderStart({ datasets: [] });
    expect(screen.queryByText("orders")).not.toBeInTheDocument();
    const { pickDataFiles } = await import("../../components/dataset/pickDataFiles");
    vi.mocked(pickDataFiles).mockResolvedValue(["/x/a.csv"]);
    fireEvent.click(screen.getByRole("button", { name: "添加数据" }));
    await waitFor(() => expect(onAddFiles).toHaveBeenCalledWith(["/x/a.csv"]));
  });

  it("renders the all-empty face as the add-data card (issue #792 re-homed)", () => {
    renderStart({ recentResults: [], datasets: [] });
    expect(screen.getByText(/这里还什么都没有/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "添加数据文件" })).toBeInTheDocument();
    // No index sections at all.
    expect(screen.queryByText("q:result_2")).not.toBeInTheDocument();
  });

  it("disables the add-data entries while the execution window is busy", () => {
    renderStart({ recentResults: [], datasets: [], busy: true });
    expect(screen.getByRole("button", { name: "添加数据文件" })).toBeDisabled();
    renderStart({ datasets: [], busy: true });
    expect(screen.getByRole("button", { name: "添加数据" })).toBeDisabled();
  });
});
