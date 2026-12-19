import type { ReactNode } from "react";

import { TruncatingTooltip } from "./TruncatingTooltip";

// The shared stat-dialog skin (ADR-0164 Decision 5): every stats pill's
// click-open Popover mounts this same face -- title row (left icon +
// title, right scope representative value) over a hairline 0.5px divider,
// then either a two-column label/value row set (StatDialogRows) or a custom
// body (the context progress bar). Token shape follows DESIGN.md: muted
// labels against foreground tabular figures; Radix Popover owns the
// portal, dismissal, and focus semantics -- no hand-written CSS anchor.

/** The dock's pills share one trigger shape (ADR-0164 Decision 1):
 * 12px/20px text, 1px × 8px padding, 14px icon, muted at rest. BASE is the
 * static rest-state every pill carries -- the non-clickable hollow ring
 * rides it without the interactive tail -- and STAT_PILL_CLASS adds the
 * transit background + foreground hover/expanded states the click-open
 * pills need. */
export const STAT_PILL_BASE =
  "inline-flex shrink-0 items-center gap-1.5 rounded-md px-2 py-px text-xs leading-5 tabular-nums text-muted-foreground";
export const STAT_PILL_CLASS = `${STAT_PILL_BASE} transition-colors outline-none hover:bg-transit hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring`;

export type StatDialogRow = {
  key: string;
  label: string;
  value: ReactNode;
  /** Optional 8×8 color chip ahead of the label (context composition rows,
   * #1837); shares its color string with the matching bar segment. */
  swatch?: string;
};

export function StatDialogContent({
  icon,
  title,
  scope,
  children,
}: {
  icon: ReactNode;
  title: string;
  /** The representative exact value for the scope (e.g. exact total). */
  scope: ReactNode;
  children: ReactNode;
}) {
  return (
    <div>
      <div className="flex items-center justify-between gap-4">
        <div className="flex min-w-0 items-center gap-1.5 font-medium text-foreground">
          <span
            aria-hidden="true"
            className="inline-flex shrink-0 text-muted-foreground [&>svg]:size-3.5"
          >
            {icon}
          </span>
          <TruncatingTooltip text={title} className="min-w-0 truncate">
            {title}
          </TruncatingTooltip>
        </div>
        <span className="shrink-0 text-foreground tabular-nums">{scope}</span>
      </div>
      <div className="mt-2 border-t-[0.5px] border-border pt-2">
        {children}
      </div>
    </div>
  );
}

/** The two-column detail rows: muted labels left, foreground tabular
 * values right. Labels recover their full text via tooltip when clipped. */
export function StatDialogRows({ rows }: { rows: readonly StatDialogRow[] }) {
  return (
    <dl className="space-y-1.5">
      {rows.map((row) => (
        <div
          key={row.key}
          className="flex items-baseline justify-between gap-4"
        >
          <dt className="flex min-w-0 items-center gap-1.5 text-muted-foreground">
            {row.swatch != null && (
              <span
                aria-hidden="true"
                className="inline-block size-2 shrink-0 rounded-sm"
                style={{ backgroundColor: row.swatch }}
              />
            )}
            <TruncatingTooltip text={row.label} className="block min-w-0 truncate">
              {row.label}
            </TruncatingTooltip>
          </dt>
          <dd className="shrink-0 text-foreground tabular-nums">{row.value}</dd>
        </div>
      ))}
    </dl>
  );
}
