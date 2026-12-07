import { Database } from "lucide-react";
import { useEffect, useRef } from "react";
import { FormattedMessage, useIntl } from "react-intl";

import { cn } from "@/lib/utils";

import { provenanceFace } from "../dataset/provenanceFace";
import { highlightMatches } from "../../lib/highlightMatches";
import { pickerOptionId } from "./skillPickerLogic";
import type { MentionDatasetRow } from "../../types/dataset";

// The floating "@" dataset picker of the composer (ADR-0160 D3): one flat
// group, so no group header renders (the file-reference phase adds a second
// group and only then a header). Pure presentation: the parent (QuestionBar
// via useMentionPicker) owns trigger state, rows, loading, and highlight;
// this panel renders rows and reports hover / click. Row anatomy: database
// icon + display label + the insertion's reference name and origin, then
// the active-target and missing-file markers.
// bottom-full + mb-2: the panel floats above the bar's top edge with a
// gap, never overlapping the composer (the skill picker's anchor contract).
const PANEL_CLASS =
  "absolute bottom-full left-0 z-40 mb-2 grid w-full gap-0.5 overflow-hidden rounded-md border border-border bg-popover p-1 shadow-md";
const LIST_CLASS = "grid max-h-60 min-h-0 gap-0.5 overflow-y-auto pr-0.5";
const ROW_CLASS =
  "flex min-w-0 items-center gap-2 rounded-md px-2 py-1.5 text-sm outline-none";

export type MentionPickerPanelProps = {
  /** The DOM id the textarea's aria-controls points at. */
  id: string;
  /** Pre-filtered rows; the parent owns the query filter. */
  rows: MentionDatasetRow[];
  /** The raw filter query; drives the matched-substring highlighting. */
  query: string;
  /** A candidate read is in flight (the panel shows its loading face). */
  loading: boolean;
  /** The highlighted row index (null: no row to name). */
  highlightIndex: number | null;
  onHoverIndex: (index: number) => void;
  onSelect: (row: MentionDatasetRow) => void;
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

  return (
    <div className={PANEL_CLASS} role="presentation">
      <ul
        id={id}
        role="listbox"
        aria-label={intl.formatMessage({
          id: "composer.mentionPicker.listAria",
          defaultMessage: "Dataset references",
        })}
        className={LIST_CLASS}
      >
        {loading ? (
          <li className="text-muted-foreground px-2 py-2 text-xs">
            <FormattedMessage
              id="composer.mentionPicker.loading"
              defaultMessage="Loading datasets…"
            />
          </li>
        ) : (
          rows.map((row, index) => {
            // Every row names its origin: provenanceFace leaves the
            // uploaded (default) face unlabelled, so the picker supplies it.
            const origin =
              provenanceFace(row.provenance, intl)?.label ??
              intl.formatMessage({
                id: "composer.mentionPicker.uploadedOrigin",
                defaultMessage: "Uploaded",
              });
            return (
              <li
                key={row.reference_name}
                id={pickerOptionId(id, index)}
                ref={index === highlightIndex ? activeOptionRef : undefined}
                role="option"
                aria-selected={index === highlightIndex}
                className={cn(
                  ROW_CLASS,
                  index === highlightIndex &&
                  "bg-accent text-accent-foreground",
                )}
                // Hover mirrors the keyboard highlight; mousedown is
                // prevented so the click never pulls focus out of the
                // textarea.
                onMouseEnter={() => onHoverIndex(index)}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => onSelect(row)}
              >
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
          })
        )}
      </ul>
    </div>
  );
}
