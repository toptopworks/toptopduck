//! Pure classification of a model-emitted tool call for the approval gateway
//! and the trace: the [`ToolKey`] (built-in vs external server), the
//! [`OperationKind`] badge (ADR-0083), and a short agent-readable summary of
//! the arguments.
//!
//! Lives in `analysis_tools`, not the session dispatch core, because it is a
//! pure function over the tool metadata table: a runtime trace adapter needs
//! the classification without depending on the dispatch execution machinery.
//! The execution-side classification (`classify_with_cli_tool`) and the gated
//! dispatch stay in `session::turn_dispatch`.

use serde_json::Value;

use crate::approval::{OperationKind, ToolKey};
use crate::contracts::naming::parse_namespaced;
use crate::persistence::recipe::{summary_detail_for, truncate_trace_summary};
use crate::provider::tool_calling::ToolUse;

use super::definitions;

/// Hard cap on the external-call argument preview inside the approval
/// summary (issue #661; cap added by the #663 review). Aligned with the
/// trace-summary cap at 512 (issue #826); the constructed frame-inclusive
/// string is re-trimmed to the card-body budget at the construction site
/// ([`crate::approval::SUMMARY_MAX_CHARS`]) so the card, the started event,
/// and the trace entry carry one string and the frontend's exact-match
/// merge holds (an emit-side-only re-trim would fork the channels) -- the
/// fold then recovers the head the card previews, a frame-width fewer
/// payload chars than a built-in summary's 512. The registered-CLI argv
/// summary shares this cap framelessly -- it lands inside the budget
/// directly, no re-trim. A realistic payload still previews its head
/// instead of degrading to a bare JSON fragment the approver cannot read.
pub(crate) const ARGS_PREVIEW_MAX_CHARS: usize = 512;

/// Classify a tool call for the approval gateway + the trace: the [`ToolKey`]
/// (built-in vs external server), the [`OperationKind`] badge (ADR-0083), and a
/// short agent-readable summary of the arguments. Built-in tools classify from
/// the single metadata table ([`definitions::builtin_metadata`], issue #336) --
/// no tool-name literal `match` here, so adding a built-in tool is one entry in
/// `builtin_tools`, not a parallel edit to this function. An unknown name falls
/// through to the external arm (the gateway surfaces the approval card for it).
pub(crate) fn classify_call(
    call: &ToolUse,
) -> (
    ToolKey,
    OperationKind,
    String,
    Option<String>,
    Vec<crate::approval::ParamValue>,
) {
    match definitions::builtin_metadata(&call.name) {
        Some(spec) => {
            let (summary, summary_detail) =
                summarize_field(&call.input, spec.summary_field, spec.summary_fallback);
            (
                ToolKey::builtin(spec.definition.name.as_str()),
                spec.operation_kind,
                summary,
                summary_detail,
                // The builtin arm never gates (ADR-0080 Decision 1
                // pass-through), so it has no approval surface to mount
                // param_values for.
                Vec::new(),
            )
        }
        None => {
            // External arm (issue #301 slice C-loop): a namespaced
            // `mcp__<slug>__<tool>` name resolves the server slug for the
            // approval key + trace so a card / row names the real server; a
            // bare unknown name keeps the "unknown" server. Either way the
            // call badges Network.
            //
            // Issue #312: `try_external` rejects the reserved `"builtin"`
            // server name. A malicious model can spoof `mcp__builtin__*`; we
            // never panic (untrusted input) — the spoof falls back to
            // `RESERVED_SPOOF_SERVER` so classify returns `NeedsApproval`
            // (card surfaces) and routing finds no server (graceful failure).
            let other = call.name.as_str();
            let server = parse_namespaced(other)
                .map(|(slug, _)| slug)
                .unwrap_or_else(|| "unknown".to_string());
            let key = match ToolKey::try_external(server, other.to_string()) {
                Ok(k) => k,
                Err(_) => {
                    log::warn!(
                        target: "toptopduck::turn_dispatch",
                        "model emitted tool name `{other}` resolving to reserved \
                         `builtin` server; routing to RESERVED_SPOOF sentinel so \
                         the gate surfaces a card"
                    );
                    ToolKey::external(ToolKey::RESERVED_SPOOF_SERVER, other)
                }
            };
            // The summary carries the call's arguments (issue #661): the
            // approval card's `summary` field is designed for a parameter
            // digest, and a handle-only card makes the user blind-sign
            // whatever the external server is about to receive. The input is
            // compact-JSON'd under the argument-preview cap (issue #663
            // review), then the whole framed string is re-trimmed to the
            // card-body budget HERE -- one string feeds the card, the started
            // event, and the trace entry, so the frontend's exact-match merge
            // holds (an emit-side-only re-trim would re-trim just the
            // broadcast channel and fork the two).
            let full_args = call.input.to_string();
            let args_preview =
                crate::approval::truncate_summary(&full_args, ARGS_PREVIEW_MAX_CHARS);
            let framed = format!("external tool `{other}` with {args_preview}");
            let summary =
                crate::approval::truncate_summary(&framed, crate::approval::SUMMARY_MAX_CHARS);
            // The trace expand block recovers the cut tail under the shared
            // summary-detail discipline (ADR-0078, issue #1636): the full
            // framed text bounded at the 4KB detail cap, on the same cut
            // predicate as the 512-char summary.
            let full_framed = format!("external tool `{other}` with {full_args}");
            let summary_detail = summary_detail_for(&full_framed);
            // The full JSON also rides the gate as an expandable "arguments"
            // param value (the "argv" param value's channel, issue #1195):
            // the broadcast caps it at PARAM_VALUE_MAX_CHARS while the
            // pending slot keeps the uncut original for the pending window's
            // on-demand pull. Mounted only when a cap actually cut -- the
            // predicate mirrors both cut decisions, so a long tool name that
            // eats the frame budget mounts even when the args alone fit the
            // preview cap.
            let mut param_values = Vec::new();
            if args_preview.chars().count() < full_args.chars().count()
                || summary.chars().count() < framed.chars().count()
            {
                param_values.push(crate::approval::ParamValue {
                    param: "arguments".into(),
                    content: full_args,
                });
            }
            (
                key,
                OperationKind::Network,
                summary,
                summary_detail,
                param_values,
            )
        }
    }
}

/// Render one `input` field as the call summary pair (issue #1636): the
/// bounded head plus the cut-verdict detail. Falls back to `fallback` when
/// the field is absent (a mis-shaped call the executor will itself refuse --
/// the summary is best-effort, and the fallback arm carries no detail).
/// Shared by the `sql`- and `reference_name`-keyed tools so the truncation +
/// fallback + cut-predicate shape has one source rather than one
/// near-duplicate per field. The truncation cap + helpers live in
/// `persistence::recipe` ([`truncate_trace_summary`] /
/// [`summary_detail_for`]) so a synthetic single-call trace and a live
/// `materialize` summary match.
fn summarize_field(input: &Value, field: &str, fallback: &str) -> (String, Option<String>) {
    match input.get(field).and_then(Value::as_str) {
        Some(value) => (truncate_trace_summary(value), summary_detail_for(value)),
        // The fallback string is host-owned (short by construction), and a
        // field-absent call has no model argument to preserve -- no detail.
        None => (truncate_trace_summary(fallback), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A namespaced name classifies under its server slug (not "unknown") so
    /// the approval card + trace name the real server; a bare unknown name
    /// falls back to "unknown" (issue #301 slice C-loop).
    #[test]
    fn classify_call_keys_a_namespaced_name_under_its_slug() {
        let namespaced = ToolUse {
            id: "tu_1".into(),
            name: "mcp__github__search".into(),
            input: serde_json::json!({}),
        };
        let (key, kind, summary, _, _) = classify_call(&namespaced);
        assert_eq!(key, ToolKey::external("github", "mcp__github__search"));
        assert_eq!(kind, OperationKind::Network);
        assert!(summary.contains("mcp__github__search"));

        let bare = ToolUse {
            id: "tu_2".into(),
            name: "stray_tool".into(),
            input: serde_json::json!({}),
        };
        let (key, _, _, _, _) = classify_call(&bare);
        assert_eq!(key, ToolKey::external("unknown", "stray_tool"));
    }

    /// Issue #826: the external-call summary shares the 512 bound with the
    /// trace-summary cap, and the constructed frame-inclusive string is
    /// re-trimmed at the construction site so the card, the started event,
    /// and the trace entry carry ONE string -- the frontend merges the card
    /// to its call by exact string match, so a broadcast-only re-trim would
    /// fork the channels. Pinned with literals so an accidental revert of
    /// either cap or of the construction-site re-trim fails here: the framed
    /// summary comes back at exactly 512 chars, frame intact, cut with the
    /// approval ellipsis.
    #[test]
    fn classify_call_caps_the_external_summary_at_the_card_budget() {
        let tool = ToolUse {
            id: "tu_1".into(),
            name: "mcp__github__search".into(),
            input: serde_json::json!({ "q": "z".repeat(600) }),
        };
        let (_, _, summary, _, _) = classify_call(&tool);
        assert!(
            summary.starts_with("external tool `mcp__github__search` with "),
            "frame survives the construction-site trim"
        );
        assert_eq!(summary.chars().count(), 512);
        assert!(summary.ends_with("..."), "cut with the approval ellipsis");
    }

    /// Issue #1636: a call whose argument summary is cut carries the full
    /// model-emitted text as the classification's summary detail; an uncut
    /// argument and a field-absent (fallback) call carry none. The external
    /// arm's detail is the full framed argument text (the approval card
    /// additionally receives the raw JSON param value).
    #[test]
    fn classify_call_carries_summary_detail_for_cut_arguments() {
        let long_sql = format!("SELECT {} AS n", "x".repeat(600));
        let (_, _, summary, detail, _) = classify_call(&ToolUse {
            id: "tu_1".into(),
            name: "explore".into(),
            input: json!({ "sql": long_sql }),
        });
        assert_eq!(summary.chars().count(), 512, "head stays at the cap");
        assert_eq!(
            detail.as_deref(),
            Some(long_sql.as_str()),
            "the cut builtin argument rides as the detail"
        );

        let (_, _, _, detail, _) = classify_call(&ToolUse {
            id: "tu_2".into(),
            name: "explore".into(),
            input: json!({ "sql": "SELECT 1" }),
        });
        assert_eq!(detail, None, "an uncut argument carries no detail");

        let (_, _, _, detail, _) = classify_call(&ToolUse {
            id: "tu_3".into(),
            name: "explore".into(),
            input: json!({}),
        });
        assert_eq!(detail, None, "the fallback arm carries no detail");

        let long_q = "z".repeat(600);
        let (_, _, summary, detail, _) = classify_call(&ToolUse {
            id: "tu_4".into(),
            name: "mcp__github__search".into(),
            input: json!({ "q": long_q }),
        });
        assert_eq!(summary.chars().count(), 512);
        let detail = detail.expect("a cut external summary carries its detail");
        assert!(detail.starts_with("external tool `mcp__github__search` with "));
        assert!(
            detail.contains(&long_q),
            "the external detail carries the uncut argument JSON"
        );
    }

    #[test]
    fn classify_call_pins_builtin_and_external_arms() {
        // explore: builtin server, Read badge, sql summary, no param_values.
        let explore = classify_call(&ToolUse {
            id: "1".into(),
            name: "explore".into(),
            input: json!({"sql": "SELECT 1"}),
        });
        assert!(explore.0.is_builtin());
        assert_eq!(explore.0.tool, "explore");
        assert_eq!(explore.1, OperationKind::Read);
        assert_eq!(explore.2, "SELECT 1");
        assert_eq!(explore.3, None, "an uncut summary carries no detail");
        assert!(explore.4.is_empty());

        // materialize: builtin server, Write badge, sql summary.
        let materialize = classify_call(&ToolUse {
            id: "2".into(),
            name: "materialize".into(),
            input: json!({"sql": "SELECT 2"}),
        });
        assert!(materialize.0.is_builtin());
        assert_eq!(materialize.0.tool, "materialize");
        assert_eq!(materialize.1, OperationKind::Write);
        assert_eq!(materialize.2, "SELECT 2");

        // describe: builtin server, Read badge, reference_name summary.
        let describe = classify_call(&ToolUse {
            id: "3".into(),
            name: "describe".into(),
            input: json!({"reference_name": "result_1"}),
        });
        assert!(describe.0.is_builtin());
        assert_eq!(describe.0.tool, "describe");
        assert_eq!(describe.1, OperationKind::Read);
        assert_eq!(describe.2, "result_1");

        // sample: builtin server, Read badge, reference_name summary.
        let sample = classify_call(&ToolUse {
            id: "4".into(),
            name: "sample".into(),
            input: json!({"reference_name": "result_2"}),
        });
        assert!(sample.0.is_builtin());
        assert_eq!(sample.0.tool, "sample");
        assert_eq!(sample.1, OperationKind::Read);
        assert_eq!(sample.2, "result_2");

        // External arm: an unknown name keys as external, badges Network, and
        // the summary names the tool so an approval card can surface it.
        let unknown = classify_call(&ToolUse {
            id: "5".into(),
            name: "acme_fetch".into(),
            input: json!({"q": "rust", "depth": 2}),
        });
        assert!(!unknown.0.is_builtin());
        assert_eq!(unknown.0.tool, "acme_fetch");
        assert_eq!(unknown.1, OperationKind::Network);
        assert!(
            unknown.2.contains("acme_fetch"),
            "external summary names the tool: {}",
            unknown.2
        );
        // Issue #661: the external summary carries the call's arguments (the
        // approval card's parameter digest) -- a handle-only summary makes
        // the user blind-sign what the external server receives. The
        // assertion pins actual argument CONTENT (compact JSON), so a
        // summary that hardcodes `{}` and drops the arguments fails here.
        assert!(
            unknown.2.contains(r#""q":"rust""#) && unknown.2.contains(r#""depth":2"#),
            "external summary carries the argument JSON: {}",
            unknown.2
        );
    }

    /// Issue #312: a model-emitted `mcp__builtin__*` spoof must not bypass the
    /// gate. `try_external` rejects the reserved name; the fallback routes to
    /// `RESERVED_SPOOF_SERVER` so classify surfaces a card and routing fails
    /// gracefully (no panic on untrusted input).
    #[test]
    fn classify_call_routes_builtin_spoof_to_reserved_sentinel() {
        let (key, _, _, _, _) = classify_call(&ToolUse {
            id: "x".into(),
            name: "mcp__builtin__foo".into(),
            input: json!({}),
        });
        assert_eq!(key.server, ToolKey::RESERVED_SPOOF_SERVER);
        assert!(!key.is_builtin());
        let trust = std::collections::HashSet::new();
        assert_eq!(
            crate::approval::classify(&key, crate::approval::AuthMode::PerCall, &trust),
            crate::approval::Classification::NeedsApproval
        );
    }

    /// A missing summary field falls back to the per-tool placeholder so an
    /// approval card / trace row still renders (the executor will itself refuse
    /// the mis-shaped call). Pinned so the metadata table's `summary_fallback`
    /// reproduces the prior literals.
    #[test]
    fn classify_call_uses_per_tool_summary_fallback_when_field_absent() {
        let explore = classify_call(&ToolUse {
            id: "1".into(),
            name: "explore".into(),
            input: json!({}),
        });
        assert_eq!(explore.2, "<no sql>");
        let describe = classify_call(&ToolUse {
            id: "2".into(),
            name: "describe".into(),
            input: json!({}),
        });
        assert_eq!(describe.2, "<no reference_name>");
    }

    #[test]
    fn classify_call_marks_materialize_as_write() {
        // The operation badge (ADR-0083) is presentation-only; the gate does not
        // branch on it. materialize = Write, the read-shaped tools = Read.
        let explore = classify_call(&ToolUse {
            id: "1".into(),
            name: "explore".into(),
            input: json!({"sql": "SELECT 1"}),
        });
        assert_eq!(explore.1, OperationKind::Read);
        let materialize = classify_call(&ToolUse {
            id: "2".into(),
            name: "materialize".into(),
            input: json!({"sql": "SELECT 1"}),
        });
        assert_eq!(materialize.1, OperationKind::Write);
        let unknown = classify_call(&ToolUse {
            id: "3".into(),
            name: "acme_fetch".into(),
            input: json!({}),
        });
        assert_eq!(unknown.1, OperationKind::Network);
        assert!(!unknown.0.is_builtin(), "unknown tool keys as external");
    }
}
