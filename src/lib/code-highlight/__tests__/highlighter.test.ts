import { describe, expect, it } from "vitest";
import type { LanguageRegistration } from "shiki/core";
import {
  grammarForHint,
  highlightLines,
  patchGoGrammar,
  patchPerlGrammar,
  subscribeGrammarLoaded,
  supportsHighlighting,
  TOKENIZE_MAX_LINE_LENGTH,
} from "../highlighter";
import type { HighlightLines } from "../types";

/** Wait for a lazy grammar to finish registering (the prompt if it loaded
 *  synchronously). The module's load counter is the store snapshot. */
async function untilGrammarLoads(lang: string, sample: string): Promise<void> {
  if (highlightLines(sample, lang) !== undefined) return;
  await new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => {
      dispose();
      reject(new Error(`${lang} grammar did not load within 10 seconds`));
    }, 10_000);
    const dispose = subscribeGrammarLoaded(() => {
      if (highlightLines(sample, lang) === undefined) return;
      clearTimeout(timer);
      dispose();
      resolve();
    });
  });
}

/** Tokens of one line, each tagged with its css-variables token class. */
function colored(lines: HighlightLines, index: number): string[] {
  return (lines[index] ?? []).flatMap((span) =>
    span.style.color === "var(--shiki-foreground)"
      ? []
      : [
          `${span.text.trim()}:${String(span.style.color)
            .replace("var(--shiki-token-", "")
            .replace(")", "")}`,
        ],
  );
}

const PERL_SOURCE = [
  "for my $doc (split /^---\\s*$/m, $rules) {",
  "  print \"$1\\n\" if $doc =~ /^id:\\s*(\\S+)/m;",
  "}",
  "my @hits = grep /x/, @list;",
  "my @parts = join(\",\", 1, /y/);",
  "my $half = $split / 2;",
  "return /done/ and /ok/;",
  "my $m = /x/ || !/z/;",
  "my $q = $a / $b + $o->return / 2;",
  "my @chars = split //, $w;",
  "my %re = (key => /k/);",
  "$a or /o/; not /n/; 1 while /w/; 1 until /u/;",
  "exit 0;",
].join("\n");

/** Synthetic Go struct comments and declarations for syntax-highlighting regressions. */
const GO_SOURCE = [
  "package example",
  "",
  "type Record struct {",
  "\t// docs: {id} explains the ordinary field names for an example record ending here",
  "\tValue int",
  "}",
  "",
  "type Inline struct { Name string; Count int }",
  "type Nested struct { Flags map[string]struct{}; Child struct { Value int } }",
  // Shapes from worlpaker/go-syntax#25's test/semantic_tokens.go and test/stress.go.
  "type OneLineFields struct{ A, B int; C chan<- struct{}; D []string; sync.Mutex }",
  "type SplitOneLine struct { A int; B string",
  "}",
  "var stressFoo14 = struct{ Host string; Port int; Tags []string",
  "}{}",
  `type Many struct { ${Array.from({ length: 24 }, (_, index) => `F${index} int;`).join(" ")} Child struct { X int } }`,
  // Last: its unclosed brace keeps the struct body open to the end of the source.
  `type Open struct { ${"field ".repeat(48)}`,
].join("\n");

describe("code-highlight language resolution", () => {
  it.each([
    ["py", "python"],
    ["PY", "python"],
    ["ts", "typescript"],
    ["TSX", "typescript"],
    ["js", "typescript"],
    ["sh", "shellscript"],
    ["bash", "shellscript"],
    ["json", "json"],
    ["sql", "sql"],
    ["md", "markdown"],
    ["sv", "system-verilog"],
  ])("resolves %s to the %s grammar", (hint, expected) => {
    expect(grammarForHint(hint)).toBe(expected);
    expect(supportsHighlighting(hint)).toBe(true);
  });

  it.each(["constructor", "__proto__", "toString", "hasOwnProperty", "lolcode", ""])(
    "lets the prototype-shaped or unknown label %s miss cleanly",
    (hint) => {
      expect(grammarForHint(hint)).toBeUndefined();
      expect(supportsHighlighting(hint)).toBe(false);
      expect(highlightLines("plain", hint)).toBeUndefined();
    },
  );

  it("returns undefined for an absent language hint", () => {
    expect(grammarForHint(undefined)).toBeUndefined();
    expect(highlightLines("plain", undefined)).toBeUndefined();
  });
});

describe("code-highlight highlighting", () => {
  it("highlights a boot language into spans colored through --shiki-* variables", () => {
    const code = "def answer(x):\n    return x + 1";
    const lines = highlightLines(code, "python");
    expect(lines).toBeDefined();
    // The rendered text round-trips exactly.
    expect((lines ?? []).map((line) => line.map((span) => span.text).join("")).join("\n")).toBe(
      code,
    );
    // The keyword keyword and the function name get their CSS-variable colors.
    expect(colored(lines ?? [], 0)).toContain("def:keyword");
    expect(colored(lines ?? [], 0)).toContain("answer:function");
    for (const span of (lines ?? []).flat()) {
      if (span.text.trim() !== "") {
        expect(String(span.style.color)).toMatch(/^var\(--shiki-/);
      }
    }
  });

  it.each([
    ["sql", "SELECT 1 AS answer"],
    ["typescript", "const answer: number = 42"],
    ["json", "{\"ready\":true}"],
    ["shellscript", "printf '%s\\n' \"$HOME\""],
  ])("highlights the %s boot grammar synchronously", (lang, code) => {
    const lines = highlightLines(code, lang);
    expect(lines).toBeDefined();
    expect((lines ?? []).flat().map((span) => span.text).join("")).toBe(code);
  });

  it("preserves a trailing blank line in the per-line token list", () => {
    const code = "const answer = 1\n";
    const lines = highlightLines(code, "typescript");
    expect((lines ?? []).map((line) => line.map((span) => span.text).join("")).join("\n")).toBe(
      code,
    );
    expect(lines?.at(-1)).toEqual([]);
  });

  it("leaves a line of 1000 or more UTF-16 units as one uncolored run while its neighbors highlight", () => {
    const literal = (length: number): string => `const t = "${"a".repeat(length - 12)}"`;
    const plain = literal(TOKENIZE_MAX_LINE_LENGTH);
    expect(plain.length).toBe(TOKENIZE_MAX_LINE_LENGTH);
    const code = ["const before = 1", literal(TOKENIZE_MAX_LINE_LENGTH - 1), plain, "const after = 2"].join(
      "\n",
    );
    const lines = highlightLines(code, "javascript");
    expect(lines?.map((line) => line.length > 1)).toEqual([true, true, false, true]);
    expect(lines?.[2]).toEqual([{ text: plain, style: { color: "" } }]);
  });
});

describe("code-highlight lazy grammars", () => {
  it("starts plain for a lazy grammar, then highlights after its load notification", async () => {
    const code = "local answer = 42";
    expect(highlightLines(code, "lua")).toBeUndefined();
    await untilGrammarLoads("lua", code);
    const lines = highlightLines(code, "lua");
    expect(lines).toBeDefined();
    expect(colored(lines ?? [], 0)).toContain("local:keyword");
  });

  it("keeps the font-style bits the css-variables theme emits", async () => {
    const code = "**bold** and *italic*";
    await untilGrammarLoads("markdown", code);
    const spans = (highlightLines(code, "markdown") ?? []).flat();
    const boldSpan = spans.find((span) => span.text.includes("bold"));
    const italicSpan = spans.find((span) => span.text.includes("italic"));
    expect(boldSpan?.style.fontWeight).toBe("bold");
    expect(italicSpan?.style.fontStyle).toBe("italic");
  });

  it("ends bare Perl match patterns in list and expression contexts", async () => {
    await untilGrammarLoads("perl", "1;");
    const lines = highlightLines(PERL_SOURCE, "perl");
    expect(lines).toBeDefined();
    const source = lines ?? [];
    expect(colored(source, 0)).toEqual([
      "for:keyword",
      "my:keyword",
      "split:function",
      "/^---\\s*:string-expression",
      "$:keyword",
      "/:string-expression",
      "m:keyword",
    ]);
    expect(colored(source, 1)).toEqual([
      "print:function",
      "\"$1\\n\":string-expression",
      "if:keyword",
      "/^id:\\s*(\\S+)/:string-expression",
      "m:keyword",
    ]);
    expect(colored(source, 3)).toEqual(["my:keyword", "grep:function", "/x/:string-expression"]);
    expect(colored(source, 4)).toEqual([
      "my:keyword",
      "join:function",
      "\",\":string-expression",
      "/y/:string-expression",
    ]);
    expect(colored(source, 5)).toEqual(["my:keyword"]);
    expect(colored(source, 6)).toEqual([
      "return:keyword",
      "/done/:string-expression",
      "and:keyword",
      "/ok/:string-expression",
    ]);
    expect(colored(source, 7)).toEqual(["my:keyword", "/x/:string-expression", "/z/:string-expression"]);
    expect(colored(source, 8)).toEqual(["my:keyword", "->:keyword"]);
    expect(colored(source, 9)).toEqual(["my:keyword", "split:function", "//:string-expression"]);
    expect(colored(source, 10)).toEqual(["my:keyword", "=>:keyword", "/k/:string-expression"]);
    expect(colored(source, 11)).toEqual([
      "or:keyword",
      "/o/:string-expression",
      "not:keyword",
      "/n/:string-expression",
      "while:keyword",
      "/w/:string-expression",
      "until:keyword",
      "/u/:string-expression",
    ]);
    expect(colored(source, 12)).toEqual(["exit:keyword"]);
  });

  it("highlights Go with brace-bearing struct comments without hanging", async () => {
    await untilGrammarLoads("go", "package example");
    const lines = highlightLines(GO_SOURCE, "go");
    expect(lines).toBeDefined();
    const source = lines ?? [];
    expect(source.map((line) => line.map((span) => span.text).join("")).join("\n")).toBe(GO_SOURCE);
    const keyword = (...texts: string[]): string[] => texts.map((text) => `${text}:keyword`);
    expect(source.map((_, index) => colored(source, index))).toEqual([
      ["package:keyword", "example:function"],
      [],
      ["type:keyword", "Record:function", "struct:keyword"],
      [
        "// docs: {id} explains the ordinary field names for an example record ending here:comment",
      ],
      ["int:keyword"],
      [],
      [],
      ["type:keyword", "Inline:function", ...keyword("struct", "string", "int")],
      ["type:keyword", "Nested:function", ...keyword("struct", "map", "string", "struct", "struct", "int")],
      [
        "type:keyword",
        "OneLineFields:function",
        ...keyword("struct", "int", "chan<-", "struct", "string"),
        "sync:function",
        "Mutex:function",
      ],
      ["type:keyword", "SplitOneLine:function", ...keyword("struct", "int"), "B:function", "string:keyword"],
      [],
      [...keyword("var", "=", "struct", "string"), "Port:function", "int:keyword", "Tags:function", "string:keyword"],
      [],
      ["type:keyword", "Many:function", ...keyword("struct", ...Array<string>(24).fill("int"), "struct", "int")],
      ["type:keyword", "Open:function", "struct:keyword", ...Array<string>(47).fill("field:function")],
    ]);
  });
});

describe("code-highlight grammar patches", () => {
  it("patches the legacy Go struct-field rule and rejects a grammar without it", () => {
    const legacyRuleMatch = "(?<=\\{)([^\"/`\\s]+;?)";
    const legacyGo = {
      name: "go",
      scopeName: "source.go",
      patterns: [],
      repository: {
        struct_variables_types_fields: {
          patterns: [
            { include: "#struct_variable_types_fields_multi" },
            { match: legacyRuleMatch },
          ],
        },
      },
    } as unknown as LanguageRegistration;
    const other = {
      name: "go-embedded",
      scopeName: "source.go.embedded",
      patterns: [],
      repository: {},
    } as unknown as LanguageRegistration;
    const patched = patchGoGrammar([legacyGo, other]);
    expect(patched[1]).toBe(other);
    expect(legacyGo.repository.struct_variables_types_fields?.patterns?.[1]?.match).toBe(
      legacyRuleMatch,
    );
    expect(patched[0]?.repository.struct_variables_types_fields?.patterns?.[1]?.match).toBe(
      "(?:(?<=\\{)([^/\\`\"]*[^\\s/\\`\"])\\s*(?=\\}))",
    );
    expect(() =>
      patchGoGrammar([
        { name: "go", scopeName: "source.go", patterns: [], repository: {} } as unknown as LanguageRegistration,
      ]),
    ).toThrow("expected a Go grammar with struct_variables_types_fields to patch");
    expect(() =>
      patchGoGrammar([
        other,
        {
          name: "go",
          scopeName: "source.go",
          patterns: [],
          repository: { struct_variables_types_fields: { patterns: [] } },
        } as unknown as LanguageRegistration,
      ]),
    ).toThrow("expected exactly one Go struct-field rule to patch");
  });

  it("accepts the upstream fixed Go grammar unchanged", async () => {
    const { default: grammars } = await import("@shikijs/langs/go");
    const go = grammars.find((grammar) => grammar.name === "go");
    const fixedRule = go?.repository.struct_variables_types_fields?.patterns?.find(
      (rule) => typeof rule.match === "string" && rule.match.includes("([^\"/`]*"),
    );
    expect(fixedRule).toBeDefined();
    expect(patchGoGrammar(grammars)).toBe(grammars);
  });

  it("patches exactly the vendored Perl match rule and rejects a grammar without it", async () => {
    const { default: grammars } = await import("@shikijs/langs/perl");
    const other = {
      name: "perl-embedded",
      scopeName: "source.perl.embedded",
      patterns: [],
      repository: {},
    } as unknown as LanguageRegistration;
    const index = grammars.findIndex((grammar) => grammar.name === "perl");
    const before = grammars[index]?.patterns;
    const inputs = [...grammars, other];
    const patched = patchPerlGrammar(inputs);
    const changed = patched[index]?.patterns.flatMap((rule, at) =>
      rule === before?.[at] ? [] : [[before?.[at]?.begin, rule.begin]],
    );
    const words = [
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
    ]
      .map((word) => `[^\\w$@%&>:-]${word}|^${word}`)
      .join("|");
    expect(changed).toEqual([
      [
        "(?<=[\\&({|~]|if|unless|^)\\s*((/))",
        `(?<=[\\&({|~,!=]|=>|^|${words})\\s*((/))`,
      ],
    ]);
    expect(patched.map((grammar, at) => at === index || grammar === inputs[at])).toEqual(
      inputs.map(() => true),
    );
    expect(() =>
      patchPerlGrammar([
        { name: "perl", scopeName: "source.perl", patterns: [], repository: {} } as unknown as LanguageRegistration,
      ]),
    ).toThrow("expected exactly one Perl match rule to patch");
    expect(() =>
      patchPerlGrammar([
        other,
        { name: "perl", scopeName: "source.perl", patterns: [], repository: {} } as unknown as LanguageRegistration,
      ]),
    ).toThrow("expected exactly one Perl match rule to patch");
  });
});
