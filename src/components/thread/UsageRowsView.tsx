import type { IntlShape } from "react-intl";

import type { StatDialogRow } from "./StatDialogContent";
import { usageRowLabel } from "./statDialogSkin";
import { formatExactTokens, formatPercent } from "./tokenFormat";
import { TruncatingTooltip } from "./TruncatingTooltip";
import type { UsageRowDescriptor } from "./usageRows";

// The shared usage bucket row renderer (ADR-0164 Decision 3): the turn and
// session usage dialogs both map the descriptors from buildUsageRows through
// this one throat, so labels, exact/percent formatting, and truncation
// behavior stay identical across the two surfaces.

export function usageRowElements(
  rows: readonly UsageRowDescriptor[],
  intl: IntlShape,
): StatDialogRow[] {
  return rows.map((row): StatDialogRow => {
    switch (row.kind) {
      case "attribution":
        return {
          key: "attribution",
          label: intl.formatMessage({
            id: "thread.usage.model",
            defaultMessage: "Provider / model",
          }),
          value: (
            <TruncatingTooltip
              text={row.text}
              className="block max-w-[280px] truncate"
            >
              {row.text}
            </TruncatingTooltip>
          ),
        };
      case "cacheHit":
        return {
          key: "cacheHit",
          label: usageRowLabel(intl, "cacheHit"),
          value: `${formatPercent(row.cacheRead, row.input)}%`,
        };
      case "bucket":
        return {
          key: row.bucket,
          label: usageRowLabel(intl, row.bucket),
          value: formatExactTokens(row.tokens, intl),
        };
      case "reasoning":
        return {
          key: "reasoning",
          label: intl.formatMessage({
            id: "thread.stats.reasoning",
            defaultMessage: "Reasoning",
          }),
          value: formatExactTokens(row.tokens, intl),
        };
    }
  });
}
