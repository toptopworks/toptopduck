// The usage pill's own pins (ADR-0129 Decision 5, aligned with the session
// dock's Token usage dialog): the always-visible pill names the turn's
// derived total (input + output) on the fixed K/M scale ("Usage 1.8K tok"),
// its click-open Popover rides the shared StatDialogContent skin with the
// exact total scope and the shared bucket rows (ADR-0164 Decision 3) --
// cache hit rate, uncached input, cache read, cache write (omitted at
// zero), output, reasoning as its own row, plus the turn's provider/model
// row. A zh-CN case pins the catalog's detail wording -- extract is never
// run, so this suite is the zh entry's only guard.

import { describe, expect, it } from "vitest";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { IntlProvider } from "react-intl";

import { UsageFooter, type UsageAttribution } from "../UsageFooter";
import { TooltipProvider } from "../../ui/tooltip";
import { catalogFor } from "../../../i18n";
import type { TokenUsage } from "../../../types/thread";

// defaultMessage-only for en (the dialog-test precedent): the en literals
// are the contract under test, so an empty message catalog + a silenced
// reporter keeps the assertions on the source strings.
function renderFooter(
  usage: TokenUsage,
  locale: "en" | "zh-CN" = "en",
  attribution: UsageAttribution = {},
) {
  render(
    <IntlProvider
      locale={locale}
      messages={locale === "zh-CN" ? catalogFor("zh-CN") : {}}
      onError={() => {}}
    >
      <TooltipProvider delayDuration={0}>
        <UsageFooter usage={usage} {...attribution} />
      </TooltipProvider>
    </IntlProvider>,
  );
}

function usage(over: Partial<TokenUsage> = {}): TokenUsage {
  return {
    input_tokens: 1234,
    cache_read_tokens: 800,
    cache_write_tokens: 0,
    output_tokens: 567,
    reasoning_tokens: undefined,
    ...over,
  };
}

// The pill trigger opens the Popover on click (the picker-test precedent),
// and the bucket detail rides the portal's dialog surface.
function openDetail(name: RegExp = /Usage /) {
  fireEvent.click(screen.getByRole("button", { name }));
  return screen.getByRole("dialog");
}

describe("UsageFooter pill (ADR-0129 Decision 5, shared stat-dialog skin)", () => {
  it("renders the always-visible pill with the derived total on the fixed K/M scale", () => {
    renderFooter(usage());
    // 1234 + 567 = 1801 -> "1.8K" under the fixed formatter; the pill is
    // a keyboard-reachable dialog trigger, not a hover fact (Decision 5's
    // always-visible essence).
    const pill = screen.getByRole("button", { name: "Usage 1.8K tok" });
    expect(pill).toHaveAttribute("aria-haspopup", "dialog");
    expect(pill.getAttribute("aria-expanded")).toBe("false");
  });

  it("opens the bucket detail on click: title, exact total scope, and the shared bucket rows", () => {
    renderFooter(usage());
    const pill = screen.getByRole("button", { name: "Usage 1.8K tok" });
    fireEvent.click(pill);
    // The open flip (the closed false is pinned above): Radix owns the
    // attribute, this pins that the wiring rides it.
    expect(pill.getAttribute("aria-expanded")).toBe("true");
    const detail = screen.getByRole("dialog");
    expect(within(detail).getByText("Turn usage")).toBeInTheDocument();
    // Exact total with thousands grouping (1234 + 567 = 1801).
    expect(within(detail).getByText("1,801 tok")).toBeInTheDocument();
    // Hit rate is cache-read over input on the shared floored-decimal
    // percent (64.8); uncached = 1234 - 800 - 0 = 434.
    expect(within(detail).getByText("Cache hit")).toBeInTheDocument();
    expect(within(detail).getByText("64.8%")).toBeInTheDocument();
    expect(within(detail).getByText("Uncached input")).toBeInTheDocument();
    expect(within(detail).getByText("434 tok")).toBeInTheDocument();
    expect(within(detail).getByText("Cache read")).toBeInTheDocument();
    expect(within(detail).getByText("800 tok")).toBeInTheDocument();
    // Cache write is zero in the default fixture -> omitted (ADR-0164 D3).
    expect(within(detail).queryByText("Cache write")).toBeNull();
    expect(within(detail).queryByText("0 tok")).toBeNull();
    expect(within(detail).getByText("Output")).toBeInTheDocument();
    expect(within(detail).getByText("567 tok")).toBeInTheDocument();
  });

  it("levels the detail rows: muted labels against foreground tabular numbers", () => {
    renderFooter(usage());
    openDetail();
    expect(screen.getByText("Output").closest("dt")?.className).toContain(
      "text-muted-foreground",
    );
    const value = screen.getByText("567 tok");
    expect(value.tagName).toBe("DD");
    expect(value.className).toContain("tabular-nums");
    expect(value.className).toContain("text-foreground");
  });

  it("shows a 0% hit rate and a zero cache-read row while omitting zero cache write", () => {
    renderFooter(usage({ cache_read_tokens: 0 }));
    const detail = openDetail();
    expect(within(detail).getByText("Cache hit")).toBeInTheDocument();
    expect(within(detail).getByText("0%")).toBeInTheDocument();
    // The cache-read row is the only "0 tok" row (cache write is omitted).
    expect(within(detail).getByText("Cache read")).toBeInTheDocument();
    expect(within(detail).getAllByText("0 tok")).toHaveLength(1);
    expect(within(detail).getByText("1,234 tok")).toBeInTheDocument();
  });

  it("renders reasoning as its own row when reported and keeps the output row clean", () => {
    renderFooter(usage({ cache_write_tokens: 2300, reasoning_tokens: 641 }));
    const detail = openDetail();
    expect(within(detail).getByText("Cache write")).toBeInTheDocument();
    expect(within(detail).getByText("2,300 tok")).toBeInTheDocument();
    // The over-reported cache pair (1234 - 800 - 2300 = -1866) floors the
    // uncached bucket at 0; this is the only "0 tok" row in this dialog.
    expect(within(detail).getByText("0 tok")).toBeInTheDocument();
    const reasoning = within(detail).getByText("Reasoning");
    // Same two-column row shape as the Output row (label dt / value dd).
    expect(reasoning.closest("div")?.className).toBe(
      within(detail).getByText("Output").closest("div")?.className,
    );
    expect(
      within(reasoning.closest("div") as HTMLElement).getByText("641 tok"),
    ).toBeInTheDocument();
    const output = within(detail).getByText("Output").closest("div") as HTMLElement;
    expect(output.textContent).toContain("567 tok");
    expect(output.textContent).not.toContain("641");
  });

  it("omits the hit-rate row when the turn reported no input (zero-denominator guard)", () => {
    // The output-only turn: input 0 leaves the percent denominator at
    // zero, so ADR-0129 D5 drops the hit-rate row instead of dividing.
    renderFooter(usage({ input_tokens: 0 }));
    const detail = openDetail(/Usage 567 tok/);
    expect(within(detail).queryByText(/Cache hit/)).not.toBeInTheDocument();
    expect(within(detail).queryByText(/%/)).not.toBeInTheDocument();
    // The floored uncached-input row is the only "0 tok" row (cache write
    // is zero and omitted).
    expect(within(detail).getAllByText("0 tok")).toHaveLength(1);
    expect(within(detail).getByText("800 tok")).toBeInTheDocument();
    // The exact total rides twice: the title-row scope and the output row.
    expect(within(detail).getAllByText("567 tok")).toHaveLength(2);
  });

  it("omits the reasoning row when the field is absent", () => {
    renderFooter(usage());
    const detail = openDetail();
    expect(within(detail).queryByText("Reasoning")).not.toBeInTheDocument();
  });

  it("leads with the provider/model row when the turn carries attribution (#1862)", () => {
    renderFooter(usage(), "en", {
      provider: "DeepSeek Account",
      model: "deepseek-flash",
    });
    const detail = openDetail();
    expect(within(detail).getByText("Provider / model")).toBeInTheDocument();
    const attribution = within(detail).getByText(
      "DeepSeek Account/deepseek-flash",
    );
    expect(attribution).toBeInTheDocument();
    // The value rides the truncation/hover-recovery layer: the tooltip
    // trigger span's max-w + truncate classes own the ellipsis.
    expect(attribution.tagName).toBe("SPAN");
    expect(attribution.className).toContain("max-w-[280px]");
    expect(attribution.className).toContain("truncate");
    expect(within(detail).queryByText("/")).not.toBeInTheDocument();
  });

  it("renders either attribution half alone and omits blank halves", () => {
    renderFooter(usage(), "en", { provider: "  ", model: "glm-4.6" });
    const detail = openDetail();
    expect(within(detail).getByText("Provider / model")).toBeInTheDocument();
    expect(within(detail).getByText("glm-4.6")).toBeInTheDocument();
  });

  it("omits the provider/model row when no attribution was recorded", () => {
    renderFooter(usage());
    const detail = openDetail();
    expect(within(detail).queryByText("Provider / model")).not.toBeInTheDocument();
  });

  it("renders the zh-CN pill and detail rows from the catalog", () => {
    renderFooter(usage({ reasoning_tokens: 50 }), "zh-CN", {
      provider: "deepseek-account",
      model: "deepseek-flash",
    });
    const detail = openDetail(/用量 /);
    expect(within(detail).getByText("本轮用量")).toBeInTheDocument();
    expect(within(detail).getByText("1,801 tok")).toBeInTheDocument();
    expect(within(detail).getByText("提供方 / 模型")).toBeInTheDocument();
    expect(
      within(detail).getByText("deepseek-account/deepseek-flash"),
    ).toBeInTheDocument();
    expect(within(detail).getByText("缓存命中")).toBeInTheDocument();
    expect(within(detail).getByText("64.8%")).toBeInTheDocument();
    expect(within(detail).getByText("未缓存输入")).toBeInTheDocument();
    expect(within(detail).getByText("434 tok")).toBeInTheDocument();
    expect(within(detail).getByText("缓存读取")).toBeInTheDocument();
    expect(within(detail).queryByText("缓存写入")).toBeNull();
    expect(within(detail).getByText("输出")).toBeInTheDocument();
    expect(within(detail).getByText("思考")).toBeInTheDocument();
    expect(within(detail).getByText("50 tok")).toBeInTheDocument();
  });
});
