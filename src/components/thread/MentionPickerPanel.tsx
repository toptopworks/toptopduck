import { Database, FileText, Folder } from "lucide-react";
import { Fragment, useEffect, useRef, type MouseEvent } from "react";
import { FormattedMessage, useIntl } from "react-intl";

import { cn } from "@/lib/utils";

import { provenanceFace } from "../dataset/provenanceFace";
import { highlightMatches } from "../../lib/highlightMatches";
import { pickerOptionId } from "./skillPickerLogic";
import type { MentionRow } from "./mentionPickerLogic";

// The floating "@" reference picker of the composer (ADR-0160 D3/D4): dataset
// rows and workspace file/directory rows share one listbox. Group headers
// render only when BOTH kinds have candidates; the highlight is one flat
// index across the two groups, so the keyboard crosses the boundary without
// a second index space. Pure presentation: the parent (QuestionBar via
// useMentionPicker) owns trigger state, rows, loading, and highlight; this
// panel renders rows and reports hover / click. Row anatomy: an icon, the
// name, then the insertion / path description on the right.
// bottom-full + mb-2: the panel floats above the bar's top edge with a
// gap, never overlapping the composer (the skill picker's anchor contract).
const PANEL_CLASS =
  "absolute bottom-full left-0 z-40 mb-2 grid w-full gap-0.5 overflow-hidden rounded-md border border-border bg-popover p-1 shadow-md";
const LIST_CLASS = "grid max-h-60 min-h-0 gap-0.5 overflow-y-auto pr-0.5";
const ROW_CLASS =
  "flex min-w-0 items-center gap-2 rounded-md px-2 py-1.5 text-sm outline-none";
const GROUP_HEADER_CLASS =
  "text-muted-foreground px-2 pt-1.5 pb-1 text-xs font-semibold uppercase tracking-[0.05em]";

export type MentionPickerPanelProps = {
  /** The DOM id the textarea's aria-controls points at. */
  id: string;
  /** Pre-filtered rows; the parent owns the query filter. Datasets come
   *  first, then files. */
  rows: MentionRow[];
  /** The raw filter query; drives the matched-substring highlighting. */
  query: string;
  /** A candidate read is in flight (the panel shows its loading face). */
  loading: boolean;
  /** The highlighted row index (null: no row to name). */
  highlightIndex: number | null;
  onHoverIndex: (index: number) => void;
  onSelect: (row: MentionRow) => void;
};

export function MentionPickerPanel({
  id,
  rows,
  query,
  loading,
  highlightIndex,
  onHoverIndex,
  onSelect,
}: MentionPickerPanelProps) {
  const intl = useIntl();
  const activeOptionRef = useRef<HTMLLIElement | null>(null);
  useEffect(() => {
    activeOptionRef.current?.scrollIntoView({ block: "nearest" });
  }, [highlightIndex, rows]);

  const showGroups =
    rows.some((row) => row.kind === "dataset") &&
    rows.some((row) => row.kind === "file");

  /** The shared option shell: one flat index space, one highlight, one set
   *  of pointer handlers for both groups. */
  const optionShell = (row: MentionRow, index: number) => ({
    "id": pickerOptionId(id, index),
    "ref": index === highlightIndex ? activeOptionRef : undefined,
    "role": "option" as const,
    "aria-selected": index === highlightIndex,
    "className": cn(
      ROW_CLASS,
      index === highlightIndex && "bg-accent text-accent-foreground",
    ),
    "onMouseEnter": () => onHoverIndex(index),
    "onMouseDown": (e: MouseEvent) => e.preventDefault(),
    "onClick": () => onSelect(row),
  });

  const renderDatasetRow = (row: MentionRow, index: number) => {
    if (row.kind !== "dataset") return null;
    // Every row names its origin: provenanceFace leaves the uploaded
    // (default) face unlabelled, so the picker supplies it.
    const origin =
      provenanceFace(row.provenance, intl)?.label ??
      intl.formatMessage({
        id: "composer.mentionPicker.uploadedOrigin",
        defaultMessage: "Uploaded",
      });
    return (
      <li {...optionShell(row, index)}>
        <Database
          className="text-muted-foreground size-4 shrink-0"
          aria-hidden
        />
        <span className="shrink-0 truncate font-medium">
          {highlightMatches(row.display_name, query)}
        </span>
        <span className="text-muted-foreground min-w-0 flex-1 truncate text-right">
          {/* The insertion is a SQL identifier -- DESIGN.md keeps
              identifiers in the monospace stack. */}
          <span className="font-mono">
            {highlightMatches(row.reference_name, query)}
          </span>
          {origin ? ` · ${origin}` : null}
        </span>
        {row.is_active && (
          <span className="text-muted-foreground shrink-0 text-xs">
            <FormattedMessage
              id="composer.mentionPicker.activeBadge"
              defaultMessage="Active"
            />
          </span>
        )}
        {row.file_missing && (
          <span className="text-destructive shrink-0 text-xs">
            <FormattedMessage
              id="composer.mentionPicker.fileMissing"
              defaultMessage="File missing"
            />
          </span>
        )}
      </li>
    );
  };

  const renderFileRow = (row: MentionRow, index: number) => {
    if (row.kind !== "file") return null;
    const Icon = row.is_dir ? Folder : FileText;
    // The trailing slash marks a directory candidate, matching the
    // insertion's spelling.
    const description = row.is_dir ? `${row.path}/` : row.path;
    return (
      <li {...optionShell(row, index)}>
        <Icon className="text-muted-foreground size-4 shrink-0" aria-hidden />
        <span className="shrink-0 truncate font-medium">
          {highlightMatches(row.name, query)}
        </span>
        <span className="text-muted-foreground min-w-0 flex-1 truncate text-right">
          {/* The path is a code surface -- monospace, DESIGN.md. */}
          <span className="font-mono">
            {highlightMatches(description, query)}
          </span>
        </span>
      </li>
    );
  };

  return (
    <div className={PANEL_CLASS} role="presentation">
      <ul
        id={id}
        role="listbox"
        aria-label={intl.formatMessage({
          id: "composer.mentionPicker.listAria",
          defaultMessage: "References",
        })}
        className={LIST_CLASS}
      >
        {loading ? (
          <li className="text-muted-foreground px-2 py-2 text-xs">
            <FormattedMessage
              id="composer.mentionPicker.loading"
              defaultMessage="Loading references…"
            />
          </li>
        ) : (
          rows.map((row, index) => {
            const previousKind = index > 0 ? rows[index - 1].kind : null;
            const header = showGroups && row.kind !== previousKind;
            return (
              <Fragment
                key={
                  row.kind === "dataset"
                    ? `dataset:${row.reference_name}`
                    : `file:${row.path}`
                }
              >
                {header && (
                  <li role="presentation" className={GROUP_HEADER_CLASS}>
                    {row.kind === "dataset" ? (
                      <FormattedMessage
                        id="composer.mentionPicker.groupDatasets"
                        defaultMessage="Datasets"
                      />
                    ) : (
                      <FormattedMessage
                        id="composer.mentionPicker.groupFiles"
                        defaultMessage="Files and folders"
                      />
                    )}
                  </li>
                )}
                {row.kind === "dataset"
                  ? renderDatasetRow(row, index)
                  : renderFileRow(row, index)}
              </Fragment>
            );
          })
        )}
      </ul>
    </div>
  );
}
