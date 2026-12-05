// Deterministic layout for the result face's lineage graph (ADR-0159 D6).
// Pure geometry: fixed card sizes and explicit layer math, so the view never
// measures the DOM and the same tree always lands on the same coordinates
// (jsdom has no layout engine; tests pin the geometry here).
//
// Two modes:
// - wide: depth layers stack downward, each layer centered; edges are
//   vertical bezier curves from a dependency's top-center up into its
//   result's bottom-center.
// - narrow: one column, every node on its own row; edges route through the
//   left gutter as elbows, so they never cross a card and the graph cannot
//   overflow horizontally (the right sidebar's 300px floor).
//
// Edge direction is dependency -> result (the arrowhead lands on the result
// end): the tree stores result -> upstream, so every edge starts at a child
// and ends at its parent.

export const LINEAGE_CARD_WIDTH = 168;
export const LINEAGE_CARD_HEIGHT = 60;
export const LINEAGE_GAP_X = 32;
export const LINEAGE_GAP_Y = 48;
export const LINEAGE_PADDING = 8;

/** Narrow mode's left gutter: cards start after it, elbows ride inside it. */
const NARROW_LEFT = 20;
const NARROW_LANE_X = 8;
const NARROW_LANE_STEP = 4;
const NARROW_LANE_LIMIT = 3;

export type LineageLayoutMode = "wide" | "narrow";

/** A node in the layout input tree: the graph identity lives on `key`. */
export interface LayoutTree {
  key: string;
  children: readonly LayoutTree[];
}

export interface LineageLayoutNode {
  key: string;
  depth: number;
  x: number;
  y: number;
}

export interface LineageLayoutEdge {
  /** The dependent (upstream) node's key. */
  from: string;
  /** The result node's key the edge feeds into. */
  to: string;
  /** The SVG path, already in the layout's coordinate space. */
  d: string;
}

export interface LineageLayout {
  nodes: LineageLayoutNode[];
  edges: LineageLayoutEdge[];
  width: number;
  height: number;
}

interface FlatNode {
  key: string;
  depth: number;
  parentKey: string | null;
  siblingIndex: number;
}

/** Breadth-first flatten: one level per depth, parents before children, and
 *  each parent's children contiguous (the narrow elbow routing depends on
 *  it). */
function flatten(root: LayoutTree): FlatNode[][] {
  const levels: FlatNode[][] = [];
  let frontier: Array<{
    tree: LayoutTree;
    parentKey: string | null;
    depth: number;
    siblingIndex: number;
  }> = [{ tree: root, parentKey: null, depth: 0, siblingIndex: 0 }];

  while (frontier.length > 0) {
    levels.push(
      frontier.map(({ tree, parentKey, depth, siblingIndex }) => ({
        key: tree.key,
        depth,
        parentKey,
        siblingIndex,
      })),
    );
    const next: typeof frontier = [];
    for (const entry of frontier) {
      entry.tree.children.forEach((child, siblingIndex) => {
        next.push({
          tree: child,
          parentKey: entry.tree.key,
          depth: entry.depth + 1,
          siblingIndex,
        });
      });
    }
    frontier = next;
  }

  return levels;
}

function wideLayout(levels: FlatNode[][]): LineageLayout {
  const rowStep = LINEAGE_CARD_HEIGHT + LINEAGE_GAP_Y;
  const layerWidths = levels.map(
    (level) => level.length * LINEAGE_CARD_WIDTH + Math.max(0, level.length - 1) * LINEAGE_GAP_X,
  );
  const width = Math.max(...layerWidths) + LINEAGE_PADDING * 2;

  const positions = new Map<string, LineageLayoutNode>();
  const nodes: LineageLayoutNode[] = [];
  levels.forEach((level, depth) => {
    const startX = (width - layerWidths[depth]) / 2;
    level.forEach((flat, index) => {
      const node: LineageLayoutNode = {
        key: flat.key,
        depth,
        x: startX + index * (LINEAGE_CARD_WIDTH + LINEAGE_GAP_X),
        y: LINEAGE_PADDING + depth * rowStep,
      };
      nodes.push(node);
      positions.set(flat.key, node);
    });
  });

  const edges: LineageLayoutEdge[] = [];
  for (const level of levels) {
    for (const flat of level) {
      if (flat.parentKey === null) continue;
      const child = positions.get(flat.key);
      const parent = positions.get(flat.parentKey);
      if (!child || !parent) continue;
      const childX = child.x + LINEAGE_CARD_WIDTH / 2;
      const parentX = parent.x + LINEAGE_CARD_WIDTH / 2;
      const childY = child.y;
      const parentY = parent.y + LINEAGE_CARD_HEIGHT;
      edges.push({
        from: flat.key,
        to: flat.parentKey,
        d: `M ${childX} ${childY} C ${childX} ${childY - LINEAGE_GAP_Y / 2} ${parentX} ${parentY + LINEAGE_GAP_Y / 2} ${parentX} ${parentY}`,
      });
    }
  }

  const height = LINEAGE_PADDING * 2 + levels.length * LINEAGE_CARD_HEIGHT + Math.max(0, levels.length - 1) * LINEAGE_GAP_Y;
  return { nodes, edges, width, height };
}

function narrowLayout(levels: FlatNode[][]): LineageLayout {
  const rowStep = LINEAGE_CARD_HEIGHT + LINEAGE_GAP_Y;
  const flat = levels.flat();
  const nodes: LineageLayoutNode[] = flat.map((entry, index) => ({
    key: entry.key,
    depth: entry.depth,
    x: NARROW_LEFT,
    y: LINEAGE_PADDING + index * rowStep,
  }));
  const positions = new Map(nodes.map((node) => [node.key, node]));

  const edges: LineageLayoutEdge[] = [];
  for (const entry of flat) {
    if (entry.parentKey === null) continue;
    const child = positions.get(entry.key);
    const parent = positions.get(entry.parentKey);
    if (!child || !parent) continue;
    const childCenterY = child.y + LINEAGE_CARD_HEIGHT / 2;
    const parentCenterY = parent.y + LINEAGE_CARD_HEIGHT / 2;
    const laneX =
      NARROW_LANE_X + Math.min(entry.siblingIndex, NARROW_LANE_LIMIT - 1) * NARROW_LANE_STEP;
    edges.push({
      from: entry.key,
      to: entry.parentKey,
      d: `M ${NARROW_LEFT} ${childCenterY} H ${laneX} V ${parentCenterY} H ${NARROW_LEFT}`,
    });
  }

  const count = nodes.length;
  const width = NARROW_LEFT + LINEAGE_CARD_WIDTH + LINEAGE_PADDING;
  const height = LINEAGE_PADDING * 2 + count * LINEAGE_CARD_HEIGHT + Math.max(0, count - 1) * LINEAGE_GAP_Y;
  return { nodes, edges, width, height };
}

/** Lay the lineage tree out in the requested mode. */
export function layoutLineageGraph(
  root: LayoutTree,
  mode: LineageLayoutMode,
): LineageLayout {
  const levels = flatten(root);
  return mode === "narrow" ? narrowLayout(levels) : wideLayout(levels);
}
