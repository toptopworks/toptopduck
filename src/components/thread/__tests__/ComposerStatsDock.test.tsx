// The composer's session stats dock pins (ADR-0164 Decisions 1-5): the
// activity, usage + context pills under the composer (the activity pill's
// live snapshot and stats dialog in Decision 2's shape), the reserved 22px
// row for an active session against the hidden cold start, the usage pill's
// text and additive bucket dialog, the shared dialog skin + a11y wiring
// (aria-haspopup / aria-expanded, open-state highlight, one open layer at a
// time, outside click + Escape), and the zh-CN catalog wording.

import { afterEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { IntlProvider } from "react-intl";

import { ComposerStatsDock } from "../ComposerStatsDock";
import { TooltipProvider } from "../../ui/tooltip";
import { conversation } from "../../../api";
import { catalogFor } from "../../../i18n";
import { sessionKeys } from "../../../session/queryKeys";
import {
  clearAllLiveStats,
  clearLiveStats,
  publishLiveStats,
} from "../../../session/liveStats";
import type { ThreadEntry, TokenUsage, TurnRecord } from "../../../types/thread";

vi.mock("../../../api", () => ({ conversation: vi.fn() }));

afterEach(() => {
  clearAllLiveStats();
});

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
  live?: import("../../../types/session").StatsSnapshotPayload | null,
) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  });
  if (entries != null) {
    queryClient.setQueryData(sessionKeys.thread("sess-1"), entries);
  }
  if (live != null) {
    publishLiveStats("sess-1", live);
  }
  const rendered = render(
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
  return rendered;
}

function usagePill() {
  return screen.getByRole("button", { name: /1\.8K tok/ });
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
    // Narrow columns keep one row: the activity and usage pills shrink and
    // ellipsize their trailing segment inside the card's measure (the
    // styles.css width mirrors the card) instead of overflowing the column.
    expect(dock.className).not.toContain("flex-wrap");
    expect(usagePill().className).toContain("min-w-0");
    expect(within(usagePill()).getByText("1.8K tok").className).toContain("shrink-0");
    expect(within(usagePill()).getByText("cache hit 64.8%").className).toContain("truncate");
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
    expect(within(pill).getByText("1.8K tok")).toBeInTheDocument();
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
    expect(within(dialog).getByText("Token usage")).toBeInTheDocument();
    // Exact total with thousands grouping (1234 + 567 = 1801).
    expect(within(dialog).getByText("1,801 tok")).toBeInTheDocument();
    expect(within(dialog).getByText("Cache hit")).toBeInTheDocument();
    expect(within(dialog).getByText("64.8%")).toBeInTheDocument();
    expect(within(dialog).getByText("Uncached input")).toBeInTheDocument();
    expect(within(dialog).getByText("434 tok")).toBeInTheDocument();
    expect(within(dialog).getByText("Cache read")).toBeInTheDocument();
    expect(within(dialog).getByText("800 tok")).toBeInTheDocument();
    // Cache write is zero -> omitted.
    expect(within(dialog).queryByText("Cache write")).toBeNull();
    expect(within(dialog).getByText("Output")).toBeInTheDocument();
    expect(within(dialog).getByText("567 tok")).toBeInTheDocument();
    expect(within(dialog).queryByText("Reasoning")).toBeNull();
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
    fireEvent.click(screen.getByRole("button", { name: /6K tok/ }));
    const dialog = screen.getByRole("dialog");
    // total = 5000 + 1000 = 6000; uncached input = 5000 - 2000 - 500 = 2500.
    expect(within(dialog).getByText("6,000 tok")).toBeInTheDocument();
    expect(within(dialog).getByText("40%")).toBeInTheDocument();
    expect(within(dialog).getByText("Cache write")).toBeInTheDocument();
    expect(within(dialog).getByText("2,500 tok")).toBeInTheDocument();
    expect(within(dialog).getByText("2,000 tok")).toBeInTheDocument();
    expect(within(dialog).getByText("500 tok")).toBeInTheDocument();
    expect(within(dialog).getByText("1,000 tok")).toBeInTheDocument();
    // 2500 + 2000 + 500 + 1000 = 6000 -- the additive bucket closure.
    const bucketValues = ["2,500 tok", "2,000 tok", "500 tok", "1,000 tok"].map((text) =>
      Number(
        within(dialog)
          .getByText(text)
          .textContent?.replace(/ tok$/, "")
          .replace(/,/g, ""),
      ),
    );
    expect(bucketValues.reduce((sum, n) => sum + n, 0)).toBe(6000);
    const reasoning = within(dialog).getByText("Reasoning");
    expect(reasoning.closest("div")?.className).toBe(
      within(dialog).getByText("Output").closest("div")?.className,
    );
    expect(within(dialog).getByText("200 tok")).toBeInTheDocument();
  });

  it("renders the zh-CN session copy from the catalog", () => {
    renderDock(
      "sess-1",
      [
        turnEntry({
          usage: { total: usage({ cache_write_tokens: 100, reasoning_tokens: 50 }) },
        }),
      ],
      "zh-CN",
    );
    const pill = screen.getByRole("button", { name: /1\.8K tok/ });
    expect(within(pill).getByText("缓存命中 64.8%")).toBeInTheDocument();
    fireEvent.click(pill);
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByText("Token 用量")).toBeInTheDocument();
    expect(within(dialog).getByText("1,801 tok")).toBeInTheDocument();
    expect(within(dialog).getByText("64.8%")).toBeInTheDocument();
    expect(within(dialog).getByText("缓存命中")).toBeInTheDocument();
    expect(within(dialog).getByText("未缓存输入")).toBeInTheDocument();
    expect(within(dialog).getByText("334 tok")).toBeInTheDocument();
    expect(within(dialog).getByText("缓存读取")).toBeInTheDocument();
    expect(within(dialog).getByText("缓存写入")).toBeInTheDocument();
    expect(within(dialog).getByText("输出")).toBeInTheDocument();
    expect(within(dialog).getByText("思考")).toBeInTheDocument();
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

describe("Activity pill and session stats dialog (ADR-0164 Decision 2/7)", () => {
  const STATS = {
    steps: 3,
    llm_ms: 1200,
    tool_ms: 450,
    ttft_ms: 300,
    ttft_steps: 3,
    decode_ms: 1000,
    decode_tokens: 40,
  };

  it("renders activity first, followed by usage and context, with the fixed pill text", () => {
    const { container } = renderDock("sess-1", [
      turnEntry({ stats: STATS, usage: { total: usage() }, occupancy: OCCUPANCY }),
    ]);
    const dock = container.firstElementChild as HTMLElement;
    const pills = within(dock).getAllByRole("button");
    expect(pills).toHaveLength(3);
    expect(pills[0]).toHaveTextContent("1 turn 3 steps");
    expect(pills[0]).toHaveTextContent("40 tok/s");
    // Narrow columns keep one row: the count stays whole, only the trailing
    // speed segment ellipsizes (mirrors the usage pill's cache-hit tail).
    expect(pills[0]).toHaveClass("min-w-0");
    expect(within(pills[0]).getByText("1 turn 3 steps")).toHaveClass("shrink-0");
    expect(within(pills[0]).getByText("40 tok/s")).toHaveClass("truncate");
    expect(occupancyPill()).toHaveClass("shrink-0");
    expect(pills[1]).toBe(usagePill());
    expect(pills[2]).toBe(occupancyPill());
  });

  it("opens the session stats dialog with the four timing rows", () => {
    renderDock("sess-1", [turnEntry({ stats: STATS })]);
    const pill = screen.getByRole("button", { name: /1 turn 3 steps/ });
    expect(pill).toHaveAttribute("aria-haspopup", "dialog");
    fireEvent.click(pill);
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByText("Session stats")).toBeInTheDocument();
    expect(within(dialog).getByText("Model time")).toBeInTheDocument();
    expect(within(dialog).getByText("1.2 s")).toBeInTheDocument();
    expect(within(dialog).getByText("Tool time")).toBeInTheDocument();
    expect(within(dialog).getByText("0.4 s")).toBeInTheDocument();
    expect(within(dialog).getByText("Avg first token (TTFT)")).toBeInTheDocument();
    expect(within(dialog).getByText("0.1 s")).toBeInTheDocument();
    expect(within(dialog).getByText("Output speed (TPS)")).toBeInTheDocument();
    expect(within(dialog).getByText("40 tok/s")).toBeInTheDocument();
  });

  it("omits missing rows; no speed segment when decode evidence is absent", () => {
    renderDock("sess-1", [
      turnEntry({
        stats: { ...STATS, tool_ms: 0, ttft_steps: 0, decode_ms: 0, decode_tokens: 0 },
      }),
    ]);
    const pill = screen.getByRole("button", { name: /1 turn 3 steps/ });
    expect(pill).not.toHaveTextContent("tok/s");
    fireEvent.click(pill);
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByText("Model time")).toBeInTheDocument();
    expect(within(dialog).queryByText("Tool time")).toBeNull();
    expect(within(dialog).queryByText("Avg first token (TTFT)")).toBeNull();
    expect(within(dialog).queryByText("Output speed (TPS)")).toBeNull();
  });

  it("degrades to a non-clickable static span (tooltip only) when all four rows are missing", async () => {
    renderDock("sess-1", [
      turnEntry({
        stats: {
          steps: 1,
          llm_ms: 0,
          tool_ms: 0,
          ttft_ms: 0,
          ttft_steps: 0,
          decode_ms: 0,
          decode_tokens: 0,
        },
      }),
    ]);
    const span = screen.getByRole("img", { name: "1 turn 1 step" });
    expect(span.tagName).toBe("SPAN");
    expect(screen.queryByRole("button")).toBeNull();
    fireEvent.pointerMove(span);
    const tip = await screen.findByRole("tooltip");
    expect(tip).toHaveTextContent("1 turn 1 step");
  });

  it("hides the activity pill for old sessions without TurnStats", () => {
    renderDock("sess-1", [turnEntry({ usage: { total: usage() }, occupancy: OCCUPANCY })]);
    expect(screen.queryByRole("button", { name: /turn/ })).toBeNull();
  });

  it("overlays the live StatsSnapshot on settled readings and clears when it drops", async () => {
    const live = {
      stats: {
        steps: 2,
        llm_ms: 500,
        tool_ms: 0,
        ttft_ms: 20,
        ttft_steps: 2,
        decode_ms: 400,
        decode_tokens: 10,
      },
      usage: usage({ input_tokens: 1000, cache_read_tokens: 0, cache_write_tokens: 0, output_tokens: 100 }),
      occupancy: { tokens: 150_000, limit: 200_000 },
    };
    renderDock("sess-1", [], "en", live);
    const livePill = screen.getByRole("button", { name: /1 turn 2 steps/ });
    expect(livePill).toHaveTextContent("25 tok/s");
    // The live usage (1100 tok) has no cache hit -> only the live total pill
    // renders alongside the live occupancy percentage.
    expect(screen.getByRole("button", { name: /1\.1K tok/ })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Context occupancy" })).toHaveTextContent("75%");

    await act(async () => {
      clearLiveStats("sess-1");
    });
    await waitFor(() => expect(screen.queryByRole("button", { name: /turn/ })).toBeNull());
    expect(screen.queryByRole("button", { name: "Context occupancy" })).toBeNull();
  });

  it("renders the zh-CN activity copy from the catalog", () => {
    renderDock("sess-1", [turnEntry({ stats: STATS })], "zh-CN");
    const pill = screen.getByRole("button", { name: /1 轮 3 步/ });
    expect(pill).toHaveTextContent("40 tok/s");
    fireEvent.click(pill);
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByText("会话统计")).toBeInTheDocument();
    expect(within(dialog).getByText("模型用时")).toBeInTheDocument();
    expect(within(dialog).getByText("1.2秒")).toBeInTheDocument();
    expect(within(dialog).getByText("工具调用用时")).toBeInTheDocument();
    expect(within(dialog).getByText("0.4秒")).toBeInTheDocument();
    expect(within(dialog).getByText("首 token 平均 (TTFT)")).toBeInTheDocument();
    expect(within(dialog).getByText("0.1秒")).toBeInTheDocument();
    expect(within(dialog).getByText("输出速度 (TPS)")).toBeInTheDocument();
  });
});
