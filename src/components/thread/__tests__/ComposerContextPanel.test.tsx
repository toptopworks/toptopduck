import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactElement } from "react";
import { IntlProvider } from "react-intl";

import { ComposerContextPanel } from "../ComposerContextPanel";

// ComposerContextPanel is the "+" data menu (ADR-0156 adds the directory
// entry beside the files entry; ADR-0157 unifies both onto the composer's
// data staging -- every pick STAGES, in both postures; the retired shapes:
// the cold-start disabled directory entry with its reason copy, the
// add-side loading lock, the pending count chip). Mocked dialog plugin so
// the view never hits Tauri (ADR-0029).
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

import { open } from "@tauri-apps/plugin-dialog";

function renderMenu(
  props: Partial<{
    onStageFiles: (paths: string[]) => void;
    onStageDirectory: (path: string) => void;
  }> = {},
) {
  const onStageFiles = props.onStageFiles ?? vi.fn();
  const onStageDirectory = props.onStageDirectory ?? vi.fn();
  const view: ReactElement = (
    <IntlProvider locale="en" messages={{}} onError={() => {}}>
      <ComposerContextPanel
        onStageFiles={onStageFiles}
        onStageDirectory={onStageDirectory}
      />
    </IntlProvider>
  );
  return { ...render(view), onStageFiles, onStageDirectory };
}

// Radix dropdown opens on pointerdown (the #1595 posture), so the open
// gesture is pointerDown + click on the trigger.
function openMenu() {
  const trigger = screen.getByRole("button", { name: "Add data" });
  fireEvent.pointerDown(trigger);
  fireEvent.click(trigger);
}

describe("ComposerContextPanel (+ data menu)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("offers both entries from the single + trigger", () => {
    renderMenu();
    openMenu();
    expect(screen.getByRole("menuitem", { name: /^File/ })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: /^Directory/ })).toBeInTheDocument();
    // The menu states the file entry's format coverage before the dialog
    // opens (the dsh-style scope hint).
    expect(screen.getByRole("menuitem", { name: /^File/ })).toHaveTextContent(/Parquet/);
    expect(screen.getByRole("menuitem", { name: /^Directory/ })).toHaveTextContent(/Parquet/);
    // The group header names the panel once (the trigger's aria-label is
    // the same string; this is the menu's own visible copy).
    expect(screen.getByText("Add data")).toBeInTheDocument();
    // No bar rect here (the bare harness): the null-geometry fallback holds
    // the class seat, not a measured inline width.
    expect(screen.getByRole("menu")).toHaveClass("min-w-52");
  });

  it("seats the panel at the bar's measured geometry (the card's twin)", () => {
    render(
      <IntlProvider locale="en" messages={{}} onError={() => {}}>
        <form className="question-bar">
          <ComposerContextPanel onStageFiles={vi.fn()} onStageDirectory={vi.fn()} />
        </form>
      </IntlProvider>,
    );
    const bar = document.querySelector("form.question-bar") as HTMLElement;
    const trigger = screen.getByRole("button", { name: "Add data" });
    vi.spyOn(bar, "getBoundingClientRect").mockReturnValue({
      left: 100,
      right: 900,
      top: 500,
      bottom: 596,
      width: 800,
      height: 96,
      x: 100,
      y: 500,
      toJSON: () => ({}),
    } as DOMRect);
    vi.spyOn(trigger, "getBoundingClientRect").mockReturnValue({
      left: 100,
      right: 136,
      top: 540,
      bottom: 576,
      width: 36,
      height: 36,
      x: 100,
      y: 540,
      toJSON: () => ({}),
    } as DOMRect);
    // The press measures the bar in the same event that flips the menu
    // open, so the panel mounts already seated: the card's width as an
    // inline style, floating above (side top).
    fireEvent.pointerDown(trigger);
    fireEvent.click(trigger);
    const panel = screen.getByRole("menu");
    expect(panel.style.width).toBe("800px");
    expect(panel).toHaveAttribute("data-side", "top");
  });

  it("stages a file pick through onStageFiles (both postures stage, ADR-0157)", async () => {
    vi.mocked(open).mockResolvedValue(["/a.csv", "/b.csv"]);
    const { onStageFiles } = renderMenu();
    openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: /^File/ }));
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ multiple: true }));
    await waitFor(() => expect(onStageFiles).toHaveBeenCalledWith(["/a.csv", "/b.csv"]));
  });

  it("stages a directory pick through onStageDirectory (enabled in both postures)", async () => {
    vi.mocked(open).mockResolvedValue("/data/logs");
    const { onStageDirectory } = renderMenu();
    openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: /^Directory/ }));
    expect(open).toHaveBeenCalledWith(
      expect.objectContaining({ directory: true, multiple: false }),
    );
    await waitFor(() => expect(onStageDirectory).toHaveBeenCalledWith("/data/logs"));
  });

  it("does not call back when the dialog is cancelled", async () => {
    vi.mocked(open).mockResolvedValue(null);
    const { onStageFiles, onStageDirectory } = renderMenu();
    openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: /^File/ }));
    await waitFor(() => expect(open).toHaveBeenCalled());
    expect(onStageFiles).not.toHaveBeenCalled();
    expect(onStageDirectory).not.toHaveBeenCalled();
  });

  it("stays enabled with no loading lock (staging is zero-IPC, ADR-0157)", () => {
    renderMenu();
    expect(screen.getByRole("button", { name: "Add data" })).toBeEnabled();
  });

  it("renders no pending-count chip and no disabled-entry reason copy (retired, ADR-0157)", () => {
    renderMenu();
    openMenu();
    expect(screen.queryByText(/queued/)).not.toBeInTheDocument();
    expect(screen.queryByText(/once a session has started/)).not.toBeInTheDocument();
    const directoryEntry = screen.getByRole("menuitem", { name: /^Directory/ });
    expect(directoryEntry).not.toHaveAttribute("aria-disabled", "true");
  });
});
