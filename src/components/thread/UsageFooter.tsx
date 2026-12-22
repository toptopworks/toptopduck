import { useState } from "react";
import { FormattedMessage, useIntl, type IntlShape } from "react-intl";
import { Database } from "lucide-react";

import { cn } from "@/lib/utils";
import { Popover, PopoverContent, PopoverTrigger } from "../ui/popover";

import {
  StatDialogContent,
  StatDialogRows,
  STAT_PILL_CLASS,
  type StatDialogRow,
} from "./StatDialogContent";
import {
  STAT_DIALOG_POPOVER_CLASS,
  STAT_DIALOG_POPOVER_PROPS,
  usageRowLabel,
} from "./statDialogSkin";
import { formatExactTokens, formatPercent, formatTokens } from "./tokenFormat";
import { TruncatingTooltip } from "./TruncatingTooltip";
import type { TokenUsage } from "../../types/thread";

/** The turn's display-only model identity (#1862), snapshotted on
 * `TurnUsage` at settle. Either half may be absent. */
export type UsageAttribution = {
  provider?: string;
  model?: string;
};

// The turn card's usage pill (ADR-0129 Decision 5 as recalibrated by issue
// #1278, aligned with the session dock's Token usage dialog): the
// always-visible pill names the turn's derived total (input + output) on the
// fixed K/M scale (`Usage 1.2K tok` / `用量 1.2K tok`); clicking opens the
// shared StatDialogContent skin with the stat-dialog bucket row set -- cache
// hit rate, uncached input, cache read, cache write, output (reasoning
// appended inline on the output row). Absent evidence fails closed upstream
// (no `usage` field -> the pill never mounts). No price conversion, no
// model-cap table (both stay out of scope, Decision 5) -- provider-reported
// absolute numbers are the whole display.

/** The dialog's bucket rows: cache hit rate (denominator-guarded), the
 * three prompt-side buckets (uncached input = input - cache read - cache
 * write, floored at 0), and output with the reasoning subset appended when
 * reported (an inline muted suffix). */
function usageDetailRows(
  usage: TokenUsage,
  attribution: UsageAttribution,
  intl: IntlShape,
): StatDialogRow[] {
  const rows: StatDialogRow[] = [];
  // #1862: the provider/model line leads the bucket rows when the turn
  // recorded either half (blank halves collapse; old turns omit the row).
  const attributionText = [attribution.provider, attribution.model]
    .map((part) => part?.trim())
    .filter((part): part is string => !!part)
    .join("/");
  if (attributionText) {
    rows.push({
      key: "attribution",
      label: intl.formatMessage({
        id: "thread.usage.model",
        defaultMessage: "Provider / model",
      }),
      value: (
        <TruncatingTooltip
          text={attributionText}
          className="block max-w-[280px] truncate"
        >
          {attributionText}
        </TruncatingTooltip>
      ),
    });
  }
  if (usage.input_tokens > 0) {
    rows.push({
      key: "cacheHit",
      label: usageRowLabel(intl, "cacheHit"),
      value: `${formatPercent(usage.cache_read_tokens, usage.input_tokens)}%`,
    });
  }
  rows.push({
    key: "uncachedInput",
    label: usageRowLabel(intl, "uncachedInput"),
    value: formatExactTokens(
      Math.max(0, usage.input_tokens - usage.cache_read_tokens - usage.cache_write_tokens),
      intl,
    ),
  });
  rows.push({
    key: "cacheRead",
    label: usageRowLabel(intl, "cacheRead"),
    value: formatExactTokens(usage.cache_read_tokens, intl),
  });
  rows.push({
    key: "cacheWrite",
    label: usageRowLabel(intl, "cacheWrite"),
    value: formatExactTokens(usage.cache_write_tokens, intl),
  });
  rows.push({
    key: "output",
    label: usageRowLabel(intl, "output"),
    value: (
      <>
        {formatExactTokens(usage.output_tokens, intl)}
        {usage.reasoning_tokens !== undefined && (
          <span className="text-muted-foreground">
            {intl.formatMessage(
              {
                id: "thread.usage.reasoning",
                defaultMessage: " ({tokens} reasoning)",
              },
              { tokens: formatExactTokens(usage.reasoning_tokens, intl) },
            )}
          </span>
        )}
      </>
    ),
  });
  return rows;
}

/** The turn card's usage pill. The zero/absent shapes never mount this
 * component at all -- the fail-closed rule runs upstream (a turn without
 * provider evidence carries no `usage` field, so the caller's conditional
 * is the whole guard). */
export function UsageFooter({
  usage,
  provider,
  model,
}: { usage: TokenUsage } & UsageAttribution) {
  const intl = useIntl();
  const [open, setOpen] = useState(false);
  // The derived grand total (ADR-0129 Decision 1: no stored total field).
  const total = usage.input_tokens + usage.output_tokens;
  const rows = usageDetailRows(usage, { provider, model }, intl);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          className={cn(
            "usage-footer",
            STAT_PILL_CLASS,
            open && "bg-transit text-foreground",
          )}
        >
          <Database aria-hidden="true" className="size-3.5" />
          <FormattedMessage
            id="thread.usage.total"
            defaultMessage="Usage {total} tok"
            values={{ total: formatTokens(total, intl) }}
          />
        </button>
      </PopoverTrigger>
      <PopoverContent
        {...STAT_DIALOG_POPOVER_PROPS}
        className={STAT_DIALOG_POPOVER_CLASS}
      >
        {/* The detail title grounds the pill's figure: these are the
            turn's provider-reported buckets. */}
        <StatDialogContent
          icon={<Database aria-hidden="true" />}
          title={intl.formatMessage({
            id: "thread.usage.title",
            defaultMessage: "Turn usage",
          })}
          scope={formatExactTokens(total, intl)}
        >
          <StatDialogRows rows={rows} />
        </StatDialogContent>
      </PopoverContent>
    </Popover>
  );
}
