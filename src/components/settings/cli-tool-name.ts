// Pure helpers for the CLI tool registration form (issue #1851).
// Non-component exports live here, not in CliToolForm.tsx, so the component
// file stays react-refresh-clean (the user-runtime-form pattern).

// Mirrors the backend's `cli_tools::config::NAME_MAX_LEN` (ADR-0108): the
// registration name is kebab-case and capped at 64 characters.
export const CLI_TOOL_NAME_MAX_LEN = 64;

const WINDOWS_EXTENSIONS = /\.(?:exe|cmd|bat|ps1)$/i;

/** Derive a registration name from a picked executable path (issue #1851).
 *  Only the basename feeds the name; the four Windows launcher extensions
 *  are stripped (case-insensitively), then the stem folds to lowercase kebab
 *  -- the shape the name field's own validation accepts -- and is capped at
 *  the backend's length limit. Returns "" when nothing alphanumeric survives
 *  (the caller leaves the name blank rather than inventing one). */
export function deriveCliToolName(path: string): string {
  const base = path.split(/[\\/]/).pop() ?? "";
  const stem = base.replace(WINDOWS_EXTENSIONS, "");
  return stem
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, CLI_TOOL_NAME_MAX_LEN)
    .replace(/-+$/, "");
}
