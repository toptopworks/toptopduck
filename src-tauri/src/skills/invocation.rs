//! The `invoke_skill` gateway meta-tool (ADR-0119 Decision 4, issue #983):
//! invocation is turn-scoped -- one call expands the skill body once, at the
//! call site, into the current turn's context (the body rides the tool
//! result back and the record persists on the turn). Approval-free (the
//! gate is the machine-level enable axis, shorter than any trust chain) and
//! snapshot-conditional (a turn with an empty discovery snapshot pays no
//! standing tool cost).

use serde_json::{json, Value};

use crate::provider::tool_calling::{ToolDefinition, ToolUse};
use crate::skills::prompt::resolve_one;

/// The `invoke_skill` tool name. Snapshot-conditional (ADR-0119 Decision 4):
/// only a turn whose discovery snapshot is non-empty pays the standing tool
/// cost -- with no discoverable skills there is nothing to invoke.
pub(crate) const INVOKE_SKILL: &str = "invoke_skill";

/// The tool definition as advertised on both tool surfaces (the built-in
/// table and the gateway `tools/list`), attached only when the turn's
/// discovery snapshot is non-empty. English by the two-surface language
/// split. The description teaches the model invocation semantics: the body
/// rides the call once and later turns read it from the conversation
/// history (re-invocation is zero-friction but never required).
pub(crate) fn invoke_skill_definition() -> ToolDefinition {
    ToolDefinition {
        name: INVOKE_SKILL.to_string(),
        description: "Invoke one available skill -- expand its full instructions into \
             this turn. The body rides the call result verbatim and persists on the \
             conversation history: later turns read it from the history, so \
             re-invoking a skill already in the conversation is unnecessary unless \
             you need its current version. Only enabled skills are invocable; a \
             skill enabled after this session started works by id even though it \
             carries no index row."
            .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "The skill's runtime id, exactly as listed in the \
                         available-skills index."
                }
            },
            "required": ["id"],
        }),
    }
}

/// The resolver's outcome -- the owning pair of
/// [`crate::mcp::meta_tools::MetaDispatch`]'s two servable arms: both
/// dispatch faces keep their matches total with no panicking arms.
#[derive(Debug)]
pub(crate) enum SkillInvocationOutcome {
    /// A served invocation: the skill id for the trace summary + the
    /// model-facing payload (the body, or the degrade note, as a PLAIN
    /// string).
    Local { summary: String, payload: Value },
    /// A refused invocation: the self-correcting message, served as the bare
    /// error result with no trace row.
    Refused(String),
}

/// The mid-turn skill-invocation channel the dispatch layer serves the
/// `invoke_skill` meta-tool through (ADR-0119 Decision 4): the turn's
/// accumulating invocation records (handed to `record_turn` at the turn's
/// end), the discovery snapshot (the self-correction id listing), and the
/// live resolution inputs (registry root + enable axis). Stateless beyond
/// the pending vec -- invocation persists on the TURN, never on the
/// session.
pub(crate) struct SkillInvocationCtx<'a> {
    /// The in-flight turn's accumulating invocation records. The resolver
    /// appends here (agent actor); the user's submit-time materialization
    /// was already resolved at the command boundary and joins the same turn
    /// record at `record_turn`.
    pub pending: &'a mut Vec<crate::model::SkillInvocation>,
    /// The discovery snapshot's ids (ADR-0119 Decision 3) -- what the
    /// unknown-id failure lists. NOT the eligibility gate: a skill enabled
    /// mid-session is invocable by id without carrying an index row.
    pub snapshot: &'a [String],
    /// The skills registry root, for the live invocation-time resolution
    /// (the body + hash pin the invocation-time bytes).
    pub root: &'a std::path::Path,
    /// The plugins root: the qualified-id arm of the same resolution reads
    /// the install record here (ADR-0161 Decision 5).
    pub plugins_root: &'a std::path::Path,
    /// The machine-level disabled skill ids (ADR-0118 enable axis) plus the
    /// qualified ids of every component of a disabled plugin (ADR-0161
    /// Decision 13) -- the invocation eligibility gate. A plain slice
    /// (registry-sized volume).
    pub disabled: &'a [String],
}

/// The failure message for an `invoke_skill` call whose `id` is missing,
/// non-string, or empty -- the `mcp_search_tools` malformed-input style,
/// shared by both dispatch sites through the resolver.
fn missing_id_failure() -> String {
    "invoke_skill failed: parameter `id`: expected a non-empty string".to_string()
}

/// The failure message for an id the enable axis refuses (ADR-0118): the
/// gate IS the axis, so the fix is a settings toggle, not a retry.
fn disabled_failure(id: &str) -> String {
    format!("invoke_skill: `{id}` is disabled. Enable it in settings to invoke it.")
}

/// The failure message for an id no registry entry carries -- the
/// self-correcting error (ADR-0077 posture): it lists every discovery-
/// snapshot id so the agent can retry with a real one in one hop.
fn unknown_skill_failure(id: &str, snapshot: &[String]) -> String {
    if snapshot.is_empty() {
        format!(
            "invoke_skill: `{id}` is not an available skill. The session's \
             discovery snapshot is empty."
        )
    } else {
        format!(
            "invoke_skill: `{id}` is not an available skill. Available skills: {}.",
            snapshot.join(", ")
        )
    }
}

/// The degrade note for a readable entry whose `SKILL.md` yields no body
/// (unreadable / malformed at invocation time): the invocation is recorded
/// (the id stays visible on the turn) but there is no prose to return.
/// A retry can succeed once the file is repaired -- unlike an activation
/// there is no persistent state that could mask the failure.
fn degraded_body_note(id: &str) -> String {
    format!(
        "Skill `{id}` is invoked. Its SKILL.md was unreadable or malformed, so \
         there are no instructions to return yet; the invocation is recorded and \
         re-invoking after the file is repaired serves the body."
    )
}

/// A dispatch-level-test helper: the invocation channel over a caller-owned
/// pending vec, with nothing invocable (empty snapshot / registry root /
/// enable axis). Reads route nowhere; writes land on the caller's vec.
#[cfg(test)]
pub(crate) fn test_ctx(pending: &mut Vec<crate::model::SkillInvocation>) -> SkillInvocationCtx<'_> {
    SkillInvocationCtx {
        pending,
        snapshot: &[],
        root: std::path::Path::new(""),
        plugins_root: std::path::Path::new(""),
        disabled: &[],
    }
}

/// Classify one `invoke_skill` call against the enable axis + registry and
/// land the invocation record. The three refused cases (malformed input /
/// disabled id / registry miss) serve the bare error with no trace row
/// and land nothing; the served case appends the agent-actor record to the
/// turn's pending invocations and returns the body (or the degrade note) as
/// the payload. The turn's own context re-feeds the body through the tool
/// result -- the record is for persistence + provenance, not injection.
pub(crate) fn resolve_skill_invocation(
    call: &ToolUse,
    ctx: &mut SkillInvocationCtx<'_>,
    origin: Option<&str>,
) -> SkillInvocationOutcome {
    let Some(id) = call
        .input
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return SkillInvocationOutcome::Refused(missing_id_failure());
    };
    if ctx.disabled.iter().any(|d| d == id) {
        return SkillInvocationOutcome::Refused(disabled_failure(id));
    }
    if super::resolve_skill(ctx.root, ctx.plugins_root, id).is_none() {
        return SkillInvocationOutcome::Refused(unknown_skill_failure(id, ctx.snapshot));
    }
    let fragment = resolve_one(ctx.root, ctx.plugins_root, id);
    // The dispatch core's originator annotation (issue #934's channel): a
    // call from a sub-agent's face names its delegating agent, and the
    // record carries that attribution on `via_subagent` (issue #985) -- the
    // actor stays Agent either way; the invocation semantics never fork.
    ctx.pending
        .push(crate::model::SkillInvocation::from_fragment(
            &fragment,
            crate::model::SkillLifecycleActor::Agent,
            origin.map(str::to_string),
        ));
    let payload = if fragment.body.is_empty() {
        degraded_body_note(id)
    } else {
        fragment.body.clone()
    };
    SkillInvocationOutcome::Local {
        summary: id.to_string(),
        payload: Value::String(payload),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SkillLifecycleActor;
    use serde_json::json;

    /// One fixture registry: one spec-valid skill with a known body + hash.
    /// Holds the TempDir so its Drop cleans the registry up when the test
    /// ends (the read.rs Fixture's RAII shape).
    struct Fixture {
        root: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().expect("root");
            let dir = root.path().join("sql-coach");
            std::fs::create_dir_all(&dir).unwrap();
            let content = "---\nname: sql-coach\ndescription: Coach SQL.\n---\nCoach the SQL.\n";
            std::fs::write(dir.join("SKILL.md"), content).unwrap();
            Self { root }
        }

        fn ctx<'a>(
            &'a self,
            pending: &'a mut Vec<crate::model::SkillInvocation>,
            snapshot: &'a [String],
            disabled: &'a [String],
        ) -> SkillInvocationCtx<'a> {
            SkillInvocationCtx {
                pending,
                snapshot,
                root: self.root.path(),
                plugins_root: std::path::Path::new(""),
                disabled,
            }
        }

        fn call(name: &str) -> ToolUse {
            ToolUse {
                id: "tu_i".to_string(),
                name: INVOKE_SKILL.to_string(),
                input: json!({"id": name}),
            }
        }

        /// The builtin posture's on-disk shape (ADR-0121): the same skill
        /// tree living ONLY under the reserved subtree, nothing at the
        /// registry root -- the gateway must resolve through the shadowing
        /// order's fallback arm to serve it.
        fn put_system_skill(&self, body: &str) {
            let dir = self.root.path().join(".system").join("sql-coach");
            std::fs::create_dir_all(&dir).unwrap();
            let content = format!("---\nname: sql-coach\ndescription: Coach SQL.\n---\n{body}");
            std::fs::write(dir.join("SKILL.md"), content).unwrap();
        }
    }

    /// A skill existing only under the reserved subtree is invokable
    /// end-to-end: the resolver seam and the fragment resolution both
    /// fall back to `.system/` (ADR-0121 Decision 5). A
    /// resolver joining `root/<name>` directly would refuse it as unknown
    /// (the review-pass wiring mutants).
    #[test]
    fn a_builtin_tree_under_the_reserved_subtree_is_invokable() {
        let fx = Fixture::new();
        fx.put_system_skill("Coach the SQL.\n");
        let mut pending = Vec::new();
        let snapshot = vec!["sql-coach".to_string()];
        let mut ctx = fx.ctx(&mut pending, &snapshot, &[]);
        match resolve_skill_invocation(&Fixture::call("sql-coach"), &mut ctx, None) {
            SkillInvocationOutcome::Local { summary, payload } => {
                assert_eq!(summary, "sql-coach");
                assert_eq!(payload, Value::String("Coach the SQL.\n".to_string()));
            }
            other => panic!("expected Local, got {other:?}"),
        }
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].body, "Coach the SQL.\n");
        assert!(!pending[0].content_hash.is_empty());
    }

    /// A served invocation returns the body verbatim, appends the AGENT-actor
    /// record with the invocation-time hash, and lands exactly one entry.
    #[test]
    fn served_invocation_returns_body_and_lands_agent_record() {
        let fx = Fixture::new();
        let mut pending = Vec::new();
        let snapshot = vec!["sql-coach".to_string()];
        let mut ctx = fx.ctx(&mut pending, &snapshot, &[]);
        match resolve_skill_invocation(&Fixture::call("sql-coach"), &mut ctx, None) {
            SkillInvocationOutcome::Local { summary, payload } => {
                assert_eq!(summary, "sql-coach");
                assert_eq!(payload, Value::String("Coach the SQL.\n".to_string()));
            }
            other => panic!("expected Local, got {other:?}"),
        }
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "sql-coach");
        assert_eq!(pending[0].body, "Coach the SQL.\n");
        assert_eq!(pending[0].actor, SkillLifecycleActor::Agent);
        assert!(!pending[0].content_hash.is_empty());
    }

    /// ADR-0161 Decision 5: the invocation input is the runtime id. A
    /// qualified id with no matching install record resolves nothing --
    /// and the unknown-name self-correction lists the loose snapshot
    /// verbatim (never a direct path join).
    #[test]
    fn a_qualified_id_without_an_installed_plugin_is_refused_as_unknown() {
        let fx = Fixture::new();
        let mut pending = Vec::new();
        let snapshot = vec!["sql-coach".to_string()];
        let mut ctx = fx.ctx(&mut pending, &snapshot, &[]);
        match resolve_skill_invocation(&Fixture::call("data-tools:sql-coach"), &mut ctx, None) {
            SkillInvocationOutcome::Refused(message) => {
                assert!(message.contains("data-tools:sql-coach"), "{message}");
                assert!(
                    message.contains("sql-coach"),
                    "the refusal lists the available loose id: {message}"
                );
            }
            other => panic!("expected Refused, got {other:?}"),
        }
        assert!(pending.is_empty(), "a refused invocation lands no record");
    }

    /// A sub-agent's call (issue #985): the dispatch core passes the
    /// delegating sub-agent's name as the call's origin -- the landed record
    /// keeps the two-valued actor (the invocation semantics are identical to
    /// the main face's) and carries the name on `via_subagent` instead. A
    /// main-face call (origin `None`) lands `via_subagent: None`.
    #[test]
    fn a_subagent_origin_lands_on_the_record_not_the_actor() {
        let fx = Fixture::new();
        let mut pending = Vec::new();
        let snapshot = vec!["sql-coach".to_string()];
        let mut ctx = fx.ctx(&mut pending, &snapshot, &[]);
        let _ = resolve_skill_invocation(&Fixture::call("sql-coach"), &mut ctx, Some("analyst"));
        let _ = resolve_skill_invocation(&Fixture::call("sql-coach"), &mut ctx, None);
        assert_eq!(pending.len(), 2);
        for record in &pending {
            assert_eq!(record.actor, SkillLifecycleActor::Agent);
        }
        assert_eq!(
            pending[0].via_subagent.as_deref(),
            Some("analyst"),
            "the sub-agent's call carries its delegating name"
        );
        assert_eq!(
            pending[1].via_subagent, None,
            "a main-face call carries no sub-agent attribution"
        );
    }

    /// The attribution field's persistence shape (issue #985): `via_subagent`
    /// serializes only when present and defaults on read -- a v7 recipe file
    /// written before the field round-trips to `None` (no format_version
    /// bump), and a record carrying the name round-trips it verbatim.
    #[test]
    fn via_subagent_round_trips_and_stays_absent_when_none() {
        let unattributed = crate::model::SkillInvocation {
            id: "sql-coach".to_string(),
            body: "Coach the SQL.\n".to_string(),
            actor: crate::model::SkillLifecycleActor::Agent,
            via_subagent: None,
            content_hash: "deadbeef".to_string(),
        };
        let plain = serde_json::to_value(&unattributed).unwrap();
        assert!(
            plain.get("via_subagent").is_none(),
            "a None attribution serializes to nothing: {plain}"
        );
        let legacy = serde_json::json!({
            "name": "sql-coach",
            "body": "Coach the SQL.\n",
            "actor": "Agent",
            "content_hash": "deadbeef",
        });
        let record: crate::model::SkillInvocation = serde_json::from_value(legacy).unwrap();
        assert_eq!(record.via_subagent, None);
        let attributed = serde_json::json!({
            "name": "sql-coach",
            "body": "Coach the SQL.\n",
            "actor": "Agent",
            "content_hash": "deadbeef",
            "via_subagent": "analyst",
        });
        let record: crate::model::SkillInvocation = serde_json::from_value(attributed).unwrap();
        assert_eq!(record.via_subagent.as_deref(), Some("analyst"));
    }

    /// A snapshot-OUTSIDE name the registry serves still invokes (ADR-0119
    /// Decision 3): the gate is the enable axis, never the snapshot.
    #[test]
    fn snapshot_outside_registry_name_still_invokes() {
        let fx = Fixture::new();
        let mut pending = Vec::new();
        let mut ctx = fx.ctx(&mut pending, &[], &[]);
        match resolve_skill_invocation(&Fixture::call("sql-coach"), &mut ctx, None) {
            SkillInvocationOutcome::Local { .. } => {}
            other => panic!("expected Local, got {other:?}"),
        }
        assert_eq!(pending.len(), 1);
    }

    /// A disabled name is refused with the enable-axis fix, and nothing lands.
    #[test]
    fn disabled_name_is_refused_with_the_axis_fix() {
        let fx = Fixture::new();
        let mut pending = Vec::new();
        let disabled = vec!["sql-coach".to_string()];
        let snapshot = vec!["sql-coach".to_string()];
        let mut ctx = fx.ctx(&mut pending, &snapshot, &disabled);
        match resolve_skill_invocation(&Fixture::call("sql-coach"), &mut ctx, None) {
            SkillInvocationOutcome::Refused(message) => {
                assert!(message.contains("disabled"), "{message}");
                assert!(message.contains("settings"), "{message}");
            }
            other => panic!("expected Refused, got {other:?}"),
        }
        assert!(pending.is_empty());
    }

    /// An unknown name lists every snapshot name -- the one-hop
    /// self-correction signal.
    #[test]
    fn unknown_name_lists_every_snapshot_name() {
        let fx = Fixture::new();
        let mut pending = Vec::new();
        let snapshot = vec!["alpha".to_string(), "beta".to_string()];
        let mut ctx = fx.ctx(&mut pending, &snapshot, &[]);
        match resolve_skill_invocation(&Fixture::call("ghost"), &mut ctx, None) {
            SkillInvocationOutcome::Refused(message) => {
                assert!(message.contains("alpha"), "{message}");
                assert!(message.contains("beta"), "{message}");
            }
            other => panic!("expected Refused, got {other:?}"),
        }
        assert!(pending.is_empty());
    }

    /// A malformed input is refused with the fixed message.
    #[test]
    fn malformed_input_is_refused_with_the_fixed_message() {
        let fx = Fixture::new();
        let mut pending = Vec::new();
        let mut ctx = fx.ctx(&mut pending, &[], &[]);
        for input in [json!({}), json!({"id": ""}), json!({"id": 7}), Value::Null] {
            let call = ToolUse {
                id: "tu_i".to_string(),
                name: INVOKE_SKILL.to_string(),
                input,
            };
            match resolve_skill_invocation(&call, &mut ctx, None) {
                SkillInvocationOutcome::Refused(message) => assert_eq!(
                    message,
                    "invoke_skill failed: parameter `id`: expected a non-empty string"
                ),
                other => panic!("expected Refused, got {other:?}"),
            }
        }
        assert!(pending.is_empty());
    }

    /// E (#987): the unknown-name refusal with an EMPTY discovery snapshot
    /// names the empty snapshot -- the variant line the non-empty quintet
    /// never reaches.
    #[test]
    fn unknown_name_with_an_empty_snapshot_names_the_empty_snapshot() {
        let fx = Fixture::new();
        let mut pending = Vec::new();
        let empty: Vec<String> = Vec::new();
        let mut ctx = fx.ctx(&mut pending, &empty, &[]);
        match resolve_skill_invocation(&Fixture::call("ghost"), &mut ctx, None) {
            SkillInvocationOutcome::Refused(message) => {
                assert!(message.contains("not an available skill"), "{message}");
                assert!(
                    message.contains("discovery snapshot is empty"),
                    "the empty-snapshot variant line: {message}"
                );
            }
            other => panic!("expected Refused, got {other:?}"),
        }
        assert!(pending.is_empty(), "a refusal lands no record");
    }

    /// E (#987): a registry entry whose `SKILL.md` yields no body (here: the
    /// directory exists, the file does not) still lands the record -- honest
    /// degrade -- and the payload is the degrade note, not an empty string.
    #[test]
    fn degraded_entry_records_and_serves_the_degrade_note() {
        let fx = Fixture::new();
        let dir = fx.root.path().join("empty-skill");
        std::fs::create_dir_all(&dir).unwrap();
        let mut pending = Vec::new();
        let mut ctx = fx.ctx(&mut pending, &[], &[]);
        match resolve_skill_invocation(&Fixture::call("empty-skill"), &mut ctx, None) {
            SkillInvocationOutcome::Local { summary, payload } => {
                assert_eq!(summary, "empty-skill");
                let Value::String(text) = payload else {
                    panic!("expected a string payload, got {payload:?}");
                };
                assert!(text.contains("empty-skill"), "the note names the skill");
                assert!(
                    text.contains("no instructions to return yet"),
                    "the degrade note, not a body: {text}"
                );
            }
            other => panic!("expected the degraded Local outcome, got {other:?}"),
        }
        assert_eq!(pending.len(), 1, "the degraded record still lands");
        assert!(pending[0].body.is_empty());
        assert!(
            pending[0].content_hash.is_empty(),
            "the unreadable-file degrade records both empty -- the pairing from_fragment pins"
        );
    }
}
