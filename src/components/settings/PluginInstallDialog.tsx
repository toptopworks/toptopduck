import { useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";
import { useQuery } from "@tanstack/react-query";

import {
  installPluginGithub,
  installPluginLocalDir,
  previewPluginGithub,
  previewPluginLocalDir,
  reinstallPluginGithub,
  reinstallPluginLocalDir,
} from "../../api";
import { fmtError } from "../../lib/error-presentation";
import type { PluginUnsupportedKind } from "../../types/plugins";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Label } from "../ui/label";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../ui/dialog";
import { McpConfigRequestList } from "./McpConfigRequestList";
import { requestKey, transportSummary } from "./plugin-consent";
import { FieldHint } from "./settings-chrome";

// The install consent face (ADR-0161 Decision 9, issues #1754/#1755/#1756):
// previews a local folder or a public GitHub repository (pure-skills directory
// or either manifest layout), lets the user rename the plugin (the slug must
// be free and usable), lists the components that will not be imported, and
// commits the whole-package install. The backend is the authority on
// normalization; the preview's own `slug` / `slug_error` drive the
// default-name diagnosis, while an edited name re-derives the hint client-side
// for display only.

const SLUG_MAX = 64;

/** The localized reason a declared component kind is not imported. The
 *  backend sends only the kind -- UI wording lives here, in both catalogs. */
function UnsupportedReason({ kind }: { kind: PluginUnsupportedKind }) {
  switch (kind) {
    case "command":
      return (
        <FormattedMessage
          id="settings.plugins.installDialog.unsupported.command"
          defaultMessage="Commands are not imported or executed."
        />
      );
    case "agent":
      return (
        <FormattedMessage
          id="settings.plugins.installDialog.unsupported.agent"
          defaultMessage="Agents are not imported or executed."
        />
      );
    case "hook":
      return (
        <FormattedMessage
          id="settings.plugins.installDialog.unsupported.hook"
          defaultMessage="Hooks are not imported or executed."
        />
      );
    case "mcp_sse":
      return (
        <FormattedMessage
          id="settings.plugins.installDialog.unsupported.mcpSse"
          defaultMessage="Legacy SSE MCP servers are not imported."
        />
      );
    default: {
      const unhandled: never = kind;
      throw new Error(
        `unhandled plugin component kind: ${JSON.stringify(unhandled)}`,
      );
    }
  }
}

/** The runtime slug a name will normalize to -- presentation only, so the
 *  hint shows what the backend will derive. */
function slugPreview(name: string): string {
  return name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, SLUG_MAX);
}

/** The two install surfaces the consent dialog serves (#1754 / #1756). The
 *  GitHub arm carries the user's raw inputs; the backend fetches and scans. */
export type PluginInstallSource =
  | { kind: "local"; dir: string }
  | { kind: "github"; url: string; gitRef: string; subdir: string };

export function PluginInstallDialog({
  source,
  replacePlugin,
  onClose,
  onInstalled,
}: {
  /** `null` opens the GitHub source step: the fields are collected here and
   *  stay editable when the preview rejects them (#1771). */
  source: PluginInstallSource | null;
  /** Set when the dialog replaces an existing plugin (issue #1761): the
   *  record keeps its id / slug / display name / switches. */
  replacePlugin?: { id: string; display_name: string };
  onClose: () => void;
  onInstalled: (skipped: number) => void;
}) {
  const intl = useIntl();
  const [editedName, setEditedName] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [installError, setInstallError] = useState<string | null>(null);
  // The `${VAR}` requests the user opted into reading from the host
  // environment (default: none read -- ADR-0161 Decision 10).
  const [envReads, setEnvReads] = useState<Set<string>>(new Set());
  // The GitHub source step (issue #1771): one dialog owns both the source
  // form and the consent face, so a rejected preview keeps the typed input
  // editable instead of losing it to a closed dialog.
  const [githubUrl, setGithubUrl] = useState("");
  const [githubRef, setGithubRef] = useState("");
  const [githubSubdir, setGithubSubdir] = useState("");
  const [submittedSource, setSubmittedSource] =
    useState<PluginInstallSource | null>(null);
  // Re-previewing identical inputs must still refetch, so the attempt
  // counter is part of the query key.
  const [previewAttempt, setPreviewAttempt] = useState(0);

  const effectiveSource = source ?? submittedSource;
  const {
    data: preview,
    error: previewError,
    isLoading,
  } = useQuery({
    queryKey: ["plugins", "preview", effectiveSource, previewAttempt],
    queryFn: () => {
      if (effectiveSource === null) {
        throw new Error("no install source selected");
      }
      return effectiveSource.kind === "local"
        ? previewPluginLocalDir(effectiveSource.dir)
        : previewPluginGithub(
            effectiveSource.url,
            effectiveSource.gitRef,
            effectiveSource.subdir,
          );
    },
    enabled: effectiveSource !== null,
    retry: false,
  });

  // A replacement keeps the record's identity: the source's own name is
  // ignored (the slug is immutable, ADR-0161 Decision 4).
  const name =
    replacePlugin?.display_name ?? editedName ?? preview?.suggested_name ?? "";
  // The backend's normalized slug for the default name; an edited name uses
  // the client-side projection (display only -- install re-validates).
  const slug =
    name === preview?.suggested_name
      ? preview?.slug ?? slugPreview(name)
      : slugPreview(name);
  const conflicts = preview?.conflicts ?? [];
  const installable = (preview?.skills ?? []).filter(
    (skill) => skill.skip_reason === null,
  );
  const skipped = (preview?.skills ?? []).filter(
    (skill) => skill.skip_reason !== null,
  );
  const unsupported = preview?.unsupported ?? [];
  const mcpServers = preview?.mcp_servers ?? [];
  const configRequests = mcpServers.flatMap((server) => server.config);
  // The backend's diagnosis of the DEFAULT name; an edited name is validated
  // on confirm (the backend re-normalizes and can refuse), so only the
  // default-name state gates the button upfront.
  const defaultNameError =
    replacePlugin !== undefined
      ? null
      : name === preview?.suggested_name
        ? preview?.slug_error ?? null
        : null;

  async function install() {
    if (effectiveSource === null) return;
    setBusy(true);
    setInstallError(null);
    const reads = configRequests
      .filter((request) => envReads.has(requestKey(request)))
      .map((request) => ({
        server: request.server,
        face: request.face,
        key: request.key,
        var: request.var,
      }));
    try {
      const report =
        effectiveSource.kind === "local"
          ? replacePlugin !== undefined
            ? await reinstallPluginLocalDir(
                replacePlugin.id,
                effectiveSource.dir,
                reads,
              )
            : await installPluginLocalDir(effectiveSource.dir, name, reads)
          : replacePlugin !== undefined
            ? await reinstallPluginGithub(
                replacePlugin.id,
                effectiveSource.url,
                effectiveSource.gitRef,
                effectiveSource.subdir,
                reads,
              )
            : await installPluginGithub(
                effectiveSource.url,
                effectiveSource.gitRef,
                effectiveSource.subdir,
                name,
                reads,
              );
      onInstalled(report.skipped.length);
    } catch (e) {
      setInstallError(fmtError(e, intl));
    } finally {
      setBusy(false);
    }
  }

  // The source step shows when this dialog owns an unresolved GitHub source,
  // including the retry face after a rejected preview. It also stays mounted
  // while the repository is being fetched (#1787), so the step can say what it
  // is doing instead of flipping to the consent face before the first render.
  const showSourceStep =
    source === null &&
    (effectiveSource === null || previewError !== null || isLoading);

  // The consent face echoes the exact source (#1787): two same-name plugins
  // from different folders or repositories were indistinguishable. The caption
  // is one truncated line; `title` carries the full text on hover.
  function formatSourceCaption(captionSource: PluginInstallSource): string {
    if (captionSource.kind === "local") {
      return intl.formatMessage(
        {
          id: "settings.plugins.installDialog.sourceFolder",
          defaultMessage: "Folder: {dir}",
        },
        { dir: captionSource.dir },
      );
    }
    const ref = captionSource.gitRef === "" ? "" : ` · ${captionSource.gitRef}`;
    const subdir =
      captionSource.subdir === "" ? "" : ` · ${captionSource.subdir}`;
    return (
      intl.formatMessage(
        {
          id: "settings.plugins.installDialog.sourceRepository",
          defaultMessage: "Repository: {url}",
        },
        { url: captionSource.url },
      ) +
      ref +
      subdir
    );
  }

  const sourceCaption =
    effectiveSource === null || showSourceStep
      ? null
      : formatSourceCaption(effectiveSource);

  function previewGithubSource() {
    const url = githubUrl.trim();
    if (url === "") return;
    setSubmittedSource({
      kind: "github",
      url,
      gitRef: githubRef.trim(),
      subdir: githubSubdir.trim(),
    });
    setPreviewAttempt((attempt) => attempt + 1);
  }

  const canPreview = githubUrl.trim() !== "" && !isLoading;

  const canInstall =
    !busy &&
    !isLoading &&
    preview !== undefined &&
    previewError === null &&
    (installable.length > 0 || mcpServers.length > 0) &&
    conflicts.length === 0 &&
    defaultNameError === null;

  return (
    <Dialog open onOpenChange={(next) => !next && !busy && onClose()}>
      <DialogContent className="flex max-h-[85vh] flex-col gap-4 sm:max-w-xl">
        <DialogHeader className="shrink-0">
          <DialogTitle>
            {replacePlugin !== undefined ? (
              <FormattedMessage
                id="settings.plugins.anomaly.reinstall"
                defaultMessage="Reinstall…"
              />
            ) : showSourceStep ? (
              <FormattedMessage
                id="settings.plugins.githubDialog.title"
                defaultMessage="Install from GitHub"
              />
            ) : (
              <FormattedMessage
                id="settings.plugins.installDialog.title"
                defaultMessage="Install plugin"
              />
            )}
          </DialogTitle>
          <DialogDescription>
            {showSourceStep ? (
              <FormattedMessage
                id="settings.plugins.githubDialog.description"
                defaultMessage="Install a plugin from a public GitHub repository. No sign-in needed."
              />
            ) : effectiveSource?.kind === "local" ? (
              <FormattedMessage
                id="settings.plugins.installDialog.description"
                defaultMessage="Review the components that will be installed from this folder."
              />
            ) : (
              <FormattedMessage
                id="settings.plugins.installDialog.githubDescription"
                defaultMessage="Review the components that will be installed from this repository."
              />
            )}
          </DialogDescription>
          {sourceCaption !== null && (
            <p
              className="text-muted-foreground truncate font-mono text-xs"
              title={sourceCaption}
            >
              {sourceCaption}
            </p>
          )}
        </DialogHeader>

        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto pr-1">
          {showSourceStep ? (
            <>
              {previewError !== null && (
                <p className="text-destructive text-sm" role="alert">
                  {fmtError(previewError, intl)}
                </p>
              )}
              <div className="space-y-4">
                <div className="grid gap-1.5">
                  <Label htmlFor="plugin-github-url">
                    <FormattedMessage
                      id="settings.plugins.githubDialog.urlLabel"
                      defaultMessage="Repository URL"
                    />
                  </Label>
                  <Input
                    id="plugin-github-url"
                    value={githubUrl}
                    onChange={(event) => setGithubUrl(event.target.value)}
                    placeholder={intl.formatMessage({
                      id: "settings.plugins.githubDialog.urlHint",
                      defaultMessage: "https://github.com/owner/repo",
                    })}
                    disabled={isLoading || busy}
                  />
                </div>

                <div className="grid gap-1.5">
                  <Label htmlFor="plugin-github-ref">
                    <FormattedMessage
                      id="settings.plugins.githubDialog.refLabel"
                      defaultMessage="Branch, tag, or commit (optional)"
                    />
                  </Label>
                  <Input
                    id="plugin-github-ref"
                    value={githubRef}
                    onChange={(event) => setGithubRef(event.target.value)}
                    placeholder="main"
                    disabled={isLoading || busy}
                  />
                </div>

                <div className="grid gap-1.5">
                  <Label htmlFor="plugin-github-subdir">
                    <FormattedMessage
                      id="settings.plugins.githubDialog.subdirLabel"
                      defaultMessage="Subdirectory (optional)"
                    />
                  </Label>
                  <Input
                    id="plugin-github-subdir"
                    value={githubSubdir}
                    onChange={(event) => setGithubSubdir(event.target.value)}
                    placeholder="plugins/demo"
                    disabled={isLoading || busy}
                  />
                </div>

                {isLoading && (
                  <p className="text-muted-foreground text-sm" role="status">
                    <FormattedMessage
                      id="settings.plugins.githubDialog.fetching"
                      defaultMessage="Fetching repository…"
                    />
                  </p>
                )}
              </div>
            </>
          ) : (
            <>
              {isLoading && (
                <p className="text-muted-foreground text-sm" role="status">
                  <FormattedMessage
                    id="settings.plugins.installDialog.loadingPreview"
                    defaultMessage="Loading preview…"
                  />
                </p>
              )}
              {previewError !== null && (
                <p className="text-destructive text-sm" role="alert">
                  {fmtError(previewError, intl)}
                </p>
              )}

              {preview !== undefined && (
                <div className="space-y-4">
                  {replacePlugin !== undefined ? (
                    <p className="text-muted-foreground text-sm">
                      <FormattedMessage
                        id="settings.plugins.installDialog.replacing"
                        defaultMessage="Replacing {name}. Its name and slug stay the same."
                        values={{ name: replacePlugin.display_name }}
                      />
                    </p>
                  ) : (
                    <div className="grid gap-1.5">
                      <div className="flex items-center gap-1">
                        <Label htmlFor="plugin-name">
                          <FormattedMessage
                            id="settings.plugins.installDialog.nameLabel"
                            defaultMessage="Plugin name"
                          />
                        </Label>
                        <FieldHint
                          label={intl.formatMessage({
                            id: "settings.plugins.installDialog.nameHintAria",
                            defaultMessage: "Plugin name explanation",
                          })}
                        >
                          <FormattedMessage
                            id="settings.plugins.installDialog.nameHint"
                            defaultMessage={"The slug \"{slug}\" names this plugin's skills at runtime. Rename it if it is taken or unusable."}
                            values={{ slug }}
                          />
                        </FieldHint>
                      </div>
                      <Input
                        id="plugin-name"
                        value={name}
                        onChange={(event) => setEditedName(event.target.value)}
                        disabled={busy}
                      />
                      {defaultNameError !== null && (
                        <p className="text-destructive text-sm" role="alert">
                          <FormattedMessage
                            id="settings.plugins.installDialog.slugError"
                            defaultMessage="This name cannot be used: {detail}"
                            values={{ detail: defaultNameError }}
                          />
                        </p>
                      )}
                    </div>
                  )}

                  {/* A conflict disables Install; keep the reason above the
                  inventory lists so it never hides behind a long scroll. */}
                  {conflicts.length > 0 && (
                    <div className="text-destructive" role="alert">
                      <p className="text-sm font-medium">
                        <FormattedMessage
                          id="settings.plugins.installDialog.conflictsHeading"
                          defaultMessage="Duplicate skill names"
                        />
                      </p>
                      <p className="text-sm">{conflicts.join(", ")}</p>
                      <p className="text-muted-foreground text-sm">
                        <FormattedMessage
                          id="settings.plugins.conflictHint"
                          defaultMessage="The installer refuses this folder until the duplicates are resolved."
                        />
                      </p>
                    </div>
                  )}

                  {/* MCP servers need a consent decision, so they sit above the
                  passive skill inventory instead of at its tail. */}
                  {mcpServers.length > 0 && (
                    <div>
                      <p className="mb-1 text-sm font-medium">
                        <FormattedMessage
                          id="settings.plugins.installDialog.mcpHeading"
                          defaultMessage="MCP servers"
                        />
                        <span className="text-muted-foreground font-normal">
                          {" "}
                          ({mcpServers.length})
                        </span>
                      </p>
                      <ul className="space-y-2">
                        {mcpServers.map((server) => (
                          <li key={`mcp:${server.name}`} className="text-sm">
                            <span className="font-medium">{server.name}</span>
                            <span className="text-muted-foreground block font-mono text-xs">
                              {transportSummary(server.transport)}
                            </span>
                          </li>
                        ))}
                      </ul>
                    </div>
                  )}

                  {configRequests.length > 0 && (
                    <div>
                      <p className="mb-1 text-sm font-medium">
                        <FormattedMessage
                          id="settings.plugins.installDialog.configHeading"
                          defaultMessage="Needs configuration"
                        />
                        <span className="text-muted-foreground font-normal">
                          {" "}
                          ({configRequests.length})
                        </span>
                      </p>
                      <p className="text-muted-foreground mb-1 text-sm">
                        <FormattedMessage
                          id="settings.plugins.installDialog.configHint"
                          defaultMessage="Nothing is read by default; a checked variable is read only during install."
                        />
                      </p>
                      <McpConfigRequestList
                        requests={configRequests}
                        selected={envReads}
                        disabled={busy}
                        onToggle={(key, checked) => {
                          setEnvReads((prev) => {
                            const next = new Set(prev);
                            if (checked) next.add(key);
                            else next.delete(key);
                            return next;
                          });
                        }}
                      />
                    </div>
                  )}

                  {installable.length > 0 && (
                    <div>
                      <p className="mb-1 text-sm font-medium">
                        <FormattedMessage
                          id="settings.plugins.installDialog.skillsHeading"
                          defaultMessage="Skills"
                        />
                        <span className="text-muted-foreground font-normal">
                          {" "}
                          ({installable.length})
                        </span>
                      </p>
                      <ul className="space-y-2">
                        {installable.map((skill) => (
                          <li key={skill.dir} className="text-sm">
                            <span className="font-medium">{skill.name}</span>
                            {skill.description !== null && (
                              <span
                                className="text-muted-foreground line-clamp-2 break-words"
                                title={skill.description}
                              >
                                {skill.description}
                              </span>
                            )}
                          </li>
                        ))}
                      </ul>
                    </div>
                  )}

                  {installable.length === 0 && mcpServers.length === 0 && (
                    <p className="text-muted-foreground text-sm">
                      <FormattedMessage
                        id="settings.plugins.installDialog.noSkills"
                        defaultMessage="No installable skills or MCP servers were found in this folder."
                      />
                    </p>
                  )}

                  {skipped.length > 0 && (
                    <div>
                      <p className="mb-1 text-sm font-medium">
                        <FormattedMessage
                          id="settings.plugins.installDialog.skippedHeading"
                          defaultMessage="Will be skipped"
                        />
                        <span className="text-muted-foreground font-normal">
                          {" "}
                          ({skipped.length})
                        </span>
                      </p>
                      <ul className="space-y-2">
                        {skipped.map((skill) => (
                          <li key={skill.dir} className="text-sm">
                            <span className="font-medium">{skill.dir}</span>
                            <span className="text-muted-foreground block text-xs">
                              {skill.skip_reason}
                            </span>
                          </li>
                        ))}
                      </ul>
                    </div>
                  )}

                  {unsupported.length > 0 && (
                    <div>
                      <p className="mb-1 text-sm font-medium">
                        <FormattedMessage
                          id="settings.plugins.installDialog.unsupportedHeading"
                          defaultMessage="Not supported yet"
                        />
                        <span className="text-muted-foreground font-normal">
                          {" "}
                          ({unsupported.length})
                        </span>
                      </p>
                      <ul className="space-y-2">
                        {unsupported.map((item) => (
                          <li key={`${item.kind}:${item.name}`} className="text-sm">
                            <span className="font-medium">{item.name}</span>
                            <span className="text-muted-foreground block text-xs">
                              <UnsupportedReason kind={item.kind} />
                            </span>
                          </li>
                        ))}
                      </ul>
                    </div>
                  )}
                </div>
              )}
            </>
          )}
        </div>

        {installError !== null && (
          <p className="text-destructive shrink-0 text-sm" role="alert">
            {installError}
          </p>
        )}

        <DialogFooter className="shrink-0">
          <Button type="button" variant="outline" disabled={busy} onClick={onClose}>
            <FormattedMessage
              id="settings.plugins.installDialog.cancel"
              defaultMessage="Cancel"
            />
          </Button>
          {showSourceStep ? (
            <Button
              type="button"
              disabled={!canPreview}
              onClick={previewGithubSource}
            >
              <FormattedMessage
                id="settings.plugins.githubDialog.preview"
                defaultMessage="Review install"
              />
            </Button>
          ) : (
            <Button
              type="button"
              disabled={!canInstall}
              onClick={() => void install()}
            >
              {busy ? (
                <FormattedMessage
                  id="settings.plugins.installDialog.installing"
                  defaultMessage="Installing…"
                />
              ) : replacePlugin !== undefined ? (
                <FormattedMessage
                  id="settings.plugins.installDialog.reinstallConfirm"
                  defaultMessage="Reinstall"
                />
              ) : (
                <FormattedMessage
                  id="settings.plugins.installDialog.confirm"
                  defaultMessage="Install"
                />
              )}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
