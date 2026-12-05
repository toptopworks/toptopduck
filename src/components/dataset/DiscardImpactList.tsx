import { FormattedMessage, useIntl } from "react-intl";
import { fmtError } from "../../lib/error-presentation/format";
import { useDiscardImpact } from "../../session/useWorkingSet";
import { ImpactEntries } from "./DeleteImpactList";

// The discard-confirm dialog's cascade preview (issue #1712): the downstream
// results the discard would mark stale plus the table that would become the
// next question's default. Mirrors DeleteImpactList's three states and its
// lenient contract -- a failed preview never blocks the discard (the commit
// path reports the typed refusal), and an empty downstream list renders
// nothing (silence reads as "nothing else is affected"). The handoff line is
// the one piece this preview always carries: it is the consequence the user
// must weigh before confirming.
export function DiscardImpactList({
  sessionId,
  referenceName,
}: {
  sessionId: string;
  referenceName: string;
}) {
  const intl = useIntl();
  const { preview, isFetching, error } = useDiscardImpact(sessionId, referenceName);

  if (isFetching) {
    return (
      <p className="text-xs text-muted-foreground">
        <FormattedMessage
          id="workingSet.delete.impactLoading"
          defaultMessage="Checking affected results…"
        />
      </p>
    );
  }
  if (error !== null) {
    return <p className="text-xs text-destructive">{fmtError(error, intl)}</p>;
  }
  return (
    <div className="mt-1 space-y-2">
      <p className="text-xs text-muted-foreground">
        {preview.next_active !== null ? (
          <FormattedMessage
            id="workingSet.discard.nextActive"
            defaultMessage="The next question will default to {name}."
            values={{ name: preview.next_active.display_name }}
          />
        ) : (
          <FormattedMessage
            id="workingSet.discard.noNextActive"
            defaultMessage="The next question will have no default table."
          />
        )}
      </p>
      <ImpactEntries entries={preview.downstream} />
    </div>
  );
}
