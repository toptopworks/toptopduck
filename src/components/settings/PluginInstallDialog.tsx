import { useState } from "react";
import { FormattedMessage, useIntl } from "react-intl";
import { useQuery } from "@tanstack/react-query";

import {
  installPluginGithub,
  installPluginLocalDir,
  previewPluginGithub,
  previewPluginLocalDir,
} from "../../api";
import { fmtError } from "../../lib/error-presentation";
import type {
  PluginMcpConfigRequest,
  PluginPreviewMcpTransport,
  PluginUnsupportedKind,
} from "../../types/plugins";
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

/** One config request's stable identity (server + face + key + var). */
function requestKey(request: PluginMcpConfigRequest): string {
  return [request.server, request.face, request.key, request.var].join("\u0000");
}

/** The consent row's transport summary: the full stdio command line (+ cwd)
 *  or the remote URL. Never translated -- these are package values. */
function transportSummary(transport: PluginPreviewMcpTransport): string {
  if (transport.kind === "remote") return transport.url;
  const argv = [transport.command, ...transport.args].join(" ");
  return transport.cwd ? `${argv}  (cwd: ${transport.cwd})` : argv;
}

/** The two install surfaces the consent dialog serves (#1754 / #1756). The
 *  GitHub arm carries the user's raw inputs; the backend fetches and scans. */
export type PluginInstallSource =
  | { kind: "local"; dir: string }
  | { kind: "github"; url: string; gitRef: string; subdir: string };

export function PluginInstallDialog({
  source,
  onClose,
  onInstalled,
}: {
  source: PluginInstallSource;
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

  const {
    data: preview,
    error: previewError,
    isLoading,
  } = useQuery({
    queryKey: ["plugins", "preview", source],
    queryFn: () =>
      source.kind === "local"
        ? previewPluginLocalDir(source.dir)
        : previewPluginGithub(source.url, source.gitRef, source.subdir),
    retry: false,
  });

  const name = editedName ?? preview?.suggested_name ?? "";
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
    name === preview?.suggested_name ? preview?.slug_error ?? null : null;

  async function install() {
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
        source.kind === "local"
          ? await installPluginLocalDir(source.dir, name, reads)
          : await installPluginGithub(
              source.url,
              source.gitRef,
              source.subdir,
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
      <DialogContent className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>
            <FormattedMessage
              id="settings.plugins.installDialog.title"
              defaultMessage="Install plugin"
            />
          </DialogTitle>
          <DialogDescription>
            {source.kind === "local" ? (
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
        </DialogHeader>

        {isLoading && <p className="text-muted-foreground text-sm">…</p>}
        {previewError !== null && (
          <p className="text-destructive text-sm" role="alert">
            {fmtError(previewError, intl)}
          </p>
        )}

        {preview !== undefined && (
          <div className="space-y-4">
            <div className="space-y-1">
              <label className="text-sm font-medium" htmlFor="plugin-name">
                <FormattedMessage
                  id="settings.plugins.installDialog.nameLabel"
                  defaultMessage="Plugin name"
                />
              </label>
              <Input
                id="plugin-name"
                value={name}
                onChange={(event) => setEditedName(event.target.value)}
                disabled={busy}
              />
              <FieldHint label="plugin-name">
                <FormattedMessage
                  id="settings.plugins.installDialog.nameHint"
                  defaultMessage={"The slug \"{slug}\" names this plugin's skills at runtime. Rename it if it is taken or unusable."}
                  values={{ slug }}
                />
              </FieldHint>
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

            <div>
              <p className="mb-1 text-sm font-medium">
                <FormattedMessage
                  id="settings.plugins.installDialog.skillsHeading"
                  defaultMessage="Will install"
                />
              </p>
              {installable.length === 0 && mcpServers.length === 0 ? (
                <p className="text-muted-foreground text-sm">
                  <FormattedMessage
                    id="settings.plugins.installDialog.noSkills"
                    defaultMessage="No installable skills or MCP servers were found in this folder."
                  />
                </p>
              ) : (
                <ul className="space-y-1">
                  {installable.map((skill) => (
                    <li key={skill.dir} className="text-sm">
                      <span className="font-medium">{skill.name}</span>
                      {skill.description !== null && (
                        <span className="text-muted-foreground">
                          {" "}
                          — {skill.description}
                        </span>
                      )}
                    </li>
                  ))}
                  {mcpServers.map((server) => (
                    <li key={`mcp:${server.name}`} className="text-sm">
                      <span className="font-medium">{server.name}</span>
                      <span className="text-muted-foreground">
                        {" "}
                        —{" "}
                        <FormattedMessage
                          id="settings.plugins.installDialog.mcpServerLabel"
                          defaultMessage="MCP server:"
                        />{" "}
                        <span className="font-mono text-xs">
                          {transportSummary(server.transport)}
                        </span>
                      </span>
                    </li>
                  ))}
                </ul>
              )}
            </div>

            {configRequests.length > 0 && (
              <div>
                <p className="mb-1 text-sm font-medium">
                  <FormattedMessage
                    id="settings.plugins.installDialog.configHeading"
                    defaultMessage="Needs configuration"
                  />
                </p>
                <p className="text-muted-foreground mb-1 text-sm">
                  <FormattedMessage
                    id="settings.plugins.installDialog.configHint"
                    defaultMessage="Nothing is read from your environment by default. Check a variable to read it from the host environment during install."
                  />
                </p>
                <ul className="space-y-1">
                  {configRequests.map((request) => {
                    const key = requestKey(request);
                    return (
                      <li key={key} className="text-sm">
                        <label className="flex cursor-pointer items-start gap-2">
                          <input
                            type="checkbox"
                            className="mt-0.5 size-4 shrink-0 cursor-pointer"
                            checked={envReads.has(key)}
                            disabled={busy}
                            onChange={(event) => {
                              setEnvReads((prev) => {
                                const next = new Set(prev);
                                if (event.target.checked) next.add(key);
                                else next.delete(key);
                                return next;
                              });
                            }}
                          />
                          <span>
                            <FormattedMessage
                              id="settings.plugins.installDialog.configRequest"
                              defaultMessage="Read ${var} from the host environment for {key} on {server}"
                              values={{
                                var: request.var,
                                key: request.key,
                                server: request.server,
                              }}
                            />
                            {request.secret && (
                              <span className="text-muted-foreground">
                                {" · "}
                                <FormattedMessage
                                  id="settings.plugins.installDialog.configSecret"
                                  defaultMessage="stored in the keychain"
                                />
                              </span>
                            )}
                          </span>
                        </label>
                      </li>
                    );
                  })}
                </ul>
              </div>
            )}

            {skipped.length > 0 && (
              <div>
                <p className="mb-1 text-sm font-medium">
                  <FormattedMessage
                    id="settings.plugins.installDialog.skippedHeading"
                    defaultMessage="Will be skipped"
                  />
                </p>
                <ul className="space-y-1">
                  {skipped.map((skill) => (
                    <li key={skill.dir} className="text-muted-foreground text-sm">
                      <span className="font-medium">{skill.dir}</span> —{" "}
                      {skill.skip_reason}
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
                </p>
                <ul className="space-y-1">
                  {unsupported.map((item) => (
                    <li
                      key={`${item.kind}:${item.name}`}
                      className="text-muted-foreground text-sm"
                    >
                      <span className="font-medium">{item.name}</span> —{" "}
                      <span>
                        <UnsupportedReason kind={item.kind} />
                      </span>
                    </li>
                  ))}
                </ul>
              </div>
            )}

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
          </div>
        )}

        {installError !== null && (
          <p className="text-destructive text-sm" role="alert">
            {installError}
          </p>
        )}

        <DialogFooter>
          <Button type="button" variant="outline" disabled={busy} onClick={onClose}>
            <FormattedMessage
              id="settings.plugins.installDialog.cancel"
              defaultMessage="Cancel"
            />
          </Button>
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
            ) : (
              <FormattedMessage
                id="settings.plugins.installDialog.confirm"
                defaultMessage="Install"
              />
            )}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
