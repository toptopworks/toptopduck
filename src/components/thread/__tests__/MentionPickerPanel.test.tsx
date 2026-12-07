import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import { IntlProvider } from "react-intl";
import type { ReactElement } from "react";

import { catalogFor } from "../../../i18n";
import type { MentionDatasetRow } from "../../../types/dataset";
import { MentionPickerPanel } from "../MentionPickerPanel";

function renderPanel(ui: ReactElement) {
  return render(
    <IntlProvider locale="zh-CN" messages={catalogFor("zh-CN")}>
      {ui}
    </IntlProvider>,
  );
}

function row(over: Partial<MentionDatasetRow> = {}): MentionDatasetRow {
  return {
    reference_name: "sales",
    display_name: "Sales 2024",
    provenance: "uploaded",
    is_active: false,
    file_missing: false,
    ...over,
  };
}

describe("MentionPickerPanel (ADR-0160 D3)", () => {
  it("renders one flat list -- no group header for the single dataset group", () => {
    renderPanel(
      <MentionPickerPanel
        id="mention-panel"
        rows={[row()]}
        query=""
        loading={false}
        highlightIndex={0}
        onHoverIndex={vi.fn()}
        onSelect={vi.fn()}
      />,
    );
    expect(
      screen.getByRole("listbox", { name: "数据集引用" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("option")).toHaveAttribute(
      "id",
      "mention-panel-option-0",
    );
    // Row anatomy: display label + the insertion name and its origin (an
    // uploaded row names its origin too, even though its badge is unmarked).
    expect(screen.getByText("Sales 2024")).toBeInTheDocument();
    expect(screen.getByText("sales")).toBeInTheDocument();
    expect(screen.getByText(/· 已上传/)).toBeInTheDocument();
  });

  it("marks the active target and the missing shared file", () => {
    renderPanel(
      <MentionPickerPanel
        id="mention-panel"
        rows={[
          row({ reference_name: "result_1", display_name: "Result", provenance: "materialized", is_active: true }),
          row({ reference_name: "people_2", provenance: "shared", file_missing: true }),
        ]}
        query=""
        loading={false}
        highlightIndex={0}
        onHoverIndex={vi.fn()}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("当前目标")).toBeInTheDocument();
    expect(screen.getByText("文件缺失")).toBeInTheDocument();
    // The shared row shows the session-side alias with its origin label.
    expect(screen.getByText(/people_2/)).toBeInTheDocument();
    expect(screen.getByText(/共享数据集/)).toBeInTheDocument();
  });

  it("shows the loading face without options", () => {
    renderPanel(
      <MentionPickerPanel
        id="mention-panel"
        rows={[]}
        query=""
        loading
        highlightIndex={null}
        onHoverIndex={vi.fn()}
        onSelect={vi.fn()}
      />,
    );
    expect(screen.getByText("正在加载数据集…")).toBeInTheDocument();
    expect(screen.queryByRole("option")).not.toBeInTheDocument();
  });

  it("reports the clicked row", () => {
    const onSelect = vi.fn();
    const first = row();
    renderPanel(
      <MentionPickerPanel
        id="mention-panel"
        rows={[first]}
        query=""
        loading={false}
        highlightIndex={0}
        onHoverIndex={vi.fn()}
        onSelect={onSelect}
      />,
    );
    screen.getByRole("option").click();
    expect(onSelect).toHaveBeenCalledWith(first);
  });
});
