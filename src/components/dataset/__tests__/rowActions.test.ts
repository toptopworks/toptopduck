import { describe, expect, it } from "vitest";
import { rowActions } from "../rowActions";
import type { DatasetProvenance } from "../../../types/dataset";

const stale = { reference_name: "x", display_name: "X", reason: "Deleted" as const };

describe("rowActions", () => {
  it("keeps replace + delete for a live uploaded source", () => {
    expect(rowActions({ provenance: "uploaded" })).toEqual({
      replace: true,
      delete: true,
      discard: false,
    });
  });

  it("drops replace for a stale source but keeps delete", () => {
    expect(rowActions({ provenance: "uploaded", stale })).toEqual({
      replace: false,
      delete: true,
      discard: false,
    });
  });

  it("offers discard instead of replace/delete for a live materialized result", () => {
    expect(rowActions({ provenance: "materialized" })).toEqual({
      replace: false,
      delete: false,
      discard: true,
    });
  });

  it("leaves only rename on a stale materialized result", () => {
    expect(rowActions({ provenance: "materialized", stale })).toEqual({
      replace: false,
      delete: false,
      discard: false,
    });
  });

  it.each<DatasetProvenance>(["directory_view", "shared"])(
    "never offers replace on a %s row",
    (provenance) => {
      expect(rowActions({ provenance })).toEqual({
        replace: false,
        delete: true,
        discard: false,
      });
    },
  );

  it("keeps the manifest face's replace + delete when provenance is undefined", () => {
    // The spec keeps this face unchanged even if a stale anchor were somehow
    // present: it has no provenance axis to gate on.
    expect(rowActions({})).toEqual({
      replace: true,
      delete: true,
      discard: false,
    });
    expect(rowActions({ stale })).toEqual({
      replace: true,
      delete: true,
      discard: false,
    });
  });
});
