import { useRef, useState } from "react";
import { useIntl } from "react-intl";
import { FilePlus, FolderPlus, Plus } from "lucide-react";
import { pickDataDirectory, pickDataFiles } from "../dataset/pickDataFiles";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

// The composer "+" data menu (ADR-0083, issue #351; ADR-0156 adds the
// directory entry; ADR-0157 unifies both onto the staging). A single trigger
// opening a two-entry menu: the File entry keeps the direct multi-select
// file dialog, the Directory entry opens the directory picker. BOTH entries now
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

// While the menu is open Radix stamps data-state="open" on the trigger; the
// face keeps the transit wash (it reads as held, not just hovered). The glyph
// stays "+" -- the menu is an insert surface, not a modal the button toggles
// into a close command.
const TRIGGER_CLASS =
  "composer-context-trigger relative inline-flex size-9 items-center justify-center rounded-md border border-border bg-card text-foreground transition-colors hover:bg-transit data-[state=open]:bg-transit";

// The menu entry chrome: roomier than the shadcn default row so each entry
// carries its label and its right-aligned scope hint on one line (the
// dropdown's own padding carries the hit area, and app.css's [role=menuitem]
// baseline already sets the pointer hand).
const ITEM_CLASS = "flex items-center gap-2 rounded-md px-2.5 py-2";

// The right-aligned scope hint shares the row's trailing edge on both
// entries (the label keeps the front).
const HINT_CLASS = "ml-auto shrink-0 pl-4 text-xs text-muted-foreground";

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
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  // The panel is the composer card's twin (dsh posture): same width, left
  // edges flush, floating above the bar. Radix anchors to the trigger, so
  // the bar's geometry is measured on the trigger's press (pointer or key)
  // -- in the same event that flips the menu open, so the panel mounts
  // already seated in one commit -- and fed back as the content's width +
  // align offset. jsdom reports a zero rect -- the guard keeps the class
  // fallback (min-w-52) in tests instead of a 0px panel.
  const [menuGeometry, setMenuGeometry] = useState<{
    width: number;
    alignOffset: number;
    sideOffset: number;
  } | null>(null);

  function measureBar() {
    const trigger = triggerRef.current;
    const bar = trigger?.closest("form.question-bar");
    if (!trigger || !bar) return;
    const triggerRect = trigger.getBoundingClientRect();
    const barRect = bar.getBoundingClientRect();
    if (barRect.width <= 0) return;
    setMenuGeometry({
      width: barRect.width,
      alignOffset: Math.round(barRect.left - triggerRect.left),
      // Anchor is the trigger inside the card; lift the panel past the
      // whole bar's top edge (plus the 4px gap) so it floats ABOVE the
      // composer instead of over it.
      sideOffset: Math.round(triggerRect.top - barRect.top) + 4,
    });
  }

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
  // The panel names its group once (the header) and the rows carry short
  // labels + their scope hint, so the format coverage ("Parquet") is visible
  // before the file dialog opens. The start face's unified add-data entry
  // keeps the shared working-set ids (#1708): this is the menu's own
  // naming, not a vocabulary fork.
  const filesLabel = intl.formatMessage({
    id: "composer.dataMenu.file",
    defaultMessage: "File",
  });
  const filesHint = intl.formatMessage({
    id: "composer.dataMenu.fileHint",
    defaultMessage: "Supports CSV, Excel, JSON, Parquet",
  });
  const directoryLabel = intl.formatMessage({
    id: "composer.dataMenu.directory",
    defaultMessage: "Directory",
  });
  const directoryHint = intl.formatMessage({
    id: "composer.dataMenu.directoryHint",
    defaultMessage: "Parquet files in the folder, recursive",
  });

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          ref={triggerRef}
          className={TRIGGER_CLASS}
          aria-label={menuLabel}
          onPointerDown={measureBar}
          onKeyDown={measureBar}
        >
          <Plus className="size-4" aria-hidden />
        </button>
      </DropdownMenuTrigger>
      {/* The panel is the composer card's twin, so its radius follows the
          card's rounded-lg rather than the popover token's rounded-md
          (DESIGN.md) -- a deliberate, user-ruled match. */}
      <DropdownMenuContent
        side="top"
        align="start"
        alignOffset={menuGeometry?.alignOffset ?? 0}
        sideOffset={menuGeometry?.sideOffset ?? 4}
        style={menuGeometry ? { width: menuGeometry.width } : undefined}
        className="min-w-52 rounded-lg p-1.5"
      >
        <DropdownMenuLabel className="px-2.5 pt-1 pb-1 text-xs font-normal text-muted-foreground">
          {menuLabel}
        </DropdownMenuLabel>
        <DropdownMenuItem className={ITEM_CLASS} onSelect={() => void pickFiles()}>
          <FilePlus className="size-4" aria-hidden />
          <span>{filesLabel}</span>
          <span className={HINT_CLASS}>
            {filesHint}
          </span>
        </DropdownMenuItem>
        <DropdownMenuItem className={ITEM_CLASS} onSelect={() => void pickDirectory()}>
          <FolderPlus className="size-4" aria-hidden />
          <span>{directoryLabel}</span>
          <span className={HINT_CLASS}>
            {directoryHint}
          </span>
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
