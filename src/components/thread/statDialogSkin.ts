import type { IntlShape } from "react-intl";

// The shared stat-dialog placement and skin (ADR-0164 Decision 5): every
// stats pill's click-open Popover mounts the same panel geometry and reads
// the same token-bucket row labels, so the session and turn usage dialogs
// never drift. Pure module (no JSX) so the component file stays
// component-only for fast refresh.

/** The shared stat-dialog popover placement: above the trigger, left edge
 * aligned, an 8px gap, and a 12px viewport inset. */
export const STAT_DIALOG_POPOVER_PROPS = {
  side: "top",
  align: "start",
  sideOffset: 8,
  collisionPadding: 12,
} as const;

/** The stats dialogs' shared panel skin: max-content width between 300 and
 * 440px, 16px padding, lg radius, 12/18 text. */
export const STAT_DIALOG_POPOVER_CLASS =
  "w-max min-w-[300px] max-w-[440px] rounded-lg p-4 text-xs leading-[18px]";

/** The shared token-bucket row labels (the session and turn usage dialogs
 * read the same wording). */
export type UsageRowLabelKey =
  | "cacheHit"
  | "uncachedInput"
  | "cacheRead"
  | "cacheWrite"
  | "output";

export function usageRowLabel(intl: IntlShape, key: UsageRowLabelKey): string {
  switch (key) {
    case "cacheHit":
      return intl.formatMessage({
        id: "thread.stats.cacheHit",
        defaultMessage: "Cache hit",
      });
    case "uncachedInput":
      return intl.formatMessage({
        id: "thread.stats.uncachedInput",
        defaultMessage: "Uncached input",
      });
    case "cacheRead":
      return intl.formatMessage({
        id: "thread.stats.cacheRead",
        defaultMessage: "Cache read",
      });
    case "cacheWrite":
      return intl.formatMessage({
        id: "thread.stats.cacheWrite",
        defaultMessage: "Cache write",
      });
    case "output":
      return intl.formatMessage({
        id: "thread.stats.output",
        defaultMessage: "Output",
      });
  }
}
