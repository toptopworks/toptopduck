import { FormattedMessage, useIntl, type IntlShape } from "react-intl";
import type { ColumnSchema, DatasetPrivacy, WorkingSetRow } from "../../types/dataset";
import { PrivacyControls } from "./PrivacyControls";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "../ui/table";
import { Badge } from "../ui/badge";
import { staleChipVerb } from "../thread/turn-visual";
import { fmtError } from "../../lib/error-presentation/format";

// What the container hands the preview renderer: the column list plus one
// page of rows. Narrow on purpose -- total / offset / limit are the paged
// reader's bookkeeping, while the detail pane renders one fixed window.
export interface DatasetSamplePage {
  columns: ColumnSchema[];
  rows: string[][];
}

interface DatasetDetailProps {
  dataset: WorkingSetRow;
  // The live preview state, owned by the working-set container (issue
  // #1061): the fetched page (null = nothing yet), its in-flight flag, and
  // the raw read error (formatted one-line inside). Error wins over a stale
  // cached page -- an honest error never hides behind old rows.
  sample: DatasetSamplePage | null;
  sampleLoading: boolean;
  sampleError: unknown;
  // Forwarded to PrivacyControls: disables the toggles while an async op is in
  // flight, and applies a new privacy config to this dataset (ADR-0011, #9).
  loading?: boolean;
  onPrivacyChange?: (referenceName: string, privacy: DatasetPrivacy) => void;
}

// The sniffer-fallback fingerprint (issue #1483): when DuckDB's delimiter
// search fails, the whole header line lands as ONE column whose name still
// carries one of the candidate separators (comma, pipe, semicolon, tab). A
// genuine single-column dataset (a count column, a join dimension) will not
// carry a separator in its name -- a quoted header field is the one
// false-positive shape, and the warning never gates, so a stray hint costs
// nothing. Pure derivation, no wire field: it warns only, the rows still
// read fine.
function isProbableSnifferFallback(columns: ColumnSchema[]): boolean {
  if (columns.length !== 1) return false;
  return /[,;|\t]/.test(columns[0].name);
}

// Human-readable byte size (issue #1485): the store file's on-disk size,
// tiered at binary units (1024-step) so a 1GB file reads "1 GB" not
// "1073741824 bytes". The Intl unit style localizes the unit spelling.
function formatBytes(intl: IntlShape, bytes: number): string {
  const units = ["byte", "kilobyte", "megabyte", "gigabyte", "terabyte"] as const;
  let unit = 0;
  let value = bytes;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return intl.formatNumber(value, {
    style: "unit",
    unit: units[unit],
    unitDisplay: "short",
    maximumFractionDigits: value < 10 ? 1 : 0,
  });
}

export function DatasetDetail({
  dataset,
  sample,
  sampleLoading,
  sampleError,
  loading = false,
  onPrivacyChange,
}: DatasetDetailProps) {
  const intl = useIntl();
  // The preview's one visible state (issue #1061): a read error, the
  // in-flight line, the fetched table, or NOTHING -- a 0-row read renders no
  // sample section at all (no skeleton, no empty shell; the meta line's row
  // count already says it). Everything else in the pane keeps working
  // whichever state the preview lands in: a failed local read never takes
  // the management surface down.
  const previewState = sampleError
    ? ("error" as const)
    : sampleLoading
      ? ("loading" as const)
      : sample && sample.rows.length > 0
        ? ("table" as const)
        : null;
  // The origin line (issue #1597): derived origins only -- shared names its
  // manifest entry (a de-conflicted alias adds the reference arm) and
  // materialized states its SQL birth. An uploaded row IS the session
  // default, so it renders no line (neither does the manifest face's plain
  // descriptor).
  const originSentence = (() => {
    switch (dataset.provenance) {
      case "shared": {
        const entry = dataset.shared_entry_name ?? dataset.reference_name;
        return dataset.reference_name !== entry
          ? intl.formatMessage(
              {
                id: "workingSet.detail.provenance.shared",
                defaultMessage:
                  "From the workspace shared dataset \"{entry}\", referenced in this session as \"{alias}\"",
              },
              { entry, alias: dataset.reference_name },
            )
          : intl.formatMessage(
              { id: "workingSet.detail.provenance.sharedPlain", defaultMessage: "From the workspace shared dataset \"{entry}\"" },
              { entry },
            );
      }
      case "materialized":
        return intl.formatMessage({
          id: "workingSet.detail.provenance.materialized",
          defaultMessage: "SQL query result materialized in this session",
        });
      case "directory_view":
        return intl.formatMessage({
          id: "workingSet.detail.provenance.directory",
          defaultMessage:
            "References an external directory; queries always read the directory's current files",
        });
      case "uploaded":
      case undefined:
        // An uploaded row is the session default -- no origin line; the
        // manifest face (a plain descriptor) likewise carries none.
        return null;
      default: {
        // Exhaustiveness guard: `dataset.provenance` narrows to never here,
        // so a future provenance variant is a compile error instead of a
        // silently missing origin line (the ResumeProgress issue #205
        // posture).
        const unhandled: never = dataset.provenance;
        throw new Error(`Unhandled DatasetProvenance: ${JSON.stringify(unhandled)}`);
      }
    }
  })();
  return (
    // ADR-0067 (issue #184): the caller-scoped visual rules that lived under
    // .dataset-detail h2 / .dataset-detail small / .meta / .source / .schema td
    // code in styles.css retired onto Tailwind utility on each element below.
    // The class hooks (.dataset-detail / .meta / .source / .schema) stay on the
    // elements for selector stability. ADR-0067 (issue #185): the empty-rows
    // <p> used to ride the global .muted color rule; that rule is now retired
    // too, so the <p> carries text-muted-foreground inline (and the <code> in
    // the schema column carries font-mono, replacing the global code element
    // rule). Deliberate drop: the retired element rule listed "Cascadia Code"
    // in its font stack; font-mono resolves to the Tailwind v4 default mono
    // stack (ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, ...) which
    // omits Cascadia Code -- accepted to align with the other font-mono
    // consumers (<pre> error-stack in TechnicalDetailsFold) and avoid a
    // bespoke --font-mono token override (ADR-0067 Decision 2).
    <section className="dataset-detail">
      <h2 className="m-0 mb-1 text-base font-semibold">
        {dataset.display_name}{" "}
        <small className="text-muted-foreground font-normal">
          <FormattedMessage
            id="workingSet.detail.referenceName"
            defaultMessage="(reference name: {name})"
            values={{ name: dataset.reference_name }}
          />
        </small>
        {dataset.stale && (
          // A stale dataset stays previewable (its data still reads, ADR-0013)
          // and carries a plain muted Badge (ADR-0050 stale semantic) whose
          // wording shares the thread stale chip's verb helper -- Replaced /
          // Deleted never diverge between the two surfaces. A LABEL, not the
          // thread's clickable chip: no button semantics, no jump promise.
          <Badge variant="secondary" className="stale-badge ml-2">
            {staleChipVerb(intl, dataset.stale.reason)}
          </Badge>
        )}
      </h2>
      {/* #793: the meta line keeps Rows only -- the fingerprint is near-zero
          value at a glance (it exists to prove "the file really did change"
          during troubleshooting) and lives with the source-file provenance
          block at the bottom instead. */}
      <p className="meta text-muted-foreground mt-1 mb-3">
        <FormattedMessage
          id="workingSet.detail.meta"
          defaultMessage="Rows: {rows}"
          values={{ rows: dataset.row_count }}
        />
        {dataset.size_bytes > 0 && (
          // 0 = unknown (an old manifest row / a stat failure / a
          // reference-form dataset with no snapshot to size): render no
          // size line at all rather than a fake figure (issue #1485).
          <>
            {" · "}
            <FormattedMessage
              id="workingSet.detail.size"
              defaultMessage="Size: {size}"
              values={{ size: formatBytes(intl, dataset.size_bytes) }}
            />
          </>
        )}
      </p>

      {originSentence !== null && (
        // The origin line (issue #1597): the row's derived origin as one
        // sentence, under the meta line and before the schema -- the user
        // reads where this dataset came from before trusting anything below.
        // A plain descriptor (the manifest face) carries no origin and
        // renders nothing.
        <p className="provenance text-muted-foreground mt-0 mb-3 text-[0.85rem]">
          {originSentence}
        </p>
      )}

      {isProbableSnifferFallback(dataset.columns) && (
        // The warning rides under the meta line, before the schema table: the
        // user should read it BEFORE trusting the single column below.
        <p className="text-warning text-sm mb-3">
          <FormattedMessage
            id="workspace.datasets.detail.sniffWarning"
            defaultMessage="The delimiter may not have been recognized: the whole header landed as one column. Check the source file's delimiter and encoding, then re-add it."
          />
        </p>
      )}

      <h3 className="text-base font-semibold">
        <FormattedMessage
          id="workingSet.detail.columnsHeading"
          defaultMessage="Columns & inferred types"
        />
      </h3>
      <Table className="schema">
        <TableHeader>
          <TableRow>
            <TableHead>
              <FormattedMessage id="column.col" defaultMessage="Column" />
            </TableHead>
            <TableHead>
              <FormattedMessage id="column.type" defaultMessage="Data type" />
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {dataset.columns.map((c) => (
            <TableRow key={c.name}>
              <TableCell>{c.name}</TableCell>
              {/* Nested DuckDB types (STRUCT(...)/LIST(...)) wrap instead of
                  overflowing the panel. */}
              <TableCell><code className="font-mono text-[13px] break-words whitespace-pre-wrap">{c.canonical_type}</code></TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>

      {previewState !== null && (
        <>
          <h3 className="text-base font-semibold">
            {/* Plain heading by design (issue #1061 review): the count the
                table actually shows varies with the dataset's total, and the
                meta line already carries the authoritative row count -- a
                hardcoded window in the label would lie for smaller datasets. */}
            <FormattedMessage
              id="workingSet.detail.sampleHeading"
              defaultMessage="Data sample"
            />
          </h3>
          {previewState === "error" && (
            <p className="text-destructive">{fmtError(sampleError, intl)}</p>
          )}
          {previewState === "loading" && (
            <p className="text-muted-foreground">
              <FormattedMessage
                id="workingSet.detail.sampleLoading"
                defaultMessage="Loading rows…"
              />
            </p>
          )}
          {previewState === "table" && sample && (
            // The disclosure threshold (issue #1061): max-height + internal
            // scroll. The cap keeps the schema table and the management area
            // in view in every layout, including the <=600px single-column
            // fallback (issue #791); the cut-off row at the edge signals the
            // rest. Overflow on both axes: wide tables scroll horizontally
            // inside the same cap.
            <div className="sample-body max-h-64 overflow-auto">
              <Table className="sample">
                <TableHeader>
                  <TableRow>
                    {sample.columns.map((c) => (
                      <TableHead key={c.name}>{c.name}</TableHead>
                    ))}
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {sample.rows.map((row, i) => (
                    <TableRow key={i}>
                      {row.map((cell, j) => (
                        <TableCell key={j}>{cell}</TableCell>
                      ))}
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            </div>
          )}
        </>
      )}

      {onPrivacyChange && (
        <PrivacyControls
          dataset={dataset}
          loading={loading}
          onPrivacyChange={onPrivacyChange}
        />
      )}

      {/* The source provenance block: hidden entirely when the source path is
          empty (no file provenance to show -- the fingerprint is a file-change
          proof, so it has nothing to attach to either), and the full
          fingerprint sits directly under the path so a troubleshooting check
          needs no hover. Both lines break-all: a long path / the long
          fingerprint (up to ~81 chars on the private face) wrap instead of
          stretching the panel. A reference-form directory dataset (ADR-0156)
          shows the directory path with its own label and NO fingerprint line
          -- a live source tracks no content identity, so an empty fingerprint
          would render a blank mono code span. */}
      {dataset.source_path !== "" && (
        <>
          <p className="source text-muted-foreground text-[0.85rem] break-all">
            {dataset.source_kind === "directory_view" ? (
              <FormattedMessage
                id="workingSet.detail.sourceDirectory"
                defaultMessage="Source directory: {path}"
                values={{ path: dataset.source_path }}
              />
            ) : (
              <FormattedMessage
                id="workingSet.detail.sourceFile"
                defaultMessage="Source file: {path}"
                values={{ path: dataset.source_path }}
              />
            )}
          </p>
          {dataset.source_kind !== "directory_view" && (
            <p className="fingerprint text-muted-foreground text-[0.85rem] break-all">
              <FormattedMessage
                id="workingSet.detail.fingerprint"
                defaultMessage="Fingerprint: {fingerprint}"
                values={{
                  // The hex value rides the {typography.code} mono token (the
                  // schema-type <code> form): a long data identifier (bare hex
                  // on the shared face, v2-prefixed on the private face) reads
                  // best monospaced, the prose prefix stays in the body font.
                  fingerprint: (
                    <code className="font-mono text-[13px]">{dataset.fingerprint}</code>
                  ),
                }}
              />
            </p>
          )}
        </>
      )}
    </section>
  );
}
