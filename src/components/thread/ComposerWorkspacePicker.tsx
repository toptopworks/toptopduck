import { useState } from "react";
import { useIntl } from "react-intl";
import { useQuery } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { Check, ChevronDown, FolderClosed, FolderX, Plus, Search } from "lucide-react";

import { cn } from "@/lib/utils";
import { isInvalidWorkspaceName } from "@/lib/workspaceName";
import { createWorkspace, listWorkspaces } from "../../api";
import { workspaceKeys } from "../../session/queryKeys";
import { Button } from "../ui/button";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../ui/dialog";
import { Input } from "../ui/input";
import { Popover, PopoverContent, PopoverTrigger } from "../ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "../ui/tooltip";
import { LABEL_HIDE_NARROW } from "./composer-visual";

// The session-creation workspace selector (ADR-0137/0138, issue #1384): the
// muted strip pressed against the composer card's underside that picks the
// workspace the NEXT minted session binds.
// Two states (issue #1384): unbound shows the "Select workspace" prompt and
// the popover offers the recent list + a folder browse; bound shows the
// workspace's label (never its full path) and the popover additionally
// offers "No workspace" -- the undo back to the default lazy mint. The
// selection is shell-held pending state, consumed ONCE by createSession's
// directory parameter at the mint and reset to unbound afterwards; an
// unbound submit keeps the pre-#1384 behavior (lazy mint at the first disk
// need). Same-den continuation rides the recent list's first row -- the
// registry's LRU head.
//
// The recent list is the registry's LRU view, client-filtered on `exists`
// and `explicit` (the backend listing is unfiltered since issue #1392);
// unfiltered this surface slices the top 10 (older workspaces resurface
// through the browse). The `explicit` filter drops the App's lazily-minted
// default workspaces -- their directory tail is a machine timestamp, not a
// face a user ever picked (the same filter the sidebar section and the tray
// suffix use). Each popover open refetches -- every session bind or mint
// changes the LRU order.
//
// The floating layer's content (issue #1393): a search box riding the same
// scroll band as the list (typing widens the data face to the full explicit,
// still-existing set -- the second recall channel for older workspaces; the
// untyped view keeps the top 10 cap), row faces aligned to the reference product (folder icon
// leading, accent check trailing, the selected row on the accent pair), and
// a "New workspace" entry that closes the layer and opens a naming MODAL
// (the reference product's create flow): creating mints the named directory
// immediately (backend command) and seats it as the pending selection; an
// existing same-name directory selects it. The search term resets on every
// layer close; the modal owns its name/error state and resets on its own
// close.

/** The popover's display cap (issue #1384): the registry stores everything,
 *  the floating layer shows the freshest 10. */
const RECENT_LIMIT = 10;

/** The shared face of the layer's full-width entries -- the list rows and
 *  the fixed actions (new workspace, browse, no workspace); the rows add
 *  the selected accent pair on top. The hover/selected block lines up with
 *  the search box -- 8px off the rim on both sides: the list (ul) and the
 *  fixed-actions wrapper inset it, with the permanent gutter completing the
 *  right side inside the band. */
const ENTRY_CLASS =
  "flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-sm outline-none hover:bg-transit focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring";

/** The shell-held pending selection: the directory to bind at the next
 *  mint, plus its display label (the browse face derives the tail here --
 *  the backend projects the same derivation for list rows). */
export type PendingWorkspace = {
  path: string;
  label: string;
};

/** A picked directory's display name: the final path segment, separator-
 *  agnostic (the backend's canonical spelling is OS-native). Unexported:
 *  the browse flow and the search matcher are its only consumers
 *  (react-refresh keeps the module component-only). */
function workspaceTail(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

/** The verbatim UNC prefix: `\\?\UNC\` drops to the plain `\\server\share`
 *  spelling; any other `\\?\` prefix drops to its naked drive path. */
const VERBATIM_UNC_PREFIX = "\\\\?\\UNC\\";

/** The display face of a canonical registry path: Windows canonicalize
 *  prefixes verbatim paths with `\\?\`, which is a machine spelling, not
 *  something to show. Display-only -- the wire path stays the binding
 *  identity. The UNC check is case-insensitive: Win32 emits the segment
 *  uppercase, but the display layer should not depend on that. */
function workspaceDisplayPath(path: string): string {
  if (
    path.slice(0, VERBATIM_UNC_PREFIX.length).toLowerCase() ===
    VERBATIM_UNC_PREFIX.toLowerCase()
  ) {
    return `\\\\${path.slice(VERBATIM_UNC_PREFIX.length)}`;
  }
  return path.replace(/^\\\\\?\\/, "");
}

/** The search matcher (issue #1393): the display label (the record's title
 *  or the derived tail) or the path's tail segment, case-insensitive. */
function rowMatches(w: { path: string; label: string }, needle: string): boolean {
  return (
    w.label.toLowerCase().includes(needle) ||
    workspaceTail(w.path).toLowerCase().includes(needle)
  );
}

export function ComposerWorkspacePicker({
  value,
  onChange,
}: {
  /** The current pending selection; null = the default lazy mint. */
  value: PendingWorkspace | null;
  onChange: (next: PendingWorkspace | null) => void;
}) {
  const intl = useIntl();
  const [openState, setOpenState] = useState(false);
  const [query, setQuery] = useState("");
  const [modalOpen, setModalOpen] = useState(false);
  const [nameInput, setNameInput] = useState("");
  const [createError, setCreateError] = useState<string | null>(null);

  const { data } = useQuery({
    queryKey: workspaceKeys.all(),
    queryFn: listWorkspaces,
    // Only the open popover needs the rows; every open refetches so the
    // LRU order reflects the latest bind/mint. The app default is
    // staleTime: Infinity (ADR-0051 -- invalidate after mutations); the
    // sidebar section's mutations and the App's mint path invalidate this
    // key explicitly (issue #1392), but the query still opts itself out so
    // every mount is fresh regardless.
    enabled: openState,
    staleTime: 0,
  });
  const recent = (data?.workspaces ?? []).filter(
    (w) => w.exists && w.explicit,
  );
  // The typed view widens to the full explicit, still-existing set (issue
  // #1393's second recall channel -- the implicit date workspaces stay out
  // of both views, and so do dangling records); the untyped view keeps the
  // top-10 cap.
  const trimmedQuery = query.trim().toLowerCase();
  const visible = trimmedQuery
    ? recent.filter((w) => rowMatches(w, trimmedQuery))
    : recent.slice(0, RECENT_LIMIT);

  // The naming guard, mirrored from the backend (which re-validates as the
  // trust boundary): the shared guard (issue #1392 -- one copy for the
  // selector's create modal and the sidebar's rename modal).
  const trimmedName = nameInput.trim();
  const nameInvalid = isInvalidWorkspaceName(trimmedName);

  // A layer close resets the transient faces (issue #1393): the search term
  // never survives into the next open. The naming modal owns its name/error
  // state separately and resets on its own close.
  function handleOpenChange(next: boolean) {
    setOpenState(next);
    if (!next) {
      setQuery("");
    }
  }

  // The naming modal's close (cancel, escape, overlay, or a successful
  // create) clears the draft and the backend refusal -- a reopen starts
  // clean.
  function handleModalOpenChange(next: boolean) {
    setModalOpen(next);
    if (!next) {
      setNameInput("");
      setCreateError(null);
    }
  }

  async function browse() {
    const picked = await open({ directory: true });
    // null = cancelled; the multi-select shapes never arise (no `multiple`).
    if (typeof picked === "string") {
      onChange({ path: picked, label: workspaceTail(picked) });
      handleOpenChange(false);
    }
  }

  async function createNamed() {
    setCreateError(null);
    try {
      const w = await createWorkspace(trimmedName);
      onChange(w);
      handleModalOpenChange(false);
    } catch (e) {
      // The guard above already rejects the frontend-checkable shapes; this
      // is the backend's refusal (the trust boundary), surfaced inline.
      setCreateError(e instanceof Error ? e.message : String(e));
    }
  }

  return (
    <>
      <Popover open={openState} onOpenChange={handleOpenChange}>
        <PopoverTrigger asChild>
          <button
            type="button"
            aria-label={value
              ? intl.formatMessage(
                  {
                    id: "composer.workspace.triggerAria",
                    defaultMessage: "Workspace: {label}",
                  },
                  { label: value.label },
                )
              : intl.formatMessage({
                  id: "composer.workspace.select",
                  defaultMessage: "Select workspace",
                })}
            // One ghost face for BOTH states (issue #1393 follow-up, user
            // 2026-10-25): muted text, no border or surface -- the quiet
            // footer-entry family. The bound state carries no accent surface;
            // the workspace's label itself (vs the "Select workspace"
            // prompt) marks that the selection is set.
            className={cn(
              "inline-flex h-8 items-center gap-1.5 rounded-md px-2 text-sm text-muted-foreground transition-colors hover:text-foreground",
              LABEL_HIDE_NARROW,
            )}
          >
            <FolderClosed className="size-4 shrink-0" aria-hidden />
            <span className="truncate">
              {value
                ? value.label
                : intl.formatMessage({
                    id: "composer.workspace.select",
                    defaultMessage: "Select workspace",
                  })}
            </span>
            <ChevronDown className="size-3.5 shrink-0 opacity-70" aria-hidden />
          </button>
        </PopoverTrigger>
        <PopoverContent
          align="start"
          // No horizontal panel padding (the reference product's shape): the
          // scroll band spans to the panel edges so the scrollbar docks on
          // the rim like the session pane's edge-docked containers, and the
          // rows/search box carry their own px-2 -- the breathing room sits
          // inside the scrollbar.
          className="w-64 px-0 py-2"
          // An open must NOT drop the focus into the search box (the
          // post-delivery ruling): the ring stays on the trigger.
          onOpenAutoFocus={(e) => e.preventDefault()}
        >
          <>
            {recent.length > 0 && (
              // One scroll band for the search box + the list (issue #1393):
              // the cap leaves the search box plus about six rows. The band
              // docks on the panel rim with a PERMANENT gutter (styles.css
              // -- scrollbar-gutter: stable), so the content keeps the same
              // spacing whether or not a thumb is showing.
              <div className="ws-picker-scroll max-h-56 overflow-y-auto">
                {/* The search box insets 8px on both sides of the panel; the
                    right padding is 2px because the permanent 6px gutter
                    completes the visual 8px. */}
                <div className="relative mb-1 pl-2 pr-0.5">
                  <Search
                    className="pointer-events-none absolute left-4 top-1/2 size-4 -translate-y-1/2 text-muted-foreground"
                    aria-hidden
                  />
                  <Input
                    type="search"
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                    placeholder={intl.formatMessage({
                      id: "composer.workspace.searchPlaceholder",
                      defaultMessage: "Search workspaces",
                    })}
                    aria-label={intl.formatMessage({
                      id: "composer.workspace.searchPlaceholder",
                      defaultMessage: "Search workspaces",
                    })}
                    className="pl-7"
                  />
                </div>
                {visible.length > 0 ? (
                  <ul className="pl-2 pr-0.5">
                    {visible.map((w) => {
                      const selected = value?.path === w.path;
                      return (
                        <li key={w.path}>
                          {/* Hover recovery (issue #1384 follow-up): the row
                              face is the label, so the full path surfaces in
                              a tooltip on hover -- the picker's one place a
                              workspace's directory is visible. */}
                          <Tooltip>
                            <TooltipTrigger asChild>
                              <button
                                type="button"
                                aria-pressed={selected}
                                // A row click commits the pending selection and
                                // closes the layer -- one consumption per open
                                // (issue #1384). The selected row rides the accent
                                // token pair (DESIGN.md badge-accent -- the
                                // GuidedLoadDialog selected-row face); the check
                                // mark leads the row's tail.
                                onClick={() => {
                                  onChange(w);
                                  handleOpenChange(false);
                                }}
                                className={cn(
                                  ENTRY_CLASS,
                                  selected && "bg-accent text-accent-foreground",
                                )}
                              >
                                <FolderClosed
                                  className={cn(
                                    "size-4 shrink-0",
                                    !selected && "text-muted-foreground",
                                  )}
                                  aria-hidden
                                />
                                <span className="truncate">{w.label}</span>
                                {selected && (
                                  <Check className="ml-auto mr-1 size-4 shrink-0" aria-hidden />
                                )}
                              </button>
                            </TooltipTrigger>
                            <TooltipContent
                              side="right"
                              sideOffset={4}
                              // text-wrap overrides the base text-balance:
                              // balance shortens every wrapped line equally,
                              // which leaves a long path's tooltip with an
                              // empty right band inside its max-w cap. The
                              // path rides {typography.code} (DESIGN.md: file
                              // paths are monospace).
                              className="max-w-xs break-all text-wrap font-mono text-[13px]"
                            >
                              {workspaceDisplayPath(w.path)}
                            </TooltipContent>
                          </Tooltip>
                        </li>
                      );
                    })}
                  </ul>
                ) : (
                  <p className="pl-4 pr-2.5 py-1.5 text-sm text-muted-foreground">
                    {intl.formatMessage({
                      id: "composer.workspace.noMatches",
                      defaultMessage: "No matching workspaces",
                    })}
                  </p>
                )}
              </div>
            )}
            {/* The fixed actions share the rows' 8px rim gap: this wrapper
                sits outside the scroll band (no gutter to lean on), so its
                px-2 carries the inset on both sides. */}
            <div className="px-2">
              {recent.length > 0 && (
                <div className="-mx-0.5 my-2 border-t border-border" />
              )}
              <button
                type="button"
                // The naming face is a modal, not a layer subview (the
                // reference product's create flow): the layer closes and the
                // modal takes over.
                onClick={() => {
                  handleOpenChange(false);
                  setModalOpen(true);
                }}
                className={ENTRY_CLASS}
              >
                <Plus className="size-4 shrink-0" aria-hidden />
                {intl.formatMessage({
                  id: "composer.workspace.newWorkspace",
                  defaultMessage: "New workspace",
                })}
              </button>
              <button
                type="button"
                onClick={() => void browse()}
                className={ENTRY_CLASS}
              >
                <FolderClosed className="size-4 shrink-0" aria-hidden />
                {intl.formatMessage({
                  id: "composer.workspace.browse",
                  defaultMessage: "Open local folder",
                })}
              </button>
              {value !== null && (
                <button
                  type="button"
                  onClick={() => {
                    onChange(null);
                    handleOpenChange(false);
                  }}
                  className={cn(
                    ENTRY_CLASS,
                    "text-muted-foreground hover:text-foreground",
                  )}
                >
                  <FolderX className="size-4 shrink-0" aria-hidden />
                  {intl.formatMessage({
                    id: "composer.workspace.none",
                    defaultMessage: "No workspace",
                  })}
                </button>
              )}
            </div>
          </>
        </PopoverContent>
      </Popover>
      {/* The naming face (issue #1393): a modal, not a layer subview (the
          reference product's create flow). The input autofocuses at mount
          and Enter submits the guarded name; cancel, escape, and the
          overlay take the same clean close. */}
      <Dialog open={modalOpen} onOpenChange={handleModalOpenChange}>
        <DialogContent className="sm:max-w-sm">
          <DialogHeader>
            <DialogTitle>
              {intl.formatMessage({
                id: "composer.workspace.newWorkspace",
                defaultMessage: "New workspace",
              })}
            </DialogTitle>
          </DialogHeader>
          <form
            className="flex flex-col gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              if (!nameInvalid) void createNamed();
            }}
          >
            <Input
              autoFocus
              value={nameInput}
              onChange={(e) => {
                setNameInput(e.target.value);
                setCreateError(null);
              }}
              placeholder={intl.formatMessage({
                id: "composer.workspace.namePlaceholder",
                defaultMessage: "Workspace name",
              })}
              aria-label={intl.formatMessage({
                id: "composer.workspace.namePlaceholder",
                defaultMessage: "Workspace name",
              })}
              aria-invalid={nameInvalid && trimmedName.length > 0}
            />
            {nameInvalid && trimmedName.length > 0 && (
              <p className="text-xs text-destructive">
                {intl.formatMessage(
                  {
                    id: "composer.workspace.invalidName",
                    defaultMessage:
                      "Must be 1-64 characters, no \\ / : * ? \" < > |, and must not end with a dot",
                  },
                )}
              </p>
            )}
            {createError !== null && (
              <p className="text-xs text-destructive">{createError}</p>
            )}
            <DialogFooter className="mt-2">
              <Button
                type="button"
                variant="outline"
                onClick={() => handleModalOpenChange(false)}
              >
                {intl.formatMessage({
                  id: "common.cancel",
                  defaultMessage: "Cancel",
                })}
              </Button>
              <Button type="submit" disabled={nameInvalid}>
                {intl.formatMessage({
                  id: "composer.workspace.create",
                  defaultMessage: "Create",
                })}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
    </>
  );
}
