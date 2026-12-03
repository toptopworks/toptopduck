import { useState } from "react";
import { useIntl, FormattedMessage } from "react-intl";
import { ChevronDown, ChevronUp } from "lucide-react";
import { WorkingSetEmptyState } from "../components/dataset/WorkingSetEmptyState";
import { WorkingSetList } from "../components/dataset/WorkingSetList";
import { StartAddDataEntry } from "../components/dataset/StartAddDataEntry";
import { cn } from "../lib/utils";
import type { WorkingSetRow } from "../types/dataset";

// The start tab (ADR-0155, calibrated by #1689 and #1717): the session's
// permanent content index -- what in this session can be opened, and the
// management actions for it. The index splits on provenance into two
// mutually exclusive sections: results (materialized) and sources (every
// other origin). Both read the SAME working-set snapshot and reuse the
// working-set row component, so one reference never appears twice and the
// management faces cannot drift. Sections cap at START_SECTION_LIMIT rows
// behind a view-more toggle; titles count the whole index independently.

/** The section cap: each index section shows this many rows before folding
 *  the tail behind the view-more toggle (#1689). */
export const START_SECTION_LIMIT = 8;

/** Panel-card chrome shared by the all-empty face (issue #184 + #222):
 *  bg-card + border + rounded-lg + p-4 carry the surface (ADR-0067 (1) .panel
 *  layout hook + visual utility); shadow-sm shares the elevation language of
 *  the floating dialog / popover layer (Tailwind scale, no new token,
 *  ADR-0067 (2)). Defined here since #1689 retired the master-detail host
 *  that used to export it. */
const PANEL_CARD_BASE = "panel bg-card border rounded-lg shadow-sm p-4";

const SECTION_TITLE_CLASS = "text-xs font-medium uppercase tracking-wide text-muted-foreground";

export function RightSidebarStart({
  sessionId,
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
  /** Session addressing for the delete / discard dialogs' impact previews
   *  (the pane-hosted seam's session; WorkingSetList renders the confirms). */
  sessionId: string;
  /** The session's working-set read slice (the pane's `datasets`). The index
   *  splits it on provenance (#1717): materialized rows are the results
   *  section, every other row is the sources section. */
  datasets: WorkingSetRow[];
  /** The ACTIVE dataset (server truth): bolds its row's label and exempts it
   *  from the results-section cap (#1696). The sources section never carries
   *  the active state. */
  activeName: string | null;
  /** The pane's execution-window gate (ADR-0040): a turn or mutation in
   *  flight locks source additions and management actions, same as the
   *  composer's + entry. */
  busy?: boolean;
  /** A result row click: open (or focus) that result's instance tab. */
  openResultTab: (referenceName: string) => void;
  /** A source row click, and a result row's details action: open (or focus)
   *  that dataset's instance tab (the schema / privacy face). */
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
  const [sourcesExpanded, setSourcesExpanded] = useState(false);
  // The provenance split (#1717): results are the materialized rows, sources
  // are every other origin. The working set arrives oldest-first (manifest
  // insertion order), so each section reverses to newest-first.
  const results = datasets.filter((d) => d.provenance === "materialized").reverse();
  const sources = datasets.filter((d) => d.provenance !== "materialized").reverse();
  const isEmpty = datasets.length === 0;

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

  const cappedResults = results.slice(0, START_SECTION_LIMIT);
  // The active row is exempt from the results cap (#1696): it is usually the
  // newest result -- the first row after the reverse -- but the exemption
  // holds wherever it sits. Beyond the window it takes the window's last
  // slot (the displaced row folds with the rest); the visible count and the
  // view-more arithmetic stay untouched.
  const activeIndex = results.findIndex((d) => d.reference_name === activeName);
  let shownResults = resultsExpanded ? results : cappedResults;
  if (!resultsExpanded && activeIndex >= START_SECTION_LIMIT) {
    shownResults = [...cappedResults.slice(0, START_SECTION_LIMIT - 1), results[activeIndex]];
  }
  const shownSources = sourcesExpanded ? sources : sources.slice(0, START_SECTION_LIMIT);
  const hiddenResults = results.length - shownResults.length;
  const hiddenSources = sources.length - shownSources.length;

  return (
    <div className="flex flex-col gap-4">
      {results.length > 0 && (
        <section
          aria-label={intl.formatMessage({ id: "session.start.results", defaultMessage: "Results ({count})" }, { count: results.length })}
        >
          <h3 className={cn(SECTION_TITLE_CLASS, "mb-1")}>
            <FormattedMessage
              id="session.start.results"
              defaultMessage="Results ({count})"
              values={{ count: results.length }}
            />
          </h3>
          {/* The result rows reuse the working-set row verbatim: the select
              button opens the result tab, the details action opens the
              dataset tab (schema / privacy), and the pill / context menu
              carry rename + discard (rowActions' materialized arm). The
              source-only actions stay absent because the handlers are not
              passed. */}
          <WorkingSetList
            sessionId={sessionId}
            datasets={shownResults}
            activeName={activeName}
            onSelect={openResultTab}
            onOpenDetails={openDatasetTab}
            onRename={onRename}
            onDiscard={onDiscard}
            loading={busy}
          />
          {/* The toggle rides the section OVERFLOWING the cap (not the
              hidden count): it must stay mounted while expanded so the
              collapse leg (收起) stays reachable. */}
          {results.length > START_SECTION_LIMIT && (
            <ViewMoreToggle
              expanded={resultsExpanded}
              hiddenCount={hiddenResults}
              onToggle={() => setResultsExpanded((e) => !e)}
            />
          )}
        </section>
      )}
      {sources.length > 0 ? (
        <section
          aria-label={intl.formatMessage({ id: "session.start.sources", defaultMessage: "Sources ({count})" }, { count: sources.length })}
        >
          {/* The add-data trigger rides the title row (#1708), the left
              sidebar's section-head posture: the row is the hover/focus
              group that reveals the plus trigger. */}
          <div className="group mb-1 flex items-center gap-0.5">
            <h3 className={cn(SECTION_TITLE_CLASS, "min-w-0 flex-1")}>
              <FormattedMessage
                id="session.start.sources"
                defaultMessage="Sources ({count})"
                values={{ count: sources.length }}
              />
            </h3>
            <StartAddDataEntry
              icon
              onAddFiles={onAddFiles}
              onAddDirectory={onAddDirectory}
              disabled={busy}
            />
          </div>
          {/* Source rows: the select button opens the dataset tab, the pill /
              context menu carry rename + replace + delete (rowActions' source
              arms). The active state stays off -- it belongs to the results
              section (#1696). */}
          <WorkingSetList
            sessionId={sessionId}
            datasets={shownSources}
            activeName={null}
            onSelect={openDatasetTab}
            onRename={onRename}
            onReplace={onReplace}
            onDelete={onDelete}
            loading={busy}
          />
          {sources.length > START_SECTION_LIMIT && (
            <ViewMoreToggle
              expanded={sourcesExpanded}
              hiddenCount={hiddenSources}
              onToggle={() => setSourcesExpanded((e) => !e)}
            />
          )}
        </section>
      ) : (
        <section aria-label={intl.formatMessage({ id: "session.start.sources", defaultMessage: "Sources ({count})" }, { count: 0 })}>
          {/* The sources index is empty while the session already has
              results: the title row + plus trigger is the whole section --
              the same head-action posture as the populated face (#1708). */}
          <div className="group flex items-center gap-0.5">
            <h3 className={cn(SECTION_TITLE_CLASS, "min-w-0 flex-1")}>
              <FormattedMessage
                id="session.start.sources"
                defaultMessage="Sources ({count})"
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
