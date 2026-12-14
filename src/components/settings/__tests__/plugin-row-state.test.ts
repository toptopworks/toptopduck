import { describe, expect, it } from "vitest";

import {
  initialPluginRowState,
  pluginRowReducer,
  shouldOpenReview,
  type PluginRowEvent,
  type PluginRowState,
} from "../plugin-row-state";

function reduce(
  events: PluginRowEvent[],
  state: PluginRowState = initialPluginRowState,
): PluginRowState {
  return events.reduce(pluginRowReducer, state);
}

const checkedUpToDate = (id: string, digest: string): PluginRowEvent => ({
  type: "checkLanded",
  id,
  digestAtClick: digest,
  currentDigest: digest,
  available: false,
  checkDigest: digest,
});

describe("pluginRowReducer", () => {
  it("keys an in-flight check and clears that row's prior marks only", () => {
    const before = reduce([
      checkedUpToDate("a", "digest-a"),
      { type: "checkFailed", id: "b", present: true, message: "boom" },
    ]);

    const after = pluginRowReducer(before, { type: "checkStarted", id: "a" });

    expect(after.checking).toEqual({ a: true });
    expect(after.upToDate).toEqual({});
    expect(after.rowErrors).toEqual({ b: "boom" });
  });

  it("adjudicates a landed check's generation in one place", () => {
    const started = reduce([{ type: "checkStarted", id: "a" }]);
    const cases = [
      // Same content + an available update: the review face may open.
      {
        label: "matching content",
        digestAtClick: "digest-1",
        currentDigest: "digest-1",
        opens: true,
      },
      // The row changed mid-check: the response describes other content.
      {
        label: "changed content",
        digestAtClick: "digest-1",
        currentDigest: "digest-2",
        opens: false,
      },
      // The row vanished mid-check: discard.
      {
        label: "vanished row",
        digestAtClick: "digest-1",
        currentDigest: undefined,
        opens: false,
      },
    ];

    for (const { label, digestAtClick, currentDigest, opens } of cases) {
      expect(
        shouldOpenReview({ available: true, digestAtClick, currentDigest }),
        label,
      ).toBe(opens);
      const after = pluginRowReducer(started, {
        type: "checkLanded",
        id: "a",
        digestAtClick,
        currentDigest,
        available: true,
        checkDigest: digestAtClick,
      });
      expect(after.checking, label).toEqual({});
      expect(after.upToDate, label).toEqual({});
    }
  });

  it("keys an up-to-date mark to the digest the check matched", () => {
    const after = reduce([
      { type: "checkStarted", id: "a" },
      {
        type: "checkLanded",
        id: "a",
        digestAtClick: "digest-old",
        currentDigest: "digest-new",
        available: false,
        checkDigest: "digest-old",
      },
    ]);

    // The render compares this mark with the row's current digest, so the
    // late mark stays hidden without dropping the fact.
    expect(after.upToDate).toEqual({ a: "digest-old" });
    expect(after.checking).toEqual({});

    // A vanished row writes no mark even for an unchanged response: a later
    // install reusing the id must not revive the old feedback (issue #1777).
    const vanished = reduce([
      { type: "checkStarted", id: "a" },
      {
        type: "checkLanded",
        id: "a",
        digestAtClick: "digest-old",
        currentDigest: undefined,
        available: false,
        checkDigest: "digest-old",
      },
    ]);
    expect(vanished.upToDate).toEqual({});
    expect(vanished.checking).toEqual({});
  });

  it("keeps row errors off dead ids while clearing the in-flight slot", () => {
    const started = reduce([{ type: "checkStarted", id: "a" }]);

    const checkFailed = pluginRowReducer(started, {
      type: "checkFailed",
      id: "a",
      present: false,
      message: "boom",
    });
    expect(checkFailed.rowErrors).toEqual({});
    expect(checkFailed.checking).toEqual({});

    // A repair failure owns only the repair slot; a concurrent check keeps
    // its in-flight guard (issue #1775).
    const repairFailed = pluginRowReducer(started, {
      type: "repairFailed",
      id: "a",
      present: false,
      message: "boom",
    });
    expect(repairFailed.rowErrors).toEqual({});
    expect(repairFailed.checking).toEqual({ a: true });

    expect(
      pluginRowReducer(initialPluginRowState, {
        type: "checkFailed",
        id: "a",
        present: true,
        message: "check boom",
      }).rowErrors,
    ).toEqual({ a: "check boom" });
    expect(
      pluginRowReducer(initialPluginRowState, {
        type: "repairFailed",
        id: "a",
        present: true,
        message: "repair boom",
      }).rowErrors,
    ).toEqual({ a: "repair boom" });
  });

  it("keys repair indicators per row and clears the row error on start", () => {
    // Seed the row's in-flight check alongside its error: a repair on the
    // same row must lift neither (#1775).
    const before = reduce([
      { type: "checkStarted", id: "a" },
      { type: "rowErrorShown", id: "a", message: "old failure" },
    ]);

    const both = reduce(
      [
        { type: "repairStarted", id: "a" },
        { type: "repairStarted", id: "b" },
      ],
      before,
    );
    expect(both.repairing).toEqual({ a: true, b: true });
    expect(both.rowErrors).toEqual({});
    expect(both.checking).toEqual({ a: true });

    const settled = pluginRowReducer(both, { type: "repairSettled", id: "a" });
    expect(settled.repairing).toEqual({ b: true });
  });

  it("clears only the rolled-back row's up-to-date mark", () => {
    const before = reduce([
      checkedUpToDate("a", "digest-a"),
      checkedUpToDate("b", "digest-b"),
    ]);

    const after = pluginRowReducer(before, {
      type: "writeLanded",
      kind: "rollback",
      id: "a",
    });

    expect(after.upToDate).toEqual({ b: "digest-b" });
  });

  it("sweeps all four row slots on uninstall and leaves other rows alone", () => {
    const before: PluginRowState = {
      checking: { a: true, b: true },
      upToDate: { a: "digest-a", b: "digest-b" },
      repairing: { a: true, b: true },
      rowErrors: { a: "error-a", b: "error-b" },
      paneError: "pane",
    };

    const after = pluginRowReducer(before, {
      type: "writeLanded",
      kind: "uninstall",
      id: "a",
    });

    expect(after).toEqual({
      checking: { b: true },
      upToDate: { b: "digest-b" },
      repairing: { b: true },
      rowErrors: { b: "error-b" },
      paneError: "pane",
    });
  });

  it("clears every up-to-date mark on update and leaves the rest untouched", () => {
    const seeded: PluginRowState = {
      checking: { a: true },
      upToDate: { a: "digest-a", b: "digest-b" },
      repairing: { b: true },
      rowErrors: { a: "error-a" },
      paneError: null,
    };

    const updated = pluginRowReducer(seeded, {
      type: "writeLanded",
      kind: "update",
    });
    expect(updated.upToDate).toEqual({});
    expect(updated.checking).toEqual(seeded.checking);
    expect(updated.repairing).toEqual(seeded.repairing);
    expect(updated.rowErrors).toEqual(seeded.rowErrors);

    for (const kind of ["toggle", "repair", "reset", "install"] as const) {
      expect(pluginRowReducer(seeded, { type: "writeLanded", kind })).toBe(
        seeded,
      );
    }
  });

  it("lets the latest pane failure own the line and clears it on the next write", () => {
    const marked = reduce([checkedUpToDate("a", "digest-a")]);
    const first = pluginRowReducer(marked, {
      type: "paneWriteFailed",
      error: "toggle failed",
    });
    const second = pluginRowReducer(first, {
      type: "paneWriteFailed",
      error: "rollback failed",
    });
    expect(second.paneError).toBe("rollback failed");
    // A pane-line failure must not touch the row's mark: only a successful
    // write clears it (ledger: rollback / uninstall / update).
    expect(second.upToDate).toEqual({ a: "digest-a" });

    expect(
      pluginRowReducer(second, { type: "paneWriteStarted" }).paneError,
    ).toBeNull();
  });

  it("shows and clears a row error outside the mutation events", () => {
    const shown = pluginRowReducer(initialPluginRowState, {
      type: "rowErrorShown",
      id: "a",
      message: "picker failed",
    });
    expect(shown.rowErrors).toEqual({ a: "picker failed" });

    expect(
      pluginRowReducer(shown, { type: "rowErrorCleared", id: "a" }).rowErrors,
    ).toEqual({});
  });
});
