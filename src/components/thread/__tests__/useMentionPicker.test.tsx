import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { KeyboardEvent } from "react";

import { listMentionDatasets, listWorkspaceDatasets } from "../../../api";
import type { MentionDatasetRow } from "../../../types/dataset";
import { useMentionPicker, type MentionSource } from "../useMentionPicker";

// The hook stands alone here (the bar's integration tests cover the composed
// keyboard flow): the read-once-per-open contract, the null-source off
// switch, selection's free-text rewrite + caret, and failure closing.
vi.mock("../../../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../api")>();
  return {
    ...actual,
    listMentionDatasets: vi.fn(),
    listWorkspaceDatasets: vi.fn(),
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

function setup(source: MentionSource = { kind: "session", sessionId: "s1" }) {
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

describe("useMentionPicker", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(listMentionDatasets).mockResolvedValue(ROWS);
  });

  it("reads the session list once per open and closes on Esc", async () => {
    const view = setup();
    await open(view);
    expect(listMentionDatasets).toHaveBeenCalledTimes(1);
    expect(listMentionDatasets).toHaveBeenCalledWith("s1");

    // Query edits never refetch.
    act(() => view.result.current.handleChange("@sa", 3));
    expect(listMentionDatasets).toHaveBeenCalledTimes(1);

    act(() => {
      view.result.current.handleKeyDown(key("Escape"));
    });
    expect(view.result.current.state.status).toBe("closed");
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
  });

  it("rewrites the trigger span on selection and reports the caret", async () => {
    const view = setup();
    await open(view);
    act(() => view.result.current.handleChange("@sa", 3));
    act(() => view.result.current.select(ROWS[0], "@sa", 3));
    expect(view.setValue).toHaveBeenCalledWith("@sales");
    expect(view.result.current.caret).toBe(6);
    expect(view.result.current.state.status).toBe("closed");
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

  it("drops an in-flight reply when the source goes null mid-read", async () => {
    let resolve!: (rows: MentionDatasetRow[]) => void;
    vi.mocked(listMentionDatasets).mockReturnValueOnce(
      new Promise<MentionDatasetRow[]>((res) => {
        resolve = res;
      }),
    );
    const setValue = vi.fn();
    let source: MentionSource = { kind: "session", sessionId: "s1" };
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
    expect(view.result.current.state).toMatchObject({
      status: "open",
      rows: [
        {
          reference_name: "people",
          display_name: "People",
          provenance: "shared",
          file_missing: true,
        },
      ],
    });
  });
});
