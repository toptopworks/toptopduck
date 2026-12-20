import { describe, expect, it } from "vitest";

import { CLI_TOOL_NAME_MAX_LEN, deriveCliToolName } from "../cli-tool-name";

// The pure name-derivation contract behind the CLI tool form's path picker
// (issue #1851): basename extraction, extension stripping, kebab folding,
// the backend length cap, and the empty return when nothing survives.
describe("deriveCliToolName (issue #1851)", () => {
  it("takes the basename from POSIX and Windows paths", () => {
    expect(deriveCliToolName("/usr/local/bin/pandoc")).toBe("pandoc");
    expect(deriveCliToolName("C:\\Tools\\pandoc.exe")).toBe("pandoc");
    expect(deriveCliToolName("C:/Program Files/My Tool/convert.cmd")).toBe(
      "convert",
    );
    expect(deriveCliToolName("pandoc")).toBe("pandoc");
  });

  it("strips the four Windows launcher extensions case-insensitively", () => {
    expect(deriveCliToolName("C:\\a\\tool.exe")).toBe("tool");
    expect(deriveCliToolName("C:\\a\\tool.EXE")).toBe("tool");
    expect(deriveCliToolName("C:\\a\\tool.cmd")).toBe("tool");
    expect(deriveCliToolName("C:\\a\\tool.Bat")).toBe("tool");
    expect(deriveCliToolName("C:\\a\\tool.PS1")).toBe("tool");
  });

  it("folds spaces, punctuation, and non-ASCII into single kebab hyphens", () => {
    expect(deriveCliToolName("/opt/My Cool Tool.exe")).toBe("my-cool-tool");
    expect(deriveCliToolName("/opt/foo_bar--baz")).toBe("foo-bar-baz");
    expect(deriveCliToolName("/opt/--leading-trailing--")).toBe(
      "leading-trailing",
    );
  });

  it("caps at the backend length limit without leaving a trailing hyphen", () => {
    // Literal 64 (not the constant): a drifted CLI_TOOL_NAME_MAX_LEN value
    // must turn this red, not ride along as the mirror's tripwire.
    expect(deriveCliToolName(`/opt/${"a".repeat(80)}`)).toHaveLength(64);
    expect(deriveCliToolName(`/opt/${"a".repeat(CLI_TOOL_NAME_MAX_LEN - 1)}-zz`))
      .toBe("a".repeat(CLI_TOOL_NAME_MAX_LEN - 1));
  });

  it("returns empty when no alphanumeric character survives", () => {
    expect(deriveCliToolName("C:\\Tools\\+++.exe")).toBe("");
    expect(deriveCliToolName("/opt/工具.exe")).toBe("");
  });
});
