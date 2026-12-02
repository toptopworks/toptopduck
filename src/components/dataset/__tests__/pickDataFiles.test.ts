import { describe, expect, it, vi } from "vitest";

// The classifier is pure; the module's dialog binding is stubbed so jsdom
// never touches the plugin surface.
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

import { partitionDroppedPaths } from "../pickDataFiles";

// The window drop's kind classifier (ADR-0157): the staging has two kind
// slots and the OS drop carries bare paths, so classification rides
// extension membership. The ceiling recorded in the implementation comments
// is pinned here as CURRENT behavior, not as desired behavior -- both
// misroutes land in the same error-banner failure shape the old router had.
describe("partitionDroppedPaths - window drop classifier (ADR-0157)", () => {
  it("routes every accepted data extension into the file slot", () => {
    const paths = [
      "/x/a.csv",
      "/x/b.parquet",
      "/x/c.json",
      "/x/d.jsonl",
      "/x/e.ndjson",
      "/x/f.xlsx",
    ];
    expect(partitionDroppedPaths(paths)).toEqual({ files: paths, directories: [] });
  });

  it("routes unknown extensions and extension-less paths into the directory slot", () => {
    const paths = ["/x/readme.txt", "/x/archive.zip", "/x/README", "/x/sets"];
    expect(partitionDroppedPaths(paths)).toEqual({ files: [], directories: paths });
  });

  it("pins both ceiling misroutes", () => {
    // The classifier sees bare paths, so a dropped path that names a
    // directory but carries a data extension (reports.csv) is
    // indistinguishable from a file and lands in the file slot; a file with
    // an unsupported extension (dump.txt) lands in the directory slot.
    expect(partitionDroppedPaths(["/x/reports.csv", "/x/dump.txt"])).toEqual({
      files: ["/x/reports.csv"],
      directories: ["/x/dump.txt"],
    });
  });

  it("compares extensions case-insensitively", () => {
    expect(partitionDroppedPaths(["/x/A.CSV", "/x/b.Parquet", "/x/C.XLSX"])).toEqual({
      files: ["/x/A.CSV", "/x/b.Parquet", "/x/C.XLSX"],
      directories: [],
    });
  });

  it("classifies by the final dot on Windows-style paths", () => {
    expect(
      partitionDroppedPaths([
        "C:\\data\\a.csv",
        "C:\\data\\sets.v1",
        "C:\\data\\sets.v1\\b.parquet",
      ]),
    ).toEqual({
      files: ["C:\\data\\a.csv", "C:\\data\\sets.v1\\b.parquet"],
      directories: ["C:\\data\\sets.v1"],
    });
  });

  it("falls through to the directory slot when the leaf has no extension", () => {
    // The leaf has no extension even though an ancestor segment does. The
    // separator comparison is defensive: a suffix that crosses a separator
    // can never match the extension set, so this pins the outcome, not the
    // branch.
    expect(partitionDroppedPaths(["/x/sets.v1/child"])).toEqual({
      files: [],
      directories: ["/x/sets.v1/child"],
    });
  });
});
