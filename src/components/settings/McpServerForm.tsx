import { useMemo, useRef, useState } from "react";
import { Loader2, Plus, Trash2 } from "lucide-react";
import { FormattedMessage, useIntl } from "react-intl";

import {
  type McpProbeResult,
  type McpServerConfig,
  type McpServerDraft,
  type McpTransport,
} from "../../types/mcp";
import {
  clearMcpServerHeaderSecret,
  clearMcpServerSecret,
  probeMcpServer,
  setMcpServerHeaderSecret,
  setMcpServerSecret,
  upsertMcpServer,
} from "../../api";
import { fmtError } from "../../lib/error-presentation";
import {
  configToWebJson,
  normalizeJsonToConfig,
} from "../../lib/mcp-json-parse";
import { cn } from "../../lib/utils";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Label } from "../ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../ui/select";
import { Textarea } from "../ui/textarea";
import {
  FoldHead,
  PaneBackLink,
  PaneHeader,
  RowRemoveButton,
  SettingsCard,
  SettingsRow,
} from "./settings-chrome";
import {
  collectSecretValues,
  finalizeMcpCredentials,
  finalizeMcpServer,
  headerFaceOf,
  partitionKvEntries,
  restorePendingSecrets,
  withDormantEnv,
  type KvEntry,
  type McpDormantEnv,
  type McpFinalizeIpc,
  type McpSecretFaces,
  type SecretKeyFaces,
} from "./mcp-finalize";

// The real ipc boundary for the secret lifecycle species: the api module's
// functions, handed to finalizeMcpServer as one object. Component tests mock
// the api module, so the mocks flow through the species unchanged.
const mcpIpc: McpFinalizeIpc = {
  upsertMcpServer,
  setMcpServerSecret,
  setMcpServerHeaderSecret,
  clearMcpServerSecret,
  clearMcpServerHeaderSecret,
  probeMcpServer,
};

// MCP server add / edit form (issue #388). A full-page replacement for the
// server list with Form / JSON dual-mode, bidirectional sync, and a save flow
// owned by the secret lifecycle species (mcp-finalize, issue #1115): upsert →
// minted id → secret writes → deleted-account clears → auto probe; the
// onSaved callback returns the finalized config + probe result to the list.
//
// Secrets never appear in the JSON view — only the keychain_env_keys /
// keychain_header_keys key names. Secret values are transient form state; on
// save they go to the OS keychain and are never serialized into app-config.
//
// Issue #901: the key-value editors split by transport — stdio shows the env
// editor (env + keychain_env_keys), http/sse shows the headers editor
// (transport.headers + keychain_header_keys). A legacy remote row's env
// entries are DORMANT: preserved through edits (dormantEnvRef below),
// invisible in both editors, never re-routed.
//
// Issue #904 credential lifecycle, two semantics per secret row:
// - DELETED row → the keychain account is cleared at save (the form's
//   pending-deleted list drives clearMcpServer*Secret; only an explicit row
//   removal records a name — a transport flip or a JSON paste never does, so
//   dormancy survives, which is also why the cleanup lives here and not in
//   the backend upsert's blind diff. A recorded deletion survives a mode
//   switch and clears at the next save of either mode — explicit deletion
//   intent is honored wherever the save happens).
// - EXISTING row left EMPTY → the stored keychain value is kept (a save only
//   writes non-empty values); the editor shows this hint.
// A pure JSON save (no row deleted this session) clears nothing: pasting
// replaces the config shape without any credential-management action —
// accepted gap.

// Monotonic counter for stable KvEntry keys (H1: index-based keys break
// focus/cursor when rows are inserted or deleted mid-list).
let entrySeq = 0;

export type McpServerFormProps = {
  /** Blank server (empty id) for add; existing server for edit. */
  initialServer: McpServerConfig;
  /** Distinguishes the title + whether keychain secrets already exist. */
  isEdit: boolean;
  /** Called after the full save + probe flow completes. The parent syncs the
   *  finalized config into React state, stores the probe result, and switches
   *  back to the list view. */
  onSaved: (finalized: McpServerConfig, probeResult: McpProbeResult) => void;
  /** Return to the list without saving. */
  onCancel: () => void;
  /** Plugin-owned server edit (#1781): the config is plugin-managed and
   *  read-only; only the declared credential rows can be edited. The save
   *  skips the upsert and never touches the config entry. */
  isCredentialsOnly?: boolean;
};

type FormMode = "form" | "json";

/** Build the initial key-value entry list from a plain map + its keychain
 *  key names (value empty — the keychain is one-way): non-secret entries
 *  from the map, secret entries from the key list. Shared by the env face
 *  (env + keychain_env_keys) and the header face (transport.headers +
 *  keychain_header_keys, issue #901). */
function initKvEntries(
  plain: Record<string, string>,
  secretKeys: string[],
): KvEntry[] {
  const entries: KvEntry[] = Object.entries(plain).map(([key, value]) => ({
    id: entrySeq++,
    key,
    value,
    isSecret: false,
  }));
  for (const key of secretKeys) {
    entries.push({ id: entrySeq++, key, value: "", isSecret: true });
  }
  return entries;
}

/** The add / remove / update triplet one key-value editor drives. Shared by
 *  both faces (env / headers, issue #904 fold) so the row lifecycle exists
 *  exactly once. */
type KvEntryActions = {
  add: () => void;
  remove: (index: number) => void;
  // The row id is minted once at add-time and keys the row for its whole
  // life (H1 stable-row-key); the patch type excludes it so the type
  // system rejects an id-overwriting update.
  update: (index: number, patch: Partial<Omit<KvEntry, "id">>) => void;
};

/** Build one face's row-action triplet over its state setter (issue #904
 *  fold: the six per-face handlers collapse to two factory calls). The
 *  updater stays pure — face-specific side effects (deletion recording)
 *  wrap these in the component. */
function kvEntryActions(
  setEntries: React.Dispatch<React.SetStateAction<KvEntry[]>>,
): KvEntryActions {
  return {
    add: () =>
      setEntries((prev) => [
        ...prev,
        { id: entrySeq++, key: "", value: "", isSecret: false },
      ]),
    remove: (index) => setEntries((prev) => prev.filter((_, i) => i !== index)),
    update: (index, patch) =>
      setEntries((prev) =>
        prev.map((entry, i) => (i === index ? { ...entry, ...patch } : entry)),
      ),
  };
}

export function McpServerForm({
  initialServer,
  isEdit,
  onSaved,
  onCancel,
  isCredentialsOnly = false,
}: McpServerFormProps) {
  const intl = useIntl();

  // Server id state — updated after upsert so a retry (after a secret-write
  // failure) sends the minted id instead of "", preventing Rust from creating
  // a duplicate server (C1).
  const [serverId, setServerId] = useState(initialServer.id);

  // Pending secret values captured before a Form→JSON switch so they survive
  // the round-trip (H2: buildConfigFromForm serializes only key names, and
  // initKvEntries reconstructs with empty values). One ref per face (issue
  // #901): an env key and a header key may share a name.
  const pendingEnvSecrets = useRef<Record<string, string>>({});
  const pendingHeaderSecrets = useRef<Record<string, string>>({});

  // Secret names whose keychain accounts a deleted row must clear at save
  // (issue #904). Only an EXPLICIT Form-mode row removal records a name: a
  // transport flip (remote→stdio swaps the editor, headers go dormant) and a
  // JSON-mode paste replace the entry lists without deletion intent, so they
  // record nothing — the backend upsert's blind diff would misread a flip as
  // deletions; that is why this cleanup lives in the form. A recorded name
  // survives mode switches and clears at the next save of either mode.
  const deletedSecretKeysRef = useRef<SecretKeyFaces>({
    env: [],
    header: [],
  });

  // A legacy remote row's env face rides here while the form is open
  // (issue #901 dormancy): the env editor shows nothing on a remote
  // transport, configToWebJson serializes none of it, but the save path
  // puts the ORIGINAL env values + secret key names back so an edit never
  // drops or migrates them.
  const dormantEnvRef = useRef<McpDormantEnv>(
    initialServer.transport.type === "stdio"
      ? { env: {}, keychainEnvKeys: [] }
      : {
          env: initialServer.env,
          keychainEnvKeys: initialServer.keychain_env_keys,
        },
  );

  // --- Flat form state (single source of truth for Form mode) ---------------
  const [displayName, setDisplayName] = useState(initialServer.display_name);
  const [transportType, setTransportType] = useState<"stdio" | "sse" | "http">(
    initialServer.transport.type,
  );
  const [command, setCommand] = useState(
    initialServer.transport.type === "stdio"
      ? initialServer.transport.command
      : "",
  );
  const [argsText, setArgsText] = useState(
    initialServer.transport.type === "stdio"
      ? initialServer.transport.args.join(" ")
      : "",
  );
  const [url, setUrl] = useState(
    "url" in initialServer.transport ? initialServer.transport.url : "",
  );
  // The env editor's rows: populated only on a stdio transport (a remote
  // transport's key-value face is headers, below).
  const [envEntries, setEnvEntries] = useState<KvEntry[]>(() =>
    initialServer.transport.type === "stdio"
      ? initKvEntries(initialServer.env, initialServer.keychain_env_keys)
      : [],
  );
  // The headers editor's rows: populated only on an http/sse transport
  // (issue #901).
  const headerFace = headerFaceOf(initialServer);
  const [headerEntries, setHeaderEntries] = useState<KvEntry[]>(() =>
    initialServer.transport.type === "stdio"
      ? []
      : initKvEntries(headerFace.plain, headerFace.secretKeys),
  );
  const [timeoutMs, setTimeoutMs] = useState(
    initialServer.timeout_ms !== null ? String(initialServer.timeout_ms) : "",
  );

  // --- JSON mode state -------------------------------------------------------
  const [mode, setMode] = useState<FormMode>("form");
  const [jsonText, setJsonText] = useState("");
  const [jsonError, setJsonError] = useState<string | null>(null);

  // --- Save flow state -------------------------------------------------------
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Field validation: name is always required; command (stdio) or url
  // (sse/http) is required based on transport type. Disables the Add/Save
  // button until the minimum required fields are filled.
  const isFormValid = useMemo(() => {
    // A credentials-only edit changes no config field, so there is nothing
    // to validate; the server already exists with its plugin-owned values.
    if (isCredentialsOnly) return true;
    if (mode === "json") {
      try {
        const c = normalizeJsonToConfig(JSON.parse(jsonText), serverId);
        if (!c.display_name?.trim()) return false;
        return c.transport.type === "stdio"
          ? !!c.transport.command?.trim()
          : !!c.transport.url?.trim();
      } catch {
        return false;
      }
    }
    return (
      displayName.trim() !== "" &&
      (transportType === "stdio" ? command.trim() !== "" : url.trim() !== "")
    );
  }, [
    isCredentialsOnly,
    mode,
    jsonText,
    displayName,
    transportType,
    command,
    url,
    serverId,
  ]);

  // Build a McpServerDraft from the current form fields (no `enabled` — the
  // save below is the single assembly point that stamps it; #659). The
  // key-value editors split by transport (issue #901): stdio → env +
  // keychain_env_keys; http/sse → transport.headers + keychain_header_keys,
  // with the dormant env carried through untouched.
  function buildConfigFromForm(): McpServerDraft {
    // Guard against NaN: type="number" rejects most non-numeric input, but
    // a paste / programmatic value could still produce NaN (Rust rejects it,
    // surfacing an error — cleaner to fall back to null here).
    const timeout_ms =
      timeoutMs.trim() && !Number.isNaN(Number(timeoutMs))
        ? Number(timeoutMs)
        : null;

    if (transportType === "stdio") {
      const { plain: env, secretKeys: keychainEnvKeys } =
        partitionKvEntries(envEntries);
      const transport: McpTransport = {
        type: "stdio",
        command,
        args: argsText.trim() ? argsText.trim().split(/\s+/) : [],
        // The form does not edit `cwd`; preserve an installed value so a
        // form save does not silently drop it (#1757).
        cwd:
          initialServer.transport.type === "stdio"
            ? initialServer.transport.cwd ?? null
            : null,
      };
      return {
        id: serverId,
        display_name: displayName,
        transport,
        env,
        keychain_env_keys: keychainEnvKeys,
        keychain_header_keys: [],
        timeout_ms,
      };
    }

    const { plain: headers, secretKeys: keychainHeaderKeys } =
      partitionKvEntries(headerEntries);
    const transport: McpTransport = { type: transportType, url, headers };
    return {
      id: serverId,
      display_name: displayName,
      transport,
      // Dormancy (issue #901): the remote save restores the ORIGINAL env
      // face the row carried in — no migration, no deletion, no editor
      // visibility.
      env: dormantEnvRef.current.env,
      keychain_env_keys: dormantEnvRef.current.keychainEnvKeys,
      keychain_header_keys: keychainHeaderKeys,
      timeout_ms,
    };
  }

  /** Parse JSON text into a McpServerDraft, returning an error string on
   *  failure. Accepts our internal format AND common web formats (Claude
   *  Desktop `{"mcpServers": {...}}`, bare `{"name": {...}}` — the first entry
   *  is used). Shared by mode-switch and save (M7). */
  function tryParseConfig(
    text: string,
  ): { ok: true; config: McpServerDraft } | { ok: false; error: string } {
    try {
      const raw = JSON.parse(text);
      return { ok: true, config: normalizeJsonToConfig(raw, serverId) };
    } catch (e) {
      return { ok: false, error: fmtError(e, intl) };
    }
  }

  /** Sync FROM JSON text → flat form state (called when switching JSON → Form). */
  function syncFromJson(parsed: McpServerDraft): void {
    setDisplayName(parsed.display_name);
    setTransportType(parsed.transport.type);
    if (parsed.transport.type === "stdio") {
      setCommand(parsed.transport.command);
      setArgsText(parsed.transport.args.join(" "));
      setUrl("");
      dormantEnvRef.current = { env: {}, keychainEnvKeys: [] };
      setEnvEntries(
        // Restore secret values captured before the Form→JSON switch so
        // they survive the round-trip (H2).
        restorePendingSecrets(
          initKvEntries(parsed.env, parsed.keychain_env_keys),
          pendingEnvSecrets.current,
        ),
      );
      setHeaderEntries([]);
    } else {
      setUrl(parsed.transport.url);
      setCommand("");
      setArgsText("");
      // Dormancy (issue #901): a remote draft's env face rides the ref.
      // The web format cannot express a remote row's env (configToWebJson
      // serializes headers only), so an EMPTY parsed face means "unchanged"
      // -- keep the ref across the round trip. Only an internal-format
      // paste that explicitly carries env entries replaces it.
      if (
        Object.keys(parsed.env).length > 0 ||
        parsed.keychain_env_keys.length > 0
      ) {
        dormantEnvRef.current = {
          env: parsed.env,
          keychainEnvKeys: parsed.keychain_env_keys,
        };
      }
      setEnvEntries([]);
      const face = headerFaceOf(parsed);
      setHeaderEntries(
        restorePendingSecrets(
          initKvEntries(face.plain, face.secretKeys),
          pendingHeaderSecrets.current,
        ),
      );
    }
    setTimeoutMs(parsed.timeout_ms !== null ? String(parsed.timeout_ms) : "");
  }

  function handleSwitchMode(next: FormMode) {
    if (next === mode) return;
    if (next === "json") {
      // Capture ALL secret key names + values before serializing so they
      // survive the JSON round-trip (H2). The web-format serializer includes
      // secret key names with blanked values; the actual values are restored
      // from the pending refs on the JSON → Form switch. One ref per face
      // (issue #901).
      // collectSecretValues doubles as the capture (H2 round-trip; empty
      // values are unobservable — restore skips them by truthiness).
      pendingEnvSecrets.current = collectSecretValues(envEntries);
      pendingHeaderSecrets.current = collectSecretValues(headerEntries);
      // Serialize into the common web format (bare server map) so the user
      // sees and edits the same shape they'd copy from online docs.
      const config = buildConfigFromForm();
      setJsonText(configToWebJson(config));
      setJsonError(null);
    } else {
      // Parse JSON text → form state. If invalid, abort the switch and show
      // an error so the user can fix the JSON before returning to Form mode.
      const result = tryParseConfig(jsonText);
      if (!result.ok) {
        setJsonError(result.error);
        return;
      }
      // Key names come solely from the parsed JSON (configToWebJson includes
      // secret keys as blanked entries; normalizeJsonToConfig re-detects them
      // on parse-back). The pending refs only restore VALUES via
      // syncFromJson — do NOT merge key names back, as the user may have
      // intentionally deleted them from the JSON.
      syncFromJson(result.config);
      setJsonError(null);
    }
    setMode(next);
  }

  // One action triplet per face (issue #904 fold of the six per-face
  // handlers); the remove wrappers layer deletion recording on top.
  const envActions = kvEntryActions(setEnvEntries);
  const headerActions = kvEntryActions(setHeaderEntries);

  function removeEnvEntry(index: number) {
    const entry = envEntries[index];
    if (entry?.isSecret && entry.key) {
      deletedSecretKeysRef.current.env.push(entry.key);
    }
    envActions.remove(index);
  }

  function removeHeaderEntry(index: number) {
    const entry = headerEntries[index];
    if (entry?.isSecret && entry.key) {
      deletedSecretKeysRef.current.header.push(entry.key);
    }
    headerActions.remove(index);
  }

  /** The save shell: the busy gate, the error reset, and a fatal step's
   *  rejection landing on the form's error line. */
  async function runSave(write: () => Promise<void>) {
    setSaving(true);
    setError(null);
    try {
      await write();
    } catch (e) {
      setError(fmtError(e, intl));
    } finally {
      setSaving(false);
    }
  }

  async function handleSave() {
    // The secret faces every save carries: one value map per face (issue
    // #901 — env secrets and header secrets go to distinct keychain
    // accounts; JSON mode never writes keychain values) plus the recorded
    // row deletions (issue #904 — only Form-mode row removals record
    // names, so flips, pastes, and a pure JSON save clear nothing).
    const faces: McpSecretFaces = {
      envSecrets: mode === "form" ? collectSecretValues(envEntries) : {},
      headerSecrets: mode === "form" ? collectSecretValues(headerEntries) : {},
      deletedKeys: deletedSecretKeysRef.current,
    };

    // A plugin-owned server's save (#1781) builds no config at all: the
    // plugin record owns the entry, so neither the draft nor the JSON checks
    // below apply. Writing the credentials and probing is the whole save —
    // an upsert would make the live config drift from the record and the
    // repair path would pull it back.
    if (isCredentialsOnly) {
      await runSave(async () => {
        const probeResult = await finalizeMcpCredentials(
          initialServer,
          faces,
          { ipc: mcpIpc, formatError: (e) => fmtError(e, intl) },
        );
        onSaved(initialServer, probeResult);
      });
      return;
    }

    // Build the draft from the active mode (no `enabled` — neither mode
    // edits it; the assembly below stamps the real value).
    let draft: McpServerDraft;
    // Secret keys the JSON TEXT itself declared (issue #901): only these
    // need the Form-mode value entry below -- a remote row's dormant
    // keychain keys (restored out-of-band by withDormantEnv) already have
    // keychain values and must not block the save.
    let jsonSecretKeys: string[] = [];
    if (mode === "json") {
      const result = tryParseConfig(jsonText);
      if (!result.ok) {
        setJsonError(result.error);
        return;
      }
      jsonSecretKeys = [
        ...result.config.keychain_env_keys,
        ...result.config.keychain_header_keys,
      ];
      // Dormancy (issue #901): the JSON text cannot carry a remote row's
      // dormant env face (the web format has no field for it), so an empty
      // parsed face keeps the ref's face -- the same preservation the Form
      // path's buildConfigFromForm applies. An internal-format paste that
      // explicitly carries env entries wins.
      draft = withDormantEnv(result.config, dormantEnvRef.current);
    } else {
      draft = buildConfigFromForm();
    }

    // ADR-0106 + #659: `enabled` is owned by the settings row toggle, not
    // this form (neither Form nor JSON mode edits it). This is the SINGLE
    // assembly point — preserve the existing value on edit (a disabled
    // server stays disabled through an edit) and save enabled for a new
    // server (the blank add-mode initialServer carries `enabled: true`,
    // Decision 4's explicit-intent default).
    const config: McpServerConfig = {
      ...draft,
      enabled: initialServer.enabled,
    };

    // In JSON mode the normalizer detects secret key names but drops their
    // values (secrets must go to the OS keychain, not config). Block save
    // and prompt the user to enter values via Form mode, otherwise the
    // config is written with keychain keys that have no keychain entries.
    // Both faces apply (issue #901): env secrets and header secrets -- but
    // only keys the JSON text itself declared; a legacy remote row's
    // dormant keychain keys already have keychain values.
    if (jsonSecretKeys.length > 0) {
      setError(
        intl.formatMessage(
          {
            id: "settings.mcp.form.secretsRequireFormMode",
            defaultMessage:
              "Secret keys detected ({keys}). Switch to Form mode to enter their values before saving.",
          },
          { keys: jsonSecretKeys.join(", ") },
        ),
      );
      return;
    }

    await runSave(async () => {
      // The five-step save orchestration — upsert → persist minted id →
      // secret writes → deleted-account clears → probe — lives in the
      // secret lifecycle species (issue #1115). A fatal step (upsert or a
      // secret write) rejects into the shell's catch; clear and probe
      // failures ride the probe result's error channel so the row surfaces
      // them while the save still completes (C2).
      const { finalized, probeResult } = await finalizeMcpServer(
        config,
        faces,
        {
          ipc: mcpIpc,
          formatError: (e) => fmtError(e, intl),
          onUpserted: (f) => setServerId(f.id),
        },
      );
      // Hand the finalized config + probe result back to the list.
      onSaved(finalized, probeResult);
    });
  }

  const title = isCredentialsOnly ? (
    <FormattedMessage
      id="settings.mcp.form.credentialsTitle"
      defaultMessage="Edit stored credentials"
    />
  ) : isEdit ? (
    <FormattedMessage
      id="settings.mcp.form.editTitle"
      defaultMessage="Edit MCP server"
    />
  ) : (
    <FormattedMessage
      id="settings.mcp.form.addTitle"
      defaultMessage="New MCP server"
    />
  );

  return (
    <div data-testid="mcp-server-form">
      {/* Back link */}
      <PaneBackLink onClick={onCancel} disabled={saving}>
        <FormattedMessage
          id="settings.mcp.backToList"
          defaultMessage="Back to MCP list"
        />
      </PaneBackLink>

      <PaneHeader
        size="form"
        title={title}
        description={(
          isCredentialsOnly ? (
            <FormattedMessage
              id="settings.mcp.form.credentialsDescription"
              defaultMessage="This server is managed by its plugin, so its configuration is read-only. You can update the stored credentials here; re-consenting to a plugin update may overwrite them."
            />
          ) : (
            <FormattedMessage
              id="settings.mcp.form.description"
              defaultMessage="Set how this server connects. Secrets are kept in your system credential store and never appear in the config file."
            />
          )
        )}
        action={
          isCredentialsOnly ? undefined : (
            <div className="flex items-center gap-2">
              {/* Form / JSON toggle */}
              <div className="bg-muted rounded-md flex p-0.5">
                <ModeButton
                  active={mode === "form"}
                  disabled={saving}
                  onClick={() => handleSwitchMode("form")}
                >
                  <FormattedMessage
                    id="settings.mcp.form.modeForm"
                    defaultMessage="Form"
                  />
                </ModeButton>
                <ModeButton
                  active={mode === "json"}
                  disabled={saving}
                  onClick={() => handleSwitchMode("json")}
                >
                  <FormattedMessage
                    id="settings.mcp.form.modeJson"
                    defaultMessage="JSON"
                  />
                </ModeButton>
              </div>
            </div>
          )
        }
      />

      <SettingsCard data-testid="mcp-server-form-card" className="divide-y-0">
        {mode === "form" ? (
          <FormView
            displayName={displayName}
            onDisplayName={setDisplayName}
            transportType={transportType}
            onTransportType={setTransportType}
            command={command}
            onCommand={setCommand}
            argsText={argsText}
            onArgsText={setArgsText}
            url={url}
            onUrl={setUrl}
            envEntries={envEntries}
            envActions={{
              add: envActions.add,
              remove: removeEnvEntry,
              update: envActions.update,
            }}
            headerEntries={headerEntries}
            headerActions={{
              add: headerActions.add,
              remove: removeHeaderEntry,
              update: headerActions.update,
            }}
            timeoutMs={timeoutMs}
            onTimeoutMs={setTimeoutMs}
            isCredentialsOnly={isCredentialsOnly}
          />
        ) : (
          <JsonView
            jsonText={jsonText}
            onJsonText={setJsonText}
            jsonError={jsonError}
          />
        )}

        {mode === "json" && (
          <p className="text-muted-foreground px-4 py-1.5 text-sm">
            <FormattedMessage
              id="settings.mcp.form.jsonHint"
              defaultMessage="Supports pasting {example1} or {example2} directly."
              values={{
                example1: "{\"server-name\": {...}}",
                example2: "{\"mcpServers\": {\"server-name\": {...}}}",
              }}
            />
          </p>
        )}

        {error && (
          <p className="settings-error text-destructive px-4 py-1.5 text-sm">
            {error}
          </p>
        )}

        {/* Save / Cancel */}
        <div className="flex items-center gap-2 px-4 py-3">
          <Button
            type="button"
            disabled={!isFormValid || saving}
            onClick={() => void handleSave()}
          >
            {saving && <Loader2 className="size-4 animate-spin" aria-hidden />}
            {saving ? (
              <FormattedMessage id="common.saving" defaultMessage="Saving…" />
            ) : isEdit ? (
              <FormattedMessage id="common.save" defaultMessage="Save" />
            ) : (
              <FormattedMessage id="common.add" defaultMessage="Add" />
            )}
          </Button>
          <Button
            type="button"
            variant="ghost"
            disabled={saving}
            onClick={onCancel}
          >
            <FormattedMessage id="common.cancel" defaultMessage="Cancel" />
          </Button>
        </div>
      </SettingsCard>
    </div>
  );
}

// --- Mode toggle button ------------------------------------------------------

function ModeButton({
  active,
  disabled,
  onClick,
  children,
}: {
  active: boolean;
  disabled: boolean;
  onClick: () => void;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className={cn(
        "rounded-[5px] px-3 py-1 text-xs font-medium transition-colors",
        "focus-visible:outline-ring focus-visible:outline-2 focus-visible:outline-offset-2",
        active
          ? "bg-background text-foreground shadow-sm"
          : "text-muted-foreground hover:text-foreground",
      )}
      aria-pressed={active}
    >
      {children}
    </button>
  );
}

// --- Form view ---------------------------------------------------------------

type FormViewProps = {
  displayName: string;
  onDisplayName: (v: string) => void;
  transportType: "stdio" | "sse" | "http";
  onTransportType: (v: "stdio" | "sse" | "http") => void;
  command: string;
  onCommand: (v: string) => void;
  argsText: string;
  onArgsText: (v: string) => void;
  url: string;
  onUrl: (v: string) => void;
  envEntries: KvEntry[];
  envActions: KvEntryActions;
  headerEntries: KvEntry[];
  headerActions: KvEntryActions;
  timeoutMs: string;
  onTimeoutMs: (v: string) => void;
  /** Plugin-owned server (#1781): every config control is read-only. */
  isCredentialsOnly: boolean;
};

function FormView({
  displayName,
  onDisplayName,
  transportType,
  onTransportType,
  command,
  onCommand,
  argsText,
  onArgsText,
  url,
  onUrl,
  envEntries,
  envActions,
  headerEntries,
  headerActions,
  timeoutMs,
  onTimeoutMs,
  isCredentialsOnly,
}: FormViewProps) {
  return (
    <>
      <SettingsRow
        className="py-2.5"
        title={(
          <Label htmlFor="mcp-display-name" className="text-muted-foreground">
            <FormattedMessage
              id="common.name"
              defaultMessage="Name"
            />
          </Label>
        )}
      >
        <Input
          id="mcp-display-name"
          value={displayName}
          disabled={isCredentialsOnly}
          onChange={(e) => onDisplayName(e.target.value)}
          placeholder="my-mcp-server"
        />
      </SettingsRow>

      <SettingsRow
        className="py-2.5"
        title={(
          <Label htmlFor="mcp-transport" className="text-muted-foreground">
            <FormattedMessage
              id="settings.mcp.form.type"
              defaultMessage="Type"
            />
          </Label>
        )}
      >
        <Select
          value={transportType}
          onValueChange={(v) => onTransportType(v as "stdio" | "sse" | "http")}
        >
          <SelectTrigger id="mcp-transport" disabled={isCredentialsOnly}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="stdio">stdio</SelectItem>
            <SelectItem value="http">HTTP</SelectItem>
            <SelectItem value="sse">SSE</SelectItem>
          </SelectContent>
        </Select>
      </SettingsRow>

      <SettingsRow
        className="py-2.5"
        title={(
          <Label htmlFor="mcp-timeout" className="text-muted-foreground">
            <FormattedMessage
              id="settings.mcp.form.timeoutMs"
              defaultMessage="Timeout (ms)"
            />
          </Label>
        )}
      >
        <Input
          id="mcp-timeout"
          type="number"
          value={timeoutMs}
          disabled={isCredentialsOnly}
          onChange={(e) => onTimeoutMs(e.target.value)}
          placeholder="30000"
        />
      </SettingsRow>

      {transportType === "stdio" ? (
        <>
          <SettingsRow
            className="py-2.5"
            title={(
              <Label htmlFor="mcp-command" className="text-muted-foreground">
                <FormattedMessage
                  id="settings.mcp.form.command"
                  defaultMessage="Command"
                />
              </Label>
            )}
          >
            <Input
              id="mcp-command"
              value={command}
              disabled={isCredentialsOnly}
              onChange={(e) => onCommand(e.target.value)}
              placeholder="npx"
            />
          </SettingsRow>
          <SettingsRow
            className="py-2.5"
            title={(
              <Label htmlFor="mcp-args" className="text-muted-foreground">
                <FormattedMessage
                  id="settings.mcp.form.args"
                  defaultMessage="Arguments (space-separated)"
                />
              </Label>
            )}
          >
            <Input
              id="mcp-args"
              value={argsText}
              disabled={isCredentialsOnly}
              onChange={(e) => onArgsText(e.target.value)}
              placeholder="-y @modelcontextprotocol/server_memory"
            />
          </SettingsRow>
        </>
      ) : (
        <SettingsRow
          className="py-2.5"
          title={(
            <Label htmlFor="mcp-url" className="text-muted-foreground">
              <FormattedMessage
                id="settings.mcp.form.url"
                defaultMessage="URL"
              />
            </Label>
          )}
        >
          <Input
            id="mcp-url"
            value={url}
            disabled={isCredentialsOnly}
            onChange={(e) => onUrl(e.target.value)}
            placeholder="https://mcp.example.com/mcp"
          />
        </SettingsRow>
      )}

      {transportType === "stdio" ? (
        <KvEditor
          entries={envEntries}
          isHeaders={false}
          actions={envActions}
          isSecretsOnly={isCredentialsOnly}
        />
      ) : (
        <KvEditor
          entries={headerEntries}
          isHeaders
          actions={headerActions}
          isSecretsOnly={isCredentialsOnly}
        />
      )}
    </>
  );
}

// --- Key-value editor (env vars / request headers) ---------------------------

function KvEditor({
  entries,
  isHeaders,
  actions,
  isSecretsOnly = false,
}: {
  entries: KvEntry[];
  isHeaders: boolean;
  actions: KvEntryActions;
  /** Plugin-owned credential edit (#1781): only the declared secret rows,
   *  key names read-only, no add control. */
  isSecretsOnly?: boolean;
}) {
  const intl = useIntl();
  // The rows on screen, paired with their index in the full entry list so
  // the remove action addresses the right entry. A credentials-only edit
  // shows the declared secret rows alone.
  const rows = entries
    .map((entry, index) => ({ entry, index }))
    .filter(({ entry }) => !isSecretsOnly || entry.isSecret);
  const [expanded, setExpanded] = useState(rows.length > 0);

  function handleExpandChange(next: boolean) {
    setExpanded(next);
    // Auto-add a blank row when expanding with no entries so the user has
    // an immediate input to fill in. A credentials-only edit adds nothing:
    // the plugin declares the slots.
    if (!isSecretsOnly && next && entries.length === 0) {
      actions.add();
    }
  }

  // Label set switches between env-var and header terminology based on
  // transport type (stdio = env vars, http/sse = request headers). Each
  // intl.formatMessage call has a literal id so the formatjs extractor finds it.
  const L = isHeaders
    ? {
        section: intl.formatMessage({
          id: "settings.mcp.form.headers",
          defaultMessage: "Request headers (optional)",
        }),
        credentialsSection: intl.formatMessage({
          id: "settings.mcp.form.credentialsHeaders",
          defaultMessage: "Stored request-header credentials",
        }),
        add: intl.formatMessage({
          id: "settings.mcp.form.headersAdd",
          defaultMessage: "Add header",
        }),
        empty: intl.formatMessage({
          id: "settings.mcp.form.headersEmpty",
          defaultMessage: "No request headers. Click Add header to create one.",
        }),
        keyLabel: (row: number) =>
          intl.formatMessage(
            {
              id: "settings.mcp.form.headersKeyLabel",
              defaultMessage: "Header name (row {row})",
            },
            { row },
          ),
        valueLabel: (row: number) =>
          intl.formatMessage(
            {
              id: "settings.mcp.form.headersValueLabel",
              defaultMessage: "Header value (row {row})",
            },
            { row },
          ),
        removeLabel: (row: number) =>
          intl.formatMessage(
            {
              id: "settings.mcp.form.headersRemoveLabel",
              defaultMessage: "Remove header (row {row})",
            },
            { row },
          ),
      }
    : {
        section: intl.formatMessage({
          id: "settings.mcp.form.envVars",
          defaultMessage: "Environment variables (optional)",
        }),
        credentialsSection: intl.formatMessage({
          id: "settings.mcp.form.credentialsEnv",
          defaultMessage: "Stored environment credentials",
        }),
        add: intl.formatMessage({
          id: "settings.form.envAdd",
          defaultMessage: "Add variable",
        }),
        empty: intl.formatMessage({
          id: "settings.form.envEmpty",
          defaultMessage:
            "No environment variables. Click Add variable to create one.",
        }),
        keyLabel: (row: number) =>
          intl.formatMessage(
            {
              id: "settings.mcp.form.envKeyLabel",
              defaultMessage: "Variable name (row {row})",
            },
            { row },
          ),
        valueLabel: (row: number) =>
          intl.formatMessage(
            {
              id: "settings.mcp.form.envValueLabel",
              defaultMessage: "Variable value (row {row})",
            },
            { row },
          ),
        removeLabel: (row: number) =>
          intl.formatMessage(
            {
              id: "settings.mcp.form.envRemoveLabel",
              defaultMessage: "Remove variable (row {row})",
            },
            { row },
          ),
      };

  return (
    <FoldHead
      title={isSecretsOnly ? L.credentialsSection : L.section}
      expanded={expanded}
      onExpandedChange={handleExpandChange}
      action={
        isSecretsOnly ? undefined : (
          <Button type="button" variant="ghost" size="sm" onClick={actions.add}>
            <Plus className="size-4" aria-hidden />
            {L.add}
          </Button>
        )
      }
    >
      {rows.length === 0 ? (
        <p className="text-muted-foreground text-xs">
          {isSecretsOnly ? (
            <FormattedMessage
              id="settings.mcp.form.credentialsEmpty"
              defaultMessage="No stored credentials."
            />
          ) : (
            L.empty
          )}
        </p>
      ) : (
        <div className="space-y-1.5">
          {rows.map(({ entry, index: i }, rowIndex) => {
            // Label by the visible position: a credentials-only edit hides the
            // plain rows, so the original index would read as a gap.
            const row = rowIndex + 1;
            return (
              <div key={entry.id} className="flex items-center gap-2">
                <Input
                  className="w-40 font-mono text-xs"
                  value={entry.key}
                  readOnly={isSecretsOnly}
                  onChange={(e) =>
                    actions.update(i, { key: e.target.value })}
                  placeholder={isHeaders ? "Header" : "KEY"}
                  aria-label={L.keyLabel(row)}
                />
                <Input
                  className="flex-1 font-mono text-xs"
                  value={entry.value}
                  onChange={(e) =>
                    actions.update(i, { value: e.target.value })}
                  placeholder={
                    entry.isSecret
                      ? intl.formatMessage({
                          id: "settings.mcp.form.secretValuePlaceholder",
                          defaultMessage: "Stored in credential store",
                        })
                      : "value"
                  }
                  type={entry.isSecret ? "password" : "text"}
                  aria-label={L.valueLabel(row)}
                />
                {!isSecretsOnly && (
                  <label className="flex shrink-0 cursor-pointer items-center gap-1.5 text-xs">
                    <input
                      type="checkbox"
                      checked={entry.isSecret}
                      onChange={(e) =>
                        actions.update(i, { isSecret: e.target.checked })}
                      className="size-3.5 cursor-pointer accent-primary"
                      aria-label={intl.formatMessage(
                        {
                          id: "settings.mcp.form.envSecretLabel",
                          defaultMessage: "Secret (row {row})",
                        },
                        { row },
                      )}
                    />
                    <FormattedMessage
                      id="settings.mcp.form.envSecret"
                      defaultMessage="Secret"
                    />
                  </label>
                )}
                <RowRemoveButton
                  label={L.removeLabel(row)}
                  icon={Trash2}
                  onClick={() => actions.remove(i)}
                />
              </div>
            );
          })}
          {entries.some((entry) => entry.isSecret) && (
            <p className="text-muted-foreground text-xs">
              <FormattedMessage
                id="settings.mcp.form.secretHint"
                defaultMessage="Leave a secret row's value empty to keep its stored value; deleting a row clears the stored value when you save."
              />
            </p>
          )}
        </div>
      )}
    </FoldHead>
  );
}

// --- JSON view ---------------------------------------------------------------

function JsonView({
  jsonText,
  onJsonText,
  jsonError,
}: {
  jsonText: string;
  onJsonText: (v: string) => void;
  jsonError: string | null;
}) {
  return (
    <div data-testid="mcp-json-editor" className="px-4 py-2.5">
      <Label className="text-muted-foreground mb-1.5 text-sm">
        <FormattedMessage
          id="settings.mcp.form.jsonFullConfig"
          defaultMessage="Full configuration"
        />
      </Label>
      <Textarea
        value={jsonText}
        onChange={(e) => onJsonText(e.target.value)}
        className="min-h-80 font-mono text-xs"
        spellCheck={false}
        placeholder='{ "my-mcp-server": { "command": "npx", "args": [...] } }'
      />
      {jsonError && (
        <p className="text-destructive mt-2 text-xs">
          <FormattedMessage
            id="settings.mcp.form.jsonError"
            defaultMessage="Invalid JSON: {error}"
            values={{ error: jsonError }}
          />
        </p>
      )}
    </div>
  );
}
