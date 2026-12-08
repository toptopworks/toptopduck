import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { IntlProvider } from "react-intl";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactElement, ReactNode } from "react";

import { catalogFor } from "../../../i18n";
import {
  listMentionDatasets,
  listSkills,
  listWorkspaceDatasets,
  searchWorkspaceReferences,
} from "../../../api";
import { ComposerSkillChips } from "../ComposerSkillChips";
import { QuestionBar } from "../QuestionBar";
import { skillEntry } from "../../../test-fixtures";
import type { MentionDatasetRow } from "../../../types/dataset";

// QuestionBar routes all of its chrome (placeholder / aria-label / button
// labels / phase feedback) through react-intl (ADR-0052), so its tests render
// inside a zh-CN IntlProvider. useIntl() runs unconditionally at the top of
// QuestionBar, so the provider must wrap it. The skill picker (ADR-0112)
// rides useQuery, so every render also needs a QueryClientProvider.
function renderQuestionBar(ui: ReactElement) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <IntlProvider locale="zh-CN" messages={catalogFor("zh-CN")}>
        {ui}
      </IntlProvider>
    </QueryClientProvider>,
  );
}

vi.mock("../../../api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../api")>();
  return {
    ...actual,
    listSkills: vi.fn(),
    listMentionDatasets: vi.fn(),
    listWorkspaceDatasets: vi.fn(),
    searchWorkspaceReferences: vi.fn(),
  };
});

/** Render the bar with the skill picker channel on -- the single
 *  boilerplate point for the picker props (issue #718), including the
 *  required chips bundle (its stub absorbs what the scenario doesn't
 *  exercise). */
function renderPicker(
  onPick: (name: string) => void,
  opts: {
    onSubmit?: (question: string) => void;
    chips?: ReactNode;
    onChipBackspace?: () => void;
  } = {},
) {
  return renderQuestionBar(
    <QuestionBar
      onSubmit={opts.onSubmit ?? (() => {})}
      onCancel={() => {}}
      loading={false}
      skillPicker={{
        onPick,
        chips: {
          node: opts.chips,
          onBackspace: opts.onChipBackspace ?? (() => {}),
        },
      }}
    />,
  );
}

describe("QuestionBar (issue #28 single in-flight + cancel)", () => {
  it("submits the trimmed question and disables submit on empty", () => {
    const onSubmit = vi.fn();
    renderQuestionBar(<QuestionBar onSubmit={onSubmit} onCancel={() => {}} loading={false} />);
    fireEvent.change(screen.getByLabelText("提问"), { target: { value: "  几行  " } });
    fireEvent.click(screen.getByRole("button", { name: "提问" }));
    expect(onSubmit).toHaveBeenCalledWith("几行");
    // The submit button is the sole action when idle (no 停止 button rendered).
    expect(screen.queryByRole("button", { name: "停止" })).not.toBeInTheDocument();
  });

  it("disables the input and shows 停止 instead of 提问 while loading (ADR-0021)", () => {
    // Single in-flight: while a turn runs the input is disabled and the only
    // action is cancel -- the user cannot start a second concurrent turn.
    const onCancel = vi.fn();
    renderQuestionBar(<QuestionBar onSubmit={() => {}} onCancel={onCancel} loading={true} />);
    expect(screen.getByLabelText("提问")).toBeDisabled();
    // Submit is replaced by the stop button; clicking it fires cancel.
    expect(screen.queryByRole("button", { name: "提问" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "停止" }));
    expect(onCancel).toHaveBeenCalledOnce();
  });

  it("does not submit when the value is blank", () => {
    const onSubmit = vi.fn();
    renderQuestionBar(<QuestionBar onSubmit={onSubmit} onCancel={() => {}} loading={false} />);
    // The submit button is disabled for a blank question, so a form submit (e.g.
    // via Enter on an empty input) cannot fire a turn.
    expect(screen.getByRole("button", { name: "提问" })).toBeDisabled();
    fireEvent.submit(screen.getByRole("textbox", { name: "提问" }));
    expect(onSubmit).not.toHaveBeenCalled();
  });
});

describe("QuestionBar keyboard submit (Enter / Shift+Enter / IME)", () => {
  it("submits on Enter with a non-empty value and prevents the newline", () => {
    const onSubmit = vi.fn();
    renderQuestionBar(<QuestionBar onSubmit={onSubmit} onCancel={() => {}} loading={false} />);
    const textarea = screen.getByRole("textbox", { name: "提问" });
    fireEvent.change(textarea, { target: { value: "几行" } });
    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: false });
    // onSubmit firing proves preventDefault ran (it is called before submit()
    // inside the same guard block; without it the form would also fire submit).
    expect(onSubmit).toHaveBeenCalledOnce();
    expect(onSubmit).toHaveBeenCalledWith("几行");
  });

  it("does not submit on Shift+Enter (newline insertion)", () => {
    const onSubmit = vi.fn();
    renderQuestionBar(<QuestionBar onSubmit={onSubmit} onCancel={() => {}} loading={false} />);
    const textarea = screen.getByRole("textbox", { name: "提问" });
    fireEvent.change(textarea, { target: { value: "几行" } });
    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: true });
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("does not submit on Enter while the value is blank", () => {
    const onSubmit = vi.fn();
    renderQuestionBar(<QuestionBar onSubmit={onSubmit} onCancel={() => {}} loading={false} />);
    const textarea = screen.getByRole("textbox", { name: "提问" });
    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: false });
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("does not submit on Enter during IME composition (isComposing)", () => {
    const onSubmit = vi.fn();
    renderQuestionBar(<QuestionBar onSubmit={onSubmit} onCancel={() => {}} loading={false} />);
    const textarea = screen.getByRole("textbox", { name: "提问" });
    fireEvent.change(textarea, { target: { value: "zong" } });
    // CJK IME: Enter confirms the composition -- isComposing is true on
    // this keydown, so the guard must bail out without submitting.
    fireEvent.keyDown(textarea, { key: "Enter", shiftKey: false, isComposing: true });
    expect(onSubmit).not.toHaveBeenCalled();
  });
});

describe("QuestionBar queued posture (#1500)", () => {
  it("disables the input and shows the queued copy while a question waits behind a batch", () => {
    const onSubmit = vi.fn();
    renderQuestionBar(
      <QuestionBar onSubmit={onSubmit} onCancel={() => {}} loading={false} queued={true} />,
    );
    // The queued posture is a NEW axis -- the turn-domain loading stays
    // false, so the submit button still renders (not the stop button), but
    // the input is disabled and the status slot carries the queued copy.
    expect(screen.getByLabelText("提问")).toBeDisabled();
    expect(screen.getByRole("status")).toHaveTextContent("已排队，当前任务完成后自动发送…");
    expect(screen.queryByRole("button", { name: "停止" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "提问" })).toBeDisabled();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("does not submit a prefilled draft while queued (belt-and-suspenders)", () => {
    // The input is disabled while queued, so a typed path cannot reach the
    // guard; the form-submit event is the bypass the guard exists for -- a
    // controlled draft must not submit out from under the queued posture.
    const onSubmit = vi.fn();
    renderQuestionBar(
      <QuestionBar
        onSubmit={onSubmit}
        onCancel={() => {}}
        loading={false}
        queued={true}
        draft="排队期间预填"
        setDraft={() => {}}
      />,
    );
    fireEvent.submit(screen.getByRole("textbox", { name: "提问" }));
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("keeps the plain posture when queued is absent or false", () => {
    const onSubmit = vi.fn();
    renderQuestionBar(
      <QuestionBar onSubmit={onSubmit} onCancel={() => {}} loading={false} queued={false} />,
    );
    expect(screen.getByLabelText("提问")).toBeEnabled();
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });
});

describe("QuestionBar controlled draft mode (ADR-0092)", () => {
  it("renders the controlled draft and routes edits to setDraft", () => {
    const setDraft = vi.fn();
    renderQuestionBar(
      <QuestionBar
        onSubmit={() => {}}
        onCancel={() => {}}
        loading={false}
        draft="prefilled"
        setDraft={setDraft}
      />,
    );
    const textarea = screen.getByLabelText("提问");
    // The controlled value renders instead of the local fallback.
    expect(textarea).toHaveValue("prefilled");
    // Typing calls the controlled setter, not a local one.
    fireEvent.change(textarea, { target: { value: "edited" } });
    expect(setDraft).toHaveBeenCalledWith("edited");
  });
});

describe("QuestionBar pre-activation chips (ADR-0112, issue #716)", () => {
  it("seats the chips inline in the input area, sharing the textarea's row", () => {
    renderPicker(() => {}, { chips: <ComposerSkillChips names={["charting"]} /> });
    // The chip list is display:contents inside the input-area row: it shares
    // its flex-wrap container with the textarea (a header chip row would
    // fail this), so the chips wrap inline and the caret seats right after
    // the last one.
    const textarea = screen.getByLabelText("提问");
    expect(
      screen.getByRole("list", { name: "技能" }).parentElement,
    ).toBe(textarea.parentElement);
    expect(screen.getByRole("listitem")).toHaveTextContent("charting");
  });

  it("Backspace at the draft start withdraws the last chip like a text char", () => {
    const onChipBackspace = vi.fn();
    renderPicker(() => {}, {
      chips: <ComposerSkillChips names={["charting"]} />,
      onChipBackspace,
    });
    // Empty draft: the caret sits at 0, so Backspace deletes the last chip.
    fireEvent.keyDown(screen.getByLabelText("提问"), { key: "Backspace" });
    expect(onChipBackspace).toHaveBeenCalledOnce();
  });

  it("Backspace inside the draft deletes text, not chips", () => {
    const onChipBackspace = vi.fn();
    renderPicker(() => {}, { onChipBackspace });
    const textarea = screen.getByLabelText("提问");
    fireEvent.change(textarea, { target: { value: "hi", selectionStart: 2 } });
    fireEvent.keyDown(textarea, { key: "Backspace" });
    expect(onChipBackspace).not.toHaveBeenCalled();
  });

  it("Backspace with a selection deletes the selection, not chips", () => {
    const onChipBackspace = vi.fn();
    renderPicker(() => {}, { onChipBackspace });
    const textarea = screen.getByLabelText("提问");
    fireEvent.change(textarea, {
      target: { value: "hi", selectionStart: 0, selectionEnd: 2 },
    });
    fireEvent.keyDown(textarea, { key: "Backspace" });
    expect(onChipBackspace).not.toHaveBeenCalled();
  });
});

describe("QuestionBar skill picker (ADR-0112, issue #716)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(listSkills).mockResolvedValue({
      skills: [skillEntry("charting"), skillEntry("data-cleaning")],
      ignored: [],
      root_error: null,
    });
  });

  /** Type into the (uncontrolled) textarea; selectionStart defaults to the
   *  typed value's length, mirroring real caret placement. */
  function type(text: string) {
    const textarea = screen.getByLabelText<HTMLTextAreaElement>("提问");
    fireEvent.change(textarea, {
      target: { value: text, selectionStart: text.length },
    });
    return textarea;
  }

  function key(textarea: HTMLElement, k: string) {
    fireEvent.keyDown(textarea, { key: k });
  }

  it("opens the grouped panel on a line-start / and filters as the query types", async () => {
    const onPick = vi.fn();
    renderPicker(onPick);
    type("/");
    await screen.findAllByRole("option");
    // "/" is the global panel: the group header renders above the list.
    expect(screen.getByText("技能")).toBeInTheDocument();
    expect(screen.getAllByRole("option")).toHaveLength(2);
    type("/cle");
    expect(screen.getAllByRole("option")).toHaveLength(1);
    expect(screen.getByRole("option")).toHaveTextContent("data-cleaning");
  });

  it("opens the flat skills-direct panel on $ (no group header)", async () => {
    renderPicker(() => {});
    type("$");
    await screen.findAllByRole("option");
    expect(screen.queryByText("技能")).not.toBeInTheDocument();
    expect(screen.getAllByRole("option")).toHaveLength(2);
  });

  it("does not open on a mid-line trigger char", () => {
    renderPicker(() => {});
    type("hi /");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });

  it("Enter selects the highlighted row: consumes the span, reports the pick, never submits", async () => {
    const onSubmit = vi.fn();
    const onPick = vi.fn();
    renderPicker(onPick, { onSubmit });
    const textarea = type("/");
    await screen.findAllByRole("option");
    // ↓ moves to the second row (clamped movement), Enter picks it.
    key(textarea, "ArrowDown");
    key(textarea, "Enter");
    expect(onPick).toHaveBeenCalledExactlyOnceWith("data-cleaning");
    expect(onSubmit).not.toHaveBeenCalled();
    // The trigger char + query left the draft with the selection.
    expect(textarea).toHaveValue("");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });

  it("↑ clamps at the top (never wraps)", async () => {
    const onPick = vi.fn();
    renderPicker(onPick);
    const textarea = type("/");
    await screen.findAllByRole("option");
    key(textarea, "ArrowUp");
    key(textarea, "Enter");
    expect(onPick).toHaveBeenCalledWith("charting");
  });

  it("Esc closes the panel, keeps the trigger + query as plain text; Enter then submits it", async () => {
    const onSubmit = vi.fn();
    const onPick = vi.fn();
    renderPicker(onPick, { onSubmit });
    // The trigger opens the panel as its own keystroke; the query then types
    // into the open panel's filter.
    const textarea = type("/");
    await screen.findAllByRole("option");
    type("/ch");
    key(textarea, "Escape");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
    expect(textarea).toHaveValue("/ch");
    expect(onPick).not.toHaveBeenCalled();
    // After Esc the bar is a plain composer again: Enter submits the text.
    key(textarea, "Enter");
    expect(onSubmit).toHaveBeenCalledWith("/ch");
  });

  it("a submit while the panel is open closes it and submits the span as plain text (issue #718)", async () => {
    // The submit button click is the explicit turn boundary: the panel
    // closes FIRST and the trigger char + query ride along as plain text --
    // the same semantics Esc established, pinned here on the click path the
    // Esc test only covers indirectly.
    const onSubmit = vi.fn();
    renderPicker(() => {}, { onSubmit });
    const textarea = type("/");
    await screen.findAllByRole("option");
    type("/ch");
    fireEvent.click(screen.getByRole("button", { name: "提问" }));
    expect(onSubmit).toHaveBeenCalledWith("/ch");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
    expect(textarea).toHaveValue("/ch");
  });

  it("Enter is a no-op on the no-match face (no pick, no submit)", async () => {
    const onSubmit = vi.fn();
    const onPick = vi.fn();
    renderPicker(onPick, { onSubmit });
    const textarea = type("/");
    await screen.findAllByRole("option");
    type("/zzz");
    await screen.findByText("没有匹配的技能。");
    // The null-highlight derivation (issue #718): an open panel over an
    // empty filtered list names NO active option -- the sentinel itself
    // guards aria-activedescendant -- and the arrow keys are consumed
    // no-ops (nothing to move; the clamp's precondition is a non-empty
    // list). This is the component-level pin of the retired "empty list
    // pins 0" clamp contract.
    expect(textarea).not.toHaveAttribute("aria-activedescendant");
    key(textarea, "ArrowDown");
    key(textarea, "ArrowUp");
    expect(textarea).not.toHaveAttribute("aria-activedescendant");
    key(textarea, "Enter");
    expect(onPick).not.toHaveBeenCalled();
    expect(onSubmit).not.toHaveBeenCalled();
    expect(textarea).toHaveValue("/zzz");
    // Recovery: shrinking the query back to a match must land on a legal
    // row -- the empty-face arrows above must also leave the STORED
    // highlight untouched (an unguarded run would corrode it negative and
    // this assert would name a dangling option id).
    type("/ch");
    await screen.findAllByRole("option");
    expect(textarea).toHaveAttribute(
      "aria-activedescendant",
      "question-bar-skill-picker-option-0",
    );
  });

  it("re-opens for a repeated selection after one closes", async () => {
    const onPick = vi.fn();
    renderPicker(onPick);
    const textarea = type("/");
    await screen.findAllByRole("option");
    key(textarea, "Enter");
    expect(onPick).toHaveBeenCalledWith("charting");
    type("/");
    await screen.findAllByRole("option");
    key(textarea, "Enter");
    expect(onPick).toHaveBeenCalledTimes(2);
  });

  it("lists only ENABLED skills (ADR-0119 Decision 5)", async () => {
    // The enablement axis now gates the picker itself: a disabled skill
    // cannot be invoked, so its row would promise a staging the submit
    // silently drops -- it never lists.
    vi.mocked(listSkills).mockResolvedValue({
      skills: [
        skillEntry("charting"),
        { ...skillEntry("ghosted"), enabled: false },
      ],
      ignored: [],
      root_error: null,
    });
    const onPick = vi.fn();
    renderPicker(onPick);
    type("/");
    const rows = await screen.findAllByRole("option");
    expect(rows).toHaveLength(1);
    expect(rows[0]).toHaveTextContent("charting");
    expect(rows[0]).not.toHaveTextContent("ghosted");
  });

  it("renders the empty face when the registry is non-empty but everything is disabled (review F, #991)", async () => {
    // The enablement axis collapsing to zero enabled skills is the same
    // boundary as an empty registry: totalSkills counts the enabled set,
    // so the "No skills" empty face renders (never a bare panel, never
    // the no-matches face -- nothing was filtered out by a query).
    vi.mocked(listSkills).mockResolvedValue({
      skills: [
        { ...skillEntry("charting"), enabled: false },
        { ...skillEntry("ghosted"), enabled: false },
      ],
      ignored: [],
      root_error: null,
    });
    renderPicker(() => {});
    type("/");
    await screen.findByText("暂无技能");
    expect(screen.queryByRole("option")).not.toBeInTheDocument();
  });

  it("keeps rows whose description matches and highlights the hit", async () => {
    // Neither name contains "skill"; both descriptions do ("… skill"), so a
    // description-only query keeps both rows -- and the hit renders as its
    // own foreground span inside the muted description.
    renderPicker(() => {});
    type("/");
    type("/skill");
    const rows = await screen.findAllByRole("option");
    expect(rows).toHaveLength(2);
    expect(within(rows[0]).getByText("skill")).toBeInTheDocument();
    expect(within(rows[1]).getByText("skill")).toBeInTheDocument();
  });

  it("blur closes the panel, keeping the span as plain text", async () => {
    renderPicker(() => {});
    const textarea = type("/");
    await screen.findAllByRole("option");
    // Blur closes without touching the draft; a re-focus does not reopen --
    // the span is plain text until a fresh trigger char opens the panel.
    fireEvent.blur(textarea);
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
    expect(textarea).toHaveValue("/");
    fireEvent.focus(textarea);
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });

  it("shows a provenance badge on every row (personal vs built-in)", async () => {
    vi.mocked(listSkills).mockResolvedValue({
      skills: [
        skillEntry("charting"),
        skillEntry("data-cleaning", { acquired: "builtin" }),
      ],
      ignored: [],
      root_error: null,
    });
    renderPicker(() => {});
    type("/");
    const rows = await screen.findAllByRole("option");
    expect(within(rows[0]).getByText("个人")).toBeInTheDocument();
    expect(within(rows[1]).getByText("系统")).toBeInTheDocument();
  });

  it("renders the empty-registry face and Enter stays a no-op", async () => {
    vi.mocked(listSkills).mockResolvedValue({
      skills: [],
      ignored: [],
      root_error: null,
    });
    const onPick = vi.fn();
    const onSubmit = vi.fn();
    renderPicker(onPick, { onSubmit });
    const textarea = type("/");
    await screen.findByText("暂无技能");
    key(textarea, "Enter");
    expect(onPick).not.toHaveBeenCalled();
    // Enter on the empty face neither picks nor submits -- the draft keeps
    // the trigger span.
    expect(onSubmit).not.toHaveBeenCalled();
    expect(textarea).toHaveValue("/");
  });

  it("closes without picking when the caret moved past the span (no change event)", async () => {
    // "hello" + Home + "/" + "c" opens the panel (trigger 0, query "c",
    // span [0, 2)); clicking at the END of "/chello" moves the caret to 7
    // with NO change event -- the stored span stays [0, 2), and the removal
    // the old code bounded by the live caret would eat "hello" with it.
    const onPick = vi.fn();
    renderPicker(onPick);
    const textarea = screen.getByLabelText<HTMLTextAreaElement>("提问");
    fireEvent.change(textarea, {
      target: { value: "/hello", selectionStart: 1 },
    });
    fireEvent.change(textarea, {
      target: { value: "/chello", selectionStart: 2 },
    });
    await screen.findAllByRole("option");
    textarea.setSelectionRange(7, 7);
    key(textarea, "Enter");
    expect(onPick).not.toHaveBeenCalled();
    expect(textarea).toHaveValue("/chello");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });

  it("closes without picking when the caret moved before the trigger (no change event)", async () => {
    // "hi\n/cha" with the panel open on the second line's "/" (trigger 3,
    // query "cha"); a click inside "hi" moves the caret to 1 with no change
    // event -- the old removal bounded by that caret would duplicate "hi\n".
    const onPick = vi.fn();
    renderPicker(onPick);
    const textarea = screen.getByLabelText<HTMLTextAreaElement>("提问");
    fireEvent.change(textarea, {
      target: { value: "hi\n/", selectionStart: 4 },
    });
    fireEvent.change(textarea, {
      target: { value: "hi\n/cha", selectionStart: 7 },
    });
    await screen.findAllByRole("option");
    textarea.setSelectionRange(1, 1);
    key(textarea, "Enter");
    expect(onPick).not.toHaveBeenCalled();
    expect(textarea).toHaveValue("hi\n/cha");
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });

  it("an open panel suppresses the chip Backspace withdrawal at caret 0", async () => {
    // Caret 0 while the panel is open is outside the span -- the pick flow
    // owns the keys, and the chips only withdraw once the panel is closed.
    const onChipBackspace = vi.fn();
    renderPicker(() => {}, { onChipBackspace });
    const textarea = type("/");
    await screen.findByRole("listbox");
    textarea.setSelectionRange(0, 0);
    key(textarea, "Backspace");
    expect(onChipBackspace).not.toHaveBeenCalled();
    key(textarea, "Escape");
    key(textarea, "Backspace");
    expect(onChipBackspace).toHaveBeenCalledTimes(1);
  });

  it("carries the combobox semantics on the textarea while the panel is open", async () => {
    renderPicker(() => {});
    const textarea = screen.getByLabelText("提问");
    // Closed: a plain textbox, no role override.
    expect(textarea).not.toHaveAttribute("role");
    type("/");
    await screen.findAllByRole("option");
    // Open: the ARIA combobox pattern -- focus stays in the textarea, so
    // the active-option hand-off rides aria-activedescendant HERE (AT
    // tracks only the focused element's), never on the listbox.
    expect(textarea).toHaveAttribute("role", "combobox");
    expect(textarea).toHaveAttribute("aria-expanded", "true");
    expect(textarea).toHaveAttribute("aria-controls", "question-bar-skill-picker");
    expect(textarea).toHaveAttribute("aria-haspopup", "listbox");
    expect(textarea).toHaveAttribute("aria-autocomplete", "list");
    expect(textarea).toHaveAttribute(
      "aria-activedescendant",
      "question-bar-skill-picker-option-0",
    );
    expect(screen.getByRole("listbox")).not.toHaveAttribute(
      "aria-activedescendant",
    );
    key(textarea, "ArrowDown");
    expect(textarea).toHaveAttribute(
      "aria-activedescendant",
      "question-bar-skill-picker-option-1",
    );
    // Bottom clamp: the second ArrowDown on a two-row list stays on the
    // last row (never wrapping).
    key(textarea, "ArrowDown");
    expect(textarea).toHaveAttribute(
      "aria-activedescendant",
      "question-bar-skill-picker-option-1",
    );
  });

  it("renders the listing error row instead of the empty face when the fetch fails", async () => {
    vi.mocked(listSkills).mockRejectedValue(new Error("ipc down"));
    renderPicker(() => {});
    type("/");
    // A failed fetch is a fault, not an empty registry: the error row
    // replaces the "No skills" face.
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    expect(screen.queryByText("暂无技能")).not.toBeInTheDocument();
  });
});

describe("QuestionBar quote materialization (#1573)", () => {
  function renderWithQuotes(
    onSubmit: (question: string) => void,
    quotes: readonly string[],
    opts: { draft?: string } = {},
  ) {
    return renderQuestionBar(
      <QuestionBar
        onSubmit={onSubmit}
        onCancel={() => {}}
        loading={false}
        draft={opts.draft ?? ""}
        setDraft={() => {}}
        skillPicker={{
          onPick: () => {},
          chips: { node: null, onBackspace: () => {} },
        }}
        quoteChips={{ node: null, quotes }}
      />,
    );
  }

  it("prepends the staged quotes as blockquotes before the draft at submit", () => {
    const onSubmit = vi.fn();
    renderWithQuotes(onSubmit, ["第一条引用"], { draft: "帮我分析" });
    fireEvent.change(screen.getByLabelText("提问"), {
      target: { value: "帮我分析" },
    });
    fireEvent.click(screen.getByRole("button", { name: "提问" }));
    expect(onSubmit).toHaveBeenCalledWith("> 第一条引用\n\n帮我分析");
  });

  it("serializes multi-line and multiple quotes with per-line prefixes", () => {
    const onSubmit = vi.fn();
    renderWithQuotes(onSubmit, ["甲一\r\n甲二", "乙"], { draft: "问题" });
    fireEvent.change(screen.getByLabelText("提问"), {
      target: { value: "问题" },
    });
    fireEvent.click(screen.getByRole("button", { name: "提问" }));
    expect(onSubmit).toHaveBeenCalledWith("> 甲一\n> 甲二\n\n> 乙\n\n问题");
  });

  it("submits the quotes alone when the draft is empty", () => {
    const onSubmit = vi.fn();
    renderWithQuotes(onSubmit, ["只有引用"], { draft: "" });
    const submit = screen.getByRole("button", { name: "提问" });
    expect(submit).toBeEnabled();
    fireEvent.click(submit);
    expect(onSubmit).toHaveBeenCalledWith("> 只有引用");
  });

  it("keeps the submit disabled with an empty draft and no quotes", () => {
    renderWithQuotes(() => {}, [], { draft: "" });
    expect(screen.getByRole("button", { name: "提问" })).toBeDisabled();
  });

  it("seats the quote chips before the skill chips in the input row", () => {
    const { container } = renderQuestionBar(
      <QuestionBar
        onSubmit={() => {}}
        onCancel={() => {}}
        loading={false}
        skillPicker={{
          onPick: () => {},
          chips: {
            node: <div data-testid="skill-slot" />,
            onBackspace: () => {},
          },
        }}
        quoteChips={{
          node: <div data-testid="quote-slot" />,
          quotes: ["q"],
        }}
      />,
    );
    const row = container.querySelector(".flex.flex-wrap.items-start") as HTMLElement;
    const children = Array.from(row.children);
    expect(children[0]).toHaveAttribute("data-testid", "quote-slot");
    expect(children[1]).toHaveAttribute("data-testid", "skill-slot");
  });
});

describe("QuestionBar data chips (ADR-0157)", () => {
  it("seats the data chips FIRST in the input row (data -> quotes -> skills)", () => {
    const { container } = renderQuestionBar(
      <QuestionBar
        onSubmit={() => {}}
        onCancel={() => {}}
        loading={false}
        skillPicker={{
          onPick: () => {},
          chips: {
            node: <div data-testid="skill-slot" />,
            onBackspace: () => {},
          },
        }}
        quoteChips={{
          node: <div data-testid="quote-slot" />,
          quotes: ["q"],
        }}
        dataChips={{ node: <div data-testid="data-slot" /> }}
      />,
    );
    const row = container.querySelector(".flex.flex-wrap.items-start") as HTMLElement;
    const children = Array.from(row.children);
    expect(children[0]).toHaveAttribute("data-testid", "data-slot");
    expect(children[1]).toHaveAttribute("data-testid", "quote-slot");
    expect(children[2]).toHaveAttribute("data-testid", "skill-slot");
  });

  it("an empty draft stays disabled with data chips staged (data never releases a bare submit)", () => {
    renderQuestionBar(
      <QuestionBar
        onSubmit={() => {}}
        onCancel={() => {}}
        loading={false}
        draft=""
        setDraft={() => {}}
        dataChips={{ node: <div data-testid="data-slot" /> }}
      />,
    );
    expect(screen.getByRole("button", { name: "提问" })).toBeDisabled();
  });

  it("a non-empty draft submits normally with data chips staged (the bar carries no data)", () => {
    const onSubmit = vi.fn();
    renderQuestionBar(
      <QuestionBar
        onSubmit={onSubmit}
        onCancel={() => {}}
        loading={false}
        draft="分析这批数据"
        setDraft={() => {}}
        dataChips={{ node: <div data-testid="data-slot" /> }}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "提问" }));
    expect(onSubmit).toHaveBeenCalledWith("分析这批数据");
  });
});

// The dataset "@" picker (ADR-0160 D3/D6): free-text insertion, token
// boundary trigger, no-match close, failure close, and mutual exclusion with
// the skill picker. The candidate read is mocked at the api module.
function mentionRow(over: Partial<MentionDatasetRow> = {}): MentionDatasetRow {
  return {
    reference_name: "sales",
    display_name: "Sales 2024",
    provenance: "uploaded",
    is_active: false,
    file_missing: false,
    ...over,
  };
}

describe("QuestionBar dataset @ picker (ADR-0160)", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(listMentionDatasets).mockResolvedValue([
      mentionRow(),
      mentionRow({ reference_name: "orders", display_name: "Orders", provenance: "shared" }),
    ]);
    vi.mocked(searchWorkspaceReferences).mockResolvedValue([]);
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
        file_missing: false,
      },
    ]);
    vi.mocked(listSkills).mockResolvedValue({
      skills: [skillEntry("charting")],
      ignored: [],
      root_error: null,
    });
  });

  function renderMention(opts: {
    onSubmit?: (question: string) => void;
    source?:
      | { kind: "session"; sessionId: string; workspaceRoot: string | null }
      | { kind: "workspace"; workspace: string }
      | null;
    withSkillPicker?: boolean;
  } = {}) {
    return renderQuestionBar(
      <QuestionBar
        onSubmit={opts.onSubmit ?? (() => {})}
        onCancel={() => {}}
        loading={false}
        mention={{
          source:
            opts.source === undefined
              ? { kind: "session", sessionId: "s1", workspaceRoot: null }
              : opts.source,
        }}
        skillPicker={
          opts.withSkillPicker
            ? {
                onPick: () => {},
                chips: { node: null, onBackspace: () => {} },
              }
            : undefined
        }
      />,
    );
  }

  /** Type through the "@": one change lands the trigger (the caret sits
   *  right after it), the next supplies the query -- the real keystroke
   *  order the trigger detector reads. */
  function typeMention(text: string) {
    const textarea = screen.getByLabelText<HTMLTextAreaElement>("提问");
    const at = text.lastIndexOf("@");
    const opened = text.slice(0, at + 1);
    fireEvent.change(textarea, {
      target: { value: opened, selectionStart: opened.length },
    });
    fireEvent.change(textarea, {
      target: { value: text, selectionStart: text.length },
    });
    return textarea;
  }

  it("opens at a token-boundary @, filters, and inserts free text on Enter", async () => {
    const onSubmit = vi.fn();
    renderMention({ onSubmit });
    const textarea = typeMention("对比 @sa");
    expect(
      await screen.findByRole("listbox", { name: "引用" }),
    ).toBeInTheDocument();
    // Combobox semantics move to the mention panel while it is open.
    expect(textarea).toHaveAttribute("role", "combobox");
    expect(textarea).toHaveAttribute(
      "aria-controls",
      "question-bar-mention-picker",
    );
    expect(await screen.findByRole("option", { name: /Sales/ })).toBeInTheDocument();
    expect(
      screen.queryByRole("option", { name: /Orders/ }),
    ).not.toBeInTheDocument();

    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() => expect(textarea).toHaveValue("对比 @sales "));
    expect(onSubmit).not.toHaveBeenCalled();
    // The caret lands right after the inserted token and its separator.
    await waitFor(() => expect(textarea.selectionStart).toBe(10));
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });

  it("reopens with the token's text as the query when its separator is deleted", async () => {
    vi.mocked(searchWorkspaceReferences).mockImplementation(
      async (_root, query) =>
        query === "dir/"
          ? [{ path: "dir/child.md", name: "child.md", is_dir: false }]
          : [{ path: "dir", name: "dir", is_dir: true }],
    );
    renderMention({
      source: { kind: "session", sessionId: "s1", workspaceRoot: "/ws" },
    });
    const textarea = typeMention("@dir");
    // Once the query lands, only the directory row survives the dataset
    // filter, and it owns the highlight.
    await screen.findByRole("option", { name: /^dir/ });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() => expect(textarea).toHaveValue("@dir/ "));

    // The user deletes the separator the pick inserted.
    fireEvent.change(textarea, {
      target: { value: "@dir/", selectionStart: 5 },
    });
    expect(
      await screen.findByRole("option", { name: /child\.md/ }),
    ).toBeInTheDocument();

    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() => expect(textarea).toHaveValue("@dir/child.md "));
  });

  it("Esc closes the panel and keeps the raw trigger text", async () => {
    renderMention();
    const textarea = typeMention("@sa");
    await screen.findByRole("option", { name: /Sales/ });
    fireEvent.keyDown(textarea, { key: "Escape" });
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
    expect(textarea).toHaveValue("@sa");
  });

  it("closes on no match and lets the next Enter submit normally", async () => {
    const onSubmit = vi.fn();
    renderMention({ onSubmit });
    const textarea = typeMention("@zzz");
    await waitFor(() =>
      expect(screen.queryByRole("listbox")).not.toBeInTheDocument(),
    );
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(onSubmit).toHaveBeenCalledWith("@zzz");
  });

  it("never selects on an IME-composition Enter", async () => {
    const onSubmit = vi.fn();
    renderMention({ onSubmit });
    const textarea = typeMention("@sa");
    await screen.findByRole("option", { name: /Sales/ });
    fireEvent.keyDown(textarea, { key: "Enter", isComposing: true });
    expect(onSubmit).not.toHaveBeenCalled();
    expect(textarea).toHaveValue("@sa");
  });

  it("closes when the candidate read fails", async () => {
    let reject!: (reason: unknown) => void;
    vi.mocked(listMentionDatasets).mockReturnValueOnce(
      new Promise<never>((_, rej) => {
        reject = rej;
      }),
    );
    renderMention();
    typeMention("@");
    // The panel mounts on its loading face, then the failure closes it.
    expect(await screen.findByText("正在加载引用…")).toBeInTheDocument();
    await act(async () => {
      reject(new Error("ipc down"));
    });
    await waitFor(() =>
      expect(screen.queryByRole("listbox")).not.toBeInTheDocument(),
    );
  });

  it("stays inert without a data source", async () => {
    renderMention({ source: null });
    typeMention("@");
    await waitFor(() => expect(listMentionDatasets).not.toHaveBeenCalled());
    expect(screen.queryByRole("listbox")).not.toBeInTheDocument();
  });

  it("reads the staged workspace manifest at cold start", async () => {
    renderMention({ source: { kind: "workspace", workspace: "/ws" } });
    typeMention("@");
    expect(
      await screen.findByRole("option", { name: /People/ }),
    ).toBeInTheDocument();
    expect(listWorkspaceDatasets).toHaveBeenCalledWith("/ws");
    expect(listMentionDatasets).not.toHaveBeenCalled();
  });

  it("does not open while the skill picker is open", async () => {
    renderMention({ withSkillPicker: true });
    const textarea = typeMention("/");
    await screen.findByRole("listbox");
    fireEvent.change(textarea, {
      target: { value: "/@", selectionStart: 2 },
    });
    expect(listMentionDatasets).not.toHaveBeenCalled();
    expect(
      screen.queryByRole("listbox", { name: "引用" }),
    ).not.toBeInTheDocument();
  });
});
