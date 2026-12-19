// The occupancy dock pill's own pins (ADR-0164 Decision 4 revising ADR-0130,
// issue #1272 / #1276): the three evidence states, the ring + percentage
// shape, 70/90 warning colors, the full-sentence hover tooltip (disabled
// while the popover is open), the click-open dialog (header percentage,
// used / limit with no tilde, 4px single-color bar at the exact percentage),
// and the hollow ring's non-clickable posture.

import { describe, expect, it } from "vitest";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { IntlProvider } from "react-intl";

import { OccupancyRing } from "../OccupancyRing";
import { TooltipProvider } from "../../ui/tooltip";
import { CATEGORY_PALETTE } from "../../../theme/vega-theme";
import type { ThreadEntry, TurnRecord } from "../../../types/thread";

// defaultMessage-only (the UsageFooter precedent): the en literals are the
// contract under test. TooltipProvider rides every render -- the app hangs
// one provider at the shell and Radix's Root throws without it.
function renderRing(entries: readonly ThreadEntry[] | null) {
  return render(
    <IntlProvider locale="en" messages={{}} onError={() => {}}>
      <TooltipProvider delayDuration={0}>
        <OccupancyRing entries={entries} />
      </TooltipProvider>
    </IntlProvider>,
  );
}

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

async function hoverOpen(label = "Context occupancy") {
  fireEvent.pointerMove(screen.getByLabelText(label));
  return within(await screen.findByRole("tooltip"));
}

// The hollow span's accessible name: the reading itself rides the label
// (the tooltip is hover-only, so AT never meets the figure otherwise).
const HOLLOW_LABEL = "9K tokens used · context window unknown";

describe("OccupancyRing three states (ADR-0164 Decision 4)", () => {
  it("renders nothing without a reading (null entries, or no turn carries one)", () => {
    const { container } = renderRing(null);
    expect(container.firstChild).toBeNull();
    renderRing([turnEntry()]);
    expect(screen.queryByRole("img")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("renders the hollow track without an arc, no percentage, non-clickable", async () => {
    renderRing([turnEntry({ occupancy: { tokens: 9000, limit: null } })]);
    expect(screen.queryByRole("button")).toBeNull();
    const ring = screen.getByRole("img", { name: HOLLOW_LABEL });
    const circles = ring.querySelectorAll("circle");
    // Track only -- no percentage arc (never a guessed denominator).
    expect(circles).toHaveLength(1);
    expect(ring.textContent).not.toContain("%");
    // The degraded line: the numerator and the honest why.
    expect(
      (await hoverOpen(HOLLOW_LABEL)).getByText("9K tokens used · context window unknown"),
    ).toBeInTheDocument();
  });

  it("renders the percentage arc and the percentage figure for the full ring", () => {
    renderRing([turnEntry({ occupancy: { tokens: 50_000, limit: 200_000 } })]);
    const ring = screen.getByRole("button", { name: "Context occupancy" });
    const arc = ring.querySelectorAll("circle")[1];
    expect(arc).toBeDefined();
    expect(arc.getAttribute("stroke")).toBe("var(--primary)");
    expect(within(ring).getByText("25%")).toBeInTheDocument();
    expect(ring).toHaveAttribute("aria-haspopup", "dialog");
    expect(ring).toHaveAttribute("aria-expanded", "false");
  });

  it("keeps the full-sentence hover tooltip on the closed full ring", async () => {
    renderRing([turnEntry({ occupancy: { tokens: 50_000, limit: 200_000 } })]);
    expect(
      (await hoverOpen()).getByText("25% · 50K / 200K of context used"),
    ).toBeInTheDocument();
  });

  it("floors percentages on the shared formatPercent throat", async () => {
    renderRing([turnEntry({ occupancy: { tokens: 150_000, limit: 160_000 } })]);
    expect(
      (await hoverOpen()).getByText("93.7% · 150K / 160K of context used"),
    ).toBeInTheDocument();
    expect(
      within(screen.getByRole("button", { name: "Context occupancy" })).getByText(
        "93.7%",
      ),
    ).toBeInTheDocument();
  });

  it("a non-positive snapshot window is the hollow shape, never a divide-by hazard", async () => {
    renderRing([turnEntry({ occupancy: { tokens: 9000, limit: 0 } })]);
    expect(screen.queryByRole("button")).toBeNull();
    const ring = screen.getByRole("img", { name: HOLLOW_LABEL });
    expect(ring.querySelectorAll("circle")).toHaveLength(1);
    expect(
      (await hoverOpen(HOLLOW_LABEL)).getByText("9K tokens used · context window unknown"),
    ).toBeInTheDocument();
  });

  it("the arc takes the warning color above 70% and danger above 90%", () => {
    const warn = renderRing(
      [turnEntry({ occupancy: { tokens: 150_000, limit: 200_000 } })],
    );
    expect(
      within(warn.container)
        .getByRole("button", { name: "Context occupancy" })
        .querySelectorAll("circle")[1]
        .getAttribute("stroke"),
    ).toBe("var(--warning)");
    warn.unmount();
    const danger = renderRing(
      [turnEntry({ occupancy: { tokens: 190_000, limit: 200_000 } })],
    );
    expect(
      within(danger.container)
        .getByRole("button", { name: "Context occupancy" })
        .querySelectorAll("circle")[1]
        .getAttribute("stroke"),
    ).toBe("var(--destructive)");
  });

  it("the latest reading wins -- a later turn without one does not erase it", async () => {
    renderRing([
      turnEntry({ occupancy: { tokens: 10_000, limit: 200_000 } }),
      turnEntry(),
    ]);
    expect(
      (await hoverOpen()).getByText("5% · 10K / 200K of context used"),
    ).toBeInTheDocument();
  });
});

describe("OccupancyRing click-open dialog (ADR-0164 Decision 4)", () => {
  function openDialog() {
    const trigger = screen.getByRole("button", { name: "Context occupancy" });
    fireEvent.click(trigger);
    return { trigger, dialog: screen.getByRole("dialog") };
  }

  it("shows the header percentage, the used / limit scope without a tilde, and a 4px bar", () => {
    renderRing([turnEntry({ occupancy: { tokens: 50_000, limit: 200_000 } })]);
    const { trigger, dialog } = openDialog();
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    expect(trigger.classList.contains("bg-transit")).toBe(true);
    expect(trigger.classList.contains("text-foreground")).toBe(true);
    expect(within(dialog).getByText("Context used 25%")).toBeInTheDocument();
    expect(within(dialog).getByText("50K / 200K")).toBeInTheDocument();
    expect(dialog.textContent).not.toContain("~");
    const bar = within(dialog).getByRole("progressbar", {
      name: "Context occupancy",
    });
    expect(bar.className).toContain("h-1");
    const fill = bar.firstElementChild as HTMLElement;
    expect(fill.style.width).toBe("25%");
    expect(fill.className).toContain("bg-primary");
    // The composition breakdown is P3, not part of this ticket.
    expect(within(dialog).queryByRole("term")).toBeNull();
  });

  it("bar length follows the exact percentage while the header stays floored", () => {
    renderRing([turnEntry({ occupancy: { tokens: 150_000, limit: 160_000 } })]);
    const { dialog } = openDialog();
    expect(within(dialog).getByText("Context used 93.7%")).toBeInTheDocument();
    const bar = within(dialog).getByRole("progressbar");
    // The AT values floor like every visible surface -- no rounding throat.
    expect(bar).toHaveAttribute("aria-valuenow", "93");
    expect(bar).toHaveAttribute("aria-valuetext", "93.7%");
    const fill = bar.firstElementChild as HTMLElement;
    expect(fill.style.width).toBe("93.75%");
  });

  it("disables the hover tooltip while the dialog is open", async () => {
    renderRing([turnEntry({ occupancy: { tokens: 50_000, limit: 200_000 } })]);
    const trigger = screen.getByRole("button", { name: "Context occupancy" });
    fireEvent.click(trigger);
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    fireEvent.pointerMove(trigger);
    expect(screen.queryByRole("tooltip")).toBeNull();
  });

  it("closes on Escape and restores the closed trigger state", () => {
    renderRing([turnEntry({ occupancy: { tokens: 50_000, limit: 200_000 } })]);
    const { trigger, dialog } = openDialog();
    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    expect(trigger.classList.contains("bg-transit")).toBe(false);
  });

  it("closes on an outside click", async () => {
    renderRing([turnEntry({ occupancy: { tokens: 50_000, limit: 200_000 } })]);
    openDialog();
    // Radix attaches its pointerdown listener on a setTimeout(0) after mount.
    await new Promise((r) => setTimeout(r, 0));
    fireEvent.pointerDown(document.body, { button: 0 });
    fireEvent.pointerUp(document.body, { button: 0 });
    fireEvent.click(document.body);
    await new Promise((r) => setTimeout(r, 0));
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

// #1837 (ADR-0164 Decision 4 follow-up): the heuristic composition rides
// the optional snapshot breakdown -- a segmented bar sized at the exact
// percentage, three tilde-prefixed legend rows with same-source swatches,
// zero-width segments filtered, and the P1 single-color fallback when the
// breakdown is absent.
describe("OccupancyRing composition breakdown (#1837)", () => {
  function openDialog() {
    fireEvent.click(screen.getByRole("button", { name: "Context occupancy" }));
    return screen.getByRole("dialog");
  }

  /** jsdom normalizes inline hex colors to the computed rgb() form. */
  function cssRgb(hex: string): string {
    const n = parseInt(hex.slice(1), 16);
    return `rgb(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255})`;
  }
  const paletteRgb = CATEGORY_PALETTE.slice(0, 3).map(cssRgb);

  const breakdown = {
    system_tokens: 10_000,
    tools_tokens: 20_000,
    message_tokens: 70_000,
  };

  it("segments the bar by estimated share and renders three tilde rows", () => {
    renderRing([
      turnEntry({
        occupancy: { tokens: 50_000, limit: 200_000, breakdown },
      }),
    ]);
    const dialog = openDialog();
    // Header percentage and used / limit scope stay exact (no tilde).
    expect(within(dialog).getByText("Context used 25%").textContent).not.toContain("~");
    expect(within(dialog).getByText("50K / 200K").textContent).not.toContain("~");
    const bar = within(dialog).getByRole("progressbar");
    const fill = bar.firstElementChild as HTMLElement;
    // Total length stays the exact percentage; the segment row clips to it
    // so the 2px per-segment floor can never bleed past the exact length on
    // a tiny percentage.
    expect(fill.style.width).toBe("25%");
    expect(fill.className).toContain("overflow-hidden");
    const segments = Array.from(fill.children) as HTMLElement[];
    expect(segments).toHaveLength(3);
    expect(segments.map((s) => s.style.flexGrow)).toEqual(["10000", "20000", "70000"]);
    expect(segments.map((s) => s.style.backgroundColor)).toEqual(paletteRgb);
    // Every segment carries the 2px floor.
    for (const segment of segments) {
      expect(segment.style.minWidth).toBe("2px");
    }
    // Three rows, each with a same-source swatch and a `~` estimate.
    const terms = within(dialog).getAllByRole("term");
    expect(terms.map((term) => term.textContent)).toEqual([
      "System prompt",
      "Tool definitions",
      "Messages",
    ]);
    expect(terms.map((term) => term.querySelector("span")?.style.backgroundColor)).toEqual(
      paletteRgb,
    );
    expect(within(dialog).getByText("~10K")).toBeInTheDocument();
    expect(within(dialog).getByText("~20K")).toBeInTheDocument();
    expect(within(dialog).getByText("~70K")).toBeInTheDocument();
  });

  it("filters zero-width segments and never paints a fake fill at 0%", () => {
    const first = renderRing([
      turnEntry({
        occupancy: {
          tokens: 50_000,
          limit: 200_000,
          breakdown: { system_tokens: 0, tools_tokens: 10_000, message_tokens: 20_000 },
        },
      }),
    ]);
    let dialog = openDialog();
    const fill = within(dialog).getByRole("progressbar").firstElementChild as HTMLElement;
    expect(fill.children).toHaveLength(2);
    expect((fill.children[0] as HTMLElement).style.backgroundColor).toBe(paletteRgb[1]);
    first.unmount();

    renderRing([
      turnEntry({
        occupancy: {
          tokens: 0,
          limit: 200_000,
          breakdown: { system_tokens: 0, tools_tokens: 0, message_tokens: 0 },
        },
      }),
    ]);
    dialog = openDialog();
    // No segment is drawn when there is nothing to fill.
    expect(within(dialog).getByRole("progressbar").firstElementChild).toBeNull();
    // The three rows still read ~0 (honest zero estimate, not a hidden row).
    expect(within(dialog).getAllByRole("term")).toHaveLength(3);
    expect(within(dialog).getAllByText("~0")).toHaveLength(3);
  });

  it("falls back to the P1 single-color bar when breakdown is absent", () => {
    renderRing([turnEntry({ occupancy: { tokens: 50_000, limit: 200_000 } })]);
    const dialog = openDialog();
    const fill = within(dialog).getByRole("progressbar")
      .firstElementChild as HTMLElement;
    expect(fill.className).toContain("bg-primary");
    expect(fill.style.width).toBe("25%");
    expect(within(dialog).queryByRole("term")).toBeNull();
  });
});
