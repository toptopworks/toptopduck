import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactElement } from "react";
import { IntlProvider } from "react-intl";
import { SessionSearchDialog } from "../SessionSearchDialog";
import { renderI18n } from "../../components/common/__tests__/helpers";
import type { OpenSession } from "../sidebarModel";
import type { SessionMetadata } from "../../types/session";

// Component-level tests for the Ctrl/⌘+K session-search modal (ADR-0072,
// issue #252). The pure filter/sort contract is covered in
// sidebarModel.test.ts; these tests cover the React-layer behavior the pure
// helper cannot pin: open/close rendering, typing → filter, keyboard nav, and
// the activate-vs-resume choose contract.

function meta(
  path: string,
  name: string,
  opts: Partial<SessionMetadata> = {},
): SessionMetadata {
  return {
    recipe_path: path,
    display_name: name,
    last_modified_at: opts.last_modified_at ?? Date.now(),
    source_summary: opts.source_summary ?? {
      first_source_name: `${name}_src`,
      source_count: 1,
      turn_count: 1,
    },
    format_version: opts.format_version ?? 2,
    pinned: opts.pinned ?? false,
    archived: opts.archived ?? false,
    workspace: opts.workspace ?? null,
  };
}

// The dialog content renders inside a Radix portal at document.body, so all
// queries go through `screen` (not container). The empty-catalog English
// provider keeps the render quiet; missing-message warnings are expected.
function renderDialog(ui: ReactElement) {
  return render(
    <IntlProvider locale="en" messages={{}} onError={() => {}}>
      {ui}
    </IntlProvider>,
  );
}

const baseProps = {
  open: true,
  onOpenChange: vi.fn(),
  archivedSessions: [] as SessionMetadata[],
  openSessions: [] as OpenSession[],
  activeSessionId: null,
  onActivate: vi.fn(),
  onOpenPersisted: vi.fn(),
};

describe("SessionSearchDialog (ADR-0072, issue #252)", () => {
  it("does not render the dialog when open is false", () => {
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        open={false}
        sessions={[meta("/a.json", "alpha")]}
      />,
    );
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("renders the input + every persisted session (mtime desc) when open with an empty query", () => {
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[
          meta("/a.json", "alpha", { last_modified_at: 2000 }),
          meta("/b.json", "beta", { last_modified_at: 1000 }),
        ]}
      />,
    );
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(screen.getByRole("combobox")).toBeInTheDocument();
    // Both sessions render as listbox options; alpha (fresher) first.
    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(2);
    expect(options[0]).toHaveTextContent("alpha");
    expect(options[1]).toHaveTextContent("beta");
  });

  it("filters case-insensitively on display_name and first_source_name", () => {
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[
          meta("/a.json", "alpha", {
            source_summary: { first_source_name: "alpha_src", source_count: 1, turn_count: 1 },
          }),
          meta("/b.json", "beta", {
            source_summary: { first_source_name: "beta_src", source_count: 1, turn_count: 1 },
          }),
        ]}
      />,
    );
    const input = screen.getByRole("combobox") as HTMLInputElement;
    // Display-name hit (case-insensitive).
    fireEvent.change(input, { target: { value: "ALP" } });
    expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([
      expect.stringContaining("alpha"),
    ]);
    // First-source-name hit.
    fireEvent.change(input, { target: { value: "BETA_SRC" } });
    expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([
      expect.stringContaining("beta"),
    ]);
  });

  it("renders the empty state when the query matches nothing", () => {
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[meta("/a.json", "alpha")]}
      />,
    );
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "zzz" } });
    expect(screen.queryByRole("option")).toBeNull();
    // The empty state is a sibling <p role="status"> (outside the listbox per
    // WAI-ARIA) so ATs politely announce "no matches" without a listbox violation.
    expect(screen.getByRole("status")).toBeInTheDocument();
    expect(screen.getByText("No matching sessions.")).toBeInTheDocument();
  });

  it("ArrowDown / ArrowUp move the selection; Enter activates the highlighted row", () => {
    const onActivate = vi.fn();
    const onOpenPersisted = vi.fn();
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        onActivate={onActivate}
        onOpenPersisted={onOpenPersisted}
        sessions={[
          meta("/a.json", "alpha", { last_modified_at: 2000 }),
          meta("/b.json", "beta", { last_modified_at: 1000 }),
        ]}
      />,
    );
    const input = screen.getByRole("combobox");
    // Default selection is index 0 (alpha); arrow down moves to beta.
    expect(screen.getAllByRole("option")[0]).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(screen.getAllByRole("option")[1]).toHaveAttribute("aria-selected", "true");
    // Enter on beta (cold persisted row) -> onOpenPersisted with path + name.
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onOpenPersisted).toHaveBeenCalledWith("/b.json", "beta");
    expect(onActivate).not.toHaveBeenCalled();
  });

  it("Enter on an open binding activates by sid instead of re-resuming", () => {
    // A persisted row that is open in this shell carries its runtime sid; the
    // modal mirrors the sidebar row contract and activates by sid.
    const onActivate = vi.fn();
    const onOpenPersisted = vi.fn();
    const openSessions: OpenSession[] = [
      { sid: "uuid-a", name: "alpha", path: "/a.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        openSessions={openSessions}
        activeSessionId="uuid-a"
        onActivate={onActivate}
        onOpenPersisted={onOpenPersisted}
        sessions={[meta("/a.json", "alpha")]}
      />,
    );
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Enter" });
    expect(onActivate).toHaveBeenCalledWith("uuid-a");
    expect(onOpenPersisted).not.toHaveBeenCalled();
  });

  it("clicking an option chooses it (activate-by-sid for an open binding)", () => {
    const onActivate = vi.fn();
    const onOpenPersisted = vi.fn();
    const openSessions: OpenSession[] = [
      { sid: "uuid-a", name: "alpha", path: "/a.json", pendingIngestPaths: [], pendingDirectories: [], pendingQuestion: null, pendingSkillInvocations: [] },
    ];
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        openSessions={openSessions}
        onActivate={onActivate}
        onOpenPersisted={onOpenPersisted}
        sessions={[meta("/a.json", "alpha")]}
      />,
    );
    fireEvent.click(screen.getByRole("option"));
    expect(onActivate).toHaveBeenCalledWith("uuid-a");
  });

  it("resets the query and selection when reopened", () => {
    // A prior query from an earlier open must not leak into the next open: the
    // dialog always starts from a clean slate (empty query, first row selected).
    const { rerender } = renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[meta("/a.json", "alpha"), meta("/b.json", "beta")]}
      />,
    );
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "beta" } });
    expect(screen.getAllByRole("option")).toHaveLength(1);

    // Close + reopen with the same mounted component instance.
    rerender(
      <IntlProvider locale="en" messages={{}} onError={() => {}}>
        <SessionSearchDialog
          {...baseProps}
          open={false}
          sessions={[meta("/a.json", "alpha"), meta("/b.json", "beta")]}
        />
      </IntlProvider>,
    );
    rerender(
      <IntlProvider locale="en" messages={{}} onError={() => {}}>
        <SessionSearchDialog
          {...baseProps}
          open={true}
          sessions={[meta("/a.json", "alpha"), meta("/b.json", "beta")]}
        />
      </IntlProvider>,
    );
    // Empty query -> both sessions back; selection back at index 0.
    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(2);
    expect(options[0]).toHaveAttribute("aria-selected", "true");
  });

  it("ESC dismisses via Radix Dialog's onOpenChange(false)", async () => {
    // Radix routes ESC through onOpenChange(false); the modal does not handle
    // ESC itself, so this pins that the primitive's contract is what closes it.
    const onOpenChange = vi.fn();
    renderI18n(
      <SessionSearchDialog
        {...baseProps}
        onOpenChange={onOpenChange}
        sessions={[meta("/a.json", "alpha")]}
      />,
    );
    fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  it("ArrowUp wraps from the first row back to the last", () => {
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[
          meta("/a.json", "alpha", { last_modified_at: 3000 }),
          meta("/b.json", "beta", { last_modified_at: 2000 }),
          meta("/c.json", "gamma", { last_modified_at: 1000 }),
        ]}
      />,
    );
    const input = screen.getByRole("combobox");
    const options = screen.getAllByRole("option");
    // Default selection is index 0 (alpha); ArrowUp wraps to the last row.
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(options[2]).toHaveAttribute("aria-selected", "true");
  });

  it("mouse-enter over a row syncs the keyboard highlight to it", () => {
    // Hovering a row mirrors native <select>: the tint follows the pointer, and
    // Enter activates the hovered row rather than the prior keyboard highlight.
    const onOpenPersisted = vi.fn();
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        onOpenPersisted={onOpenPersisted}
        sessions={[
          meta("/a.json", "alpha", { last_modified_at: 2000 }),
          meta("/b.json", "beta", { last_modified_at: 1000 }),
        ]}
      />,
    );
    const options = screen.getAllByRole("option");
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    fireEvent.mouseEnter(options[1]);
    expect(options[1]).toHaveAttribute("aria-selected", "true");
    expect(options[0]).toHaveAttribute("aria-selected", "false");
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Enter" });
    expect(onOpenPersisted).toHaveBeenCalledWith("/b.json", "beta");
  });

  it("clamps the selection when the filter narrows it past the end", () => {
    // Without the render-phase clamp, narrowing the list while selected=2 would
    // strand the highlight past the end and Enter would read entries[2] =
    // undefined, crashing choose. The clamp pulls it back to a real row.
    const onOpenPersisted = vi.fn();
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        onOpenPersisted={onOpenPersisted}
        sessions={[
          meta("/a.json", "alpha", { last_modified_at: 3000 }),
          meta("/b.json", "beta", { last_modified_at: 2000 }),
          meta("/c.json", "gamma", { last_modified_at: 1000 }),
        ]}
      />,
    );
    const input = screen.getByRole("combobox");
    fireEvent.keyDown(input, { key: "ArrowDown" });
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(screen.getAllByRole("option")[2]).toHaveAttribute("aria-selected", "true");
    // Filter to alpha only; selected must clamp from 2 -> 0.
    fireEvent.change(input, { target: { value: "alp" } });
    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(1);
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onOpenPersisted).toHaveBeenCalledWith("/a.json", "alpha");
  });

  it("formats same-year mtimes without a year and prior-year mtimes with one", () => {
    // The dialog captures `now` once per mount via useState(() => Date.now()).
    // Pin it so the year boundary in the time label is deterministic.
    const NOW = new Date("2026-07-26T12:00:00").getTime();
    const dateNowSpy = vi.spyOn(Date, "now").mockReturnValue(NOW);
    try {
      renderDialog(
        <SessionSearchDialog
          {...baseProps}
          sessions={[
            meta("/a.json", "alpha", {
              last_modified_at: new Date("2026-06-01T12:00:00").getTime(),
            }),
            meta("/b.json", "beta", {
              last_modified_at: new Date("2024-12-31T12:00:00").getTime(),
            }),
          ]}
        />,
      );
      const options = screen.getAllByRole("option");
      // alpha (2026-06-01, same year as NOW) -> "Jun 1", no year suffix.
      const alphaTime = options[0].querySelector(".session-search-option-time");
      expect(alphaTime?.textContent).toMatch(/Jun 1/);
      expect(alphaTime?.textContent).not.toMatch(/2026/);
      // beta (2024-12-31, prior year) -> year included.
      const betaTime = options[1].querySelector(".session-search-option-time");
      expect(betaTime?.textContent).toMatch(/Dec 31, 2024/);
    } finally {
      dateNowSpy.mockRestore();
    }
  });

  it("keeps the time label on the title's line without a source/turn sub-line", () => {
    // The search row is a single line: the session name with the time label
    // right-aligned on the SAME flex line (a shared parent), and no
    // first-source or turn-count sub-line. Pins the row structure so a
    // regression cannot quietly reintroduce the two-line shape: the
    // parentElement equality catches re-parenting and deletion, the class
    // check catches a same-parent flex-col re-stack.
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[
          meta("/a.json", "alpha", {
            last_modified_at: 2000,
            source_summary: {
              first_source_name: "Alpha Source",
              source_count: 2,
              turn_count: 4,
            },
          }),
        ]}
      />,
    );
    const row = screen.getByRole("option");
    const name = row.querySelector(".session-search-option-name");
    const time = row.querySelector(".session-search-option-time");
    expect(name).not.toBeNull();
    expect(time?.parentElement).toBe(name?.parentElement);
    expect(name?.parentElement?.className).not.toContain("flex-col");
    expect(row.textContent).not.toMatch(/turn/);
    expect(row.textContent).not.toMatch(/Alpha Source/);
  });

  it("exposes aria-activedescendant pointing at the highlighted option id", () => {
    // The combobox<->listbox wiring is the architectural reason the ARIA pattern
    // exists: aria-controls points at the listbox id, options carry the
    // session-search-option-N id prefix, and aria-activedescendant tracks the
    // keyboard highlight so screen readers announce it without moving DOM
    // focus. A regression that severs any of these is visually invisible but
    // breaks AT announcement.
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[
          meta("/a.json", "alpha", { last_modified_at: 2000 }),
          meta("/b.json", "beta", { last_modified_at: 1000 }),
        ]}
      />,
    );
    const input = screen.getByRole("combobox") as HTMLInputElement;
    const listbox = screen.getByRole("listbox");
    expect(input).toHaveAttribute("aria-controls", "session-search-listbox");
    expect(input).toHaveAttribute("aria-autocomplete", "list");
    expect(input).toHaveAttribute("aria-expanded", "true");
    expect(listbox).toHaveAttribute("id", "session-search-listbox");
    const options = screen.getAllByRole("option");
    expect(options[0]).toHaveAttribute("id", "session-search-option-0");
    expect(options[1]).toHaveAttribute("id", "session-search-option-1");
    // Default highlight is the first row.
    expect(input).toHaveAttribute("aria-activedescendant", "session-search-option-0");
    // ArrowDown moves both the highlight and the activedescendant pointer.
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(input).toHaveAttribute("aria-activedescendant", "session-search-option-1");
  });

  it("renders the empty state when there are no persisted sessions at all", () => {
    // Cold-start / fresh-install: the modal opens against an empty list_sessions
    // result. The empty state is a sibling <p role="status"> (outside the
    // listbox per WAI-ARIA); no option renders.
    renderDialog(<SessionSearchDialog {...baseProps} sessions={[]} />);
    expect(screen.queryByRole("option")).toBeNull();
    expect(screen.getByRole("status")).toBeInTheDocument();
    expect(screen.getByText("No matching sessions.")).toBeInTheDocument();
  });

  it("Enter on an empty list is a no-op (does not crash choose)", () => {
    // The onKeyDown guard returns early when entries is empty, so Enter never
    // reaches choose(undefined). Pins the guard so a future refactor that drops
    // it cannot crash on an empty list.
    const onActivate = vi.fn();
    const onOpenPersisted = vi.fn();
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[]}
        onActivate={onActivate}
        onOpenPersisted={onOpenPersisted}
      />,
    );
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Enter" });
    expect(onActivate).not.toHaveBeenCalled();
    expect(onOpenPersisted).not.toHaveBeenCalled();
  });

  it("resets a non-zero keyboard selection when reopened", () => {
    // The prevOpen render-phase reset clears the query AND the selection index.
    // This pins the selection half: ArrowDown to index 1, close, reopen -> the
    // highlight returns to the first row so the next Enter does not activate a
    // stale row from the prior open.
    const { rerender } = renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[
          meta("/a.json", "alpha", { last_modified_at: 2000 }),
          meta("/b.json", "beta", { last_modified_at: 1000 }),
        ]}
      />,
    );
    const input = screen.getByRole("combobox");
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(screen.getAllByRole("option")[1]).toHaveAttribute("aria-selected", "true");

    rerender(
      <IntlProvider locale="en" messages={{}} onError={() => {}}>
        <SessionSearchDialog
          {...baseProps}
          open={false}
          sessions={[
            meta("/a.json", "alpha", { last_modified_at: 2000 }),
            meta("/b.json", "beta", { last_modified_at: 1000 }),
          ]}
        />
      </IntlProvider>,
    );
    rerender(
      <IntlProvider locale="en" messages={{}} onError={() => {}}>
        <SessionSearchDialog
          {...baseProps}
          open={true}
          sessions={[
            meta("/a.json", "alpha", { last_modified_at: 2000 }),
            meta("/b.json", "beta", { last_modified_at: 1000 }),
          ]}
        />
      </IntlProvider>,
    );
    const options = screen.getAllByRole("option");
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    expect(options[1]).toHaveAttribute("aria-selected", "false");
  });

  it("formats today / yesterday time labels via the localized heading words", () => {
    // The today / yesterday arms of formatLastModifiedText reuse the sidebar-time
    // locale message ids; with the empty test catalog the en defaultMessage
    // ("Today" / "Yesterday") surfaces. Pins the relative-day half of the
    // time label so a regression on the message id or the classification
    // cannot ship silently.
    const NOW = new Date("2026-07-26T12:00:00").getTime();
    const dateNowSpy = vi.spyOn(Date, "now").mockReturnValue(NOW);
    try {
      renderDialog(
        <SessionSearchDialog
          {...baseProps}
          sessions={[
            meta("/a.json", "alpha", {
              last_modified_at: new Date("2026-07-26T10:00:00").getTime(),
            }),
            meta("/b.json", "beta", {
              last_modified_at: new Date("2026-07-25T10:00:00").getTime(),
            }),
          ]}
        />,
      );
      const options = screen.getAllByRole("option");
      // alpha (modified today) -> "Today"; beta (modified yesterday) -> "Yesterday".
      const alphaTime = options[0].querySelector(".session-search-option-time");
      const betaTime = options[1].querySelector(".session-search-option-time");
      expect(alphaTime?.textContent).toMatch(/Today/);
      expect(betaTime?.textContent).toMatch(/Yesterday/);
    } finally {
      dateNowSpy.mockRestore();
    }
  });

  // --- The archived partition (issue #1403) ---------------------------------

  it("renders archived matches as a bottom grayed section headed Archived", () => {
    // The archived rows ride the same scan and render after the main rows
    // under a section header reusing the sidebar's archived heading (zero new
    // i18n keys). The row face is the archived gray (text-muted-foreground on
    // the name), and the rows stay activatable (open-is-unarchive). A
    // non-empty query arms the partition ("a" hits both rows here).
    const onOpenPersisted = vi.fn();
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        onOpenPersisted={onOpenPersisted}
        sessions={[meta("/a.json", "alpha")]}
        archivedSessions={[meta("/c.json", "gamma", { archived: true })]}
      />,
    );
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "a" } });
    // Header text (the empty test catalog surfaces the en defaultMessage).
    expect(screen.getByText("Archived")).toBeInTheDocument();
    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(2);
    expect(options[0]).toHaveTextContent("alpha");
    expect(options[1]).toHaveTextContent("gamma");
    // The archived row carries the gray face; the main row keeps the default.
    expect(options[1].querySelector(".session-search-option-name")?.className).toContain(
      "text-muted-foreground",
    );
    expect(options[0].querySelector(".session-search-option-name")?.className).not.toContain(
      "text-muted-foreground",
    );
  });

  it("shows no archived section on an empty query (browse face)", () => {
    // The empty-query face is the browse/jump surface over recent activity:
    // a bare Ctrl/⌘+K lists the newest unarchived sessions, no grayed section.
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[meta("/a.json", "alpha")]}
        archivedSessions={[meta("/c.json", "gamma", { archived: true })]}
      />,
    );
    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(1);
    expect(options[0]).toHaveTextContent("alpha");
    expect(screen.queryByText("Archived")).toBeNull();
  });

  it("omits the archived header when no archived row matches", () => {
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[meta("/a.json", "alpha")]}
        archivedSessions={[meta("/c.json", "gamma", { archived: true })]}
      />,
    );
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "alp" } });
    expect(screen.getAllByRole("option")).toHaveLength(1);
    expect(screen.queryByText("Archived")).toBeNull();
  });

  it("keyboard navigation crosses into the archived partition continuously", () => {
    // One flat index space spans both partitions: ArrowDown from the last
    // main row lands on the first archived row, and aria-activedescendant
    // stays valid across the boundary (the option ids are per-flat-index).
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[meta("/a.json", "alpha")]}
        archivedSessions={[meta("/c.json", "gamma", { archived: true })]}
      />,
    );
    const input = screen.getByRole("combobox");
    fireEvent.change(input, { target: { value: "a" } });
    const options = screen.getAllByRole("option");
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    expect(options[0]).toHaveAttribute("id", "session-search-option-0");
    // Into the archived row: selection + activedescendant move together.
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(options[1]).toHaveAttribute("aria-selected", "true");
    expect(options[1]).toHaveAttribute("id", "session-search-option-1");
    expect(input).toHaveAttribute("aria-activedescendant", "session-search-option-1");
    // ArrowUp wraps back through the boundary to the first main row.
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(options[0]).toHaveAttribute("aria-selected", "true");
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(options[1]).toHaveAttribute("aria-selected", "true");
  });

  it("Enter on an archived row resumes via onOpenPersisted (open-is-unarchive), never onActivate", () => {
    // An archived row is metadata-only (no sid), so activation rides the
    // persisted-open path, whose open_duck contract unarchives on open
    // (ADR-0127 Decision 4) -- the row then re-lands in the main list on the
    // post-open refresh.
    const onActivate = vi.fn();
    const onOpenPersisted = vi.fn();
    const onOpenChange = vi.fn();
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[]}
        onOpenChange={onOpenChange}
        onActivate={onActivate}
        onOpenPersisted={onOpenPersisted}
        archivedSessions={[meta("/c.json", "gamma", { archived: true })]}
      />,
    );
    const input = screen.getByRole("combobox");
    fireEvent.change(input, { target: { value: "gam" } });
    fireEvent.keyDown(input, { key: "ArrowDown" });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(onOpenPersisted).toHaveBeenCalledWith("/c.json", "gamma");
    expect(onActivate).not.toHaveBeenCalled();
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it("applies the query filter to both partitions; the empty state covers both", () => {
    renderDialog(
      <SessionSearchDialog
        {...baseProps}
        sessions={[meta("/a.json", "alpha")]}
        archivedSessions={[meta("/c.json", "gamma", { archived: true })]}
      />,
    );
    // The query hits only the archived side: main section empties, archived
    // section survives under its header.
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "gam" } });
    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(1);
    expect(options[0]).toHaveTextContent("gamma");
    expect(screen.getByText("Archived")).toBeInTheDocument();
    // No hit anywhere: the shared empty state (role="status") shows.
    fireEvent.change(screen.getByRole("combobox"), { target: { value: "zzz" } });
    expect(screen.queryByRole("option")).toBeNull();
    expect(screen.getByRole("status")).toBeInTheDocument();
  });
});
