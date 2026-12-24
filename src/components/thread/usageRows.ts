// The shared usage bucket row model (ADR-0164 Decision 3): the turn usage
// dialog and the session usage dialog both derive their bucket rows here, so
// the row set, order, and omission rules can never drift. Pure module (no
// JSX / React) -- the rendering lives in UsageRowsView.

/** The summed billing facts the bucket rows are derived from. */
export type UsageTotals = {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  /** Reported reasoning subtotal; `undefined` omits the row, `0` still shows. */
  reasoning?: number;
};

/** The turn-only model identity (blank halves collapse; both blank omits). */
export type UsageAttribution = {
  provider?: string;
  model?: string;
};

export type UsageBucket =
  | "uncachedInput"
  | "cacheRead"
  | "cacheWrite"
  | "output";

/** One display row before labels and formatting are applied. */
export type UsageRowDescriptor =
  | { kind: "attribution"; text: string }
  | { kind: "cacheHit"; cacheRead: number; input: number }
  | { kind: "bucket"; bucket: UsageBucket; tokens: number }
  | { kind: "reasoning"; tokens: number };

/** Build the shared bucket rows in their fixed order: attribution (turn
 * only, leading when recorded) -> cacheHit (input > 0) -> uncachedInput ->
 * cacheRead -> cacheWrite (omitted at zero) -> output -> reasoning
 * (omitted when never reported). The uncached bucket floors at zero -- an
 * over-reported cache pair can then push the displayed row sum past the
 * totals. */
export function buildUsageRows(
  totals: UsageTotals,
  options?: { attribution?: UsageAttribution },
): UsageRowDescriptor[] {
  const rows: UsageRowDescriptor[] = [];
  const attributionText = [options?.attribution?.provider, options?.attribution?.model]
    .map((part) => part?.trim())
    .filter((part): part is string => !!part)
    .join("/");
  if (attributionText) {
    rows.push({ kind: "attribution", text: attributionText });
  }
  if (totals.input > 0) {
    rows.push({ kind: "cacheHit", cacheRead: totals.cacheRead, input: totals.input });
  }
  rows.push({
    kind: "bucket",
    bucket: "uncachedInput",
    tokens: Math.max(0, totals.input - totals.cacheRead - totals.cacheWrite),
  });
  rows.push({ kind: "bucket", bucket: "cacheRead", tokens: totals.cacheRead });
  if (totals.cacheWrite > 0) {
    rows.push({ kind: "bucket", bucket: "cacheWrite", tokens: totals.cacheWrite });
  }
  rows.push({ kind: "bucket", bucket: "output", tokens: totals.output });
  if (totals.reasoning !== undefined) {
    rows.push({ kind: "reasoning", tokens: totals.reasoning });
  }
  return rows;
}
