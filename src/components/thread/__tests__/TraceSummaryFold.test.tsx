import { describe, expect, it } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { IntlProvider } from "react-intl";
import type { ReactElement } from "react";

import { summaryLanguage } from "../turn-visual";
import { TraceSummaryFold } from "../TraceSummaryFold";

function renderWithProviders(ui: ReactElement) {
  return render(
    <IntlProvider locale="en" messages={{}} onError={() => {}}>
      {ui}
    </IntlProvider>,
  );
}

// Issue #1363: the expanded summary block is a height-capped scroll
// container; tabindex/region semantics put it on the keyboard path (the
// scroll is browser-native once the container can take focus).
describe("TraceSummaryFold scroll container (issue #1363)", () => {
  it("keeps the block unmounted while collapsed", () => {
    renderWithProviders(
      <TraceSummaryFold
        summary="SELECT * FROM result_1"
        summaryClassName="trace-summary"
      />,
    );
    expect(document.querySelector(".summary-fold-block")).toBeNull();
  });

  it("exposes the expanded block as a focusable scrollable region", () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold
        summary="SELECT * FROM result_1"
        summaryClassName="trace-summary"
      />,
    );
    const toggle = container.querySelector(".summary-fold-toggle");
    expect(toggle).not.toBeNull();
    fireEvent.click(toggle as Element);
    const block = document.querySelector(".summary-fold-block");
    expect(block).not.toBeNull();
    expect(block).toHaveAttribute("tabindex", "0");
    expect(block).toHaveAttribute("role", "region");
    expect(block).toHaveAttribute("aria-label", "Full summary");
    // A stray `//` comment at the fragment's children position compiles to
    // literal text (#1363 review); the block must carry only its content.
    expect(screen.queryByText(/Keyboard-reachable/)).not.toBeInTheDocument();
  });
});

// Issue #1604: a success row's result excerpt folds into the expand block
// beside the argument summary -- same capped block, two columns.
describe("TraceSummaryFold result excerpt column (issue #1604)", () => {
  it("shows the summary and the result excerpt as columns of one block", () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold
        summary="SELECT * FROM result_1"
        summaryClassName="trace-summary"
        resultExcerpt="42 rows returned"
      />,
    );
    fireEvent.click(container.querySelector(".summary-fold-toggle") as Element);
    const block = document.querySelector(".summary-fold-block");
    expect(block).not.toBeNull();
    expect(block).toHaveTextContent("SELECT * FROM result_1");
    expect(block).toHaveTextContent("42 rows returned");
    // The columnar shape itself: the excerpt rides the divider-bearing
    // right column, not a stacked second paragraph.
    const divider = block?.querySelector(".border-l");
    expect(divider).not.toBeNull();
    expect(divider).toHaveTextContent("42 rows returned");
  });

  it("keeps the single-column block when no excerpt is given", () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold
        summary="SELECT * FROM result_1"
        summaryClassName="trace-summary"
      />,
    );
    fireEvent.click(container.querySelector(".summary-fold-toggle") as Element);
    const block = document.querySelector(".summary-fold-block");
    expect(block?.textContent).toBe("SELECT * FROM result_1");
    // No excerpt means no divider column -- the absent face must not
    // regress into an empty right column with a stray hairline.
    expect(block?.querySelector(".border-l")).toBeNull();
  });
});

// Issue #1621: an edit entry's replacement count renders as the expand
// block's lead line -- readable beside the strings it names, present only
// when the entry carries one.
describe("TraceSummaryFold replacements line (issue #1621)", () => {
  it("renders the count as the block's lead line when given", () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold
        summary="s.py"
        summaryClassName="trace-summary"
        replacements={2}
      />,
    );
    fireEvent.click(container.querySelector(".summary-fold-toggle") as Element);
    const block = document.querySelector(".summary-fold-block");
    expect(block).toHaveTextContent("Replaced 2 occurrences");
    // The lead line rides its own rule-bearing row above the summary.
    const lead = block?.querySelector(".border-b");
    expect(lead).not.toBeNull();
    expect(lead).toHaveTextContent("Replaced 2 occurrences");
  });

  it("keeps the block without the line when no count is given", () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold
        summary="SELECT * FROM result_1"
        summaryClassName="trace-summary"
      />,
    );
    fireEvent.click(container.querySelector(".summary-fold-toggle") as Element);
    const block = document.querySelector(".summary-fold-block");
    expect(block?.textContent).toBe("SELECT * FROM result_1");
    expect(block?.querySelector(".border-b")).toBeNull();
  });
});

// Issue #1636: a cut summary's expand block upgrades to the persisted full
// text when the wire carries one; absent detail keeps the bounded head (an
// uncut argument, a pre-#1636 record, the approval card).
describe("TraceSummaryFold summary detail upgrade (issue #1636)", () => {
  it("expands to the full text when the detail is present", () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold
        summary="SELECT …"
        summaryDetail="SELECT * FROM people WHERE region = 'north'"
        summaryClassName="trace-summary"
      />,
    );
    // The line itself stays the bounded head.
    expect(container.querySelector(".trace-summary")).toHaveTextContent(
      "SELECT …",
    );
    fireEvent.click(container.querySelector(".summary-fold-toggle") as Element);
    const block = document.querySelector(".summary-fold-block");
    expect(block).toHaveTextContent("SELECT * FROM people WHERE region = 'north'");
    expect(block).not.toHaveTextContent("SELECT …");
  });

  it("keeps the head in the block when no detail is given", () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold
        summary="SELECT * FROM result_1"
        summaryClassName="trace-summary"
      />,
    );
    fireEvent.click(container.querySelector(".summary-fold-toggle") as Element);
    expect(document.querySelector(".summary-fold-block")).toHaveTextContent(
      "SELECT * FROM result_1",
    );
  });

  it("upgrades the argument column of the two-column block too", () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold
        summary="SELECT …"
        summaryDetail="SELECT * FROM people"
        summaryClassName="trace-summary"
        resultExcerpt="42 rows returned"
      />,
    );
    fireEvent.click(container.querySelector(".summary-fold-toggle") as Element);
    const block = document.querySelector(".summary-fold-block");
    expect(block).toHaveTextContent("SELECT * FROM people");
    expect(block).toHaveTextContent("42 rows returned");
  });
});

// ADR-0165 shared highlighter on the trace summary surface: only the built-in
// tools whose summary argument is SQL (explore / materialize) carry a grammar
// hint; every other summary keeps the plain monospace face.
describe("TraceSummaryFold SQL summary highlighting (ADR-0165)", () => {
  it("maps only the SQL built-in tools to the sql grammar", () => {
    expect(summaryLanguage("explore")).toBe("sql");
    expect(summaryLanguage("materialize")).toBe("sql");
    expect(summaryLanguage("describe")).toBeNull();
    expect(summaryLanguage("sample")).toBeNull();
    expect(summaryLanguage("mcp__db__query")).toBeNull();
  });

  it("highlights the inline and expanded SQL summary", async () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold
        summary="SELECT id FROM t"
        summaryDetail="SELECT id, name FROM t WHERE id = 1"
        summaryClassName="trace-summary"
        summaryLang="sql"
      />,
    );
    fireEvent.click(container.querySelector(".summary-fold-toggle") as Element);
    await waitFor(() => {
      expect(
        container.querySelector(
          ".summary-fold-block span[style*='var(--shiki-token-keyword)']",
        ),
      ).not.toBeNull();
    });
    const block = container.querySelector(".summary-fold-block");
    expect(block?.textContent).toBe("SELECT id, name FROM t WHERE id = 1");
    expect(
      block?.querySelector("span[style*='var(--shiki-token-keyword)']")?.textContent,
    ).toBe("SELECT");
    const line = container.querySelector(".trace-summary");
    expect(line?.textContent).toBe("SELECT id FROM t");
    expect(line?.querySelector("span[style*='var(--shiki-']")).not.toBeNull();
  });

  it("keeps a summary without a language hint plain", () => {
    const { container } = renderWithProviders(
      <TraceSummaryFold summary="SELECT 1" summaryClassName="trace-summary" />,
    );
    expect(container.querySelector(".trace-summary span")).toBeNull();
  });
});
