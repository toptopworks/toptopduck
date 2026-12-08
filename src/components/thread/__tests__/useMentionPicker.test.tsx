import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { KeyboardEvent } from "react";

import {
  listMentionDatasets,
  listWorkspaceDatasets,
  searchWorkspaceReferences,
} from "../../../api";
import type { MentionDatasetRow } from "../../../types/dataset";
import type { WorkspaceReferenceRow } from "../../../types/workspace-reference";
import type { MentionRow } from "../mentionPickerLogic";
import { useMentionPicker, type MentionSource } from "../useMentionPicker";

// The hook stands alone here (the bar's integration tests cover the composed
// keyboard flow): the read-once-per-open dataset contract, the per-query
// debounced file search with stale-reply dropping, the null-source off
// switch, selection's free-text rewrite + caret, and failure closing.
vi.mock("../../../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../api")>();
  return {
    ...actual,
    listMentionDatasets: vi.fn(),
    listWorkspaceDatasets: vi.fn(),
    searchWorkspaceReferences: vi.fn(),
  };
});

const ROWS: MentionDatasetRow[] = [
  {
    reference_name: "sales",
    display_name: "Sales 2024",
    provenance: "uploaded",
    is_active: false,
    file_missing: false,
  },
];

const FILES: WorkspaceReferenceRow[] = [
  { path: "src/main.ts", name: "main.ts", is_dir: false },
];

function setup(
  source: MentionSource = {
    kind: "session",
    sessionId: "s1",
    workspaceRoot: "/ws",
  },
) {
  const setValue = vi.fn();
  const view = renderHook(() => useMentionPicker({ source, setValue }));
  return { ...view, setValue };
}

function key(k: string): KeyboardEvent<HTMLTextAreaElement> {
  return {
    key: k,
    shiftKey: false,
    nativeEvent: { isComposing: false },
    preventDefault: vi.fn(),
  } as unknown as KeyboardEvent<HTMLTextAreaElement>;
}

async function open(view: ReturnType<typeof setup>) {
  act(() => view.result.current.handleChange("@", 1));
  await waitFor(() =>
    expect(
      view.result.current.state.status === "open" &&
      view.result.current.state.loading,
    ).toBe(false),
  );
}

/** The open panel's rows (empty when the panel closed). */
function rowsOf(view: ReturnType<typeof setup>): MentionRow[] {
  return view.result.current.state.status === "open"
    ? view.result.current.state.rows
    : [];
}

describe("useMentionPicker", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(listMentionDatasets).mockResolvedValue(ROWS);
    vi.mocked(searchWorkspaceReferences).mockResolvedValue([]);
  });

  it("reads the session list once per open and searches the workspace", async () => {
    const view = setup();
    await open(view);
    expect(listMentionDatasets).toHaveBeenCalledTimes(1);
    expect(listMentionDatasets).toHaveBeenCalledWith("s1");
    expect(searchWorkspaceReferences).toHaveBeenCalledWith("/ws", "", 50);

    // Query edits never refetch the dataset list; the file search reruns.
    act(() => view.result.current.handleChange("@sa", 3));
    await waitFor(() =>
      expect(searchWorkspaceReferences).toHaveBeenCalledWith("/ws", "sa", 50),
    );
    expect(listMentionDatasets).toHaveBeenCalledTimes(1);

    act(() => {
      view.result.current.handleKeyDown(key("Escape"));
    });
    expect(view.result.current.state.status).toBe("closed");
  });

  it("collapses keystrokes inside the debounce window into one search", async () => {
    const view = setup();
    await open(view);
    // The open search has fired once; two edits land inside one window.
    act(() => view.result.current.handleChange("@m", 2));
    act(() => view.result.current.handleChange("@ma", 3));
    // One debounced call for the last query, not one per keystroke.
    await waitFor(() =>
      expect(searchWorkspaceReferences).toHaveBeenCalledTimes(2),
    );
    expect(searchWorkspaceReferences).toHaveBeenLastCalledWith("/ws", "ma", 50);
  });

  it("merges dataset and file rows with datasets first", async () => {
    vi.mocked(searchWorkspaceReferences).mockResolvedValue(FILES);
    const view = setup();
    await open(view);
    await waitFor(() =>
      expect(view.result.current.state).toMatchObject({
        status: "open",
        rows: [
          { kind: "dataset", reference_name: "sales" },
          { kind: "file", path: "src/main.ts" },
        ],
      }),
    );
  });

  it("moves the highlight across the dataset/file group boundary", async () => {
    vi.mocked(searchWorkspaceReferences).mockResolvedValue(FILES);
    const view = setup();
    await open(view);
    await waitFor(() =>
      expect(
        view.result.current.state.status === "open" &&
        view.result.current.state.rows.length,
      ).toBe(2),
    );
    expect(view.result.current.state.status).toBe("open");
    expect(
      view.result.current.state.status === "open" &&
      view.result.current.state.highlightIndex,
    ).toBe(0);
    act(() => {
      view.result.current.handleKeyDown(key("ArrowDown"));
    });
    expect(
      view.result.current.state.status === "open" &&
      view.result.current.state.highlightIndex,
    ).toBe(1);
  });

  it("consumes Enter while the panel is open, even before rows arrive", () => {
    vi.mocked(listMentionDatasets).mockReturnValueOnce(new Promise(() => {}));
    const view = setup();
    act(() => view.result.current.handleChange("@", 1));
    let consumed = false;
    act(() => {
      consumed = view.result.current.handleKeyDown(key("Enter"));
    });
    expect(consumed).toBe(true);
  });

  it("never opens without a data source", () => {
    const view = setup(null);
    act(() => view.result.current.handleChange("@", 1));
    expect(view.result.current.state.status).toBe("closed");
    expect(listMentionDatasets).not.toHaveBeenCalled();
    expect(searchWorkspaceReferences).not.toHaveBeenCalled();
  });

  it("lists dataset rows only when the session has no workspace root", async () => {
    const view = setup({ kind: "session", sessionId: "s1", workspaceRoot: null });
    await open(view);
    expect(searchWorkspaceReferences).not.toHaveBeenCalled();
    expect(view.result.current.state).toMatchObject({
      rows: [{ kind: "dataset", reference_name: "sales" }],
    });
  });

  it("rewrites the trigger span on dataset selection and reports the caret", async () => {
    const view = setup();
    await open(view);
    act(() => view.result.current.handleChange("@sa", 3));
    const dataset = (
      view.result.current.state.status === "open"
        ? view.result.current.state.rows.find((row) => row.kind === "dataset")
        : undefined
    )!;
    act(() => view.result.current.select(dataset, "@sa", 3));
    expect(view.setValue).toHaveBeenCalledWith("@sales ");
    expect(view.result.current.caret).toBe(7);
    expect(view.result.current.state.status).toBe("closed");
  });

  it("inserts a quoted relative path on file selection", async () => {
    vi.mocked(searchWorkspaceReferences).mockResolvedValue([
      { path: "docs/My Notes.md", name: "My Notes.md", is_dir: false },
    ]);
    const view = setup();
    await open(view);
    await waitFor(() =>
      expect(
        view.result.current.state.status === "open" &&
        view.result.current.state.rows.some((row) => row.kind === "file"),
      ).toBe(true),
    );
    act(() => view.result.current.handleChange("@do", 3));
    const file = (
      view.result.current.state.status === "open"
        ? view.result.current.state.rows.find((row) => row.kind === "file")
        : undefined
    )!;
    act(() => view.result.current.select(file, "@do", 3));
    expect(view.setValue).toHaveBeenCalledWith("@\"docs/My Notes.md\" ");
    expect(view.result.current.caret).toBe(20);
  });

  it("reopens with the token's text as the query when its separator is deleted", async () => {
    vi.mocked(searchWorkspaceReferences).mockImplementation(
      async (_root, query) =>
        query === "dir/"
          ? [{ path: "dir/child.md", name: "child.md", is_dir: false }]
          : [{ path: "dir", name: "dir", is_dir: true }],
    );
    const view = setup();
    await open(view);
    await waitFor(() =>
      expect(rowsOf(view).some((row) => row.kind === "file" && row.is_dir)).toBe(
        true,
      ),
    );
    const dir = rowsOf(view).find(
      (row) => row.kind === "file" && row.is_dir,
    )!;

    // The pick closes the panel with a trailing separator (ADR-0160 D6).
    act(() => view.result.current.select(dir, "@", 1));
    expect(view.setValue).toHaveBeenCalledWith("@dir/ ");
    expect(view.result.current.state.status).toBe("closed");

    // Deleting that separator reopens the picker on the token's text.
    act(() => view.result.current.handleChange("@dir/", 5));
    await waitFor(() =>
      expect(searchWorkspaceReferences).toHaveBeenCalledWith("/ws", "dir/", 50),
    );
    await waitFor(() =>
      expect(
        rowsOf(view).some(
          (row) => row.kind === "file" && row.path === "dir/child.md",
        ),
      ).toBe(true),
    );

    // The drill continues into a normal file pick.
    const child = rowsOf(view).find(
      (row) => row.kind === "file" && row.path === "dir/child.md",
    )!;
    act(() => view.result.current.select(child, "@dir/", 5));
    expect(view.setValue).toHaveBeenLastCalledWith("@dir/child.md ");
  });

  it("reopens a quoted directory with the bare path as the search needle", async () => {
    vi.mocked(searchWorkspaceReferences).mockImplementation(
      async (_root, query) =>
        query === "my dir/"
          ? [{ path: "my dir/child.md", name: "child.md", is_dir: false }]
          : [{ path: "my dir", name: "my dir", is_dir: true }],
    );
    const view = setup();
    await open(view);
    await waitFor(() =>
      expect(rowsOf(view).some((row) => row.kind === "file" && row.is_dir)).toBe(
        true,
      ),
    );
    const dir = rowsOf(view).find(
      (row) => row.kind === "file" && row.is_dir,
    )!;

    // The pick quotes the whitespace path and closes with a separator.
    act(() => view.result.current.select(dir, "@", 1));
    expect(view.setValue).toHaveBeenCalledWith("@\"my dir/\" ");
    expect(view.result.current.state.status).toBe("closed");

    // Deleting that separator reopens on the quoted token; both the search
    // and the filter carry the bare path (ADR-0160 D6 quote boundary).
    act(() => view.result.current.handleChange("@\"my dir/\"", 10));
    await waitFor(() =>
      expect(searchWorkspaceReferences).toHaveBeenCalledWith(
        "/ws",
        "my dir/",
        50,
      ),
    );
    await waitFor(() =>
      expect(
        rowsOf(view).some(
          (row) => row.kind === "file" && row.path === "my dir/child.md",
        ),
      ).toBe(true),
    );

    // The drill continues into a quoted file pick through the same span.
    const child = rowsOf(view).find(
      (row) => row.kind === "file" && row.path === "my dir/child.md",
    )!;
    act(() => view.result.current.select(child, "@\"my dir/\"", 10));
    expect(view.setValue).toHaveBeenLastCalledWith("@\"my dir/child.md\" ");
  });

  it("drops a stale file reply when a newer query lands", async () => {
    let resolveFirst!: (rows: WorkspaceReferenceRow[]) => void;
    let resolveSecond!: (rows: WorkspaceReferenceRow[]) => void;
    vi.mocked(searchWorkspaceReferences)
      .mockReturnValueOnce(
        new Promise<WorkspaceReferenceRow[]>((res) => {
          resolveFirst = res;
        }),
      )
      .mockReturnValueOnce(
        new Promise<WorkspaceReferenceRow[]>((res) => {
          resolveSecond = res;
        }),
      );
    const view = setup();
    act(() => view.result.current.handleChange("@", 1));
    act(() => view.result.current.handleChange("@ma", 3));
    await waitFor(() =>
      expect(searchWorkspaceReferences).toHaveBeenCalledTimes(2),
    );

    await act(async () => resolveSecond([{ path: "new/main.ts", name: "main.ts", is_dir: false }]));
    await waitFor(() =>
      expect(
        view.result.current.state.status === "open" &&
        view.result.current.state.rows.some(
          (row) => row.kind === "file" && row.path === "new/main.ts",
        ),
      ).toBe(true),
    );

    await act(async () => resolveFirst([{ path: "old/main.ts", name: "main.ts", is_dir: false }]));
    const rows =
      view.result.current.state.status === "open"
        ? view.result.current.state.rows
        : [];
    expect(rows.some((row) => row.kind === "file" && row.path === "old/main.ts")).toBe(false);
  });

  it("closes when the read fails", async () => {
    let reject!: (reason: unknown) => void;
    vi.mocked(listMentionDatasets).mockReturnValueOnce(
      new Promise<never>((_, rej) => {
        reject = rej;
      }),
    );
    const view = setup();
    act(() => view.result.current.handleChange("@", 1));
    await waitFor(() =>
      expect(
        view.result.current.state.status === "open" &&
        view.result.current.state.loading,
      ).toBe(true),
    );
    await act(async () => {
      reject(new Error("ipc down"));
    });
    await waitFor(() =>
      expect(view.result.current.state.status).toBe("closed"),
    );
  });

  it("closes when the file search fails", async () => {
    vi.mocked(searchWorkspaceReferences).mockRejectedValueOnce(
      new Error("ipc down"),
    );
    const view = setup();
    act(() => view.result.current.handleChange("@", 1));
    await waitFor(() =>
      expect(view.result.current.state.status).toBe("closed"),
    );
  });

  it("closes once both sources settle with no match for the query", async () => {
    vi.mocked(searchWorkspaceReferences).mockResolvedValue([]);
    const view = setup();
    await open(view);
    act(() => view.result.current.handleChange("@zzz", 4));
    await waitFor(() =>
      expect(view.result.current.state.status).toBe("closed"),
    );
  });

  it("drops an in-flight reply when the source goes null mid-read", async () => {
    let resolve!: (rows: MentionDatasetRow[]) => void;
    vi.mocked(listMentionDatasets).mockReturnValueOnce(
      new Promise<MentionDatasetRow[]>((res) => {
        resolve = res;
      }),
    );
    const setValue = vi.fn();
    let source: MentionSource = {
      kind: "session",
      sessionId: "s1",
      workspaceRoot: "/ws",
    };
    const view = renderHook(() => useMentionPicker({ source, setValue }));
    act(() => view.result.current.handleChange("@", 1));
    source = null;
    act(() => view.rerender());
    // The panel dies with its source, before the reply lands: typing on a
    // null source reaches no close path, so a surviving panel would freeze.
    expect(view.result.current.state.status).toBe("closed");
    await act(async () => {
      resolve(ROWS);
    });
    expect(view.result.current.state.status).toBe("closed");
  });

  it("refetches and drops old rows when the source switches mid-open", async () => {
    vi.mocked(searchWorkspaceReferences).mockResolvedValueOnce([
      { path: "ws1/only.txt", name: "only.txt", is_dir: false },
    ]);
    const setValue = vi.fn();
    let source: MentionSource = {
      kind: "session",
      sessionId: "s1",
      workspaceRoot: "/ws1",
    };
    const view = renderHook(() => useMentionPicker({ source, setValue }));
    act(() => view.result.current.handleChange("@", 1));
    await waitFor(() =>
      expect(view.result.current.state).toMatchObject({
        status: "open",
        rows: [
          { kind: "dataset", reference_name: "sales" },
          { kind: "file", path: "ws1/only.txt" },
        ],
      }),
    );
    source = { kind: "session", sessionId: "s2", workspaceRoot: "/ws2" };
    act(() => view.rerender());
    // The switch refetches both sources against the new session and root.
    await waitFor(() => {
      expect(listMentionDatasets).toHaveBeenCalledWith("s2");
      expect(searchWorkspaceReferences).toHaveBeenCalledWith("/ws2", "", 50);
    });
    const rows =
      view.result.current.state.status === "open"
        ? view.result.current.state.rows
        : [];
    expect(
      rows.some((row) => row.kind === "file" && row.path === "ws1/only.txt"),
    ).toBe(false);
  });

  it("maps the cold-start workspace manifest to shared rows", async () => {
    vi.mocked(listWorkspaceDatasets).mockResolvedValue([
      {
        reference_name: "people",
        display_name: "People",
        fingerprint: "f",
        size_bytes: 0,
        columns: [],
        row_count: 1,
        sample: [],
        privacy: { send_samples: true, type_only_columns: [] },
        source_path: "/src/people.csv",
        file_missing: true,
      },
    ]);
    const view = setup({ kind: "workspace", workspace: "/ws" });
    await open(view);
    expect(listWorkspaceDatasets).toHaveBeenCalledWith("/ws");
    expect(searchWorkspaceReferences).toHaveBeenCalledWith("/ws", "", 50);
    expect(view.result.current.state).toMatchObject({
      status: "open",
      rows: [
        {
          kind: "dataset",
          reference_name: "people",
          display_name: "People",
          provenance: "shared",
          file_missing: true,
        },
      ],
    });
  });
});
