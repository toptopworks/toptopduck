import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import embed from "vega-embed";
import { IntlProvider } from "react-intl";
import type { ReactElement } from "react";

import { DelegationSubTraceBody } from "../DelegationSubTraceBody";
import { TooltipProvider } from "../../ui/tooltip";
import { TraceRowList } from "../TraceRow";
import type { TraceEntry, TraceRound } from "../../../types/thread";

// A fence chart may ride the sub-agent's prose; jsdom cannot run vega-embed,
// so its render is mocked (a resolved embed = the chart surface draws) --
// the pin below is then meaningful, not vacuous.
vi.mock("vega-embed", () => ({
  default: vi.fn().mockResolvedValue({ finalize: vi.fn(), view: { resize: vi.fn() } }),
}));

// The delegation row's inline sub-trace (issue #1355, retiring the #934
// modal): the row head carries the fold toggle, and the open fold renders
// the panel full width beneath the row -- the sub-agent's rounds in the
// main trace's folding posture, with the usage subtotal as the closing
// receipt (the task head rides the running face only).

function renderWithProviders(ui: ReactElement) {
  return render(
    <IntlProvider locale="en" messages={{}} onError={() => {}}>
      <TooltipProvider delayDuration={0}>{ui}</TooltipProvider>
    </IntlProvider>,
  );
}

// The SQL summaries render as highlighted token spans (ADR-0165), so
// getByText / queryByText miss them once the spans mount; the summary rows
// assert on text content instead (plain rows ride the same list).
const summaryTexts = (container: HTMLElement): string[] =>
  Array.from(container.querySelectorAll(".trace-summary")).map((el) => el.textContent);

// A delegation entry carrying one nested sub-round: prose + a succeeded and
// a failed sub-call, the same shape the Rust slim projection persists.
const SUB_ROUND: TraceRound = {
  text: "Checking the sheet first.",
  calls: [
    {
      name: "explore",
      operation_kind: "read",
      summary: "SELECT count(*) AS n FROM result_1",
      success: true,
      result_excerpt: "",
    },
    {
      name: "materialize",
      operation_kind: "write",
      summary: "SELECT * FROM missing",
      success: false,
      result_excerpt: "no such table",
    },
  ],
};

const DELEGATION: TraceEntry = {
  name: "analyst",
  operation_kind: "execute",
  summary: "clean the sheet",
  success: true,
  result_excerpt: "",
  sub_rounds: [SUB_ROUND],
};

// The settled composition (TurnCard): every row gets the panel body; only
// the delegation entry's row carries the fold.
function renderSettledTrace(
  renderSubTrace: (entry: TraceEntry) => ReactElement = (entry) => (
    <DelegationSubTraceBody subRounds={entry.sub_rounds} />
  ),
) {
  return renderWithProviders(
    <TraceRowList entries={[DELEGATION]} renderSubTrace={renderSubTrace} />,
  );
}

describe("DelegationSubTraceBody inline panel (issue #1355)", () => {
  it("keeps the panel closed until the row fold opens it, then renders the sub-rounds", () => {
    const { container } = renderSettledTrace();
    // Closed by default: neither the panel nor the sub-round content is in
    // the document.
    expect(document.querySelector(".subtrace-panel")).toBeNull();
    expect(screen.queryByText("Checking the sheet first.")).not.toBeInTheDocument();
    // The row-line toggle rides the summary line's flex centering -- mt-0
    // cancels the block-flow breathing gap (the same twMerge-override
    // species the #876 Badge shrink pin covers).
    expect(container.querySelector(".subtrace-toggle")).toHaveClass("mt-0");
    fireEvent.click(screen.getByRole("button", { name: /sub-agent trace/i }));
    // The settled panel rides as pure trace -- no task head (the row line
    // above already previews the task) and no title (the row head already
    // names the delegation).
    expect(document.querySelector(".subtrace-task")).toBeNull();
    expect(document.querySelector(".subtrace-title")).toBeNull();
    // The sub-round's prose renders; its tool string sits behind the round's
    // step fold (the main trace's posture), collapsed by default.
    expect(screen.getByText("Checking the sheet first.")).toBeInTheDocument();
    expect(summaryTexts(container)).not.toContain("SELECT count(*) AS n FROM result_1");
    const stepToggle = screen.getByRole("button", {
      name: "Trace · explore ×1 · materialize ×1 · failed ×1",
    });
    expect(stepToggle).toHaveAttribute("aria-expanded", "false");
    expect(container.querySelector(".trace-failed-count")).toHaveClass("text-destructive");
    fireEvent.click(stepToggle);
    expect(summaryTexts(container)).toContain("SELECT count(*) AS n FROM result_1");
    // The failed sub-call keeps its bounded excerpt -- the cross-turn
    // failure anchor.
    expect(screen.getByText("no such table")).toBeInTheDocument();
    // The fold closes: a second click unmounts the panel (and its inner
    // step fold with it) -- the ephemerality the settle-swap collapse
    // leans on (#1355's known limitation).
    fireEvent.click(screen.getByRole("button", { name: /sub-agent trace/i }));
    expect(document.querySelector(".subtrace-panel")).toBeNull();
    expect(screen.queryByText("Checking the sheet first.")).not.toBeInTheDocument();
  });

  it("renders the round's thinking fold collapsed, expandable beneath the fold", () => {
    const thinkingRound: TraceRound = {
      thinking: { duration_ms: 1200, text: "inner reasoning" },
      text: "Checking the sheet first.",
      calls: [],
    };
    const { container } = renderSettledTrace(() => (
      <DelegationSubTraceBody
        subRounds={[thinkingRound]}
      />
    ));
    fireEvent.click(screen.getByRole("button", { name: /sub-agent trace/i }));
    // The honest fold head is present; the raw text stays folded until the
    // fold opens (the main trace's collapsed posture, per round).
    const toggles = container.querySelectorAll(".thinking-toggle");
    expect(toggles).toHaveLength(1);
    expect(toggles[0].getAttribute("aria-expanded")).toBe("false");
    // A sub-round with no calls renders no step fold at all -- no count
    // head must appear (TraceStepFold's empty guard, the only line of
    // defense on this face).
    expect(container.querySelectorAll(".trace-toggle")).toHaveLength(0);
    expect(screen.queryByText("inner reasoning")).not.toBeInTheDocument();
    fireEvent.click(toggles[0]);
    expect(screen.getByText("inner reasoning")).toBeInTheDocument();
  });

  it("shows the fold only where the entry carries a sub-trace", () => {
    const plain: TraceEntry = {
      name: "explore",
      operation_kind: "read",
      summary: "SELECT 1",
      success: true,
      result_excerpt: "",
    };
    const { container } = renderWithProviders(
      <TraceRowList
        entries={[DELEGATION, plain]}
        renderSubTrace={(entry) => (
          <DelegationSubTraceBody subRounds={entry.sub_rounds} />
        )}
      />,
    );
    const toggles = container.querySelectorAll(".subtrace-toggle");
    expect(toggles).toHaveLength(1);
  });

  // The fold's click isolation (carried from the modal's PR #946 review):
  // the whole summary line is the row fold's click target, so folding the
  // sub-trace must not also toggle the summary. The positive control first
  // -- clicking the summary line grows the expand block, proving the fold
  // path is live in this composition (otherwise the negative half would be
  // vacuous).
  it("folding the sub-trace leaves the row's summary fold collapsed", () => {
    const { container } = renderSettledTrace();
    const toggles = container.querySelectorAll(".summary-fold-toggle");
    expect(toggles).toHaveLength(1);
    fireEvent.click(toggles[0]);
    expect(container.querySelector(".summary-fold-block")).not.toBeNull();
    fireEvent.click(toggles[0]);
    expect(container.querySelector(".summary-fold-block")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /sub-agent trace/i }));
    // Opening the panel must not also toggle the row's summary fold.
    expect(container.querySelector(".summary-fold-block")).toBeNull();
  });
});

it("keeps a vega-lite fence in the sub-trace static (issue #1093 pin)", async () => {
  // The panel mounts RoundProse bare -- never through Thread's stage link
  // -- so its fences are static content: the chart itself draws, but no
  // click affordance may exist.
  const fenceRound: TraceRound = {
    ...SUB_ROUND,
    text: "```vega-lite\n{\"mark\": \"bar\"}\n```",
  };
  renderSettledTrace(() => (
    <DelegationSubTraceBody
      subRounds={[fenceRound]}
    />
  ));
  fireEvent.click(screen.getByRole("button", { name: /sub-agent trace/i }));
  await waitFor(() => expect(vi.mocked(embed)).toHaveBeenCalledTimes(1));
  expect(
    screen.queryByRole("button", { name: "View chart in the results pane" }),
  ).not.toBeInTheDocument();
});

// The panel's usage subtotal receipt (ADR-0129 Decision 6, issue #1270):
// a built-in turn's delegation row carries the sub-agent's subtotal as
// the panel's closing line; absent for external-runtime turns (their
// process aggregate never splits).
describe("DelegationSubTraceBody usage subtotal (ADR-0129, issue #1270)", () => {
  // The shared subtotal fixture: one delegation entry whose sub-agent
  // carried input 40 + output 10 (no cache buckets).
  function renderSubtotalTrace() {
    renderSettledTrace((entry) => (
      <DelegationSubTraceBody
        subRounds={entry.sub_rounds}
        usage={{
          input_tokens: 40,
          cache_read_tokens: 0,
          cache_write_tokens: 0,
          output_tokens: 10,
        }}
      />
    ));
  }

  it("renders the sub-agent's subtotal when provided", () => {
    renderSubtotalTrace();
    fireEvent.click(screen.getByRole("button", { name: /sub-agent trace/i }));
    // The receipt closes the panel behind the sub-rounds (the #1361
    // layout: usage moved from the head to the tail).
    const rounds = document.querySelectorAll(".trace-round");
    const receipt = document.querySelector(".subtrace-usage");
    expect(rounds).toHaveLength(1);
    expect(receipt).not.toBeNull();
    expect(
      rounds[0].compareDocumentPosition(receipt as Element) &
      Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    // The pill form (issue #1278): the subtotal reads as the derived total
    // (input 40 + output 10); the buckets ride the pill's Popover.
    const footer = document.querySelector(".usage-footer");
    expect(footer?.textContent).toContain("Usage 50 tok");
  });

  it("opens the subtotal pill's bucket detail from the panel tail", () => {
    renderSubtotalTrace();
    fireEvent.click(screen.getByRole("button", { name: /sub-agent trace/i }));
    fireEvent.click(screen.getByRole("button", { name: "Usage 50 tok" }));
    // The detail portals to body (Radix); the zero-cache fixture keeps every
    // bucket row, with uncached input carrying the full prompt side.
    const detail = screen
      .getByText("Turn usage")
      .closest("[data-slot=\"popover-content\"]");
    expect(detail).not.toBeNull();
    expect(detail?.textContent).toContain("Uncached input");
    expect(detail?.textContent).toContain("40 tok");
    expect(detail?.textContent).toContain("Output");
    expect(detail?.textContent).toContain("10 tok");
  });

  it("renders no subtotal when the turn carried none", () => {
    renderSettledTrace();
    fireEvent.click(screen.getByRole("button", { name: /sub-agent trace/i }));
    expect(screen.queryByText(/^Usage /)).not.toBeInTheDocument();
  });
});

// Issue #1363: the task head is a height-capped scroll container riding
// the thinking-block posture; tabindex/region semantics put it on the
// keyboard path (the scroll is browser-native once the container can
// take focus).
describe("DelegationSubTraceBody task head (issue #1363)", () => {
  it("exposes the live task head as a focusable scrollable region", () => {
    renderWithProviders(
      <DelegationSubTraceBody task="clean the sheet" subRounds={[SUB_ROUND]} />,
    );
    const head = document.querySelector(".subtrace-task");
    expect(head).not.toBeNull();
    expect(head).toHaveAttribute("tabindex", "0");
    expect(head).toHaveAttribute("role", "region");
    expect(head).toHaveAttribute("aria-label", "Delegation task");
    // A stray `//` comment at the children position compiles to literal
    // text (#1363 review); the head must carry only its content.
    expect(screen.queryByText(/Keyboard-reachable/)).not.toBeInTheDocument();
  });
});
