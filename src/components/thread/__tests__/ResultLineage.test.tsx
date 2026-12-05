import { describe, expect, it } from "vitest";
import { screen } from "@testing-library/react";
import { renderI18n } from "../../common/__tests__/helpers";
import { catalogFor } from "../../../i18n";
import { ResultLineage } from "../ResultLineage";
import type { LineageView } from "../../../types/dataset";

const catalog = catalogFor("zh-CN");

const preciseView: LineageView = {
  reference_name: "result_2",
  display_name: "销量",
  precision: "Precise",
  upstream: [
    {
      reference_name: "result_1",
      display_name: "汇总",
      precision: "Precise",
      kind: "result",
      upstream: [
        {
          reference_name: "people",
          display_name: "员工表",
          precision: "Precise",
          kind: "source",
          upstream: [],
        },
      ],
    },
  ],
};

describe("ResultLineage", () => {
  it("renders direct and transitive dependencies with a source leaf", () => {
    renderI18n(<ResultLineage view={preciseView} />);

    expect(screen.getByText("汇总")).toBeInTheDocument();
    expect(screen.getByText("员工表")).toBeInTheDocument();
    expect(screen.getByText(catalog["result.lineage.source"])).toBeInTheDocument();
    // Read-only by design (ADR-0159 D6): no node is a button or a link.
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
    expect(screen.queryByRole("link")).not.toBeInTheDocument();
  });

  it("stops a conservative result at the sentinel", () => {
    renderI18n(
      <ResultLineage
        view={{
          reference_name: "result_2",
          display_name: "销量",
          precision: "Conservative",
          upstream: [
            {
              reference_name: "",
              display_name: "",
              precision: "Conservative",
              kind: "conservative_sentinel",
              upstream: [],
            },
          ],
        }}
      />,
    );

    expect(screen.getByText(catalog["result.lineage.sentinel"])).toBeInTheDocument();
    expect(screen.queryByText("员工表")).not.toBeInTheDocument();
  });

  it("renders a deleted source as a read-only ghost node", () => {
    renderI18n(
      <ResultLineage
        view={{
          reference_name: "result_2",
          display_name: "销量",
          precision: "Precise",
          upstream: [
            {
              reference_name: "people",
              display_name: "员工表",
              precision: "Precise",
              kind: "ghost",
              upstream: [],
              invalidated_by: {
                reference_name: "people",
                display_name: "员工表",
                reason: "Deleted",
              },
            },
          ],
        }}
      />,
    );

    expect(screen.getByText(/因「员工表」已删除而失效/)).toBeInTheDocument();
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
    expect(screen.queryByRole("link")).not.toBeInTheDocument();
  });

  it("renders nothing when the view is unavailable or has no upstream", () => {
    const { container: noView } = renderI18n(<ResultLineage view={null} />);
    expect(noView.textContent).toBe("");

    const { container: empty } = renderI18n(
      <ResultLineage
        view={{
          reference_name: "result_2",
          display_name: "销量",
          precision: "Precise",
          upstream: [],
        }}
      />,
    );
    expect(empty.textContent).toBe("");
  });
});
