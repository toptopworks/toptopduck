import { useIntl } from "react-intl";
import { FilePlus, FolderPlus, Plus, X } from "lucide-react";
import { pickDataDirectory, pickDataFiles } from "../dataset/pickDataFiles";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

// The composer "+" data menu (ADR-0083, issue #351; ADR-0156 adds the
// directory entry). A single trigger opening a two-entry menu: "Add files"
// keeps the direct multi-select file dialog (behavior unchanged), "Add data
// directory" opens the directory picker and routes the single root to the
// session's reference-form ingest. The MCP trigger chip is retired
// (ADR-0106), and the Skills trigger chip retired with the mount popover
// (#962 -- the "/" and "$" pickers stay the only explicit skill channels).
//
// The retired standalone source entry (the right-sidebar-hero FileDropzone
// button) moved here; window-level drag-and-drop stays untouched (App's
// single listener, ADR-0061), and the ingest pipeline + source lifecycle
// events (ADR-0040) are unchanged -- onIngestFiles routes through
// useIngestFlow's handleIngestMany.
//
// Cold start (ADR-0092 Decision 6, #500): file picks do NOT ingest
// immediately -- the shell accumulates them in its pending file list and the
// first submit carries the list onto the minted session. pendingFiles
// renders that queue as a compact count chip beside the "+" button (file
// names in the tooltip, X clears the whole queue) so the queued state is
// visible instead of silent. Session-active bars omit the chip (pendingFiles
// is undefined). The directory entry is session-only in v1 (ADR-0156 D2:
// the reference-form face is session-private, and a pending-directory queue
// does not exist) -- it renders disabled on the cold-start bar and the
// routing callback no-ops there.

const TRIGGER_CLASS =
  "composer-context-trigger relative inline-flex size-9 items-center justify-center rounded-md border border-border bg-card text-foreground transition-colors hover:bg-transit disabled:pointer-events-none disabled:opacity-50";

// The pending-queue chip chrome: the muted surface + small text match the
// composer's trigger chips; max-w keeps a long queue from stretching the
// toolbar row (the tooltip carries every name).
const PENDING_CHIP_CLASS =
  "composer-context-pending inline-flex max-w-40 items-center gap-1 rounded-md border border-border bg-muted px-1.5 py-0.5 text-xs text-muted-foreground";

// The menu entry chrome: the icon + label read as one compact row (the
// dropdown's own padding carries the hit area, and app.css's [role=menuitem]
// baseline already sets the pointer hand).
const ITEM_CLASS = "flex items-center gap-2";

export type ComposerContextPanelProps = {
  /** Hand the picked paths to the ingest pipeline (useIngestFlow's
   *  handleIngestMany when a session is active) or to the shell-level pending
   *  file list on the cold-start bar (ADR-0092 / #500). */
  onIngestFiles: (paths: string[]) => void;
  /** Hand the picked directory root to the session's reference-form ingest
   *  (useIngestFlow's handleIngestDirectory). No-op on the cold-start bar
   *  (the entry renders disabled there). */
  onIngestDirectory: (path: string) => void;
  /** The session is mid-turn or mid-mutation: file additions are gated off
   *  (same gate the retired FileDropzone honored). */
  loading: boolean;
  /** Cold-start draft mode (#500): the shell-held pending file list queued
   *  for the first submit. Undefined when a session is active (the chip never
   *  renders there). */
  pendingFiles?: string[];
  /** Clear the whole pending file list (the chip's X affordance). */
  onClearPendingFiles?: () => void;
};

export function ComposerContextPanel({
  onIngestFiles,
  onIngestDirectory,
  loading,
  pendingFiles,
  onClearPendingFiles,
}: ComposerContextPanelProps) {
  const intl = useIntl();

  async function pickFiles() {
    const paths = await pickDataFiles(intl);
    if (paths.length === 0) return;
    onIngestFiles(paths);
  }

  async function pickDirectory() {
    const path = await pickDataDirectory();
    if (path === null) return;
    onIngestDirectory(path);
  }

  const menuLabel = intl.formatMessage({
    id: "composer.contextPanel.menuTitle",
    defaultMessage: "Add data",
  });
  const filesLabel = intl.formatMessage({
    id: "composer.contextPanel.filesTitle",
    defaultMessage: "Add files",
  });
  const directoryLabel = intl.formatMessage({
    id: "composer.contextPanel.addDirectory",
    defaultMessage: "Add data directory",
  });
  // v1 is session-private (ADR-0156 D2): the directory entry exists only on
  // a session-active bar. The reason rides as a visible sub-line on the
  // entry itself -- a title tooltip would never fire, because the disabled
  // item ignores pointer events.
  const directoryDisabledNote = intl.formatMessage({
    id: "composer.contextPanel.addDirectorySessionOnly",
    defaultMessage: "Available once a session has started",
  });
  const isColdStart = pendingFiles !== undefined;

  const pendingCount = pendingFiles?.length ?? 0;
  const pendingLabel =
    pendingCount > 0
      ? intl.formatMessage(
          {
            id: "composer.contextPanel.pendingFilesLabel",
            defaultMessage: "{count} files queued for the next session",
          },
          { count: pendingCount },
        )
      : null;

  return (
    <>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button type="button" className={TRIGGER_CLASS} disabled={loading} aria-label={menuLabel}>
            <Plus className="size-4" aria-hidden />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start">
          <DropdownMenuItem className={ITEM_CLASS} onSelect={() => void pickFiles()}>
            <FilePlus className="size-4" aria-hidden />
            {filesLabel}
          </DropdownMenuItem>
          <DropdownMenuItem
            className={ITEM_CLASS}
            disabled={isColdStart}
            onSelect={() => void pickDirectory()}
          >
            <FolderPlus className="size-4" aria-hidden />
            <span className="flex min-w-0 flex-col">
              <span>{directoryLabel}</span>
              {isColdStart && (
                <span className="text-muted-foreground text-xs">
                  {directoryDisabledNote}
                </span>
              )}
            </span>
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      {pendingCount > 0 && pendingLabel !== null && (
        <span
          className={PENDING_CHIP_CLASS}
          aria-label={pendingLabel}
          title={(pendingFiles ?? []).map(baseName).join(", ")}
        >
          <span className="truncate">{pendingCount}</span>
          <button
            type="button"
            className="hover:text-foreground rounded-sm p-0.5 transition-colors"
            aria-label={intl.formatMessage({
              id: "composer.contextPanel.clearPendingFiles",
              defaultMessage: "Clear queued files",
            })}
            onClick={() => onClearPendingFiles?.()}
          >
            <X className="size-3" aria-hidden />
          </button>
        </span>
      )}
    </>
  );
}

// The file name portion of a picked path (both separator styles -- Windows
// picks carry backslashes, POSIX paths forward slashes). Falls back to the
// whole path when neither separator is present.
function baseName(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}
