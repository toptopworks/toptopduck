import { describe, expect, it } from "vitest";
import {
  artifactRenderKind,
  deriveRightSidebarContent,
  findArtifact,
  findLatestMaterializedPrimary,
  findMaterializedPayload,
  latestArtifactCandidate,
  listRecentResults,
  resolveActiveRightSidebarTab,
  resolveWorkingSetDetail,
} from "../workspace";
import { artifactTurn, materialized, src, textual } from "./fixtures";
import type { DatasetDescriptor } from "../../types/dataset";
import type { ThreadEntry, TurnRecord } from "../../types/thread";

// Unit tests for the pure right-sidebar-derivation helpers (ADR-0051 / ADR-0062
// R2, calibrated by ADR-0114). These are the architectural invariants the
// shell's "what does the right sidebar show right now?" decision hinges on --
// testing them in isolation (without React / the IPC mock layer) pins the
// two-state rule + the truth-source split (thread = turn payload truth)
// precisely.

// A Materialized turn with no promotions: it carries no primary, so the
// latest-primary scan skips it and keeps scanning tail-first.
const noPrimaryTurn: ThreadEntry = {
  entry: "Turn",
  data: {
    question: "q",
    outcome: {
      kind: "Materialized",
      data: { promotions: [], viz: null, body: null, assumption: null },
    },
    trace: [], provenance: { skills: [] },
  },
};

describe("findMaterializedPayload", () => {
  it("returns the assumption + viz for a result_N in the thread", () => {
    const entry: ThreadEntry = {
      entry: "Turn",
      data: {
        question: "q",
        outcome: {
          kind: "Materialized",
          data: {
            promotions: [{ dataset: src("result_1"), sql: "SELECT 1" }],
            viz: { kind: "bar", spec: "{\"mark\":\"bar\"}" },
            body: null,
            assumption: "grouped by product",
          },
        },
        trace: [], provenance: { skills: [] },
      },
    };
    const payload = findMaterializedPayload([entry], "result_1");
    expect(payload?.assumption).toBe("grouped by product");
    expect(payload?.viz?.kind).toBe("bar");
    expect(payload?.question).toBe("q");
  });

  it("carries the producing turn's question for the stale rerun (issue #758)", () => {
    // The stale banner's rerun fires the question that produced the viewed
    // result: the payload reads it straight off the matched turn (thread is
    // the single source of truth, ADR-0051), never from a separate snapshot.
    const payload = findMaterializedPayload([materialized("result_1")], "result_1");
    expect(payload?.question).toBe("q:result_1");
  });

  it("returns null when no turn materialized that reference name", () => {
    expect(findMaterializedPayload([materialized("result_1")], "result_99")).toBeNull();
    expect(findMaterializedPayload([textual("which?")], "result_1")).toBeNull();
  });
});

describe("findLatestMaterializedPrimary (issue #757)", () => {
  it("returns the last Materialized turn's primary (promotion chain tail)", () => {
    expect(
      findLatestMaterializedPrimary([materialized("result_1"), materialized("result_2")]),
    ).toBe("result_2");
  });

  it("skips trailing non-materialized turns", () => {
    // "Latest" means the latest MATERIALIZED turn: B/C/D turns appended after
    // it never reach the right sidebar (ADR-0114), so they never age the view.
    expect(
      findLatestMaterializedPrimary([materialized("result_1"), textual("which?")]),
    ).toBe("result_1");
  });

  it("skips a Materialized turn without a primary and keeps scanning", () => {
    expect(
      findLatestMaterializedPrimary([materialized("result_1"), noPrimaryTurn]),
    ).toBe("result_1");
  });

  it("returns null when the thread materialized no primary", () => {
    expect(findLatestMaterializedPrimary([])).toBeNull();
    expect(findLatestMaterializedPrimary([textual("which?")])).toBeNull();
  });
});

describe("listRecentResults (ADR-0155 library index)", () => {
  it("lists one newest-first entry per Materialized turn primary", () => {
    const thread = [materialized("result_1"), textual("follow-up"), materialized("result_2")];
    expect(listRecentResults(thread)).toEqual([
      { referenceName: "result_2", question: "q:result_2" },
      { referenceName: "result_1", question: "q:result_1" },
    ]);
  });

  it("skips promotion-less Materialized turns and non-turn entries", () => {
    const thread = [materialized("result_1"), noPrimaryTurn, textual("which?")];
    expect(listRecentResults(thread)).toEqual([
      { referenceName: "result_1", question: "q:result_1" },
    ]);
    expect(listRecentResults([])).toEqual([]);
  });
});

describe("resolveActiveRightSidebarTab (ADR-0155 content-driven clamp)", () => {
  it("passes every rendered tab through untouched", () => {
    expect(resolveActiveRightSidebarTab("start", true, true)).toBe("start");
    expect(resolveActiveRightSidebarTab("result", true, false)).toBe("result");
    expect(resolveActiveRightSidebarTab("workingSet", false, true)).toBe("workingSet");
  });

  it("falls back to the library when the requested content tab has no content", () => {
    expect(resolveActiveRightSidebarTab("result", false, true)).toBe("start");
    expect(resolveActiveRightSidebarTab("workingSet", true, false)).toBe("start");
    // Both content kinds gone: the library is the only floor.
    expect(resolveActiveRightSidebarTab("result", false, false)).toBe("start");
  });
});

describe("deriveRightSidebarContent (ADR-0062 R2, ADR-0114; hero retired by ADR-0155)", () => {
  it("resolves to null when there is no viewed result (nothing viewable)", () => {
    expect(deriveRightSidebarContent([], null, new Map())).toBeNull();
    // A last Materialized turn with viewedResult null also -> null (the user
    // has not opened the result pane; the library indexes it instead).
    expect(deriveRightSidebarContent([materialized("result_1")], null, new Map())).toBeNull();
  });

  it("is inert to a non-materialized last turn (B/C/D never reach the right sidebar)", () => {
    // ADR-0114: the rail is the full read surface for turn content. A B/C/D
    // last turn produces no right-sidebar content -- no viewedResult, null.
    expect(deriveRightSidebarContent([textual("which?")], null, new Map())).toBeNull();
  });

  it("keeps showing the viewed result when the last turn goes B/C/D", () => {
    // ADR-0114: non-materialized turns do not disturb the current view; the
    // result stays until a new Materialized or another selection moves it.
    const thread = [materialized("result_1"), textual("which name?")];
    const content = deriveRightSidebarContent(thread, { kind: "dataset", referenceName: "result_1" }, new Map());
    expect(content?.kind).toBe("result");
    if (content?.kind === "result") {
      expect(content.referenceName).toBe("result_1");
    }
  });

  it("shows the viewed result chart + table for a history selection", () => {
    const thread = [materialized("result_1"), materialized("result_2")];
    const content = deriveRightSidebarContent(thread, { kind: "dataset", referenceName: "result_1" }, new Map());
    expect(content?.kind).toBe("result");
    if (content?.kind === "result") {
      expect(content.referenceName).toBe("result_1");
      expect(content.assumption).toBeNull();
      expect(content.viz).toBeNull();
    }
  });

  it("carries the producing turn's question on the result branch (issue #758)", () => {
    // The rerun button's question rides the derivation so the result pane
    // never re-scans the thread itself (one scan, ADR-0051).
    const content = deriveRightSidebarContent(
      [materialized("result_1")],
      { kind: "dataset", referenceName: "result_1" },
      new Map(),
    );
    expect(content?.kind).toBe("result");
    if (content?.kind === "result") expect(content.question).toBe("q:result_1");
  });

  it("carries the stale anchor from the working-set map (runtime truth)", () => {
    const thread = [materialized("result_1")];
    const staleByReference = new Map([
      ["result_1", { reference_name: "orders", display_name: "orders", reason: "Deleted" as const }],
    ]);
    const content = deriveRightSidebarContent(thread, { kind: "dataset", referenceName: "result_1" }, staleByReference);
    expect(content?.kind).toBe("result");
    if (content?.kind === "result") {
      expect(content.staleAnchor?.reason).toBe("Deleted");
      expect(content.staleAnchor?.display_name).toBe("orders");
    }
  });

  it("falls back to null when viewedResult points at a turn not in the thread", () => {
    // viewedResult set but the producing turn was GC'd / not yet appended.
    expect(deriveRightSidebarContent([], { kind: "dataset", referenceName: "result_1" }, new Map())).toBeNull();
  });

  describe("viewingHistory (issue #757 derived fact)", () => {
    it("is false when the viewed result is the latest Materialized primary", () => {
      const content = deriveRightSidebarContent(
        [materialized("result_1"), materialized("result_2")],
        { kind: "dataset", referenceName: "result_2" },
        new Map(),
      );
      expect(content?.kind).toBe("result");
      if (content?.kind === "result") expect(content.viewingHistory).toBe(false);
    });

    it("is true when the viewed result is an older result", () => {
      const content = deriveRightSidebarContent(
        [materialized("result_1"), materialized("result_2")],
        { kind: "dataset", referenceName: "result_1" },
        new Map(),
      );
      expect(content?.kind).toBe("result");
      if (content?.kind === "result") expect(content.viewingHistory).toBe(true);
    });

    it("stays false when a non-materialized turn trails the viewed latest primary", () => {
      // The comparison target is the latest MATERIALIZED turn -- a trailing
      // B/C/D turn leaves the view on the latest result (ADR-0114).
      const content = deriveRightSidebarContent(
        [materialized("result_1"), textual("which name?")],
        { kind: "dataset", referenceName: "result_1" },
        new Map(),
      );
      expect(content?.kind).toBe("result");
      if (content?.kind === "result") expect(content.viewingHistory).toBe(false);
    });

    it("stays false when the latest Materialized turn carries no primary", () => {
      // The promotion-less tail must not flag the still-latest view: the scan
      // skips it and resolves the older turn's primary as the comparison
      // target (pinned here at the derivation level, not just the helper).
      const content = deriveRightSidebarContent(
        [materialized("result_1"), noPrimaryTurn],
        { kind: "dataset", referenceName: "result_1" },
        new Map(),
      );
      expect(content?.kind).toBe("result");
      if (content?.kind === "result") expect(content.viewingHistory).toBe(false);
    });

    it("is true when viewing a non-tail promotion of the latest turn", () => {
      // ADR-0084: the viewed result matches ANY promotion of a turn, but the
      // "latest" target is strictly the chain TAIL (the primary). A mid-chain
      // antecedent counts as history.
      const multiPromotion: ThreadEntry = {
        entry: "Turn",
        data: {
          question: "q",
          outcome: {
            kind: "Materialized",
            data: {
              promotions: [
                { dataset: src("scratch_1"), sql: "SELECT 1" },
                { dataset: src("result_1"), sql: "SELECT 2" },
              ],
              viz: null,
              body: null,
              assumption: null,
            },
          },
          trace: [], provenance: { skills: [] },
        },
      };
      const antecedent = deriveRightSidebarContent([multiPromotion], { kind: "dataset", referenceName: "scratch_1" }, new Map());
      expect(antecedent?.kind).toBe("result");
      if (antecedent?.kind === "result") expect(antecedent.viewingHistory).toBe(true);
      const tail = deriveRightSidebarContent([multiPromotion], { kind: "dataset", referenceName: "result_1" }, new Map());
      expect(tail?.kind).toBe("result");
      if (tail?.kind === "result") expect(tail.viewingHistory).toBe(false);
    });
  });
});

describe("resolveWorkingSetDetail (issue #792)", () => {
  // A minimal-but-complete descriptor: the type demands every field, but the
  // derivation only reads reference_name -- the rest are inert fillers.
  function detailDataset(reference_name: string): DatasetDescriptor {
    return {
      reference_name,
      display_name: reference_name,
      source_path: `/x/${reference_name}.csv`,
      row_count: 1,
      fingerprint: "0".repeat(64),
      size_bytes: 0,
      columns: [],
      sample: [],
      rectify: { kind: "NotApplicable" },
      privacy: { send_samples: true, type_only_columns: [] },
    };
  }
  const people = detailDataset("people");
  const orders = detailDataset("orders");

  it("keeps the tab's explicit pick when it still resolves", () => {
    expect(resolveWorkingSetDetail([people, orders], "orders", "people")).toBe(orders);
  });

  it("falls back to the active dataset when the pick was deleted", () => {
    // Delete the selected row -> the pick no longer resolves; the detail
    // follows the server's active truth (ADR-0051) instead of a placeholder.
    expect(resolveWorkingSetDetail([people], "orders", "people")).toBe(people);
  });

  it("falls back to the first list item when the active is absent too", () => {
    expect(resolveWorkingSetDetail([people, orders], "ghost", null)).toBe(people);
    // An active name that no longer resolves (GC'd between refreshes) hits
    // the same floor.
    expect(resolveWorkingSetDetail([people, orders], "ghost", "ghost2")).toBe(people);
  });

  it("resolves the active dataset when the tab has no pick yet (mount default)", () => {
    expect(resolveWorkingSetDetail([people, orders], null, "orders")).toBe(orders);
  });

  it("returns null only for an empty working set", () => {
    expect(resolveWorkingSetDetail([], null, null)).toBeNull();
  });
});

describe("artifact derivation (ADR-0124, issue #1088)", () => {
  const HTML = "C:/sessions/s1/artifacts/page.html";
  const PDF = "C:/sessions/s1/artifacts/report.pdf";
  const MD = "C:/sessions/s1/artifacts/notes.md";

  describe("artifactRenderKind (Decision 4 matrix)", () => {
    it("html/htm -> html, pdf -> pdf, md -> markdown, the rest -> card", () => {
      expect(artifactRenderKind(HTML)).toBe("html");
      expect(artifactRenderKind("x/report.HTM")).toBe("html");
      expect(artifactRenderKind(PDF)).toBe("pdf");
      expect(artifactRenderKind(MD)).toBe("markdown");
      expect(artifactRenderKind("x/table.xlsx")).toBe("card");
      // Extension-less (unreachable via the whitelist) degrades to the card.
      expect(artifactRenderKind("x/README")).toBe("card");
    });
  });

  describe("findArtifact (the file view's thread resolve)", () => {
    it("resolves the entry by absolute path, newest turn wins, delivery pinned", () => {
      const old = artifactTurn(["/a/first.pdf"]);
      const fresh = artifactTurn(["/a/first.pdf", "/a/second.pdf"]);
      expect(findArtifact([old, fresh], "/a/first.pdf")?.artifact).toBe(
        (fresh.data as TurnRecord).artifacts?.[0],
      );
      // The delivery is the owning turn's thread position -- the content
      // identity a same-path re-delivery re-keys the stage by.
      expect(findArtifact([old, fresh], "/a/first.pdf")?.delivery).toBe(1);
      expect(findArtifact([old], "/a/first.pdf")?.delivery).toBe(0);
    });

    it("returns null for a path no turn carries", () => {
      expect(findArtifact([artifactTurn(["/a/x.pdf"])], "/a/foreign.pdf")).toBeNull();
      expect(findArtifact([textual("no files")], "/a/x.pdf")).toBeNull();
    });
  });

  describe("latestArtifactCandidate (the auto-open input)", () => {
    it("picks the latest manifest-bearing turn; primary is the first entry", () => {
      const older = artifactTurn(["/a/old.pdf"]);
      const latest = artifactTurn(["/a/page.html", "/a/report.pdf"]);
      const candidate = latestArtifactCandidate([older, latest]);
      expect(candidate?.primaryPath).toBe("/a/page.html");
      // The owning turn's thread position leads the paths (the delivery
      // identity -- see the same-path re-arm test below).
      expect(candidate?.signature).toBe("1:/a/page.html\n/a/report.pdf");
      expect(candidate?.turnMaterialized).toBe(false);
    });

    it("a new turn re-delivering the same paths yields a fresh signature (re-arms)", () => {
      const first = latestArtifactCandidate([artifactTurn(["/a/report.pdf"])]);
      const second = latestArtifactCandidate([
        artifactTurn(["/a/report.pdf"]),
        artifactTurn(["/a/report.pdf"]),
      ]);
      expect(second?.signature).not.toBe(first?.signature);
    });

    it("flags a both-present turn (no stage steal) and skips artifact-less tails", () => {
      const both = artifactTurn(["/a/x.pdf"], (materialized("result_1").data as TurnRecord).outcome);
      expect(latestArtifactCandidate([both])?.turnMaterialized).toBe(true);
      // A trailing artifact-less turn is skipped, not a re-arm: the candidate
      // stays the older delivery (its signature already consumed -- the
      // one-shot does not re-fire on it).
      expect(
        latestArtifactCandidate([artifactTurn(["/a/x.pdf"]), textual("done")])?.primaryPath,
      ).toBe("/a/x.pdf");
    });

    it("returns null on an empty / manifest-less thread", () => {
      expect(latestArtifactCandidate([])).toBeNull();
      expect(latestArtifactCandidate([materialized("result_1")])).toBeNull();
    });
  });

  describe("deriveRightSidebarContent file branch (single stage)", () => {
    it("a file view resolves its manifest entry and render kind", () => {
      const thread = [artifactTurn([HTML, PDF])];
      const content = deriveRightSidebarContent(thread, { kind: "file", path: HTML }, new Map());
      expect(content).toEqual({
        kind: "file",
        path: HTML,
        fileName: "page.html",
        render: "html",
        delivery: 0,
      });
    });

    it("a dataset view and a file view are the same selection domain -- last wins", () => {
      const thread = [artifactTurn([HTML]), materialized("result_1")];
      const filePick = deriveRightSidebarContent(thread, { kind: "file", path: HTML }, new Map());
      expect(filePick?.kind).toBe("file");
      // Re-selecting the dataset moves the SAME slot back -- no tabs, no stack.
      const datasetPick = deriveRightSidebarContent(
        thread,
        { kind: "dataset", referenceName: "result_1" },
        new Map(),
      );
      expect(datasetPick?.kind).toBe("result");
    });

    it("a file view naming a path no turn carries degrades to null", () => {
      const content = deriveRightSidebarContent(
        [artifactTurn([HTML])],
        { kind: "file", path: "/a/foreign.pdf" },
        new Map(),
      );
      expect(content).toBeNull();
    });
  });

  describe("deriveRightSidebarContent viz branch (issue #1093: the fence chart on the stage)", () => {
    it("a viz view resolves straight to the stage -- the spec body is self-contained", () => {
      // The fence body is the whole truth (ADR-0120): no thread resolution is
      // involved, so even an empty thread (or one whose turns moved on) shows
      // the staged chart until another selection displaces it.
      const content = deriveRightSidebarContent(
        [],
        { kind: "viz", spec: "{\"mark\":\"bar\"}" },
        new Map(),
      );
      expect(content).toEqual({ kind: "viz", spec: "{\"mark\":\"bar\"}" });
    });
  });
});
