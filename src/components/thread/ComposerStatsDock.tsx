import { useState } from "react";
import { FormattedMessage, useIntl, type IntlShape } from "react-intl";
import { Database, Gauge } from "lucide-react";

import { cn } from "@/lib/utils";
import { Popover, PopoverContent, PopoverTrigger } from "../ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "../ui/tooltip";
import { OccupancyRing } from "./OccupancyRing";
import {
  StatDialogContent,
  StatDialogRows,
  STAT_PILL_BASE,
  STAT_PILL_CLASS,
  type StatDialogRow,
} from "./StatDialogContent";
import {
  STAT_DIALOG_POPOVER_CLASS,
  STAT_DIALOG_POPOVER_PROPS,
  usageRowLabel,
} from "./statDialogSkin";
import { formatDuration, formatExactTokens, formatPercent, formatTokens, formatTps } from "./tokenFormat";
import {
  useSessionStats,
  type SessionStats,
  type SessionUsage,
} from "../../session/useSessionStats";

// The composer's session stats dock (ADR-0164 Decision 1/2/7): a centered
// row under the composer card carrying the session readings in the activity
// / usage / context order. An active session always reserves the 22px line
// (20px line-height + 1px vertical padding) so a reading arriving never
// pushes the composer; cold start (no active session) hides the row whole.
// Every pill reads the same SessionPane thread subscription (one key, one
// fetch) plus the live snapshot leaf, and opens the shared
// StatDialogContent skin.

export function ComposerStatsDock({ sessionId }: { sessionId: string | null }) {
  // Hooks stay unconditional; the cold-start early return follows them.
  const { entries, usage, stats, liveOccupancy } = useSessionStats(sessionId);
  if (sessionId == null) return null;
  return (
    <div className="composer-stats-dock flex min-h-[22px] min-w-0 items-center justify-center gap-3">
      {stats != null && <ActivityPill stats={stats} />}
      {usage != null && <SessionUsagePill usage={usage} />}
      <OccupancyRing entries={entries} liveOccupancy={liveOccupancy} />
    </div>
  );
}

/** The activity count phrase shared by the pill, the dialog header and the
 * static-span accessible name: `{turns} 轮 {steps} 步` / `N turns M steps`. */
function activityCountText(stats: SessionStats, intl: IntlShape): string {
  return intl.formatMessage(
    {
      id: "thread.stats.activityCount",
      defaultMessage:
        "{turns, plural, one {# turn} other {# turns}} {steps, plural, one {# step} other {# steps}}",
    },
    { turns: stats.turns, steps: stats.steps },
  );
}

/** The activity dialog's rows (ADR-0164 Decision 2): model time, tool time,
 * average TTFT, output speed -- each omitted when its evidence is absent
 * (an all-absent set degrades the pill to a static span). */
function activityRows(stats: SessionStats, intl: IntlShape): StatDialogRow[] {
  const rows: StatDialogRow[] = [];
  if (stats.llmMs > 0) {
    rows.push({
      key: "modelTime",
      label: intl.formatMessage({
        id: "thread.stats.modelTime",
        defaultMessage: "Model time",
      }),
      value: formatDuration(stats.llmMs, intl),
    });
  }
  if (stats.toolMs > 0) {
    rows.push({
      key: "toolTime",
      label: intl.formatMessage({
        id: "thread.stats.toolTime",
        defaultMessage: "Tool time",
      }),
      value: formatDuration(stats.toolMs, intl),
    });
  }
  if (stats.ttftSteps > 0) {
    rows.push({
      key: "ttft",
      label: intl.formatMessage({
        id: "thread.stats.ttft",
        defaultMessage: "Avg first token (TTFT)",
      }),
      value: formatDuration(Math.floor(stats.ttftMs / stats.ttftSteps), intl),
    });
  }
  const tps = formatTps(stats.decodeTokens, stats.decodeMs);
  if (tps != null) {
    rows.push({
      key: "speed",
      label: intl.formatMessage({
        id: "thread.stats.outputSpeed",
        defaultMessage: "Output speed (TPS)",
      }),
      value: `${tps} tok/s`,
    });
  }
  return rows;
}

function ActivityPill({ stats }: { stats: SessionStats }) {
  const intl = useIntl();
  const [open, setOpen] = useState(false);
  const countText = activityCountText(stats, intl);
  const speed = formatTps(stats.decodeTokens, stats.decodeMs);
  const rows = activityRows(stats, intl);
  const pillBody = (
    <>
      <Gauge aria-hidden="true" className="size-3.5 shrink-0" />
      <span className="shrink-0">{countText}</span>
      {speed != null && (
        <>
          <span aria-hidden="true" className="shrink-0">·</span>
          <span className="min-w-0 truncate">
            <FormattedMessage
              id="thread.stats.speedValue"
              defaultMessage="{tps} tok/s"
              values={{ tps: speed }}
            />
          </span>
        </>
      )}
    </>
  );
  // ADR-0164 Decision 2: all four rows absent -> non-clickable static span
  // (tooltip only), the same evidence-honest posture as the hollow ring.
  if (rows.length === 0) {
    return (
      <Tooltip>
        <TooltipTrigger asChild>
          <span role="img" aria-label={countText} className={STAT_PILL_BASE}>
            {pillBody}
          </span>
        </TooltipTrigger>
        <TooltipContent side="top">{countText}</TooltipContent>
      </Tooltip>
    );
  }
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          className={cn(
            STAT_PILL_CLASS,
            "shrink min-w-0",
            open && "bg-transit text-foreground",
          )}
        >
          {pillBody}
        </button>
      </PopoverTrigger>
      <PopoverContent
        {...STAT_DIALOG_POPOVER_PROPS}
        className={STAT_DIALOG_POPOVER_CLASS}
      >
        <StatDialogContent
          icon={<Gauge aria-hidden="true" />}
          title={intl.formatMessage({
            id: "thread.stats.activityTitle",
            defaultMessage: "Session stats",
          })}
          scope={countText}
        >
          <StatDialogRows rows={rows} />
        </StatDialogContent>
      </PopoverContent>
    </Popover>
  );
}

/** Build the additive bucket rows (ADR-0164 Decision 3): cache hit rate,
 * uncached input, cache read, cache write (omitted at zero), output (with
 * a reasoning row when any turn reported the split). The bucket rows
 * sum closed to the session total on contract-valid data; the uncached
 * bucket floors at 0 in deriveSessionUsage, so an over-reported cache
 * pair can push the displayed sum past the total. */
function usageRows(usage: SessionUsage, intl: IntlShape): StatDialogRow[] {
  const pct = formatPercent(usage.cacheRead, usage.input);
  const rows: StatDialogRow[] = [
    {
      key: "cacheHit",
      label: usageRowLabel(intl, "cacheHit"),
      value: `${pct}%`,
    },
    {
      key: "uncachedInput",
      label: usageRowLabel(intl, "uncachedInput"),
      value: formatExactTokens(usage.uncachedInput, intl),
    },
    {
      key: "cacheRead",
      label: usageRowLabel(intl, "cacheRead"),
      value: formatExactTokens(usage.cacheRead, intl),
    },
  ];
  if (usage.cacheWrite > 0) {
    rows.push({
      key: "cacheWrite",
      label: usageRowLabel(intl, "cacheWrite"),
      value: formatExactTokens(usage.cacheWrite, intl),
    });
  }
  rows.push({
    key: "output",
    label: usageRowLabel(intl, "output"),
    value: formatExactTokens(usage.output, intl),
  });
  if (usage.reasoning != null) {
    rows.push({
      key: "reasoning",
      label: intl.formatMessage({
        id: "thread.stats.reasoning",
        defaultMessage: "Reasoning",
      }),
      value: formatExactTokens(usage.reasoning, intl),
    });
  }
  return rows;
}

function SessionUsagePill({ usage }: { usage: SessionUsage }) {
  const intl = useIntl();
  const [open, setOpen] = useState(false);
  const pct = formatPercent(usage.cacheRead, usage.input);
  const rows = usageRows(usage, intl);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          className={cn(
            STAT_PILL_CLASS,
            "shrink min-w-0",
            open && "bg-transit text-foreground",
          )}
        >
          <Database aria-hidden="true" className="size-3.5 shrink-0" />
          <span className="shrink-0">
            <FormattedMessage
              id="thread.stats.usageTotal"
              defaultMessage="{total} tok"
              values={{ total: formatTokens(usage.total, intl) }}
            />
          </span>
          <span aria-hidden="true" className="shrink-0">·</span>
          <span className="min-w-0 truncate">
            <FormattedMessage
              id="thread.stats.usageCacheHit"
              defaultMessage="cache hit {pct}%"
              values={{ pct }}
            />
          </span>
        </button>
      </PopoverTrigger>
      <PopoverContent
        {...STAT_DIALOG_POPOVER_PROPS}
        className={STAT_DIALOG_POPOVER_CLASS}
      >
        <StatDialogContent
          icon={<Database aria-hidden="true" />}
          title={intl.formatMessage({
            id: "thread.stats.usageTitle",
            defaultMessage: "Token usage",
          })}
          scope={formatExactTokens(usage.total, intl)}
        >
          <StatDialogRows rows={rows} />
        </StatDialogContent>
      </PopoverContent>
    </Popover>
  );
}
