import { useIntl } from "react-intl";
import { FilePlus, FolderPlus, Plus } from "lucide-react";
import { Button } from "../ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "../ui/dropdown-menu";
import { bareButtonReset } from "../../lib/buttonReset";
import { usePointerCloseIntent } from "../../lib/usePointerCloseIntent";
import { pickDataDirectory, pickDataFiles } from "./pickDataFiles";

// The title-row icon posture (the left sidebar's row-actions UX): one
// hover-revealed plus glyph (the sidebar's glyph weight -- h-3.5 w-3.5 at
// strokeWidth 2.5) in the pill-trigger chrome -- size-7 hit area, muted
// foreground, plain text hover. The reveal keys on the row hover, focus,
// AND the menu being open (data-[state=open]): the trigger stays visible
// while its menu is up, exactly the sidebar row-pill effect. REQUIRES an
// ancestor carrying the group class -- without it the trigger is
// permanently invisible to pointer users (keyboard focus still reveals it).
const ICON_ACTION_CLASS = `${bareButtonReset} flex size-7 items-center justify-center rounded-md text-muted-foreground opacity-0 transition-colors group-hover:opacity-100 focus-visible:opacity-100 data-[state=open]:opacity-100 hover:text-foreground focus-visible:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring disabled:cursor-progress disabled:opacity-50`;

// The start face's unified add-data entry (#1708): one file leg + one
// directory leg, the same behavior and the same execution-window lock in
// all three start postures. Two trigger shapes, both ONE trigger over the
// same two-item menu:
// - default: the labeled outline trigger (the all-empty card, where the
//   entry is a first-run user's only visible affordance);
// - icon: the hover-revealed section-title plus menu (the left sidebar's
//   row-actions effect), for the working-set section's title row.
// The file leg rides the pane's tracked ingestMany pipeline -- guided load,
// batch progress, error banner, and the queued posture all apply unchanged;
// the directory leg rides the pane's tracked directory verdict (ADR-0156's
// LoadOutcome routing). Both are the immediate face (ADR-0157's explicit
// right-sidebar complement): no staging, no commit chain, no seed-back --
// the error banner owns the failure face.
export function StartAddDataEntry({
  onAddFiles,
  onAddDirectory,
  disabled = false,
  icon = false,
}: {
  onAddFiles: (paths: string[]) => void;
  onAddDirectory: (path: string) => void;
  // The execution-window gate (ADR-0040): a turn or mutation in flight locks
  // both entries, same as the composer's + entry. The lock rides the
  // trigger -- a closed door locks the whole menu.
  disabled?: boolean;
  /** The section-title-row slot: the hover-revealed plus trigger instead of
   *  the labeled button. Requires a `.group` ancestor for the hover reveal;
   *  outside one the trigger stays pointer-invisible (focus-visible still
   *  shows it). */
  icon?: boolean;
}) {
  const intl = useIntl();
  // The row-actions menu's close classification (#1309): Radix re-focuses
  // the trigger on every close, right for keyboard but a stranded focus
  // ring after a pointer select.
  const closedByPointerRef = usePointerCloseIntent();
  const pickFiles = async () => {
    const paths = await pickDataFiles(intl);
    if (paths.length === 0) return;
    onAddFiles(paths);
  };
  const pickDirectory = async () => {
    const path = await pickDataDirectory();
    if (path === null) return;
    onAddDirectory(path);
  };

  const menuLabel = intl.formatMessage({
    id: "composer.contextPanel.menuTitle",
    defaultMessage: "Add data",
  });
  const filesLabel = intl.formatMessage({
    id: "workingSet.addData.file",
    defaultMessage: "Add data file",
  });
  const directoryLabel = intl.formatMessage({
    id: "workingSet.addData.directory",
    defaultMessage: "Add data directory",
  });
  const items = (
    <>
      <DropdownMenuItem onSelect={() => void pickFiles()}>
        <FilePlus aria-hidden />
        {filesLabel}
      </DropdownMenuItem>
      <DropdownMenuItem onSelect={() => void pickDirectory()}>
        <FolderPlus aria-hidden />
        {directoryLabel}
      </DropdownMenuItem>
    </>
  );

  if (icon) {
    return (
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button
            type="button"
            aria-label={menuLabel}
            disabled={disabled}
            className={ICON_ACTION_CLASS}
          >
            <Plus className="h-3.5 w-3.5" aria-hidden strokeWidth={2.5} />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align="end"
          aria-label={menuLabel}
          onCloseAutoFocus={(e) => {
            if (closedByPointerRef.current) e.preventDefault();
          }}
        >
          {items}
        </DropdownMenuContent>
      </DropdownMenu>
    );
  }

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button type="button" variant="outline" size="sm" disabled={disabled}>
          {menuLabel}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" aria-label={menuLabel}>
        {items}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
