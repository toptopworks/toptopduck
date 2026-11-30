import { useIntl, FormattedMessage } from "react-intl";
import { Button } from "../ui/button";
import { pickDataFiles } from "./pickDataFiles";

// The start tab's all-empty face (issue #792's card, re-homed by ADR-0155):
// an empty session's start tab IS this card. The card keeps the drop hint (the
// window dropzone still works) and carries the inline add entry: the picker
// routes through the same pipeline as the composer's + entry (the pane's
// tracked ingestMany), so the guided-load dock, error banner, batch queue,
// and the queued posture all apply unchanged. The copy lives under the
// start tab's namespace keys -- the working-set tab's own empty face retired
// with the content-driven tab strip.
export function WorkingSetEmptyState({
  onAddFiles,
  loading = false,
}: {
  onAddFiles: (paths: string[]) => void;
  // The execution-window gate (ADR-0040): a turn or mutation in flight locks
  // source additions, same as the composer's + entry.
  loading?: boolean;
}) {
  const intl = useIntl();
  const pick = async () => {
    const paths = await pickDataFiles(intl);
    if (paths.length === 0) return;
    onAddFiles(paths);
  };
  return (
    <div className="flex flex-col items-start gap-3">
      <p className="m-0 text-muted-foreground">
        <FormattedMessage
          id="session.start.empty"
          defaultMessage="Nothing here yet — drop or pick a data file to start, then ask your first question."
        />
      </p>
      <Button type="button" disabled={loading} onClick={() => void pick()}>
        <FormattedMessage id="session.start.empty.add" defaultMessage="Add data file" />
      </Button>
    </div>
  );
}
