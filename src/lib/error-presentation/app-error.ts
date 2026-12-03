// The upper-layer AppError assembler (ADR-0069). toAppError is the single
// kind-driven entry point: it computes the bare locale message + detail (via
// the format core) and applies the prefix strategy chosen by `kind`. The verb
// mapping (errorVerb) and the refreshFailed banner stay module-internal --
// every call site reaches them through toAppError. flowFailedMessage is the
// one export besides toAppError: App.test composes its expected "{verb}
// failed:" prefix through the production composer instead of mirroring the
// verb -> id map (issue #1100).

import type { IntlShape } from "react-intl";
import type { AppError, AppErrorKind, SessionFlowKind } from "../../types/error";
import { errorDetail, fmtError } from "./format";

// The Engine locale message, used as the never-blank fallback when fmtError
// yields an empty string (a bare throw with no message, or a minified error).
// Applied ONLY on the read branch of toAppError (issue #1563 took shell onto
// the verb template, whose "{verb} failed:" output is non-empty even for an
// empty bare) -- without the fallback an empty bare would render a blank
// banner. The verb-prefixed branches carry no fallback -- their "{verb}
// failed: {bare}" template already guarantees a non-empty banner (an empty
// bare renders "{verb} failed:").
function engineFallback(intl: IntlShape): string {
  return intl.formatMessage({
    id: "error.session.engine",
    defaultMessage: "Internal error",
  });
}

// The locale verb for an error kind (ADR-0052, issue #139). Catalog-backed so
// the verb tracks the active locale -- the prior ERROR_VERB map hard-coded
// Chinese verbs and wrapped an English catalog message in a Chinese prefix,
// breaking locale consistency under en-US. Each arm carries a literal id +
// defaultMessage so @formatjs/cli extract recovers it for the catalog guard.
// Issue #1563: shell joins the verb set with a neutral "Operation" verb --
// the kind spans open / create / profile switch / file ops, so no specific
// operation name is honest across its callers, and the bare message read as
// a verdict on the surface above the banner.
function errorVerb(intl: IntlShape, kind: SessionFlowKind | "shell"): string {
  switch (kind) {
    case "load":
      return intl.formatMessage({ id: "common.load", defaultMessage: "Load" });
    case "rename":
      return intl.formatMessage({ id: "common.rename", defaultMessage: "Rename" });
    case "replace":
      return intl.formatMessage({
        id: "error.verb.replace",
        defaultMessage: "Replace source",
      });
    case "delete":
      return intl.formatMessage({
        id: "error.verb.delete",
        defaultMessage: "Delete source",
      });
    case "discard":
      return intl.formatMessage({
        id: "error.verb.discard",
        defaultMessage: "Discard result",
      });
    case "privacy":
      return intl.formatMessage({
        id: "error.verb.privacy",
        defaultMessage: "Privacy update",
      });
    case "ask":
      return intl.formatMessage({ id: "common.ask", defaultMessage: "Ask" });
    case "shell":
      return intl.formatMessage({
        id: "error.verb.shell",
        defaultMessage: "Operation",
      });
    default: {
      // Exhaustiveness guard (issue #139): a new SessionFlowKind member without
      // a case would fall through and return undefined, rendering a malformed
      // " failed: ..." banner (verb lost). The `default: never` throw enforces
      // this regardless of tsconfig flags -- mirror the guard used by
      // loadErrorDisplay + the format core.
      const unhandled: never = kind;
      throw new Error(`unhandled verb kind: ${JSON.stringify(unhandled)}`);
    }
  }
}

// Compose the "{verb} failed: {message}" banner for an operation reject
// (issue #139). Both the verb and the failure template render through the
// active locale, so the catalog message underneath is no longer wrapped in a
// hard-coded Chinese prefix. Exported (issue #1100) so App.test builds its
// expected failure-prefix regex through this composer with an empty message
// instead of hand-mirroring the verb -> id map. Issue #1563 widens the kind
// to admit "shell", whose neutral verb rides the same composer with zero new
// mechanics.
export function flowFailedMessage(
  intl: IntlShape,
  kind: SessionFlowKind | "shell",
  message: string,
): string {
  return intl.formatMessage(
    {
      id: "error.flow.failed",
      defaultMessage: "{verb} failed: {message}",
    },
    { verb: errorVerb(intl, kind), message },
  );
}

// Compose the "{verb} saved, but refreshing the working set failed: {message}"
// banner for a post-mutation refresh reject (issue #139). The operation itself
// succeeded (its change is persisted server-side); only the cache refresh
// failed, so the banner is tagged with the operation kind but worded as a
// refresh failure rather than a fresh "{verb} failed". Module-internal --
// reached only via toAppError(e, intl, kind, { refreshFailed: true }), the
// single public entry for a refresh reject (ADR-0069, issue #226).
function refreshFailedMessage(
  intl: IntlShape,
  kind: SessionFlowKind,
  message: string,
): string {
  return intl.formatMessage(
    {
      id: "error.flow.savedRefreshFailed",
      defaultMessage: "{verb} saved, but refreshing the working set failed: {message}",
    },
    { verb: errorVerb(intl, kind), message },
  );
}

// Build an AppError from an IPC reject with a kind-driven prefix strategy
// (ADR-0069 Decision 3). The bare locale message comes from fmtError; the
// prefix (or lack of one) is chosen by kind:
//   - SessionFlowKind (load/rename/replace/delete/discard/privacy/ask): "{verb} failed:
//     {message}", or "{verb} saved, but refreshing the working set failed:
//     {message}" when opts.refreshFailed is set (a post-mutation refresh reject
//     where the mutation itself succeeded).
//   - shell (issue #1563): the same "{verb} failed: {message}" composer with a
//     neutral "Operation" verb -- a shell reject is a shell-level action
//     refusal, and the bare message alone read as a verdict on the surface the
//     banner sits above.
//   - read: the bare message (no verb prefix), with the Engine fallback (see
//     engineFallback) so a bare throw / minified error never renders a blank
//     banner.
//
// opts.refreshFailed is meaningful only for SessionFlowKind; it is ignored on
// shell/read.
//
// The exhaustiveness `default: never` guard keeps "read is the only bare kind"
// a compile-time invariant (SessionFlowKind ⊂ AppErrorKind is already
// established in types/error.ts): adding a new AppErrorKind member without a
// case trips the compiler here instead of silently rendering bare.
export function toAppError(
  e: unknown,
  intl: IntlShape,
  kind: AppErrorKind,
  opts?: { refreshFailed?: boolean },
): AppError {
  const detail = errorDetail(e);
  switch (kind) {
    case "load":
    case "rename":
    case "replace":
    case "delete":
    case "discard":
    case "privacy":
    case "ask": {
      const bare = fmtError(e, intl);
      const message = opts?.refreshFailed
        ? refreshFailedMessage(intl, kind, bare)
        : flowFailedMessage(intl, kind, bare);
      return { message, kind, detail };
    }
    case "shell": {
      const bare = fmtError(e, intl);
      return { message: flowFailedMessage(intl, "shell", bare), kind, detail };
    }
    case "read": {
      const bare = fmtError(e, intl) || engineFallback(intl);
      return { message: bare, kind, detail };
    }
    default: {
      const unhandled: never = kind;
      throw new Error(`unhandled AppErrorKind: ${JSON.stringify(unhandled)}`);
    }
  }
}
