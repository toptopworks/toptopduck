// The K/M scale's boundary pins (ADR-0130 Decision 5): the fixed algorithm
// replaces Intl's locale-shaped compact notation, so the boundaries are
// exact literals -- a reading never crosses a unit boundary it did not
// reach (floor, never round). The pill's percent rides the same shape
// rules (issue #1276).

import { describe, expect, it } from "vitest";
import { createIntl } from "react-intl";

import { formatDuration, formatPercent, formatTokens, formatTps } from "../tokenFormat";
import { catalogFor } from "../../../i18n";

// formatTokens ignores intl by decision (fixed K/M scale, signature
// stability); formatDuration resolves its unit words through the catalog,
// so the real instances keep both call sites' shapes honest.
const intl = createIntl({ locale: "en" });
const intlZh = createIntl({ locale: "zh-CN", messages: catalogFor("zh-CN") });

describe("formatTokens K/M boundaries (ADR-0130, issue #1272)", () => {
  it.each([
    [0, "0"],
    [999, "999"],
    [1000, "1K"],
    [1001, "1K"],
    [1500, "1.5K"],
    [1234, "1.2K"],
    [999_999, "999.9K"],
    [1_000_000, "1M"],
    [1_500_000, "1.5M"],
    [12_345_678, "12.3M"],
  ])("formats %d as %s", (n, expected) => {
    expect(formatTokens(n, intl)).toBe(expected);
  });
});

describe("formatPercent pill shape (ADR-0130, issue #1276)", () => {
  it.each([
    [0, 200_000, "0"],
    [50_000, 200_000, "25"],
    [1_000, 100_000, "1"],
    [94_375, 200_000, "47.1"],
    [150_000, 160_000, "93.7"],
    [200_000, 200_000, "100"],
    // Capped: a reading over the window never reads past 100 -- the full
    // arc and the danger color carry the overage, the figure does not.
    [250_000, 200_000, "100"],
  ])("formats %d of %d as %s", (tokens, limit, expected) => {
    expect(formatPercent(tokens, limit)).toBe(expected);
  });
});

describe("formatTps / formatDuration activity shapes (ADR-0164 Decision 2)", () => {
  it.each([
    [50, 1_000, "50"],
    [45, 1_000, "45"],
    [100, 3_000, "33.3"],
    [1, 3_000, "0.3"],
    [7, 1_000_000, "0"],
  ])("formats %d tokens over %d ms as %s tok/s", (tokens, ms, expected) => {
    expect(formatTps(tokens, ms)).toBe(expected);
  });

  it("returns null without both sides of the speed ratio", () => {
    expect(formatTps(0, 1_000)).toBeNull();
    expect(formatTps(10, 0)).toBeNull();
    expect(formatTps(10, -1)).toBeNull();
  });

  it.each([
    [0, "0 s"],
    [800, "0.8 s"],
    [850, "0.8 s"],
    [999, "0.9 s"],
    [1_000, "1 s"],
    [12_345, "12.3 s"],
    [59_999, "59.9 s"],
    [60_000, "1m 0s"],
    [65_400, "1m 5s"],
    [479_000, "7m 59s"],
  ])("formats %d ms as %s (en)", (ms, expected) => {
    expect(formatDuration(ms, intl)).toBe(expected);
  });

  it.each([
    [800, "0.8秒"],
    [450, "0.4秒"],
    [78_000, "1分18秒"],
    [479_000, "7分59秒"],
  ])("formats %d ms as %s (zh-CN)", (ms, expected) => {
    expect(formatDuration(ms, intlZh)).toBe(expected);
  });
});
