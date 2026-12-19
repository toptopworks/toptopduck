import type { IntlShape } from "react-intl";

/** The fixed K/M token form (12,345 -> "12.3K"): the ONE formatter every
 * compact usage surface routes through (ADR-0129 Decision 5; the scale
 * calibrated by ADR-0130 Decision 5), so all compact token numbers read
 * in the same shape wherever they land. Surfaces showing exact grouped
 * figures (the usage pill and its dialog rows, ADR-0164 Decision 3)
 * deliberately bypass it for thousand-grouped precision. The scale is
 * locale-independent BY DECISION: Intl's
 * compact notation renders locale-shaped figures (zh "万", de-style
 * separators), so the fixed K/M algorithm replaces it. `intl` stays in the
 * signature (call-site stability, ADR-0130: the formatting single-throat
 * keeps its surface) but is no longer consulted.
 *
 * Boundaries: under 1K verbatim ("999"); under 1M one floored decimal
 * stripped of a trailing zero ("1K", "1.5K", "999.9K"); 1M+ the same
 * shape in M ("1M"). Floored, never rounded -- a reading never crosses a
 * unit boundary it did not reach. */
export function formatTokens(
  n: number,
  // eslint-disable-next-line @typescript-eslint/no-unused-vars -- intl stays in the signature (ADR-0130: the formatting single-throat keeps its call surface) even though the fixed scale never consults it.
  _intl: IntlShape,
): string {
  if (n < 1_000) return String(n);
  if (n < 1_000_000) return `${scaled(n, 100)}K`;
  return `${scaled(n, 100_000)}M`;
}

/** The capped exact percentage behind both the floored display string and
 * the context dialog's progress-bar length (ADR-0164 Decision 4): one cap
 * site so the header figure and the bar can never drift. */
export function percentRatio(tokens: number, limit: number): number {
  return Math.min(100, (tokens / limit) * 100);
}

/** The capped floored percentage both percentage readings route through
 * (ADR-0130 Decision 5's shape rules; ADR-0164 Decision 6 adds the
 * session cache-hit rate): the occupancy pill's figure and the cache-hit
 * share -- one floored decimal stripped of a trailing zero -- capped at
 * 100, since a reading never reads past the window however far over it
 * runs (the full arc plus the danger color carry the overage; the floor
 * also keeps a partial cache hit from reading as 100%). */
export function formatPercent(tokens: number, limit: number): string {
  return oneFlooredDecimal(Math.floor(percentRatio(tokens, limit) * 10) / 10);
}

/** One floored decimal at the given scale: `floor(n / divisor) / 10`. */
function scaled(n: number, divisor: number): string {
  return oneFlooredDecimal(Math.floor(n / divisor) / 10);
}

/** The shared floored-decimal form: one digit past the unit, the trailing
 * ".0" stripped ("25", "1.5", "999.9"). */
function oneFlooredDecimal(v: number): string {
  const s = v.toFixed(1);
  return s.endsWith(".0") ? s.slice(0, -2) : s;
}
