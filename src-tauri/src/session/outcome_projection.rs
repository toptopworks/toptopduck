//! The turn-record projection of the gateway/ACP outcome merge species
//! (ADR-0085 trace merge, issue #299 slice 9c): `turn_outcome_from_loop`
//! projects the loop outcome onto the turn-record outcome (the no-progress
//! kill-log line rides along). Deterministic functions only -- no row reads,
//! persistence, or turn driving. The merge itself lives in the contract layer
//! (`contracts::outcome`).

use crate::contracts::loop_contract::{LoopOutcome, NoProgressDetail, Termination};
use crate::model::{CancelledReason, TextKind, TurnFailure, TurnOutcome};
use crate::SessionId;

/// The NoProgress kill-log line (#886): the session + runtime face
/// attribution and the three trip-side measurements in one shape. A pure
/// function so the attribution is unit-pinnable without a log-capture
/// harness (the same counting-split-from-logging seam the `DiscardLog`
/// family uses); the projection is its only caller.
fn no_progress_kill_summary(
    session_id: Option<&SessionId>,
    runtime_face: &str,
    detail: &NoProgressDetail,
) -> String {
    let session = session_id
        .map(|id| format!("session {id}, "))
        .unwrap_or_default();
    format!(
        "no-progress timeout: {session}runtime `{runtime_face}` silent for {:.1}s (cap {:.1}s, turn ran {:.1}s); aborting the turn",
        detail.silence.as_secs_f64(),
        detail.cap.as_secs_f64(),
        detail.turn_elapsed.as_secs_f64()
    )
}

/// Map the agent loop's structured outcome onto the four-way [`TurnOutcome`]
/// (ADR-0028, calibrated by ADR-0077/0081; issue #318). The termination routes:
///
/// - Converged (terminal text) with >=1 promotion -> [`TurnOutcome::Materialized`].
///   The LAST promotion is the turn's primary result (a later materialize
///   supersedes earlier ones as the analysis focus); its verbatim SQL rides
///   `sql`, the terminal text rides `body` and renders through the same
///   markdown pipeline as a Textual body (#847 -- it previously rode
///   `assumption`, a side-note slot). ADR-0022 monotonic numbering already
///   applied inside the loop (result_1, result_2, ...).
/// - Converged with no promotion -> [`TurnOutcome::Textual`] with
///   [`TextKind::Agent`]: the tool-calling contract carries no structural
///   clarify/refuse marker, so an honest answer, a clarification, and a
///   default-skillset boundary refusal (ADR-0079) all ride the agent kind --
///   the body text itself carries which.
/// - Step cap exhausted (the agent never converged) -> [`TurnOutcome::Failed`]
///   (`Execute`, carrying the cap). Provider faults map by class: NotWired /
///   InvalidConfig permanent, a surfaced transient fault an `Execute` failure
///   (the adapter's HTTP retry already ran; blind retry is abolished), and an
///   external-runtime wiring / transport fault a `Runtime` failure (issue
///   #852 -- the ACP domain never lands the built-in transient kind).
/// - Cancel (user / close) -> [`TurnOutcome::Cancelled`] with no reason; the
///   no-progress watchdog lands [`Termination::NoProgress`] -> `Cancelled`
///   too, carrying the `NoProgress` reason for the presentation split and
///   the technical detail on the warn log (ADR-0115, #883).
///
/// Tool-level errors (SQL failure, approval denial) never land here -- the
/// loop fed them back to the model for self-correction (ADR-0077); only a
/// trajectory that never converges exhausts the step cap.
///
/// `session_id` + `runtime_face` attribute the NoProgress kill log (#886):
/// the projection is the one point all four turn paths share, so the warn
/// names its victim here. `None` = a store-less Session (tests,
/// non-command paths); the warn omits the session then.
pub(super) fn turn_outcome_from_loop(
    outcome: LoopOutcome,
    session_id: Option<&SessionId>,
    runtime_face: &str,
) -> TurnOutcome {
    match outcome.termination {
        Termination::Text(text) => {
            if outcome.promotions.is_empty() {
                TurnOutcome::Textual {
                    text_kind: TextKind::Agent,
                    body: text,
                    assumption: None,
                }
            } else {
                TurnOutcome::Materialized {
                    // ADR-0084: the outcome carries the FULL promotion chain in
                    // promotion order; the chain tail is the primary result
                    // (derived at the read sites, never folded here). Working
                    // set, history, recipe, and resume all see every promotion.
                    promotions: outcome.promotions,
                    // The tool-calling contract carries no viz intent (the
                    // presentation slice is separate); a plain table turn.
                    viz: None,
                    // #847: the terminal text is the turn's prose answer, not a
                    // side note -- it rides `body` (markdown-rendered). No live
                    // agent source emits an assumption note, so `assumption`
                    // stays None.
                    body: if text.trim().is_empty() {
                        None
                    } else {
                        Some(text)
                    },
                    assumption: None,
                }
            }
        }
        Termination::StepCap(cap) => TurnOutcome::Failed(TurnFailure::Execute {
            detail: format!("agent did not converge within {cap} steps"),
        }),
        Termination::Cancelled => TurnOutcome::Cancelled(None),
        Termination::NoProgress(detail) => {
            // The technical "no-progress timeout" fact rides the log AND the
            // cancel reason payload (#883) -- the landing stays a Cancelled
            // (ADR-0115), but one the frontend can present as a timeout. The
            // warn carries the attribution + trip-side measurements (#886):
            // the cap alone is a production constant and attributes nothing.
            log::warn!(
                target: "toptopduck::session",
                "{}",
                no_progress_kill_summary(session_id, runtime_face, &detail)
            );
            TurnOutcome::Cancelled(Some(CancelledReason::NoProgress))
        }
        Termination::NotWired => TurnOutcome::Failed(TurnFailure::NotWired),
        Termination::NoModel => TurnOutcome::Failed(TurnFailure::NoModel),
        Termination::InvalidConfig(detail) => {
            TurnOutcome::Failed(TurnFailure::InvalidConfig { detail })
        }
        Termination::Transient(detail) => TurnOutcome::Failed(TurnFailure::Execute { detail }),
        Termination::Runtime(detail) => TurnOutcome::Failed(TurnFailure::Runtime { detail }),
    }
}

#[cfg(test)]
mod tests {
    // The projection arms (turn-outcome mapping + the kill-log attribution)
    // tested in isolation here so a regression in the landing contract
    // surfaces without driving the full Session -> AcpEngine -> bridge chain.
    use super::{no_progress_kill_summary, turn_outcome_from_loop};
    use crate::contracts::loop_contract::{LoopOutcome, NoProgressDetail, Termination};
    use crate::model::{CancelledReason, DatasetDescriptor, SourceKind, TurnFailure, TurnOutcome};
    use crate::session::turn_runner::BUILT_IN_RUNTIME_FACE;

    /// A minimal result dataset descriptor (the #847 turn-outcome mapping
    /// tests need one promotion to route the terminal text onto `body`).
    fn test_dataset(reference_name: &str) -> DatasetDescriptor {
        DatasetDescriptor {
            reference_name: reference_name.into(),
            display_name: reference_name.into(),
            source_path: "/tmp/source.csv".into(),
            columns: Vec::new(),
            row_count: 0,
            sample: Vec::new(),
            fingerprint: "fp".into(),
            rectify: crate::model::RectifyProvenance::NotApplicable,
            privacy: Default::default(),
            size_bytes: 0,
            stale: None,
            source_kind: SourceKind::File,
        }
    }

    /// #847: a converged turn with promotions maps its terminal text onto
    /// `body` (the prose answer, markdown-rendered downstream) -- never onto
    /// `assumption`, which stays reserved for a one-line side note no live
    /// agent source emits.
    #[test]
    fn turn_outcome_maps_terminal_text_to_body_not_assumption() {
        let outcome = LoopOutcome {
            termination: Termination::Text("## 报告\n\n正文 `code`".into()),
            promotions: vec![crate::model::Promotion {
                dataset: test_dataset("result_1"),
                sql: "SELECT 1".into(),
            }],
            trace: Vec::new(),
            usage: None,
            occupancy: None,
            stats: None,
            discovered_runtime: None,
        };
        match turn_outcome_from_loop(outcome, None, BUILT_IN_RUNTIME_FACE) {
            TurnOutcome::Materialized {
                body, assumption, ..
            } => {
                assert_eq!(body.as_deref(), Some("## 报告\n\n正文 `code`"));
                assert_eq!(assumption, None, "the side-note slot stays empty");
            }
            other => panic!("expected Materialized, got {other:?}"),
        }
    }

    /// Issue #852: the projection maps the ACP domain's `Termination::Runtime`
    /// onto `TurnFailure::Runtime` -- the arm a silent revert to `Execute`
    /// would leave every external-runtime failure wearing the neutral
    /// execution wording with the suite green (the engine tests assert the
    /// pre-projection `Termination`; this pins the projection itself).
    #[test]
    fn turn_outcome_maps_runtime_termination_to_runtime_failure() {
        let outcome = LoopOutcome {
            termination: Termination::Runtime("external runtime `cli-a` not found on PATH".into()),
            promotions: Vec::new(),
            trace: Vec::new(),
            usage: None,
            occupancy: None,
            stats: None,
            discovered_runtime: None,
        };
        match turn_outcome_from_loop(outcome, None, BUILT_IN_RUNTIME_FACE) {
            TurnOutcome::Failed(TurnFailure::Runtime { detail }) => {
                assert_eq!(detail, "external runtime `cli-a` not found on PATH");
            }
            other => panic!("expected Failed(Runtime), got {other:?}"),
        }
    }

    /// Issue #883: the projection arms the NoProgress landing with the cancel
    /// reason -- a silent revert to a bare cancelled would leave every
    /// watchdog kill presenting as the user's own stop with the suite green
    /// (the #882 watchdog tests assert the pre-projection `Termination`;
    /// this pins the projection itself, like the #852 peer above).
    #[test]
    fn turn_outcome_maps_no_progress_termination_to_cancelled_with_reason() {
        let outcome = LoopOutcome {
            termination: Termination::NoProgress(NoProgressDetail {
                cap: std::time::Duration::from_secs(120),
                silence: std::time::Duration::from_secs(120),
                turn_elapsed: std::time::Duration::from_secs(180),
            }),
            promotions: Vec::new(),
            trace: Vec::new(),
            usage: None,
            occupancy: None,
            stats: None,
            discovered_runtime: None,
        };
        match turn_outcome_from_loop(outcome, None, BUILT_IN_RUNTIME_FACE) {
            TurnOutcome::Cancelled(reason) => {
                assert_eq!(reason, Some(CancelledReason::NoProgress));
            }
            other => panic!("expected Cancelled(Some(NoProgress)), got {other:?}"),
        }
    }

    /// The kill-log line attributes the session and the runtime face
    /// (#886): the summary is a pure function so the attribution is
    /// pinnable without a log-capture harness -- stripping either leg
    /// from the warn is exactly what the projection tests above (which
    /// pass None) cannot catch.
    #[test]
    fn no_progress_kill_summary_names_session_and_runtime_face() {
        let detail = NoProgressDetail {
            cap: std::time::Duration::from_secs(120),
            silence: std::time::Duration::from_millis(120_400),
            turn_elapsed: std::time::Duration::from_secs(180),
        };
        let id = crate::SessionId::parse("0f0e0d0c-0b0a-4900-8000-000000000001")
            .expect("fixed v4 uuid parses");
        assert_eq!(
            no_progress_kill_summary(Some(&id), BUILT_IN_RUNTIME_FACE, &detail),
            format!(
                "no-progress timeout: session {id}, runtime `built-in` silent for 120.4s \
                 (cap 120.0s, turn ran 180.0s); aborting the turn"
            ),
            "the built-in kill names the session and the built-in face"
        );
        assert_eq!(
            no_progress_kill_summary(None, "cli-a", &detail),
            "no-progress timeout: runtime `cli-a` silent for 120.4s \
             (cap 120.0s, turn ran 180.0s); aborting the turn",
            "a store-less session omits the attribution with no leftover artifacts"
        );
    }

    /// A whitespace-only terminal text carries no prose at all -- neither
    /// slot gets a value (the same empty-text judgment the routing has
    /// always applied).
    #[test]
    fn turn_outcome_blank_terminal_text_yields_no_body() {
        let outcome = LoopOutcome {
            termination: Termination::Text("   \n".into()),
            promotions: vec![crate::model::Promotion {
                dataset: test_dataset("result_1"),
                sql: "SELECT 1".into(),
            }],
            trace: Vec::new(),
            usage: None,
            occupancy: None,
            stats: None,
            discovered_runtime: None,
        };
        match turn_outcome_from_loop(outcome, None, BUILT_IN_RUNTIME_FACE) {
            TurnOutcome::Materialized {
                body, assumption, ..
            } => {
                assert_eq!(body, None);
                assert_eq!(assumption, None);
            }
            other => panic!("expected Materialized, got {other:?}"),
        }
    }
}
