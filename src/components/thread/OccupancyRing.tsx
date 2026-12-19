import { useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";

import { cn } from "@/lib/utils";
import { Tooltip, TooltipContent, TooltipTrigger } from "../ui/tooltip";
import { Popover, PopoverContent, PopoverTrigger } from "../ui/popover";
import { STAT_PILL_BASE, STAT_PILL_CLASS } from "./StatDialogContent";
import { STAT_DIALOG_POPOVER_PROPS } from "./statDialogSkin";
import { formatPercent, formatTokens, percentRatio } from "./tokenFormat";
import type { OccupancySnapshot, ThreadEntry } from "../../types/thread";

// The composer dock's context pill (ADR-0164 Decision 4, revising ADR-0130
// Decision 1's position and the "click opens a dialog" rejection): a ring +
// percentage reading whose every state maps an evidence shape, never a
// guess:
// - FULL pill: the snapshot carries a window (a channel-reported one, or
//   the backend's catalog stamp off the serving model, #1290) -- ring arc +
//   percentage, warning above 70%, danger above 90%; hover opens the
//   full-sentence tooltip, click opens the dialog (floored percentage in
//   the header, `used / limit` scope with no `~`, a 4px bar sized at the
//   exact percentage, segmented by the optional heuristic composition and
//   paired with three `~` legend rows). The hover tooltip is disabled while
//   the dialog is open.
// - HOLLOW pill: numerator only (a reading landed, no window) -- the track
//   renders, no arc, no invented percentage, no click; hover keeps the
//   existing "context window unknown" tooltip.
// - NOT RENDERED: no reading ever landed (the channel stayed fail-closed).
// Numbers ride the fixed K/M scale (ADR-0130 Decision 5).
//
// The dialog face follows the reference context panel rather than the
// shared StatDialogContent skeleton: 264px / p-3 / 12-20, no title icon or
// divider, a locale sentence split around the reading so the percent keeps
// its own tone, and the composition bar + legend rows reading the same
// mode-invariant `occupancy-*` tokens.

/** Above this filled fraction the arc takes the warning color. */
const WARNING_THRESHOLD = 0.7;
/** Above this filled fraction the arc takes the danger color. */
const DANGER_THRESHOLD = 0.9;
/** The ring's SVG geometry (16px viewBox, r=6, 2px stroke). */
const RING_RADIUS = 6;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;
/** The smallest visible width a non-zero composition segment gets (#1837):
 * 2px, capped at 10% of the segment row. On a low-percentage bar the
 * percent cap keeps the floors from swamping the proportional split and
 * clipping the trailing bucket out of the row. */
const MIN_SEGMENT_WIDTH = "min(2px, 10%)";
/** Marker the localized heading is split on so the reading keeps its own
 * tone while each locale still owns the word order. */
const READING_SLOT = "\u0000";

/** The three composition buckets in display order (#1837): the bar segment
 * and the legend swatch read the same mode-invariant token. */
const BREAKDOWN_BUCKETS = [
  { key: "system_tokens", color: "var(--occupancy-system)" },
  { key: "tools_tokens", color: "var(--occupancy-tools)" },
  { key: "message_tokens", color: "var(--occupancy-messages)" },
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
function latestOccupancy(
  entries: readonly ThreadEntry[],
): OccupancySnapshot | null {
  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i];
    if (entry.entry === "Turn" && entry.data.occupancy != null) {
      return entry.data.occupancy;
    }
  }
  return null;
}

export function OccupancyRing({
  entries,
  liveOccupancy = null,
}: OccupancyRingProps) {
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
  const limit =
    occupancy.limit != null && occupancy.limit > 0 ? occupancy.limit : null;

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
  // built-in loop stamped it; absent = a single fallback segment and no
  // legend rows.
  const breakdown = occupancy.breakdown ?? null;
  const breakdownValues =
    breakdown == null
      ? null
      : BREAKDOWN_BUCKETS.map((bucket) => ({
          ...bucket,
          tokens: Math.max(0, breakdown[bucket.key]),
        }));
  const breakdownTotal =
    breakdownValues?.reduce((sum, bucket) => sum + bucket.tokens, 0) ?? 0;
  // Zero-token buckets are dropped: the 2px floor would otherwise paint a
  // filled sliver over an empty bucket (#1837).
  const segmentBuckets =
    breakdownValues != null && breakdownTotal > 0
      ? breakdownValues.filter((bucket) => bucket.tokens > 0)
      : null;
  const breakdownRows: {
    key: string;
    label: string;
    color: string;
    value: string;
  }[] =
    breakdown == null
      ? []
      : [
          {
            key: "system_tokens",
            label: intl.formatMessage({
              id: "thread.occupancy.breakdown.system",
              defaultMessage: "System prompt",
            }),
            color: BREAKDOWN_BUCKETS[0].color,
            value: `~${formatTokens(Math.max(0, breakdown.system_tokens), intl)}`,
          },
          {
            key: "tools_tokens",
            label: intl.formatMessage({
              id: "thread.occupancy.breakdown.tools",
              defaultMessage: "Tool definitions",
            }),
            color: BREAKDOWN_BUCKETS[1].color,
            value: `~${formatTokens(Math.max(0, breakdown.tools_tokens), intl)}`,
          },
          {
            key: "message_tokens",
            label: intl.formatMessage({
              id: "thread.occupancy.breakdown.messages",
              defaultMessage: "Messages",
            }),
            color: BREAKDOWN_BUCKETS[2].color,
            value: `~${formatTokens(Math.max(0, breakdown.message_tokens), intl)}`,
          },
        ];
  const heading = intl.formatMessage(
    {
      id: "thread.occupancy.heading",
      defaultMessage: "Context used {percent}",
    },
    { percent: READING_SLOT },
  );
  const [headBefore = "", headAfter = ""] = heading
    .split(READING_SLOT)
    .map((part) => part.trim());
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
              className={cn(
                STAT_PILL_CLASS,
                open && "bg-transit text-foreground",
              )}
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
        <div className="flex items-center gap-1.5">
          {headBefore !== "" && (
            <span className="min-w-0 truncate text-muted-foreground">
              {headBefore}
            </span>
          )}
          <span className="shrink-0 font-medium text-foreground tabular-nums">
            {pct}%
          </span>
          {headAfter !== "" && (
            <span className="min-w-0 truncate text-muted-foreground">
              {headAfter}
            </span>
          )}
          <span className="ml-auto shrink-0 font-medium text-foreground tabular-nums">
            {usedText} / {limitText}
          </span>
        </div>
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
          className="mt-2.5 mb-3 flex h-1 w-full gap-px overflow-hidden rounded-full bg-muted"
        >
          {segmentBuckets != null
            ? exactPct > 0 && (
            // The row clips at the exact percent: the capped floors and the
            // 1px gaps can never paint past the exact length, so a tiny
            // percentage stays a near-invisible sliver beside its floored
            // header (#1837).
              <div
                className="flex h-full gap-px overflow-hidden"
                style={{ width: `${exactPct}%` }}
              >
                {segmentBuckets.map((bucket) => (
                  <div
                    key={bucket.key}
                    className="h-full shrink-0 rounded-[1px]"
                    style={{
                      flexGrow: bucket.tokens,
                      flexBasis: 0,
                      minWidth: MIN_SEGMENT_WIDTH,
                      backgroundColor: bucket.color,
                    }}
                  />
                ))}
              </div>
            )
            : exactPct > 0 && (
              <div
                className="h-full shrink-0 rounded-[1px]"
                style={{
                  width: `${exactPct}%`,
                  backgroundColor: "var(--occupancy-system)",
                }}
              />
            )}
        </div>
        {breakdown != null && (
          <dl className="mt-1.5">
            {breakdownRows.map((row) => (
              <div
                key={row.key}
                className="flex items-center justify-between gap-3 py-0.5"
              >
                <dt className="flex min-w-0 items-center gap-1.5 text-foreground">
                  <span
                    aria-hidden="true"
                    className="inline-block size-2 shrink-0 rounded-[2px]"
                    style={{ backgroundColor: row.color }}
                  />
                  <span className="truncate">{row.label}</span>
                </dt>
                <dd className="shrink-0 text-foreground tabular-nums">
                  {row.value}
                </dd>
              </div>
            ))}
          </dl>
        )}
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
