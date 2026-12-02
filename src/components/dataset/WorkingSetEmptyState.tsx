import { FormattedMessage } from "react-intl";
import { StartAddDataEntry } from "./StartAddDataEntry";

// The start tab's all-empty face (issue #792's card, re-homed by ADR-0155):
// an empty session's start tab IS this card. The card carries the unified
// add entry (#1708 -- the StartAddDataEntry's one trigger over the file +
// directory menu): the file leg rides the pane's tracked ingestMany and the
// directory leg its tracked directory verdict -- the immediate face ADR-0157
// keeps beside the composer's staging -- so the guided-load dock, error
// banner, batch queue, and the queued posture all apply unchanged. The copy
// lives under the start tab's namespace keys -- the working-set tab's own
// empty face retired with the content-driven tab strip. (The hint's premise
// retired with #1705's staging router -- a webview drop stages onto the
// composer now -- and its wording retired with #1708's unified entry.)
export function WorkingSetEmptyState({
  onAddFiles,
  onAddDirectory,
  loading = false,
}: {
  onAddFiles: (paths: string[]) => void;
  onAddDirectory: (path: string) => void;
  // The execution-window gate (ADR-0040): a turn or mutation in flight locks
  // source additions, same as the composer's + entry.
  loading?: boolean;
}) {
  return (
    <div className="flex flex-col items-start gap-3">
      <p className="m-0 text-muted-foreground">
        <FormattedMessage
          id="session.start.empty"
          defaultMessage="Nothing here yet — add a data file or directory to get started."
        />
      </p>
      <StartAddDataEntry onAddFiles={onAddFiles} onAddDirectory={onAddDirectory} disabled={loading} />
    </div>
  );
}
