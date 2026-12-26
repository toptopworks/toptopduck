// The shared fine-grained syntax highlighter (ADR-0165). This module is the
// lazy chunk behind ../code-highlight -- every shiki import, boot grammar and
// lazy grammar loader lives here so the entry bundle carries none of it.
//
// Token rendering is React spans only: highlightLines returns `{ text, style }`
// runs and callers render them as elements (no innerHTML, no codeToHtml). The
// CSS-variables theme turns every token color into a `--shiki-*` custom
// property; the palette lives in app.css `:root` / `.dark`.

import {
  createHighlighterCoreSync,
  createCssVariablesTheme,
  getLastGrammarState,
  splitLines,
} from "shiki/core";
import type { GrammarState, HighlighterCore, ThemedToken } from "shiki/core";
import type { CSSProperties } from "react";
import {
  createJavaScriptRegexEngine,
  defaultJavaScriptRegexConstructor,
} from "shiki/engine/javascript";
import langJson from "@shikijs/langs/json";
import langPython from "@shikijs/langs/python";
import langShell from "@shikijs/langs/shellscript";
import langSql from "@shikijs/langs/sql";
import langTs from "@shikijs/langs/typescript";
import { log } from "../log";
import type { HighlightLine, HighlightLines, HighlightSpan } from "./types";

/** A grammar module's default export (a `LanguageRegistration[]`), taken from
 *  a boot grammar so no direct `@shikijs/types` dependency is needed. */
type LangModule = { default: typeof langTs };

/** Grammars registered with the singleton at boot. The JS family (js/jsx/ts/
 *  tsx) resolves to the TypeScript grammar: it tokenizes plain TS/JS exactly,
 *  and JSX/TSX approximately -- an accepted trade to keep boot to five
 *  grammars. Every other language in LANG_ALIASES lazy-loads through
 *  LAZY_GRAMMARS. */
const BOOT_LANGS = [langTs, langPython, langSql, langJson, langShell];

/**
 * The Go grammar's repeated one-line struct-field rule backtracks
 * exponentially on lines such as a brace-bearing comment after `struct {`.
 * Upstream's fix (worlpaker/go-syntax#25) replaces it with one bounded
 * expression. @shikijs/langs 4.7.0 already ships the fixed rule (matched by
 * GO_FIXED_RULE below), so the installed grammar passes through unchanged;
 * the legacy replacement stays for older grammar payloads and keeps the
 * fix's behavior locked by tests.
 */
const GO_LEGACY_RULE_SIGNATURE = "]+;?"; // the removed repeated rule ends in this token literal; the fixed rule has no `;?`
const GO_FIXED_RULE = "(?<=\\{)([^\"/`]*[^\"/`\\s])\\s*(?=})";
const GO_SAFE_RULE = "(?:(?<=\\{)([^/\\`\"]*[^\\s/\\`\"])\\s*(?=\\}))";

/**
 * Replace the vulnerable Go one-line struct-field rule when present. Grammars
 * that already carry the upstream fixed rule pass through unchanged.
 * @param grammars - the `@shikijs/langs/go` default export, left unmodified.
 * @returns copies of `grammars` with the legacy rule replaced (or `grammars`
 * itself when upstream already fixed it).
 * @throws When the module has no `go` grammar, lacks
 * `struct_variables_types_fields`, or has neither the fixed rule nor exactly
 * one legacy rule to patch. The lazy load then rejects unhandled and Go code
 * renders as plain text.
 */
export function patchGoGrammar(grammars: LangModule["default"]): LangModule["default"] {
  const go = grammars.find((grammar) => grammar.name === "go");
  const fields = go?.repository?.struct_variables_types_fields;
  if (go === undefined || fields === undefined) {
    throw new Error(
      "code-highlight: expected a Go grammar with struct_variables_types_fields to patch; update or delete the Go patch",
    );
  }
  const patterns = fields.patterns ?? [];
  if (patterns.some((rule) => typeof rule.match === "string" && rule.match === GO_FIXED_RULE)) {
    return grammars;
  }
  const rules = patterns.filter(
    (rule) =>
      typeof rule.match === "string" && rule.match.includes(GO_LEGACY_RULE_SIGNATURE),
  );
  if (rules.length !== 1) {
    throw new Error(
      `code-highlight: expected exactly one Go struct-field rule to patch for worlpaker/go-syntax#25, found ${rules.length}; update or delete the patch`,
    );
  }
  const patchedFields = {
    ...fields,
    patterns: patterns.map((rule) =>
      rule === rules[0] ? { ...rule, match: GO_SAFE_RULE } : rule,
    ),
  };
  const repository = { ...go.repository, struct_variables_types_fields: patchedFields };
  return grammars.map((grammar) => (grammar === go ? { ...go, repository } : grammar));
}

/** The Perl grammar's bare `/…/` rule begins a match only after these characters or at line start. */
const PERL_FIND_BEGIN = "(?<=[\\&({|~]|if|unless|^)\\s*((/))";

/** Words after which a Perl `/` starts a match rather than a division. A word
 *  counts only when no identifier character, sigil, `>`, `:` or `-` precedes it,
 *  so `$split / 2` and `$obj->return / 2` stay divisions. Each word is a
 *  separate fixed-length lookbehind alternative because the JavaScript engine's
 *  Oniguruma translator rejects nested lookbehinds. */
const PERL_FIND_WORDS = [
  "if",
  "unless",
  "split",
  "grep",
  "and",
  "or",
  "not",
  "return",
  "while",
  "until",
];

/**
 * Widen the Perl grammar's bare `/…/` match rule, which begins only after
 * `&`, `(`, `{`, `|`, `~`, `if`, `unless` or at line start. Elsewhere, such
 * as `split /^---\s*$/m, $text`, the pattern body tokenizes as code: its `m,`
 * opens an `m` match delimited by commas that runs to the end of the source.
 * The patched rule also begins after `,`, `!`, `=` and `=>`, and after the list
 * operators `split` and `grep`, the low-precedence operators `and`, `or` and
 * `not`, and `return`, `while`, `until`, `if` and `unless` when no identifier
 * character, sigil, `>`, `:` or `-` precedes the word.
 * @param grammars - the `@shikijs/langs/perl` default export, left unmodified.
 * @returns copies of `grammars` with that rule's begin replaced in the `perl` grammar.
 * @throws When the module has no `perl` grammar or that grammar has no or several
 * top-level rules with the vendored begin pattern. The lazy load then rejects
 * unhandled and Perl code renders as plain text.
 */
export function patchPerlGrammar(grammars: LangModule["default"]): LangModule["default"] {
  const perl = grammars.find((grammar) => grammar.name === "perl");
  const rules = perl?.patterns.filter((rule) => rule.begin === PERL_FIND_BEGIN) ?? [];
  if (perl === undefined || rules.length !== 1) {
    throw new Error(
      `code-highlight: expected exactly one Perl match rule to patch, found ${rules.length}; update or delete the patch`,
    );
  }
  const words = PERL_FIND_WORDS.flatMap((word) => [
    `[^\\w$@%&>:-]${word}`,
    `^${word}`,
  ]).join("|");
  const begin = `(?<=[\\&({|~,!=]|=>|^|${words})\\s*((/))`;
  const patterns = perl.patterns.map((rule) => (rule === rules[0] ? { ...rule, begin } : rule));
  return grammars.map((grammar) => (grammar === perl ? { ...perl, patterns } : grammar));
}

/** The non-boot extension grammars, each behind a dynamic import so its module
 *  stays out of the highlighter chunk until a code surface renders that
 *  language. Keyed by the grammar id (`LanguageRegistration.name`) aliases
 *  resolve to. A module's default export is a `LanguageRegistration[]` --
 *  embedded sub-grammars included -- and the loader registers the whole array. */
const LAZY_GRAMMARS = new Map<string, () => Promise<LangModule>>([
  ["ruby", () => import("@shikijs/langs/ruby")],
  ["go", async () => ({ default: patchGoGrammar((await import("@shikijs/langs/go")).default) })],
  ["rust", () => import("@shikijs/langs/rust")],
  ["java", () => import("@shikijs/langs/java")],
  ["c", () => import("@shikijs/langs/c")],
  ["cpp", () => import("@shikijs/langs/cpp")],
  ["csharp", () => import("@shikijs/langs/csharp")],
  ["kotlin", () => import("@shikijs/langs/kotlin")],
  ["swift", () => import("@shikijs/langs/swift")],
  ["php", () => import("@shikijs/langs/php")],
  ["yaml", () => import("@shikijs/langs/yaml")],
  ["toml", () => import("@shikijs/langs/toml")],
  ["ini", () => import("@shikijs/langs/ini")],
  ["markdown", () => import("@shikijs/langs/markdown")],
  ["mdx", () => import("@shikijs/langs/mdx")],
  ["html", () => import("@shikijs/langs/html")],
  ["css", () => import("@shikijs/langs/css")],
  ["scss", () => import("@shikijs/langs/scss")],
  ["less", () => import("@shikijs/langs/less")],
  ["xml", () => import("@shikijs/langs/xml")],
  ["lua", () => import("@shikijs/langs/lua")],
  ["bat", () => import("@shikijs/langs/bat")],
  ["powershell", () => import("@shikijs/langs/powershell")],
  ["fish", () => import("@shikijs/langs/fish")],
  ["dotenv", () => import("@shikijs/langs/dotenv")],
  ["log", () => import("@shikijs/langs/log")],
  ["csv", () => import("@shikijs/langs/csv")],
  ["diff", () => import("@shikijs/langs/diff")],
  ["http", () => import("@shikijs/langs/http")],
  ["rst", () => import("@shikijs/langs/rst")],
  ["latex", () => import("@shikijs/langs/latex")],
  ["bibtex", () => import("@shikijs/langs/bibtex")],
  ["asciidoc", () => import("@shikijs/langs/asciidoc")],
  ["r", () => import("@shikijs/langs/r")],
  ["julia", () => import("@shikijs/langs/julia")],
  ["dart", () => import("@shikijs/langs/dart")],
  ["scala", () => import("@shikijs/langs/scala")],
  ["clojure", () => import("@shikijs/langs/clojure")],
  ["erlang", () => import("@shikijs/langs/erlang")],
  ["elixir", () => import("@shikijs/langs/elixir")],
  ["haskell", () => import("@shikijs/langs/haskell")],
  ["fsharp", () => import("@shikijs/langs/fsharp")],
  ["vb", () => import("@shikijs/langs/vb")],
  ["perl", async () => ({
    default: patchPerlGrammar((await import("@shikijs/langs/perl")).default),
  })],
  ["verilog", () => import("@shikijs/langs/verilog")],
  ["system-verilog", () => import("@shikijs/langs/system-verilog")],
  ["graphql", () => import("@shikijs/langs/graphql")],
  ["proto", () => import("@shikijs/langs/proto")],
  ["hcl", () => import("@shikijs/langs/hcl")],
  ["nix", () => import("@shikijs/langs/nix")],
  ["vue", () => import("@shikijs/langs/vue")],
  ["svelte", () => import("@shikijs/langs/svelte")],
  ["make", () => import("@shikijs/langs/make")],
  ["cmake", () => import("@shikijs/langs/cmake")],
  ["groovy", () => import("@shikijs/langs/groovy")],
]);

/**
 * Language ids (and aliases) the highlighter accepts; everything else renders
 * plain. A Map, not an object: fence info strings are assistant-authored, so a
 * label like `constructor` or `__proto__` must miss instead of resolving an
 * inherited property and crashing the renderer inside shiki. The JS family
 * maps to the TypeScript grammar (see BOOT_LANGS). A value not in BOOT_LANGS
 * names a LAZY_GRAMMARS entry loaded on first use. Lookup is case-insensitive.
 */
const LANG_ALIASES = new Map<string, string>([
  ["typescript", "typescript"],
  ["ts", "typescript"],
  ["tsx", "typescript"],
  ["javascript", "typescript"],
  ["js", "typescript"],
  ["jsx", "typescript"],
  ["shellscript", "shellscript"],
  ["bash", "shellscript"],
  ["sh", "shellscript"],
  ["shell", "shellscript"],
  ["zsh", "shellscript"],
  ["json", "json"],
  ["jsonc", "json"],
  ["py", "python"],
  ["python", "python"],
  ["rb", "ruby"],
  ["ruby", "ruby"],
  ["go", "go"],
  ["rs", "rust"],
  ["rust", "rust"],
  ["java", "java"],
  ["c", "c"],
  ["cpp", "cpp"],
  ["cs", "csharp"],
  ["csharp", "csharp"],
  ["kotlin", "kotlin"],
  ["swift", "swift"],
  ["php", "php"],
  ["yaml", "yaml"],
  ["yml", "yaml"],
  ["toml", "toml"],
  ["ini", "ini"],
  ["md", "markdown"],
  ["markdown", "markdown"],
  ["mdx", "mdx"],
  ["html", "html"],
  ["css", "css"],
  ["scss", "scss"],
  ["less", "less"],
  ["sql", "sql"],
  ["xml", "xml"],
  ["lua", "lua"],
  ["bat", "bat"],
  ["batch", "bat"],
  ["powershell", "powershell"],
  ["ps1", "powershell"],
  ["ps", "powershell"],
  ["fish", "fish"],
  ["properties", "ini"],
  ["dotenv", "dotenv"],
  ["env", "dotenv"],
  ["log", "log"],
  ["csv", "csv"],
  ["diff", "diff"],
  ["patch", "diff"],
  ["http", "http"],
  ["rst", "rst"],
  ["latex", "latex"],
  ["tex", "latex"],
  ["bibtex", "bibtex"],
  ["bib", "bibtex"],
  ["asciidoc", "asciidoc"],
  ["adoc", "asciidoc"],
  ["r", "r"],
  ["julia", "julia"],
  ["jl", "julia"],
  ["dart", "dart"],
  ["scala", "scala"],
  ["clojure", "clojure"],
  ["clj", "clojure"],
  ["erlang", "erlang"],
  ["erl", "erlang"],
  ["elixir", "elixir"],
  ["ex", "elixir"],
  ["exs", "elixir"],
  ["haskell", "haskell"],
  ["hs", "haskell"],
  ["fsharp", "fsharp"],
  ["fs", "fsharp"],
  ["fsi", "fsharp"],
  ["fsx", "fsharp"],
  ["vb", "vb"],
  ["vbnet", "vb"],
  ["perl", "perl"],
  ["pl", "perl"],
  ["pm", "perl"],
  ["verilog", "verilog"],
  // Shiki's own `v` grammar is the V language; the fence label and the `.v`
  // extension both name Verilog here, so a future V registration needs a
  // different alias.
  ["v", "verilog"],
  ["system-verilog", "system-verilog"],
  ["systemverilog", "system-verilog"],
  ["sv", "system-verilog"],
  ["svh", "system-verilog"],
  ["graphql", "graphql"],
  ["gql", "graphql"],
  ["proto", "proto"],
  ["protobuf", "proto"],
  ["hcl", "hcl"],
  ["tf", "hcl"],
  ["tfvars", "hcl"],
  ["nix", "nix"],
  ["vue", "vue"],
  ["svelte", "svelte"],
  ["make", "make"],
  ["makefile", "make"],
  ["mk", "make"],
  ["cmake", "cmake"],
  ["groovy", "groovy"],
  ["gradle", "groovy"],
]);

/** Resolve a language hint to the grammar id LANG_ALIASES selects. */
export function grammarForHint(lang: string | undefined): string | undefined {
  return lang === undefined ? undefined : LANG_ALIASES.get(lang.toLowerCase());
}

/** Whether a language hint can use the shared syntax highlighter. */
export function supportsHighlighting(lang: string | undefined): boolean {
  return grammarForHint(lang) !== undefined;
}

/** The theme registered on the singleton; every token color resolves through
 *  `--shiki-*` custom properties (app.css). */
const THEME_NAME = "css-variables";

const cssVariablesTheme = createCssVariablesTheme({
  name: THEME_NAME,
  variablePrefix: "--shiki-",
  fontStyle: true,
});

/**
 * The client regex engine compiles each TextMate pattern when its scanner is
 * created. Shiki otherwise defers patterns longer than 3,000 characters until
 * their first match; that compilation counts against Shiki's 500 ms per-line
 * budget and can return a partial token stream. Eager compilation leaves that
 * budget in place for scanning user content.
 */
const regexEngine = createJavaScriptRegexEngine({
  forgiving: true,
  regexConstructor: (pattern) =>
    defaultJavaScriptRegexConstructor(pattern, {
      lazyCompileLength: Number.POSITIVE_INFINITY,
    }),
});

/**
 * Lines at least this many UTF-16 units long render as one uncolored token.
 * With the JavaScript regex engine, scanning a single long JavaScript
 * string-literal line costs tens to thousands of milliseconds, so this cap
 * keeps one line within a few frames. A skipped line leaves the grammar state
 * unchanged, as if the line were absent.
 */
export const TOKENIZE_MAX_LINE_LENGTH = 1000;

let singleton: HighlighterCore | undefined;

/** Representative paths through every boot grammar, compiled before user
 *  content is timed. */
const BOOT_GRAMMAR_WARMUPS = [
  { lang: "python", code: "def answer() -> int:\n    return 42" },
  { lang: "sql", code: "SELECT 1 AS answer" },
  { lang: "typescript", code: "const answer: number = 42" },
  { lang: "json", code: "{\"ready\":true}" },
  { lang: "shellscript", code: "printf '%s\\n' \"$HOME\"" },
] as const;

/** Construct and pre-tokenize the boot grammars outside the user-content scan budget. */
function createHighlighter(): HighlighterCore {
  const instance = createHighlighterCoreSync({
    themes: [cssVariablesTheme],
    langs: BOOT_LANGS,
    engine: regexEngine,
  });
  for (const sample of BOOT_GRAMMAR_WARMUPS) {
    instance.codeToTokensBase(sample.code, {
      lang: sample.lang,
      theme: THEME_NAME,
      tokenizeTimeLimit: 0,
    });
  }
  return instance;
}

/** The synchronous highlighter (one instance per document). */
function highlighter(): HighlighterCore {
  singleton ??= createHighlighter();
  return singleton;
}

/** Build and warm the singleton. Called by the loader as soon as the chunk
 *  resolves, whether a code block requested it or the startup idle prefetch did. */
export function warmHighlighter(): void {
  highlighter();
}

/** Grammar ids whose lazy import is in flight or done, so it is requested once. */
const requested = new Set<string>();
/** Subscribers re-rendered after a lazy grammar registers (React callers). */
const listeners = new Set<() => void>();

/** Subscribe to lazy-grammar load completions; `listener` fires after a lazy
 *  grammar finishes registering on the singleton. Uses the
 *  `useSyncExternalStore` subscribe signature; the store snapshot lives in
 *  the facade (../index), whose version also covers the chunk resolving.
 *  Returns an unsubscribe function. */
export function subscribeGrammarLoaded(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** Ensure the grammar `resolved` names is registered. A boot grammar and an
 *  already-loaded lazy grammar report ready synchronously; a lazy grammar not
 *  yet loaded starts its import (once) and reports not-ready, so the caller
 *  renders plain until a subscriber re-renders and asks again. */
function ensureGrammar(resolved: string): boolean {
  const load = LAZY_GRAMMARS.get(resolved);
  // A boot grammar (already registered) has no lazy loader; it is always ready.
  if (load === undefined) return true;
  if (highlighter().getLoadedLanguages().includes(resolved)) return true;
  if (!requested.has(resolved)) {
    requested.add(resolved);
    void load()
      .then((mod) => {
        highlighter().loadLanguageSync(mod.default);
        for (const listener of listeners) listener();
      })
      .catch((error: unknown) => {
        // A failed chunk load must not wedge the language as permanently
        // requested: the next render retries the import.
        requested.delete(resolved);
        log.warn("code-highlight", "grammar load failed", error);
      });
  }
  return false;
}

/** vscode-textmate FontStyle bits folded into CSS font styles. */
const FONT_STYLE_ITALIC = 1;
const FONT_STYLE_BOLD = 2;
const FONT_STYLE_UNDERLINE = 4;
const FONT_STYLE_STRIKETHROUGH = 8;
const DECORATION_BITS: readonly (readonly [number, string])[] = [
  [FONT_STYLE_UNDERLINE, "underline"],
  [FONT_STYLE_STRIKETHROUGH, "line-through"],
];

/** The inline style of one token: the CSS-variable color plus the
 *  vscode-textmate font-style bits the theme lets through -- italic, bold,
 *  and the decoration bits above. */
function spanStyle(token: ThemedToken): CSSProperties {
  const bits = token.fontStyle ?? 0;
  const decorations = DECORATION_BITS.filter(([bit]) => (bits & bit) !== 0)
    .map(([, value]) => value)
    .join(" ");
  return {
    color: token.color,
    ...((bits & FONT_STYLE_ITALIC) !== 0 ? { fontStyle: "italic" } : {}),
    ...((bits & FONT_STYLE_BOLD) !== 0 ? { fontWeight: "bold" } : {}),
    ...(decorations !== "" ? { textDecoration: decorations } : {}),
  };
}

/** Fold whitespace-only runs into the token that follows them (shiki's
 *  mergeWhitespaces behavior), so whitespace never paints a separate span. A
 *  line-trailing whitespace run has no follower and keeps its own span. */
function lineSpans(line: ThemedToken[]): HighlightSpan[] {
  const spans: HighlightSpan[] = [];
  let pendingWhitespace = "";
  for (const [index, token] of line.entries()) {
    if (/^\s+$/.test(token.content) && index + 1 < line.length) {
      pendingWhitespace += token.content;
      continue;
    }
    spans.push({ text: pendingWhitespace + token.content, style: spanStyle(token) });
    pendingWhitespace = "";
  }
  return spans;
}

/** Tokenize a block of text through the shared singleton. `grammarState` starts
 *  tokenization from a previous line's grammar state so an append delta can
 *  continue where the committed prefix left off (issue #1860). */
function tokenize(code: string, lang: string, grammarState?: GrammarState): ThemedToken[][] {
  return highlighter().codeToTokensBase(code, {
    lang,
    theme: THEME_NAME,
    tokenizeMaxLineLength: TOKENIZE_MAX_LINE_LENGTH,
    ...(grammarState === undefined ? {} : { grammarState }),
  });
}

/** The grammar state shiki recorded for the last line of `tokens`. */
function stateAfter(tokens: ThemedToken[][]): GrammarState {
  const state = getLastGrammarState(highlighter(), tokens);
  if (state === undefined) {
    throw new Error("code-highlight: tokenization did not record a grammar state");
  }
  return state;
}

/** The initial grammar state before the first line of `lang`. */
function initialState(lang: string): GrammarState {
  return getLastGrammarState(highlighter(), "", {
    lang,
    theme: THEME_NAME,
    tokenizeMaxLineLength: TOKENIZE_MAX_LINE_LENGTH,
  });
}

/**
 * Incremental highlight state for one streaming code block (issue #1860):
 * `code` is the full source text the session covers and doubles as the append
 * identity -- the next call appends only if its code starts with this string.
 * `lang` is the resolved grammar id the session was built with; a different
 * resolved id resets. `committedLines` holds the token runs of every line
 * except the last (still growing) one, and `state` is the grammar state
 * right before that last line. The last line is re-tokenized on every delta;
 * lines are committed once a newline arrives and never recomputed while the
 * text only appends.
 */
export interface HighlightSession {
  code: string;
  lang: string;
  committedLines: readonly HighlightLine[];
  state: GrammarState;
}

/** One incremental update: the lines to render and the session to keep. */
export interface HighlightSessionUpdate {
  lines: HighlightLines;
  session: HighlightSession;
}

/** A source body split the way shiki sees it: every line but the last is
 *  committed (terminated by a newline), the last line is still growing. */
interface SourceSplit {
  lines: string[];
  committedCount: number;
  lastLine: string;
}

function splitSource(code: string): SourceSplit {
  const lines = splitLines(code).map(([line]) => line);
  return {
    lines,
    committedCount: lines.length - 1,
    lastLine: lines[lines.length - 1] ?? "",
  };
}

/** Assemble the rendered lines and the next session from the committed prefix
 *  plus a fresh tokenize of the current last line. */
function sessionUpdate(
  code: string,
  lang: string,
  committedLines: readonly HighlightLine[],
  state: GrammarState,
  lastLine: string,
): HighlightSessionUpdate {
  const lines: HighlightLines = [
    ...committedLines,
    lineSpans(tokenize(lastLine, lang, state)[0] ?? []),
  ];
  return { lines, session: { code, lang, committedLines, state } };
}

/** Full tokenize of `code`, committing every line but the last from the
 *  initial grammar state. Used on first render, non-append rewrites, and
 *  language switches. */
function freshHighlight(
  code: string,
  lang: string,
  source: SourceSplit,
): HighlightSessionUpdate {
  let committedLines: HighlightLine[];
  let state: GrammarState;
  if (source.committedCount === 0) {
    committedLines = [];
    state = initialState(lang);
  } else {
    const tokens = tokenize(source.lines.slice(0, source.committedCount).join("\n"), lang);
    committedLines = tokens.map(lineSpans);
    state = stateAfter(tokens);
  }
  return sessionUpdate(code, lang, committedLines, state, source.lastLine);
}

/** Append update: reuse the committed prefix, tokenize only newly committed
 *  lines from the cached grammar state, and re-tokenize the growing last
 *  line. Produces the same tokens as a full `highlightLines` call. */
function appendHighlight(
  previous: HighlightSession,
  code: string,
  lang: string,
  source: SourceSplit,
): HighlightSessionUpdate {
  const previousCommitted = previous.committedLines.length;
  let committedLines = previous.committedLines;
  let state = previous.state;
  if (source.committedCount > previousCommitted) {
    const tokens = tokenize(
      source.lines.slice(previousCommitted, source.committedCount).join("\n"),
      lang,
      previous.state,
    );
    committedLines = [...previous.committedLines, ...tokens.map(lineSpans)];
    state = stateAfter(tokens);
  }
  return sessionUpdate(code, lang, committedLines, state, source.lastLine);
}

/**
 * Advance a streaming highlight session with the next snapshot of the full
 * accumulated `code`; an append is a snapshot that starts with the previous
 * one (passing only the newly added fragment is a misuse, not a delta
 * protocol). `previous` is the session returned for the prior snapshot (or
 * null on the first render). Appends reuse the committed prefix and
 * tokenize only the changed tail; any rewrite or language switch resets and
 * tokenizes from scratch. Returns `undefined` while the language is unknown
 * or a lazy grammar is still loading, the same plain fallback contract as
 * `highlightLines`.
 */
export function updateHighlightSession(
  previous: HighlightSession | null,
  code: string,
  lang: string | undefined,
): HighlightSessionUpdate | undefined {
  const resolved = grammarForHint(lang);
  if (resolved === undefined) return undefined;
  if (!ensureGrammar(resolved)) return undefined;
  const source = splitSource(code);
  const canAppend =
    previous !== null &&
    previous.lang === resolved &&
    code.startsWith(previous.code) &&
    previous.committedLines.length <= source.committedCount;
  return canAppend
    ? appendHighlight(previous, code, resolved, source)
    : freshHighlight(code, resolved, source);
}

/**
 * Tokenize `code` into per-line highlighted runs when `lang` maps to a
 * registered grammar; `undefined` means the caller renders its plain fallback.
 * A lazy grammar not yet loaded returns `undefined` for this call and loads in
 * the background; subscribe with subscribeGrammarLoaded to re-highlight once
 * it registers. Every shiki line maps to one entry; callers join lines with
 * newlines to reproduce the source text exactly (including a trailing blank
 * line).
 */
export function highlightLines(
  code: string,
  lang: string | undefined,
): HighlightLines | undefined {
  const resolved = grammarForHint(lang);
  if (resolved === undefined) return undefined;
  if (!ensureGrammar(resolved)) return undefined;
  return tokenize(code, resolved).map(lineSpans);
}
