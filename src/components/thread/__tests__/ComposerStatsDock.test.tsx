// The composer's session stats dock pins (ADR-0164 Decisions 1, 3, 4, 5):
// the centered usage + context pills under the composer, the reserved 22px
// row for an active session against the hidden cold start, the usage pill's
// text and additive bucket dialog, the shared dialog skin + a11y wiring
// (aria-haspopup / aria-expanded, open-state highlight, one open layer at a
// time, outside click + Escape), and the zh-CN catalog wording.

import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { IntlProvider } from "react-intl";

import { ComposerStatsDock } from "../ComposerStatsDock";
import { TooltipProvider } from "../../ui/tooltip";
import { conversation } from "../../../api";
import { catalogFor } from "../../../i18n";
import { sessionKeys } from "../../../session/queryKeys";
import type { ThreadEntry, TokenUsage, TurnRecord } from "../../../types/thread";

vi.mock("../../../api", () => ({ conversation: vi.fn() }));

function turnEntry(over: Partial<TurnRecord> = {}): ThreadEntry {
  const record: TurnRecord = {
    question: "问",
    outcome: {
      kind: "Textual",
      data: { text_kind: "Agent", body: "答", assumption: null },
    },
    trace: [],
    provenance: { skills: [] },
    ...over,
  };
  return { entry: "Turn", data: record };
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

const OCCUPANCY = { tokens: 50_000, limit: 200_000 };

function renderDock(
  sessionId: string | null,
  entries?: readonly ThreadEntry[],
  locale = "en",
) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  });
  if (entries != null) {
    queryClient.setQueryData(sessionKeys.thread("sess-1"), entries);
  }
  return render(
    <IntlProvider
      locale={locale}
      messages={locale === "zh-CN" ? catalogFor("zh-CN") : {}}
      onError={() => {}}
    >
      <TooltipProvider delayDuration={0}>
        <QueryClientProvider client={queryClient}>
          <ComposerStatsDock sessionId={sessionId} />
        </QueryClientProvider>
      </TooltipProvider>
    </IntlProvider>,
  );
}

function usagePill() {
  return screen.getByRole("button", { name: /1,801 tok/ });
}

function occupancyPill() {
  return screen.getByRole("button", { name: "Context occupancy" });
}

describe("ComposerStatsDock layout and visibility (ADR-0164 Decision 1)", () => {
  it("renders the centered dock row with usage before context for an active session", () => {
    const { container } = renderDock("sess-1", [
      turnEntry({ usage: { total: usage() }, occupancy: OCCUPANCY }),
    ]);
    const dock = container.firstElementChild as HTMLElement;
    expect(dock.className).toContain("min-h-[22px]");
    expect(dock.className).toContain("justify-center");
    expect(dock.className).toContain("gap-3");
    const pills = within(dock).getAllByRole("button");
    expect(pills[0]).toBe(usagePill());
    expect(pills[1]).toBe(occupancyPill());
    expect(vi.mocked(conversation)).not.toHaveBeenCalled();
  });

  it("hides the whole row on cold start and never fetches", () => {
    const { container } = renderDock(null);
    expect(container.firstChild).toBeNull();
    expect(vi.mocked(conversation)).not.toHaveBeenCalled();
  });

  it("keeps the reserved row when there is no usage to show", () => {
    const { container } = renderDock("sess-1", [turnEntry()]);
    const dock = container.firstElementChild as HTMLElement;
    expect(dock.className).toContain("min-h-[22px]");
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("hides the usage pill for a zero-bill session", () => {
    renderDock("sess-1", [
      turnEntry({
        usage: {
          total: usage({
            input_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 0,
          }),
        },
        occupancy: OCCUPANCY,
      }),
    ]);
    expect(screen.queryByRole("button", { name: /tok/ })).toBeNull();
    expect(occupancyPill()).toBeInTheDocument();
  });
});

describe("Session usage pill and dialog (ADR-0164 Decision 3)", () => {
  it("shows total tokens and cache hit, with the middot hidden from AT", () => {
    renderDock("sess-1", [turnEntry({ usage: { total: usage() } })]);
    const pill = usagePill();
    expect(within(pill).getByText("1,801 tok")).toBeInTheDocument();
    expect(within(pill).getByText("cache hit 64.8%")).toBeInTheDocument();
    expect(within(pill).getByText("·")).toHaveAttribute("aria-hidden", "true");
    expect(pill.className).toContain("tabular-nums");
    expect(pill).toHaveAttribute("aria-haspopup", "dialog");
    expect(pill).toHaveAttribute("aria-expanded", "false");
  });

  it("opens the session usage dialog with title, exact total, and grouped buckets", () => {
    renderDock("sess-1", [turnEntry({ usage: { total: usage() } })]);
    const pill = usagePill();
    fireEvent.click(pill);
    expect(pill).toHaveAttribute("aria-expanded", "true");
    expect(pill.classList.contains("bg-transit")).toBe(true);
    expect(pill.classList.contains("text-foreground")).toBe(true);
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByText("Session usage")).toBeInTheDocument();
    // Exact total with thousands grouping (1234 + 567 = 1801).
    expect(within(dialog).getByText("1,801")).toBeInTheDocument();
    expect(within(dialog).getByText("Cache hit")).toBeInTheDocument();
    expect(within(dialog).getByText("800 · 64.8%")).toBeInTheDocument();
    expect(within(dialog).getByText("Uncached input")).toBeInTheDocument();
    expect(within(dialog).getByText("434")).toBeInTheDocument();
    expect(within(dialog).getByText("Cache read")).toBeInTheDocument();
    expect(within(dialog).getByText("800")).toBeInTheDocument();
    // Cache write is zero -> omitted.
    expect(within(dialog).queryByText("Cache write")).toBeNull();
    expect(within(dialog).getByText("Output")).toBeInTheDocument();
    expect(within(dialog).getByText("567")).toBeInTheDocument();
    expect(within(dialog).queryByText("Reasoning")).toBeNull();
  });

  it("closes on Escape and restores the closed trigger state", () => {
    renderDock("sess-1", [turnEntry({ usage: { total: usage() } })]);
    const pill = usagePill();
    fireEvent.click(pill);
    const dialog = screen.getByRole("dialog");
    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(pill).toHaveAttribute("aria-expanded", "false");
    expect(pill.classList.contains("bg-transit")).toBe(false);
  });

  it("closes on an outside click", async () => {
    renderDock("sess-1", [turnEntry({ usage: { total: usage() } })]);
    fireEvent.click(usagePill());
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    // Radix attaches its pointerdown listener on a setTimeout(0) after mount.
    await new Promise((r) => setTimeout(r, 0));
    fireEvent.pointerDown(document.body, { button: 0 });
    fireEvent.pointerUp(document.body, { button: 0 });
    fireEvent.click(document.body);
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("renders the bucket rows that sum closed to the total, with cache write and reasoning child", () => {
    renderDock("sess-1", [
      turnEntry({
        usage: {
          total: usage({
            input_tokens: 5000,
            cache_read_tokens: 2000,
            cache_write_tokens: 500,
            output_tokens: 1000,
            reasoning_tokens: 200,
          }),
        },
      }),
    ]);
    fireEvent.click(screen.getByRole("button", { name: /6,000 tok/ }));
    const dialog = screen.getByRole("dialog");
    // total = 5000 + 1000 = 6000; uncached input = 5000 - 2000 - 500 = 2500.
    expect(within(dialog).getByText("6,000")).toBeInTheDocument();
    expect(within(dialog).getByText("2,000 · 40%")).toBeInTheDocument();
    expect(within(dialog).getByText("Cache write")).toBeInTheDocument();
    expect(within(dialog).getByText("2,500")).toBeInTheDocument();
    expect(within(dialog).getByText("2,000")).toBeInTheDocument();
    expect(within(dialog).getByText("500")).toBeInTheDocument();
    expect(within(dialog).getByText("1,000")).toBeInTheDocument();
    // 2500 + 2000 + 500 + 1000 = 6000 -- the additive bucket closure.
    const bucketValues = ["2,500", "2,000", "500", "1,000"].map((text) =>
      Number(within(dialog).getByText(text).textContent?.replace(/,/g, "")),
    );
    expect(bucketValues.reduce((sum, n) => sum + n, 0)).toBe(6000);
    const reasoning = within(dialog).getByText("Reasoning");
    expect(reasoning.closest("div")?.className).toContain("pl-4");
    expect(within(dialog).getByText("200")).toBeInTheDocument();
  });

  it("renders the zh-CN session copy from the catalog", () => {
    renderDock(
      "sess-1",
      [turnEntry({ usage: { total: usage() } })],
      "zh-CN",
    );
    const pill = screen.getByRole("button", { name: /1,801 tok/ });
    expect(within(pill).getByText("缓存命中 64.8%")).toBeInTheDocument();
    fireEvent.click(pill);
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByText("会话用量")).toBeInTheDocument();
    expect(within(dialog).getByText("缓存命中")).toBeInTheDocument();
    expect(within(dialog).getByText("未缓存输入")).toBeInTheDocument();
    expect(within(dialog).getByText("缓存读取")).toBeInTheDocument();
    expect(within(dialog).getByText("输出")).toBeInTheDocument();
  });
});

describe("Stat pill popover coordination (ADR-0164 Decision 5)", () => {
  it("keeps at most one dialog open: opening the other closes the first", async () => {
    renderDock("sess-1", [
      turnEntry({ usage: { total: usage() }, occupancy: OCCUPANCY }),
    ]);
    const usageTrigger = usagePill();
    const occupancyTrigger = occupancyPill();
    fireEvent.click(usageTrigger);
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
    expect(usageTrigger).toHaveAttribute("aria-expanded", "true");

    await new Promise((r) => setTimeout(r, 0));
    fireEvent.pointerDown(occupancyTrigger, { button: 0, pointerType: "mouse" });
    fireEvent.pointerUp(occupancyTrigger, { button: 0, pointerType: "mouse" });
    fireEvent.click(occupancyTrigger);
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
    expect(usageTrigger).toHaveAttribute("aria-expanded", "false");
    expect(occupancyTrigger).toHaveAttribute("aria-expanded", "true");
    expect(within(screen.getByRole("dialog")).getByText(/Context used/)).toBeInTheDocument();
  });

  it("only the open pill carries the expanded highlight", () => {
    renderDock("sess-1", [
      turnEntry({ usage: { total: usage() }, occupancy: OCCUPANCY }),
    ]);
    const usageTrigger = usagePill();
    const occupancyTrigger = occupancyPill();
    expect(occupancyTrigger.classList.contains("bg-transit")).toBe(false);
    fireEvent.click(occupancyTrigger);
    expect(occupancyTrigger.classList.contains("bg-transit")).toBe(true);
    expect(occupancyTrigger.classList.contains("text-foreground")).toBe(true);
    expect(usageTrigger.classList.contains("bg-transit")).toBe(false);
  });
});
