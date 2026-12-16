import { describe, expect, it } from "vitest";

import { catalogFor } from "../../../i18n";
import { catalogIntl } from "../../../components/common/__tests__/helpers";
import { formatTurnFailure, turnFailureDetail } from "../turn-failure";
import type { TurnFailure } from "../../../types/thread";

// Real-catalog en-US intl from the shared i18n test seam (issue #1100):
// formatTurnFailure resolves kind -> catalog wording through the actual
// catalog, and the assertions follow the catalog keys with compile-checked
// literal keys, replacing the retired hand-copied mirror, whose wording could
// silently drift (it stayed green through the #1096/#1098 rewrites). This
// suite pins kind -> wording and catches defaultMessage/catalog drift; it
// does NOT catch a mistyped id -- the en-US catalog values equal each
// branch's defaultMessage verbatim, so react-intl's fallback renders the
// same string (issue #1000). The id-level pin lives in the component suite.
// StaleReference keeps a literal expected string: its {name} substitution is
// the pin. The detail (engine diagnosis, the runtime diagnostic, or the
// configuration policy reason) never enters the primary message -- it rides
// the fold below.
const intl = catalogIntl("en-US");
const en = catalogFor("en-US");

describe("formatTurnFailure", () => {
  // In production each TurnFailure kind renders through its own catalog id
  // (issue #125), not a backend string; this suite pins the kind -> wording
  // mapping through the real catalog (the id-level binding is pinned in the
  // component suite, issue #1000). The detail (engine diagnosis, the runtime
  // diagnostic, or the configuration policy reason) never enters the primary
  // message -- it rides the fold below.
  // Issue #852: turn-level Execute renders the neutral `error.turn.execution`
  // (a turn may be a pure conversation, so "query" prejudges the context);
  // external-runtime failures render `error.turn.runtime`. The query-worded
  // `error.turn.execute` is RowReadError::Execute's id (format.ts), pinned
  // there.
  it("maps each TurnFailure kind to its catalog id", () => {
    const cases: Array<[TurnFailure, string]> = [
      [{ kind: "Execute", data: { detail: "bad column" } }, en["error.turn.execution"]],
      [
        { kind: "Runtime", data: { detail: "external runtime `cli-a` not found on PATH" } },
        en["error.turn.runtime"],
      ],
      [{ kind: "Resource", data: { detail: "timeout" } }, en["error.turn.resource"]],
      [{ kind: "NotWired" }, en["error.turn.notWired"]],
      [{ kind: "NoModel" }, en["error.turn.noModel"]],
      [
        { kind: "InvalidConfig", data: { detail: "scheme `file` is not http/https" } },
        en["error.turn.invalidConfig"],
      ],
      [
        { kind: "StaleReference", data: { reference_name: "result_1" } },
        "References a stale result \"result_1\"",
      ],
    ];
    for (const [failure, expected] of cases) {
      expect(formatTurnFailure(failure, intl), failure.kind).toBe(expected);
    }
  });
});

describe("en-US turn-failure wording (issue #1000)", () => {
  // The zh-CN wording is anchored by the component-level id pins; the en-US
  // catalog values had no anchor (check-i18n aligns keys, not values), so an
  // English wording drift went unseen. Literal expectations here on purpose:
  // the wording value itself is the subject of the pin.
  it("pins the en-US wording for every turn-failure id", () => {
    expect(en["error.turn.execution"]).toBe("Execution failed");
    expect(en["error.turn.runtime"]).toBe("Failed to connect to the external runtime");
    expect(en["error.turn.resource"]).toBe("A resource limit was reached");
    expect(en["error.turn.notWired"]).toBe("No LLM provider is configured");
    expect(en["error.turn.noModel"]).toBe(
      "No model selected — pick one from the model menu before sending.",
    );
    expect(en["error.turn.invalidConfig"]).toBe("The provider configuration is invalid");
    expect(en["error.turn.stale"]).toBe("References a stale result \"{name}\"");
  });
});

describe("turnFailureDetail", () => {
  // Execute / Resource / InvalidConfig / Runtime carry the audited technical
  // detail for the collapsed fold (ADR-0029 -- no API key); NotWired /
  // StaleReference are self-contained (the locale message already names them)
  // -> no fold. The InvalidConfig case (issue #277) is the one this suite was
  // added to pin: the configuration policy reason must reach the fold, not be
  // dropped. Runtime (issue #852) likewise: the runtime diagnostic must reach
  // the fold.
  it("returns the detail for the fold-carrying kinds", () => {
    const withDetail: Array<[TurnFailure, string]> = [
      [{ kind: "Execute", data: { detail: "bad column" } }, "bad column"],
      [
        { kind: "Runtime", data: { detail: "external runtime `cli-a` not found on PATH" } },
        "external runtime `cli-a` not found on PATH",
      ],
      [{ kind: "Resource", data: { detail: "timeout" } }, "timeout"],
      [
        { kind: "InvalidConfig", data: { detail: "scheme `file` is not http/https" } },
        "scheme `file` is not http/https",
      ],
    ];
    for (const [failure, expected] of withDetail) {
      expect(turnFailureDetail(failure), failure.kind).toBe(expected);
    }
  });

  it("returns null for the self-contained kinds", () => {
    const selfContained: TurnFailure[] = [
      { kind: "NotWired" },
      { kind: "NoModel" },
      { kind: "StaleReference", data: { reference_name: "result_1" } },
    ];
    for (const failure of selfContained) {
      expect(turnFailureDetail(failure), failure.kind).toBeNull();
    }
  });
});
