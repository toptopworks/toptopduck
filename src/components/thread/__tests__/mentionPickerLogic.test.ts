import { describe, expect, it } from "vitest";

import type { MentionDatasetRow } from "../../../types/dataset";
import {
  detectMentionTrigger,
  filterMentionRows,
  insertMention,
  readMentionQuery,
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

describe("readMentionQuery", () => {
  const trigger = { triggerIndex: 3 };

  it("returns the text between the trigger and the caret", () => {
    expect(readMentionQuery("对比 @sa", trigger, 6)).toBe("sa");
  });

  it("closes when the trigger is deleted or the caret moves before it", () => {
    expect(readMentionQuery("对比 xsa", trigger, 6)).toBeNull();
    expect(readMentionQuery("对比 @sa", trigger, 3)).toBeNull();
  });

  it("closes when the query region crosses a newline", () => {
    expect(readMentionQuery("对比 @sa\nles", trigger, 9)).toBeNull();
  });
});

describe("filterMentionRows", () => {
  const rows = [row("sales", "Sales 2024"), row("orders", "Orders")];

  it("matches the display label and the reference name, case-insensitively", () => {
    expect(filterMentionRows(rows, "2024")).toEqual([rows[0]]);
    expect(filterMentionRows(rows, "ORD")).toEqual([rows[1]]);
  });

  it("matches everything on an empty query", () => {
    expect(filterMentionRows(rows, "  ")).toEqual(rows);
  });
});

describe("insertMention", () => {
  it("replaces the trigger span and lands the caret after the token", () => {
    expect(insertMention("对比 @sa", 3, 6, "sales")).toEqual({
      value: "对比 @sales",
      cursor: 9,
    });
  });

  it("adds a space only when further text follows", () => {
    expect(insertMention("@sa和 @orders", 0, 3, "sales")).toEqual({
      value: "@sales 和 @orders",
      cursor: 7,
    });
    expect(insertMention("@sa orders", 0, 3, "sales")).toEqual({
      value: "@sales orders",
      cursor: 6,
    });
  });
});
