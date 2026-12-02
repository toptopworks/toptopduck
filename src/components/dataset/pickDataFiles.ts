import { open } from "@tauri-apps/plugin-dialog";
import type { IntlShape } from "react-intl";
import { log } from "../../lib/log";

// Every extension the ingest pipeline accepts: xlsx rides along because
// multi-sheet workbooks park on the guided-load dock inside handleIngestMany.
// (The per-row REPLACE picker in WorkingSetList keeps its own shorter list --
// that backend path is structured-only and deliberately excludes xlsx.)
export const DATA_FILE_EXTENSIONS = ["csv", "parquet", "json", "jsonl", "ndjson", "xlsx"];

// The add-data-file picker shared by the composer's + entry and the working
// set's empty-state card (issue #792): multiple selection over the one
// "Data files" filter, a cancelled picker resolves to an empty array so the
// caller no-ops.
export async function pickDataFiles(intl: IntlShape): Promise<string[]> {
  let selected;
  try {
    selected = await open({
      multiple: true,
      filters: [
        {
          name: intl.formatMessage({ id: "workingSet.fileFilter", defaultMessage: "Data files" }),
          extensions: DATA_FILE_EXTENSIONS,
        },
      ],
    });
  } catch (e) {
    // A bridge failure has no panel channel at pick time -- the picker runs
    // before any ingest, so the pane's banner cannot see it. Log it and
    // resolve as a cancel; this keeps the rejection from surfacing as an
    // unhandled one in every caller.
    log.error("pickDataFiles", "data-file dialog failed", e);
    return [];
  }
  return typeof selected === "string" ? [selected] : selected ?? [];
}

// The add-directory picker (ADR-0156): single directory-root semantics -- the
// dataset's definition is exactly this root plus the fixed recursive parquet
// glob. A cancelled picker resolves to null so the caller no-ops.
export async function pickDataDirectory(): Promise<string | null> {
  let selected;
  try {
    selected = await open({ directory: true, multiple: false });
  } catch (e) {
    // Same pick-time ceiling as pickDataFiles: log and resolve as a cancel.
    log.error("pickDataDirectory", "directory dialog failed", e);
    return null;
  }
  return typeof selected === "string" ? selected : null;
}

// The window drop's kind classifier (ADR-0157): the staging has two kind
// slots (files / directories) and the OS drop event carries bare paths with
// no kind info, so classification rides extension membership in the
// accepted list -- the same list the ingest pipeline dispatches by. Ceiling:
// a directory whose name carries a data extension misroutes to the file
// slot (fails at ingest like today's whole-path ingestFile error), and an
// unsupported-extension file misroutes to the directory slot (fails with
// the no-parquet banner) -- both misroutes land in the same error-banner
// failure shape the old router had; a stat probe IPC is the upgrade path if
// the Rust face ever reopens (none exists today).
export function partitionDroppedPaths(
  paths: string[],
): { files: string[]; directories: string[] } {
  const extensions = new Set(DATA_FILE_EXTENSIONS);
  const files: string[] = [];
  const directories: string[] = [];
  for (const path of paths) {
    const dot = path.lastIndexOf(".");
    const slash = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
    const ext = dot > slash ? path.slice(dot + 1).toLowerCase() : "";
    if (ext !== "" && extensions.has(ext)) files.push(path);
    else directories.push(path);
  }
  return { files, directories };
}
