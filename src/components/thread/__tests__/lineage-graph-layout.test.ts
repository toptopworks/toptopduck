import { describe, expect, it } from "vitest";
import {
  LINEAGE_CARD_HEIGHT,
  LINEAGE_CARD_WIDTH,
  LINEAGE_GAP_X,
  LINEAGE_GAP_Y,
  LINEAGE_PADDING,
  layoutLineageGraph,
  type LayoutTree,
} from "../lineage-graph-layout";

const tree: LayoutTree = {
  key: "root",
  children: [
    { key: "a", children: [{ key: "a1", children: [] }] },
    { key: "b", children: [] },
  ],
};

const leaf: LayoutTree = { key: "root", children: [] };

describe("layoutLineageGraph", () => {
  it("stacks depth layers downward and centers each layer in wide mode", () => {
    const layout = layoutLineageGraph(tree, "wide");
    const byKey = new Map(layout.nodes.map((n) => [n.key, n]));
    const rowStep = LINEAGE_CARD_HEIGHT + LINEAGE_GAP_Y;

    // The widest layer is depth 1 (two cards + one gap).
    const widestLayerWidth = 2 * LINEAGE_CARD_WIDTH + LINEAGE_GAP_X;
    expect(layout.width).toBe(widestLayerWidth + 2 * LINEAGE_PADDING);
    expect(byKey.get("root")).toMatchObject({
      depth: 0,
      x: (widestLayerWidth - LINEAGE_CARD_WIDTH) / 2 + LINEAGE_PADDING,
      y: LINEAGE_PADDING,
    });
    expect(byKey.get("a")).toMatchObject({ depth: 1, x: LINEAGE_PADDING });
    expect(byKey.get("b")).toMatchObject({
      depth: 1,
      x: LINEAGE_PADDING + LINEAGE_CARD_WIDTH + LINEAGE_GAP_X,
    });
    expect(byKey.get("a1")).toMatchObject({
      depth: 2,
      y: LINEAGE_PADDING + 2 * rowStep,
    });
  });

  it("draws one edge per non-root node, from the dependency up into the result", () => {
    const layout = layoutLineageGraph(tree, "wide");
    expect(layout.edges).toHaveLength(3);
    const edge = layout.edges.find((e) => e.from === "a");
    expect(edge?.to).toBe("root");
    // The path starts at the child's top-center and ends at the parent's
    // bottom-center (the result end, where the arrow sits).
    expect(edge?.d.startsWith("M ")).toBe(true);
    expect(edge?.d).toContain(String(LINEAGE_PADDING + LINEAGE_CARD_WIDTH / 2));
  });

  it("renders a single centered node when there is no upstream", () => {
    const layout = layoutLineageGraph(leaf, "wide");
    expect(layout.nodes).toHaveLength(1);
    expect(layout.edges).toHaveLength(0);
    expect(layout.width).toBe(LINEAGE_CARD_WIDTH + 2 * LINEAGE_PADDING);
    expect(layout.height).toBe(LINEAGE_CARD_HEIGHT + 2 * LINEAGE_PADDING);
  });

  it("stacks every node in one column with elbow edges in narrow mode", () => {
    const layout = layoutLineageGraph(tree, "narrow");
    const rowStep = LINEAGE_CARD_HEIGHT + LINEAGE_GAP_Y;
    expect([...new Set(layout.nodes.map((n) => n.x))]).toEqual([20]);
    // BFS order, one node per row, root first.
    expect(layout.nodes.map((n) => n.key)).toEqual(["root", "a", "b", "a1"]);
    expect(layout.width).toBe(20 + LINEAGE_CARD_WIDTH + 8);
    const edge = layout.edges.find((e) => e.from === "b");
    // b is the second child of root: its lane shifts 4px from the first.
    expect(edge?.d).toBe(
      `M 20 ${LINEAGE_PADDING + 2 * rowStep + LINEAGE_CARD_HEIGHT / 2} H 12 V ${LINEAGE_PADDING + LINEAGE_CARD_HEIGHT / 2} H 20`,
    );
  });

  it("keeps sibling nodes in distinct slots even when their data is alike", () => {
    const diamond: LayoutTree = {
      key: "root",
      children: [
        { key: "src-1", children: [] },
        { key: "src-2", children: [] },
      ],
    };
    const layout = layoutLineageGraph(diamond, "wide");
    expect(new Set(layout.nodes.map((n) => n.key)).size).toBe(3);
    const [, first, second] = layout.nodes;
    expect(first.x).not.toBe(second.x);
  });
});
