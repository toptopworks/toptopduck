import { describe, expect, it } from "vitest";

import type { MentionDatasetRow } from "../../../types/dataset";
import {
  datasetCandidate,
  detectMentionContext,
  detectMentionTrigger,
  fileCandidate,
  filterMentionRows,
  insertMention,
  mentionRowInsertion,
  readMentionQuery,
  stripReferenceQuotes,
  type MentionRow,
} from "../mentionPickerLogic";

function row(
  reference_name: string,
  display_name = reference_name,
): MentionDatasetRow {
  return {
    reference_name,
    display_name,
    provenance: "uploaded",
    is_active: false,
    file_missing: false,
  };
}

function dataset(reference_name: string, display_name = reference_name): MentionRow {
  return datasetCandidate(row(reference_name, display_name));
}

function file(path: string, name = path, is_dir = false): MentionRow {
  return fileCandidate({ path, name, is_dir });
}

describe("detectMentionTrigger (ADR-0160 D6: token boundary)", () => {
  it("opens at the text start", () => {
    expect(detectMentionTrigger("@", 1)).toEqual({ triggerIndex: 0 });
  });

  it("opens after whitespace inside a sentence", () => {
    expect(detectMentionTrigger("对比 @", 4)).toEqual({ triggerIndex: 3 });
  });

  it("opens after a newline", () => {
    expect(detectMentionTrigger("hi\n@", 4)).toEqual({ triggerIndex: 3 });
  });

  it("never opens after a word character (email-like text)", () => {
    expect(detectMentionTrigger("foo@bar", 7)).toBeNull();
    expect(detectMentionTrigger("foo@", 4)).toBeNull();
  });

  it("ignores other characters and a caret before the text", () => {
    expect(detectMentionTrigger("x", 1)).toBeNull();
    expect(detectMentionTrigger("@", 0)).toBeNull();
  });
});

describe("detectMentionContext (ADR-0160 D6: reopen on the token)", () => {
  it("reopens when the separator after a directory pick is deleted", () => {
    // `@dir/ ` minus its trailing space.
    expect(detectMentionContext("@dir/", 5)).toEqual({ triggerIndex: 0 });
  });

  it("reopens inside a sentence at a token boundary", () => {
    expect(detectMentionContext("看 @dir/", 7)).toEqual({ triggerIndex: 2 });
  });

  it("reopens a quoted path that still owns the caret", () => {
    expect(detectMentionContext("@\"my dir/\"", 10)).toEqual({ triggerIndex: 0 });
    expect(detectMentionContext("@\"my dir/", 9)).toEqual({ triggerIndex: 0 });
  });

  it("never reopens an email-like token or prose after a completed one", () => {
    expect(detectMentionContext("foo@bar", 7)).toBeNull();
    expect(detectMentionContext("@sales 和", 8)).toBeNull();
    expect(detectMentionContext("@\"my dir\" 和", 11)).toBeNull();
  });

  it("ignores an empty region, a missing token, and moves to the caret's line", () => {
    expect(detectMentionContext("@", 1)).toBeNull();
    expect(detectMentionContext("plain", 5)).toBeNull();
    expect(detectMentionContext("hi\n@dir/", 8)).toEqual({ triggerIndex: 3 });
  });
});

describe("readMentionQuery", () => {
  const trigger = { triggerIndex: 3 };

  it("returns the text between the trigger and the caret", () => {
    expect(readMentionQuery("对比 @sa", trigger, 6)).toBe("sa");
  });

  it("keeps spaces (a path query may name a directory)", () => {
    expect(readMentionQuery("对比 @my notes", trigger, 12)).toBe("my notes");
  });

  it("closes when the trigger is deleted or the caret moves before it", () => {
    expect(readMentionQuery("对比 xsa", trigger, 6)).toBeNull();
    expect(readMentionQuery("对比 @sa", trigger, 3)).toBeNull();
  });

  it("closes when the query region crosses a newline", () => {
    expect(readMentionQuery("对比 @sa\nles", trigger, 9)).toBeNull();
  });
});

describe("mentionRowInsertion (ADR-0160 D4)", () => {
  it("inserts a dataset's reference name verbatim", () => {
    expect(mentionRowInsertion(dataset("sales"))).toBe("sales");
  });

  it("inserts a relative file path, quoting whitespace", () => {
    expect(mentionRowInsertion(file("src/main.ts", "main.ts"))).toBe(
      "src/main.ts",
    );
    expect(mentionRowInsertion(file("docs/My Notes.md", "My Notes.md"))).toBe(
      "\"docs/My Notes.md\"",
    );
  });

  it("appends a trailing slash to directories, inside the quotes", () => {
    expect(mentionRowInsertion(file("src", "src", true))).toBe("src/");
    expect(mentionRowInsertion(file("my dir", "my dir", true))).toBe(
      "\"my dir/\"",
    );
  });
});

describe("stripReferenceQuotes (the search needle for quoted insertions)", () => {
  it("drops the insertion's quote boundary and surrounding whitespace", () => {
    expect(stripReferenceQuotes("\"my dir/\"")).toBe("my dir/");
    expect(stripReferenceQuotes(" \"my dir/\" ")).toBe("my dir/");
    expect(stripReferenceQuotes("src/main.ts")).toBe("src/main.ts");
    // An open quote (still being typed) keeps its inner text.
    expect(stripReferenceQuotes("\"my dir/")).toBe("my dir/");
  });

  it("a lone quote degrades to an empty needle that still matches", () => {
    expect(stripReferenceQuotes("\"")).toBe("");
  });
});

describe("filterMentionRows", () => {
  const rows = [
    dataset("sales", "Sales 2024"),
    file("src/main.ts", "main.ts"),
    file("docs/My Notes.md", "My Notes.md"),
  ];

  it("matches dataset display labels and reference names, case-insensitively", () => {
    expect(filterMentionRows(rows, "2024")).toEqual([rows[0]]);
    expect(filterMentionRows(rows, "SAL")).toEqual([rows[0]]);
  });

  it("matches file basenames and relative paths, case-insensitively", () => {
    expect(filterMentionRows(rows, "MAIN")).toEqual([rows[1]]);
    expect(filterMentionRows(rows, "docs/")).toEqual([rows[2]]);
  });

  it("matches everything on an empty query", () => {
    expect(filterMentionRows(rows, "  ")).toEqual(rows);
  });
});

describe("insertMention", () => {
  it("replaces the trigger span and lands the caret after the token and space", () => {
    expect(
      insertMention("对比 @sa", 3, 6, mentionRowInsertion(dataset("sales"))),
    ).toEqual({
      value: "对比 @sales ",
      cursor: 10,
    });
  });

  it("inserts a quoted path with spaces", () => {
    expect(
      insertMention(
        "看 @ma",
        2,
        5,
        mentionRowInsertion(file("docs/My Notes.md", "My Notes.md")),
      ),
    ).toEqual({
      value: "看 @\"docs/My Notes.md\" ",
      cursor: 22,
    });
  });

  it("leaves one trailing space without doubling existing whitespace", () => {
    expect(insertMention("@sa和 @orders", 0, 3, "sales")).toEqual({
      value: "@sales 和 @orders",
      cursor: 7,
    });
    expect(insertMention("@sa orders", 0, 3, "sales")).toEqual({
      value: "@sales orders",
      cursor: 6,
    });
    // At the end of the draft the separator still lands, so the next typed
    // word starts apart from the token.
    expect(insertMention("@sa", 0, 3, "sales")).toEqual({
      value: "@sales ",
      cursor: 7,
    });
  });
});
