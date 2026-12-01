import type { IntlShape } from "react-intl";
import type { DatasetProvenance } from "../../types/dataset";

export interface ProvenanceFace {
  letter: string;
  label: string;
}

/** The origin face (issue #1597): the badge's locale-neutral monogram letter
 *  and its short label as ONE mapping, so a future provenance variant can
 *  never render a stale letter -- the two axes move together. The label is
 *  formatted HERE (static ids + literal defaults inside the switch -- the
 *  extraction gate requires string literals at the call site) so every
 *  consumer carries the same #1062 one-source pair: an sr-only node, the
 *  badge itself carries no label. An uploaded row (and the manifest face's
 *  plain descriptor, whose provenance is absent) derives null -- no badge,
 *  the quiet default. Lives in its own module: a component file may only
 *  export components (react-refresh), and both the working-set rows and the
 *  start tab's dataset rows consume this. */
export function provenanceFace(
  provenance: DatasetProvenance | undefined,
  intl: IntlShape,
): ProvenanceFace | null {
  switch (provenance) {
    case "shared":
      return {
        letter: "S",
        label: intl.formatMessage({
          id: "workingSet.provenance.sharedShort",
          defaultMessage: "Shared dataset",
        }),
      };
    case "materialized":
      return {
        letter: "M",
        label: intl.formatMessage({
          id: "workingSet.provenance.materializedShort",
          defaultMessage: "Materialized result",
        }),
      };
    case "directory_view":
      return {
        letter: "D",
        label: intl.formatMessage({
          id: "workingSet.provenance.directoryShort",
          defaultMessage: "External directory",
        }),
      };
    case "uploaded":
    case undefined:
      return null;
    default: {
      // Exhaustiveness guard: `provenance` narrows to never here, so a
      // future provenance variant is a compile error instead of a silent
      // badge gap (the ResumeProgress issue #205 posture).
      const unhandled: never = provenance;
      throw new Error(`Unhandled DatasetProvenance: ${JSON.stringify(unhandled)}`);
    }
  }
}
