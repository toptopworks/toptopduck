import { useEffect, useId, useMemo, useRef, useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";
import { cn } from "@/lib/utils";
import {
  LINEAGE_CARD_HEIGHT,
  LINEAGE_CARD_WIDTH,
  layoutLineageGraph,
} from "./lineage-graph-layout";
import type {
  LineageKind,
  LineageNode,
  LineagePrecision,
  LineageView,
  StaleAnchor,
} from "../../types/dataset";

// The result face's lineage view (ADR-0159 D6): a layered directed graph that
// reads "this result depends on these upstream nodes", direct and transitive.
// The root is the current result; every upstream node hangs below it, and the
// edges point from a dependency into the result that consumes it.
//
// Read-only invariant: nodes are focusable so hover/focus can light a path,
// but only live result nodes are navigation targets -- clicking one switches
// to its result tab. Deleted or replaced sources (ghost) and plain sources
// never expand or navigate. A conservative result stops at a sentinel node
// instead of pretending to name members; a pending, failed, or empty read
// degrades to the root alone with its own honest wording, never to a banner.
//
// Layout is deterministic geometry (lineage-graph-layout): wide stacks depth
// layers, narrow (the right sidebar's 300px floor) becomes one column with
// elbows in the left gutter, so nothing can overflow horizontally.

/** Below this container width the graph switches to the single-column
 *  posture. The right sidebar floors at 300px; the default sits at 504px. */
const NARROW_GRAPH_WIDTH = 420;

export type ResultLineageProps = {
  /** The viewed result (the graph's root identity). */
  referenceName: string;
  /** The root's display name, resolved by the caller (falls back to the
   *  reference name rather than rendering a blank card). */
  displayName: string;
  /** The read-only upstream view; null degrades to the root alone with the
   *  loading / failed / empty wording (a failed read is auxiliary, never a
   *  result datum). */
  view: LineageView | null;
  /** The read's first load is still in flight: the empty state says
   *  "loading", never "no dependencies" for a result we have not heard
   *  back on. A refetch over cached data keeps rendering the graph. */
  loading?: boolean;
  /** The read failed and no data survived -- a failed refetch over cached
   *  data keeps the graph and never sets this. The empty state says
   *  "unavailable", never "no dependencies": the same honesty line the
   *  loading flag draws (ADR-0041). */
  failed?: boolean;
  /** The root result's own stale state (its anchor renders in the shared
   *  stale disclosure; the card only carries the marker). */
  stale?: boolean;
  /** Opens a live result node's tab. Absent (a direct unit render) degrades
   *  result cards to focusable-only, the same honest posture as a stale
   *  banner without a wired rerun. */
  onOpenResult?: ((referenceName: string) => void) | null;
};

interface GraphNode {
  key: string;
  parentKey: string | null;
  referenceName: string;
  displayName: string;
  kind: LineageKind;
  precision: LineagePrecision | null;
  invalidatedBy: StaleAnchor | null;
  /** Root only (parentKey null): its own stale state (an upstream node's
   *  staleness is its invalidating anchor, rendered by `invalidatedBy`). */
  stale: boolean;
  children: GraphNode[];
}

function buildUpstreamNode(
  node: LineageNode,
  key: string,
  parentKey: string,
): GraphNode {
  return {
    key,
    parentKey,
    referenceName: node.reference_name,
    displayName: node.display_name,
    kind: node.kind,
    precision: node.precision,
    invalidatedBy: node.invalidated_by ?? null,
    stale: false,
    children: node.upstream.map((child, index) =>
      buildUpstreamNode(child, `${key}.${index}`, key),
    ),
  };
}

function buildGraph(
  referenceName: string,
  displayName: string,
  view: LineageView | null,
  stale: boolean,
): GraphNode {
  return {
    key: "0",
    parentKey: null,
    referenceName,
    displayName: displayName.trim() || referenceName,
    kind: "result",
    precision: view?.precision ?? null,
    invalidatedBy: null,
    stale,
    children: (view?.upstream ?? []).map((node, index) =>
      buildUpstreamNode(node, `0.${index}`, "0"),
    ),
  };
}

function flattenGraph(root: GraphNode): GraphNode[] {
  const nodes: GraphNode[] = [];
  const walk = (node: GraphNode) => {
    nodes.push(node);
    node.children.forEach(walk);
  };
  walk(root);
  return nodes;
}

/** The path set for path highlighting: the active node, its ancestor chain
 *  up to the root, and its whole subtree. */
function pathSet(activeKey: string, byKey: Map<string, GraphNode>): Set<string> {
  const keys = new Set<string>([activeKey]);
  let ancestor = byKey.get(activeKey)?.parentKey ?? null;
  while (ancestor !== null) {
    keys.add(ancestor);
    ancestor = byKey.get(ancestor)?.parentKey ?? null;
  }
  const pending = [...(byKey.get(activeKey)?.children ?? [])];
  while (pending.length > 0) {
    const node = pending.pop();
    if (!node) continue;
    keys.add(node.key);
    pending.push(...node.children);
  }
  return keys;
}

export function ResultLineage({
  referenceName,
  displayName,
  view,
  loading = false,
  failed = false,
  stale = false,
  onOpenResult = null,
}: ResultLineageProps) {
  const intl = useIntl();
  const title = intl.formatMessage({
    id: "result.lineage.title",
    defaultMessage: "Upstream data sources",
  });

  const root = useMemo(
    () => buildGraph(referenceName, displayName, view, stale),
    [referenceName, displayName, view, stale],
  );
  const nodes = useMemo(() => flattenGraph(root), [root]);
  const byKey = useMemo(() => new Map(nodes.map((node) => [node.key, node])), [nodes]);

  const containerRef = useRef<HTMLDivElement | null>(null);
  const [narrow, setNarrow] = useState(false);
  useEffect(() => {
    const element = containerRef.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      const width = entries[0]?.contentRect.width ?? 0;
      if (width > 0) setNarrow(width < NARROW_GRAPH_WIDTH);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  const layout = useMemo(
    () => layoutLineageGraph(root, narrow ? "narrow" : "wide"),
    [root, narrow],
  );

  const [activeKey, setActiveKey] = useState<string | null>(null);
  // A result switch must not carry the highlight over: node keys are
  // positional, so the next result has its own node at the same key and the
  // stale-key guard below cannot tell them apart. Adjusted during render
  // (the paging-window precedent in ResultView).
  const [activeRef, setActiveRef] = useState(referenceName);
  if (activeRef !== referenceName) {
    setActiveRef(referenceName);
    setActiveKey(null);
  }
  // A refetch can replace the closure while a node is hovered/focused; a key
  // that no longer exists must not dim the whole graph.
  const liveKey = activeKey !== null && byKey.has(activeKey) ? activeKey : null;
  const highlighted = useMemo(
    () => (liveKey === null ? null : pathSet(liveKey, byKey)),
    [liveKey, byKey],
  );

  // SVG url(#id) fragments choke on React's useId colons; strip them.
  const markerId = `lineage-arrow-${useId().replace(/:/g, "")}`;
  const empty = root.children.length === 0;
  const sentinel = nodes.find((node) => node.kind === "conservative_sentinel");
  const invalidated = nodes.filter((node) => node.invalidatedBy !== null);

  // The section grows to fill the lineage panel's height (flex-1 off the
  // ResultView column's min-h-full chain) and centers its content vertically
  // in the leftover space. The default min-height: auto is load-bearing: when
  // the graph is taller than the pane the item refuses to shrink below its
  // content, so justify-center has no free space to distribute and the pane
  // scrolls from the top as usual -- never a clipped head. The visible
  // "Upstream data sources" caption is gone (the view switch above already
  // names the view); the accessible name stays on the section.
  return (
    <section aria-label={title} className="flex flex-1 flex-col justify-center gap-2">
      {/* The switch above already names the view ("Lineage"); a visible
          "Upstream data sources" caption repeated the obvious. The section
          keeps the accessible name only. */}
      <div ref={containerRef} className="overflow-x-auto" data-lineage-graph data-layout={narrow ? "narrow" : "wide"}>
        {/* mx-auto centers the graph in the pane (a wide/fullwidth pane would
            otherwise leave the narrow layer stack hugging the left edge).
            With an explicit width inside a scroll container the auto margins
            resolve to 0 once the layers overflow, so the graph still starts at
            the left edge and scrolls right instead of clipping the start. */}
        <div className="relative mx-auto" style={{ width: layout.width, height: layout.height }}>
          <svg
            className="pointer-events-none absolute inset-0"
            width={layout.width}
            height={layout.height}
            aria-hidden="true"
          >
            <defs>
              <marker
                id={markerId}
                viewBox="0 0 8 8"
                refX="7"
                refY="4"
                markerWidth="6"
                markerHeight="6"
                orient="auto"
              >
                <path d="M 0 0 L 8 4 L 0 8 Z" className="fill-border" />
              </marker>
              <marker
                id={`${markerId}-lit`}
                viewBox="0 0 8 8"
                refX="7"
                refY="4"
                markerWidth="6"
                markerHeight="6"
                orient="auto"
              >
                <path d="M 0 0 L 8 4 L 0 8 Z" className="fill-foreground" />
              </marker>
            </defs>
            {layout.edges.map((edge) => {
              const edgeKey = `${edge.from}->${edge.to}`;
              const onPath = highlighted === null
                ? null
                : highlighted.has(edge.from) && highlighted.has(edge.to);
              return (
                <path
                  key={edgeKey}
                  data-edge={edgeKey}
                  d={edge.d}
                  className={cn(
                    "fill-none transition-opacity motion-reduce:transition-none",
                    onPath === null
                      ? "stroke-border"
                      : onPath
                        ? "stroke-foreground"
                        : "stroke-border opacity-25",
                  )}
                  markerEnd={`url(#${onPath === true ? `${markerId}-lit` : markerId})`}
                />
              );
            })}
          </svg>
          {layout.nodes.map((position) => {
            const node = byKey.get(position.key);
            if (!node) return null;
            return (
              <NodeCard
                key={node.key}
                node={node}
                left={position.x}
                top={position.y}
                active={liveKey === node.key}
                dimmed={highlighted !== null && !highlighted.has(node.key)}
                onActivate={() => setActiveKey(node.key)}
                onDeactivate={() => setActiveKey(null)}
                onOpenResult={onOpenResult}
              />
            );
          })}
        </div>
      </div>

      {empty && loading && (
        <p className="text-xs text-muted-foreground">
          <FormattedMessage id="result.lineage.loading" defaultMessage="Loading upstream dependencies…" />
        </p>
      )}
      {empty && !loading && failed && (
        <p className="text-xs text-muted-foreground">
          <FormattedMessage
            id="result.lineage.unavailable"
            defaultMessage="Upstream dependencies could not be read."
          />
        </p>
      )}
      {empty && !loading && !failed && (
        <p className="text-xs text-muted-foreground">
          <FormattedMessage id="result.lineage.empty" defaultMessage="No upstream dependencies." />
        </p>
      )}
      {sentinel && (
        <p className="text-xs text-muted-foreground">
          <FormattedMessage
            id="result.lineage.sentinel"
            defaultMessage="Exact dependencies could not be parsed (conservative inference): any source deletion or update may affect this result."
          />
        </p>
      )}
      {invalidated.map((node) =>
        node.invalidatedBy !== null ? (
          <InvalidatedBy key={node.key} anchor={node.invalidatedBy} />
        ) : null,
      )}
    </section>
  );
}

function NodeCard({
  node,
  left,
  top,
  active,
  dimmed,
  onActivate,
  onDeactivate,
  onOpenResult,
}: {
  node: GraphNode;
  left: number;
  top: number;
  active: boolean;
  dimmed: boolean;
  onActivate: () => void;
  onDeactivate: () => void;
  onOpenResult: ((referenceName: string) => void) | null;
}) {
  const intl = useIntl();
  const sentinel = node.kind === "conservative_sentinel";
  const ghost = node.kind === "ghost";
  const navigable =
    node.parentKey !== null && node.kind === "result" && node.invalidatedBy === null && onOpenResult !== null;

  const label = sentinel
    ? intl.formatMessage({ id: "result.lineage.conservative", defaultMessage: "dependencies unknown" })
    : node.displayName || node.referenceName;

  const classes = cn(
    "absolute flex flex-col justify-center gap-0.5 overflow-hidden rounded-md border px-2 py-1 text-left text-xs",
    "transition-colors motion-reduce:transition-none",
    "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring",
    node.parentKey === null
      ? "border-primary/50 bg-card shadow-sm"
      : ghost || sentinel
        ? "border-dashed border-border bg-muted/30 text-muted-foreground"
        : node.kind === "source"
          ? "border-border bg-muted/40"
          : "border-border bg-card",
    navigable && "cursor-pointer hover:bg-transit",
    active && "outline-1 outline-offset-1 outline-foreground",
    dimmed && "opacity-40",
  );
  const style = { left, top, width: LINEAGE_CARD_WIDTH, height: LINEAGE_CARD_HEIGHT };

  const content = (
    <>
      <span className="block truncate font-medium text-foreground">{label}</span>
      <span className="flex flex-wrap items-center gap-1 text-muted-foreground">
        {!sentinel && (
          <span className="rounded-sm bg-muted px-1">
            {node.kind === "result" ? (
              <FormattedMessage id="result.lineage.kind.result" defaultMessage="result" />
            ) : ghost ? (
              <FormattedMessage id="result.lineage.ghost" defaultMessage="unavailable" />
            ) : (
              <FormattedMessage id="result.lineage.source" defaultMessage="source" />
            )}
          </span>
        )}
        {!sentinel && node.precision === "conservative" && (
          <span className="rounded-sm bg-muted px-1">
            <FormattedMessage id="result.lineage.conservative" defaultMessage="dependencies unknown" />
          </span>
        )}
        {!sentinel && node.precision === "precise" && (
          <span className="rounded-sm bg-muted px-1">
            <FormattedMessage id="result.lineage.precise" defaultMessage="precise" />
          </span>
        )}
        {node.stale && !ghost && (
          <span className="rounded-sm bg-muted px-1">
            <FormattedMessage id="result.lineage.stale" defaultMessage="stale" />
          </span>
        )}
      </span>
    </>
  );

  const handlers = {
    onMouseEnter: onActivate,
    onMouseLeave: onDeactivate,
    onFocus: onActivate,
    onBlur: onDeactivate,
  };

  if (navigable) {
    return (
      <button
        type="button"
        data-node-key={node.key}
        data-kind={node.kind}
        style={style}
        className={classes}
        aria-label={intl.formatMessage(
          { id: "result.lineage.openResult", defaultMessage: "Open result \"{name}\"" },
          { name: label },
        )}
        onClick={() => onOpenResult?.(node.referenceName)}
        {...handlers}
      >
        {content}
      </button>
    );
  }

  return (
    <div data-node-key={node.key} data-kind={node.kind} tabIndex={0} style={style} className={classes} {...handlers}>
      {content}
    </div>
  );
}

function InvalidatedBy({ anchor }: { anchor: StaleAnchor }) {
  return (
    <p className="text-xs text-muted-foreground">
      <FormattedMessage
        id="result.lineage.invalidatedBy"
        defaultMessage='Invalidated by "{name}" ({reason, select, Deleted {deleted} Replaced {updated} Discarded {discarded} other {invalidated}})'
        values={{ name: anchor.display_name, reason: anchor.reason }}
      />
    </p>
  );
}
