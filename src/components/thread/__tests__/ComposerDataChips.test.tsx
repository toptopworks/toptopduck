import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import { IntlProvider } from "react-intl";
import type { ReactElement } from "react";

import { ComposerDataChips } from "../ComposerDataChips";

// ComposerDataChips (ADR-0157): the composer's staged files + directories,
// isomorphic with the skill / quote chips (CHIP_FACE pill, kind glyph +
// basename, per-chip removal). Directories render before files -- the commit
// chain's ingest order. Duplicate paths are absorbed at staging time, so the
// kind-prefixed path is a stable key.

function renderChips(
  props: {
    directories?: readonly string[];
    files?: readonly string[];
    onRemoveFile?: (path: string) => void;
    onRemoveDirectory?: (path: string) => void;
  } = {},
) {
  const view: ReactElement = (
    <IntlProvider locale="en" messages={{}} onError={() => {}}>
      <ComposerDataChips
        directories={props.directories ?? []}
        files={props.files ?? []}
        onRemoveFile={props.onRemoveFile}
        onRemoveDirectory={props.onRemoveDirectory}
      />
    </IntlProvider>
  );
  return render(view);
}

describe("ComposerDataChips (ADR-0157)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("renders nothing when both lists are empty", () => {
    renderChips();
    expect(screen.queryByRole("list")).not.toBeInTheDocument();
  });

  it("names each chip with the basename (both separator styles), full path off-list", () => {
    renderChips({
      directories: ["/data/logs"],
      files: ["C:\\data\\table.csv", "/deep/dir/b.parquet"],
    });
    const list = screen.getByRole("list", { name: "Staged data" });
    expect(list).toBeInTheDocument();
    expect(screen.getByText("logs")).toBeInTheDocument();
    expect(screen.getByText("table.csv")).toBeInTheDocument();
    expect(screen.getByText("b.parquet")).toBeInTheDocument();
    expect(screen.queryByText("/data/logs")).not.toBeInTheDocument();
  });

  it("renders directories BEFORE files (the commit chain's ingest order)", () => {
    renderChips({ directories: ["/ds"], files: ["/a.csv"] });
    const items = screen.getAllByRole("listitem");
    expect(items).toHaveLength(2);
    expect(items[0]).toHaveTextContent("ds");
    expect(items[1]).toHaveTextContent("a.csv");
  });

  it("removes a file through its kind-specific aria-labeled button", () => {
    const onRemoveFile = vi.fn();
    const onRemoveDirectory = vi.fn();
    renderChips({
      directories: ["/ds"],
      files: ["/a.csv"],
      onRemoveFile,
      onRemoveDirectory,
    });
    fireEvent.click(screen.getByRole("button", { name: "Remove file: a.csv" }));
    expect(onRemoveFile).toHaveBeenCalledWith("/a.csv");
    expect(onRemoveDirectory).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Remove directory: ds" }));
    expect(onRemoveDirectory).toHaveBeenCalledWith("/ds");
  });

  it("renders pure display without the removal dispatches", () => {
    renderChips({ directories: ["/ds"], files: ["/a.csv"] });
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });
});
