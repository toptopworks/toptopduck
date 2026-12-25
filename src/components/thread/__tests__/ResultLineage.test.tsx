import { afterEach, describe, expect, it, vi } from "vitest";
import { fireEvent, screen } from "@testing-library/react";
import { renderI18n, withIntl } from "../../common/__tests__/helpers";
import { catalogFor } from "../../../i18n";
import { ResultLineage } from "../ResultLineage";
import type { LineageView } from "../../../types/dataset";

const catalog = catalogFor("zh-CN");

const preciseView: LineageView = {
  precision: "precise",
  upstream: [
    {
      reference_name: "result_1",
      display_name: "汇总",
      precision: "precise",
      kind: "result",
      upstream: [
        {
          reference_name: "people",
          display_name: "员工表",
          precision: "precise",
          kind: "source",
          upstream: [],
        },
      ],
    },
    {
      reference_name: "orders",
      display_name: "订单表",
      precision: "precise",
      kind: "ghost",
      upstream: [],
      invalidated_by: {
        reference_name: "orders",
        display_name: "订单表",
        reason: "Deleted",
      },
    },
  ],
};

function renderGraph(overrides: Partial<Parameters<typeof ResultLineage>[0]> = {}) {
  return renderI18n(
    <ResultLineage
      referenceName="result_2"
      displayName="明细"
      view={preciseView}
      stale={false}
      onOpenResult={vi.fn()}
      {...overrides}
    />,
  );
}

/** The focusable card that carries this display name. */
function cardFor(name: string): HTMLElement {
  const text = screen.getByText(name);
  const card = text.closest("[data-node-key]");
  expect(card).not.toBeNull();
  return card as HTMLElement;
}

describe("ResultLineage", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("renders the root result and every upstream node with its kind and precision", () => {
    renderGraph();

    // The view's name rides the section's accessible name only (no visible
    // caption -- the result face's view switch already names it).
    expect(
      screen.getByRole("region", { name: catalog["result.lineage.title"] }),
    ).toBeInTheDocument();
    // Root (the current result) plus the two direct upstream branches.
    expect(cardFor("明细")).toBeInTheDocument();
    expect(cardFor("汇总")).toBeInTheDocument();
    expect(cardFor("员工表")).toBeInTheDocument();
    expect(cardFor("订单表")).toBeInTheDocument();
    // Kind + precision markers ride the cards.
    expect(screen.getByText(catalog["settings.skills.sourceLabel"])).toBeInTheDocument();
    expect(screen.getByText(catalog["result.lineage.ghost"])).toBeInTheDocument();
    expect(screen.getAllByText(catalog["result.lineage.precise"]).length).toBeGreaterThan(0);
  });

  it("draws one DOM edge per dependency link", () => {
    // root -> 汇总, 汇总 -> 员工表, root -> 订单表. The layout unit suite
    // owns the geometry; this pins that every edge reaches the DOM.
    const { container } = renderGraph();
    expect(container.querySelectorAll("[data-edge]")).toHaveLength(3);
  });

  it("makes every node card reachable by keyboard", () => {
    renderGraph();
    const cards = document.querySelectorAll("[data-node-key]");
    expect(cards).toHaveLength(4);
    for (const card of cards) {
      expect((card as HTMLElement).tabIndex).toBe(0);
    }
  });

  it("says the read is loading instead of claiming no dependencies", () => {
    renderGraph({ view: null, loading: true });
    expect(screen.getByText(catalog["result.lineage.loading"])).toBeInTheDocument();
    expect(screen.queryByText(catalog["result.lineage.empty"])).not.toBeInTheDocument();
  });

  it("navigates from a result node's card to its tab", () => {
    const onOpenResult = vi.fn();
    renderGraph({ onOpenResult });

    const resultCard = screen.getByRole("button", {
      name: new RegExp(catalog["result.lineage.openResult"].replace("{name}", "汇总")),
    });
    fireEvent.click(resultCard);
    expect(onOpenResult).toHaveBeenCalledWith("result_1");
    // The root card is not a navigation target.
    expect(screen.queryByRole("button", { name: /明细/ })).not.toBeInTheDocument();
  });

  it("renders deleted or replaced sources as read-only, focusable cards", () => {
    renderGraph();

    // Only the live result node is a button; the ghost and the source are
    // focusable for path highlighting but expose no expand or navigate action
    // (ADR-0159 D6).
    expect(screen.getByRole("button", { name: /汇总/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /订单表/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /员工表/ })).not.toBeInTheDocument();
    expect(cardFor("订单表")).toHaveAttribute("tabindex", "0");
    expect(cardFor("员工表")).toHaveAttribute("tabindex", "0");
    // The invalidating event keeps its explanation under the graph.
    expect(screen.getByText(/因「订单表」已删除而失效/)).toBeInTheDocument();
  });

  it("highlights a node's upstream and downstream path on hover", () => {
    renderGraph();

    fireEvent.mouseEnter(cardFor("员工表"));
    // The hovered node, its result parent and the root stay lit; the sibling
    // branch dims.
    expect(cardFor("员工表")).not.toHaveClass("opacity-40");
    expect(cardFor("汇总")).not.toHaveClass("opacity-40");
    expect(cardFor("明细")).not.toHaveClass("opacity-40");
    expect(cardFor("订单表")).toHaveClass("opacity-40");
  });

  it("highlights the same path when a card takes keyboard focus", () => {
    renderGraph();

    fireEvent.focusIn(cardFor("订单表"));
    expect(cardFor("订单表")).not.toHaveClass("opacity-40");
    expect(cardFor("明细")).not.toHaveClass("opacity-40");
    expect(cardFor("员工表")).toHaveClass("opacity-40");
  });

  it("clears the highlight when the pointer leaves the card", () => {
    renderGraph();

    const card = cardFor("员工表");
    fireEvent.mouseEnter(card);
    expect(cardFor("订单表")).toHaveClass("opacity-40");
    fireEvent.mouseLeave(card);
    expect(cardFor("订单表")).not.toHaveClass("opacity-40");
    expect(cardFor("员工表")).not.toHaveClass("opacity-40");
  });

  it("clears the highlight when a focused card blurs", () => {
    renderGraph();

    const card = cardFor("订单表");
    fireEvent.focusIn(card);
    expect(cardFor("员工表")).toHaveClass("opacity-40");
    fireEvent.focusOut(card);
    expect(cardFor("员工表")).not.toHaveClass("opacity-40");
  });

  it("resets the highlight when the result switches", () => {
    // Node keys are positional, so result B carries its own node at the same
    // key a hovered node of result A used: the highlight must not survive.
    const { rerender } = renderGraph();

    fireEvent.focusIn(cardFor("汇总"));
    expect(cardFor("订单表")).toHaveClass("opacity-40");

    rerender(
      withIntl(
        <ResultLineage
          referenceName="result_3"
          displayName="合计"
          view={preciseView}
          stale={false}
          onOpenResult={vi.fn()}
        />,
      ),
    );
    expect(cardFor("合计")).toBeInTheDocument();
    expect(cardFor("订单表")).not.toHaveClass("opacity-40");
    expect(cardFor("员工表")).not.toHaveClass("opacity-40");
  });

  it("dims nothing when a refetch replaces the closure under a live highlight", () => {
    // A hovered positional key that no longer exists in the new closure must
    // not dim the whole graph (the stale-key guard).
    const { rerender } = renderGraph();

    fireEvent.focusIn(cardFor("员工表"));
    expect(cardFor("订单表")).toHaveClass("opacity-40");

    rerender(
      withIntl(
        <ResultLineage
          referenceName="result_2"
          displayName="明细"
          view={{ precision: "precise", upstream: [] }}
          stale={false}
          onOpenResult={vi.fn()}
        />,
      ),
    );
    expect(cardFor("明细")).toBeInTheDocument();
    expect(cardFor("明细")).not.toHaveClass("opacity-40");
    expect(screen.queryByText("订单表")).not.toBeInTheDocument();
  });

  it("stops a conservative result at the sentinel and explains it below the graph", () => {
    renderGraph({
      view: {
        precision: "conservative",
        upstream: [
          {
            reference_name: "",
            display_name: "",
            precision: "conservative",
            kind: "conservative_sentinel",
            upstream: [],
          },
        ],
      },
    });

    expect(screen.getByText(catalog["result.lineage.sentinel"])).toBeInTheDocument();
    // The conservative marker rides both the root card and the sentinel.
    expect(screen.getAllByText(catalog["result.lineage.conservative"]).length).toBeGreaterThan(0);
  });

  it("shows the root alone with an explanation when there is no upstream", () => {
    renderGraph({ view: { precision: "precise", upstream: [] } });
    expect(cardFor("明细")).toBeInTheDocument();
    expect(screen.getByText(catalog["result.lineage.empty"])).toBeInTheDocument();
  });

  it("says upstream is unavailable on a failed read, never no dependencies", () => {
    renderGraph({ view: null, failed: true });
    expect(cardFor("明细")).toBeInTheDocument();
    expect(screen.getByText(catalog["result.lineage.unavailable"])).toBeInTheDocument();
    expect(screen.queryByText(catalog["result.lineage.empty"])).not.toBeInTheDocument();
  });

  it("keeps duplicate reference names as distinct cards", () => {
    renderGraph({
      view: {
        precision: "precise",
        upstream: [
          {
            reference_name: "people",
            display_name: "员工表",
            precision: "precise",
            kind: "source",
            upstream: [],
          },
          {
            reference_name: "people",
            display_name: "员工表",
            precision: "precise",
            kind: "source",
            upstream: [],
          },
        ],
      },
    });
    expect(screen.getAllByText("员工表")).toHaveLength(2);
  });

  it("switches to a single-column layout at narrow widths", () => {
    // The right sidebar's 300px floor: a firing observer reports a narrow
    // container, and the graph must not lay out wider than the card column.
    class FiringResizeObserver {
      constructor(private readonly cb: ResizeObserverCallback) {}
      observe() {
        this.cb(
          [{ contentRect: { width: 300 } } as ResizeObserverEntry],
          this as unknown as ResizeObserver,
        );
      }

      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal("ResizeObserver", FiringResizeObserver);

    renderGraph();

    const graph = screen
      .getByRole("region", { name: catalog["result.lineage.title"] })
      .querySelector("[data-lineage-graph]");
    expect(graph).not.toBeNull();
    expect(graph).toHaveAttribute("data-layout", "narrow");
    const frame = graph?.firstElementChild as HTMLElement;
    expect(Number.parseInt(frame.style.width, 10)).toBeLessThanOrEqual(196);
  });
});
