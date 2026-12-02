import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactElement } from "react";
import { IntlProvider } from "react-intl";

import { ComposerContextPanel } from "../ComposerContextPanel";

// ComposerContextPanel is the "+" data menu (ADR-0156 adds the directory
// entry beside the files entry; the Skills chip retired with #962, the MCP
// chip with ADR-0106). The trigger opens a two-entry dropdown; each entry
// opens its own dialog. Mocked dialog plugin so the view never hits Tauri
// (ADR-0029).
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

import { open } from "@tauri-apps/plugin-dialog";

function renderMenu(
  props: Partial<{
    onIngestFiles: (paths: string[]) => void;
    onIngestDirectory: (path: string) => void;
    loading: boolean;
    pendingFiles: string[];
    onClearPendingFiles: () => void;
  }> = {},
) {
  const onIngestFiles = props.onIngestFiles ?? vi.fn();
  const onIngestDirectory = props.onIngestDirectory ?? vi.fn();
  const view: ReactElement = (
    <IntlProvider locale="en" messages={{}} onError={() => {}}>
      <ComposerContextPanel
        onIngestFiles={onIngestFiles}
        onIngestDirectory={onIngestDirectory}
        loading={props.loading ?? false}
        pendingFiles={props.pendingFiles}
        onClearPendingFiles={props.onClearPendingFiles}
      />
    </IntlProvider>
  );
  return { ...render(view), onIngestFiles, onIngestDirectory };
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
    expect(screen.getByRole("menuitem", { name: "Add files" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Add data directory" })).toBeInTheDocument();
  });

  it("routes a file pick through onIngestFiles (multi-select unchanged)", async () => {
    vi.mocked(open).mockResolvedValue(["/a.csv", "/b.csv"]);
    const { onIngestFiles } = renderMenu();
    openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: "Add files" }));
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ multiple: true }));
    await waitFor(() => expect(onIngestFiles).toHaveBeenCalledWith(["/a.csv", "/b.csv"]));
  });

  it("routes a directory pick through onIngestDirectory (single root)", async () => {
    vi.mocked(open).mockResolvedValue("/data/logs");
    const { onIngestDirectory } = renderMenu();
    openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: "Add data directory" }));
    expect(open).toHaveBeenCalledWith(
      expect.objectContaining({ directory: true, multiple: false }),
    );
    await waitFor(() => expect(onIngestDirectory).toHaveBeenCalledWith("/data/logs"));
  });

  it("does not call back when the dialog is cancelled", async () => {
    vi.mocked(open).mockResolvedValue(null);
    const { onIngestFiles, onIngestDirectory } = renderMenu();
    openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: "Add files" }));
    await waitFor(() => expect(open).toHaveBeenCalled());
    expect(onIngestFiles).not.toHaveBeenCalled();
    expect(onIngestDirectory).not.toHaveBeenCalled();
  });

  it("is disabled while the session is loading", () => {
    renderMenu({ loading: true });
    expect(screen.getByRole("button", { name: "Add data" })).toBeDisabled();
  });

  // --- Cold-start draft mode (#500 / ADR-0156 D2): the directory entry is
  // session-only; the pending file queue chip --------------------------------

  it("disables the directory entry on the cold-start bar with a visible reason", () => {
    renderMenu({ pendingFiles: ["/x/a.csv"] });
    openMenu();
    const entry = screen.getByRole("menuitem", { name: /Add data directory/ });
    expect(entry).toHaveAttribute("aria-disabled", "true");
    // The reason is visible ON the entry (a title tooltip never fires on a
    // disabled item -- it ignores pointer events).
    expect(entry).toHaveTextContent("Available once a session has started");
    expect(screen.getByRole("menuitem", { name: "Add files" })).not.toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });

  it("renders a queued-count chip with the file names in the tooltip when pendingFiles is non-empty", () => {
    renderMenu({ pendingFiles: ["/x/a.csv", "/deep/dir/b.parquet"] });
    const chip = screen.getByRole("generic", {
      name: "2 files queued for the next session",
    });
    expect(chip).toBeInTheDocument();
    // The tooltip carries every queued file's NAME (not the full path).
    expect(chip).toHaveAttribute("title", "a.csv, b.parquet");
    expect(chip).toHaveTextContent("2");
  });

  it("clears the whole queue via the chip's X button", () => {
    const onClearPendingFiles = vi.fn();
    renderMenu({
      pendingFiles: ["/x/a.csv"],
      onClearPendingFiles,
    });
    fireEvent.click(screen.getByRole("button", { name: "Clear queued files" }));
    expect(onClearPendingFiles).toHaveBeenCalledTimes(1);
  });

  it("renders no chip when pendingFiles is absent (session-active bar)", () => {
    renderMenu({});
    expect(
      screen.queryByRole("generic", { name: /files queued/ }),
    ).not.toBeInTheDocument();
  });

  it("renders no chip for an empty pending list", () => {
    renderMenu({ pendingFiles: [] });
    expect(
      screen.queryByRole("generic", { name: /files queued/ }),
    ).not.toBeInTheDocument();
  });
});
