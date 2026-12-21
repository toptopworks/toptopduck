import { describe, expect, it } from "vitest";
import {
  highlightLines,
  TOKENIZE_MAX_LINE_LENGTH,
  updateHighlightSession,
  type HighlightSession,
} from "../highlighter";
import type { HighlightLines } from "../types";

/** Collapse highlighted lines back into their source text (the renderer joins
 *  with newlines the same way). */
function textOf(lines: HighlightLines): string {
  return lines.map((line) => line.map((span) => span.text).join("")).join("\n");
}

const STREAM_SOURCE = [
  "// header comment",
  "export function greet(name: string): string {",
  "  const template = `hello",
  "  ${name} and more`;",
  "  /* multi-line",
  "     comment body */",
  "  if (name.length === 0) {",
  "    return template;",
  "  }",
  "  return `${template}!`;",
  "}",
].join("\n");

describe("code-highlight incremental session (issue #1860)", () => {
  it("matches full tokenization at every append delta, token for token", () => {
    let session: HighlightSession | null = null;
    const prefixes = [""];
    for (let end = 17; end < STREAM_SOURCE.length; end += 17) {
      prefixes.push(STREAM_SOURCE.slice(0, end));
    }
    prefixes.push(STREAM_SOURCE);

    for (const prefix of prefixes) {
      const update = updateHighlightSession(session, prefix, "typescript");
      expect(update).toBeDefined();
      const lines = update?.lines ?? [];
      expect(lines).toEqual(highlightLines(prefix, "typescript"));
      expect(textOf(lines)).toBe(prefix);
      session = update?.session ?? null;
    }
  });

  it("keeps the grammar state across committed lines (multi-line comments and templates)", () => {
    const code = STREAM_SOURCE;
    const lineEnd = code.indexOf("/* multi-line");
    const update = updateHighlightSession(
      updateHighlightSession(null, code.slice(0, lineEnd), "typescript")?.session ?? null,
      code,
      "typescript",
    );
    expect(update?.lines).toEqual(highlightLines(code, "typescript"));
    // The line inside the multi-line comment still carries the comment color.
    const commentSpan = (update?.lines[5] ?? []).find((span) => span.text.includes("comment body"));
    expect(commentSpan?.style.color).toBe("var(--shiki-token-comment)");
  });

  it("reuses committed line runs by identity when a delta commits new lines", () => {
    const step1Text = "// first line";
    const step2Text = `${step1Text}\nconst a = 1;`;
    const step3Text = `${step2Text}\nconst b = 2;`;
    const step4Text = `${step3Text}\nconst c = 3;`;
    const step5Text = `${step4Text} // tail`;

    const step1 = updateHighlightSession(null, step1Text, "typescript");
    const step2 = updateHighlightSession(step1?.session ?? null, step2Text, "typescript");
    const step3 = updateHighlightSession(step2?.session ?? null, step3Text, "typescript");
    const step4 = updateHighlightSession(step3?.session ?? null, step4Text, "typescript");
    const step5 = updateHighlightSession(step4?.session ?? null, step5Text, "typescript");

    for (const step of [step1, step2, step3, step4, step5]) {
      expect(step).toBeDefined();
    }
    // Committed lines carry over untouched; only the growing last line is
    // re-tokenized until its newline arrives.
    expect(step3?.lines[0]).toBe(step2?.lines[0]);
    expect(step4?.lines[0]).toBe(step2?.lines[0]);
    expect(step4?.lines[1]).toBe(step3?.lines[1]);
    expect(step5?.lines[0]).toBe(step4?.lines[0]);
    expect(step5?.lines[1]).toBe(step4?.lines[1]);
    expect(step5?.lines[2]).toBe(step4?.lines[2]);
    expect(step5?.lines[3]).not.toBe(step4?.lines[3]);
    expect(step5?.lines).toEqual(highlightLines(step5Text, "typescript"));
  });

  it("resets the session on a non-append rewrite", () => {
    const original = "const a = 1;\nconst b = 2;\nconst c = 3;";
    const first = updateHighlightSession(null, original, "typescript");
    const rewritten = updateHighlightSession(
      first?.session ?? null,
      original.replace("a = 1", "a = 9"),
      "typescript",
    );
    expect(rewritten?.lines).toEqual(highlightLines(original.replace("a = 1", "a = 9"), "typescript"));
    expect(rewritten?.lines[0]).not.toBe(first?.lines[0]);

    // A shorter prefix that is not an append either.
    const shortened = updateHighlightSession(first?.session ?? null, "const a = ", "typescript");
    expect(shortened?.lines).toEqual(highlightLines("const a = ", "typescript"));
    expect(shortened?.lines[0]).not.toBe(first?.lines[0]);
  });

  it("resets the session on a language switch", () => {
    const code = "return 1";
    const python = updateHighlightSession(null, code, "python");
    const typescript = updateHighlightSession(python?.session ?? null, code, "typescript");
    expect(typescript?.lines).toEqual(highlightLines(code, "typescript"));
    expect(typescript?.session.lang).toBe("typescript");
    expect(typescript?.lines[0]).not.toBe(python?.lines[0]);
  });

  it("keeps the long-line cap and a trailing blank line in sync with full tokenization", () => {
    const longLine = `const t = "${"a".repeat(TOKENIZE_MAX_LINE_LENGTH - 12)}"`;
    expect(longLine.length).toBe(TOKENIZE_MAX_LINE_LENGTH);
    const firstLine = "const short = 1";
    const tail = "const after = 2";
    let session: HighlightSession | null = null;
    const steps = [
      firstLine,
      `${firstLine}\n${longLine}`,
      `${firstLine}\n${longLine}\n${tail}`,
      `${firstLine}\n${longLine}\n${tail}\n`,
    ];
    let lastLines: HighlightLines = [];
    for (const code of steps) {
      const update = updateHighlightSession(session, code, "javascript");
      expect(update?.lines).toEqual(highlightLines(code, "javascript"));
      expect(textOf(update?.lines ?? [])).toBe(code);
      session = update?.session ?? null;
      lastLines = update?.lines ?? [];
    }
    expect(lastLines[1]).toEqual([{ text: longLine, style: { color: "" } }]);
    expect(lastLines.at(-1)).toEqual([]);
  });
});
