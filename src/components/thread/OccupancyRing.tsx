import { useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";

import { cn } from "@/lib/utils";
import { Tooltip, TooltipContent, TooltipTrigger } from "../ui/tooltip";
import { Popover, PopoverContent, PopoverTrigger } from "../ui/popover";
import {
  StatDialogContent,
  StatDialogRows,
  STAT_PILL_BASE,
  STAT_PILL_CLASS,
  type StatDialogRow,
} from "./StatDialogContent";
import { STAT_DIALOG_POPOVER_PROPS } from "./statDialogSkin";
import { formatPercent, formatTokens, percentRatio } from "./tokenFormat";
import { CATEGORY_PALETTE } from "../../theme/vega-theme";
import type {
  OccupancySnapshot,
  ThreadEntry,
} from "../../types/thread";

// The composer dock's context pill (ADR-0164 Decision 4, revising ADR-0130
// Decision 1's position and the "click opens a dialog" rejection): a ring +
// percentage reading whose every state maps an evidence shape, never a
// guess:
// - FULL pill: the snapshot carries a window (a channel-reported one, or
//   the backend's catalog stamp off the serving model, #1290) -- ring arc +
//   percentage, warning above 70%, danger above 90%; hover opens the
//   full-sentence tooltip, click opens the dialog (floored percentage in
//   the header, `used / limit` scope with no `~`, a 4px single-color bar
//   sized at the exact percentage). The hover tooltip is disabled while
//   the dialog is open.
// - HOLLOW pill: numerator only (a reading landed, no window) -- the track
//   renders, no arc, no invented percentage, no click; hover keeps the
//   existing "context window unknown" tooltip.
// - NOT RENDERED: no reading ever landed (the channel stayed fail-closed).
// Numbers ride the fixed K/M scale (ADR-0130 Decision 5).

/** Above this filled fraction the arc takes the warning color. */
const WARNING_THRESHOLD = 0.7;
/** Above this filled fraction the arc takes the danger color. */
const DANGER_THRESHOLD = 0.9;
/** The ring's SVG geometry (16px viewBox, r=6, 2px stroke). */
const RING_RADIUS = 6;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;
/** The smallest visible width a non-zero breakdown segment gets (#1837). */
const MIN_SEGMENT_WIDTH = "2px";

/** The three request-composition buckets in display order (#1837): the
 * segment fill and the legend swatch read the same chart-palette color, so
 * the two can never drift. */
const BREAKDOWN_BUCKETS = [
  { key: "system_tokens", color: CATEGORY_PALETTE[0] },
  { key: "tools_tokens", color: CATEGORY_PALETTE[1] },
  { key: "message_tokens", color: CATEGORY_PALETTE[2] },
] as const;

export type OccupancyRingProps = {
  /** The timeline the reading derives from. Empty /
   * null (cold start, no active session) renders nothing. */
  entries: readonly ThreadEntry[] | null;
  /** The live snapshot's occupancy (ADR-0164 Decision 7): while a turn is in
   * flight it supersedes the settled timeline's latest reading; null when
   * no snapshot carries one. */
  liveOccupancy?: OccupancySnapshot | null;
};

/** The latest occupancy reading in the timeline (the freshest measurement
 * wins -- a later turn without one does not erase it, an occupancy reading
 * is a reference figure, not a per-turn invariant). */
function latestOccupancy(entries: readonly ThreadEntry[]): OccupancySnapshot | null {
  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i];
    if (entry.entry === "Turn" && entry.data.occupancy != null) {
      return entry.data.occupancy;
    }
  }
  return null;
}

export function OccupancyRing({ entries, liveOccupancy = null }: OccupancyRingProps) {
  const intl = useIntl();
  const [open, setOpen] = useState(false);
  const [tipOpen, setTipOpen] = useState(false);
  if (entries == null) return null;
  const occupancy = liveOccupancy ?? latestOccupancy(entries);
  // No reading ever reported: no pill at all (the not-rendered state).
  if (occupancy == null) return null;
  // The denominator rides the snapshot itself (a channel-reported window
  // or the backend's catalog stamp, #1290); a non-positive window is the
  // no-window shape, never a divide-by hazard.
  const limit = occupancy.limit != null && occupancy.limit > 0 ? occupancy.limit : null;

  if (limit == null) {
    // The non-clickable span still carries the reading itself: the tooltip
    // is hover-only, so without the figure in the accessible name a
    // keyboard or screen-reader user never meets the used-tokens value.
    const hollowLabel = intl.formatMessage(
      {
        id: "thread.occupancy.hollow",
        defaultMessage: "{n} tokens used · context window unknown",
      },
      { n: formatTokens(occupancy.tokens, intl) },
    );
    return (
      <Tooltip>
        <TooltipTrigger asChild>
          <span role="img" aria-label={hollowLabel} className={STAT_PILL_BASE}>
            <RingGlyph filled={null} />
          </span>
        </TooltipTrigger>
        <TooltipContent side="top">
          <FormattedMessage
            id="thread.occupancy.hollow"
            defaultMessage="{n} tokens used · context window unknown"
            values={{ n: formatTokens(occupancy.tokens, intl) }}
          />
        </TooltipContent>
      </Tooltip>
    );
  }

  const pct = formatPercent(occupancy.tokens, limit);
  const exactPct = percentRatio(occupancy.tokens, limit);
  // Normalized once here (limit is positive past the no-window guard):
  // RingGlyph receives the finished fraction and never re-derives it.
  const filled = Math.min(1, occupancy.tokens / limit);
  const usedText = formatTokens(occupancy.tokens, intl);
  const limitText = formatTokens(limit, intl);
  // #1837: the heuristic composition rides the snapshot only when the
  // built-in loop stamped it; absent = P1's single-color bar, no rows.
  const breakdown = occupancy.breakdown ?? null;
  const breakdownSegments =
    breakdown == null
      ? []
      : BREAKDOWN_BUCKETS.flatMap((bucket) => {
          const tokens = Math.max(0, breakdown[bucket.key]);
          return tokens > 0 ? [{ ...bucket, tokens }] : [];
        });
  const breakdownRows: StatDialogRow[] =
    breakdown == null
      ? []
      : [
          {
            key: "system_tokens",
            label: intl.formatMessage({
              id: "thread.occupancy.breakdown.system",
              defaultMessage: "System prompt",
            }),
            swatch: BREAKDOWN_BUCKETS[0].color,
            value: `~${formatTokens(Math.max(0, breakdown.system_tokens), intl)}`,
          },
          {
            key: "tools_tokens",
            label: intl.formatMessage({
              id: "thread.occupancy.breakdown.tools",
              defaultMessage: "Tool definitions",
            }),
            swatch: BREAKDOWN_BUCKETS[1].color,
            value: `~${formatTokens(Math.max(0, breakdown.tools_tokens), intl)}`,
          },
          {
            key: "message_tokens",
            label: intl.formatMessage({
              id: "thread.occupancy.breakdown.messages",
              defaultMessage: "Messages",
            }),
            swatch: BREAKDOWN_BUCKETS[2].color,
            value: `~${formatTokens(Math.max(0, breakdown.message_tokens), intl)}`,
          },
        ];
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (next) setTipOpen(false);
      }}
    >
      <Tooltip
        open={tipOpen && !open}
        onOpenChange={(next) => {
          if (!open) setTipOpen(next);
        }}
      >
        <TooltipTrigger asChild>
          <PopoverTrigger asChild>
            <button
              type="button"
              aria-label={intl.formatMessage({
                id: "thread.occupancy.ariaLabel",
                defaultMessage: "Context occupancy",
              })}
              className={cn(STAT_PILL_CLASS, open && "bg-transit text-foreground")}
            >
              <RingGlyph filled={filled} />
              <span className="tabular-nums">{pct}%</span>
            </button>
          </PopoverTrigger>
        </TooltipTrigger>
        <TooltipContent side="top">
          <FormattedMessage
            id="thread.occupancy.main"
            defaultMessage="{pct}% · {used} / {limit} of context used"
            values={{ pct, used: usedText, limit: limitText }}
          />
        </TooltipContent>
      </Tooltip>
      <PopoverContent
        {...STAT_DIALOG_POPOVER_PROPS}
        className="w-[264px] max-w-[calc(100vw_-_24px)] rounded-lg p-3 text-xs leading-5"
      >
        <StatDialogContent
          icon={<RingGlyph filled={filled} />}
          title={intl.formatMessage(
            {
              id: "thread.stats.occupancyTitle",
              defaultMessage: "Context used {pct}%",
            },
            { pct },
          )}
          scope={`${usedText} / ${limitText}`}
        >
          <div
            role="progressbar"
            aria-label={intl.formatMessage({
              id: "thread.occupancy.ariaLabel",
              defaultMessage: "Context occupancy",
            })}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={Math.floor(exactPct)}
            aria-valuetext={`${pct}%`}
            className="h-1 w-full overflow-hidden rounded-full bg-muted"
          >
            {breakdown != null ? (
              exactPct > 0 && breakdownSegments.length > 0 ? (
                <div
                  className="flex h-full gap-px overflow-hidden"
                  style={{ width: `${exactPct}%` }}
                >
                  {breakdownSegments.map((segment) => (
                    <div
                      key={segment.key}
                      style={{
                        flexGrow: segment.tokens,
                        flexBasis: 0,
                        minWidth: MIN_SEGMENT_WIDTH,
                        backgroundColor: segment.color,
                      }}
                    />
                  ))}
                </div>
              ) : null
            ) : (
              <div
                className="h-full rounded-full bg-primary"
                style={{ width: `${exactPct}%` }}
              />
            )}
          </div>
          {breakdown != null && (
            <div className="mt-2">
              <StatDialogRows rows={breakdownRows} />
            </div>
          )}
        </StatDialogContent>
      </PopoverContent>
    </Popover>
  );
}

/** The pure glyph: a 16px ring. `filled` is the normalized occupancy
 * fraction computed at the caller's guard -- null renders the hollow
 * track (no arc, never a guessed denominator). */
function RingGlyph({ filled }: { filled: number | null }) {
  const arcColor =
    filled == null
      ? undefined
      : filled > DANGER_THRESHOLD
        ? "var(--destructive)"
        : filled > WARNING_THRESHOLD
          ? "var(--warning)"
          : "var(--primary)";
  return (
    <svg viewBox="0 0 16 16" className="size-3.5" aria-hidden="true">
      <circle
        cx="8"
        cy="8"
        r={RING_RADIUS}
        fill="none"
        strokeWidth="2"
        className="stroke-border"
      />
      {filled != null && (
        <circle
          cx="8"
          cy="8"
          r={RING_RADIUS}
          fill="none"
          strokeWidth="2"
          stroke={arcColor}
          strokeLinecap="round"
          strokeDasharray={`${filled * RING_CIRCUMFERENCE} ${RING_CIRCUMFERENCE}`}
          transform="rotate(-90 8 8)"
        />
      )}
    </svg>
  );
}
