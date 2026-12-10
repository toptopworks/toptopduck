import { useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";

import { Button } from "../ui/button";
import { Input } from "../ui/input";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../ui/dialog";
import { FieldHint } from "./settings-chrome";

/** The GitHub source form (issue #1756): repository URL plus the optional
 *  ref and subdirectory. The three inputs stay separate because a
 *  `/tree/<ref>/<subdir>` URL is ambiguous once the ref contains slashes.
 *  Validation runs in the backend; "Preview" hands the raw inputs to the
 *  consent dialog, which renders the rejection if GitHub or the URL refuses. */
export function PluginGithubInstallDialog({
  onClose,
  onPreview,
}: {
  onClose: () => void;
  onPreview: (source: {
    url: string;
    gitRef: string;
    subdir: string;
  }) => void;
}) {
  const intl = useIntl();
  const [url, setUrl] = useState("");
  const [gitRef, setGitRef] = useState("");
  const [subdir, setSubdir] = useState("");

  const trimmedUrl = url.trim();
  const canPreview = trimmedUrl.length > 0;

  function submit() {
    if (!canPreview) return;
    onPreview({
      url: trimmedUrl,
      gitRef: gitRef.trim(),
      subdir: subdir.trim(),
    });
  }

  return (
    <Dialog open onOpenChange={(next) => !next && onClose()}>
      <DialogContent className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>
            <FormattedMessage
              id="settings.plugins.githubDialog.title"
              defaultMessage="Install from GitHub"
            />
          </DialogTitle>
          <DialogDescription>
            <FormattedMessage
              id="settings.plugins.githubDialog.description"
              defaultMessage="Install a plugin from a public GitHub repository. No sign-in needed."
            />
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-4">
          <div className="space-y-1">
            <label className="text-sm font-medium" htmlFor="plugin-github-url">
              <FormattedMessage
                id="settings.plugins.githubDialog.urlLabel"
                defaultMessage="Repository URL"
              />
            </label>
            <Input
              id="plugin-github-url"
              value={url}
              onChange={(event) => setUrl(event.target.value)}
              placeholder={intl.formatMessage({
                id: "settings.plugins.githubDialog.urlHint",
                defaultMessage: "https://github.com/owner/repo",
              })}
            />
          </div>

          <div className="space-y-1">
            <label className="text-sm font-medium" htmlFor="plugin-github-ref">
              <FormattedMessage
                id="settings.plugins.githubDialog.refLabel"
                defaultMessage="Branch, tag, or commit (optional)"
              />
            </label>
            <Input
              id="plugin-github-ref"
              value={gitRef}
              onChange={(event) => setGitRef(event.target.value)}
            />
            <FieldHint label="plugin-github-ref">
              <FormattedMessage
                id="settings.plugins.githubDialog.refHint"
                defaultMessage="Optional version; empty uses the default branch."
              />
            </FieldHint>
          </div>

          <div className="space-y-1">
            <label
              className="text-sm font-medium"
              htmlFor="plugin-github-subdir"
            >
              <FormattedMessage
                id="settings.plugins.githubDialog.subdirLabel"
                defaultMessage="Subdirectory (optional)"
              />
            </label>
            <Input
              id="plugin-github-subdir"
              value={subdir}
              onChange={(event) => setSubdir(event.target.value)}
            />
            <FieldHint label="plugin-github-subdir">
              <FormattedMessage
                id="settings.plugins.githubDialog.subdirHint"
                defaultMessage="Leave empty if the plugin is at the repository top level."
              />
            </FieldHint>
          </div>
        </div>

        <DialogFooter>
          <Button type="button" variant="outline" onClick={onClose}>
            <FormattedMessage
              id="settings.plugins.installDialog.cancel"
              defaultMessage="Cancel"
            />
          </Button>
          <Button type="button" disabled={!canPreview} onClick={submit}>
            <FormattedMessage
              id="settings.plugins.githubDialog.preview"
              defaultMessage="Preview"
            />
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
