import { describe, expect, it } from "vitest";
import {
  buildArchivedEntries,
  buildSearchEntries,
  buildSidebarModel,
  buildWorkspaceGroups,
  formatLastModified,
  MAX_SEARCH_RESULTS,
  type OpenSession,
} from "../sidebarModel";
import type { RecentWorkspace } from "../../api";
import type { SessionMetadata } from "../../types/session";

// Pure sidebar-model tests (ADR-0060/0061, issue #81; #1401 retired the
// Chat-style time buckets -- the body is the single mtime-descending "Recent"
// section), with a fixed `now` so the row stamps are deterministic. No React.

const NOW = new Date("2026-07-10T12:00:00").getTime();
const MS_PER_DAY = 86_400_000;

function meta(
  path: string,
  name: string,
  ageDays: number,
  opts: Partial<SessionMetadata> = {},
): SessionMetadata {
  return {
    recipe_path: path,
    display_name: name,
    last_modified_at: NOW - ageDays * MS_PER_DAY,
    source_summary: {
      first_source_name: opts.source_summary?.first_source_name ?? `${name}_src`,
      source_count: opts.source_summary?.source_count ?? 1,
      turn_count: opts.source_summary?.turn_count ?? 1,
    },
    format_version: opts.format_version ?? 2,
    pinned: opts.pinned ?? false,
    archived: opts.archived ?? false,
    workspace: opts.workspace ?? null,
  };
}

describe("buildSidebarModel", () => {
  it("merges an open binding into its persisted row (sid set) and marks active", () => {
    const persisted = [meta("/a.json", "alpha", 0)];
    const open: OpenSession[] = [
      { sid: "uuid-a", name: "alpha", path: "/a.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];

    const { recent } = buildSidebarModel(persisted, open, "uuid-a", NOW);

    const entry = recent[0];
    expect(entry.sid).toBe("uuid-a");
    expect(entry.active).toBe(true);
    expect(entry.path).toBe("/a.json");
  });

  it("maps sourceCount from source_summary.source_count (ADR-0093, issue #513)", () => {
    // The hover card needs the total source count alongside the first source
    // name. persistedEntry must carry it through from source_summary.
    const persisted = [
      meta("/a.json", "alpha", 0, {
        source_summary: { first_source_name: "alpha.csv", source_count: 3, turn_count: 5 },
      }),
      meta("/b.json", "beta", 0, {
        source_summary: { first_source_name: null, source_count: 0, turn_count: 0 },
      }),
    ];

    const { recent } = buildSidebarModel(persisted, [], null, NOW);

    const alpha = recent.find((e) => e.name === "alpha")!;
    expect(alpha.sourceCount).toBe(3);
    expect(alpha.firstSourceName).toBe("alpha.csv");

    const beta = recent.find((e) => e.name === "beta")!;
    expect(beta.sourceCount).toBe(0);
  });

  it("renders an open session not yet in the persisted list as its own row (ADR-0089)", () => {
    // A just-created session (ADR-0089) carries a real path but may not yet be
    // in the list_sessions result (async refetch). It becomes a standalone
    // entry stamped to `now` until the persisted list catches up.
    const open: OpenSession[] = [
      { sid: "uuid-new", name: "", path: "/sessions/uuid-new/recipe.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];

    const { recent } = buildSidebarModel([], open, "uuid-new", NOW);

    expect(recent).toHaveLength(1);
    const entry = recent[0];
    expect(entry.sid).toBe("uuid-new");
    expect(entry.path).toBe("/sessions/uuid-new/recipe.json");
    expect(entry.active).toBe(true);
    expect(entry.firstSourceName).toBeNull();
    expect(entry.sourceCount).toBe(0);
    expect(entry.turnCount).toBe(0);
  });

  it("marks only the active open row, leaving closed persisted rows inactive", () => {
    const persisted = [
      meta("/a.json", "alpha", 0),
      meta("/b.json", "beta", 0),
    ];
    const open: OpenSession[] = [
      { sid: "uuid-b", name: "beta", path: "/b.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];

    const { recent } = buildSidebarModel(persisted, open, "uuid-b", NOW);
    const active = recent.find((e) => e.active);
    expect(active?.name).toBe("beta");
    // alpha is closed (sid null), not active.
    const alpha = recent.find((e) => e.name === "alpha");
    expect(alpha?.sid).toBeNull();
    expect(alpha?.active).toBe(false);
  });

  // --- the single "Recent" section (#1401: the ADR-0060 time buckets are
  // --- retired; ADR-0072's flat mode is the only rendering) ------------------

  it("collapses every entry into a single Recent section, mtime-desc across bucket boundaries", () => {
    // Entries of every former time bucket land in ONE mtime-desc list -- the
    // sort runs across what used to be the bucket order (#1401).
    const today = meta("/a.json", "alpha", 0);
    const yesterday = meta("/b.json", "beta", 1);
    const last7 = meta("/c.json", "gamma", 5);
    const older = meta("/d.json", "delta", 30);

    const { recent } = buildSidebarModel(
      [today, yesterday, last7, older],
      [],
      null,
      NOW,
    );

    expect(recent.map((e) => e.name)).toEqual([
      "alpha",
      "beta",
      "gamma",
      "delta",
    ]);
  });

  it("still flags the active open row and merges the open binding", () => {
    const persisted = [meta("/a.json", "alpha", 0), meta("/b.json", "beta", 5)];
    const open: OpenSession[] = [
      { sid: "uuid-b", name: "beta", path: "/b.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];

    const { recent } = buildSidebarModel(persisted, open, "uuid-b", NOW);

    const active = recent.find((e) => e.active);
    expect(active?.name).toBe("beta");
    expect(active?.sid).toBe("uuid-b");
  });

  it("renders zero sections for an empty sidebar", () => {
    // An empty sidebar renders no section -- so the archived toggle's hover
    // affordance anchors on the permanent workspaces head (the empty-state
    // row renders instead).
    expect(buildSidebarModel([], [], null, NOW)).toEqual({
      pinned: [],
      recent: [],
    });
  });
});

describe("formatLastModified (ADR-0072, issue #251)", () => {
  it("classifies today / yesterday by local calendar day, else returns the date", () => {
    // Same calendar-day bucketing as the row labels for the past two days; older
    // timestamps fall through to the date arm carrying the Date for the caller
    // to format with Intl.DateTimeFormat.
    expect(formatLastModified(NOW, NOW)).toEqual({ kind: "today" });
    expect(formatLastModified(NOW - 2 * 3600_000, NOW)).toEqual({ kind: "today" });
    expect(formatLastModified(NOW - 26 * 3600_000, NOW)).toEqual({ kind: "yesterday" });

    const older = formatLastModified(NOW - 3 * MS_PER_DAY, NOW);
    expect(older.kind).toBe("date");
    if (older.kind === "date") {
      expect(older.date.getTime()).toBe(NOW - 3 * MS_PER_DAY);
    }
  });

  it("uses local-midnight boundaries, not a rolling 24h window", () => {
    // 11:59pm "today" and 12:01am "today" are both today; just-before-midnight
    // yesterday is yesterday. The label rides the same startOfCalendarDay
    // boundary the sidebar rows' day stamping uses.
    const lateToday = new Date("2026-07-10T23:59:00").getTime();
    expect(formatLastModified(lateToday, NOW)).toEqual({ kind: "today" });
    const earlyYesterday = new Date("2026-07-09T00:01:00").getTime();
    const yLabel = formatLastModified(earlyYesterday, NOW);
    expect(yLabel.kind).toBe("yesterday");
  });
});

describe("buildSearchEntries dual partition (ADR-0072, issue #252; archived partition #1403)", () => {
  // Two persisted sessions: alpha (today, src "alpha_src") and beta (3 days old,
  // src "beta_src").NOW = 2026-07-10; beta's mtime = 2026-07-07.
  function twoPersisted(): SessionMetadata[] {
    return [
      meta("/a.json", "alpha", 0, { source_summary: { first_source_name: "alpha_src", source_count: 1, turn_count: 4 } }),
      meta("/b.json", "beta", 3, { source_summary: { first_source_name: "beta_src", source_count: 2, turn_count: 12 } }),
    ];
  }
  // An archived row rides the same metadata face with the organization flag
  // set (#1403).
  function arch(path: string, name: string, ageDays: number): SessionMetadata {
    return meta(path, name, ageDays, { archived: true });
  }

  it("returns the persisted sessions (mtime desc) in main when the query is empty", () => {
    // ⌘K is also a browse/jump entry point: an empty query lists the newest
    // matches (capped at MAX_SEARCH_RESULTS), freshest first. The archived
    // partition is empty here; the query is the shared matcher input.
    const { main } = buildSearchEntries(twoPersisted(), [], [], null, "");
    expect(main.map((e) => e.name)).toEqual(["alpha", "beta"]);
  });

  it("treats a whitespace-only query as empty", () => {
    // The query is trimmed before matching, so "   " behaves like "".
    const { main } = buildSearchEntries(twoPersisted(), [], [], null, "   ");
    expect(main.map((e) => e.name)).toEqual(["alpha", "beta"]);
  });

  it("matches display_name as a case-insensitive substring", () => {
    // "ALP" hits alpha only; beta is dropped.
    const { main } = buildSearchEntries(twoPersisted(), [], [], null, "ALP");
    expect(main.map((e) => e.name)).toEqual(["alpha"]);
  });

  it("matches first_source_name as a case-insensitive substring", () => {
    // The first source's name is in scope: "BETA_SRC" hits beta only.
    const { main } = buildSearchEntries(twoPersisted(), [], [], null, "BETA_SRC");
    expect(main.map((e) => e.name)).toEqual(["beta"]);
  });

  it("drops entries that match neither display_name nor first_source_name", () => {
    expect(buildSearchEntries(twoPersisted(), [], [], null, "gamma").main).toEqual([]);
  });

  it("caps the list at the newest MAX_SEARCH_RESULTS matches", () => {
    // The jump dialog's viewport holds roughly nine single-line rows; beyond
    // that the list truncates to the freshest matches instead of growing
    // unbounded (scrolling a huge session history is not the dialog's job).
    // The value is pinned literally so retuning the cap is a deliberate,
    // reviewable change (an expectation derived from the constant would
    // follow any retune silently).
    expect(MAX_SEARCH_RESULTS).toBe(9);
    // The oldest row leads the input order and does not match the query, and
    // the matching sessions enter oldest-first, so the cap cannot cheat by
    // running before the filter or the sort: eleven sessions match and exactly
    // the freshest nine (ageDays 0..8 = session-00 .. session-08) survive.
    const thirteen = [
      meta("/hold.json", "hold", 100),
      ...Array.from({ length: 11 }, (_, i) => {
        const n = 10 - i;
        return meta(`/s${n}.recipe.json`, `session-${String(n).padStart(2, "0")}`, n);
      }),
    ];
    const { main } = buildSearchEntries(thirteen, [], [], null, "session");
    expect(main).toHaveLength(MAX_SEARCH_RESULTS);
    expect(main.map((e) => e.name)).toEqual(
      Array.from({ length: MAX_SEARCH_RESULTS }, (_, i) =>
        `session-${String(i).padStart(2, "0")}`,
      ),
    );
  });

  it("gives the active session no cap exemption (pure mtime competition)", () => {
    // The cap competes on mtime alone: an open, active session with a stale
    // mtime falls off the truncated list like any other row -- there is no
    // exemption and no truncation signal (an empty query's newest rows and a
    // query's hits share the same newest-first one-viewport window).
    // Eleven sessions match; the oldest (session-10) is the active session.
    const eleven = Array.from({ length: 11 }, (_, i) => {
      const n = 10 - i;
      return meta(`/s${n}.recipe.json`, `session-${String(n).padStart(2, "0")}`, n);
    });
    const open: OpenSession[] = [
      { sid: "uuid-active", name: "session-10", path: "/s10.recipe.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];
    // The binding is live: queried alone, the stale row carries the active flag.
    const solo = buildSearchEntries(eleven, [], open, "uuid-active", "session-10").main;
    expect(solo).toHaveLength(1);
    expect(solo[0].active).toBe(true);
    // Under the cap the same row loses the mtime race and is absent -- no row
    // in the truncated list is active.
    const { main } = buildSearchEntries(eleven, [], open, "uuid-active", "session");
    expect(main).toHaveLength(MAX_SEARCH_RESULTS);
    expect(main.map((e) => e.name)).toEqual(
      Array.from({ length: MAX_SEARCH_RESULTS }, (_, i) =>
        `session-${String(i).padStart(2, "0")}`,
      ),
    );
    expect(main.find((e) => e.active)).toBeUndefined();
  });

  it("does not bridge the name/source boundary without the separating space", () => {
    // The composed haystack is `${display_name} ${first_source_name}`: the
    // space is load-bearing. Without it "data" + "set_one" would contain
    // "dataset" and match a query the row must reject.
    const { main } = buildSearchEntries(
      [
        meta("/data.json", "data", 0, {
          source_summary: { first_source_name: "set_one", source_count: 1, turn_count: 1 },
        }),
      ],
      [],
      [],
      null,
      "dataset",
    );
    expect(main).toEqual([]);
  });

  it("merges an open binding into the persisted row (sid set) and flags active", () => {
    // The search list mirrors the sidebar's merge contract: a persisted row
    // that is open in this shell carries its runtime sid (so the modal can
    // activate-by-sid instead of re-resuming) and reflects the in-memory name
    // (a rename mid-flight lands without waiting for list_sessions to refresh).
    const open: OpenSession[] = [
      { sid: "uuid-b", name: "beta renamed", path: "/b.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];
    const { main } = buildSearchEntries(twoPersisted(), [], open, "uuid-b", "");
    const beta = main.find((e) => e.path === "/b.json");
    expect(beta?.sid).toBe("uuid-b");
    expect(beta?.name).toBe("beta renamed");
    expect(beta?.active).toBe(true);
    // alpha stays a cold row (sid null, not active).
    const alpha = main.find((e) => e.path === "/a.json");
    expect(alpha?.sid).toBeNull();
    expect(alpha?.active).toBe(false);
  });

  it("excludes never-saved open sessions (search scope = list_sessions only)", () => {
    // ADR-0072: the ⌘K modal filters the list_sessions result -- an
    // unsaved new session (no recipe.json) is not in list_sessions, so it never
    // appears here even when it is the active session. The sidebar still lists
    // it; the modal is a persisted-session jump surface.
    const open: OpenSession[] = [
      { sid: "uuid-new", name: "unsaved", path: "/sessions/uuid-new/recipe.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];
    const { main } = buildSearchEntries(twoPersisted(), [], open, "uuid-new", "");
    expect(main.map((e) => e.name)).toEqual(["alpha", "beta"]);
  });

  it("sorts mtime desc with a name tiebreaker for deterministic render", () => {
    // Same mtime -> alphabetical; matches buildSidebarModel' tiebreaker.
    const sameMtime: SessionMetadata[] = [
      { ...meta("/z.json", "zulu", 1), last_modified_at: 1000 },
      { ...meta("/m.json", "mike", 1), last_modified_at: 1000 },
      { ...meta("/a.json", "alpha", 1), last_modified_at: 1000 },
    ];
    const { main } = buildSearchEntries(sameMtime, [], [], null, "");
    expect(main.map((e) => e.name)).toEqual(["alpha", "mike", "zulu"]);
  });

  // --- The archived partition (issue #1403) ---------------------------------

  it("keeps the archived partition empty on an empty query (browse face)", () => {
    // The empty-query face is the browse/jump surface over recent activity:
    // a bare Ctrl/⌘+K lists the newest unarchived sessions only. Archived
    // rows enter once the user is actually searching -- a non-empty query
    // arms the bottom grayed section, so recall never floods the browse view.
    const archived = [arch("/c.json", "gamma", 5)];
    const emptyQuery = buildSearchEntries(twoPersisted(), archived, [], null, "");
    expect(emptyQuery.main.map((e) => e.name)).toEqual(["alpha", "beta"]);
    expect(emptyQuery.archived).toEqual([]);
    // The whitespace-only query is the empty query.
    const blankQuery = buildSearchEntries(twoPersisted(), archived, [], null, "   ");
    expect(blankQuery.archived).toEqual([]);
    // A non-empty query arms the partition.
    expect(buildSearchEntries(twoPersisted(), archived, [], null, "gam").archived).toHaveLength(1);
  });

  it("lands archived matches in the bottom partition, metadata-only", () => {
    // The archived rows ride the same scan and the same predicate, surfacing
    // as the dialog's bottom grayed section while `main` stays unarchived
    // only. Open-is-unarchive (ADR-0127 Decision 4) means an archived row
    // never carries a runtime sid -- even if its path collides with the open
    // set, the row stays metadata-only (no sid, never active).
    const archived = [arch("/c.json", "gamma", 5), arch("/a.json", "alpha-old", 9)];
    const open: OpenSession[] = [
      { sid: "uuid-c", name: "gamma", path: "/c.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];
    // A non-empty query arms the archived partition ("a" hits every row here).
    const { main, archived: archivedEntries } =
      buildSearchEntries(twoPersisted(), archived, open, "uuid-c", "a");
    expect(main.map((e) => e.name)).toEqual(["alpha", "beta"]);
    expect(archivedEntries.map((e) => e.name)).toEqual(["gamma", "alpha-old"]);
    expect(archivedEntries.map((e) => e.path)).toEqual(["/c.json", "/a.json"]);
    expect(archivedEntries.every((e) => e.sid === null && e.active === false)).toBe(true);
  });

  it("caps each partition independently at MAX_SEARCH_RESULTS", () => {
    // Eleven unarchived + eleven archived matches: each side truncates to the
    // freshest nine on its own clock -- the bottom section can neither crowd
    // the main window out nor borrow its budget.
    expect(MAX_SEARCH_RESULTS).toBe(9);
    const elevenPersisted = Array.from({ length: 11 }, (_, i) => {
      const n = 10 - i;
      return meta(`/s${n}.json`, `session-${String(n).padStart(2, "0")}`, n);
    });
    const elevenArchived = Array.from({ length: 11 }, (_, i) => {
      const n = 10 - i;
      return arch(`/a${n}.json`, `arch-${String(n).padStart(2, "0")}`, n);
    });
    // "0" hits every session-NN / arch-NN name, arming both partitions.
    const { main, archived } =
      buildSearchEntries(elevenPersisted, elevenArchived, [], null, "0");
    expect(main).toHaveLength(MAX_SEARCH_RESULTS);
    expect(archived).toHaveLength(MAX_SEARCH_RESULTS);
    expect(main[0].name).toBe("session-00");
    expect(archived[0].name).toBe("arch-00");
  });

  it("applies the shared matcher and mtime-desc ordering to the archived partition", () => {
    // Same haystack (display_name + first_source_name), same sort: the two
    // partitions cannot drift apart on who matches or what leads.
    const archived = [
      meta("/c.json", "alpha-archived", 2, {
        archived: true,
        source_summary: { first_source_name: "beta_src", source_count: 1, turn_count: 1 },
      }),
    ];
    // Display-name hit, case-insensitive.
    expect(
      buildSearchEntries([], archived, [], null, "ARCHIVED").archived.map((e) => e.name),
    ).toEqual(["alpha-archived"]);
    // First-source-name hit.
    expect(
      buildSearchEntries([], archived, [], null, "beta_src").archived.map((e) => e.name),
    ).toEqual(["alpha-archived"]);
    // No hit either side.
    expect(buildSearchEntries([], archived, [], null, "zzz").archived).toEqual([]);
  });
});

// --- ADR-0127 (issue #1175): the pinned section + the archived rows ---------

describe("buildSidebarModel pinned section (ADR-0127, issue #1175)", () => {
  it("splits pinned rows out of the recent body, server order", () => {
    // Server order = the response's pinned block (sidecar array position, MRU
    // head-insert, Decision 5), NOT mtime: p1 is OLDER than p2 yet renders
    // first. The mtime sort must not reorder the pinned block.
    const server = [
      meta("/p1.json", "pin-old", 30, { pinned: true }),
      meta("/p2.json", "pin-new", 1, { pinned: true }),
      meta("/a.json", "alpha", 0),
      meta("/d.json", "delta", 5),
    ];

    const { pinned, recent } = buildSidebarModel(server, [], null, NOW);
    expect(pinned.map((e) => e.name)).toEqual(["pin-old", "pin-new"]);
    // The recent body excludes the pinned rows but keeps its own order.
    expect(recent.map((e) => e.name)).toEqual(["alpha", "delta"]);
  });

  it("keeps the pinned section when every session is pinned (empty body)", () => {
    // The section-render plan keys off pinned.length, not recent.length --
    // an all-pinned sidebar still shows its rows above an empty body.
    const server = [meta("/p1.json", "pin-old", 30, { pinned: true })];
    const model = buildSidebarModel(server, [], null, NOW);
    expect(model.pinned.map((e) => e.name)).toEqual(["pin-old"]);
    expect(model.recent).toEqual([]);
  });

  it("lands an open session absent from the persisted list in the body, never pinned", () => {
    // The just-created entry is synthesized with pinned: false -- only the
    // server's organization join can pin a row.
    const open: OpenSession[] = [
      { sid: "uuid-new", name: "new", path: "/sessions/uuid-new/recipe.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];
    const model = buildSidebarModel([], open, null, NOW);
    expect(model.pinned).toEqual([]);
    expect(model.recent.map((e) => e.name)).toEqual(["new"]);
  });
});

describe("buildArchivedEntries (ADR-0127, issue #1175)", () => {
  it("builds metadata-only rows: no sid, never active, server order verbatim", () => {
    // Open-is-unarchive (Decision 4) means an archived row can never carry a
    // runtime binding, so the model bakes sid: null / active: false in.
    const archived = [
      meta("/x1.json", "arch-old", 30, { archived: true }),
      meta("/x2.json", "arch-new", 1, { archived: true }),
    ];

    const entries = buildArchivedEntries(archived);

    expect(entries.map((e) => e.name)).toEqual(["arch-old", "arch-new"]);
    for (const e of entries) {
      expect(e.sid).toBeNull();
      expect(e.active).toBe(false);
      expect(e.firstSourceName).toBe(`${e.name}_src`);
      expect(e.sourceCount).toBe(1);
      expect(e.turnCount).toBe(1);
    }
  });
});

describe("buildWorkspaceGroups", () => {
  const OPEN: OpenSession[] = [
    { sid: "uuid-a", name: "alpha", path: "/a.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
  ];
  const ws = (
    path: string,
    label: string,
    opts: { explicit?: boolean; exists?: boolean } = {},
  ): RecentWorkspace => ({
    path,
    label,
    explicit: opts.explicit ?? false,
    exists: opts.exists ?? true,
  });

  it("keeps only explicit records, in server order, empty groups included", () => {
    const groups = buildWorkspaceGroups(
      [ws("/w/first", "first", { explicit: true }), ws("/w/implicit", "implicit"), ws("/w/second", "second", { explicit: true })],
      [],
      [],
      null,
    );
    expect(groups.map((g) => g.path)).toEqual(["/w/first", "/w/second"]);
    expect(groups.map((g) => g.entries)).toEqual([[], []]);
  });

  it("derives membership from the session header's workspace field", () => {
    const persisted = [
      meta("/a.json", "alpha", 0, { workspace: "/w/first" }),
      meta("/b.json", "beta", 1, { workspace: "/w/second" }),
      meta("/c.json", "gamma", 2),
    ];
    const groups = buildWorkspaceGroups(
      [ws("/w/first", "first", { explicit: true }), ws("/w/second", "second", { explicit: true })],
      persisted,
      [],
      null,
    );
    expect(groups[0].entries.map((e) => e.name)).toEqual(["alpha"]);
    expect(groups[1].entries.map((e) => e.name)).toEqual(["beta"]);
  });

  it("sorts members freshest first and upgrades the open binding", () => {
    const persisted = [
      meta("/a.json", "alpha", 0, { workspace: "/w/first" }),
      meta("/b.json", "beta", 1, { workspace: "/w/first" }),
    ];
    const groups = buildWorkspaceGroups(
      [ws("/w/first", "first", { explicit: true })],
      persisted,
      OPEN,
      "uuid-a",
    );
    expect(groups[0].entries.map((e) => e.name)).toEqual(["alpha", "beta"]);
    expect(groups[0].entries[0].sid).toBe("uuid-a");
    expect(groups[0].entries[0].active).toBe(true);
    expect(groups[0].entries[1].sid).toBeNull();
  });

  it("marks a missing directory but keeps the group", () => {
    const groups = buildWorkspaceGroups(
      [ws("/w/gone", "gone", { explicit: true, exists: false })],
      [],
      [],
      null,
    );
    expect(groups[0].missing).toBe(true);
    expect(groups[0].entries).toEqual([]);
  });
});
