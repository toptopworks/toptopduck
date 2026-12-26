import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import { withIntl } from "../../common/__tests__/helpers";
import { RoundProse } from "../RoundProse";

const { updateSessionSpy } = vi.hoisted(() => ({ updateSessionSpy: vi.fn() }));

// Wrap the real incremental session so tests can tell "never tokenized"
// from "tokenized and rendered plain".
vi.mock("../../../lib/code-highlight/highlighter", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../../lib/code-highlight/highlighter")>();
  return {
    ...actual,
    updateHighlightSession: (
      previous: Parameters<typeof actual.updateHighlightSession>[0],
      code: string,
      lang: string | undefined,
    ) => {
      updateSessionSpy(code, lang);
      return actual.updateHighlightSession(previous, code, lang);
    },
  };
});

class MockIntersectionObserver {
  static instances: MockIntersectionObserver[] = [];
  readonly targets = new Set<Element>();
  private readonly callback: IntersectionObserverCallback;

  constructor(callback: IntersectionObserverCallback) {
    this.callback = callback;
    MockIntersectionObserver.instances.push(this);
  }

  observe(target: Element): void {
    this.targets.add(target);
  }

  unobserve(target: Element): void {
    this.targets.delete(target);
  }

  disconnect(): void {
    this.targets.clear();
  }

  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }

  emit(isIntersecting: boolean): void {
    const entries = [...this.targets].map(
      (target) => ({ target, isIntersecting }) as IntersectionObserverEntry,
    );
    this.callback(entries, this as unknown as IntersectionObserver);
  }

  emitFor(target: Element, isIntersecting: boolean): void {
    this.callback(
      [{ target, isIntersecting } as IntersectionObserverEntry],
      this as unknown as IntersectionObserver,
    );
  }
}

describe("code block viewport activation (issue #1860)", () => {
  beforeEach(() => {
    MockIntersectionObserver.instances = [];
    updateSessionSpy.mockClear();
    vi.stubGlobal("IntersectionObserver", MockIntersectionObserver);
  });

  it("keeps an off-screen code block plain and tokenizes only after it intersects", async () => {
    const { container } = render(
      withIntl(<RoundProse text={"```python\ndef answer():\n    return 1\n```"} />),
    );
    const code = container.querySelector("pre code");
    expect(code).not.toBeNull();
    // Plain body, language label, shell and copy control stay in place.
    expect(code?.textContent).toBe("def answer():\n    return 1");
    expect(code?.querySelector("span")).toBeNull();
    expect(screen.getByText("python")).toBeInTheDocument();
    expect(container.querySelector(".group\\/code-block")?.className).toContain("bg-muted");
    expect(screen.getByRole("button")).toBeInTheDocument();
    expect(updateSessionSpy).not.toHaveBeenCalled();

    const observer = MockIntersectionObserver.instances.at(-1);
    expect(observer).toBeDefined();
    const targets = [...(observer?.targets ?? [])];
    expect(targets.length).toBeGreaterThan(0);

    act(() => observer?.emit(true));
    await waitFor(() => {
      expect(code?.querySelector("span[style]")).not.toBeNull();
    });
    expect(updateSessionSpy).toHaveBeenCalled();
    expect(code?.textContent).toBe("def answer():\n    return 1");
    expect(code?.querySelector("span[style]")?.getAttribute("style")).toContain("var(--shiki-");

    // Leaving the viewport afterwards does not revert to plain text.
    act(() => observer?.emitFor(targets[0] as Element, false));
    expect(code?.querySelector("span[style]")).not.toBeNull();
    expect(observer?.targets.size).toBe(0);
  });

  it("activates immediately when IntersectionObserver is unavailable", async () => {
    vi.stubGlobal("IntersectionObserver", undefined);
    const { container } = render(
      withIntl(<RoundProse text={"```python\ndef answer():\n    return 1\n```"} />),
    );
    await waitFor(() => {
      expect(container.querySelector("pre code span[style]")).not.toBeNull();
    });
    expect(updateSessionSpy).toHaveBeenCalled();
    expect(MockIntersectionObserver.instances).toHaveLength(0);
  });

  it("keeps rendered spans stable when a streaming delta appends a line", async () => {
    vi.stubGlobal("IntersectionObserver", undefined);
    const first = "```python\ndef answer():\n    return 1\n```";
    const next = "```python\ndef answer():\n    return 1\nprint(2)\n```";
    const view = render(withIntl(<RoundProse mode="streaming" text={first} />));
    const code = view.container.querySelector("pre code");
    await waitFor(() => {
      expect(code?.querySelector("span[style]")).not.toBeNull();
    });
    const firstSpan = code?.querySelector("span[style]");
    expect(firstSpan?.textContent).toBe("def");

    view.rerender(withIntl(<RoundProse mode="streaming" text={next} />));
    const codeAfter = view.container.querySelector("pre code");
    expect(codeAfter?.querySelector("span[style]")).toBe(firstSpan);
    expect(codeAfter?.textContent).toBe("def answer():\n    return 1\nprint(2)");
  });

  it("shares one observer across blocks and activates only the intersecting one", async () => {
    const { container } = render(
      withIntl(
        <RoundProse text={"```python\ndef a():\n    return 1\n```\n\n```js\nconst b = 2\n```"} />,
      ),
    );
    // The issue names one shared IntersectionObserver: both off-screen blocks
    // register through a single instance, and one block's intersection never
    // activates the other.
    expect(MockIntersectionObserver.instances).toHaveLength(1);
    const observer = MockIntersectionObserver.instances[0];
    expect(observer).toBeDefined();
    const targets = [...(observer?.targets ?? [])];
    expect(targets.length).toBe(2);
    const [first, second] = targets;

    act(() => observer?.emitFor(first as Element, true));
    const codes = [...container.querySelectorAll("pre code")];
    await waitFor(() => {
      expect(codes[0]?.querySelector("span[style]")).not.toBeNull();
    });
    expect(codes[1]?.querySelector("span[style]")).toBeNull();
    // The activated block was released; the unseen one stays observed.
    expect(observer?.targets.size).toBe(1);
    expect(observer?.targets.has(second as Element)).toBe(true);

    // A later non-intersecting tick for the second block keeps it plain.
    act(() => observer?.emitFor(second as Element, false));
    expect(codes[1]?.querySelector("span[style]")).toBeNull();
  });

  it("releases an unmounted off-screen block and re-observes through a fresh observer", () => {
    const view = render(
      withIntl(<RoundProse text={"```python\ndef answer():\n    return 1\n```"} />),
    );
    const first = MockIntersectionObserver.instances.at(-1);
    expect(first?.targets.size).toBe(1);

    view.unmount();
    // The cleanup lane releases the element; the emptied callback map
    // disconnects and nulls the module observer.
    expect(first?.targets.size).toBe(0);

    const before = MockIntersectionObserver.instances.length;
    render(withIntl(<RoundProse text={"```python\ndef again():\n    return 2\n```"} />));
    expect(MockIntersectionObserver.instances.length).toBe(before + 1);
    expect(MockIntersectionObserver.instances.at(-1)?.targets.size).toBe(1);
  });
});
