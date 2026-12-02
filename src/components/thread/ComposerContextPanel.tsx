import { useIntl } from "react-intl";
import { FilePlus, FolderPlus, Plus } from "lucide-react";
import { pickDataDirectory, pickDataFiles } from "../dataset/pickDataFiles";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

// The composer "+" data menu (ADR-0083, issue #351; ADR-0156 adds the
// directory entry; ADR-0157 unifies both onto the staging). A single trigger
// opening a two-entry menu: "Add data file" keeps the direct multi-select
// file dialog, "Add data directory" opens the directory picker. BOTH entries now
// STAGE -- the pick lands as chips on the composer's data staging (cold
// start's shell-held lists or the active session's), ingested at the commit
// boundary. The retired shapes: the session-only directory entry with its
// visible reason copy (ADR-0156 D2's cold-start face unlocked via staging),
// the add-side `loading` lock (staging is zero-IPC -- the execution-window
// gate converged to the commit boundary), and the cold-start pending count
// chip (replaced by the named chips, ADR-0157).

// The MCP trigger chip is retired (ADR-0106), and the Skills trigger chip
// retired with the mount popover (#962 -- the "/" and "$" pickers stay the
// only explicit skill channels). The retired standalone source entry (the
// right-sidebar-hero FileDropzone button) moved here (ADR-0083).

const TRIGGER_CLASS =
  "composer-context-trigger relative inline-flex size-9 items-center justify-center rounded-md border border-border bg-card text-foreground transition-colors hover:bg-transit";

// The menu entry chrome: the icon + label read as one compact row (the
// dropdown's own padding carries the hit area, and app.css's [role=menuitem]
// baseline already sets the pointer hand).
const ITEM_CLASS = "flex items-center gap-2";

export type ComposerContextPanelProps = {
  /** Stage the picked data-file paths onto the composer's data staging
   *  (ADR-0157): cold start stages onto the shell-held lists, an active
   *  session onto its own slot. Ingest happens at the commit boundary. */
  onStageFiles: (paths: string[]) => void;
  /** Stage the picked directory root onto the composer's data staging
   *  (ADR-0157): enabled in BOTH postures now -- the cold-start face
   *  ADR-0156 D2 deferred to staging rides the first submit's commit chain. */
  onStageDirectory: (path: string) => void;
};

export function ComposerContextPanel({
  onStageFiles,
  onStageDirectory,
}: ComposerContextPanelProps) {
  const intl = useIntl();

  async function pickFiles() {
    const paths = await pickDataFiles(intl);
    if (paths.length === 0) return;
    onStageFiles(paths);
  }

  async function pickDirectory() {
    const path = await pickDataDirectory();
    if (path === null) return;
    onStageDirectory(path);
  }

  const menuLabel = intl.formatMessage({
    id: "composer.contextPanel.menuTitle",
    defaultMessage: "Add data",
  });
  // The item labels share the working-set domain's vocabulary (#1708): the
  // start face's unified add-data entry formats the same ids.
  const filesLabel = intl.formatMessage({
    id: "workingSet.addData.file",
    defaultMessage: "Add data file",
  });
  const directoryLabel = intl.formatMessage({
    id: "workingSet.addData.directory",
    defaultMessage: "Add data directory",
  });

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button type="button" className={TRIGGER_CLASS} aria-label={menuLabel}>
          <Plus className="size-4" aria-hidden />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start">
        <DropdownMenuItem className={ITEM_CLASS} onSelect={() => void pickFiles()}>
          <FilePlus className="size-4" aria-hidden />
          {filesLabel}
        </DropdownMenuItem>
        <DropdownMenuItem className={ITEM_CLASS} onSelect={() => void pickDirectory()}>
          <FolderPlus className="size-4" aria-hidden />
          {directoryLabel}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
