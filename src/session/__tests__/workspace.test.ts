import { describe, expect, it } from "vitest";
import {
  INITIAL_TAB_GROUP,
  artifactRenderKind,
  closeOtherTabs,
  closeRightTabs,
  closeTab,
  deriveRightSidebarContent,
  dragDropIndex,
  findArtifact,
  findLatestMaterializedPrimary,
  findMaterializedPayload,
  latestArtifactCandidate,
  listRecentResults,
  moveTab,
  openTab,
  pruneTabs,
  resolveWorkingSetDetail,
  stripRevealDelta,
  STRIP_FADE_PX,
  tabKey,
  tabResolves,
  tabTitle,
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

describe("tabKey (the identity contract)", () => {
  it("same kind + same key is the same tab; kinds stay apart", () => {
    expect(tabKey({ kind: "result", referenceName: "r1" })).toBe("result:r1");
    expect(tabKey({ kind: "dataset", referenceName: "r1" })).toBe("dataset:r1");
    expect(tabKey({ kind: "file", path: "/a.pdf" })).toBe("file:/a.pdf");
    expect(tabKey({ kind: "start" })).toBe("start");
    // A result tab and a dataset tab for the SAME reference are distinct
    // instances (#1689): different views of one name coexist.
    expect(tabKey({ kind: "result", referenceName: "r1" })).not.toBe(
      tabKey({ kind: "dataset", referenceName: "r1" }),
    );
  });
});

describe("openTab / closeTab / pruneTabs (the #1689 instance strip)", () => {
  const result1 = { kind: "result" as const, referenceName: "result_1" };
  const result2 = { kind: "result" as const, referenceName: "result_2" };
  const dataset1 = { kind: "dataset" as const, referenceName: "people" };

  it("openTab appends a fresh identity at the tail and activates it", () => {
    const t = openTab(INITIAL_TAB_GROUP, result1);
    expect(t.group.open).toEqual([result1]);
    expect(t.group.active).toBe(result1);
    expect(t.focus).toBe(result1);
    // A second open sits BESIDE the first -- parallel tabs, old one stays.
    const t2 = openTab(t.group, result2);
    expect(t2.group.open).toEqual([result1, result2]);
    expect(t2.group.active).toBe(result2);
  });

  it("openTab on an open identity focuses it in place (no reopen, no reorder)", () => {
    const g = openTab(openTab(INITIAL_TAB_GROUP, result1).group, result2).group;
    const t = openTab(g, result1);
    expect(t.group.open).toEqual([result1, result2]);
    expect(t.group.active).toBe(result1);
  });

  it("openTab joins the start identity like any tab; re-opening focuses it in place", () => {
    // The guide model (#1690 follow-up): the start tab is openable and
    // closable -- the strip's "+" pin is its entry, drawn only while it is
    // not open.
    const g = openTab(INITIAL_TAB_GROUP, result1).group;
    const t = openTab(g, { kind: "start" });
    expect(t.group.open).toEqual([result1, { kind: "start" }]);
    expect(t.group.active).toEqual({ kind: "start" });
    expect(t.focus).toEqual({ kind: "start" });
    // A second open is the same identity: focus in place, no duplicate.
    const t2 = openTab(t.group, { kind: "start" });
    expect(t2.group.open).toEqual([result1, { kind: "start" }]);
    expect(t2.group.active).toEqual({ kind: "start" });
  });

  it("closeTab drops the tab; an inactive close never moves the pointer", () => {
    const g = openTab(openTab(INITIAL_TAB_GROUP, result1).group, result2).group;
    const t = closeTab(g, result1);
    expect(t.group.open).toEqual([result2]);
    expect(t.group.active).toBe(result2);
    expect(t.focus).toBe(result2);
  });

  it("closeTab's active close follows the neighbor chain: right, then left, then start", () => {
    const g = openTab(
      openTab(openTab(INITIAL_TAB_GROUP, result1).group, result2).group,
      dataset1,
    ).group;
    // Active result_2 (middle): right neighbor wins.
    expect(closeTab(g, result2).group.active).toBe(dataset1);
    // Active dataset1 (tail): no right neighbor -> left neighbor.
    expect(closeTab(g, dataset1).group.active).toBe(result2);
    // Head, sole remaining tab: closing it empties the strip -> start.
    const last = closeTab(closeTab(closeTab(g, result2).group, dataset1).group, result1);
    expect(last.group.open).toEqual([]);
    expect(last.group.active).toBeNull();
    expect(last.focus).toBeNull();
  });

  it("pruneTabs drops every dead tab; a dead active follows the neighbor chain, a live pointer stays", () => {
    const g = openTab(openTab(INITIAL_TAB_GROUP, result1).group, result2).group;
    // Active result_2 dies: no right neighbor -> left neighbor result_1.
    const t = pruneTabs(g, (id) => tabKey(id) === tabKey(result2));
    expect(t.group.open).toEqual([result1]);
    expect(t.group.active).toBe(result1);
    expect(t.focus).toBe(result1);
    // The pointer is on a SURVIVOR (a background tab dies): it never moves.
    const t2 = pruneTabs(openTab(g, result2).group, (id) => tabKey(id) === tabKey(result1));
    expect(t2.group.active).toBe(result2);
    expect(t2.focus).toBe(result2);
  });
});

describe("moveTab / closeOtherTabs / closeRightTabs / dragDropIndex (#1698)", () => {
  const result1 = { kind: "result" as const, referenceName: "result_1" };
  const result2 = { kind: "result" as const, referenceName: "result_2" };
  const dataset1 = { kind: "dataset" as const, referenceName: "people" };
  const foreign = { kind: "viz" as const, spec: "{}" };
  // [result1, result2, dataset1], active dataset1.
  const three = () =>
    openTab(
      openTab(openTab(INITIAL_TAB_GROUP, result1).group, result2).group,
      dataset1,
    ).group;

  it("moveTab reorders; the insertion slot counts the list WITHOUT the dragged tab, and the pointer never moves", () => {
    const g = three();
    // Drag result1 to the tail: rest is [result2, dataset1], slot 2 appends.
    const m = moveTab(g, result1, 2);
    expect(m.open).toEqual([result2, dataset1, result1]);
    expect(m.active).toBe(dataset1);
    // Drag dataset1 to the head.
    expect(moveTab(g, dataset1, 0).open).toEqual([dataset1, result1, result2]);
    // Its own slot folds back to the same order.
    expect(moveTab(g, result2, 1).open).toEqual([result1, result2, dataset1]);
  });

  it("moveTab clamps an out-of-range slot and returns the group untouched on a foreign id", () => {
    const g = three();
    expect(moveTab(g, result1, 99).open).toEqual([result2, dataset1, result1]);
    expect(moveTab(g, dataset1, -5).open).toEqual([dataset1, result1, result2]);
    // Same-reference miss: layout is a no-op, the group object survives.
    expect(moveTab(g, foreign, 0)).toBe(g);
  });

  it("closeOtherTabs keeps only the anchor; the pointer lands on it", () => {
    const t = closeOtherTabs(three(), result2);
    expect(t.group.open).toEqual([result2]);
    expect(t.group.active).toBe(result2);
    expect(t.focus).toBe(result2);
    // Foreign anchor: untouched.
    const g = three();
    const t2 = closeOtherTabs(g, foreign);
    expect(t2.group).toBe(g);
    expect(t2.focus).toBe(g.active);
  });

  it("closeRightTabs keeps the anchor's left side; a survivor pointer stays, a closed pointer lands on the anchor", () => {
    const g = three();
    // Anchor result2 keeps [result1, result2]; the pointer sat on the tail
    // (dataset1), which the closure took -- it lands on the anchor.
    const t = closeRightTabs(g, result2);
    expect(t.group.open).toEqual([result1, result2]);
    expect(t.group.active).toBe(result2);
    expect(t.focus).toBe(result2);
    // Pointer on a survivor (the head) never moves.
    const headActive = { ...g, active: result1 };
    const t2 = closeRightTabs(headActive, result2);
    expect(t2.group.open).toEqual([result1, result2]);
    expect(t2.group.active).toBe(result1);
    expect(t2.focus).toBe(result1);
  });

  it("closeRightTabs on the tail keeps everything; a foreign anchor is untouched", () => {
    const g = three();
    const t = closeRightTabs(g, dataset1);
    expect(t.group.open).toEqual([result1, result2, dataset1]);
    expect(t.group.active).toBe(dataset1);
    const t2 = closeRightTabs(g, foreign);
    expect(t2.group).toBe(g);
    expect(t2.focus).toBe(g.active);
  });

  it("dragDropIndex: the first sibling midpoint right of the pointer claims the slot before it", () => {
    const rects = [
      { left: 0, right: 100 },
      { left: 100, right: 200 },
      { left: 200, right: 300 },
    ];
    // Drag the tail over the head's left half: it lands before the head.
    expect(dragDropIndex(rects, 2, 40)).toBe(0);
    // Drag the head between the others (past the first midpoint): it lands
    // after the first sibling -- the slot shifts once for its own removal.
    expect(dragDropIndex(rects, 0, 150)).toBe(1);
    // Clearing every midpoint folds to the tail.
    expect(dragDropIndex(rects, 0, 299)).toBe(2);
    // The dragged chip's own slot is skipped, so hovering it is a no-op.
    expect(dragDropIndex(rects, 1, 150)).toBe(1);
    // A sole chip has nothing to compare: its own slot.
    expect(dragDropIndex([{ left: 0, right: 100 }], 0, 50)).toBe(0);
  });
});

describe("tabResolves / tabTitle (liveness + label)", () => {
  function detailDataset(reference_name: string): DatasetDescriptor {
    return {
      reference_name,
      display_name: reference_name,
      source_path: `/x/${reference_name}.csv`,
      row_count: 1,
      fingerprint: "0".repeat(64),
      size_bytes: 0,
      source_kind: "file",
      columns: [],
      sample: [],
      rectify: { kind: "NotApplicable" },
      privacy: { send_samples: true, type_only_columns: [] },
    };
  }

  it("liveness: result lives with its producing turn, dataset with its descriptor, file with its manifest entry, viz always", () => {
    const thread = [materialized("result_1"), artifactTurn(["/a/x.pdf"])];
    const datasets = [detailDataset("people")];
    expect(tabResolves(thread, datasets, { kind: "result", referenceName: "result_1" })).toBe(true);
    expect(tabResolves(thread, datasets, { kind: "result", referenceName: "result_9" })).toBe(false);
    expect(tabResolves(thread, datasets, { kind: "dataset", referenceName: "people" })).toBe(true);
    expect(tabResolves(thread, datasets, { kind: "dataset", referenceName: "ghost" })).toBe(false);
    expect(tabResolves(thread, datasets, { kind: "file", path: "/a/x.pdf" })).toBe(true);
    expect(tabResolves(thread, datasets, { kind: "file", path: "/a/gone.pdf" })).toBe(false);
    expect(tabResolves(thread, datasets, { kind: "viz", spec: "{}" })).toBe(true);
    expect(tabResolves(thread, datasets, { kind: "start" })).toBe(true);
  });

  it("labels: result takes the question, dataset the display name, file the file name, viz the generic word", () => {
    const thread = [materialized("result_1"), artifactTurn(["/a/notes.md"])];
    const datasets = [detailDataset("people")];
    datasets[0].display_name = "People";
    expect(tabTitle(thread, datasets, { kind: "result", referenceName: "result_1" })).toEqual({
      title: "q:result_1",
      question: "q:result_1",
    });
    expect(tabTitle(thread, datasets, { kind: "dataset", referenceName: "people" }).title).toBe("People");
    expect(tabTitle(thread, datasets, { kind: "file", path: "/a/notes.md" }).title).toBe("notes.md");
    // A viz spec has no title to take -- the strip renders the generic word.
    expect(tabTitle(thread, datasets, { kind: "viz", spec: "{}" }).title).toBeNull();
  });

  it("labels are robust against transient races: they fall back to the raw key, never blink", () => {
    // A result payload / descriptor not yet landed degrades to the identity
    // key -- real disappearances close the tab via pruneTabs, not a label flip.
    expect(tabTitle([], [], { kind: "result", referenceName: "result_1" }).title).toBe("result_1");
    expect(tabTitle([], [], { kind: "dataset", referenceName: "people" }).title).toBe("people");
    expect(tabTitle([], [], { kind: "file", path: "/a/notes.md" }).title).toBe("notes.md");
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
    const content = deriveRightSidebarContent(thread, { kind: "result", referenceName: "result_1" }, new Map());
    expect(content?.kind).toBe("result");
    if (content?.kind === "result") {
      expect(content.referenceName).toBe("result_1");
    }
  });

  it("shows the viewed result chart + table for a history selection", () => {
    const thread = [materialized("result_1"), materialized("result_2")];
    const content = deriveRightSidebarContent(thread, { kind: "result", referenceName: "result_1" }, new Map());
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
      { kind: "result", referenceName: "result_1" },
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
    const content = deriveRightSidebarContent(thread, { kind: "result", referenceName: "result_1" }, staleByReference);
    expect(content?.kind).toBe("result");
    if (content?.kind === "result") {
      expect(content.staleAnchor?.reason).toBe("Deleted");
      expect(content.staleAnchor?.display_name).toBe("orders");
    }
  });

  it("falls back to null when viewedResult points at a turn not in the thread", () => {
    // viewedResult set but the producing turn was GC'd / not yet appended.
    expect(deriveRightSidebarContent([], { kind: "result", referenceName: "result_1" }, new Map())).toBeNull();
  });

  describe("viewingHistory (issue #757 derived fact)", () => {
    it("is false when the viewed result is the latest Materialized primary", () => {
      const content = deriveRightSidebarContent(
        [materialized("result_1"), materialized("result_2")],
        { kind: "result", referenceName: "result_2" },
        new Map(),
      );
      expect(content?.kind).toBe("result");
      if (content?.kind === "result") expect(content.viewingHistory).toBe(false);
    });

    it("is true when the viewed result is an older result", () => {
      const content = deriveRightSidebarContent(
        [materialized("result_1"), materialized("result_2")],
        { kind: "result", referenceName: "result_1" },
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
        { kind: "result", referenceName: "result_1" },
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
        { kind: "result", referenceName: "result_1" },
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
      const antecedent = deriveRightSidebarContent([multiPromotion], { kind: "result", referenceName: "scratch_1" }, new Map());
      expect(antecedent?.kind).toBe("result");
      if (antecedent?.kind === "result") expect(antecedent.viewingHistory).toBe(true);
      const tail = deriveRightSidebarContent([multiPromotion], { kind: "result", referenceName: "result_1" }, new Map());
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
      source_kind: "file",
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

    it("a result view and a file view are the same selection domain -- last wins", () => {
      const thread = [artifactTurn([HTML]), materialized("result_1")];
      const filePick = deriveRightSidebarContent(thread, { kind: "file", path: HTML }, new Map());
      expect(filePick?.kind).toBe("file");
      // Re-selecting the result moves the SAME slot back -- no tabs, no stack.
      const resultPick = deriveRightSidebarContent(
        thread,
        { kind: "result", referenceName: "result_1" },
        new Map(),
      );
      expect(resultPick?.kind).toBe("result");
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

describe("stripRevealDelta (the scroll-fade reveal, #1690 follow-up)", () => {
  const FADE = STRIP_FADE_PX;

  it("pulls a right-edge overhang back in with the band cleared", () => {
    // The chip's right overhangs the box by 10px: bring it in plus the band.
    expect(stripRevealDelta({ left: 0, right: 100 }, { left: 60, right: 110 }, FADE)).toBe(
      10 + FADE,
    );
  });

  it("backs a chip out from under the left fade band", () => {
    // The chip starts 8px under the left edge: back off by the band.
    expect(stripRevealDelta({ left: 8, right: 108 }, { left: 0, right: 50 }, FADE)).toBe(
      -8 - FADE,
    );
  });

  it("leaves a chip already clear of both edges alone", () => {
    expect(stripRevealDelta({ left: 0, right: 100 }, { left: 20, right: 80 }, FADE)).toBe(0);
  });
});
