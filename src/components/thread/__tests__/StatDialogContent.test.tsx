// The shared stat-dialog skin pins (ADR-0164 Decision 5): title row left
// icon + title against the right scope value, the hairline divider, and the
// two-column dl rows with muted labels / foreground tabular figures plus a
// truncation-recovery tooltip on the label.

import { describe, expect, it } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";

import { StatDialogContent, StatDialogRows } from "../StatDialogContent";
import { TooltipProvider } from "../../ui/tooltip";

function renderSkin() {
  return render(
    <TooltipProvider delayDuration={0}>
      <StatDialogContent
        icon={<svg data-testid="icon" aria-hidden="true" />}
        title="Session usage"
        scope="1,801"
      >
        <StatDialogRows
          rows={[
            { key: "uncached", label: "Uncached input", value: "434" },
            { key: "reasoning", label: "Reasoning", value: "200", child: true },
          ]}
        />
      </StatDialogContent>
    </TooltipProvider>,
  );
}

describe("StatDialogContent skin (ADR-0164 Decision 5)", () => {
  it("renders the title row: icon + title left, scope right, and a 0.5px divider", () => {
    const { container } = renderSkin();
    expect(screen.getByTestId("icon")).toBeInTheDocument();
    expect(screen.getByText("Session usage")).toBeInTheDocument();
    expect(screen.getByText("1,801")).toBeInTheDocument();
    // The divider is the hairline top border on the body wrapper.
    const divider = container.querySelector("div.mt-2");
    expect(divider?.className).toContain("border-t-[0.5px]");
    expect(divider?.className).toContain("border-border");
  });

  it("renders the rows' labels muted against foreground tabular numbers", () => {
    renderSkin();
    const label = screen.getByText("Uncached input");
    expect(label.closest("dt")?.className).toContain("text-muted-foreground");
    const value = screen.getByText("434");
    expect(value.tagName).toBe("DD");
    expect(value.className).toContain("text-foreground");
    expect(value.className).toContain("tabular-nums");
  });

  it("indents a child row", () => {
    renderSkin();
    const childValue = screen.getByText("200");
    expect(childValue.parentElement?.className).toContain("pl-4");
  });

  it("uses a dl with one div per row", () => {
    const { container } = renderSkin();
    const list = container.querySelector("dl");
    expect(list).not.toBeNull();
    expect(list?.children).toHaveLength(2);
    expect(list?.querySelectorAll("dt")).toHaveLength(2);
    expect(list?.querySelectorAll("dd")).toHaveLength(2);
  });

  it("surfaces the full label in a tooltip when the label truncates", async () => {
    renderSkin();
    fireEvent.pointerMove(screen.getByText("Uncached input"));
    const tooltip = await screen.findByRole("tooltip");
    expect(tooltip).toHaveTextContent("Uncached input");
  });
});
