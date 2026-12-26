// The locale-catalog formatting core (ADR-0069). fmtError renders an unknown
// IPC reject to a readable string; errorDetail extracts the technical-detail
// fold. The 7 sub-formatters + 4 detail extractors are private to this file;
// only fmtError + errorDetail are re-exported via index.ts. Moved verbatim from
// api.ts (issue #225 slice 1) -- each formatMessage call site carries a literal
// id + defaultMessage so @formatjs/cli extract recovers it for the catalog
// guard (ADR-0052). ADR-0029 holds: the primary message never embeds the raw
// detail, and the Rust side is audited to keep secrets out of these payloads.

import type { IntlShape } from "react-intl";
import type {
  RecipeLoadError,
  DiscardResultError,
  ExportRowsError,
  MigrationError,
  RemoveSourceError,
  RenameError,
  ResumeError,
  SaveError,
  StoreCommandError,
  RowReadError,
} from "../../types/session";
import type { AgentError } from "../../types/agents";
import type { PluginError } from "../../types/plugins";
import type { SkillError } from "../../types/skills";
import {
  isAgentError,
  isPluginError,
  isSaveError,
  isSessionError,
  isSkillError,
  isStoreCommandError,
} from "./guards";

// Format a RecipeLoadError through the locale catalog (issue #120). The
// version-mismatch "please upgrade" hint interpolates the found / supported
// versions into the message; the io / parse / migration messages are generic
// and the underlying detail rides the technical-details fold via errorDetail.
function formatRecipeLoadError(e: RecipeLoadError, intl: IntlShape): string {
  switch (e.kind) {
    case "Io":
      return intl.formatMessage({
        id: "error.recipe.loadIo",
        defaultMessage: "Couldn't read this file",
      });
    case "Parse":
      return intl.formatMessage({
        id: "error.recipe.loadParse",
        defaultMessage: "This file seems to be corrupted or incomplete",
      });
    case "VersionMismatch":
      return intl.formatMessage(
        {
          id: "error.recipe.versionMismatch",
          defaultMessage:
            "This file was created by a newer version of the app (file version {found}; this app supports up to {supported}). Please update the app and open it again.",
        },
        { found: e.data.found, supported: e.data.supported },
      );
    case "Migration":
      return intl.formatMessage({
        id: "error.recipe.migration",
        defaultMessage: "Couldn't upgrade this file to the current format",
      });
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled RecipeLoadError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format a ResumeError through the locale catalog (issue #120). Load recurses
// into formatRecipeLoadError; SourceMissing / Replay / Restore interpolate the
// reference name; AlreadyOpen shares the merged
// `error.recipe.alreadyOpen` id with SaveError::AlreadyOpen (DRY -- the
// single-writer invariant is one message, not two). Restore's message names
// the SNAPSHOT mount, deliberately not the recipe.json read -- that succeeded.
function formatResumeError(e: ResumeError, intl: IntlShape): string {
  switch (e.kind) {
    case "Load":
      return formatRecipeLoadError(e.data, intl);
    case "SourceMissing":
      return intl.formatMessage(
        { id: "error.resume.sourceMissing", defaultMessage: "Couldn't find the dataset \"{name}\"" },
        { name: e.data.reference_name },
      );
    case "Replay":
      return intl.formatMessage(
        { id: "error.resume.replay", defaultMessage: "Failed to restore \"{name}\"" },
        { name: e.data.reference_name },
      );
    case "Restore":
      return intl.formatMessage(
        { id: "error.resume.restore", defaultMessage: "Failed to restore the snapshot \"{name}\"" },
        { name: e.data.reference_name },
      );
    case "Cancelled":
      return intl.formatMessage({
        id: "error.resume.cancelled",
        defaultMessage: "Resume cancelled",
      });
    case "Aborted":
      return intl.formatMessage({
        id: "error.resume.aborted",
        defaultMessage: "Resume aborted",
      });
    case "AlreadyOpen":
      return intl.formatMessage({
        id: "error.recipe.alreadyOpen",
        defaultMessage: "This file is already open in the app",
      });
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled ResumeError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format a SaveError through the locale catalog (issue #120). AlreadyOpen
// shares the merged `error.recipe.alreadyOpen` id with ResumeError::AlreadyOpen.
function formatSaveError(e: SaveError, intl: IntlShape): string {
  switch (e.kind) {
    case "Serialize":
      return intl.formatMessage({
        id: "error.save.serialize",
        defaultMessage: "Couldn't save the data file (packing the data failed)",
      });
    case "Io":
      return intl.formatMessage({
        id: "error.save.io",
        defaultMessage: "Couldn't save the data file (writing to disk failed)",
      });
    case "Rename":
      return intl.formatMessage({
        id: "error.save.rename",
        defaultMessage: "Couldn't save the data file (replacing the old file failed)",
      });
    case "AlreadyOpen":
      return intl.formatMessage({
        id: "error.recipe.alreadyOpen",
        defaultMessage: "This file is already open in the app",
      });
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled SaveError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format a StoreCommandError through the locale catalog (issue #130). BlankName
// reuses error.session.renameEmpty (the same id as SessionError::RenameSession)
// so the blank-name refusal has one user-facing shape across rename_session
// and rename_persisted_session. NoActiveProfile is a self-contained refusal
// like OpenConflict (a config-state rejection -- the OS keychain was never
// touched, so it is NOT keychainFailure). The three failure variants render a
// generic message; their English data rides the technical-details fold
// (ADR-0029: no key leaks).
function formatStoreCommandError(e: StoreCommandError, intl: IntlShape): string {
  switch (e.kind) {
    case "OpenConflict":
      return intl.formatMessage({
        id: "error.store.openConflict",
        defaultMessage: "This session is currently open; close it first",
      });
    case "BlankName":
      return intl.formatMessage({
        id: "error.session.renameEmpty",
        defaultMessage: "Session name must not be empty",
      });
    case "IoFailure":
      return intl.formatMessage({
        id: "error.store.ioFailure",
        defaultMessage: "A file operation failed",
      });
    case "KeychainFailure":
      return intl.formatMessage({
        id: "error.store.keychainFailure",
        defaultMessage: "Failed to access the system credential store",
      });
    case "ConfigWriteFailure":
      return intl.formatMessage({
        id: "error.store.configWriteFailure",
        defaultMessage: "Failed to save settings",
      });
    case "NoActiveProfile":
      return intl.formatMessage({
        id: "error.store.noActiveProfile",
        defaultMessage: "No provider profile is active; create or activate one first",
      });
    case "UnknownAdapter":
      return intl.formatMessage({
        id: "error.store.unknownAdapter",
        defaultMessage: "Unknown CLI adapter",
      });
    case "InvalidCliTool":
      return intl.formatMessage({
        id: "error.store.invalidCliTool",
        defaultMessage: "Invalid CLI tool registration",
      });
    case "McpRegistryUnreadable":
      return intl.formatMessage({
        id: "error.store.mcpRegistryUnreadable",
        defaultMessage: "Couldn't read the MCP server configuration",
      });
    case "McpOAuthFailed":
      return intl.formatMessage(
        {
          id: "error.store.mcpOAuthFailed",
          defaultMessage: "MCP authorization failed: {detail}",
        },
        { detail: e.data },
      );
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled StoreCommandError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format an AgentError through the locale catalog (issue #932). NoSuchAgent
// and AgentNameTaken interpolate the name; the other variants render a
// generic message and their English data rides the technical-details fold
// (the formatSkillError contract).
function formatAgentError(e: AgentError, intl: IntlShape): string {
  switch (e.kind) {
    case "InvalidAgentName":
      return intl.formatMessage({
        id: "error.agent.invalidName",
        defaultMessage: "Agent names can only use lowercase letters, digits, and hyphens (like my-agent), up to 64 characters",
      });
    case "InvalidAgent":
      return intl.formatMessage({
        id: "error.agent.invalidAgent",
        defaultMessage: "The agent definition is missing required fields or a preamble",
      });
    case "NoSuchAgent":
      return intl.formatMessage(
        {
          id: "error.agent.notFound",
          defaultMessage: "No agent definition named \"{name}\"",
        },
        { name: e.data },
      );
    case "AgentNameTaken":
      return intl.formatMessage(
        {
          id: "error.agent.nameTaken",
          defaultMessage: "An agent definition named \"{name}\" already exists",
        },
        { name: e.data },
      );
    case "ReservedAgentName":
      return intl.formatMessage(
        {
          id: "error.agent.reservedName",
          defaultMessage: "The name \"{name}\" is reserved for a built-in tool",
        },
        { name: e.data },
      );
    case "AgentBuiltinNameLocked":
      return intl.formatMessage(
        {
          id: "error.agent.nameLocked",
          defaultMessage: "Built-in agent \"{name}\" cannot be renamed",
        },
        { name: e.data },
      );
    case "AgentBuiltinUndeletable":
      return intl.formatMessage(
        {
          id: "error.agent.undeletable",
          defaultMessage: "Built-in agent \"{name}\" cannot be deleted; disable it instead",
        },
        { name: e.data },
      );
    case "AgentReadOnly":
      return intl.formatMessage({
        id: "error.agent.readOnly",
        defaultMessage: "Linked agent definitions are read-only; edit the source instead",
      });
    case "AgentFsFailure":
      return intl.formatMessage({
        id: "error.agent.fsFailure",
        defaultMessage: "An agent definition file operation failed",
      });
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled AgentError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format a SkillError through the locale catalog (issue #362). NoSuchSkill
// interpolates the skill name; the other variants render a generic message and
// their English data rides the technical-details fold (the reason detail / the
// offending name -- ADR-0029: no secrets cross this path).
function formatSkillError(e: SkillError, intl: IntlShape): string {
  switch (e.kind) {
    case "InvalidName":
      return intl.formatMessage({
        id: "error.skill.invalidName",
        defaultMessage: "Skill names can only use lowercase letters, digits, and hyphens (like my-skill), up to 64 characters",
      });
    case "InvalidSkill":
      return intl.formatMessage({
        id: "error.skill.invalidSkill",
        defaultMessage: "The skill file is missing required fields or a body",
      });
    case "NoSuchSkill":
      return intl.formatMessage(
        {
          id: "error.skill.notFound",
          defaultMessage: "No skill named \"{name}\"",
        },
        { name: e.data },
      );
    case "NameTaken":
      return intl.formatMessage(
        {
          id: "error.skill.nameTaken",
          defaultMessage: "A skill named \"{name}\" already exists",
        },
        { name: e.data },
      );
    case "ReservedSkillName":
      return intl.formatMessage(
        {
          id: "error.skill.reservedName",
          defaultMessage: "The name \"{name}\" is reserved for a system skill",
        },
        { name: e.data },
      );
    case "BuiltinReadOnly":
      return intl.formatMessage(
        {
          id: "error.skill.builtinReadOnly",
          defaultMessage:
            "System skill \"{name}\" is read-only; copy its folder to the skills root to make an editable version",
        },
        { name: e.data },
      );
    case "BuiltinUndeletable":
      return intl.formatMessage(
        {
          id: "error.skill.undeletable",
          defaultMessage: "System skill \"{name}\" cannot be deleted; disable it instead",
        },
        { name: e.data },
      );
    case "ReadOnly":
      return intl.formatMessage({
        id: "error.skill.readOnly",
        defaultMessage: "Linked skills are read-only; edit the source instead",
      });
    case "FsFailure":
      return intl.formatMessage({
        id: "error.skill.fsFailure",
        defaultMessage: "A skill file operation failed",
      });
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled SkillError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format a RemoveSourceError through the locale catalog (issue #121). NotFound
// shares the merged `error.dataset.notFound` id with RenameError::NotFound and
// RowReadError::UnknownDataset (DRY -- one "dataset not found" message, not three
// copies of the backend string).
const REMOVE_SOURCE_ERROR_FORMATTERS: Record<
  RemoveSourceError["kind"],
  (e: RemoveSourceError, intl: IntlShape) => string
> = {
  NotFound: (e, intl) =>
    intl.formatMessage(
      {
        id: "error.dataset.notFound",
        defaultMessage: "No dataset found with reference name \"{name}\"",
      },
      { name: e.data },
    ),
  Materialized: (_e, intl) =>
    intl.formatMessage({
      id: "error.dataset.materialized",
      defaultMessage: "This is a result; discard it instead of removing it",
    }),
};

function formatRemoveSourceError(e: RemoveSourceError, intl: IntlShape): string {
  return REMOVE_SOURCE_ERROR_FORMATTERS[e.kind](e, intl);
}

// Format a DiscardResultError through the locale catalog (issue #1712).
const DISCARD_RESULT_ERROR_FORMATTERS: Record<
  DiscardResultError["kind"],
  (e: DiscardResultError, intl: IntlShape) => string
> = {
  NotFound: (e, intl) =>
    intl.formatMessage(
      {
        id: "error.dataset.notFound",
        defaultMessage: "No dataset found with reference name \"{name}\"",
      },
      { name: e.data },
    ),
  NotMaterialized: (_e, intl) =>
    intl.formatMessage({
      id: "error.dataset.notMaterialized",
      defaultMessage: "Only materialized results can be discarded",
    }),
};

function formatDiscardResultError(e: DiscardResultError, intl: IntlShape): string {
  return DISCARD_RESULT_ERROR_FORMATTERS[e.kind](e, intl);
}

// Format a RenameError (dataset display-label rename) through the locale
// catalog (issue #121). NotFound shares the merged `error.dataset.notFound` id.
function formatRenameDatasetError(e: RenameError, intl: IntlShape): string {
  switch (e.kind) {
    case "NotFound":
      return intl.formatMessage(
        {
          id: "error.dataset.notFound",
          defaultMessage: "No dataset found with reference name \"{name}\"",
        },
        { name: e.data },
      );
    case "DisplayTaken":
      return intl.formatMessage(
        {
          id: "error.dataset.displayTaken",
          defaultMessage: "Display label \"{label}\" is already used by another dataset; pick a different one",
        },
        { label: e.data },
      );
    case "InvalidLabel":
      return intl.formatMessage({
        id: "error.dataset.invalidLabel",
        defaultMessage: "Display label must not be empty or whitespace-only",
      });
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled RenameError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format a RowReadError (read_rows failure) through the locale catalog (issue
// #121). UnknownDataset shares the merged `error.dataset.notFound` id; Execute
// renders the query-worded `error.turn.execute` id -- deliberately kept here
// while the turn-level Execute renders `error.turn.execution` (issue #852):
// a read_rows failure is a query failure, so the wording is accurate on this
// path (the mirror note lives in turn-failure.ts). The engine detail rides
// the technical-details fold (the detail is a DuckDB read error, never an
// API key per ADR-0029).
function formatRowReadError(e: RowReadError, intl: IntlShape): string {
  switch (e.kind) {
    case "UnknownDataset":
      return intl.formatMessage(
        {
          id: "error.dataset.notFound",
          defaultMessage: "No dataset found with reference name \"{name}\"",
        },
        { name: e.data },
      );
    case "Execute":
      return intl.formatMessage({
        id: "error.turn.execute",
        defaultMessage: "Failed to execute the query",
      });
    case "TooLarge":
      // The full-pull confirm gate (issue #779). Normally intercepted by the
      // result actions' confirm flow before formatting; this is the fallback
      // wording for any other lane the refusal might reach.
      return intl.formatMessage({
        id: "error.rowRead.tooLarge",
        defaultMessage: "This result is large; confirm before loading it all",
      });
    case "Cancelled":
      return intl.formatMessage({
        id: "error.rowRead.cancelled",
        defaultMessage: "The full-result action was cancelled",
      });
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled RowReadError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format an ExportRowsError (full-result CSV export failure) through the
// locale catalog (issue #769). The data-source half recurses into the shared
// row-read wording; the destination half (create / write / flush of the
// user-chosen file) is a user-actionable environment failure with its own
// export-domain message, and the step / path / detail ride the fold via
// exportRowsErrorDetail.
function formatExportRowsError(e: ExportRowsError, intl: IntlShape): string {
  switch (e.kind) {
    case "RowRead":
      return formatRowReadError(e.data, intl);
    case "Io":
      return intl.formatMessage({
        id: "error.session.exportIo",
        defaultMessage: "Failed to write the export file",
      });
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled ExportRowsError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format a PluginError (ADR-0161, issue #1754) through the locale catalog.
// The message names the user-correctable parts (the offending slug, the
// conflicting skill names); the remaining kinds carry the English technical
// detail, which rides the technical-details fold via errorDetail.
function formatPluginError(e: PluginError, intl: IntlShape): string {
  switch (e.kind) {
    case "InvalidSlug":
      return intl.formatMessage({
        id: "error.plugin.invalidSlug",
        defaultMessage:
          "The plugin name is not usable; use lowercase letters, digits, and hyphens",
      });
    case "SlugConflict":
      return intl.formatMessage(
        {
          id: "error.plugin.slugConflict",
          defaultMessage: "A plugin with the slug \"{slug}\" is already installed; pick another name",
        },
        { slug: e.data },
      );
    case "SourceUnreadable":
      return intl.formatMessage({
        id: "error.plugin.sourceUnreadable",
        defaultMessage: "The selected folder could not be read as a plugin source",
      });
    case "NoSkills":
      return intl.formatMessage({
        id: "error.plugin.noSkills",
        defaultMessage: "The selected folder contains no installable skills",
      });
    case "DuplicateSkillNames":
      return intl.formatMessage(
        {
          id: "error.plugin.duplicateSkillNames",
          defaultMessage:
            "The plugin contains duplicate skill names ({names}); rename the skills before installing",
        },
        { names: e.data },
      );
    case "InvalidManifest":
      return intl.formatMessage(
        {
          id: "error.plugin.invalidManifest",
          defaultMessage:
            "The folder's plugin manifest is unreadable or is not a supported plugin format: {detail}",
        },
        { detail: e.data },
      );
    case "RecordCorrupt":
      return intl.formatMessage({
        id: "error.plugin.recordCorrupt",
        defaultMessage:
          "The plugin install record is unusable; repair or remove it before installing again",
      });
    case "RecordUnsupportedVersion":
      return intl.formatMessage({
        id: "error.plugin.recordUnsupportedVersion",
        defaultMessage:
          "The plugin install record was written by a newer version of the app; reset it before installing again",
      });
    case "RecordChanged":
      return intl.formatMessage({
        id: "error.plugin.recordChanged",
        defaultMessage:
          "The plugin record changed while it was being repaired; try again",
      });
    case "FileFailure":
      return intl.formatMessage({
        id: "error.plugin.fileFailure",
        defaultMessage: "The plugin operation failed on disk",
      });
    case "InvalidGithubSource":
      return intl.formatMessage(
        {
          id: "error.plugin.invalidGithubSource",
          defaultMessage:
            "Check the GitHub URL, ref, and subdirectory: {detail}",
        },
        { detail: e.data },
      );
    case "GithubUnreachable":
      return intl.formatMessage(
        {
          id: "error.plugin.githubUnreachable",
          defaultMessage:
            "Couldn't reach the repository (private, missing, rate-limited, or offline): {detail}",
        },
        { detail: e.data },
      );
    case "RefNotFound":
      return intl.formatMessage(
        {
          id: "error.plugin.refNotFound",
          defaultMessage:
            "Branch, tag, or commit \"{ref}\" not found; leave the field empty to use the default branch",
        },
        { ref: e.data },
      );
    case "ArchiveInvalid":
      return intl.formatMessage({
        id: "error.plugin.archiveInvalid",
        defaultMessage: "The downloaded files can't be installed as a plugin",
      });
    case "DownloadTooLarge":
      return intl.formatMessage({
        id: "error.plugin.downloadTooLarge",
        defaultMessage: "This repository is too large to install",
      });
    case "SecretLiteral":
      return intl.formatMessage(
        {
          id: "error.plugin.secretLiteral",
          defaultMessage:
            "The plugin declares a secret value in plain text: {detail}",
        },
        { detail: e.data },
      );
    case "McpConfigRequired":
      return intl.formatMessage(
        {
          id: "error.plugin.mcpConfigRequired",
          defaultMessage: "The plugin's MCP configuration is incomplete: {detail}",
        },
        { detail: e.data },
      );
    case "PluginNotFound":
      return intl.formatMessage({
        id: "error.plugin.pluginNotFound",
        defaultMessage: "This plugin is no longer installed",
      });
    case "RollbackUnavailable":
      return intl.formatMessage(
        {
          id: "error.plugin.rollbackUnavailable",
          defaultMessage: "This plugin can't be rolled back: {detail}",
        },
        { detail: e.data },
      );
    case "CredentialClear":
      return intl.formatMessage(
        {
          id: "error.plugin.credentialClear",
          defaultMessage:
            "Couldn't clear a stored credential ({detail}); the plugin stays installed so you can retry",
        },
        { detail: e.data },
      );
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled PluginError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Format an unknown error (a Tauri IPC reject, a JS Error, or a structured
// object) into a readable string. A structured typed error -- SessionError
// (issue #119), ResumeError / SaveError (issue #120) -- is narrowed to its
// `kind` and rendered through the locale catalog, so the backend Chinese
// wording no longer crosses IPC. Each `formatMessage` call site carries a
// literal id + defaultMessage so @formatjs extract recovers it for the catalog
// guard (an id hidden behind a lookup map would be invisible to the extract).
// Anything else (a raw string reject, a JS Error, an opaque object) falls back
// to the prior best-effort stringification.
export function fmtError(e: unknown, intl: IntlShape): string {
  if (isSessionError(e)) {
    switch (e.kind) {
      case "InvalidId":
        return intl.formatMessage({
          id: "error.session.invalidId",
          defaultMessage: "Invalid session ID",
        });
      case "NotFound":
        return intl.formatMessage({
          id: "error.session.notFound",
          defaultMessage: "Session not found or closed",
        });
      case "Resuming":
        return intl.formatMessage({
          id: "error.session.resuming",
          defaultMessage: "Session is resuming, please try again shortly",
        });
      case "InFlight":
        return intl.formatMessage({
          id: "error.session.inFlight",
          defaultMessage:
            "A query is already running on this session; cancel it or wait for it to finish",
        });
      case "Engine":
        return intl.formatMessage({
          id: "error.session.engine",
          defaultMessage: "Internal error",
        });
      case "Resume":
        return formatResumeError(e.data, intl);
      case "RemoveSource":
        return formatRemoveSourceError(e.data, intl);
      case "DiscardResult":
        return formatDiscardResultError(e.data, intl);
      case "RenameDataset":
        return formatRenameDatasetError(e.data, intl);
      case "RenameSession":
        return intl.formatMessage({
          id: "error.session.renameEmpty",
          defaultMessage: "Session name must not be empty",
        });
      case "Turn":
        return formatRowReadError(e.data, intl);
      case "Export":
        return formatExportRowsError(e.data, intl);
      default: {
        // Exhaustiveness guard (issue #121): a future SessionError variant must
        // trip the compiler here, not silently fall through to the opaque JSON
        // fallback below. Mirrors the `never` guards in the sub-formatters.
        const unhandled: never = e;
        throw new Error(`unhandled SessionError kind: ${JSON.stringify(unhandled)}`);
      }
    }
  }
  // Invariant: the top-level reject kind sets are disjoint (SessionError kinds
  // and SaveError kinds share none), so checking isSessionError before
  // isSaveError is unambiguous. If a future command rejects a bare RecipeLoadError
  // (its `Io` collides with SaveError::Io), add an isRecipeLoadError branch here
  // before isSaveError.
  if (isSaveError(e)) {
    return formatSaveError(e, intl);
  }
  if (isStoreCommandError(e)) {
    return formatStoreCommandError(e, intl);
  }
  if (isSkillError(e)) {
    return formatSkillError(e, intl);
  }
  if (isPluginError(e)) {
    return formatPluginError(e, intl);
  }
  if (isAgentError(e)) {
    return formatAgentError(e, intl);
  }
  if (e instanceof Error) return e.message;
  if (typeof e === "string") return e;
  // Opaque object: stringify best-effort. A cyclic reject would throw, so fall
  // back to String() rather than crash the error renderer itself (review L2).
  try {
    return JSON.stringify(e);
  } catch {
    return String(e);
  }
}

// Extract the technical detail for the collapsed "Technical details" fold
// (issue #119 / #120). Returns the underlying string from a typed error's
// `data` -- SessionError::Engine, ResumeError::SourceMissing / Replay /
// Restore / AlreadyOpen, the nested RecipeLoadError io/parse/migration detail,
// or a SaveError's io/serde/rename detail / AlreadyOpen path, or a
// StoreCommandError's io/keychain/config-write/invalid-cli-tool detail -- and
// null for every variant whose message is already self-contained (so the fold
// is omitted).
// fmtError keeps this detail OUT of the primary message; ADR-0029 holds -- the
// Rust side is audited to keep secrets out of these payloads (the resume /
// save paths are keychain-free) -- so the raw detail is safe to surface.
export function errorDetail(e: unknown): string | null {
  if (isSessionError(e)) {
    if (e.kind === "Engine") return e.data;
    if (e.kind === "Resume") return resumeErrorDetail(e.data);
    if (e.kind === "Turn") return rowReadErrorDetail(e.data);
    if (e.kind === "Export") return exportRowsErrorDetail(e.data);
    return null;
  }
  if (isSaveError(e)) {
    // Every SaveError variant carries a string under data (the detail or the
    // AlreadyOpen path) -- all useful in the fold.
    return e.data;
  }
  if (isStoreCommandError(e)) {
    // The failure variants carry the English technical detail for the fold;
    // OpenConflict / BlankName / NoActiveProfile are self-contained (the
    // message already names the refusal). UnknownAdapter carries the offending
    // adapter id, and InvalidCliTool the backend
    // refusal detail -- the tool name and its remedy ("disable it instead of
    // deleting"), which the generic message cannot carry.
    if (
      e.kind === "IoFailure" ||
      e.kind === "KeychainFailure" ||
      e.kind === "ConfigWriteFailure" ||
      e.kind === "UnknownAdapter" ||
      e.kind === "InvalidCliTool" ||
      e.kind === "McpRegistryUnreadable"
    ) {
      return e.data;
    }
    return null;
  }
  if (isSkillError(e)) {
    // Every SkillError variant carries a string under data (the reason detail
    // or the offending name) -- all useful in the fold except NoSuchSkill /
    // NameTaken, whose name already rides the message.
    if (e.kind === "NoSuchSkill" || e.kind === "NameTaken") {
      return null;
    }
    return e.data;
  }
  if (isPluginError(e)) {
    // SlugConflict's data IS the offending slug, already interpolated into
    // the message; every other kind carries the English technical detail
    // (InvalidSlug's full diagnosis included) for the fold.
    if (e.kind === "SlugConflict") {
      return null;
    }
    return e.data;
  }
  if (isAgentError(e)) {
    // Same contract as the SkillError fold: the two name-riding kinds fold
    // nothing, everything else carries the English detail.
    if (e.kind === "NoSuchAgent" || e.kind === "AgentNameTaken") {
      return null;
    }
    return e.data;
  }
  return null;
}

// Detail for a nested ResumeError (issue #120), reached via SessionError::
// Resume. SourceMissing / Replay / Restore carry their detail; AlreadyOpen
// carries the canonical path; the rest are self-contained (the message
// already names them).
function resumeErrorDetail(e: ResumeError): string | null {
  switch (e.kind) {
    case "Load":
      return recipeLoadErrorDetail(e.data);
    case "SourceMissing":
    case "Replay":
    case "Restore":
      return e.data.detail;
    case "AlreadyOpen":
      return e.data;
    case "Cancelled":
    case "Aborted":
      return null;
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled ResumeError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Detail for a nested RowReadError (issue #121), reached via SessionError::Turn.
// Execute carries the engine detail for the fold; UnknownDataset's name is
// already in the message, so it carries no fold detail.
function rowReadErrorDetail(e: RowReadError): string | null {
  switch (e.kind) {
    case "Execute":
      return e.data;
    case "UnknownDataset":
      return null;
    case "TooLarge":
      return `rows=${e.data.row_count} threshold=${e.data.limit}`;
    case "Cancelled":
      return null;
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled RowReadError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Detail for a nested ExportRowsError (issue #769), reached via
// SessionError::Export. Io carries the step / path / detail for the fold;
// the RowRead half delegates to the shared row-read detail.
function exportRowsErrorDetail(e: ExportRowsError): string | null {
  switch (e.kind) {
    case "RowRead":
      return rowReadErrorDetail(e.data);
    case "Io":
      return `${e.data.step.toLowerCase()} ${e.data.path}: ${e.data.detail}`;
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled ExportRowsError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Detail for a nested RecipeLoadError (issue #120). VersionMismatch's versions
// are already in the message, so it carries no fold detail; the migration
// branch recurses into the MigrationError (Field detail or the NoTransform
// version gap).
function recipeLoadErrorDetail(e: RecipeLoadError): string | null {
  switch (e.kind) {
    case "Io":
    case "Parse":
      return e.data;
    case "VersionMismatch":
      return null;
    case "Migration":
      return migrationErrorDetail(e.data);
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled RecipeLoadError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

function migrationErrorDetail(e: MigrationError): string | null {
  switch (e.kind) {
    case "NoTransform":
      return `format_version=${e.data.from} (supported: ${e.data.supported})`;
    case "Field":
      return e.data;
    default: {
      const unhandled: never = e;
      throw new Error(`unhandled MigrationError kind: ${JSON.stringify(unhandled)}`);
    }
  }
}
