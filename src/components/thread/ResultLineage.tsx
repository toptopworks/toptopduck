import { FormattedMessage, useIntl } from "react-intl";
import type { LineageNode, LineageView, StaleAnchor } from "../../types/dataset";

// The result detail's read-only upstream lineage view (ADR-0159 D6): direct
// and transitive dependencies, each with its precision. A conservative result
// stops at a sentinel instead of pretending to name members; a stale node's
// invalidating event renders as a read-only ghost line. Nothing here is a
// navigation target -- nodes are plain text by design (the ADR's "不可展开、
// 不可跳转"). A failed or empty read degrades to no section, never a banner:
// this is auxiliary context, not a result datum.
type ResultLineageProps = {
  /** The read-only view from the caller's lineage query; null degrades to no
   *  section (the query is auxiliary, never a result datum). */
  view: LineageView | null;
};

export function ResultLineage({ view }: ResultLineageProps) {
  const intl = useIntl();
  // The root's own stale anchor already renders in the stale Alert above
  // (ResultView); repeating it here would say the same thing twice.
  if (view === null || view.upstream.length === 0) {
    return null;
  }
  return (
    <section
      aria-label={intl.formatMessage({
        id: "result.lineage.title",
        defaultMessage: "Upstream data sources",
      })}
      className="mt-2 rounded-md border border-border bg-muted/40 px-3 py-2 text-xs"
    >
      <p className="mb-1 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
        <FormattedMessage id="result.lineage.title" defaultMessage="Upstream data sources" />
      </p>
      <NodeList nodes={view.upstream} />
    </section>
  );
}

function NodeList({ nodes }: { nodes: LineageNode[] }) {
  return (
    <ul className="mt-1 space-y-1 border-l border-border pl-2">
      {nodes.map((node) => (
        <NodeItem key={`${node.kind}:${node.reference_name}`} node={node} />
      ))}
    </ul>
  );
}

function NodeItem({ node }: { node: LineageNode }) {
  if (node.kind === "conservative_sentinel") {
    return (
      <li className="text-muted-foreground">
        <FormattedMessage
          id="result.lineage.sentinel"
          defaultMessage="Exact dependencies could not be parsed (conservative inference): any source deletion or update may affect this result."
        />
      </li>
    );
  }
  return (
    <li>
      <span>{node.display_name || node.reference_name}</span>
      {node.kind === "source" && (
        <span className="ml-1 text-muted-foreground">
          <FormattedMessage id="result.lineage.source" defaultMessage="source" />
        </span>
      )}
      {node.kind === "ghost" && !node.invalidated_by && (
        <span className="ml-1 text-muted-foreground">
          <FormattedMessage id="result.lineage.ghost" defaultMessage="unavailable" />
        </span>
      )}
      {node.precision === "Conservative" && (
        <span className="ml-1 text-muted-foreground">
          <FormattedMessage id="result.lineage.conservative" defaultMessage="dependencies unknown" />
        </span>
      )}
      {node.invalidated_by && <InvalidatedBy anchor={node.invalidated_by} />}
      {node.upstream.length > 0 && <NodeList nodes={node.upstream} />}
    </li>
  );
}

function InvalidatedBy({ anchor }: { anchor: StaleAnchor }) {
  return (
    <p className="mt-1 text-muted-foreground">
      <FormattedMessage
        id="result.lineage.invalidatedBy"
        defaultMessage='Invalidated by "{name}" ({reason, select, Deleted {deleted} Replaced {updated} Discarded {discarded} other {invalidated}})'
        values={{ name: anchor.display_name, reason: anchor.reason }}
      />
    </p>
  );
}
