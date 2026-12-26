import { useState, type ReactNode } from "react";
import { FormattedMessage, useIntl, type IntlShape } from "react-intl";
import { Check, TriangleAlert } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { FoldToggle } from "./FoldToggle";
import { TraceList } from "./TraceList";
import { TraceSummaryFold } from "./TraceSummaryFold";
import { countFailedCalls, foldLabel, summaryLanguage } from "./turn-visual";
import type { OperationKind } from "../../types/approval";
import type { TraceEntry } from "../../types/thread";

// The landed-stats badge (issue #1621): a successful write/edit row's
// `+N −M` -- monospace at the muted tier, diff-colored, each part
// aria-labeled so the counts read without color. A write carries no
// removed count (an overwrite is not a diff -- `+N` names the lines
// landed), so `−M` renders only when the entry has one; every other row
// type and a failed call carry no stats on the wire and render none.
function WriteStatsBadge({ entry }: { entry: TraceEntry }) {
  const intl = useIntl();
  if (entry.lines_added === undefined) return null;
  return (
    <span className="inline-flex shrink-0 items-center gap-1 font-mono text-xs">
      <span
        className="text-green-600 dark:text-green-400"
        role="img"
        aria-label={intl.formatMessage({
          id: "thread.trace.linesAddedAria",
          defaultMessage: "Added {count, plural, one {# line} other {# lines}}",
        }, { count: entry.lines_added })}
      >
        +{entry.lines_added}
      </span>
      {entry.lines_removed !== undefined && (
        <span
          className="text-destructive"
          role="img"
          aria-label={intl.formatMessage({
            id: "thread.trace.linesRemovedAria",
            defaultMessage: "Removed {count, plural, one {# line} other {# lines}}",
          }, { count: entry.lines_removed })}
        >
          −{entry.lines_removed}
        </span>
      )}
    </span>
  );
}

// The trace-row rendering family (ADR-0078, issue #297), extracted from
// TraceView so the delegation sub-trace panel can reuse the rows without a
// circular import: the panel composes rows, and the panel body is injected
// by the caller (TraceView / TurnCard), never imported here. The row owns
// the sub-trace fold itself (issue #1355): the toggle rides the summary
// line's tail, the injected body renders beneath the row while open. The
// operation badge + glyph helpers ride along -- LiveRow (still in
// TraceView) and the rows share them.

// The operation badge (ADR-0083): a compact i18n label per OperationKind.
// Presentation only -- the gateway does not branch on it. Exhaustiveness
// guard mirrors the Rust match: types/approval.ts is the hand-maintained
// mirror, so the never check stands in for the compiler.
function operationLabel(intl: IntlShape, kind: OperationKind): string {
  switch (kind) {
    case "read":
      return intl.formatMessage({ id: "thread.trace.op.read", defaultMessage: "read" });
    case "write":
      return intl.formatMessage({ id: "thread.trace.op.write", defaultMessage: "write" });
    case "execute":
      return intl.formatMessage({ id: "thread.trace.op.execute", defaultMessage: "execute" });
    case "network":
      return intl.formatMessage({ id: "thread.trace.op.network", defaultMessage: "network" });
    default: {
      const unhandled: never = kind;
      throw new Error(`unhandled operation kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

export function OperationBadge({ kind }: { kind: OperationKind }) {
  const intl = useIntl();
  // Neutral outline: the badge names the category, the row's success glyph
  // carries the good/bad signal (a colored badge per kind would compete with
  // the outcome encoding, ADR-0047).
  return (
    <Badge variant="outline" className="op-badge shrink-0 px-1 py-0 text-xs font-normal">
      {operationLabel(intl, kind)}
    </Badge>
  );
}

// The success/failure glyph at a row's head: Check (muted) on success,
// TriangleAlert (destructive) on failure. The aria-label names the outcome so
// the row is legible without color (ADR-0047 not-color-alone).
function SuccessGlyph({ success }: { success: boolean }) {
  const intl = useIntl();
  return success ? (
    <span
      className="trace-success inline-flex w-3.5 h-3.5 shrink-0 items-center justify-center text-muted-foreground"
      role="img"
      aria-label={intl.formatMessage({
        id: "thread.trace.successAria",
        defaultMessage: "Call succeeded",
      })}
    >
      <Check aria-hidden="true" className="w-3.5 h-3.5" />
    </span>
  ) : (
    <span
      className="trace-failure inline-flex w-3.5 h-3.5 shrink-0 items-center justify-center text-destructive"
      role="img"
      aria-label={intl.formatMessage({
        id: "thread.trace.failureAria",
        defaultMessage: "Call failed",
      })}
    >
      <TriangleAlert aria-hidden="true" className="w-3.5 h-3.5" />
    </span>
  );
}

// One round's step fold (ADR-0078's folding discipline): the fold head
// speaks the round's work mix (the per-tool counts, foldLabel in
// turn-visual.ts) so a rail scan shows which tools a round ran without
// expanding; the rows mount only while expanded. Shared by the settled
// main trace's round adapter (TurnCard) and the delegation sub-trace's
// rounds (issue #1355) so the two faces cannot drift; `renderSubTrace` is
// the delegation panel injection (issue #934) -- the sub-face passes none.
// The live exchange's sealed round blocks (#1656) mount the same head via
// the same function.
// The failed-call count token shared by the trace fold head and the live
// activity line head: destructive tone, same ×N form as the tool counts.
export function FailedCount({ count }: { count: number }) {
  const intl = useIntl();
  if (count <= 0) return null;
  return (
    <span className="trace-failed-count text-destructive">
      {intl.formatMessage(
        { id: "thread.trace.failedCount", defaultMessage: "failed ×{count}" },
        { count },
      )}
    </span>
  );
}

// The step fold's head label, shared by the settled step fold and the live
// sealed round block (#1656): the per-tool counts plus, when any call failed,
// a destructive-colored failed-call count at the tail (same ×N form). The
// count stays an inline text node (the button's accessible name still carries
// it).
export function FoldLabel({
  calls,
}: {
  calls: ReadonlyArray<{ name: string; success: boolean }>;
}) {
  const intl = useIntl();
  const failed = countFailedCalls(calls);
  return (
    <span>
      {foldLabel(intl, calls)}
      {failed > 0 && (
        <>
          {" · "}
          <FailedCount count={failed} />
        </>
      )}
    </span>
  );
}

export function TraceStepFold({
  calls,
  renderSubTrace,
}: {
  calls: ReadonlyArray<TraceEntry>;
  renderSubTrace?: (entry: TraceEntry) => ReactNode;
}) {
  const [stepsExpanded, setStepsExpanded] = useState(false);
  if (calls.length === 0) return null;
  return (
    <>
      <FoldToggle
        hookClass="trace-toggle"
        expanded={stepsExpanded}
        onToggle={() => setStepsExpanded((v) => !v)}
        className="text-[13px]"
      >
        <FoldLabel calls={calls} />
      </FoldToggle>
      {stepsExpanded && (
        <TraceRowList entries={calls} renderSubTrace={renderSubTrace} />
      )}
    </>
  );
}

// One completed trace entry (the expanded trace of a settled turn, or a
// settled live row). Tool name + operation badge + argument summary, with the
// failure excerpt beneath (the cross-turn retrospection anchor, ADR-0078).
// The summary is agent-generated layer-4 content and passes through in a
// monospace face (it IS the SQL / reference the call ran). `afterName` is
// the live card's resolved-approval badge slot (a settled TurnRecord trace
// has no approval chrome -- the persisted entries carry the call alone);
// `subTrace` is the delegation row's inline panel body (issue #934, inlined
// by #1355) -- the row stays one line with the fold toggle at its tail, and
// the body renders full width beneath the row while open.
export function TraceRow({
  entry,
  afterName = null,
  subTrace = null,
}: {
  entry: TraceEntry;
  afterName?: ReactNode;
  subTrace?: ReactNode;
}) {
  const [subOpen, setSubOpen] = useState(false);
  const intl = useIntl();
  // The failure anchor's text (issue #1610): the full model-visible error
  // text when the entry carries one, the bounded excerpt when it does not
  // (pre-#1610 records, no-text arms) -- one anchor face, two depths.
  const failureText = entry.failure_detail ?? entry.result_excerpt;
  // The gate lives here, once: a row whose entry carries no sub-rounds (or
  // whose caller supplied no body) renders neither the toggle nor the panel,
  // so the callers inject the body unconditionally over their row lists.
  const hasSubTrace = subTrace !== null && (entry.sub_rounds?.length ?? 0) > 0;
  return (
    <li className="trace-row flex items-start gap-1.5 py-0.5 text-xs">
      <span className="mt-px">
        <SuccessGlyph success={entry.success} />
      </span>
      <div className="min-w-0 flex-1">
        {/* Inline fold recovery (issue #826): the truncated line grows an
         * expand block under the row on chevron click; the failure excerpt
         * stays the cross-turn retrospection anchor below it. */}
        <TraceSummaryFold
          summary={entry.summary}
          summaryDetail={entry.summary_detail}
          summaryClassName="trace-summary"
          summaryLang={summaryLanguage(entry.name)}
          resultExcerpt={
            entry.success && entry.result_excerpt !== "" ? entry.result_excerpt : undefined
          }
          replacements={entry.replacements}
          head={(
            <>
              {/* Tool name truncates with the row's summary family
                  (#826) and the approval card's cap (#872): an external
                  tool's server prefix + name can outrun the narrow column,
                  and shrink-0 used to shove the summary and badges out
                  (issue #874). */}
              <span className="trace-name font-medium min-w-0 truncate">{entry.name}</span>
              <OperationBadge kind={entry.operation_kind} />
              <WriteStatsBadge entry={entry} />
              {afterName}
              {hasSubTrace && (
                // stopPropagation: the toggle sits inside the row head's
                // summary-fold line (the whole line toggles the summary's
                // expand block); folding the sub-trace is a different
                // action and must not also fold the summary.
                <span onClick={(e) => e.stopPropagation()}>
                  <FoldToggle
                    hookClass="subtrace-toggle"
                    className="mt-0 text-[13px]"
                    expanded={subOpen}
                    onToggle={() => setSubOpen((v) => !v)}
                  >
                    <FormattedMessage
                      id="thread.trace.viewSubtrace"
                      defaultMessage="Sub-agent trace"
                    />
                  </FoldToggle>
                </span>
              )}
            </>
          )}
        />
        {/* The failure anchor is the cross-turn retrospection surface
         * (ADR-0078, full text since #1610): visible without a click,
         * destructive-styled, and height-capped since #1604 so a multi-KB
         * error cannot push the whole screen out of view (the thinking
         * fold's cap face and its #1363 keyboard-reachable region posture).
         * It renders the model-visible failure text whole when the entry
         * carries one (#1610) and falls back to the bounded excerpt for
         * pre-#1610 records and no-text arms. A success never renders here
         * anymore (#1604) -- the one success excerpt the projections keep,
         * the capped delegation report's truncation notice (issue #1047),
         * folds into the summary expand block above. */}
        {!entry.success && failureText !== "" && (
          <span
            className="trace-excerpt block whitespace-pre-wrap break-words text-xs max-h-48 overflow-y-auto text-destructive"
            tabIndex={0}
            role="region"
            aria-label={intl.formatMessage({
              id: "thread.trace.excerptAria",
              defaultMessage: "Error excerpt",
            })}
          >
            {failureText}
          </span>
        )}
        {/* The expanded panel mounts full width beneath the row; unmounting
         * on fold -- and on the settle swap, which rebuilds the row -- is
         * the known limitation recorded on the issue (#1355). */}
        {hasSubTrace && subOpen && subTrace}
      </div>
    </li>
  );
}

// The expanded tool-call chain of a settled turn (ADR-0078): rendered beneath
// the turn head when the card is expanded, hidden (not unmounted data -- the
// TurnRecord carries it) when collapsed. The chrome rides the shared
// TraceList so the live exchange's row list renders identically (issue #620).
// `renderSubTrace` is the delegation panel-body injection (issues #934,
// #1355): the callers supply it for every row -- TraceRow itself gates on
// the entry's sub-rounds (see hasSubTrace above) -- and the sub-trace
// panel passes none (a sub-agent's calls never carry their own
// sub-trace).
export function TraceRowList({
  entries,
  renderSubTrace,
}: {
  entries: ReadonlyArray<TraceEntry>;
  renderSubTrace?: (entry: TraceEntry) => ReactNode;
}) {
  return (
    <TraceList>
      {entries.map((entry, i) => (
        // The trace is append-only within a turn and never reordered, so the
        // index is a stable key (the same YAGNI call the thread makes).
        <TraceRow
          key={i}
          entry={entry}
          subTrace={renderSubTrace?.(entry) ?? null}
        />
      ))}
    </TraceList>
  );
}
