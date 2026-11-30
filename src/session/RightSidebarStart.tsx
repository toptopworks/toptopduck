import { useIntl, FormattedMessage } from "react-intl";
import { ChartColumn, Table } from "lucide-react";
import { Button } from "../components/ui/button";
import { WorkingSetEmptyState } from "../components/dataset/WorkingSetEmptyState";
import { PANEL_CARD_BASE } from "../components/dataset/RightSidebarWorkingSet";
import { provenanceFace } from "../components/dataset/WorkingSetList";
import { pickDataFiles } from "../components/dataset/pickDataFiles";
import { cn } from "../lib/utils";
import type { RecentResult } from "./workspace";
import type { WorkingSetRow } from "../types/dataset";

// The start tab (ADR-0155): the session's permanent content index -- what
// in this session can be opened. Two sections: the recent results (one row
// per Materialized turn's primary, newest first) and the working set (one row
// per dataset). Content-driven siblings: the result rows walk selectResult,
// the dataset rows jump to the working-set tab located on that dataset. When
// the working set is empty the section turns into the add-data entry (the
// same ingest pipeline as the composer's + entry); when NOTHING exists the
// whole tab is the add-data card -- an empty tab 条 never carries an empty
// content shell.

/** Row-card chrome shared by the two sections' entries: a full-width button
 *  row, icon + label + trailing meta, quiet until hover; the focus ring is
 *  the canonical outline trio (the WorkingSetList row posture). */
const LIBRARY_ROW_CLASS =
  "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm hover:bg-accent focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring";

const SECTION_TITLE_CLASS = "text-xs font-medium uppercase tracking-wide text-muted-foreground";

export function RightSidebarStart({
  recentResults,
  datasets,
  busy = false,
  onViewResult,
  onOpenDataset,
  onAddFiles,
}: {
  /** The session's Materialized-result index (workspace.ts derivation):
   *  newest-first primaries with their producing questions. */
  recentResults: RecentResult[];
  /** The working-set read slice's rows (the pane's `datasets`). */
  datasets: WorkingSetRow[];
  /** The pane's execution-window gate (ADR-0040): a turn or mutation in
   *  flight locks source additions, same as the composer's + entry. */
  busy?: boolean;
  /** A recent-result row click: the selectResult twin (view + open + result
   *  tab), composed in useSessionState. */
  onViewResult: (referenceName: string) => void;
  /** A dataset row click: locate the working-set tab on that dataset (the
   *  pane hoists the pick + opens the tab). */
  onOpenDataset: (referenceName: string) => void;
  /** The add-data entry: the pane's tracked ingestMany (the composer +
   *  pipeline -- guided load, error banner, batch queue all apply). */
  onAddFiles: (paths: string[]) => void;
}) {
  const intl = useIntl();
  const isEmpty = recentResults.length === 0 && datasets.length === 0;

  const pick = async () => {
    const paths = await pickDataFiles(intl);
    if (paths.length === 0) return;
    onAddFiles(paths);
  };

  if (isEmpty) {
    // The all-empty face (issue #792's card, re-homed under the start
    // tab's namespace keys): the whole tab IS the add-data card.
    return (
      <section className={PANEL_CARD_BASE}>
        <WorkingSetEmptyState onAddFiles={onAddFiles} loading={busy} />
      </section>
    );
  }

  return (
    <div className="flex flex-col gap-4">
      {recentResults.length > 0 && (
        <section aria-label={intl.formatMessage({ id: "session.start.recentResults", defaultMessage: "Recent results" })}>
          <h3 className={cn(SECTION_TITLE_CLASS, "mb-1")}>
            <FormattedMessage id="session.start.recentResults" defaultMessage="Recent results" />
          </h3>
          <ul className="flex flex-col gap-0.5">
            {recentResults.map((r) => (
              <li key={r.referenceName}>
                <button
                  type="button"
                  className={LIBRARY_ROW_CLASS}
                  onClick={() => onViewResult(r.referenceName)}
                >
                  <ChartColumn className="size-4 shrink-0 text-muted-foreground" aria-hidden />
                  {/* The question is the row's human label (the rail showed
                      the same text); the reference name rides as the meta. */}
                  <span className="min-w-0 flex-1 truncate">{r.question}</span>
                  <span className="shrink-0 text-xs text-muted-foreground">{r.referenceName}</span>
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
      {datasets.length > 0 ? (
        <section aria-label={intl.formatMessage({ id: "session.start.workingSet", defaultMessage: "Working set" })}>
          <h3 className={cn(SECTION_TITLE_CLASS, "mb-1")}>
            <FormattedMessage id="session.start.workingSet" defaultMessage="Working set" />
          </h3>
          <ul className="flex flex-col gap-0.5">
            {datasets.map((d) => {
              // The origin badge rides the shared letter + message-id
              // mapping (WorkingSetList's one-mapping, issue #1597); the
              // label carries through an sr-only node (the #1062 pattern --
              // aria-label on a bare span is not AT-reliable).
              const face = provenanceFace(d.provenance, intl);
              return (
                <li key={d.reference_name}>
                  <button
                    type="button"
                    className={LIBRARY_ROW_CLASS}
                    onClick={() => onOpenDataset(d.reference_name)}
                  >
                    <Table className="size-4 shrink-0 text-muted-foreground" aria-hidden />
                    <span className="min-w-0 flex-1 truncate">
                      {d.display_name || d.reference_name}
                    </span>
                    <span className="shrink-0 text-xs text-muted-foreground">
                      {intl.formatNumber(d.row_count)}
                    </span>
                    {face && (
                      <>
                        <span className="shrink-0 rounded-sm border border-border px-1 py-px text-[0.7rem] leading-none text-muted-foreground" aria-hidden>
                          {face.letter}
                        </span>
                        <span className="sr-only">{face.label}</span>
                      </>
                    )}
                  </button>
                </li>
              );
            })}
          </ul>
        </section>
      ) : (
        <section aria-label={intl.formatMessage({ id: "session.start.workingSet", defaultMessage: "Working set" })}>
          {/* The working set is empty while the session already has results:
              the section shrinks to its entry point -- the same pipeline the
              card above rides. */}
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={() => void pick()}>
            <FormattedMessage id="session.start.addData" defaultMessage="Add data" />
          </Button>
        </section>
      )}
    </div>
  );
}
