import { beforeAll, describe, expect, it } from "vitest";
import designMd from "../../../../DESIGN.md?raw";

// Vitest runs with `css: false`, so `app.css?raw` imports are stubbed empty;
// read the stylesheet from disk through Node's fs instead. The specifier is
// widened to string so tsc (which has no @types/node in this frontend tsconfig)
// does not need the Node module types.
type FsModule = { readFileSync: (path: string, encoding: "utf8") => string };

let appCss = "";

beforeAll(async () => {
  const fs = (await import("node:fs" as string)) as FsModule;
  const nodeProcess = (globalThis as { process?: { cwd?: () => string } }).process;
  const cwd = nodeProcess?.cwd?.() ?? ".";
  appCss = fs.readFileSync(`${cwd}/src/app.css`, "utf8");
});

/** The declarations inside the first `selector { ... }` block. */
function block(css: string, selector: string): string {
  const start = css.indexOf(`${selector} {`);
  expect(start).toBeGreaterThanOrEqual(0);
  const end = css.indexOf("}", start);
  return css.slice(start, end);
}

const LIGHT: Record<string, string> = {
  "--shiki-token-constant": "#1c7ed6",
  "--shiki-token-string": "#2f9e44",
  "--shiki-token-string-expression": "#2b8a3e",
  "--shiki-token-comment": "#868e96",
  "--shiki-token-keyword": "#d6336c",
  "--shiki-token-parameter": "#e8590c",
  "--shiki-token-function": "#6741d9",
  "--shiki-token-punctuation": "#495057",
  "--shiki-token-link": "#1971c2",
};

const DARK: Record<string, string> = {
  "--shiki-token-constant": "#4dabf7",
  "--shiki-token-string": "#69db7c",
  "--shiki-token-string-expression": "#8ce99a",
  "--shiki-token-comment": "#adb5bd",
  "--shiki-token-keyword": "#faa2c1",
  "--shiki-token-parameter": "#ffa94d",
  "--shiki-token-function": "#b197fc",
  "--shiki-token-punctuation": "#ced4da",
  "--shiki-token-link": "#74c0fc",
};

describe("code-highlight theme (ADR-0165)", () => {
  it("defines the token palette on :root and overrides it on .dark", () => {
    const root = block(appCss, ":root");
    const dark = block(appCss, ".dark");
    for (const [name, value] of Object.entries(LIGHT)) {
      expect(root).toContain(`${name}: ${value};`);
    }
    for (const [name, value] of Object.entries(DARK)) {
      expect(dark).toContain(`${name}: ${value};`);
    }
  });

  it("aliases foreground and background to the existing DESIGN tokens in both modes", () => {
    for (const cssBlock of [block(appCss, ":root"), block(appCss, ".dark")]) {
      expect(cssBlock).toContain("--shiki-foreground: var(--foreground);");
      expect(cssBlock).toContain("--shiki-background: var(--muted);");
    }
  });

  it("registers the palette in DESIGN.md and drops the no-highlighting v1 statement", () => {
    for (const [name, value] of Object.entries(LIGHT)) {
      expect(designMd).toContain(`${name.replace("--", "")}: "${value}"`);
    }
    for (const [name, value] of Object.entries(DARK)) {
      expect(designMd).toContain(`${name.replace("--", "")}-dark: "${value}"`);
    }
    expect(designMd).not.toContain("No syntax highlighting");
  });
});
