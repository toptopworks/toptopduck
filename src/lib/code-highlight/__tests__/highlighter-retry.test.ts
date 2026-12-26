import { describe, expect, it, vi } from "vitest";

// The lazy-grammar retry contract (highlighter.ts ensureGrammar): a failed
// import must clear the language from `requested` so the next call retries
// instead of wedging it plain for the session. The mock factory rejects the
// first import of the fish grammar and serves the real module afterwards;
// the import counter distinguishes "retried" from "still failing".
describe("code-highlight lazy grammar retry", () => {
  it("retries a failed grammar import on the next call and recovers highlighting", async () => {
    const imports = { count: 0 };
    vi.doMock("@shikijs/langs/fish", async () => {
      imports.count += 1;
      if (imports.count === 1) throw new Error("simulated chunk load failure");
      return await vi.importActual("@shikijs/langs/fish");
    });

    // Import the module after doMock so this instance's lazy loader sees the mock.
    const { highlightLines, subscribeGrammarLoaded } = await import("../highlighter");
    const code = "echo hello";

    // First call: the import rejects, the language stays plain.
    expect(highlightLines(code, "fish")).toBeUndefined();
    await vi.waitFor(() => expect(imports.count).toBe(1));

    // Second call: the failed language was released, so the import runs again
    // and this time succeeds; the call still reports pending (async load)...
    expect(highlightLines(code, "fish")).toBeUndefined();
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => {
        dispose();
        reject(new Error("fish grammar did not load within 10 seconds"));
      }, 10_000);
      const dispose = subscribeGrammarLoaded(() => {
        if (highlightLines(code, "fish") === undefined) return;
        clearTimeout(timer);
        dispose();
        resolve();
      });
    });

    // ...and the retry imported the grammar exactly once more.
    expect(imports.count).toBe(2);
    const lines = highlightLines(code, "fish");
    expect(lines).toBeDefined();
    expect((lines ?? []).map((line) => line.map((span) => span.text).join("")).join("\n")).toBe(
      code,
    );
    expect(
      (lines ?? []).flat().some((span) => String(span.style.color).startsWith("var(--shiki-token-")),
    ).toBe(true);
  });
});
