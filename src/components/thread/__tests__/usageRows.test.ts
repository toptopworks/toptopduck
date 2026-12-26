// The shared usage bucket row model pins (ADR-0164 Decision 3): both the
// turn usage dialog and the session usage dialog derive their rows here, so
// the row order, zero-omission rules, reasoning row, attribution fold, and
// uncached-input floor are pinned once for both surfaces.

import { describe, expect, it } from "vitest";

import { buildUsageRows, type UsageTotals } from "../usageRows";

function totals(over: Partial<UsageTotals> = {}): UsageTotals {
  return {
    input: 1234,
    output: 567,
    cacheRead: 800,
    cacheWrite: 0,
    ...over,
  };
}

describe("buildUsageRows (ADR-0164 Decision 3 shared bucket rows)", () => {
  it("orders the rows: cacheHit, uncachedInput, cacheRead, cacheWrite, output, reasoning", () => {
    const rows = buildUsageRows(totals({ cacheWrite: 100, reasoning: 50 }));
    expect(rows).toEqual([
      { kind: "cacheHit", cacheRead: 800, input: 1234 },
      { kind: "bucket", bucket: "uncachedInput", tokens: 334 },
      { kind: "bucket", bucket: "cacheRead", tokens: 800 },
      { kind: "bucket", bucket: "cacheWrite", tokens: 100 },
      { kind: "bucket", bucket: "output", tokens: 567 },
      { kind: "reasoning", tokens: 50 },
    ]);
  });

  it("omits the cacheWrite row when the bucket is zero", () => {
    const rows = buildUsageRows(totals({ cacheWrite: 0 }));
    expect(
      rows.some((row) => row.kind === "bucket" && row.bucket === "cacheWrite"),
    ).toBe(false);
  });

  it("renders reasoning as its own row when reported (including zero) and omits it when undefined", () => {
    const reported = buildUsageRows(totals({ reasoning: 0 }));
    expect(reported[reported.length - 1]).toEqual({ kind: "reasoning", tokens: 0 });
    const absent = buildUsageRows(totals());
    expect(absent.some((row) => row.kind === "reasoning")).toBe(false);
  });

  it("omits the cacheHit row when input is zero and keeps the uncached bucket first", () => {
    const rows = buildUsageRows(totals({ input: 0 }));
    expect(rows.some((row) => row.kind === "cacheHit")).toBe(false);
    expect(rows[0]).toEqual({ kind: "bucket", bucket: "uncachedInput", tokens: 0 });
  });

  it("leads with the attribution row when passed and folds blank halves", () => {
    const both = buildUsageRows(totals(), {
      attribution: { provider: "DeepSeek Account", model: "deepseek-flash" },
    });
    expect(both[0]).toEqual({
      kind: "attribution",
      text: "DeepSeek Account/deepseek-flash",
    });
    const oneHalf = buildUsageRows(totals(), {
      attribution: { provider: "  ", model: "glm-4.6" },
    });
    expect(oneHalf[0]).toEqual({ kind: "attribution", text: "glm-4.6" });
    const blank = buildUsageRows(totals(), { attribution: { provider: " ", model: "" } });
    expect(blank.some((row) => row.kind === "attribution")).toBe(false);
  });

  it("floors uncachedInput at zero when the cache buckets exceed the input", () => {
    const rows = buildUsageRows(totals({ input: 100, cacheRead: 80, cacheWrite: 50 }));
    expect(rows).toContainEqual({
      kind: "bucket",
      bucket: "uncachedInput",
      tokens: 0,
    });
  });
});
