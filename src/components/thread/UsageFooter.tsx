import { useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";
import { Database } from "lucide-react";

import { cn } from "@/lib/utils";
import { Popover, PopoverContent, PopoverTrigger } from "../ui/popover";

import {
  StatDialogContent,
  StatDialogRows,
  STAT_PILL_CLASS,
} from "./StatDialogContent";
import {
  STAT_DIALOG_POPOVER_CLASS,
  STAT_DIALOG_POPOVER_PROPS,
} from "./statDialogSkin";
import { formatExactTokens, formatTokens } from "./tokenFormat";
import type { TokenUsage } from "../../types/thread";
import {
  buildUsageRows,
  type UsageAttribution,
  type UsageTotals,
} from "./usageRows";
import { usageRowElements } from "./UsageRowsView";

/** The turn's display-only model identity (#1862), snapshotted on
 * `TurnUsage` at settle. Either half may be absent. */
export type { UsageAttribution };

// The turn card's usage pill (ADR-0129 Decision 5 as recalibrated by issue
// #1278, aligned with the session dock's Token usage dialog): the
// always-visible pill names the turn's derived total (input + output) on the
// fixed K/M scale (`Usage 1.2K tok` / `用量 1.2K tok`); clicking opens the
// shared StatDialogContent skin with the shared bucket rows (ADR-0164
// Decision 3; derived by buildUsageRows and rendered by usageRowElements,
// plus the turn's provider/model attribution row). Absent evidence fails
// closed upstream (no `usage` field -> the pill never mounts). No price
// conversion, no model-cap table (both stay out of scope, Decision 5) --
// provider-reported absolute numbers are the whole display.

/** Map the turn's provider-reported usage onto the shared bucket totals. */
function usageTotals(usage: TokenUsage): UsageTotals {
  return {
    input: usage.input_tokens,
    output: usage.output_tokens,
    cacheRead: usage.cache_read_tokens,
    cacheWrite: usage.cache_write_tokens,
    reasoning: usage.reasoning_tokens,
  };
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
  const rows = usageRowElements(
    buildUsageRows(usageTotals(usage), { attribution: { provider, model } }),
    intl,
  );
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
