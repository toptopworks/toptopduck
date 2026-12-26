//! Black-box persistence seam (issue #48, ADR-0034/0036/0042): drive a session
//! across the restart boundary at the Session API. A scripted FakeProvider
//! builds productive + no-result turns, the session is bound to a `recipe.json` and
//! dropped (simulating app close), then `Session::open_recipe` resumes it: every
//! source is re-read + fingerprint-verified, the productive SQL chain is
//! eagerly re-executed LLM-free, the no-result turns are statically rendered,
//! and the working set + history are restored. The main seam
//! is the application as a black box across the restart -- the recipe.json internal
//! text layout is asserted only at the contents-boundary level (secrets never,
//! no materialized data), never as a pinned byte layout.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rust_xlsxwriter::Workbook;
use serde_json::json;
use toptopduck_lib::model::{SkillLifecycleActor, SourceKind};
use toptopduck_lib::persistence::{LoadError, SaveError};
use toptopduck_lib::provider::tool_calling::{
    ToolTurnOutcome, ToolTurnReply, ToolTurnRequest, ToolUse,
};
use toptopduck_lib::{
    is_resuming, CancelToken, FakeProvider, LoadOutcome, PendingConflict, Provider, ProviderError,
    ResumeError, ResumeEvent, Session, SheetGuidance, SheetRectify, SourceIssue, SourceResolution,
    StaleReason, ThreadEntry, TurnOutcome, UnwiredProvider,
};

/// Resume with default Abort callbacks for the issue #49 interactive decision
/// points. For happy-path tests that never perturb sources -- equivalent to the
/// pre-#49 `open_recipe` seam (any Missing/Drift/Abort aborts, which
/// never fires when sources are intact).
fn resume_defaults(
    recipe_path: &Path,
    cancel: Arc<CancelToken>,
    on_progress: impl FnMut(ResumeEvent),
) -> Result<Session, ResumeError> {
    Session::open_recipe(
        recipe_path,
        cancel,
        Box::new(UnwiredProvider),
        Default::default(),
        on_progress,
        |_| SourceResolution::Abort,
    )
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
}

fn fixture(name: &str) -> PathBuf {
    fixtures_dir().join(name)
}

fn load_source(session: &mut Session, path: &Path) {
    match session.ingest(path) {
        LoadOutcome::Loaded(_) => {}
        other => panic!("expected source to load, got {other:?}"),
    }
}

/// Mirror of `load_source` for the replace path (L5): `replace_source` returns
/// `LoadOutcome`, not `Result`, so a bare call silently drops a non-`Loaded`
/// outcome. Asserting `Loaded` here keeps the replace tests honest if the
/// signature ever flips to a fallible form.
fn replace_source_loaded(session: &mut Session, reference_name: &str, path: &Path) {
    match session.replace_source(reference_name, path) {
        LoadOutcome::Loaded(_) => {}
        other => panic!("expected replace_source to load, got {other:?}"),
    }
}

/// AC4 evidence (issue #52, extended by ADR-0163): every recipe rewrite
/// (source ops, turn finalization, header edits) rides the atomic
/// temp+rename path, and full-layout transcript writes do too -- only
/// incremental transcript appends are an in-place append + fsync (ADR-0163
/// D4's crash-tail design). After a successful rewrite neither `.tmp`
/// lingers and the bind dir holds exactly
/// the session pair (`recipe.json` + `transcript.jsonl`; ADR-0163 D1). A black
/// box cannot name the code path, but this pins its observable signature -- a
/// regression introducing a second non-atomic write would leave a temp residue
/// or a different artifact. `TMP_SUFFIX` is `io.rs`-private, so the `.tmp`
/// literal here is duplicated against that constant.
fn assert_save_atomic_left_no_residue(recipe_path: &Path) {
    let dir = recipe_path.parent().expect("recipe has a parent");
    for name in [
        recipe_path
            .file_name()
            .expect("recipe has a file name")
            .to_string_lossy()
            .into_owned(),
        "transcript.jsonl".to_string(),
    ] {
        let tmp = dir.join(format!("{name}.tmp"));
        assert!(
            !tmp.exists(),
            "atomic writes must consume their temp via rename; found {tmp:?}",
        );
    }
    let mut artifacts: Vec<String> = fs::read_dir(dir)
        .expect("read bind dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_type().map(|t| !t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    artifacts.sort();
    let expected = recipe_path
        .file_name()
        .expect("recipe file name")
        .to_string_lossy()
        .into_owned();
    let mut expected_artifacts = vec![expected, "transcript.jsonl".to_string()];
    expected_artifacts.sort();
    assert_eq!(
        artifacts, expected_artifacts,
        "bind dir holds only the v8 session pair after atomic writes (ADR-0163 D1)",
    );
}

/// A materialize tool call promoting `sql` -- one round-trip's reply.
fn materialize(sql: &str) -> ToolTurnReply {
    ToolTurnReply::tool_calls(vec![ToolUse {
        id: "tu_1".into(),
        name: "materialize".into(),
        input: json!({ "sql": sql }),
    }])
}

/// An explore tool call running `sql` -- a read-classified call, so an
/// explore-then-materialize script exercises a MULTI-call turn trace (#319).
fn explore(sql: &str) -> ToolTurnReply {
    ToolTurnReply::tool_calls(vec![ToolUse {
        id: "tu_e".into(),
        name: "explore".into(),
        input: json!({ "sql": sql }),
    }])
}

/// A terminal text answer ending the turn.
fn answer(text: &str) -> ToolTurnReply {
    ToolTurnReply::Text(text.to_string())
}

/// Script a question as one materialize call promoting `sql` plus a terminal
/// text answer -- the standard productive-turn trajectory.
fn productive(sql: &str) -> Vec<Result<ToolTurnReply, ProviderError>> {
    vec![Ok(materialize(sql)), Ok(answer("完成"))]
}

/// Build the pre-close session used by every test: one CSV source, two
/// productive result turns (result_1, result_2), one textual refuse turn (a
/// no-result turn that must be statically rendered on resume, never re-asked).
/// Returns the bound `recipe.json` path -- the caller drops the session to simulate
/// close, then calls `Session::open_recipe` on the same path.
fn build_session(recipe_path: &Path) -> Session {
    let csv = fixture("people.csv");
    let provider = FakeProvider::new()
        .scripted_tool_turn_seq(
            "多少人",
            productive("SELECT COUNT(*) AS n FROM \"people\".data"),
        )
        .scripted_tool_turn_seq(
            "最高分",
            productive("SELECT MAX(score) AS m FROM \"people\".data"),
        )
        .scripted_tool_turn(
            "预测下个月",
            // A textual no-result turn (ADR-0079 boundary refusal): the model's
            // terminal text carries the refusal verbatim and is NOT re-asked on
            // resume (ADR-0034 static render). The tool-calling contract has no
            // structural refuse marker, so it rides TextKind::Agent.
            answer("v1 不做预测（仅描述性统计）"),
        );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &csv);
    // Two productive turns -> result_1, result_2.
    let _ = session.ask("多少人");
    let _ = session.ask("最高分");
    // One no-result turn (refuse) -- occupies a thread slot, no result_N.
    let _ = session.ask("预测下个月");
    session
        .bind_recipe(recipe_path.to_path_buf(), "分析 A".into())
        .expect("bind");
    session
}

/// Collect resume events into a Vec via a shared RefCell so the test can
/// assert progress fired per source + per replayed turn.
fn collect_events() -> (Rc<RefCell<Vec<ResumeEvent>>>, impl FnMut(ResumeEvent)) {
    let cell: Rc<RefCell<Vec<ResumeEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let cb_cell = Rc::clone(&cell);
    let cb = move |ev: ResumeEvent| cb_cell.borrow_mut().push(ev);
    (cell, cb)
}

/// Read the persisted v8 transcript rows (`transcript.jsonl`, validated
/// against `recipe.json`'s `last_seq`; ADR-0163).
fn session_transcript(
    recipe_path: &Path,
) -> Vec<toptopduck_lib::persistence::transcript::TranscriptLine> {
    toptopduck_lib::persistence::read_session(recipe_path)
        .expect("read persisted session")
        .transcript
}

#[test]
fn resume_restores_working_set_history_and_active() {
    // AC: the working set (sources + result reference names + display names),
    // the full history are equal before close and
    // after resume. This is the tracer bullet's central end-to-end seam.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let session = build_session(&recipe_path);

    let before_sources: Vec<(String, String)> = session
        .list()
        .iter()
        .map(|d| (d.reference_name.clone(), d.display_name.clone()))
        .collect();
    let before_active = session.active().map(|d| d.reference_name.clone()).unwrap();
    let before_history: Vec<String> = session
        .conversation()
        .iter()
        .map(|e| match e {
            ThreadEntry::Turn(t) => t.question.clone(),
            ThreadEntry::Source(ev) => format!("<{}>", ev.reference_name),
            ThreadEntry::SharedAttach(ev) => format!("{{share {}}}", ev.reference_name),
            ThreadEntry::Discard(ev) => format!("{{discard {}}}", ev.reference_name),
        })
        .collect();
    let before_result_count = session
        .list()
        .iter()
        .filter(|d| d.reference_name.starts_with("result_"))
        .count();

    drop(session);

    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");

    let after_sources: Vec<(String, String)> = resumed
        .list()
        .iter()
        .map(|d| (d.reference_name.clone(), d.display_name.clone()))
        .collect();
    assert_eq!(
        after_sources, before_sources,
        "working set (reference + display names) restored"
    );
    assert_eq!(
        resumed.active().map(|d| d.reference_name.clone()).unwrap(),
        before_active
    );
    let after_history: Vec<String> = resumed
        .conversation()
        .iter()
        .map(|e| match e {
            ThreadEntry::Turn(t) => t.question.clone(),
            ThreadEntry::Source(ev) => format!("<{}>", ev.reference_name),
            ThreadEntry::SharedAttach(ev) => format!("{{share {}}}", ev.reference_name),
            ThreadEntry::Discard(ev) => format!("{{discard {}}}", ev.reference_name),
        })
        .collect();
    assert_eq!(
        after_history, before_history,
        "full timeline restored verbatim"
    );
    let after_result_count = resumed
        .list()
        .iter()
        .filter(|d| d.reference_name.starts_with("result_"))
        .count();
    assert_eq!(after_result_count, before_result_count);
    assert_eq!(
        after_result_count, 2,
        "two productive turns re-materialized"
    );

    // AC: charts render as TABLES after resume (ADR-0036 -- viz is not
    // persisted). The recipe carries no viz field, and resume_history hard-
    // codes viz=None on every Materialized turn, so a reopened chart comes
    // back as a table the user can re-request a chart on (ADR-0033). Pins the
    // invariant so a future change that accidentally persists/restores viz
    // fails here.
    let viz_persisted = resumed
        .conversation()
        .iter()
        .filter_map(|e| match e {
            ThreadEntry::Turn(t) => match &t.outcome {
                TurnOutcome::Materialized { viz, .. } => Some(viz.is_some()),
                _ => None,
            },
            _ => None,
        })
        .any(|has_viz| has_viz);
    assert!(
        !viz_persisted,
        "viz must not survive resume (ADR-0036); reopened charts render as tables"
    );
}

/// ADR-0148: a partially-confirmed workbook's snapshot-hit resume restores
/// exactly the checked sheets -- unchecked sheets have no snapshot and no
/// recipe entry, so neither resume leg can resurrect them.
#[test]
fn resume_after_a_partial_excel_confirmation_restores_only_the_checked_sheets() {
    // ADR-0148 AC: a partially-confirmed workbook leaves the unchecked sheets
    // entirely outside the working set -- no snapshot, no recipe entry -- so
    // the snapshot-hit resume leg (the normal path, zero source re-read)
    // restores exactly the checked sheet and cannot resurrect the unticked
    // one.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let xlsx = dir.path().join("two.xlsx");
    let mut wb = Workbook::new();
    let people = wb.add_worksheet();
    people.set_name("people").expect("name");
    people.write_string(0, 0, "id").unwrap();
    people.write_number(1, 0, 1.0).unwrap();
    let orders = wb.add_worksheet();
    orders.set_name("orders").expect("name");
    orders.write_string(0, 0, "sku").unwrap();
    orders.write_number(1, 0, 7.0).unwrap();
    wb.save(&xlsx).expect("save xlsx fixture");

    // Bind FIRST so the confirmed sheet's snapshot lands in the tree's
    // snapshots/ dir (ADR-0136 D1) -- the probe validates tree snapshots, and
    // an unbound session's snapshots live in the temp dir. The explicit
    // persist stamps the companion watermark (no turn runs in this session to
    // trigger the per-turn write).
    let mut session = Session::new().expect("session");
    session
        .bind_recipe(recipe_path.to_path_buf(), "分析 B".into())
        .expect("bind");
    let guidance = match session.ingest(&xlsx) {
        LoadOutcome::NeedsGuidance(g) => g,
        other => panic!("expected NeedsGuidance, got {other:?}"),
    };
    // The user confirms only "people"; "orders" stays unticked.
    let checked: Vec<SheetGuidance> = guidance
        .sheets
        .iter()
        .filter(|s| s.name == "people")
        .map(|s| SheetGuidance {
            name: s.name.clone(),
            rectify: SheetRectify {
                header_row: 1,
                skip_rows: vec![],
            },
        })
        .collect();
    match session.ingest_guided(&xlsx, &checked) {
        LoadOutcome::Loaded(d) => assert_eq!(d.reference_name, "people"),
        other => panic!("expected guided load, got {other:?}"),
    }
    session.persist_if_bound();
    drop(session);

    let resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    let names: Vec<String> = resumed
        .list()
        .iter()
        .map(|d| d.reference_name.clone())
        .collect();
    assert_eq!(names, vec!["people".to_string()]);
    assert!(resumed.get("orders").is_none());
}

/// ADR-0102 (issue #589): the recipe-header `last_runtime` is stamped by
/// every executed turn (the built-in loop records `built_in`), restored into
/// the resumed Session's recipe-header facts, and the post-resume rewrite
/// keeps it -- the persisted value survives even when the command layer would
/// degrade the resumed runtime choice (an undetected adapter), so a
/// re-detected CLI is honored by the next resume.
#[test]
fn resume_restores_the_header_last_runtime_and_the_rewrite_keeps_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let session = build_session(&recipe_path);
    drop(session);

    // AC1: every executed turn stamped the header (the built-in loop records
    // `built_in`). Rewrite the stamp to an external id so the RESTORE half is
    // pinned on a value the built-in loop could never produce on its own.
    let disk = fs::read_to_string(&recipe_path).expect("read recipe");
    let mut v: serde_json::Value = serde_json::from_str(&disk).expect("recipe json");
    assert_eq!(
        v["last_runtime"],
        json!({"kind": "built_in"}),
        "the executed turns stamped last_runtime"
    );
    v["last_runtime"] = json!({"kind": "external", "data": "antigravity-cli"});
    fs::write(
        &recipe_path,
        serde_json::to_string_pretty(&v).expect("serialize"),
    )
    .expect("write recipe");

    let resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    assert_eq!(
        resumed.runtime_facts().last_runtime,
        Some(toptopduck_lib::persistence::recipe::LastRuntime::External(
            "antigravity-cli".into()
        )),
        "the resumed Session restores the header's last_runtime"
    );

    // The post-resume rewrite (resume phase 5) rebuilt the file from the
    // restored facts, so the persisted value is still there for the next
    // resume -- the degrade never destroys it.
    drop(resumed);
    let disk = fs::read_to_string(&recipe_path).expect("read recipe");
    let v: serde_json::Value = serde_json::from_str(&disk).expect("recipe json");
    assert_eq!(
        v["last_runtime"],
        json!({"kind": "external", "data": "antigravity-cli"}),
        "the post-resume rewrite preserves the persisted value"
    );
}

#[test]
fn resume_restores_the_header_workspace_binding() {
    // ADR-0137 (issue #1381): the workspace binding rides the recipe header
    // and restores verbatim on resume -- immutable for the session's life.
    // The pre-#1381 half (AC4): a header without the field resumes as None
    // with everything else unchanged.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let session = build_session(&recipe_path);
    drop(session);

    // Half 1: a header carrying the field restores the binding, and the
    // post-resume rewrite keeps it for the next resume.
    let disk = fs::read_to_string(&recipe_path).expect("read recipe");
    let mut v: serde_json::Value = serde_json::from_str(&disk).expect("recipe json");
    assert!(
        v.get("workspace").is_none(),
        "a session that never reached a disk-need moment persists no workspace"
    );
    let bound = dir.path().join("user-project");
    fs::create_dir(&bound).expect("seed workspace");
    v["workspace"] = json!(bound.to_string_lossy());
    fs::write(
        &recipe_path,
        serde_json::to_string_pretty(&v).expect("serialize"),
    )
    .expect("write recipe");

    let resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    assert_eq!(
        resumed.workspace(),
        Some(bound.as_path()),
        "the resumed Session restores the header's workspace binding"
    );
    drop(resumed);
    let disk = fs::read_to_string(&recipe_path).expect("read recipe");
    let v: serde_json::Value = serde_json::from_str(&disk).expect("recipe json");
    assert_eq!(
        v["workspace"],
        json!(bound.to_string_lossy().to_string()),
        "the post-resume rewrite preserves the persisted binding"
    );

    // Half 2 (AC4): a pre-#1381 recipe (no workspace key) resumes as None.
    let mut v: serde_json::Value = serde_json::from_str(&disk).expect("recipe json");
    v.as_object_mut()
        .expect("recipe object")
        .remove("workspace");
    fs::write(
        &recipe_path,
        serde_json::to_string_pretty(&v).expect("serialize"),
    )
    .expect("write recipe");
    let legacy =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    assert_eq!(legacy.workspace(), None, "a pre-#1381 recipe reads as None");
}

#[test]
fn resume_restores_invocation_semantics_state() {
    // ADR-0119 (issue #983): the v7 open path restores the discovery
    // snapshot from the header (explicit, never re-folded) and re-folds the
    // invoked set from the turn invocation records; each turn's records
    // round-trip verbatim so the window replays their bodies ahead of the
    // questions on the next ask.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("invoked.json");
    let v7 = json!({
        "format_version": 7,
        "session_name": "invoked",
        "sources": [],
        "history": [{
            "entry": "Turn",
            "data": {
                "question": "q",
                "outcome": {
                    "kind": "Textual",
                    "data": {"text_kind": "Agent", "body": "a", "assumption": null},
                },
                "invocations": [
                    {"name": "sql-coach", "body": "Coach the SQL.\n", "actor": "User", "content_hash": "h1"},
                    {"name": "pdf-tools", "body": "Extract first.\n", "actor": "Agent", "content_hash": "h2"},
                ],
            },
        }],
        "active": null,
        "discovery_snapshot": ["sql-coach", "pdf-tools"],
    });
    fs::write(&recipe_path, serde_json::to_string(&v7).unwrap()).unwrap();

    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");

    // The snapshot restores from the header, exactly as persisted.
    assert_eq!(
        resumed.discovery_snapshot(),
        vec!["sql-coach".to_string(), "pdf-tools".to_string()],
        "the discovery snapshot restores from the recipe header",
    );
    // The invoked set re-folds from the turn records -- monotonic, in
    // first-invocation order.
    assert_eq!(
        resumed.invoked_skills(),
        vec!["sql-coach".to_string(), "pdf-tools".to_string()],
        "the invoked set re-folds from the turn invocation records",
    );
    // The turn's records round-trip verbatim -- both actors, bodies + hashes
    // pinned, ready for the window's ahead-of-question replay.
    match resumed.conversation().last() {
        Some(ThreadEntry::Turn(record)) => {
            assert_eq!(record.invocations.len(), 2);
            assert_eq!(record.invocations[0].id, "sql-coach");
            assert_eq!(record.invocations[0].body, "Coach the SQL.\n");
            assert_eq!(record.invocations[0].actor, SkillLifecycleActor::User);
            assert_eq!(record.invocations[0].content_hash, "h1");
            assert_eq!(record.invocations[1].id, "pdf-tools");
            assert_eq!(record.invocations[1].actor, SkillLifecycleActor::Agent);
        }
        other => panic!("expected a turn entry, got {other:?}"),
    }
}

#[test]
fn open_recipe_accepts_a_v7_file_without_the_header_snapshot_key() {
    // E (#987): a v7 file hand-written without the `discovery_snapshot`
    // header key relies on the field's serde default -- every fixture so
    // far writes the key explicitly, so the default path (empty snapshot,
    // resume still succeeds, the invoked fold still re-folds) went
    // unexercised.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("no-header-key.json");
    let v7 = json!({
        "format_version": 7,
        "session_name": "no-header-key",
        "sources": [],
        "history": [{
            "entry": "Turn",
            "data": {
                "question": "q",
                "outcome": {
                    "kind": "Textual",
                    "data": {"text_kind": "Agent", "body": "a", "assumption": null},
                },
                "invocations": [
                    {"name": "sql-coach", "body": "Coach the SQL.\n", "actor": "User", "content_hash": "h1"},
                ],
            },
        }],
        "active": null,
    });
    fs::write(&recipe_path, serde_json::to_string(&v7).unwrap()).unwrap();

    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb)
        .expect("the missing header key degrades to the empty snapshot, not a load failure");

    assert!(
        resumed.discovery_snapshot().is_empty(),
        "the absent key deserializes as the empty-snapshot default",
    );
    assert_eq!(
        resumed.invoked_skills(),
        vec!["sql-coach".to_string()],
        "the invoked fold still re-folds from the turn records",
    );
}

#[test]
fn a_resumed_session_writes_the_header_snapshot_back_into_the_file() {
    // I2 (#987 review): the persister-held snapshot copy must survive a
    // resume-then-reopen round-trip. The resume persist rewrites the file
    // through the persister's copy; if Session::set_discovery_snapshot ever
    // stops feeding it, a session with a non-empty header would rewrite it
    // as empty (skip_serializing_if drops the key entirely) and the reopen
    // below would see the empty-snapshot default.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("snapshot-roundtrip.json");
    let v7 = json!({
        "format_version": 7,
        "session_name": "snapshot-roundtrip",
        "sources": [],
        "history": [{
            "entry": "Turn",
            "data": {
                "question": "q",
                "outcome": {
                    "kind": "Textual",
                    "data": {"text_kind": "Agent", "body": "a", "assumption": null},
                },
                "invocations": [
                    {"name": "sql-coach", "body": "Coach the SQL.\n", "actor": "User", "content_hash": "h1"},
                ],
            },
        }],
        "active": null,
        "discovery_snapshot": ["sql-coach", "pdf-tools"],
    });
    fs::write(&recipe_path, serde_json::to_string(&v7).unwrap()).unwrap();

    let (_events, cb) = collect_events();
    let resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("first resume");
    assert_eq!(
        resumed.discovery_snapshot().len(),
        2,
        "the first resume restores the header snapshot",
    );
    drop(resumed);

    let (_events, cb) = collect_events();
    let reopened = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("reopen");
    assert_eq!(
        reopened.discovery_snapshot(),
        vec!["sql-coach".to_string(), "pdf-tools".to_string()],
        "the reopen reads back the snapshot the first resume's persist wrote",
    );
}

#[test]
fn open_recipe_migrates_a_v6_file_to_v7_invocation_semantics() {
    // ADR-0119 Decision 6 (issue #983): the v6 -> v7 breakpoint rides the
    // registered migration chain -- a pre-v7 file OPENS (the chain's
    // any-historical-file-opens property), its skill events pass through,
    // the Mount/Unmount fold materializes as the discovery snapshot, and the
    // activated set retires (no v6 turn carries invocation records, so the
    // invoked fold starts empty).
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("v6.json");
    let v6 = json!({
        "format_version": 6,
        "session_name": "coexistence era",
        "sources": [],
        "history": [
            { "entry": "Skill", "data": { "kind": "Mount", "name": "sql-coach" } },
            { "entry": "Skill", "data": { "kind": "Mount", "name": "pdf-tools" } },
            { "entry": "Skill", "data": { "kind": "Activate", "name": "sql-coach", "actor": "Agent" } },
            { "entry": "Skill", "data": { "kind": "Unmount", "name": "pdf-tools" } },
        ],
        "active": null,
    });
    fs::write(&recipe_path, serde_json::to_string(&v6).unwrap()).unwrap();

    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");

    // The mount fold materialized as the snapshot (pdf-tools unmounted out).
    assert_eq!(
        resumed.discovery_snapshot(),
        vec!["sql-coach".to_string()],
        "the v6 mount fold materialized as the v7 discovery snapshot",
    );
    // The activated set retired silently -- the bodies never entered
    // persisted history, and the invoked fold starts empty.
    assert!(
        resumed.invoked_skills().is_empty(),
        "no pre-v7 turn carries invocation records",
    );
    // ADR-0163 D6: the legacy Skill rows are dead data (no writer, no
    // render, no fold) -- the v7->v8 split drops them; the snapshot above is
    // the surviving derived fact.
    assert!(
        resumed.conversation().is_empty(),
        "legacy Skill rows dropped by the v7->v8 split, leaving no conversation entries (ADR-0163 D6)",
    );
}

#[test]
fn a_v6_skill_entry_without_data_fails_to_open() {
    // H (#989): the v6->v7 fold deliberately SKIPS a data-less entry (any
    // kind), and that skip is only safe because the downstream `history`
    // deserialization REJECTS the same entry (the adjacent `entry`/`data`
    // envelope requires the `data` content -- a `{"entry":"Skill"}` with no
    // `data` fails the envelope before the event shape is ever consulted;
    // the event shape's required fields backstop the `data: {}` case) --
    // the file never opens, so the skip can never become a silent loss (a
    // skill vanishing from the mount fold while the file opens clean).
    // This pin holds that backstop: a future serde shape change (a tag /
    // representation switch that makes the content optional) that would
    // let the entry open must go red HERE first, not in the field. The
    // error-class assertion below also holds WHICH layer refuses: the
    // envelope deserialization (LoadError::Parse), never a fold-side
    // hard error (LoadError::Migration).
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("v6-no-data.json");
    let v6 = json!({
        "format_version": 6,
        "session_name": "corrupt era",
        "sources": [],
        "history": [
            { "entry": "Skill", "data": { "kind": "Mount", "name": "sql-coach" } },
            { "entry": "Skill" },
        ],
        "active": null,
    });
    fs::write(&recipe_path, serde_json::to_string(&v6).unwrap()).unwrap();

    let (_events, cb) = collect_events();
    let err = match resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb) {
        Ok(_) => panic!("a Skill entry without `data` must not open"),
        Err(err) => err,
    };
    // ADR-0163 D5: the v7->v8 split (migration layer) requires each legacy
    // history entry's `data` payload; a data-less entry is corruption and
    // refuses the open as a typed Migration error (never a silent drop).
    assert!(
        matches!(err, ResumeError::Load(LoadError::Migration(_))),
        "a data-less legacy entry refuses at the migration layer: {err:?}"
    );
}

#[test]
fn recipe_file_carries_no_secrets_or_materialized_data() {
    // AC: the recipe.json is a recipe text; assert it carries no API key, no
    // materialized result columns / sample / row-count, and no viz spec
    // (ADR-0036 contents boundary + secrets-never).
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let session = build_session(&recipe_path);
    drop(session);

    let text = fs::read_to_string(&recipe_path).expect("read recipe.json");
    assert!(!text.contains("api_key"), "no api_key field");
    assert!(!text.contains("sk-"), "no key-like token");
    assert!(!text.contains("columns"), "no materialized columns");
    assert!(!text.contains("sample"), "no materialized sample");
    assert!(!text.contains("row_count"), "no materialized row_count");
    assert!(!text.contains("viz"), "no viz spec (ADR-0036)");
    assert!(text.contains("format_version"), "format_version present");
    assert!(
        text.contains("people"),
        "verbatim SQL naming the source is in the recipe"
    );
}

#[test]
fn resume_round_trips_the_real_multi_call_trace_and_builtin_provenance() {
    // AC (issue #319, ADR-0078/0081): a multi-call turn persists the loop's
    // REAL trace (explore + materialize, in call order) + BuiltIn runtime
    // provenance, and BOTH survive the restart boundary -- the resumed
    // session harvests them from the recipe and re-persists them verbatim,
    // never re-synthesizing a single-call trace.
    use toptopduck_lib::persistence::read_session;
    use toptopduck_lib::persistence::recipe::{RecipeOutcome, RecipeTurn, RuntimeKind};
    use toptopduck_lib::persistence::transcript::{TranscriptEntry, TranscriptLine};

    fn materialized_turn(transcript: &[TranscriptLine]) -> &RecipeTurn {
        transcript
            .iter()
            .find_map(|line| match &line.entry {
                TranscriptEntry::Turn(t)
                    if matches!(t.outcome, RecipeOutcome::Materialized { .. }) =>
                {
                    Some(t)
                }
                _ => None,
            })
            .expect("a Materialized turn in the transcript")
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let provider = FakeProvider::new().scripted_tool_turn_seq(
        "多少人",
        vec![
            Ok(explore("SELECT name FROM \"people\".data")),
            Ok(materialize("SELECT COUNT(*) AS n FROM \"people\".data")),
            Ok(answer("3 人")),
        ],
    );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &fixture("people.csv"));
    let _ = session.ask("多少人");
    session
        .bind_recipe(recipe_path.to_path_buf(), "分析 A".into())
        .expect("bind");
    drop(session);

    // The transcript.jsonl carries the real two-call trace + builtin provenance.
    let persisted = read_session(&recipe_path).expect("read persisted");
    let turn = materialized_turn(&persisted.transcript);
    assert_eq!(
        turn.trace.len(),
        2,
        "the real multi-call trace, not a synthetic single call"
    );
    assert_eq!(
        turn.trace[0].calls[0].name, "explore",
        "call order preserved"
    );
    assert_eq!(turn.trace[1].calls[0].name, "materialize");
    assert_eq!(
        turn.trace[1].calls[0].summary, "SELECT COUNT(*) AS n FROM \"people\".data",
        "summary is the verbatim SQL"
    );
    assert!(turn
        .trace
        .iter()
        .flat_map(|r| r.calls.iter())
        .all(|e| e.success));
    assert!(
        turn.trace
            .iter()
            .flat_map(|r| r.calls.iter())
            .all(|e| e.result_excerpt.is_empty()),
        "success payloads are data-bearing (columns/row_count) -- the recipe.json \
         carries no materialized data (ADR-0036), so success excerpts stay empty"
    );
    assert_eq!(
        turn.provenance.runtime,
        Some(RuntimeKind::BuiltIn),
        "a live turn records the built-in runtime"
    );
    assert!(turn.provenance.skills.is_empty(), "skill tracking unwired");
    // #847: the loop's terminal text ("3 人") persists as the turn's `body`
    // -- the prose answer, not a side note.
    match &turn.outcome {
        RecipeOutcome::Materialized {
            body, assumption, ..
        } => {
            assert_eq!(body.as_deref(), Some("3 人"), "terminal text rides body");
            assert_eq!(
                assumption.as_deref(),
                None,
                "the side-note slot stays empty"
            );
        }
        other => panic!("expected Materialized, got {other:?}"),
    }
    // ADR-0103 (issue #608): a live-recorded turn carries both timestamps
    // (stamped at submit / settle), in order.
    let asked_at = turn.asked_at.expect("asked_at stamped at submit");
    let settled_at = turn.settled_at.expect("settled_at stamped at record time");
    assert!(
        asked_at <= settled_at,
        "the ask precedes (or ties) the settle: {asked_at} vs {settled_at}"
    );
    let before = (
        turn.trace.clone(),
        turn.provenance.clone(),
        turn.asked_at,
        turn.settled_at,
    );

    // Resume re-persists the harvested audit verbatim (phase 5's post-resume
    // write reads the session's per-turn audit, seeded from this very recipe).
    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");
    let repersisted = read_session(&recipe_path).expect("read re-persisted");
    let turn = materialized_turn(&repersisted.transcript);
    assert_eq!(
        (
            turn.trace.clone(),
            turn.provenance.clone(),
            turn.asked_at,
            turn.settled_at
        ),
        before,
        "trace + provenance + timestamps round-trip the restart boundary unchanged"
    );
    // The IPC-visible record carries the same timestamps -- resume seeds
    // the TurnRecord's asked_at/settled_at from the recipe turn.
    let conversation = resumed.conversation();
    let resumed_record = conversation
        .iter()
        .find_map(|e| match e {
            ThreadEntry::Turn(t) if !t.trace.is_empty() => Some(t),
            _ => None,
        })
        .expect("the resumed thread carries the traced turn");
    assert_eq!(
        (resumed_record.asked_at, resumed_record.settled_at),
        (Some(asked_at), Some(settled_at)),
        "the resumed TurnRecord keeps the recorded timestamps"
    );
    // #847: the terminal text survives the restart boundary on the
    // IPC-visible record too (rebuild_timeline restores it verbatim).
    match &resumed_record.outcome {
        toptopduck_lib::model::TurnOutcome::Materialized { body, .. } => {
            assert_eq!(body.as_deref(), Some("3 人"));
        }
        other => panic!("expected Materialized, got {other:?}"),
    }
    drop(resumed);
}

#[test]
fn v6_recipe_without_body_key_reads_back_with_assumption_intact() {
    // #847 (AC: legacy files stay readable): a pre-#847 file carries its
    // terminal text in `assumption` and has NO `body` key. A hand-written v7
    // single-file recipe reproduces that shape; migration + split restores
    // body=None and the legacy assumption verbatim in the transcript turn
    // (ADR-0163 D5).
    use toptopduck_lib::persistence::read_session;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let legacy = serde_json::json!({
        "format_version": 7,
        "session_name": "旧档",
        "sources": [],
        "history": [{
            "entry": "Turn",
            "data": {
                "question": "q",
                "outcome": {
                    "kind": "Materialized",
                    "data": {
                        "promotions": [{
                            "reference_name": "result_1",
                            "display_name": "result_1",
                            "sql": "SELECT 1"
                        }],
                        "assumption": "旧的终止文本存放在旁注槽"
                    }
                }
            }
        }]
    });
    let text = serde_json::to_string(&legacy).expect("serialize");
    assert!(
        !text.contains("\"body\""),
        "a None body leaves no key: {text}"
    );
    fs::write(&recipe_path, text).expect("write legacy v7");

    let loaded = read_session(&recipe_path).expect("legacy shape migrates and parses");
    let toptopduck_lib::persistence::transcript::TranscriptEntry::Turn(t) =
        &loaded.transcript[0].entry
    else {
        panic!("expected Turn row");
    };
    match &t.outcome {
        toptopduck_lib::persistence::recipe::RecipeOutcome::Materialized {
            body,
            assumption,
            ..
        } => {
            assert_eq!(body.as_deref(), None, "the absent key deserializes as None");
            assert_eq!(
                assumption.as_deref(),
                Some("旧的终止文本存放在旁注槽"),
                "the legacy side-note text survives verbatim"
            );
        }
        other => panic!("expected Materialized, got {other:?}"),
    }
    // The promotion chain moved into recipe.turns keyed by the turn's seq.
    assert_eq!(loaded.recipe.last_seq, 1);
    assert_eq!(loaded.recipe.turns[0].turn_seq, 1);
    assert_eq!(
        loaded.recipe.turns[0].promotions[0].reference_name,
        "result_1"
    );
}

#[test]
fn resume_does_not_replay_no_result_turns() {
    // AC: no-result turns (refuse / clarify / failed / cancelled) are
    // statically rendered on resume; the disambiguation choice is NOT
    // re-asked (ADR-0034). Concretely: the refuse body reappears verbatim in
    // the post-resume history, produced without any provider reply.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let session = build_session(&recipe_path);
    drop(session);

    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");

    // The refuse turn's body must be present verbatim in the restored thread.
    let refuse_present = resumed.conversation().iter().any(|e| match e {
        ThreadEntry::Turn(t) => {
            matches!(&t.outcome, TurnOutcome::Textual { body, .. } if body.contains("不做预测"))
        }
        _ => false,
    });
    assert!(
        refuse_present,
        "refuse turn statically rendered after resume"
    );
}

#[test]
fn resume_emits_visible_progress_events() {
    // AC: resume shows visible progress (ADR-0034). The events fire per source
    // verification and per replayed productive turn -- here: 1 source + 2
    // productive turns = 3 events, in source-then-replay order.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let session = build_session(&recipe_path);
    drop(session);

    let (events, cb) = collect_events();
    let _resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");
    let events = events.borrow();

    let source_count = events
        .iter()
        .filter(|e| matches!(e, ResumeEvent::Source { .. }))
        .count();
    let replay_count = events
        .iter()
        .filter(|e| matches!(e, ResumeEvent::Replay { .. }))
        .count();
    assert_eq!(source_count, 1, "one source verified");
    assert_eq!(replay_count, 2, "two productive turns replayed");
    // Order: every source event precedes every replay event.
    let first_replay_idx = events
        .iter()
        .position(|e| matches!(e, ResumeEvent::Replay { .. }))
        .unwrap();
    let last_source_idx = events
        .iter()
        .rposition(|e| matches!(e, ResumeEvent::Source { .. }))
        .unwrap();
    assert!(
        last_source_idx < first_replay_idx,
        "all sources verified before replay starts"
    );
    // Replay events advance index 1 -> 2 (1-based) in order.
    let replay_idxs: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            ResumeEvent::Replay { index, .. } => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(replay_idxs, vec![1, 2]);
}

#[test]
fn session_rename_persists_and_survives_resume() {
    // Issue #81 ADR-0060: renaming the session sets the recipe header name and
    // rewrites the bound recipe.json; after a restart the resumed session carries the
    // new name. The bound path is untouched (sidebar addressing stays stable),
    // and a blank name is rejected.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let mut session = build_session(&recipe_path);
    assert_eq!(session.session_name(), Some("分析 A"));

    // Blank / whitespace-only is rejected; the in-memory name is unchanged.
    assert!(session.rename("   ").is_err());
    assert_eq!(session.session_name(), Some("分析 A"));

    // A real rename trims, lands in memory, and rewrites the bound recipe.json header.
    assert_eq!(session.rename("  季报分析  ").unwrap(), "季报分析");
    assert_eq!(session.session_name(), Some("季报分析"));
    drop(session);

    // The rename survived the restart boundary: resume reads the new header.
    let resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    assert_eq!(resumed.session_name(), Some("季报分析"));
}

#[test]
fn rename_survives_resume_and_references_still_resolve() {
    // AC: renaming a dataset before close -> save -> resume -> all references
    // (SQL FROM / recipe chain) still resolve to the same
    // dataset (ADR-0037: reference name is stable, display name is renamable).
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let csv = fixture("people.csv");
    let provider = FakeProvider::new().scripted_tool_turn_seq(
        "多少人",
        productive("SELECT COUNT(*) AS n FROM \"people\".data"),
    );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &csv);
    let _ = session.ask("多少人");
    // Rename the SOURCE's display label (ADR-0037). The reference name
    // "people" is unchanged, so every SQL FROM / recipe chain reference
    // stays valid.
    session
        .rename_display("people", "员工表")
        .expect("rename source");
    // Rename result_1's display label too -- its reference name is stable.
    session
        .rename_display("result_1", "总人数")
        .expect("rename result");
    session
        .bind_recipe(recipe_path.clone(), "重命名分析".into())
        .expect("bind");
    drop(session);

    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");

    // Display labels survived resume.
    let people = resumed.get("people").expect("people present");
    assert_eq!(
        people.display_name, "员工表",
        "source display label restored"
    );
    assert_eq!(people.reference_name, "people", "reference name stable");
    let result_1 = resumed.get("result_1").expect("result_1 present");
    assert_eq!(
        result_1.display_name, "总人数",
        "result display label restored"
    );
    assert_eq!(
        result_1.reference_name, "result_1",
        "result reference name stable"
    );

    // The reference name still resolves for reads -- the same path a SQL FROM
    // takes (working_set.sql_from).
    let page = resumed
        .read_rows("people", 0, 1)
        .expect("read people by reference name");
    assert!(page.total > 0, "reference name resolves to the data");
}

#[test]
fn resume_refuses_a_relative_path_that_escapes_the_session_dir() {
    // Review H1 (path traversal): a hand-edited or externally-sourced recipe.json
    // whose relative_path escapes the recipe.json's directory would otherwise let a
    // malicious recipe pull arbitrary files (`~/.ssh/id_rsa`, `/etc/passwd`,
    // ...) into the DuckDB snapshot and from there into LLM samples / column
    // names. resolve_source_path MUST refuse such a path at the resume
    // boundary -- never silently canonicalize back to a file outside the dir.
    use toptopduck_lib::persistence::{save_atomic, Recipe, SourceRef};
    use toptopduck_lib::RectifyProvenance;
    use toptopduck_lib::ResumeError;

    let dir = tempfile::tempdir().expect("tempdir");
    // Put the recipe.json in a sub-dir so "../evil.csv" cleanly escapes it.
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).expect("mkdir");
    let recipe_path = sub.join("recipe.json");
    // Plant a sibling file in the recipe.json dir's PARENT -- canonicalize resolves
    // it to the parent, which does NOT start with the recipe.json dir.
    let outside = dir.path().join("evil.csv");
    fs::write(&outside, b"col\nval\n").expect("write");

    // Review H7 (issue #55): construct via Recipe::build -- format_version is
    // private, so struct-literal construction is impossible outside the recipe
    // module. no current-source field keeps it structurally valid for build().
    let malicious = Recipe::build(
        "evil".into(),
        vec![SourceRef {
            reference_name: "evil".into(),
            display_name: "evil".into(),
            source_path: outside.to_string_lossy().to_string(),
            relative_path: Some("../evil.csv".into()),
            rectify: RectifyProvenance::NotApplicable,
            fingerprint: "any".into(),
            reader: None,
            source_kind: SourceKind::File,
        }],
        vec![],
    )
    .expect("build malicious recipe");
    save_atomic(&recipe_path, &malicious).expect("save");

    let outcome = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {});
    match outcome {
        Err(ResumeError::SourceMissing { detail, .. }) => {
            assert!(
                detail.contains("路径遍历"),
                "expected traversal refusal, got: {detail}"
            );
        }
        Err(other) => panic!("expected SourceMissing, got: {other}"),
        Ok(_) => panic!("expected error, but resume succeeded"),
    }
}

#[test]
fn resume_is_cancellable_mid_replay() {
    // Review H3 (ADR-0021 cancel surface): without an is_requested() poll in
    // the resume loops, a user click of 停止 during resume would only get the
    // engine interrupt on the CURRENT SQL, surface as a `Replay` failure, and
    // look indistinguishable from data corruption. The poll must route a
    // mid-resume cancel to `ResumeError::Cancelled` (a clean signal).
    use toptopduck_lib::ResumeError;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("recipe.json");
    let session = build_session(&recipe_path);
    drop(session);

    let cancel = Arc::new(CancelToken::new());
    let cancel_for_cb = Arc::clone(&cancel);
    // Fire cancel on the FIRST Source event. resume_sources checks
    // is_requested() at the top of each iteration (after on_progress fires),
    // so with a single source the cancel lands cleanly at the first iteration
    // of Resumer::replay -- before any SQL runs.
    let mut fired = false;
    let outcome = Session::open_recipe(
        &recipe_path,
        cancel,
        Box::new(UnwiredProvider),
        Default::default(),
        move |_ev| {
            if !fired {
                fired = true;
                cancel_for_cb.request();
            }
        },
        |_| SourceResolution::Abort,
    );
    match outcome {
        Err(ResumeError::Cancelled) => {}
        Err(other) => panic!("expected Cancelled, got: {other}"),
        Ok(_) => panic!("expected error, but resume succeeded"),
    }
}

// --- Issue #49: honest degrade (ADR-0035) -------------------------------------
//
// Re-link / drift / replay-break. Each test injects a
// source perturbation between close and resume, then asserts the engine's
// honest behavior through the interactive callbacks. All use UnwiredProvider
// (AC7: the degradation path never calls a cloud LLM -- resume re-executes
// stored SQL + asks the caller, not a model, for every decision).

/// Build a single-source session bound to `recipe_path` with the source at
/// `source_path` (a copy the test can move/modify between close and resume).
/// The source file's stem MUST be `people` so the derived reference name is
/// `people` (the scripted SQL names `"people".data`).
fn build_single_source_session(recipe_path: &Path, source_path: &Path) -> Session {
    let provider = FakeProvider::new().scripted_tool_turn_seq(
        "多少人",
        productive("SELECT COUNT(*) AS n FROM \"people\".data"),
    );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, source_path);
    let _ = session.ask("多少人");
    session
        .bind_recipe(recipe_path.to_path_buf(), "t".into())
        .expect("bind");
    session
}

/// Copy `people.csv` into `dir` as `people.csv` and return its path.
fn plant_people(dir: &Path) -> PathBuf {
    let p = dir.join("people.csv");
    fs::copy(fixture("people.csv"), &p).expect("copy people.csv");
    p
}

#[test]
fn resume_relinks_a_missing_source_and_updates_recipe_path() {
    // AC1: source moved away -> Missing -> user re-links to the new path ->
    // fingerprint matches -> recipe updates ONLY the path (fingerprint +
    // rectify unchanged -- same content) -> replay succeeds.
    use toptopduck_lib::persistence::read_recipe;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let original = plant_people(dir.path());
    let session = build_single_source_session(&recipe_path, &original);
    let people_fp = session.get("people").expect("people").fingerprint.clone();
    drop(session);

    // Move the source file (simulating the user relocating it).
    let moved = dir.path().join("moved-people.csv");
    fs::rename(&original, &moved).expect("move");

    let moved_for_cb = moved.clone();
    let issues = Rc::new(RefCell::new(Vec::<SourceIssue>::new()));
    let issues_for_cb = Rc::clone(&issues);
    let resumed = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        move |issue| {
            issues_for_cb.borrow_mut().push(issue.clone());
            match issue {
                SourceIssue::Missing { reference_name, .. } => {
                    assert_eq!(reference_name, "people");
                    SourceResolution::Relink(moved_for_cb.clone())
                }
                SourceIssue::Drift { .. } => panic!("expected Missing, got Drift"),
                SourceIssue::Unreadable { .. } => panic!("expected Missing, got Unreadable"),
            }
        },
    )
    .expect("resume");

    // Exactly one Missing issue fired (re-link matched on the first try).
    let issues = issues.borrow();
    assert_eq!(issues.len(), 1, "Missing fired once (re-link matched)");
    assert!(matches!(issues[0], SourceIssue::Missing { .. }));

    // Source is in the working set with the ORIGINAL fingerprint (same content,
    // only the path moved -- ADR-0035 re-link updates only the path).
    let people = resumed.get("people").expect("people present");
    assert_eq!(people.fingerprint, people_fp, "fingerprint unchanged");
    // Replay succeeded (result_1 re-materialized).
    assert!(resumed.get("result_1").is_some(), "result_1 replayed");

    // The persisted recipe now carries the NEW path (re-link survived a
    // hypothetical re-close). Read it back and check.
    let persisted = read_recipe(&recipe_path).expect("read persisted");
    let src = persisted
        .sources
        .iter()
        .find(|s| s.reference_name == "people")
        .expect("people in recipe");
    assert_eq!(
        src.source_path,
        moved.to_string_lossy(),
        "recipe path updated to the re-linked location"
    );
    assert_eq!(src.fingerprint, people_fp, "recipe fingerprint unchanged");
}

#[test]
fn resume_abort_in_relink_dialog_stops_resume_and_leaves_recipe_untouched() {
    // AC2: user picks Abort in the re-link dialog -> session is NOT entered,
    // and the on-disk recipe is left byte-for-byte untouched ("原状保留").
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let original = plant_people(dir.path());
    let session = build_single_source_session(&recipe_path, &original);
    drop(session);

    let recipe_before = fs::read_to_string(&recipe_path).expect("read recipe.json");

    // Move the source away, then Abort on the Missing issue.
    let moved = dir.path().join("moved.csv");
    fs::rename(&original, &moved).expect("move");
    let outcome = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        |_| SourceResolution::Abort,
    );
    match outcome {
        Err(ResumeError::Aborted) => {}
        Err(other) => panic!("expected Aborted, got: {other}"),
        Ok(_) => panic!("expected Aborted, but resume succeeded"),
    }

    // The on-disk recipe is unchanged -- Abort does not persist partial state.
    let recipe_after = fs::read_to_string(&recipe_path).expect("read recipe.json after");
    assert_eq!(
        recipe_before, recipe_after,
        "recipe untouched after Abort (AC2 原状保留)"
    );
}

#[test]
fn resume_reports_drift_without_silently_replaying() {
    // AC3: source content changed at the same path -> Drift -> the engine
    // NEVER silently replays with the new data. User chooses Rebuild -> source
    // dropped, the chain's turn referencing it renders as Failed (not silent).
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let original = plant_people(dir.path());
    let session = build_single_source_session(&recipe_path, &original);
    drop(session);

    // Replace the content in place (different fingerprint = drift).
    fs::write(&original, "id,name,score\n9,Zoe,1.1\n").expect("write drifted content");

    let drift_seen = Rc::new(RefCell::new(false));
    let drift_for_cb = Rc::clone(&drift_seen);
    let resumed = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        move |issue| match issue {
            SourceIssue::Drift { reference_name, .. } => {
                assert_eq!(reference_name, "people");
                *drift_for_cb.borrow_mut() = true;
                SourceResolution::Rebuild
            }
            SourceIssue::Missing { .. } => panic!("expected Drift, got Missing"),
            SourceIssue::Unreadable { .. } => panic!("expected Drift, got Unreadable"),
        },
        // people was rebuilt, but no other sources remain -> empty
        // working set, no callback (AC5 supplement).
    )
    .expect("resume");

    assert!(
        *drift_seen.borrow(),
        "Drift was reported (no silent replay)"
    );
    // The drifted source was dropped (Rebuild), and result_1's SQL (which
    // names "people") failed on replay -> Failed, not materialized.
    assert!(
        resumed.get("people").is_none(),
        "drifted source dropped after Rebuild"
    );
    assert!(
        resumed.get("result_1").is_none(),
        "result_1 NOT silently materialized from drifted data"
    );
    // The timeline shows result_1 as Failed (ADR-0028 outcome C) -- the
    // honest presentation, not a silent gap.
    let result_1_failed = resumed.conversation().iter().any(|e| match e {
        ThreadEntry::Turn(t) => {
            t.question == "多少人" && matches!(&t.outcome, TurnOutcome::Failed(_))
        }
        _ => false,
    });
    assert!(
        result_1_failed,
        "result_1 rendered as Failed (drift disclosed)"
    );
}

#[test]
fn resume_aborts_on_drift_without_replaying() {
    // AC3 (中止 branch): source content drifted at the same path -> Drift ->
    // user picks Abort -> resume stops, session is NOT entered, recipe is left
    // byte-for-byte untouched. Mirrors AC2's Missing+Abort contract; the
    // Rebuild branch is covered by resume_reports_drift_without_silently_replaying.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let original = plant_people(dir.path());
    let session = build_single_source_session(&recipe_path, &original);
    drop(session);

    let recipe_before = fs::read_to_string(&recipe_path).expect("read recipe.json");

    // Replace the content in place (different fingerprint = drift).
    fs::write(&original, "id,name,score\n9,Zoe,1.1\n").expect("write drifted content");

    let drift_seen = Rc::new(RefCell::new(false));
    let drift_for_cb = Rc::clone(&drift_seen);
    let outcome = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        move |issue| match issue {
            SourceIssue::Drift { reference_name, .. } => {
                assert_eq!(reference_name, "people");
                *drift_for_cb.borrow_mut() = true;
                SourceResolution::Abort
            }
            SourceIssue::Missing { .. } => panic!("expected Drift, got Missing"),
            SourceIssue::Unreadable { .. } => panic!("expected Drift, got Unreadable"),
        },
    );
    match outcome {
        Err(ResumeError::Aborted) => {}
        Err(other) => panic!("expected Aborted, got: {other}"),
        Ok(_) => panic!("expected Aborted, but resume succeeded"),
    }

    assert!(
        *drift_seen.borrow(),
        "Drift was reported before abort (no silent replay)"
    );

    // The on-disk recipe is unchanged -- Abort does not persist partial state.
    let recipe_after = fs::read_to_string(&recipe_path).expect("read recipe.json after");
    assert_eq!(
        recipe_before, recipe_after,
        "recipe untouched after Drift+Abort (AC3 中止原状保留)"
    );
}

#[test]
fn resume_handles_each_source_independently_multi_source() {
    // AC4: a multi-source session where ONE source is missing and the others
    // are intact. The missing source goes through re-link; the intact source
    // verifies normally. Each source is handled independently.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let people_p = plant_people(dir.path());
    let orders_p = dir.path().join("orders.csv");
    fs::copy(fixture("orders.csv"), &orders_p).expect("copy orders.csv");

    let provider = FakeProvider::new()
        .scripted_tool_turn_seq(
            "多少人",
            productive("SELECT COUNT(*) AS n FROM \"people\".data"),
        )
        .scripted_tool_turn_seq(
            "多少单",
            productive("SELECT COUNT(*) AS n FROM \"orders\".data"),
        );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &people_p);
    load_source(&mut session, &orders_p);
    let _ = session.ask("多少人"); // result_1 from people
    let _ = session.ask("多少单"); // result_2 from orders
    session
        .bind_recipe(recipe_path.clone(), "multi".into())
        .expect("bind");
    drop(session);

    // Move ONLY people away; orders stays put.
    let moved_people = dir.path().join("moved-people.csv");
    fs::rename(&people_p, &moved_people).expect("move people");

    let moved_for_cb = moved_people.clone();
    let missing_seen = Rc::new(RefCell::new(0usize));
    let seen_for_cb = Rc::clone(&missing_seen);
    let resumed = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        move |issue| match issue {
            SourceIssue::Missing { reference_name, .. } if reference_name == "people" => {
                *seen_for_cb.borrow_mut() += 1;
                SourceResolution::Relink(moved_for_cb.clone())
            }
            other => panic!("expected Missing for people only, got {other:?}"),
        },
        // orders is intact, so this never fires.
    )
    .expect("resume");

    assert_eq!(
        *missing_seen.borrow(),
        1,
        "people went through re-link exactly once"
    );
    // Both sources ended up in the working set -- people re-linked, orders
    // verified normally without any callback.
    assert!(resumed.get("people").is_some(), "people re-linked");
    assert!(resumed.get("orders").is_some(), "orders verified normally");
    // Both productive turns replayed.
    assert!(resumed.get("result_1").is_some());
    assert!(resumed.get("result_2").is_some());
}

#[test]
fn replay_failure_marks_turn_failed_and_preserves_prior_results() {
    // AC6: replay reaches turn K whose SQL fails -> turn K is rendered as
    // Failed (ADR-0028 outcome C), replay STOPS at K, and the K-1 results
    // already materialized stay in the working set. Turns after K render as
    // Failed-not-attempted.
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let people_p = plant_people(dir.path());
    let orders_p = dir.path().join("orders.csv");
    fs::copy(fixture("orders.csv"), &orders_p).expect("copy orders.csv");

    let provider = FakeProvider::new()
        .scripted_tool_turn_seq(
            "多少人",
            productive("SELECT COUNT(*) AS n FROM \"people\".data"),
        )
        .scripted_tool_turn_seq(
            "多少单",
            productive("SELECT COUNT(*) AS n FROM \"orders\".data"),
        );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &orders_p); // orders first
    load_source(&mut session, &people_p); // people second
    let _ = session.ask("多少人"); // result_1 from people
    let _ = session.ask("多少单"); // result_2 from orders
    session
        .bind_recipe(recipe_path.clone(), "break".into())
        .expect("bind");
    drop(session);

    // Move orders away + Rebuild it on resume. people stays valid, so
    // no continuation callback. result_1 (people) replays fine; result_2
    // (orders) fails because orders is gone -> break at result_2.
    let moved_orders = dir.path().join("moved-orders.csv");
    fs::rename(&orders_p, &moved_orders).expect("move orders");

    let resumed = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        |issue| match issue {
            SourceIssue::Missing { reference_name, .. } if reference_name == "orders" => {
                SourceResolution::Rebuild
            }
            other => panic!("unexpected issue: {other:?}"),
        },
    )
    .expect("resume");

    // K-1 = result_1 preserved in the working set.
    assert!(
        resumed.get("result_1").is_some(),
        "result_1 (K-1) preserved after the break"
    );
    // K = result_2 NOT materialized (replay broke here).
    assert!(
        resumed.get("result_2").is_none(),
        "result_2 (K) NOT materialized -- replay stopped"
    );
    // The timeline shows result_2 as Failed (ADR-0028 outcome C) and nothing
    // after it (truncated at the breakpoint).
    let mut found_failed = false;
    let mut idx = 0;
    let conv = resumed.conversation();
    for (i, entry) in conv.iter().enumerate() {
        if let ThreadEntry::Turn(t) = entry {
            if t.question == "多少单" {
                found_failed = matches!(&t.outcome, TurnOutcome::Failed(_));
                idx = i;
                break;
            }
        }
    }
    assert!(
        found_failed,
        "result_2 rendered as Failed (ADR-0028 outcome C)"
    );
    // No turn entries after the break turn (source events after it are also
    // dropped -- the conversation stops at the breakpoint).
    let after = &conv[idx + 1..];
    assert!(
        after.is_empty(),
        "no entries after the breakpoint, got {after:?}"
    );
    // AC7 (no cloud LLM): resume succeeded with UnwiredProvider, which
    // refuses every `generate_tool_turn` round-trip with NotWired. The whole
    // productive chain replayed LLM-free.

    // Replay preservation: open_recipe's success path already rewrote the
    // recipe.json. Read it back -- the degraded turn's RECORDED entry survives
    // verbatim (its Materialized outcome, SQL, and result_2 promotion), not
    // a Failed overwrite: the timeline shows the degrade, the recipe keeps
    // the historical fact.
    use toptopduck_lib::persistence::read_session;
    use toptopduck_lib::persistence::recipe::RecipeOutcome;
    use toptopduck_lib::persistence::transcript::TranscriptEntry;
    let rewritten = read_session(&recipe_path).expect("read back the rewrite");
    let break_line = rewritten
        .transcript
        .iter()
        .find(|line| matches!(&line.entry, TranscriptEntry::Turn(t) if t.question == "多少单"))
        .expect("the break turn's row survives the rewrite");
    match &break_line.entry {
        TranscriptEntry::Turn(t) => assert!(
            matches!(t.outcome, RecipeOutcome::Materialized { .. }),
            "recorded turn outcome stays Materialized: {:?}",
            t.outcome
        ),
        other => panic!("expected Turn row, got {other:?}"),
    }
    let promotions = rewritten
        .recipe
        .promotions_for_turn(break_line.seq)
        .expect("the break turn's recorded promotion chain survives the rewrite");
    assert_eq!(promotions[0].reference_name, "result_2");
    assert_eq!(
        promotions[0].sql,
        "SELECT COUNT(*) AS n FROM \"orders\".data"
    );
}

// --- Concurrency: in-process single-writer + external-change detection -----
//
// ADR-0035 Decision 3 / issue #50: the same `recipe.json` opened twice in one process is
// refused (process-local registry, zero OS locks); every auto-write hashes the
// file first and suspends + surfaces a conflict if the on-disk content drifted
// (never a silent clobber). The three resolutions (reload / keep mine / save
// as new) are each exercised below.

/// AC1: same `recipe.json` in the same process -> a second open is refused (clear
/// error, never a silent second writer). Both the resume (`open_recipe`) and the
/// save (`bind_recipe`) entry points enforce the gate.
#[test]
fn single_writer_rejects_opening_same_recipe_twice() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let _session = build_session(&recipe_path); // acquires the canonical path; held to end

    // open_recipe on the same path -> ResumeError::AlreadyOpen.
    let (_events, cb) = collect_events();
    let err = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb)
        .err()
        .expect("AlreadyOpen");
    match err {
        ResumeError::AlreadyOpen(p) => assert_eq!(
            p,
            recipe_path.canonicalize().expect("canonicalize recipe"),
            "AlreadyOpen carries the canonical path so the UI can name the file"
        ),
        other => panic!("open_recipe should refuse a duplicate opener, got {other:?}"),
    }

    // bind_recipe on the same path from a SECOND session -> SaveError::AlreadyOpen.
    let mut second = Session::with_provider(Box::new(FakeProvider::new())).expect("session");
    let err = second
        .bind_recipe(recipe_path.clone(), "第二份".into())
        .unwrap_err();
    match err {
        SaveError::AlreadyOpen(p) => assert_eq!(
            p,
            recipe_path.canonicalize().expect("canonicalize recipe"),
            "AlreadyOpen carries the canonical path so the UI can name the file"
        ),
        other => panic!("bind_recipe should refuse a duplicate opener, got {other:?}"),
    }
    // The second session never bound: a subsequent different path works (the
    // failed acquire left no stray registry entry).
    let other = dir.path().join("other.json");
    second
        .bind_recipe(other, "其它".into())
        .expect("bind to a different path after a refused duplicate");
    // `session` + `second` dropped here -> both registry keys released.
}

/// AC2: different `recipe.json` paths coexist -- two sessions on two files in one
/// process are NOT false-rejected.
#[test]
fn single_writer_allows_two_different_recipes_in_one_process() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path_a = dir.path().join("a.json");
    let recipe_path_b = dir.path().join("b.json");
    let session_a = build_session(&recipe_path_a);
    let session_b = build_session(&recipe_path_b);
    assert_eq!(session_a.recipe_path(), Some(recipe_path_a.as_path()));
    assert_eq!(session_b.recipe_path(), Some(recipe_path_b.as_path()));
    // Both held simultaneously; neither was rejected.
}

/// ADR-0035 Decision 3 (drop + reopen): releasing the registry on Drop is what makes
/// the "reload" conflict-resolution path work -- the caller drops the session,
/// then reopens the file. Verified end-to-end here as a precondition for the
/// reload test below.
#[test]
fn single_writer_releases_on_drop_allowing_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let session = build_session(&recipe_path);
    drop(session); // registry key released

    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("reopen");
    assert_eq!(resumed.recipe_path(), Some(recipe_path.as_path()));
}

/// Re-binding the SAME canonical path on the SAME session is an update (Save
/// over the open file), NOT a second opener -- the registry must not reject a
/// session's own re-save. Without this carve-out every "Save" click on an open
/// file would falsely fail.
#[test]
fn single_writer_rebind_same_path_on_same_session_is_an_update() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let mut session = build_session(&recipe_path);
    session
        .bind_recipe(recipe_path.clone(), "改个名".into())
        .expect("re-bind same path on same session is an update");
    assert_eq!(session.session_name(), Some("改个名"));
}

/// AC3 / #50 main seam: open a `recipe.json` -> edit it externally (change its hash)
/// -> trigger the next auto-write -> the engine detects the mismatch,
/// SUSPENDS the write, and surfaces a [`PendingConflict`]. The on-disk file is
/// left as the external editor left it (NEVER silently clobbered).
#[test]
fn external_edit_suspends_next_write_and_surfaces_conflict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let mut session = build_session(&recipe_path);

    // Simulate an external edit: another window / text editor / sync tool
    // changed the file's session_name after our baseline write. Keep it a
    // valid recipe so the reload test's open_recipe can parse it later.
    let original = fs::read_to_string(&recipe_path).expect("read baseline");
    let external = original.replace("\"分析 A\"", "\"外部编辑\"");
    assert_ne!(external, original, "external edit must change the bytes");
    fs::write(&recipe_path, &external).expect("external write");

    // Trigger an auto-write by adding a source (append_source_event ->
    // persist_if_bound runs the hash check).
    load_source(&mut session, &fixture("orders.csv"));

    // AC: conflict surfaced, not silently clobbered.
    let conflict: PendingConflict = session
        .take_pending_conflict()
        .expect("external edit must surface a conflict");
    assert_eq!(conflict.path, recipe_path);
    assert_ne!(
        conflict.expected_hash, conflict.found_hash,
        "the two hashes differ -- that IS the conflict"
    );

    // AC: the write was suspended -- the disk file is still the external edit.
    let disk = fs::read_to_string(&recipe_path).expect("read disk");
    assert!(
        disk.contains("外部编辑"),
        "disk must be unchanged (write suspended), got: {disk}"
    );
    // The in-memory session DID advance (orders source loaded) -- the turn /
    // source event is never blocked by a persistence conflict.
    assert!(
        session.list().iter().any(|d| d.reference_name == "orders"),
        "in-memory state advanced despite the suspended write"
    );
    // Pending stays Some until the caller resolves (a second take returns None
    // because the first cleared it).
    assert!(session.take_pending_conflict().is_none());
}

/// AC4/5 "Keep Mine": the user explicitly chooses to overwrite the externally-
/// edited file with the in-memory state. After resolution the disk carries the
/// in-memory recipe, the baseline is refreshed, and a subsequent auto-write
/// does NOT re-conflict.
#[test]
fn conflict_keep_mine_overwrites_disk_with_inmemory_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let mut session = build_session(&recipe_path);

    let original = fs::read_to_string(&recipe_path).expect("read baseline");
    fs::write(&recipe_path, original.replace("\"分析 A\"", "\"外部编辑\""))
        .expect("external write");

    load_source(&mut session, &fixture("orders.csv"));
    let _conflict = session
        .take_pending_conflict()
        .expect("conflict before resolution");

    // Resolve: keep mine (force-overwrite).
    session.conflict_keep_mine().expect("keep mine resolves");

    // Disk now reflects the in-memory recipe (the external edit is gone).
    let disk = fs::read_to_string(&recipe_path).expect("read disk");
    assert!(
        disk.contains("\"分析 A\""),
        "in-memory session_name on disk after keep_mine"
    );
    assert!(
        !disk.contains("外部编辑"),
        "external edit overwritten by explicit keep_mine"
    );
    assert!(
        disk.contains("orders"),
        "the unwritten orders source landed on disk via keep_mine"
    );
    assert!(
        session.take_pending_conflict().is_none(),
        "conflict cleared after resolution"
    );

    // Baseline refreshed -> a follow-up auto-write does NOT re-conflict.
    load_source(&mut session, &fixture("leading_zero.csv"));
    assert!(
        session.take_pending_conflict().is_none(),
        "no re-conflict after keep_mine refreshed the baseline"
    );
}

/// AC4/5 "Save As New": write the in-memory recipe to a NEW path, leaving the
/// original (externally-edited) file untouched. The session re-binds to the
/// new path so subsequent auto-writes target it (not the preserved original).
#[test]
fn conflict_save_as_new_preserves_original_and_rebinds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let new_recipe_path = dir.path().join("saved.json");
    let mut session = build_session(&recipe_path);

    let original = fs::read_to_string(&recipe_path).expect("read baseline");
    fs::write(&recipe_path, original.replace("\"分析 A\"", "\"外部编辑\""))
        .expect("external write");

    load_source(&mut session, &fixture("orders.csv"));
    let _conflict = session.take_pending_conflict().expect("conflict");

    // Resolve: save as new.
    session
        .conflict_save_as_new(new_recipe_path.clone())
        .expect("save as new resolves");

    // Original file is untouched (still the external edit).
    let original_disk = fs::read_to_string(&recipe_path).expect("read original");
    assert!(
        original_disk.contains("外部编辑"),
        "original file preserved verbatim"
    );

    // New file carries the in-memory recipe.
    let new_disk = fs::read_to_string(&new_recipe_path).expect("read new");
    assert!(
        new_disk.contains("\"分析 A\""),
        "new file has the in-memory session_name"
    );
    assert!(!new_disk.contains("外部编辑"));

    // Session re-bound to the new path; subsequent auto-writes land there.
    assert_eq!(session.recipe_path(), Some(new_recipe_path.as_path()));
    assert!(
        session.take_pending_conflict().is_none(),
        "conflict cleared"
    );
    load_source(&mut session, &fixture("leading_zero.csv"));
    let new_disk_after = fs::read_to_string(&new_recipe_path).expect("read new again");
    assert!(
        new_disk_after.contains("leading_zero"),
        "follow-up auto-write targeted the new path"
    );
    let original_after = fs::read_to_string(&recipe_path).expect("read original again");
    assert!(
        original_after.contains("外部编辑"),
        "original STILL untouched by the follow-up write"
    );
}

/// AC4/5 "Reload": discard the unwritten in-memory changes and re-read from
/// the disk file. Implemented as drop + `open_recipe` -- the registry releases
/// on drop, and resume re-acquires + replays from the externally-edited file.
/// The unwritten orders source is discarded; the resumed session reflects the
/// disk state (the external edit's session_name + the original sources).
#[test]
fn conflict_reload_via_drop_and_reopen_adopts_disk_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let mut session = build_session(&recipe_path);

    let original = fs::read_to_string(&recipe_path).expect("read baseline");
    let external = original.replace("\"分析 A\"", "\"外部版本\"");
    fs::write(&recipe_path, &external).expect("external write");

    load_source(&mut session, &fixture("orders.csv"));
    let _conflict = session.take_pending_conflict().expect("conflict");

    // Resolve: reload = drop + reopen.
    drop(session);
    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("reload");

    // The resumed session carries the DISK state (external edit), not the
    // in-memory orders source that was never written.
    assert_eq!(
        resumed.session_name(),
        Some("外部版本"),
        "session_name from the externally-edited recipe"
    );
    assert!(
        !resumed.list().iter().any(|d| d.reference_name == "orders"),
        "unwritten orders source discarded by reload"
    );
    assert!(
        resumed.list().iter().any(|d| d.reference_name == "people"),
        "original people source restored from disk recipe"
    );
}

/// Issue #1715: `peek_pending_conflict` is the non-consuming face of the
/// pending-conflict signal -- the frontend's poll channel. Unlike
/// `take_pending_conflict` (read + clear, for use inside a decision action),
/// repeated peeks return the same value and never drop the signal: a
/// taken-and-lost signal leaves the UI blind until the NEXT settle's
/// auto-write re-arms the conflict (the clobber itself stays unreachable --
/// the re-armed write withholds again), so the poll must stay idempotent.
#[test]
fn peek_pending_conflict_is_non_consuming_and_survives_repeated_polls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let mut session = build_session(&recipe_path);

    // A peek before any conflict is None and must not interfere with the
    // later detection.
    assert!(session.peek_pending_conflict().is_none());

    let original = fs::read_to_string(&recipe_path).expect("read baseline");
    let external = original.replace("\"分析 A\"", "\"外部编辑\"");
    fs::write(&recipe_path, &external).expect("external write");
    load_source(&mut session, &fixture("orders.csv"));

    // Repeated peeks: same value every time, the conflict stays armed.
    for _ in 0..3 {
        let conflict = session
            .peek_pending_conflict()
            .expect("peek sees the conflict");
        assert_eq!(conflict.path, recipe_path);
        assert_ne!(
            conflict.expected_hash, conflict.found_hash,
            "the two hashes differ -- that IS the conflict"
        );
    }

    // The signal survives the peeks: a take (the decision-action consume)
    // still sees it, and keep-mine then resolves cleanly.
    session
        .take_pending_conflict()
        .expect("take still sees the conflict after peeks");
    session.conflict_keep_mine().expect("keep mine resolves");
    assert!(
        session.peek_pending_conflict().is_none(),
        "peek clear after resolution"
    );
}

/// Issue #1715 review: the command-facing keep-mine resolve is gated on the
/// pending slot -- with nothing pending it is an idempotent no-op that
/// writes nothing, so a stale second decision cannot force-write past the
/// ADR-0035 hash gate and clobber an external edit that landed after the
/// first resolution.
#[test]
fn conflict_keep_mine_if_pending_is_a_noop_without_a_conflict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let mut session = build_session(&recipe_path);

    // No conflict yet: the gated resolve is a None no-op (the disk keeps
    // the baseline recipe).
    let before = fs::read_to_string(&recipe_path).expect("read baseline");
    assert!(session.conflict_keep_mine_if_pending().is_none());
    assert_eq!(fs::read_to_string(&recipe_path).expect("read disk"), before);

    // Arm the conflict: external edit + a settle (the auto-write detects the
    // divergence and suspends).
    let original = fs::read_to_string(&recipe_path).expect("read baseline");
    fs::write(&recipe_path, original.replace("\"分析 A\"", "\"外部编辑\""))
        .expect("external write");
    load_source(&mut session, &fixture("orders.csv"));
    assert!(session.peek_pending_conflict().is_some());

    // The stale-decision shape: the slot was consumed but the disk still
    // diverges -- the gated resolve must STILL no-op, keeping the external
    // edit on disk (the mutation core: an ungated resolve overwrites here).
    assert!(session.take_pending_conflict().is_some());
    let diverged = fs::read_to_string(&recipe_path).expect("read diverged");
    assert!(diverged.contains("外部编辑"));
    assert!(session.conflict_keep_mine_if_pending().is_none());
    assert_eq!(
        fs::read_to_string(&recipe_path).expect("read disk"),
        diverged,
        "a stale keep-mine must not clobber the external edit"
    );

    // Re-arm (the next auto-write re-detects) and resolve through the gate:
    // the write lands and the conflict clears.
    session.persist_if_bound();
    assert!(session.peek_pending_conflict().is_some());
    session
        .conflict_keep_mine_if_pending()
        .expect("gated resolve runs while a conflict is pending")
        .expect("keep mine resolves");
    let disk = fs::read_to_string(&recipe_path).expect("read disk");
    assert!(
        disk.contains("\"分析 A\""),
        "in-memory recipe on disk after the gated keep-mine"
    );
    assert!(session.peek_pending_conflict().is_none());
}

/// Edge guard: a STABLE file across resume must NOT produce a false conflict.
/// The resume baseline is seeded from the file as read; resume's own post-
/// resume write refreshes the baseline in lockstep, so the next auto-write
/// compares against what resume wrote (not the pre-resume bytes). This pins
/// the happy path so the external-edit detection does not cry wolf.
#[test]
fn stable_file_across_resume_produces_no_false_conflict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let session = build_session(&recipe_path);
    drop(session); // write the baseline recipe + release the registry

    let (_events, cb) = collect_events();
    let mut resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");
    assert!(
        resumed.take_pending_conflict().is_none(),
        "no false conflict when the file is stable across resume"
    );
    // A follow-up auto-write (add a source) on the resumed session also stays
    // conflict-free -- the baseline tracked resume's own write.
    load_source(&mut resumed, &fixture("orders.csv"));
    assert!(
        resumed.take_pending_conflict().is_none(),
        "follow-up write after resume does not false-conflict"
    );
}

/// Regression (ADR-0035 Decision 3 / #50): `conflict_save_as_new` must release the
/// OLD canonical key on success so a different session can subsequently open
/// the original file. An earlier ordering released the old key BEFORE the
/// post-write hash; on a hash failure the new key leaked (the session had
/// already dropped the old canonical, so its Drop could not release the new
/// key it never recorded) and the session stayed bound to the old path whose
/// key was gone -- a second session could open the same file, breaking the
/// single-writer contract. The fix hashes before releasing; this test pins
/// the success-path invariant (old key released, original reopenable).
#[test]
fn conflict_save_as_new_releases_old_key_so_original_can_be_reopened() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let new_recipe_path = dir.path().join("saved.json");
    let mut session = build_session(&recipe_path);

    let original = fs::read_to_string(&recipe_path).expect("read baseline");
    fs::write(&recipe_path, original.replace("\"分析 A\"", "\"外部编辑\""))
        .expect("external write");

    load_source(&mut session, &fixture("orders.csv"));
    let _conflict = session.take_pending_conflict().expect("conflict");

    session
        .conflict_save_as_new(new_recipe_path.clone())
        .expect("save as new resolves");

    // The original file's registry key was released on the rebind -- once
    // this session drops the new key, a fresh session can resume the
    // original. single-writer must NOT false-reject a path moved away from.
    drop(session);
    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb)
        .expect("reopen original after save_as_new");
    assert_eq!(resumed.recipe_path(), Some(recipe_path.as_path()));
    // The original was preserved verbatim by save_as_new -- resume carries
    // the externally-edited recipe, not the in-memory state that moved away.
    assert_eq!(resumed.session_name(), Some("外部编辑"));
}

// --- Review follow-ups (issue #50 multi-perspective review) -----------------
//
// ADR-0035 Decision 3 edge cases the original slice did not pin: a resume-time
// external edit, suppression of further detection while a conflict is pending,
// and the bind_recipe canonicalize-failure path.

/// ADR-0035 Decision 3 / issue #50: an external edit landing DURING the resume
/// phases (re-ingest / replay can take seconds) must surface as a pending
/// conflict at the post-resume persist -- never a silent clobber. The resume
/// baseline is seeded from the file AS READ at `open_recipe` entry; the
/// post-resume `persist_if_bound` re-hashes and finds the divergence.
#[test]
fn external_edit_during_resume_surfaces_conflict_at_post_resume_persist() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let session = build_session(&recipe_path);
    drop(session); // write the baseline recipe + release the registry key

    // Inject an external edit on the first Source progress event -- the
    // resume baseline was seeded BEFORE this edit, so the post-resume persist
    // sees a hash divergence.
    let mut injected = false;
    let mut resumed = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |ev| {
            if !injected {
                if let ResumeEvent::Source { .. } = ev {
                    let original = fs::read_to_string(&recipe_path).expect("read baseline");
                    let external = original.replace("\"分析 A\"", "\"外部版本\"");
                    fs::write(&recipe_path, &external).expect("external write during resume");
                    injected = true;
                }
            }
        },
        |_| SourceResolution::Abort,
    )
    .expect("resume completes; the edit surfaces at persist, not as a resume error");

    assert!(injected, "the progress callback fired and the edit landed");
    let conflict = resumed
        .take_pending_conflict()
        .expect("resume-time external edit must surface a conflict");
    assert_eq!(conflict.path, recipe_path);
    assert_ne!(
        conflict.expected_hash, conflict.found_hash,
        "the two hashes differ -- that IS the conflict"
    );

    // The disk file is the external edit -- the post-resume write was suspended.
    let disk = fs::read_to_string(&recipe_path).expect("read disk");
    assert!(
        disk.contains("外部版本"),
        "disk carries the external edit, not the in-memory recipe: {disk}"
    );
}

/// ADR-0035 Decision 3 / issue #50: while a conflict is pending, subsequent
/// auto-writes skip BOTH the hash check AND the write -- the caller has not
/// resolved the prior divergence, so re-detecting would overwrite the stashed
/// notice, and writing would clobber the externally-edited file. Pins the
/// guard so a future refactor cannot silently drop it.
#[test]
fn persist_if_bound_skips_detection_and_write_while_conflict_pending() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("a.json");
    let mut session = build_session(&recipe_path);

    // First external edit -> triggers persist_if_bound -> conflict surfaced.
    // The caller does NOT take it (mid-decision); the pending notice stays.
    let original = fs::read_to_string(&recipe_path).expect("read baseline");
    let first_edit = original.replace("\"分析 A\"", "\"外部编辑\"");
    fs::write(&recipe_path, &first_edit).expect("first external write");
    load_source(&mut session, &fixture("orders.csv"));

    // Second external edit + a second auto-write trigger. While the first
    // conflict is pending, persist_if_bound must skip detection AND the write.
    let second_edit = first_edit.replace("外部编辑", "再次外部编辑");
    fs::write(&recipe_path, &second_edit).expect("second external write");
    load_source(&mut session, &fixture("leading_zero.csv"));

    // The disk is still the second external edit -- NO auto-write landed while
    // the conflict was pending.
    let disk = fs::read_to_string(&recipe_path).expect("read disk");
    assert!(
        disk.contains("再次外部编辑"),
        "no write landed while conflict was pending: {disk}"
    );
    assert!(
        !disk.contains("leading_zero"),
        "the second auto-write was suspended (pending conflict): {disk}"
    );

    // The first conflict stayed stashed while pending; taking it now returns
    // the original notice (the caller never resolved it).
    let conflict = session
        .take_pending_conflict()
        .expect("the first conflict is still pending");
    assert_eq!(conflict.path, recipe_path);
    // A second take is None (the first take cleared it).
    assert!(
        session.take_pending_conflict().is_none(),
        "take cleared the conflict; a second take is None"
    );
}

/// ADR-0035 Decision 3 / #50: bind_recipe to a path whose parent does not exist
/// fails `canonicalize_recipe` -> `SaveError::Io`. The session stays unbound (no
/// stray registry entry, no recipe_path set) so a retry on a real path works.
#[test]
fn bind_recipe_canonicalize_failure_returns_save_error_io_and_leaves_session_unbound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let nonexistent_parent = dir.path().join("missing-dir").join("a.json");
    assert!(
        !nonexistent_parent.parent().unwrap().exists(),
        "precondition: parent dir does not exist"
    );

    let mut session = Session::with_provider(Box::new(FakeProvider::new())).expect("session");
    let err = session
        .bind_recipe(nonexistent_parent, "失败".into())
        .unwrap_err();
    assert!(
        matches!(err, SaveError::Io(_)),
        "canonicalize failure -> SaveError::Io, got {err:?}"
    );

    // The session stayed unbound: recipe_path is None, no registry entry leaked.
    assert!(
        session.recipe_path().is_none(),
        "failed bind left no recipe_path"
    );

    // Registry hygiene: a fresh bind to a real path works (the failed
    // canonicalize never reached try_acquire, so no key leaked).
    let real = dir.path().join("real.json");
    session
        .bind_recipe(real.clone(), "真实".into())
        .expect("bind to a real path after a canonicalize failure");
    assert_eq!(session.recipe_path(), Some(real.as_path()));
}

// --- Issue #51: format_version routing + hybrid source paths (ADR-0036) -----
//
// Two ADR-0036 contracts exercised end-to-end across the open_recipe seam:
// (1) format_version routing -- a hand-written LOWER-version recipe.json
// forward-migrates in memory and the post-resume auto-write lands the
// current-version shape on disk (longevity: older files stay openable, and
// the migration is durable, not just in-memory);
// (2) hybrid source paths -- a source recorded with BOTH a relative and an
// absolute path resolves correctly under folder moves (relative primary),
// falls back to the absolute when the relative dangles, and surfaces re-link
// when both fail (ADR-0035 honest degrade). The "higher version honest
// refuse" path is covered by the io unit test read_refuses_a_higher_format_version.

/// AC5/AC8: open a hand-written v0 recipe.json -> forward-migrates -> resumes
/// normally -> the post-resume auto-write lands the migrated v1 shape on
/// disk. Pins ADR-0036's longevity contract for the lower-version branch.
#[test]
fn open_recipe_migrates_a_lower_version_recipe_and_persists_current_shape() {
    use toptopduck_lib::persistence::{read_recipe, RECIPE_FORMAT_VERSION};

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("v0.json");
    let csv = fixture("people.csv");

    // Build a real v1 session first to capture the post-rectify fingerprint of
    // people.csv under the same ingest path the v0 recipe will name.
    let session = build_single_source_session(&recipe_path, &csv);
    let fingerprint = session.get("people").expect("people").fingerprint.clone();
    let csv_path = csv.to_string_lossy().to_string();
    drop(session);

    // Overwrite the recipe.json with a synthetic v0 shape. Two migration-relevant
    // features: sources[*] missing display_name (filled by the v0->v1
    // transform), and the outcome tagged outcome_kind (renamed to kind). The
    // source lives outside the recipe.json tempdir (fixture path), so its absolute
    // path is the resolver.
    let v0 = serde_json::json!({
        "format_version": 0,
        "session_name": "v0 分析",
        "sources": [{
            "reference_name": "people",
            "source_path": csv_path,
            "fingerprint": fingerprint,
        }],
        "history": [{
            "entry": "Turn",
            "data": {
                "question": "多少人",
                "outcome": {
                    "outcome_kind": "Materialized",
                    "data": {
                        "reference_name": "result_1",
                        "display_name": "result_1",
                        "sql": "SELECT COUNT(*) AS n FROM \"people\".data",
                    },
                },
            },
        }],
        "active": "people",
    });
    fs::write(&recipe_path, serde_json::to_string(&v0).unwrap()).expect("write v0");

    // Resume: forward-migrate -> re-ingest (fingerprint match) -> replay ->
    // post-resume persist lands the migrated v1 shape.
    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");

    // The migrated display_name (filled from reference_name) survived into the
    // working set.
    let people = resumed.get("people").expect("people present");
    assert_eq!(
        people.display_name, "people",
        "migrated display_name restored"
    );
    assert!(resumed.get("result_1").is_some(), "result_1 replayed");

    // The on-disk recipe.json is now the migrated v1 shape (read_recipe reads it
    // back at current version; the legacy outcome_kind field is gone).
    let persisted = read_recipe(&recipe_path).expect("read persisted");
    assert_eq!(persisted.format_version(), RECIPE_FORMAT_VERSION);
    assert_eq!(persisted.sources[0].display_name, "people");
    let disk = fs::read_to_string(&recipe_path).expect("read disk");
    assert!(
        !disk.contains("outcome_kind"),
        "legacy outcome_kind gone after migration persisted: {disk}",
    );

    // ADR-0036 KISS (issue #51 AC5): migration lands the new shape via the
    // normal atomic save -- it does NOT back up the original v0 bytes. The
    // recipe.json's directory holds exactly the rewritten file: no `.bak`, no `~`,
    // no shadow copy, no stale `.tmp` left by save_atomic.
    let mut dir_entries: Vec<String> =
        fs::read_dir(recipe_path.parent().expect("recipe has parent"))
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
    dir_entries.sort();
    // ADR-0136: the replay rebuilt the session INTO its tree -- beside the
    // rewritten recipe sit the companion (analytics.duckdb, WAL while the
    // resumed session still lives) and the snapshots/ dir. The migration
    // claim under test is the ABSENCE of backups / stale temps, so the
    // assertion pins the exact legitimate set.
    assert_eq!(
        dir_entries,
        vec![
            "analytics.duckdb".to_string(),
            "analytics.duckdb.wal".to_string(),
            "snapshots".to_string(),
            "transcript.jsonl".to_string(),
            "v0.json".to_string(),
        ],
        "no backup produced by migration (the rewritten v8 pair + the ADR-0136 tree)",
    );
}

/// AC1/AC2/AC5 (issue #296): open a hand-written v1 `recipe.json` -> forward-migrates
/// to v2 (ADR-0082) -> resumes normally with the SAME working set the v1 recipe
/// would have produced (replay semantics unchanged) -> the post-resume auto-write
/// lands the v2 shape on disk, with each Materialized turn carrying a synthetic
/// single-call trace. Pins the v1->v2 migration's lossless replay + the new
/// display-part substructure.
#[test]
fn open_recipe_migrates_a_v1_recipe_to_v2_and_synthesizes_trace() {
    use toptopduck_lib::persistence::{read_recipe, read_session, RECIPE_FORMAT_VERSION};

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("v1.json");
    let csv = fixture("people.csv");

    // Capture the post-rectify fingerprint under the same ingest path the v1
    // recipe names, so phase 1 fingerprint verification passes on resume.
    let session = build_single_source_session(&recipe_path, &csv);
    let fingerprint = session.get("people").expect("people").fingerprint.clone();
    let csv_path = csv.to_string_lossy().to_string();
    drop(session);

    // A v1 recipe: outcome uses v1's `kind` discriminator, sources carry
    // display_name (the post-v0->v1 shape). No `trace` field -- that is the v2
    // display-part slot the migration adds. Two Materialized turns so the
    // chain-replay identity (AC2) covers a derived turn reading an earlier
    // result_N.
    let v1 = serde_json::json!({
        "format_version": 1,
        "session_name": "v1 分析",
        "sources": [{
            "reference_name": "people",
            "display_name": "people",
            "source_path": csv_path,
            "fingerprint": fingerprint,
        }],
        "history": [
            {
                "entry": "Turn",
                "data": {
                    "question": "多少人",
                    "outcome": {
                        "kind": "Materialized",
                        "data": {
                            "reference_name": "result_1",
                            "display_name": "result_1",
                            "sql": "SELECT COUNT(*) AS n FROM \"people\".data",
                        },
                    },
                },
            },
            {
                "entry": "Turn",
                "data": {
                    "question": "双倍",
                    "outcome": {
                        "kind": "Materialized",
                        "data": {
                            "reference_name": "result_2",
                            "display_name": "result_2",
                            "sql": "SELECT 2 * n FROM \"result_1\"",
                        },
                    },
                },
            },
        ],
        "active": "people",
    });
    fs::write(&recipe_path, serde_json::to_string(&v1).unwrap()).expect("write v1");

    // Resume: forward-migrate v1->v2 -> re-ingest (fingerprint match) ->
    // replay BOTH productive turns in chain order.
    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");

    // AC2: the replayed working set matches what the v1 recipe would have
    // produced -- result_1 (COUNT) then result_2 (derived FROM result_1) both
    // re-materialize, proving the reconstructable part is untouched by the
    // migration.
    assert!(resumed.get("result_1").is_some(), "result_1 replayed");
    assert!(
        resumed.get("result_2").is_some(),
        "result_2 replayed (chain order)"
    );

    // AC1/AC5: the on-disk recipe.json is now v2. Each Materialized turn carries the
    // synthesized single-call trace (the v2 display-part substructure); the
    // reconstructable fields are unchanged.
    let persisted = read_session(&recipe_path).expect("read persisted");
    assert_eq!(persisted.recipe.format_version(), RECIPE_FORMAT_VERSION);
    let turns: Vec<_> = persisted
        .transcript
        .iter()
        .filter_map(|line| match &line.entry {
            toptopduck_lib::persistence::transcript::TranscriptEntry::Turn(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(turns.len(), 2, "both turns preserved");
    assert_eq!(turns[0].trace.len(), 1, "result_1 gained a synthetic trace");
    assert_eq!(turns[0].trace[0].calls[0].name, "materialize");
    assert_eq!(turns[1].trace.len(), 1, "result_2 gained a synthetic trace");
    assert_eq!(turns[1].trace[0].calls[0].name, "materialize");
    // AC2 (replay identity) is also pinned at the recipe level: the productive
    // chain is unchanged, so a future resume re-materializes the same results.
    let chain = persisted.recipe.productive_chain();
    assert_eq!(
        chain
            .iter()
            .map(|t| t.reference_name.clone())
            .collect::<Vec<_>>(),
        vec!["result_1".to_string(), "result_2".to_string()],
    );
    assert_eq!(chain[1].sql, "SELECT 2 * n FROM \"result_1\"");

    // Idempotency (AC5): re-opening the now-v2 file must NOT re-migrate or
    // layer a second trace. A v2 -> v2 hop is a no-op (migrate_to_current's
    // while-guard), so each Materialized turn still carries exactly one
    // synthetic trace entry after a second open. Pins the classic migration
    // double-apply bug -- a `<` vs `<=` boundary flip would re-run v1_to_v2 and
    // double the trace. Drop the first session so its recipe.json lock releases
    // before the second resume tries to acquire.
    drop(resumed);
    let persisted2 = read_recipe(&recipe_path).expect("read v2 once");
    fs::write(&recipe_path, serde_json::to_string(&persisted2).unwrap()).expect("rewrite v2");
    let (_events2, cb2) = collect_events();
    let _resumed2 =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb2).expect("re-resume v2");
    let persisted3 = read_session(&recipe_path).expect("read twice");
    assert_eq!(persisted3.recipe.format_version(), RECIPE_FORMAT_VERSION);
    let turns2: Vec<_> = persisted3
        .transcript
        .iter()
        .filter_map(|line| match &line.entry {
            toptopduck_lib::persistence::transcript::TranscriptEntry::Turn(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(turns2.len(), 2, "both turns preserved after re-open");
    assert_eq!(
        turns2[0].trace.len(),
        1,
        "v2 -> v2 is idempotent: trace not duplicated",
    );
    assert_eq!(turns2[1].trace.len(), 1);
}

/// Issue #617 seed: a v4 `recipe.json` recorded with a REAL trajectory shape --
/// mixed read/write calls where one write FAILED and kept its error excerpt
/// -- migrates through the blackbox open path (the v4->v5 step previously
/// had only migration-level unit tests): resume wraps the flat entry array
/// into one round carrying the calls verbatim, the resumed conversation
/// renders them through the same round projection a live turn's
/// record_turn emits, and the post-resume persist lands the v5 shape with
/// the failure bit + excerpt intact.
#[test]
fn open_recipe_migrates_a_v4_real_recording_shape_into_one_round() {
    use toptopduck_lib::persistence::{read_session, RECIPE_FORMAT_VERSION};
    use toptopduck_lib::OperationKind;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("v4.json");
    let csv = fixture("people.csv");

    // Capture the post-rectify fingerprint under the same ingest path the v4
    // recipe names, so phase 1 fingerprint verification passes on resume.
    let session = build_single_source_session(&recipe_path, &csv);
    let fingerprint = session.get("people").expect("people").fingerprint.clone();
    let csv_path = csv.to_string_lossy().to_string();
    drop(session);

    // A v4 recipe: the turn's `trace` is the pre-grouping FLAT entry array
    // with a real recording shape -- a read-only explore, a successful write
    // materialize, then a FAILED write that kept its error excerpt. No
    // prose/thinking members and no timestamps (a v4 file recorded neither;
    // v5 adds both). A Textual outcome so replay has no SQL to re-run -- the
    // trace round-trip is the subject.
    let v4 = serde_json::json!({
        "format_version": 4,
        "session_name": "v4 分析",
        "sources": [{
            "reference_name": "people",
            "display_name": "people",
            "source_path": csv_path,
            "fingerprint": fingerprint,
        }],
        "history": [{
            "entry": "Turn",
            "data": {
                "question": "表里有什么",
                "outcome": {
                    "kind": "Textual",
                    "data": {
                        "text_kind": "Agent",
                        "body": "三列：id、姓名、年龄。",
                    },
                },
                "trace": [
                    {
                        "name": "explore",
                        "operation_kind": "read",
                        "summary": "SELECT * FROM \"people\".data LIMIT 5",
                        "success": true,
                        "result_excerpt": "",
                    },
                    {
                        "name": "materialize",
                        "operation_kind": "write",
                        "summary": "SELECT id, name FROM \"people\".data",
                        "success": true,
                        "result_excerpt": "",
                    },
                    {
                        "name": "materialize",
                        "operation_kind": "write",
                        "summary": "SELECT age FROM \"nonexistent\"",
                        "success": false,
                        "result_excerpt": "Catalog Error: Table with name nonexistent does not exist",
                    },
                ],
            },
        }],
        "active": "people",
    });
    fs::write(&recipe_path, serde_json::to_string(&v4).unwrap()).expect("write v4");

    // Resume: forward-migrate v4->v5 -> re-ingest (fingerprint match) -> the
    // Textual turn replays no SQL; the timeline rebuild reads the wrapped
    // trace.
    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");

    // The resumed conversation's turn carries the wrapped trace: ONE round,
    // no prose/thinking members, three calls in dispatch order with the
    // failure bit + excerpt verbatim.
    let turn = resumed
        .conversation()
        .into_iter()
        .find_map(|e| match e {
            ThreadEntry::Turn(t) => Some(t),
            _ => None,
        })
        .expect("turn restored");
    assert_eq!(turn.trace.len(), 1, "flat v4 trace wrapped into one round");
    let round = &turn.trace[0];
    assert_eq!(round.thinking, None);
    assert_eq!(round.text, None);
    assert_eq!(round.calls.len(), 3);
    assert_eq!(round.calls[0].name, "explore");
    assert_eq!(round.calls[0].operation_kind, OperationKind::Read);
    assert!(round.calls[1].success);
    assert!(
        !round.calls[2].success,
        "the failed write keeps its failure bit"
    );
    assert_eq!(
        round.calls[2].result_excerpt,
        "Catalog Error: Table with name nonexistent does not exist"
    );
    assert_eq!(
        (turn.asked_at, turn.settled_at),
        (None, None),
        "a v4 turn honest-degrades with no timestamps"
    );

    // The on-disk recipe.json re-persisted at v5: the wrapped round landed
    // verbatim, failure bit and excerpt and all.
    let persisted = read_session(&recipe_path).expect("read persisted");
    assert_eq!(persisted.recipe.format_version(), RECIPE_FORMAT_VERSION);
    let toptopduck_lib::persistence::transcript::TranscriptEntry::Turn(t) =
        &persisted.transcript[0].entry
    else {
        panic!("first transcript entry is the turn");
    };
    assert_eq!(t.trace.len(), 1);
    assert_eq!(t.trace[0].thinking, None);
    assert_eq!(t.trace[0].text, None);
    assert_eq!(t.trace[0].calls.len(), 3);
    assert_eq!(t.trace[0].calls[0].name, "explore");
    assert_eq!(t.trace[0].calls[0].operation_kind, OperationKind::Read);
    assert!(t.trace[0].calls[1].success);
    assert!(!t.trace[0].calls[2].success);
    assert_eq!(
        t.trace[0].calls[2].result_excerpt,
        "Catalog Error: Table with name nonexistent does not exist"
    );
    assert_eq!(
        (t.asked_at, t.settled_at),
        (None, None),
        "the honest-degrade pair re-persists as absent"
    );
}

/// AC1: move the recipe.json AND its in-subtree source together -> the relative
/// path resolves against the recipe.json's NEW parent, so no re-link fires and the
/// source re-ingests cleanly. This is the "just works" portability promise
/// ADR-0036 hybrid paths makes for folder moves.
#[test]
fn resume_resolves_relative_path_after_moving_the_folder() {
    use toptopduck_lib::persistence::read_recipe;

    let dir = tempfile::tempdir().expect("tempdir");
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).expect("mkdir");
    let csv = sub.join("people.csv");
    fs::copy(fixture("people.csv"), &csv).expect("copy into subtree");
    let recipe_path = sub.join("s.json");

    let session = build_single_source_session(&recipe_path, &csv);
    // Precondition: in-subtree -> relative path recorded (boundary case where
    // BOTH a relative and an absolute representation are stored).
    let persisted = read_recipe(&recipe_path).expect("read");
    assert_eq!(
        persisted.sources[0].relative_path.as_deref(),
        Some("people.csv"),
        "precondition: relative path recorded for in-subtree source",
    );
    drop(session);

    // Move the entire subtree (both recipe.json + source) to a sibling location.
    let moved = dir.path().join("moved");
    fs::rename(&sub, &moved).expect("move subtree");
    let moved_recipe_path = moved.join("s.json");

    // Resume on the moved recipe.json: resolve_source_path joins the relative path
    // against the recipe.json's NEW parent -> moved/people.csv exists -> match.
    let resumed =
        resume_defaults(&moved_recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    assert!(
        resumed.get("people").is_some(),
        "people resolved via relative path after the folder move",
    );
    assert!(
        resumed.get("result_1").is_some(),
        "result_1 replayed without re-link",
    );
}

/// AC3: a boundary-case source (BOTH relative + absolute stored) whose
/// relative candidate is missing falls back to the absolute path and the
/// fingerprint check passes. ADR-0036's "both stored" makes the absolute a
/// real safety net, not a decorative second copy.
#[test]
fn resume_falls_back_to_absolute_when_relative_path_is_missing() {
    use toptopduck_lib::persistence::{save_atomic, Recipe, SourceRef};
    use toptopduck_lib::RectifyProvenance;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    // A real source whose absolute path is resolvable.
    let outside = dir.path().join("data.csv");
    fs::write(&outside, "name,score\nAda,9\n").expect("write source");

    // Ingest once to capture the fingerprint, then drop and hand-write a
    // recipe with a STALE relative path (inner/missing.csv) alongside the
    // real absolute path. Review H7: Recipe::build is the only constructor
    // (format_version is private); no current-source field is needed.
    let mut probe = Session::with_provider(Box::new(FakeProvider::new())).expect("session");
    load_source(&mut probe, &outside);
    let fingerprint = probe.get("data").expect("data").fingerprint.clone();
    drop(probe);

    let recipe = Recipe::build(
        "boundary".into(),
        vec![SourceRef {
            reference_name: "data".into(),
            display_name: "data".into(),
            source_path: outside.to_string_lossy().to_string(),
            relative_path: Some("inner/missing.csv".into()),
            rectify: RectifyProvenance::NotApplicable,
            fingerprint,
            reader: None,
            source_kind: SourceKind::File,
        }],
        vec![],
    )
    .expect("build boundary recipe");
    save_atomic(&recipe_path, &recipe).expect("save");

    let resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    assert!(
        resumed.get("data").is_some(),
        "absolute fallback resolved (relative candidate missing)",
    );
}

/// #1387 review F: a recipe carrying an unrecognized reader spelling
/// (hand-edited corruption) must not refuse to resume or execute the
/// string -- the replay falls back to extension dispatch through the same
/// fn-name normalizer that bars non-tabular spellings from the copy-in
/// template.
#[test]
fn resume_falls_back_to_extension_dispatch_for_an_unrecognized_reader() {
    use toptopduck_lib::persistence::{save_atomic, Recipe, SourceRef};
    use toptopduck_lib::RectifyProvenance;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let outside = dir.path().join("data.csv");
    fs::write(&outside, "name,score\nAda,9\n").expect("write source");

    // Capture the real fingerprint through one ingest.
    let mut probe = Session::with_provider(Box::new(FakeProvider::new())).expect("session");
    load_source(&mut probe, &outside);
    let fingerprint = probe.get("data").expect("data").fingerprint.clone();
    drop(probe);

    let recipe = Recipe::build(
        "tampered".into(),
        vec![SourceRef {
            reference_name: "data".into(),
            display_name: "data".into(),
            source_path: outside.to_string_lossy().to_string(),
            relative_path: None,
            rectify: RectifyProvenance::NotApplicable,
            fingerprint,
            reader: Some("read_evil".into()),
            source_kind: SourceKind::File,
        }],
        vec![],
    )
    .expect("build recipe");
    save_atomic(&recipe_path, &recipe).expect("save");

    let resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    let page = resumed
        .read_rows("data", 0, 10)
        .expect("the extension fallback reads the source");
    assert_eq!(page.rows.len(), 1, "the CSV rows came through");
}

/// Issue #1507: a recipe recorded before the source-hash fingerprint carries
/// a bare post-load hash. The v2 read produces a `v2:`-prefixed fingerprint,
/// and the mismatch is an ALGORITHM UPGRADE, not data drift -- resume allows
/// the source through without a Drift issue (any Drift aborts here) and pins
/// the working set to the recorded value so every later recipe projection
/// keeps it verbatim (rewriting to v2 would change chain_digest and force a
/// watermark miss on the next resume). Convergence is in-app only (a
/// re-upload / replace writes v2); an on-disk replacement or a resume
/// re-link never converges.
#[test]
fn resume_allows_a_pre_v2_fingerprint_as_an_algorithm_upgrade() {
    use toptopduck_lib::persistence::{save_atomic, Recipe, SourceRef};
    use toptopduck_lib::RectifyProvenance;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let csv = dir.path().join("people.csv");
    fs::copy(fixture("people.csv"), &csv).expect("copy source");

    // The live read must be v2 (the allow keys on the prefix). The recorded
    // value is any bare hex that does NOT match the source digest: a real
    // pre-v2 recipe's bare hash is a post-load table hash, never the source
    // SHA256 -- a value that happens to match here would keep a future
    // content-equality guard green while every genuine legacy recipe
    // falsely drifts.
    let v2_fp = {
        let mut probe = Session::with_provider(Box::new(FakeProvider::new())).expect("session");
        load_source(&mut probe, &csv);
        probe.get("people").expect("people").fingerprint.clone()
    };
    assert!(
        v2_fp.starts_with("v2:"),
        "precondition: live fingerprint is v2"
    );
    let bare_fp = "0".repeat(64);

    let recipe = Recipe::build(
        "legacy".into(),
        vec![SourceRef {
            reference_name: "people".into(),
            display_name: "people".into(),
            source_path: csv.to_string_lossy().to_string(),
            relative_path: None,
            rectify: RectifyProvenance::NotApplicable,
            fingerprint: bare_fp.clone(),
            reader: None,
            source_kind: SourceKind::File,
        }],
        vec![],
    )
    .expect("build recipe");
    save_atomic(&recipe_path, &recipe).expect("save");

    let mut resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    let people = resumed.get("people").expect("people restored");
    assert_eq!(
        people.fingerprint, bare_fp,
        "the working set is pinned to the recipe's recorded value"
    );

    // A later persist (a fresh source add appends an event and atomically
    // rewrites the recipe) must keep the recorded fingerprint verbatim.
    load_source(&mut resumed, &fixture("orders.csv"));
    drop(resumed);
    let persisted = toptopduck_lib::persistence::read_recipe(&recipe_path).expect("read back");
    let people_ref = persisted
        .sources
        .iter()
        .find(|s| s.reference_name == "people")
        .expect("people persisted");
    assert_eq!(
        people_ref.fingerprint, bare_fp,
        "the recipe keeps the recorded value across a post-resume persist"
    );
}

/// Issue #1507 review: an empty recorded fingerprint is corruption (the
/// shared manifest rejects an empty store key as corrupt), not a pre-v2
/// posture -- it must NOT ride the algorithm-upgrade allow. It surfaces as
/// Drift so the user decides, keeping the two empty-value postures aligned.
#[test]
fn resume_surfaces_drift_for_an_empty_fingerprint_recipe() {
    use toptopduck_lib::persistence::{save_atomic, Recipe, SourceRef};
    use toptopduck_lib::RectifyProvenance;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let csv = dir.path().join("people.csv");
    fs::copy(fixture("people.csv"), &csv).expect("copy source");

    let recipe = Recipe::build(
        "corrupt".into(),
        vec![SourceRef {
            reference_name: "people".into(),
            display_name: "people".into(),
            source_path: csv.to_string_lossy().to_string(),
            relative_path: None,
            rectify: RectifyProvenance::NotApplicable,
            fingerprint: String::new(),
            reader: None,
            source_kind: SourceKind::File,
        }],
        vec![],
    )
    .expect("build recipe");
    save_atomic(&recipe_path, &recipe).expect("save");

    let drift_seen = Rc::new(RefCell::new(false));
    let drift_for_cb = Rc::clone(&drift_seen);
    let resumed = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        move |issue| match issue {
            SourceIssue::Drift { reference_name, .. } => {
                assert_eq!(reference_name, "people");
                *drift_for_cb.borrow_mut() = true;
                SourceResolution::Rebuild
            }
            other => panic!("expected Drift for an empty fingerprint, got {other:?}"),
        },
    )
    .expect("resume");

    assert!(
        *drift_seen.borrow(),
        "an empty fingerprint is Drift, not an upgrade allow"
    );
    assert!(
        resumed.get("people").is_none(),
        "the empty-fingerprint source was not restored"
    );
}

/// Issue #1507: result_N descriptors are shape-only -- the materialize path
/// no longer derives a table-content fingerprint (zero comparison and zero
/// display consumers pinned elsewhere), so the descriptor ships an empty
/// fingerprint and its identity is the reference name alone.
#[test]
fn materialized_results_carry_an_empty_fingerprint() {
    let provider = FakeProvider::new().scripted_tool_turn_seq(
        "多少人",
        productive("SELECT COUNT(*) AS n FROM \"people\".data"),
    );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &fixture("people.csv"));
    let _ = session.ask("多少人");
    let result = session.get("result_1").expect("result_1 registered");
    assert_eq!(
        result.fingerprint, "",
        "result descriptors carry no fingerprint identity"
    );
    let source = session.get("people").expect("people");
    assert!(
        source.fingerprint.starts_with("v2:"),
        "source descriptors still carry their v2 identity: {}",
        source.fingerprint
    );
}

/// AC4: a boundary-case source (relative + absolute both stored) whose file
/// is gone entirely surfaces as Missing and goes through re-link (ADR-0035
/// honest degrade). The boundary case must not silently pick one
/// representation and paper over the missing-file reality.
#[test]
fn resume_relinks_when_both_relative_and_absolute_paths_fail() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).expect("mkdir");
    let csv = sub.join("people.csv");
    fs::copy(fixture("people.csv"), &csv).expect("copy into subtree");
    let recipe_path = sub.join("s.json");

    let session = build_single_source_session(&recipe_path, &csv);
    // Precondition: boundary case -> relative + absolute both stored.
    let persisted = toptopduck_lib::persistence::read_recipe(&recipe_path).expect("read");
    assert!(
        persisted.sources[0].relative_path.is_some(),
        "precondition: relative path stored for in-subtree source",
    );
    drop(session);

    // Remove the source entirely (both representations now dangle).
    fs::remove_file(&csv).expect("remove source");

    // Plant a relink target elsewhere in the subtree.
    let relocated = sub.join("moved-people.csv");
    fs::copy(fixture("people.csv"), &relocated).expect("plant relink target");
    let relocated_for_cb = relocated.clone();

    let missing_seen = Rc::new(RefCell::new(false));
    let seen_for_cb = Rc::clone(&missing_seen);
    let resumed = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        move |issue| match issue {
            SourceIssue::Missing { reference_name, .. } => {
                assert_eq!(reference_name, "people");
                *seen_for_cb.borrow_mut() = true;
                SourceResolution::Relink(relocated_for_cb.clone())
            }
            other => panic!("expected Missing, got {other:?}"),
        },
    )
    .expect("resume");

    assert!(
        *missing_seen.borrow(),
        "Missing fired for the boundary-case source",
    );
    assert!(
        resumed.get("people").is_some(),
        "re-linked into the working set"
    );
    assert!(
        resumed.get("result_1").is_some(),
        "result_1 replayed after re-link",
    );
}

/// AC3: a boundary-case source (BOTH relative + absolute stored, ADR-0036)
/// whose relative candidate resolves FIRST -- the absolute is NOT consulted
/// even when it points at a DIFFERENT file. Pins the "relative primary,
/// absolute fallback" precedence (not "both tried, last wins"): a hand-edited
/// absolute pointing at a decoy must not paper over the in-subtree real file.
#[test]
fn resume_prefers_relative_when_both_paths_stored_and_match_fingerprint() {
    use toptopduck_lib::persistence::{save_atomic, Recipe, SourceRef};
    use toptopduck_lib::RectifyProvenance;

    let dir = tempfile::tempdir().expect("tempdir");
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).expect("mkdir");
    let recipe_path = sub.join("s.json");

    // The real in-subtree source the relative path will resolve to.
    let real = sub.join("data.csv");
    fs::write(&real, "name,score\nAda,9\n").expect("write real");

    // A decoy OUTSIDE the subtree whose content DIFFERS (different fingerprint).
    let decoy = dir.path().join("decoy.csv");
    fs::write(&decoy, "name,score\nBo,1\n").expect("write decoy");

    // Ingest the REAL file once to capture its fingerprint, then hand-write a
    // recipe whose source carries BOTH the decoy absolute and the real
    // relative -- the resolver must pick the relative (real) and the decoy's
    // bytes never reach the working set.
    let mut probe = Session::with_provider(Box::new(FakeProvider::new())).expect("session");
    load_source(&mut probe, &real);
    let fingerprint = probe.get("data").expect("data").fingerprint.clone();
    drop(probe);

    let recipe = Recipe::build(
        "boundary".into(),
        vec![SourceRef {
            reference_name: "data".into(),
            display_name: "data".into(),
            source_path: decoy.to_string_lossy().to_string(),
            relative_path: Some("data.csv".into()),
            rectify: RectifyProvenance::NotApplicable,
            fingerprint: fingerprint.clone(),
            reader: None,
            source_kind: SourceKind::File,
        }],
        vec![],
    )
    .expect("build boundary recipe");
    save_atomic(&recipe_path, &recipe).expect("save");

    let resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    let data = resumed.get("data").expect("data present via relative");
    // The fingerprint matches the REAL file, not the decoy -- proof the
    // resolver went through the relative path, not the absolute.
    assert_eq!(
        data.fingerprint, fingerprint,
        "relative took precedence; decoy absolute never read",
    );
}

/// AC6: opening a hand-written recipe.json whose format_version is AHEAD of the
/// current app surfaces an honest refusal at the open_recipe seam -- never a
/// silent mis-parse, never a partial session. The error reaches the caller
/// as `ResumeError::Load(LoadError::VersionMismatch)`, whose Display carries
/// the "please upgrade" prompt (ADR-0036 / ADR-0017 capability boundary at the
/// format layer). The unit test on `read_recipe` covers the io layer; this
/// pins the full open_recipe seam (read -> ResumeError::Load -> UI message).
#[test]
fn open_recipe_refuses_a_higher_format_version_with_upgrade_prompt() {
    use toptopduck_lib::persistence::{LoadError, RECIPE_FORMAT_VERSION};

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("future.json");
    let future = serde_json::json!({
        "format_version": RECIPE_FORMAT_VERSION + 1,
        "session_name": "from-the-future",
        "sources": [],
        "history": [],
        "active": null,
    });
    fs::write(&recipe_path, serde_json::to_string(&future).unwrap()).expect("write future");

    let outcome = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {});
    let err = match outcome {
        Err(e) => e,
        Ok(_) => panic!("expected honest refuse, but resume succeeded"),
    };
    match &err {
        ResumeError::Load(LoadError::VersionMismatch { found, supported }) => {
            assert_eq!(*found, RECIPE_FORMAT_VERSION + 1);
            assert_eq!(*supported, RECIPE_FORMAT_VERSION);
        }
        other => panic!("expected VersionMismatch, got: {other:?}"),
    }
    let msg = err.to_string();
    assert!(
        msg.contains("please upgrade"),
        "upgrade prompt surfaces to the user: {msg}",
    );
}

// --- Issue #52: source lifecycle atomic write + stale resume exclusion -------
//
// ADR-0034/0040/0041: source ops (add/replace/remove) hit the SAME atomic
// temp+rename write path as turn finalization (AC4), and a cascade-invalidated
// result_N -- a stale dead turn -- stays in the recipe timeline for display +
// the LLM window (ADR-0041 point 2) but is excluded from the replay chain on
// resume (AC5). After reopen the stale result_N is still in the working set,
// marked stale (AC6, ADR-0013 -- never silently discarded).

/// AC1: adding a source after bind atomically rewrites the recipe.json -- the new
/// source is in `sources` and an Added event is in the timeline. The rewrite
/// goes through the same temp+rename path turns use (AC4).
#[test]
fn add_source_atomically_rewrites_recipe_with_source_and_added_event() {
    use toptopduck_lib::persistence::read_recipe;
    use toptopduck_lib::persistence::transcript::TranscriptEntry;
    use toptopduck_lib::SourceLifecycleKind;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let csv = fixture("people.csv");
    let mut session = Session::with_provider(Box::new(FakeProvider::new())).expect("session");
    load_source(&mut session, &csv);
    session
        .bind_recipe(recipe_path.clone(), "add-test".into())
        .expect("bind");

    let before = read_recipe(&recipe_path).expect("read before add");
    assert_eq!(
        before.sources.len(),
        1,
        "precondition: one source before add"
    );

    // Add a second source -- append_source_event -> persist_if_bound rewrites.
    load_source(&mut session, &fixture("orders.csv"));

    let after = read_recipe(&recipe_path).expect("read after add");
    assert_eq!(after.sources.len(), 2, "sources grew by one on disk");
    assert!(
        after.sources.iter().any(|s| s.reference_name == "orders"),
        "orders landed in the recipe source set"
    );
    let added_orders = session_transcript(&recipe_path)
        .iter()
        .any(|line| match &line.entry {
            TranscriptEntry::Source(ev) => {
                ev.kind == SourceLifecycleKind::Added && ev.reference_name == "orders"
            }
            _ => false,
        });
    assert!(added_orders, "Added event for orders in the transcript");
    // The bytes on disk changed -- the add itself triggered a rewrite (AC1),
    // not just the initial bind.
    assert_ne!(
        serde_json::to_string(&before).unwrap(),
        serde_json::to_string(&after).unwrap(),
        "recipe on disk changed after the add"
    );
    // AC4: the rewrite rode the single `save_atomic` temp+rename path shared
    // with turn finalization -- no temp residue, no second artifact in the
    // bind dir. Bytes-changed alone would not catch a non-atomic second path.
    assert_save_atomic_left_no_residue(&recipe_path);
}

/// AC2: replacing a source atomically rewrites the recipe.json -- the source's
/// fingerprint + path update, every dependent result_N's turn stays in the
/// timeline marked stale (Replaced anchor), and a Replaced event appends.
#[test]
fn replace_source_atomically_rewrites_recipe_with_stale_chain_and_replaced_event() {
    use toptopduck_lib::persistence::read_recipe;
    use toptopduck_lib::persistence::transcript::TranscriptEntry;
    use toptopduck_lib::{SourceLifecycleKind, StaleReason};

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let people = fixture("people.csv");
    let orders = fixture("orders.csv");

    let provider = FakeProvider::new().scripted_tool_turn_seq(
        "多少人",
        productive("SELECT COUNT(*) AS n FROM \"people\".data"),
    );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &people);
    let _ = session.ask("多少人"); // result_1 from people
    session
        .bind_recipe(recipe_path.clone(), "replace-test".into())
        .expect("bind");

    let people_fp_before = read_recipe(&recipe_path)
        .expect("read before")
        .sources
        .iter()
        .find(|s| s.reference_name == "people")
        .expect("people")
        .fingerprint
        .clone();

    // Replace people with orders -- cascade result_1 stale, triggers rewrite.
    replace_source_loaded(&mut session, "people", &orders);

    let recipe = read_recipe(&recipe_path).expect("read after replace");
    let people_after = recipe
        .sources
        .iter()
        .find(|s| s.reference_name == "people")
        .expect("people still registered (name stable, backing swapped)");
    assert_ne!(
        people_after.fingerprint, people_fp_before,
        "fingerprint updated to the new snapshot"
    );
    assert_eq!(
        people_after.source_path,
        orders.to_string_lossy().to_string(),
        "source_path updated to the new file"
    );

    // result_1's promotion chain is STILL in recipe.turns, marked stale with
    // a Replaced anchor (ADR-0041 point 2: kept for display, never silently
    // dropped).
    let stale_anchor = recipe
        .turns
        .iter()
        .flat_map(|turn| turn.promotions.iter())
        .find(|p| p.reference_name == "result_1")
        .and_then(|p| p.stale.clone())
        .expect("result_1 promotion chain present in recipe.turns and marked stale");
    assert_eq!(stale_anchor.reason, StaleReason::Replaced);
    assert_eq!(
        stale_anchor.reference_name, "people",
        "anchor names the invalidating source event"
    );

    let replaced_event = session_transcript(&recipe_path)
        .iter()
        .any(|line| match &line.entry {
            TranscriptEntry::Source(ev) => {
                ev.kind == SourceLifecycleKind::Replaced && ev.reference_name == "people"
            }
            _ => false,
        });
    assert!(replaced_event, "Replaced event for people appended");
    // AC4: the replace rewrite rode the single `save_atomic` path.
    assert_save_atomic_left_no_residue(&recipe_path);
}

/// AC3: removing a source atomically rewrites the recipe.json -- the source leaves
/// `sources`, dependent result_N turns stay in the timeline marked stale
/// (Deleted anchor), and a Deleted event appends.
#[test]
fn remove_source_atomically_rewrites_recipe_with_stale_chain_and_deleted_event() {
    use toptopduck_lib::persistence::read_recipe;
    use toptopduck_lib::persistence::transcript::TranscriptEntry;
    use toptopduck_lib::{SourceLifecycleKind, StaleReason};

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let people = fixture("people.csv");
    let orders = fixture("orders.csv");

    let provider = FakeProvider::new().scripted_tool_turn_seq(
        "多少人",
        productive("SELECT COUNT(*) AS n FROM \"people\".data"),
    );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &people);
    load_source(&mut session, &orders);
    let _ = session.ask("多少人"); // result_1 from people
    session
        .bind_recipe(recipe_path.clone(), "remove-test".into())
        .expect("bind");

    // Remove people -- cascade result_1 stale, triggers rewrite.
    session.remove_source("people").expect("remove people");

    let recipe = read_recipe(&recipe_path).expect("read after remove");
    assert!(
        recipe.sources.iter().all(|s| s.reference_name != "people"),
        "people removed from the source set"
    );
    let stale_anchor = recipe
        .turns
        .iter()
        .flat_map(|turn| turn.promotions.iter())
        .find(|p| p.reference_name == "result_1")
        .and_then(|p| p.stale.clone())
        .expect("result_1 promotion chain present and marked stale");
    assert_eq!(stale_anchor.reason, StaleReason::Deleted);
    let deleted_event = session_transcript(&recipe_path)
        .iter()
        .any(|line| match &line.entry {
            TranscriptEntry::Source(ev) => {
                ev.kind == SourceLifecycleKind::Deleted && ev.reference_name == "people"
            }
            _ => false,
        });
    assert!(deleted_event, "Deleted event for people appended");
    // AC4: the remove rewrite rode the single `save_atomic` path.
    assert_save_atomic_left_no_residue(&recipe_path);
}

/// ADR-0163 D3/D8: every new source lifecycle event snapshots the source spec
/// (`source: Some(SourceRef)`): Added = the new source, Replaced = the
/// taking-over source, Deleted = the last spec at delete time. The stale
/// cascade anchors carry the invalidating event's transcript `seq`, and the
/// whole pair round-trips through reopen.
#[test]
fn source_lifecycle_events_carry_the_source_spec_and_cascade_at_seq() {
    use toptopduck_lib::persistence::read_recipe;
    use toptopduck_lib::persistence::transcript::TranscriptEntry;
    use toptopduck_lib::{SourceLifecycleKind, StaleReason};

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let people = fixture("people.csv");
    let orders = fixture("orders.csv");

    let provider = FakeProvider::new()
        .scripted_tool_turn_seq(
            "q1",
            productive(r#"SELECT COUNT(*) AS n FROM "people".data"#),
        )
        .scripted_tool_turn_seq(
            "q2",
            productive(r#"SELECT COUNT(*) AS n FROM "people".data"#),
        );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &people);
    session
        .bind_recipe(recipe_path.clone(), "spec-test".into())
        .expect("bind");
    assert!(matches!(
        session.ask("q1"),
        TurnOutcome::Materialized { .. }
    ));
    replace_source_loaded(&mut session, "people", &orders);
    assert!(matches!(
        session.ask("q2"),
        TurnOutcome::Materialized { .. }
    ));
    session.remove_source("people").expect("remove people");

    let transcript = session_transcript(&recipe_path);
    let source_lines: Vec<(u64, &toptopduck_lib::SourceLifecycleEvent)> = transcript
        .iter()
        .filter_map(|line| match &line.entry {
            TranscriptEntry::Source(ev) => Some((line.seq, ev)),
            _ => None,
        })
        .collect();

    // Added: the original people source spec.
    let (added_seq, added) = *source_lines
        .iter()
        .find(|(_, ev)| ev.kind == SourceLifecycleKind::Added)
        .expect("Added event");
    assert_eq!(added_seq, 1, "Added is the first transcript row");
    let added_src = added
        .source
        .as_ref()
        .expect("Added carries the new source's spec");
    assert_eq!(added_src.reference_name, "people");
    assert_eq!(added_src.display_name, "people");
    assert_eq!(added_src.source_path, people.to_string_lossy());
    assert_eq!(added_src.source_kind, SourceKind::File);
    assert!(!added_src.fingerprint.is_empty());

    // Replaced: the taking-over source's spec (the orders-backed snapshot).
    let (replaced_seq, replaced) = *source_lines
        .iter()
        .find(|(_, ev)| ev.kind == SourceLifecycleKind::Replaced)
        .expect("Replaced event");
    let replaced_src = replaced
        .source
        .as_ref()
        .expect("Replaced carries the taking-over source's spec");
    assert_eq!(replaced_src.reference_name, "people");
    assert_eq!(replaced_src.source_path, orders.to_string_lossy());
    assert_ne!(replaced_src.fingerprint, added_src.fingerprint);

    // Deleted: the last spec at delete time (same fields as the replaced one).
    let (deleted_seq, deleted) = *source_lines
        .iter()
        .find(|(_, ev)| ev.kind == SourceLifecycleKind::Deleted)
        .expect("Deleted event");
    let deleted_src = deleted
        .source
        .as_ref()
        .expect("Deleted carries the last source spec");
    assert_eq!(deleted_src.reference_name, "people");
    assert_eq!(deleted_src.display_name, "people");
    assert_eq!(deleted_src.source_path, orders.to_string_lossy());
    assert_eq!(deleted_src.fingerprint, replaced_src.fingerprint);
    assert!(added_seq < replaced_seq && replaced_seq < deleted_seq);

    // Cascade anchors point at the source event seq that caused them.
    let recipe = read_recipe(&recipe_path).expect("read recipe after remove");
    let anchor = |name: &str| -> toptopduck_lib::StaleAnchor {
        recipe
            .turns
            .iter()
            .flat_map(|turn| turn.promotions.iter())
            .find(|p| p.reference_name == name)
            .and_then(|p| p.stale.clone())
            .unwrap_or_else(|| panic!("{name} promotion stale anchor missing"))
    };
    let r1 = anchor("result_1");
    assert_eq!(r1.reason, StaleReason::Replaced);
    assert_eq!(
        r1.at_seq,
        Some(replaced_seq),
        "result_1 was invalidated by the Replaced event"
    );
    let r2 = anchor("result_2");
    assert_eq!(r2.reason, StaleReason::Deleted);
    assert_eq!(
        r2.at_seq,
        Some(deleted_seq),
        "result_2 was invalidated by the Deleted event"
    );

    // Round-trip: reopen rebuilds the same events with their specs attached,
    // and the stale placeholders keep the causal seqs.
    drop(session);
    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");
    let resumed_sources: Vec<_> = resumed
        .conversation()
        .into_iter()
        .filter_map(|entry| match entry {
            ThreadEntry::Source(ev) => Some(ev),
            _ => None,
        })
        .collect();
    assert_eq!(resumed_sources.len(), 3, "Added + Replaced + Deleted");
    assert_eq!(resumed_sources[0].source.as_ref(), Some(added_src));
    assert_eq!(resumed_sources[1].source.as_ref(), Some(replaced_src));
    assert_eq!(resumed_sources[2].source.as_ref(), Some(deleted_src));
    assert_eq!(
        resumed
            .get("result_1")
            .and_then(|d| d.stale)
            .and_then(|a| a.at_seq),
        Some(replaced_seq),
        "result_1's at_seq survives the restart"
    );
    assert_eq!(
        resumed
            .get("result_2")
            .and_then(|d| d.stale)
            .and_then(|a| a.at_seq),
        Some(deleted_seq),
        "result_2's at_seq survives the restart"
    );
}

/// Review Important 1 (PR #1827 six-axis pass): the Deleted event's
/// `source.reader` had zero coverage -- every existing Deleted fixture
/// ingested manually, so `source_readers` was empty and swapping the capture
/// past `release_snapshot` (which retires the reader entry, ADR-0137 D4)
/// reddened nothing. A programmatically registered source (tool-SQL
/// `read_csv_auto`, the shape a derived registration takes) fills the reader
/// map, so its removal must snapshot the recorded reader into the Deleted
/// event's spec. This pins both the field and the capture ordering: the
/// assertion reddens the moment `source_ref_for` runs after the release.
#[test]
fn deleted_event_carries_the_recorded_reader_of_a_derived_source() {
    use toptopduck_lib::persistence::transcript::TranscriptEntry;
    use toptopduck_lib::SourceLifecycleKind;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let sql = format!(
        "SELECT * FROM read_csv_auto('{}')",
        fixture("people.csv").to_string_lossy()
    );
    let provider = FakeProvider::new().scripted_tool_turn_seq("读档", productive(&sql));
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    session
        .bind_recipe(recipe_path.clone(), "reader-pin".into())
        .expect("bind");
    let _ = session.ask("读档");
    assert!(
        session.get("people").is_some(),
        "the derived source registered"
    );

    session
        .remove_source("people")
        .expect("remove the derived source");

    let transcript = session_transcript(&recipe_path);
    let deleted = transcript
        .iter()
        .filter_map(|line| match &line.entry {
            TranscriptEntry::Source(ev) => Some(ev),
            _ => None,
        })
        .find(|ev| ev.kind == SourceLifecycleKind::Deleted)
        .expect("Deleted event persisted");
    let spec = deleted.source.as_ref().expect("Deleted carries the spec");
    assert_eq!(
        spec.reader.as_deref(),
        Some("read_csv_auto"),
        "the spec snapshots the recorded reader BEFORE the release retires it"
    );
}

/// AC5/AC6/AC7 (replace): cross-restart black-box. A session with a replaced
/// source + a post-replace live result. Close + reopen: the dead turn
/// (result_1, stale) is NOT replayed but stays in the timeline and working set
/// marked stale; the live result_2 IS replayed. The main test seam is the
/// application as a black box across the restart boundary.
#[test]
fn resume_after_replace_excludes_stale_from_replay_but_keeps_marked_stale() {
    use toptopduck_lib::StaleReason;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let people = fixture("people.csv");
    let orders = fixture("orders.csv");

    let provider = FakeProvider::new()
        .scripted_tool_turn_seq(
            "多少人",
            productive("SELECT COUNT(*) AS n FROM \"people\".data"),
        )
        .scripted_tool_turn_seq(
            "现在多少",
            productive("SELECT COUNT(*) AS m FROM \"people\".data"),
        );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &people);
    let _ = session.ask("多少人"); // result_1 from old people
    replace_source_loaded(&mut session, "people", &orders); // result_1 cascade stale (Replaced)
    let _ = session.ask("现在多少"); // result_2 from new people (orders data)
    session
        .bind_recipe(recipe_path.clone(), "stale-resume".into())
        .expect("bind");
    drop(session);

    let (events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");
    let events = events.borrow();

    // AC5: replay chain excluded the stale turn -- only result_2 replayed.
    let replayed: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            ResumeEvent::Replay { reference_name, .. } => Some(reference_name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        replayed,
        vec!["result_2"],
        "only the live result_2 replayed; result_1 (stale dead turn) skipped"
    );

    // AC6: result_1 in the working set, marked stale (Replaced anchor) -- NOT
    // silently discarded. ADR-0013 stale visibility survives the restart.
    let result_1 = resumed
        .get("result_1")
        .expect("result_1 still in the working set after resume");
    let anchor = result_1.stale.as_ref().expect("result_1 marked stale");
    assert_eq!(anchor.reason, StaleReason::Replaced);
    assert_eq!(anchor.reference_name, "people");
    // result_2 is live (replayed, no stale marker).
    let result_2 = resumed.get("result_2").expect("result_2 present");
    assert!(result_2.stale.is_none(), "result_2 is live after replay");
    // resolve_active never lands on the stale placeholder (ADR-0013 +
    // register_stale_placeholders): the resolved current table tracks a live result,
    // never a dead turn.
    assert_ne!(
        resumed.active().map(|d| d.reference_name),
        Some("result_1".into()),
        "active must not resolve to the stale placeholder",
    );

    // AC7: the conversation timeline is preserved end-to-end. The stale turn
    // renders as Materialized (carrying the stale descriptor), NOT dropped.
    let has_stale_turn = resumed.conversation().iter().any(|e| match e {
        ThreadEntry::Turn(t) => {
            t.question == "多少人"
                && matches!(
                    &t.outcome,
                    TurnOutcome::Materialized { promotions, .. }
                        if promotions.iter().any(|p| p.dataset.stale.is_some())
                )
        }
        _ => false,
    });
    assert!(
        has_stale_turn,
        "stale result_1 turn stays in the timeline as a stale Materialized entry"
    );
    let has_live_turn = resumed
        .conversation()
        .iter()
        .any(|e| matches!(e, ThreadEntry::Turn(t) if t.question == "现在多少"));
    assert!(has_live_turn, "live result_2 turn in the timeline");
}

/// AC5/AC6 (remove): cross-restart. After removing a source, its dependent
/// result_N is a stale dead turn -- excluded from replay, but present in the
/// working set marked stale (Deleted anchor) after reopen.
#[test]
fn resume_after_remove_excludes_stale_from_replay_but_keeps_marked_stale() {
    use toptopduck_lib::StaleReason;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let people = fixture("people.csv");
    let orders = fixture("orders.csv");

    let provider = FakeProvider::new()
        .scripted_tool_turn_seq(
            "多少人",
            productive("SELECT COUNT(*) AS n FROM \"people\".data"),
        )
        .scripted_tool_turn_seq(
            "多少单",
            productive("SELECT COUNT(*) AS m FROM \"orders\".data"),
        );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &people);
    load_source(&mut session, &orders);
    let _ = session.ask("多少人"); // result_1 from people
    let _ = session.ask("多少单"); // result_2 from orders
    session.remove_source("people").expect("remove people"); // result_1 stale (Deleted)
    session
        .bind_recipe(recipe_path.clone(), "stale-remove".into())
        .expect("bind");
    drop(session);

    let (events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");
    let events = events.borrow();

    let replayed: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            ResumeEvent::Replay { reference_name, .. } => Some(reference_name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        replayed,
        vec!["result_2"],
        "only result_2 (orders) replayed; result_1 (people-dependent) skipped"
    );

    let result_1 = resumed
        .get("result_1")
        .expect("result_1 still in the working set (stale placeholder)");
    let anchor = result_1.stale.as_ref().expect("marked stale");
    assert_eq!(anchor.reason, StaleReason::Deleted);
    // people is gone (removed); orders + result_2 remain.
    assert!(resumed.get("people").is_none(), "people removed");
    assert!(resumed.get("orders").is_some(), "orders intact");
    assert!(
        resumed.get("result_2").is_some(),
        "result_2 replayed and live"
    );
    // resolve_active never lands on the stale placeholder (ADR-0013 +
    // register_stale_placeholders): the resolved current table tracks a live result.
    assert_ne!(
        resumed.active().map(|d| d.reference_name),
        Some("result_1".into()),
        "active must not resolve to the stale placeholder",
    );
}

// --- Issue #55: PR #54 review follow-up -- negative-path coverage (T2-T8) ----
//
// The original tracer-bullet suite covered only the happy path; these tests
// pin the negative branches that were typed but never executed. Each maps to
// a review item: SourceMissing (T2), FingerprintMismatch (T3), Replay-break
// (T4), SaveError (T6), in-flight-no-write (AC2), resume-
// no-LLM (T8), and the is_resuming backend guard (H8).

/// A provider that counts tool-turn round-trips (review T8, issue #55). Wraps
/// the not-wired semantics (every call returns NotWired) behind a counter so a
/// test can prove resume is LLM-free: across a full resume with a productive
/// chain, the counter stays at zero. `Send` so the session can hold it behind
/// the `Box<dyn Provider>`. The single-shot `generate` counts too (the legacy
/// surface; the live ask path drives `generate_tool_turn`).
struct CountingProvider {
    calls: Arc<AtomicUsize>,
}

impl Provider for CountingProvider {
    fn generate_tool_turn(
        &self,
        _request: &ToolTurnRequest,
    ) -> Result<ToolTurnOutcome, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ProviderError::NotWired)
    }
}

/// T8 / AC7 (issue #55): resume re-executes stored SQL and asks the CALLER
/// (not a cloud model) for every integrity decision. A counting provider must
/// observe ZERO round-trips across a full resume of a session that had two
/// productive turns + a textual turn -- every replay ran LLM-free.
#[test]
fn resume_does_not_call_the_cloud_llm() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let session = build_session(&recipe_path); // 2 productive + 1 textual turn
    drop(session);

    let counter = Arc::new(AtomicUsize::new(0));
    let provider = CountingProvider {
        calls: Arc::clone(&counter),
    };
    let (_events, cb) = collect_events();
    let resumed = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(provider),
        Default::default(),
        cb,
        |_| SourceResolution::Abort,
    )
    .expect("resume");

    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "resume must not call the cloud LLM (replays stored SQL LLM-free)"
    );
    // The chain replayed without any provider call.
    assert!(resumed.get("result_1").is_some());
    assert!(resumed.get("result_2").is_some());
}

/// T4 (issue #55): a `recipe.json` whose productive SQL references a nonexistent
/// relation breaks replay at that turn. The turn renders as `Failed`
/// (ADR-0028 outcome C), prior results stay in the working set, and later
/// turns render as Failed-not-attempted -- the honest partial state, not a
/// silent gap.
#[test]
fn resume_renders_a_broken_sql_turn_as_failed_and_preserves_prior_results() {
    use toptopduck_lib::persistence::recipe::{RecipePromotion, RecipeTurnPromotions};
    use toptopduck_lib::persistence::transcript::{
        transcript_path_for, write_transcript_atomic, TranscriptEntry, TranscriptLine,
    };
    use toptopduck_lib::persistence::{save_atomic, Recipe, RecipeOutcome, RecipeTurn, SourceRef};
    use toptopduck_lib::RectifyProvenance;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let csv = fixture("people.csv");

    let mut probe = Session::with_provider(Box::new(FakeProvider::new())).expect("session");
    load_source(&mut probe, &csv);
    let fingerprint = probe.get("people").expect("people").fingerprint.clone();
    drop(probe);

    // One good turn (result_1 from people) then one broken turn whose SQL
    // FROMs a relation that does not exist -- replay succeeds for result_1,
    // fails at result_2.
    let turns = vec![
        RecipeTurn::without_audit(
            "good",
            RecipeOutcome::Materialized {
                promotions: vec![RecipePromotion {
                    reference_name: "result_1".into(),
                    display_name: "result_1".into(),
                    sql: "SELECT COUNT(*) AS n FROM \"people\".data".into(),
                    stale: None,
                }],
                body: None,
                assumption: None,
            },
        ),
        RecipeTurn::without_audit(
            "broken",
            RecipeOutcome::Materialized {
                promotions: vec![RecipePromotion {
                    reference_name: "result_2".into(),
                    display_name: "result_2".into(),
                    sql: "SELECT * FROM nonexistent_relation".into(),
                    stale: None,
                }],
                body: None,
                assumption: None,
            },
        ),
        // A third turn whose SQL WOULD succeed if replayed -- pins that
        // turns after the break (K+1..) render Failed-not-attempted, not
        // silently skipped then recovered.
        RecipeTurn::without_audit(
            "after-break",
            RecipeOutcome::Materialized {
                promotions: vec![RecipePromotion {
                    reference_name: "result_3".into(),
                    display_name: "result_3".into(),
                    sql: "SELECT COUNT(*) AS n FROM \"people\".data".into(),
                    stale: None,
                }],
                body: None,
                assumption: None,
            },
        ),
    ];
    let recipe_turns: Vec<RecipeTurnPromotions> = turns
        .iter()
        .enumerate()
        .filter_map(|(i, turn)| match &turn.outcome {
            RecipeOutcome::Materialized { promotions, .. } => Some(RecipeTurnPromotions {
                turn_seq: i as u64 + 1,
                promotions: promotions.clone(),
            }),
            _ => None,
        })
        .collect();
    let transcript: Vec<TranscriptLine> = turns
        .into_iter()
        .enumerate()
        .map(|(i, turn)| TranscriptLine::new(i as u64 + 1, None, TranscriptEntry::turn_from(turn)))
        .collect();
    let recipe = Recipe::build(
        "broken-sql".into(),
        vec![SourceRef {
            reference_name: "people".into(),
            display_name: "people".into(),
            source_path: csv.to_string_lossy().to_string(),
            relative_path: None,
            rectify: RectifyProvenance::NotApplicable,
            fingerprint,
            reader: None,
            source_kind: SourceKind::File,
        }],
        recipe_turns,
    )
    .expect("build")
    .with_last_seq(transcript.len() as u64);
    save_atomic(&recipe_path, &recipe).expect("save");
    write_transcript_atomic(&transcript_path_for(&recipe_path), &transcript)
        .expect("write transcript");

    let resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), |_| {}).expect("resume");
    assert!(
        resumed.get("result_1").is_some(),
        "result_1 (K-1) preserved after the break"
    );
    assert!(
        resumed.get("result_2").is_none(),
        "result_2 (K) NOT materialized -- replay broke"
    );
    assert!(
        resumed.get("result_3").is_none(),
        "result_3 (K+1) dropped after the break -- truncation, not skip-and-recover"
    );
    let broke_failed = resumed.conversation().iter().any(|e| match e {
        ThreadEntry::Turn(t) => {
            t.question == "broken" && matches!(&t.outcome, TurnOutcome::Failed(_))
        }
        _ => false,
    });
    assert!(
        broke_failed,
        "broken-SQL turn rendered as Failed (ADR-0028 outcome C)"
    );
}

/// T3 (issue #55): the `Drift` issue carries `expected` (the recipe's recorded
/// fingerprint) and `found` (the file's current fingerprint). A regression that
/// swapped them would make the drift signal meaningless -- pin the order so
/// `expected` is the original and `found` is the drifted, and they differ.
#[test]
fn resume_drift_issue_reports_expected_and_found_in_correct_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let original = plant_people(dir.path());
    let session = build_single_source_session(&recipe_path, &original);
    let people_fp = session.get("people").expect("people").fingerprint.clone();
    drop(session);

    // Drift the content in place.
    fs::write(&original, "id,name,score\n9,Zoe,1.1\n").expect("write drifted content");

    // Re-ingest the drifted file to capture its (different) fingerprint.
    let mut probe = Session::with_provider(Box::new(FakeProvider::new())).expect("session");
    load_source(&mut probe, &original);
    let drifted_fp = probe.get("people").expect("people").fingerprint.clone();
    drop(probe);
    assert_ne!(
        people_fp, drifted_fp,
        "precondition: drift changed the fingerprint"
    );

    let captured = Rc::new(RefCell::new(None::<SourceIssue>));
    let captured_for_cb = Rc::clone(&captured);
    let _ = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        move |issue| {
            *captured_for_cb.borrow_mut() = Some(issue.clone());
            SourceResolution::Abort
        },
    );

    let issue = captured
        .borrow()
        .as_ref()
        .expect("Drift issue fired")
        .clone();
    match issue {
        SourceIssue::Drift {
            expected, found, ..
        } => {
            assert_eq!(
                expected, people_fp,
                "expected = recipe's recorded fingerprint"
            );
            assert_eq!(found, drifted_fp, "found = drifted file's fingerprint");
            assert_ne!(expected, found);
        }
        other => panic!("expected Drift, got {other:?}"),
    }
}

/// T2 (issue #55): when the source file is gone, the `Missing` issue carries
/// `recorded_path` (the recipe's stored absolute path) so the UI can show
/// "was here, now gone" and offer re-link. Pin the field so a regression that
/// dropped it (or filled it with the resolved path) fails.
#[test]
fn resume_missing_issue_carries_the_recorded_absolute_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let original = plant_people(dir.path());
    let session = build_single_source_session(&recipe_path, &original);
    drop(session);

    // Remove the source file entirely.
    fs::remove_file(&original).expect("remove source");

    let captured = Rc::new(RefCell::new(None::<SourceIssue>));
    let captured_for_cb = Rc::clone(&captured);
    let _ = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        |_| {},
        move |issue| {
            *captured_for_cb.borrow_mut() = Some(issue.clone());
            SourceResolution::Abort
        },
    );

    let issue = captured
        .borrow()
        .as_ref()
        .expect("Missing issue fired")
        .clone();
    match issue {
        SourceIssue::Missing {
            reference_name,
            recorded_path,
        } => {
            assert_eq!(reference_name, "people");
            assert_eq!(
                recorded_path,
                original.to_string_lossy().to_string(),
                "recorded_path is the recipe's absolute source_path"
            );
        }
        other => panic!("expected Missing, got {other:?}"),
    }
}

/// H8 (issue #55): the process-global `is_resuming` flag is `true` for the
/// entire `open_recipe` duration and cleared on every exit. A mutating command
/// checking the flag mid-resume would reject. Captured via the progress
/// callback (fires after the flag is set, before resume completes).
#[test]
fn is_resuming_flag_is_true_during_open_recipe_and_cleared_after() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let session = build_session(&recipe_path);
    drop(session);

    let flag_during = Rc::new(RefCell::new(None::<bool>));
    let flag_for_cb = Rc::clone(&flag_during);
    let resumed = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(UnwiredProvider),
        Default::default(),
        move |_ev| {
            // Capture the flag on the first progress event (mid-resume).
            if flag_for_cb.borrow().is_none() {
                *flag_for_cb.borrow_mut() = Some(is_resuming());
            }
        },
        |_| SourceResolution::Abort,
    )
    .expect("resume");

    assert_eq!(
        *flag_during.borrow(),
        Some(true),
        "flag is true during resume (mutating commands would reject)"
    );
    // The flag clears on every exit (RAII). Other parallel tests in this bin
    // may also drive resume, so poll for the drained state rather than
    // asserting a single instantaneous sample.
    wait_for_is_resuming_clear();
    assert!(resumed.get("people").is_some(), "session still usable");
}

/// H8 (issue #55): the `is_resuming` flag is cleared on an ERROR exit too --
/// a resume that aborts must not leave the flag stuck true (which would block
/// every later mutating command). Pins the RAII guarantee on ResumeFlagGuard.
#[test]
fn is_resuming_flag_is_cleared_on_a_resume_error_exit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let csv = fixture("people.csv");
    let local = dir.path().join("people.csv");
    fs::copy(&csv, &local).expect("copy people into tempdir");
    let single_recipe_path = dir.path().join("single.json");
    let single = build_single_source_session(&single_recipe_path, &local);
    drop(single);
    fs::remove_file(&local).expect("remove local source");

    match resume_defaults(&single_recipe_path, Arc::new(CancelToken::new()), |_| {}) {
        Err(_) => {}
        Ok(_) => panic!("expected resume to fail (source removed)"),
    }
    // The error exit dropped the ResumeFlagGuard -> flag cleared. Poll to
    // drain concurrent resumes from other parallel tests.
    wait_for_is_resuming_clear();
}

/// Poll the process-global `is_resuming` flag until it clears (review H8,
/// issue #55). Tests in this binary run in parallel and many drive `open_recipe`,
/// so an instantaneous `assert!(!is_resuming())` flakes when a peer test's
/// resume is mid-flight. Polling drains the peer resumes; a stuck-true flag
/// (the actual regression -- `ResumeFlagGuard::Drop` failing to clear) still
/// fails by timeout. Caps at 5s so a genuine stuck flag is caught, not hung.
fn wait_for_is_resuming_clear() {
    for _ in 0..500 {
        if !is_resuming() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("is_resuming stayed true for 5s -- flag stuck (ResumeFlagGuard::Drop regression?)");
}

/// T6 (issue #55): `save_atomic` surfaces `SaveError::Io` when the temp file
/// cannot be created (here: the target's parent directory does not exist).
/// The `Serialize` branch is unreachable in practice (a `Recipe` always
/// serializes); the `Rename` branch is platform-specific (Windows read-only
/// target). The temp+rename structure guarantees the existing file is never
/// half-written on any failure -- the rename is atomic, so the target is
/// either the prior complete recipe or the next complete one.
#[test]
fn save_atomic_returns_io_error_when_the_target_directory_does_not_exist() {
    use toptopduck_lib::persistence::{save_atomic, Recipe, SourceRef};
    use toptopduck_lib::RectifyProvenance;

    let dir = tempfile::tempdir().expect("tempdir");
    let nonexistent = dir.path().join("missing-subdir").join("s.json");
    assert!(
        !nonexistent.parent().unwrap().exists(),
        "precondition: parent dir absent"
    );

    let recipe = Recipe::build(
        "io-test".into(),
        vec![SourceRef {
            reference_name: "x".into(),
            display_name: "x".into(),
            source_path: "/data/x.csv".into(),
            relative_path: None,
            rectify: RectifyProvenance::NotApplicable,
            fingerprint: "fp".into(),
            reader: None,
            source_kind: SourceKind::File,
        }],
        vec![],
    )
    .expect("build");

    let err = save_atomic(&nonexistent, &recipe).unwrap_err();
    assert!(
        matches!(err, SaveError::Io(_)),
        "expected SaveError::Io for a nonexistent parent dir, got {err:?}"
    );
}

/// T6 supplement (issue #55): a FAILED save leaves any existing recipe at the
/// target UNCHANGED -- the temp+rename contract never half-writes the target.
/// Triggered cross-platform by making the target FILE read-only before the
/// rename step: on Windows `MoveFileEx(MOVEFILE_REPLACE_EXISTING)` refuses a
/// read-only destination, surfacing as `SaveError::Rename`. (On POSIX the
/// rename would succeed against a read-only file, so this test is Windows-only
/// -- the Io-branch test above covers the failure surface cross-platform.)
#[cfg(windows)]
#[test]
#[allow(clippy::permissions_set_readonly_false)] // restoring writability for tempdir cleanup on Windows
fn save_atomic_failure_leaves_existing_recipe_bytes_unchanged() {
    use toptopduck_lib::persistence::{save_atomic, Recipe, SourceRef};
    use toptopduck_lib::RectifyProvenance;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");

    let make_recipe = |name: &str| {
        Recipe::build(
            name.into(),
            vec![SourceRef {
                reference_name: "x".into(),
                display_name: "x".into(),
                source_path: "/data/x.csv".into(),
                relative_path: None,
                rectify: RectifyProvenance::NotApplicable,
                fingerprint: "fp".into(),
                reader: None,
                source_kind: SourceKind::File,
            }],
            vec![],
        )
        .expect("build")
    };

    save_atomic(&recipe_path, &make_recipe("first")).expect("save first");
    let bytes_before = fs::read(&recipe_path).expect("read before");

    // Make the target read-only -> the rename step cannot replace it.
    let mut perms = fs::metadata(&recipe_path).expect("metadata").permissions();
    perms.set_readonly(true);
    fs::set_permissions(&recipe_path, perms).expect("set readonly");

    let err = save_atomic(&recipe_path, &make_recipe("second")).unwrap_err();
    // Restore writability so tempdir cleanup can delete the file.
    let mut perms = fs::metadata(&recipe_path).expect("metadata").permissions();
    perms.set_readonly(false);
    let _ = fs::set_permissions(&recipe_path, perms);

    assert!(
        matches!(err, SaveError::Rename(_) | SaveError::Io(_)),
        "expected Rename (or Io) on a read-only target, got {err:?}"
    );
    let bytes_after = fs::read(&recipe_path).expect("read after");
    assert_eq!(
        bytes_before, bytes_after,
        "existing recipe bytes unchanged on a failed save"
    );
}

/// AC2 (issue #55): during an in-flight turn that blocks in the provider call,
/// the recipe is NOT written; exactly ONE write lands at the terminal outcome
/// (Cancelled). Proves "在飞轮次不写" -- `persist_if_bound` is reachable only
/// from `record_turn` (after the provider returns), so no mid-flight write can
/// occur. Verified by probing the file bytes mid-flight.
struct WriteProbeProvider {
    recipe_path: PathBuf,
    cancel: Arc<CancelToken>,
    /// Snapshot of the recipe bytes taken inside the first round-trip
    /// (mid-flight), before cancel fires -- stashed so the test can compare
    /// against the pre-turn bytes.
    mid_flight: Arc<Mutex<Option<Vec<u8>>>>,
}

impl Provider for WriteProbeProvider {
    fn generate_tool_turn(
        &self,
        _request: &ToolTurnRequest,
    ) -> Result<ToolTurnOutcome, ProviderError> {
        // Mid-flight snapshot: persist_if_bound has NOT run yet (it runs in
        // record_turn, AFTER the loop returns), so this should equal the
        // pre-turn bytes.
        if let Ok(bytes) = fs::read(&self.recipe_path) {
            *self.mid_flight.lock().expect("mid_flight poisoned") = Some(bytes);
        }
        // Block until cancel fires.
        while !self.cancel.is_requested() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Reply discarded -- the loop sees the cancel flag and lands
        // Cancelled.
        Ok(ToolTurnReply::Text("never".into()).into())
    }
}

#[test]
fn cancelled_in_flight_turn_writes_recipe_once_at_terminal_not_mid_flight() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let csv = fixture("people.csv");

    let cancel = Arc::new(CancelToken::new());
    let mid_flight: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let provider = WriteProbeProvider {
        recipe_path: recipe_path.clone(),
        cancel: Arc::clone(&cancel),
        mid_flight: Arc::clone(&mid_flight),
    };
    let mut session = Session::with_provider_and_cancel(
        Box::new(provider),
        Arc::clone(&cancel),
        Default::default(),
    )
    .expect("session");
    load_source(&mut session, &csv);
    session
        .bind_recipe(recipe_path.clone(), "in-flight".into())
        .expect("bind");

    let bytes_before = fs::read(&recipe_path).expect("read before turn");

    // Fire cancel from a separate thread once the provider has ENTERED
    // generation (the mid-flight snapshot is captured) -- the ask thread
    // blocks inside generate() until the flag flips. A fixed delay would
    // race the ask-side setup on a loaded runner: the completion-call
    // cancel checkpoint can stop the turn before generate() is ever
    // called, leaving no snapshot (#921's wall-clock lesson, applied to
    // the trigger side). The deadline only guards against hanging -- if
    // the provider is never entered, the mid-flight expect below still
    // fails loudly.
    let cancel_for_thread = Arc::clone(&cancel);
    let mid_flight_for_thread = Arc::clone(&mid_flight);
    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while mid_flight_for_thread
            .lock()
            .expect("mid_flight poisoned")
            .is_none()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        cancel_for_thread.request();
    });
    let outcome = session.ask("blocking-question");
    handle.join().expect("cancel thread panicked");

    assert!(
        matches!(outcome, TurnOutcome::Cancelled(_)),
        "blocked turn lands as Cancelled"
    );

    // Mid-flight bytes == pre-turn bytes: NO write happened during the block.
    let mid = mid_flight
        .lock()
        .expect("mid_flight poisoned")
        .clone()
        .expect("mid-flight snapshot captured");
    assert_eq!(
        mid, bytes_before,
        "no recipe write during the in-flight provider call (persist_if_bound runs only at record_turn)"
    );
    // After the terminal Cancelled outcome, exactly ONE write landed.
    let bytes_after = fs::read(&recipe_path).expect("read after turn");
    assert_ne!(
        bytes_after, bytes_before,
        "terminal Cancelled outcome wrote the recipe exactly once"
    );
}

#[test]
fn discard_survives_the_restart_boundary() {
    // Issue #1712 / ADR-0163 D3/D8: a discard is a working-set mutation even
    // though it is not a source event. Since #1822 the discard appends a
    // non-rendered `Discard` transcript event (occupying a seq) through the
    // unified commit protocol, and the recipe promotion's stale anchor carries
    // that seq as `at_seq`. This drives the real save/reopen boundary: bind,
    // discard, drop, reopen.
    use toptopduck_lib::persistence::read_recipe;
    use toptopduck_lib::persistence::transcript::TranscriptEntry;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("discard.json");
    let csv = fixture("people.csv");
    let provider = FakeProvider::new().scripted_tool_turn_seq(
        "count",
        productive(r#"SELECT COUNT(*) AS n FROM "people".data"#),
    );
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    load_source(&mut session, &csv);
    assert!(matches!(
        session.ask("count"),
        TurnOutcome::Materialized { .. }
    ));
    session
        .bind_recipe(recipe_path.to_path_buf(), "弃用".into())
        .expect("bind");
    session.discard_result("result_1").expect("discard");
    drop(session);

    // The Discard row landed in the transcript and took the next seq; the
    // recipe's promotion anchor points at it.
    let transcript = session_transcript(&recipe_path);
    let (discard_seq, discard_ev) = transcript
        .iter()
        .find_map(|line| match &line.entry {
            TranscriptEntry::Discard(ev) => Some((line.seq, ev.clone())),
            _ => None,
        })
        .expect("Discard event persisted to the transcript");
    assert_eq!(discard_ev.reference_name, "result_1");
    assert_eq!(discard_ev.display_name, "result_1");
    let recipe = read_recipe(&recipe_path).expect("read recipe");
    assert_eq!(
        recipe.last_seq, discard_seq,
        "the Discard event is the last committed transcript row"
    );
    let persisted_anchor = recipe
        .turns
        .iter()
        .flat_map(|turn| turn.promotions.iter())
        .find(|p| p.reference_name == "result_1")
        .and_then(|p| p.stale.clone())
        .expect("result_1 promotion stale anchor persisted");
    assert_eq!(persisted_anchor.reason, StaleReason::Discarded);
    assert_eq!(
        persisted_anchor.at_seq,
        Some(discard_seq),
        "the stale anchor points at the Discard event's seq"
    );

    let (_events, cb) = collect_events();
    let resumed = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("resume");
    let result_1 = resumed
        .get("result_1")
        .expect("the discarded result stays registered as a stale placeholder");
    assert_eq!(
        result_1.stale.as_ref().map(|a| a.reason),
        Some(StaleReason::Discarded),
        "the discard reason survived the restart"
    );
    assert_eq!(
        result_1.stale.as_ref().and_then(|a| a.at_seq),
        Some(discard_seq),
        "the causal seq survived the restart"
    );
    assert!(
        resumed.active().is_none(),
        "a discarded result is never the default target"
    );
    // Non-rendered row: the Discard entry round-trips (same posture as a
    // SharedAttach event), and the replay chain is unaffected -- the resumed
    // session opened cleanly with the result still marked stale.
    assert!(
        resumed.conversation().iter().any(
            |entry| matches!(entry, ThreadEntry::Discard(ev) if ev.reference_name == "result_1")
        ),
        "the Discard entry round-trips through resume"
    );
}

// --- ADR-0163: transcript.jsonl split, commit protocol, lazy v7 upgrade -------

/// A minimal v7 single-file recipe with one Textual turn (+ a dead Skill row).
fn legacy_v7_document() -> serde_json::Value {
    json!({
        "format_version": 7,
        "session_name": "旧会话",
        "sources": [],
        "history": [
            { "entry": "Skill", "data": { "kind": "Mount", "name": "sql-coach" } },
            {
                "entry": "Turn",
                "data": {
                    "question": "旧问",
                    "outcome": {
                        "kind": "Textual",
                        "data": { "text_kind": "Agent", "body": "旧答" }
                    }
                }
            }
        ],
        "active": null
    })
}

#[test]
fn open_v7_does_not_rewrite_until_next_write_and_upgrades_lazily() {
    use toptopduck_lib::persistence::transcript::TranscriptEntry;
    use toptopduck_lib::persistence::{read_session, RECIPE_FORMAT_VERSION};

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("legacy.json");
    let original = serde_json::to_string_pretty(&legacy_v7_document()).unwrap();
    fs::write(&recipe_path, &original).expect("write v7");

    let (_events, cb) = collect_events();
    let mut resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("v7 opens");
    assert_eq!(
        resumed.conversation().len(),
        1,
        "legacy Skill row dropped, Turn kept"
    );
    assert!(matches!(
        &resumed.conversation()[0],
        ThreadEntry::Turn(t) if t.question == "旧问"
    ));
    // Opening must not rewrite the single-file recipe nor create a transcript.
    assert_eq!(fs::read_to_string(&recipe_path).unwrap(), original);
    let transcript_path = recipe_path.with_file_name("transcript.jsonl");
    assert!(
        !transcript_path.exists(),
        "open never writes transcript.jsonl"
    );

    // The next persistence write (a header rename) lazily upgrades the layout:
    // transcript.jsonl atomically first, then recipe.json as v8.
    resumed.rename("新名字").expect("rename persists");
    let loaded = read_session(&recipe_path).expect("upgraded v8 pair reads");
    assert_eq!(loaded.recipe.format_version(), RECIPE_FORMAT_VERSION);
    assert_eq!(loaded.recipe.session_name, "新名字");
    assert_eq!(loaded.recipe.last_seq, 1);
    assert_eq!(loaded.transcript.len(), 1);
    assert_eq!(loaded.transcript[0].seq, 1);
    assert_eq!(
        loaded.transcript[0].ts, None,
        "migrated row honest-degrades ts"
    );
    match &loaded.transcript[0].entry {
        TranscriptEntry::Turn(t) => assert_eq!(t.question, "旧问"),
        other => panic!("expected Turn row, got {other:?}"),
    }
}

#[test]
fn v7_lazy_upgrade_overwrites_an_orphan_transcript() {
    use toptopduck_lib::persistence::read_session;
    use toptopduck_lib::persistence::transcript::TranscriptEntry;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("legacy.json");
    fs::write(
        &recipe_path,
        serde_json::to_string(&legacy_v7_document()).unwrap(),
    )
    .expect("write v7");
    // An upgrade crashed between writing transcript.jsonl and rewriting
    // recipe.json: the old v7 recipe is intact beside an orphan transcript.
    let transcript_path = recipe_path.with_file_name("transcript.jsonl");
    fs::write(
        &transcript_path,
        "{\"seq\":1,\"entry\":\"Turn\",\"data\":{\"question\":\"orphan\"}}\n",
    )
    .expect("seed orphan transcript");

    let (_events, cb) = collect_events();
    let mut resumed =
        resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb).expect("v7 still opens");
    // The legitimate v7 content wins; the orphan was never read.
    let questions: Vec<String> = resumed
        .conversation()
        .into_iter()
        .filter_map(|e| match e {
            ThreadEntry::Turn(t) => Some(t.question),
            _ => None,
        })
        .collect();
    assert_eq!(questions, vec!["旧问".to_string()]);

    // The next write overwrites the orphan transcript atomically and lands
    // recipe.json v8.
    resumed.rename("升级").expect("rename persists");
    let loaded = read_session(&recipe_path).expect("pair reads");
    assert_eq!(loaded.recipe.session_name, "升级");
    assert_eq!(loaded.recipe.last_seq, 1);
    assert_eq!(loaded.transcript.len(), 1);
    match &loaded.transcript[0].entry {
        TranscriptEntry::Turn(t) => assert_eq!(t.question, "旧问"),
        other => panic!("expected migrated Turn, got {other:?}"),
    }
}

#[test]
fn externally_deleted_transcript_self_heals_on_next_append() {
    use toptopduck_lib::persistence::read_session;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let provider = FakeProvider::new()
        .scripted_tool_turn("第一问", ToolTurnReply::Text("第一答".into()))
        .scripted_tool_turn("第二问", ToolTurnReply::Text("第二答".into()));
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    session
        .bind_recipe(recipe_path.clone(), "原名".into())
        .expect("bind");
    let _ = session.ask("第一问");
    let transcript_path = recipe_path.with_file_name("transcript.jsonl");
    assert_eq!(read_session(&recipe_path).unwrap().recipe.last_seq, 1);

    // An external actor deletes the transcript while the session is open.
    // The next append must NOT recreate the file at offset 0 with seq 2 on
    // line 1 (that bricks every later open); it falls back to the
    // full-layout rewrite from the in-memory mirror.
    fs::remove_file(&transcript_path).expect("external delete");
    let _ = session.ask("第二问");

    let loaded = read_session(&recipe_path).expect("pair still opens after the self-heal");
    assert_eq!(loaded.recipe.last_seq, 2);
    assert_eq!(loaded.transcript.len(), 2);
    assert_eq!(loaded.transcript[0].seq, 1);
    assert_eq!(loaded.transcript[1].seq, 2);
}

#[test]
fn failed_recipe_save_after_append_leaves_the_row_uncommitted_then_reuses_the_seq() {
    // Pins the append-before-recipe commit order (ADR-0163 D4): when the
    // post-append recipe rewrite fails, the appended row is already on disk
    // -- with the order swapped, no transcript bytes would land. The orphaned
    // row is an uncommitted tail: the next successful terminal write
    // truncates it and lands both pending rows exactly once.
    use toptopduck_lib::persistence::read_session;
    use toptopduck_lib::persistence::transcript::TranscriptEntry;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let provider = FakeProvider::new()
        .scripted_tool_turn("第一问", ToolTurnReply::Text("第一答".into()))
        .scripted_tool_turn("第二问", ToolTurnReply::Text("第二答".into()))
        .scripted_tool_turn("第三问", ToolTurnReply::Text("第三答".into()));
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    session
        .bind_recipe(recipe_path.clone(), "原名".into())
        .expect("bind");
    let _ = session.ask("第一问");
    let transcript_path = recipe_path.with_file_name("transcript.jsonl");
    let committed_len = fs::metadata(&transcript_path).unwrap().len();
    assert_eq!(read_session(&recipe_path).unwrap().recipe.last_seq, 1);

    // Block the recipe's atomic rewrite at its temp-file step -- a directory
    // squatting on the `.tmp` path fails file creation on every platform
    // (a read-only target only refuses the rename on Windows; POSIX would
    // happily replace it). The terminal write fails AFTER the append.
    let tmp_path = recipe_path.with_file_name("s.json.tmp");
    fs::create_dir(&tmp_path).expect("squat on the temp path");
    let _ = session.ask("第二问");
    assert!(
        fs::metadata(&transcript_path).unwrap().len() > committed_len,
        "the append landed before the failed recipe save"
    );
    assert_eq!(
        read_session(&recipe_path).unwrap().recipe.last_seq,
        1,
        "the appended row stays uncommitted (recipe still declares one)"
    );

    // Unblock the temp path and write again: the tail is dropped, and the
    // pair holds the pending rows exactly once each.
    fs::remove_dir(&tmp_path).expect("unblock the temp path");
    let _ = session.ask("第三问");
    // The failed turn was never dropped from the timeline, so the recovery
    // write commits BOTH pending rows: the tail was truncated first, then
    // rows 2 and 3 appended exactly once (a skipped truncation would leave
    // the stale tail interleaved and the read below would refuse).
    let rows = session_transcript(&recipe_path);
    assert_eq!(rows.len(), 3, "tail truncated, not interleaved");
    assert_eq!(rows[1].seq, 2);
    assert_eq!(rows[2].seq, 3);
    match (&rows[1].entry, &rows[2].entry) {
        (TranscriptEntry::Turn(a), TranscriptEntry::Turn(b)) => {
            assert_eq!(a.question, "第二问");
            assert_eq!(b.question, "第三问");
        }
        other => panic!("expected Turns, got {other:?}"),
    }
    assert_eq!(read_session(&recipe_path).unwrap().recipe.last_seq, 3);
}

#[test]
fn failed_append_then_recovery_lands_exactly_the_committed_rows() {
    // The other failure arm: the append itself fails (unwritable
    // transcript). Nothing is committed for that turn and the next write
    // lands clean -- no partial bytes, no seq gap.
    use toptopduck_lib::persistence::read_session;
    use toptopduck_lib::persistence::transcript::TranscriptEntry;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let provider = FakeProvider::new()
        .scripted_tool_turn("第一问", ToolTurnReply::Text("第一答".into()))
        .scripted_tool_turn("第二问", ToolTurnReply::Text("第二答".into()))
        .scripted_tool_turn("第三问", ToolTurnReply::Text("第三答".into()));
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    session
        .bind_recipe(recipe_path.clone(), "原名".into())
        .expect("bind");
    let _ = session.ask("第一问");
    let transcript_path = recipe_path.with_file_name("transcript.jsonl");
    assert_eq!(read_session(&recipe_path).unwrap().recipe.last_seq, 1);

    // Transcript unwritable -> the append fails, the turn is not committed.
    #[allow(clippy::permissions_set_readonly_false)]
    {
        let mut perms = fs::metadata(&transcript_path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&transcript_path, perms).unwrap();
    }
    let _ = session.ask("第二问");
    assert_eq!(
        read_session(&recipe_path).unwrap().recipe.last_seq,
        1,
        "the failed append committed nothing"
    );

    // Restore writability and write again: seq 2 lands exactly once.
    #[allow(clippy::permissions_set_readonly_false)]
    {
        let mut perms = fs::metadata(&transcript_path).unwrap().permissions();
        perms.set_readonly(false);
        fs::set_permissions(&transcript_path, perms).unwrap();
    }
    let _ = session.ask("第三问");
    // Both pending turns commit on the recovery write: exactly three rows,
    // seqs 1..3, no partial bytes from the failed append.
    let rows = session_transcript(&recipe_path);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].seq, 2);
    assert_eq!(rows[2].seq, 3);
    match (&rows[1].entry, &rows[2].entry) {
        (TranscriptEntry::Turn(a), TranscriptEntry::Turn(b)) => {
            assert_eq!(a.question, "第二问");
            assert_eq!(b.question, "第三问");
        }
        other => panic!("expected Turns, got {other:?}"),
    }
}

#[test]
fn terminal_events_append_transcript_and_header_edits_only_rewrite_recipe() {
    use toptopduck_lib::persistence::read_session;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let provider = FakeProvider::new()
        .scripted_tool_turn("第一问", ToolTurnReply::Text("第一答".into()))
        .scripted_tool_turn("第二问", ToolTurnReply::Text("第二答".into()));
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    session
        .bind_recipe(recipe_path.clone(), "原名".into())
        .expect("bind");
    let transcript_path = recipe_path.with_file_name("transcript.jsonl");
    assert!(transcript_path.exists(), "bind lays down the v8 pair");
    assert_eq!(read_session(&recipe_path).unwrap().recipe.last_seq, 0);

    let _ = session.ask("第一问");
    let first_transcript = fs::read_to_string(&transcript_path).expect("read transcript");
    let loaded1 = read_session(&recipe_path).expect("read after turn");
    assert_eq!(loaded1.recipe.last_seq, 1);
    assert_eq!(loaded1.transcript.len(), 1);
    assert_eq!(loaded1.transcript[0].seq, 1);
    assert!(
        loaded1.transcript[0].ts.is_some(),
        "live terminal rows carry write-time ts"
    );

    // Header-only edit (rename): recipe rewrites, transcript bytes unchanged,
    // and no seq is consumed (ADR-0163 D4).
    session.rename("改名").expect("rename");
    assert_eq!(
        fs::read_to_string(&transcript_path).expect("read transcript"),
        first_transcript,
        "header-only write leaves transcript.jsonl byte-identical"
    );
    let loaded_header = read_session(&recipe_path).expect("read after header edit");
    assert_eq!(loaded_header.recipe.session_name, "改名");
    assert_eq!(loaded_header.recipe.last_seq, 1);

    let _ = session.ask("第二问");
    let loaded2 = read_session(&recipe_path).expect("read after second turn");
    assert_eq!(loaded2.recipe.last_seq, 2);
    assert_eq!(loaded2.transcript.len(), 2);
    assert_eq!(loaded2.transcript[1].seq, 2);
    assert!(loaded2.transcript[1].ts.is_some());
}

#[test]
fn uncommitted_transcript_tail_is_ignored_and_truncated_before_next_write() {
    use toptopduck_lib::persistence::read_session;

    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let transcript_path = recipe_path.with_file_name("transcript.jsonl");
    let first_provider =
        FakeProvider::new().scripted_tool_turn("第一问", ToolTurnReply::Text("第一答".into()));
    let mut session = Session::with_provider(Box::new(first_provider)).expect("session");
    session
        .bind_recipe(recipe_path.clone(), "原名".into())
        .expect("bind");
    let _ = session.ask("第一问");
    drop(session);

    let committed = fs::read_to_string(&transcript_path).expect("read committed transcript");
    // Crash after appending an uncommitted row (seq > last_seq) but before the
    // recipe rewrite: simulate a partial line past the committed boundary.
    let dirty = format!("{committed}{{\"seq\":2,\"entry\":\"Tur");
    fs::write(&transcript_path, &dirty).expect("seed tail");

    // Reopening validates only committed rows (seq <= last_seq=1); the
    // uncommitted tail is ignored. The post-open v8 header-shape write does
    // not touch the transcript.
    let second_provider =
        FakeProvider::new().scripted_tool_turn("第二问", ToolTurnReply::Text("第二答".into()));
    let mut reopened = Session::open_recipe(
        &recipe_path,
        Arc::new(CancelToken::new()),
        Box::new(second_provider),
        Default::default(),
        |_| {},
        |_| SourceResolution::Abort,
    )
    .expect("reopen ignores the uncommitted tail");
    assert_eq!(
        fs::read_to_string(&transcript_path).expect("read transcript"),
        dirty,
        "a header-only write leaves the transcript untouched"
    );
    assert_eq!(
        reopened.conversation().len(),
        1,
        "the uncommitted row never enters the rebuilt thread"
    );

    // The next terminal event truncates the uncommitted tail before appending
    // and reuses seq 2 without duplicating.
    let _ = reopened.ask("第二问");
    let loaded = read_session(&recipe_path).expect("read pair");
    assert_eq!(loaded.recipe.last_seq, 2);
    assert_eq!(loaded.transcript.len(), 2);
    assert_eq!(loaded.transcript[1].seq, 2);
    assert_eq!(
        fs::read_to_string(&transcript_path)
            .unwrap()
            .lines()
            .count(),
        2,
        "no duplicate seq rows linger on disk"
    );
}

#[test]
fn corrupt_committed_transcript_line_refuses_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let recipe_path = dir.path().join("s.json");
    let transcript_path = recipe_path.with_file_name("transcript.jsonl");
    let provider =
        FakeProvider::new().scripted_tool_turn("第一问", ToolTurnReply::Text("第一答".into()));
    let mut session = Session::with_provider(Box::new(provider)).expect("session");
    session
        .bind_recipe(recipe_path.clone(), "原名".into())
        .expect("bind");
    let _ = session.ask("第一问");
    drop(session);

    // Corrupt a row INSIDE the committed boundary (recipe.last_seq = 1).
    fs::write(
        &transcript_path,
        "{\"seq\":1,\"entry\":\"Turn\",\"data\":{\n",
    )
    .expect("corrupt transcript");
    let (_events, cb) = collect_events();
    let err = resume_defaults(&recipe_path, Arc::new(CancelToken::new()), cb)
        .err()
        .expect("a corrupt committed line must refuse the open");
    assert!(
        matches!(err, ResumeError::Load(LoadError::Parse(_))),
        "corruption inside the committed boundary is an honest parse error: {err:?}"
    );
}
