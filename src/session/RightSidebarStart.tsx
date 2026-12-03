import { useState } from "react";
import { useIntl, FormattedMessage } from "react-intl";
import { ChartColumn, ChevronDown, ChevronUp } from "lucide-react";
import { WorkingSetEmptyState } from "../components/dataset/WorkingSetEmptyState";
import { WorkingSetList } from "../components/dataset/WorkingSetList";
import { StartAddDataEntry } from "../components/dataset/StartAddDataEntry";
import { cn } from "../lib/utils";
import type { RecentResult } from "./workspace";
import type { WorkingSetRow } from "../types/dataset";

// The start tab (ADR-0155, calibrated by #1689): the session's permanent
// content index -- what in this session can be opened, and the management
// surface for what is already here. Two sections, each showing its first
// START_SECTION_LIMIT entries with a view-more toggle: the recent results
// (one row per Materialized turn's primary, newest first -- a row click
// opens / focuses that result's instance tab) and the working set (the
// WorkingSetList rows verbatim -- a row click opens / focuses that
// dataset's instance tab, the row-end pill carries rename / replace /
// delete). Each section title carries its count; an item already open as a
// tab stays in the index (the index is the FULL inventory, never a "closed
// tabs" list). When the working set is empty the section turns into the
// add-data entry (the same ingest pipeline as the composer's + entry); when
// NOTHING exists the whole tab is the add-data card -- an empty tab strip
// never carries an empty content shell.

/** How many entries each start section shows before the view-more toggle
 *  (#1689, a named constant so the tests can pin the exact boundary). */
export const START_SECTION_LIMIT = 8;

/** Panel-card chrome shared by the all-empty face (issue #184 + #222):
 *  bg-card + border + rounded-lg + p-4 carry the surface (ADR-0067 (1) .panel
 *  layout hook + visual utility); shadow-sm shares the elevation language of
 *  the floating dialog / popover layer (Tailwind scale, no new token,
 *  ADR-0067 (2)). Defined here since #1689 retired the master-detail host
 *  that used to export it. */
const PANEL_CARD_BASE = "panel bg-card border rounded-lg shadow-sm p-4";

const START_ROW_CLASS =
  "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm hover:bg-accent focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring";

const SECTION_TITLE_CLASS = "text-xs font-medium uppercase tracking-wide text-muted-foreground";

export function RightSidebarStart({
  sessionId,
  recentResults,
  datasets,
  activeName,
  busy = false,
  openResultTab,
  openDatasetTab,
  onRename,
  onReplace,
  onDelete,
  onDiscard,
  onAddFiles,
  onAddDirectory,
}: {
  /** Session addressing for the delete dialog's impact preview (the
   *  pane-hosted seam's session; WorkingSetList renders the confirm). */
  sessionId: string;
  /** The session's Materialized-result index (workspace.ts derivation):
   *  newest-first primaries with their producing questions. */
  recentResults: RecentResult[];
  /** The working-set read slice's rows (the pane's `datasets`). */
  datasets: WorkingSetRow[];
  /** The ACTIVE dataset (server truth): bolds its row's label. */
  activeName: string | null;
  /** The pane's execution-window gate (ADR-0040): a turn or mutation in
   *  flight locks source additions and management actions, same as the
   *  composer's + entry. */
  busy?: boolean;
  /** A recent-result row click: open (or focus) that result's instance tab. */
  openResultTab: (referenceName: string) => void;
  /** A dataset row click: open (or focus) that dataset's instance tab. */
  openDatasetTab: (referenceName: string) => void;
  /** The seam's management handlers (#1689: the master-detail retired, the
   *  actions live in the row-end pill / context menu). */
  onRename: (referenceName: string, newDisplay: string) => void;
  onReplace: (referenceName: string, path: string) => void;
  onDelete: (referenceName: string) => void;
  /** Soft-invalidate a materialized result (issue #1712, ADR-0158). */
  onDiscard: (referenceName: string) => void;
  /** The add-data entry: the pane's tracked ingestMany (the immediate face
   *  beside the composer's staging -- guided load, error banner, batch queue
   *  all apply). */
  onAddFiles: (paths: string[]) => void;
  /** The directory leg of the add-data entry (#1708): the pane's tracked
   *  directory verdict (ADR-0156 LoadOutcome routing) -- the immediate
   *  face, so no staging and no seed-back ride this callback. */
  onAddDirectory: (path: string) => void;
}) {
  const intl = useIntl();
  const [resultsExpanded, setResultsExpanded] = useState(false);
  const [datasetsExpanded, setDatasetsExpanded] = useState(false);
  const isEmpty = recentResults.length === 0 && datasets.length === 0;

  if (isEmpty) {
    // The all-empty face (issue #792's card, re-homed under the start
    // tab's namespace keys): the whole tab IS the add-data card.
    return (
      <section className={PANEL_CARD_BASE}>
        <WorkingSetEmptyState
          onAddFiles={onAddFiles}
          onAddDirectory={onAddDirectory}
          loading={busy}
        />
      </section>
    );
  }

  const shownResults = resultsExpanded ? recentResults : recentResults.slice(0, START_SECTION_LIMIT);
  // The active row is exempt from the cap (#1696): it is usually the newest
  // result -- the deepest row in insertion order -- so the tail cap would
  // fold exactly the row the leading icon's teal marks. Beyond the window
  // it takes the window's last slot (the displaced row folds with the
  // rest); the visible count and the view-more arithmetic stay untouched.
  const cappedDatasets = datasets.slice(0, START_SECTION_LIMIT);
  const activeIndex = datasets.findIndex((d) => d.reference_name === activeName);
  let shownDatasets = datasetsExpanded ? datasets : cappedDatasets;
  if (!datasetsExpanded && activeIndex >= START_SECTION_LIMIT) {
    shownDatasets = [...cappedDatasets.slice(0, START_SECTION_LIMIT - 1), datasets[activeIndex]];
  }
  const hiddenResults = recentResults.length - shownResults.length;
  const hiddenDatasets = datasets.length - shownDatasets.length;

  return (
    <div className="flex flex-col gap-4">
      {recentResults.length > 0 && (
        <section
          aria-label={intl.formatMessage({ id: "session.start.recentResults", defaultMessage: "Recent results ({count})" }, { count: recentResults.length })}
        >
          <h3 className={cn(SECTION_TITLE_CLASS, "mb-1")}>
            <FormattedMessage
              id="session.start.recentResults"
              defaultMessage="Recent results ({count})"
              values={{ count: recentResults.length }}
            />
          </h3>
          <ul className="flex flex-col gap-0.5">
            {shownResults.map((r) => (
              <li key={r.referenceName}>
                <button
                  type="button"
                  className={START_ROW_CLASS}
                  onClick={() => openResultTab(r.referenceName)}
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
          {/* The toggle rides the section OVERFLOWING the cap (not the
              hidden count): it must stay mounted while expanded so the
              collapse leg (收起) stays reachable. */}
          {recentResults.length > START_SECTION_LIMIT && (
            <ViewMoreToggle
              expanded={resultsExpanded}
              hiddenCount={hiddenResults}
              onToggle={() => setResultsExpanded((e) => !e)}
            />
          )}
        </section>
      )}
      {datasets.length > 0 ? (
        <section
          aria-label={intl.formatMessage({ id: "session.start.workingSet", defaultMessage: "Working set ({count})" }, { count: datasets.length })}
        >
          {/* The add-data trigger rides the title row (#1708), the left
              sidebar's section-head posture: the row is the hover/focus
              group that reveals the plus trigger. */}
          <div className="group mb-1 flex items-center gap-0.5">
            <h3 className={cn(SECTION_TITLE_CLASS, "min-w-0 flex-1")}>
              <FormattedMessage
                id="session.start.workingSet"
                defaultMessage="Working set ({count})"
                values={{ count: datasets.length }}
              />
            </h3>
            <StartAddDataEntry
              icon
              onAddFiles={onAddFiles}
              onAddDirectory={onAddDirectory}
              disabled={busy}
            />
          </div>
          {/* The WorkingSetList rows verbatim (#1689): row click opens the
              dataset's tab, the pill carries the management actions, and the
              dialogs (rename / delete + impact preview) mount with the
              list. The slice caps the index view; management + the full
              inventory stay intact (an open tab never removes its row). */}
          <WorkingSetList
            sessionId={sessionId}
            datasets={shownDatasets}
            activeName={activeName}
            onSelect={openDatasetTab}
            onRename={onRename}
            onReplace={onReplace}
            onDelete={onDelete}
            onDiscard={onDiscard}
            loading={busy}
          />
          {datasets.length > START_SECTION_LIMIT && (
            <ViewMoreToggle
              expanded={datasetsExpanded}
              hiddenCount={hiddenDatasets}
              onToggle={() => setDatasetsExpanded((e) => !e)}
            />
          )}
        </section>
      ) : (
        <section aria-label={intl.formatMessage({ id: "session.start.workingSet", defaultMessage: "Working set ({count})" }, { count: 0 })}>
          {/* The working set is empty while the session already has results:
              the title row + plus trigger is the whole section -- the same
              head-action posture as the populated face (#1708). */}
          <div className="group flex items-center gap-0.5">
            <h3 className={cn(SECTION_TITLE_CLASS, "min-w-0 flex-1")}>
              <FormattedMessage
                id="session.start.workingSet"
                defaultMessage="Working set ({count})"
                values={{ count: 0 }}
              />
            </h3>
            <StartAddDataEntry
              icon
              onAddFiles={onAddFiles}
              onAddDirectory={onAddDirectory}
              disabled={busy}
            />
          </div>
        </section>
      )}
    </div>
  );
}

// The section's view-more / show-less toggle (#1689): a quiet text row under
// the entries, naming how many are folded. One shape for both sections.
function ViewMoreToggle({
  expanded,
  hiddenCount,
  onToggle,
}: {
  expanded: boolean;
  hiddenCount: number;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      className="mt-0.5 flex items-center gap-1 rounded-md px-2 py-1 text-xs text-muted-foreground hover:bg-transit hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
      onClick={onToggle}
    >
      {expanded ? (
        <>
          <ChevronUp className="h-3 w-3" aria-hidden />
          <FormattedMessage id="session.start.viewLess" defaultMessage="Show less" />
        </>
      ) : (
        <>
          <ChevronDown className="h-3 w-3" aria-hidden />
          <FormattedMessage
            id="session.start.viewMore"
            defaultMessage="View more ({count})"
            values={{ count: hiddenCount }}
          />
        </>
      )}
    </button>
  );
}
