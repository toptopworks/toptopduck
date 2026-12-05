import { useIntl } from "react-intl";
import { File, Folder, X } from "lucide-react";
import { CHIP_FACE, CHIP_REMOVE_BUTTON } from "./chip-face";

// Data chips (ADR-0157): the composer's display of the staged files and
// directories for THIS scope (the cold start's shell-held lists or a
// session's), isomorphic with ComposerSkillChips / ComposerQuoteChips
// (inline in the input area, the caret seats right after the last chip) and
// seated FIRST in the row -- the data is the question's input material ahead
// of the quote and skill staging. Directories render before files (the
// commit chain's ingest order: the directory leg runs before the file
// batch). Each chip is named -- a kind glyph + the path's basename, the full
// path on hover. Withdrawal rides the per-chip button and the Backspace at
// the draft start chain (the shell routes it: last skill, then last quote,
// then last file, then last directory -- reverse render order). Duplicate
// paths are absorbed at staging time, so the path is a stable key.
//
// The list is a ul with display:contents (the #993 invocation-chip
// precedent): each chip participates in the input row's flex wrap.

export type ComposerDataChipsProps = {
  /** Staged directory roots, in staging order. Empty renders nothing. */
  directories: readonly string[];
  /** Staged data-file paths, in staging order. Empty renders nothing. */
  files: readonly string[];
  /** Per-chip withdrawal dispatches. Absent = pure display. */
  onRemoveFile?: (path: string) => void;
  onRemoveDirectory?: (path: string) => void;
};

// The file name portion of a picked path (both separator styles -- Windows
// picks carry backslashes, POSIX paths forward slashes). Falls back to the
// whole path when neither separator is present. (Moved here from the retired
// pending-count chip in ComposerContextPanel.)
function baseName(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}

export function ComposerDataChips({
  directories,
  files,
  onRemoveFile,
  onRemoveDirectory,
}: ComposerDataChipsProps) {
  const intl = useIntl();
  if (directories.length === 0 && files.length === 0) return null;
  return (
    <ul
      className="contents"
      aria-label={intl.formatMessage({
        id: "composer.dataChips.listAria",
        defaultMessage: "Staged data",
      })}
    >
      {directories.map((path) => (
        <li key={`dir:${path}`} className={CHIP_FACE}>
          <Folder className="size-3.5 shrink-0" aria-hidden />
          <span className="truncate">{baseName(path)}</span>
          {onRemoveDirectory && (
            <button
              type="button"
              className={CHIP_REMOVE_BUTTON}
              aria-label={intl.formatMessage(
                {
                  id: "composer.dataChips.removeDirectory",
                  defaultMessage: "Remove directory: {name}",
                },
                { name: baseName(path) },
              )}
              onClick={() => onRemoveDirectory(path)}
            >
              <X className="size-3 shrink-0" aria-hidden />
            </button>
          )}
        </li>
      ))}
      {files.map((path) => (
        <li key={`file:${path}`} className={CHIP_FACE}>
          <File className="size-3.5 shrink-0" aria-hidden />
          <span className="truncate">{baseName(path)}</span>
          {onRemoveFile && (
            <button
              type="button"
              className={CHIP_REMOVE_BUTTON}
              aria-label={intl.formatMessage(
                {
                  id: "composer.dataChips.removeFile",
                  defaultMessage: "Remove file: {name}",
                },
                { name: baseName(path) },
              )}
              onClick={() => onRemoveFile(path)}
            >
              <X className="size-3 shrink-0" aria-hidden />
            </button>
          )}
        </li>
      ))}
    </ul>
  );
}
