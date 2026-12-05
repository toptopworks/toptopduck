import { afterEach, describe, expect, it, vi } from "vitest";
import { fireEvent, screen, waitFor } from "@testing-library/react";
import { WorkingSetEmptyState } from "../WorkingSetEmptyState";
import { renderI18n } from "../../common/__tests__/helpers";

// The empty card's add entry is one menu trigger over the Tauri file /
// directory dialog; stub the bridge so the tests drive the pickers (the
// WorkingSetList replace-test pattern).
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

import { open } from "@tauri-apps/plugin-dialog";

// Radix dropdown opens on pointerdown (the #1595 posture): the open gesture
// is pointerDown + click on the trigger.
async function openMenu(): Promise<HTMLElement> {
  const trigger = screen.getByRole("button", { name: "添加数据" });
  fireEvent.pointerDown(trigger);
  fireEvent.click(trigger);
  return await screen.findByRole("menuitem", { name: "添加数据文件" });
}

describe("WorkingSetEmptyState", () => {
  // Spies must not leak between tests.
  afterEach(() => vi.restoreAllMocks());

  it("renders the empty-card hint with the add-data menu trigger (issue #792, #1708)", () => {
    renderI18n(<WorkingSetEmptyState onAddFiles={() => {}} onAddDirectory={() => {}} />);
    // The hint copy leads the card; the entry is one trigger, and both
    // legs live in the menu (#1708).
    expect(screen.getByText(/这里还什么都没有/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "添加数据" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "添加数据文件" })).not.toBeInTheDocument();
  });

  it("renders the labeled trigger on the card, not the hover-revealed icon (#1708)", () => {
    renderI18n(<WorkingSetEmptyState onAddFiles={() => {}} onAddDirectory={() => {}} />);
    // The card is a first-run user's only visible affordance, so it must
    // take the labeled branch -- the icon branch stays pointer-invisible
    // until its row is hovered, and its trigger carries no text content.
    const trigger = screen.getByRole("button", { name: "添加数据" });
    expect(trigger.textContent).toBe("添加数据");
  });

  it("opens the multi-select data-file picker from the menu's file leg (issue #792)", async () => {
    const onAddFiles = vi.fn();
    vi.mocked(open).mockResolvedValue(["/x/a.csv", "/x/b.parquet"]);
    renderI18n(<WorkingSetEmptyState onAddFiles={onAddFiles} onAddDirectory={() => {}} />);
    await openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: "添加数据文件" }));
    // The add contract matches the composer's + entry: multi-select over
    // every ingestible extension (xlsx included -- multi-sheet workbooks park
    // on the guided-load dock inside the shared pipeline).
    await waitFor(() =>
      expect(open).toHaveBeenCalledWith(
        expect.objectContaining({
          multiple: true,
          filters: [
            expect.objectContaining({
              extensions: ["csv", "parquet", "json", "jsonl", "ndjson", "xlsx"],
            }),
          ],
        }),
      ),
    );
    await waitFor(() =>
      expect(onAddFiles).toHaveBeenCalledWith(["/x/a.csv", "/x/b.parquet"]),
    );
  });

  it("normalizes a single picked path to a one-element array", async () => {
    const onAddFiles = vi.fn();
    vi.mocked(open).mockResolvedValue("/x/a.csv");
    renderI18n(<WorkingSetEmptyState onAddFiles={onAddFiles} onAddDirectory={() => {}} />);
    await openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: "添加数据文件" }));
    await waitFor(() => expect(onAddFiles).toHaveBeenCalledWith(["/x/a.csv"]));
  });

  it("ignores a cancelled file picker", async () => {
    const onAddFiles = vi.fn();
    vi.mocked(open).mockResolvedValue(null); // cancelled
    renderI18n(<WorkingSetEmptyState onAddFiles={onAddFiles} onAddDirectory={() => {}} />);
    await openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: "添加数据文件" }));
    await waitFor(() => expect(open).toHaveBeenCalled());
    expect(onAddFiles).not.toHaveBeenCalled();
  });

  it("opens the single-directory picker from the menu's directory leg (#1708)", async () => {
    const onAddDirectory = vi.fn();
    vi.mocked(open).mockResolvedValue("/x/sets");
    renderI18n(<WorkingSetEmptyState onAddFiles={() => {}} onAddDirectory={onAddDirectory} />);
    await openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: "添加数据目录" }));
    // Single directory-root semantics (ADR-0156): the dataset's definition
    // is exactly this root.
    await waitFor(() =>
      expect(open).toHaveBeenCalledWith(
        expect.objectContaining({ directory: true, multiple: false }),
      ),
    );
    await waitFor(() => expect(onAddDirectory).toHaveBeenCalledWith("/x/sets"));
  });

  it("ignores a cancelled directory picker", async () => {
    const onAddDirectory = vi.fn();
    vi.mocked(open).mockResolvedValue(null); // cancelled
    renderI18n(<WorkingSetEmptyState onAddFiles={() => {}} onAddDirectory={onAddDirectory} />);
    await openMenu();
    fireEvent.click(screen.getByRole("menuitem", { name: "添加数据目录" }));
    await waitFor(() => expect(open).toHaveBeenCalled());
    expect(onAddDirectory).not.toHaveBeenCalled();
  });

  it("disables the menu trigger while loading (execution-window gate, ADR-0040)", () => {
    renderI18n(
      <WorkingSetEmptyState onAddFiles={() => {}} onAddDirectory={() => {}} loading={true} />,
    );
    expect(screen.getByRole("button", { name: "添加数据" })).toBeDisabled();
  });
});
