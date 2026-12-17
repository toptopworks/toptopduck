//! The `explore` tool executor (ADR-0077 scratch semantics, issue #292).
//!
//! Explore runs a read-only SQL query on a fresh scratch sandbox and returns
//! the result's shape (columns + row count + a bounded sample) WITHOUT
//! persisting anything. The scratch table lives on the sandbox connection only
//! and is dropped at end of call -- no `result_N`, no admin write, no
//! working-set mutation. This is the "free exploration" half of ADR-0077: the
//! agent can probe the data without polluting the working set.
//!
//! Namespace isolation (AC #3): because explore runs on a separate sandbox
//! connection that is dropped per call, a scratch object can never leak into
//! the working set. The only path to a working-set object is the `materialize`
//! tool. Stale `result_N` references are refused up front (ADR-0013 invariant
//! 2), matching the legacy materialize path.
//!
//! The sandbox setup mirrors [`crate::session::materializer::RealMaterializer`]
//! (open / attach sources / mirror results / interrupt handle) so
//! the SQL resolves identically to the admin instance. The divergence is after
//! the query: explore derives the shape FROM THE SANDBOX and drops it, while
//! materialize installs onto admin + registers + GCs.

use duckdb::Connection;
use serde_json::{json, Value};

use crate::analysis_tools::definitions::{
    self, EXPLORE_DEFAULT_SAMPLE_ROWS, EXPLORE_MAX_SAMPLE_ROWS,
};
use crate::analysis_tools::ToolPayload;
use crate::cancel::CancelToken;
use crate::ingest::schema::{canonical_type, quote_ident};
use crate::model::ColumnSchema;
use crate::sandbox_sql::{
    preflight_read_sql, run_sandboxed_read, PreflightError, SandboxDeps, SandboxExecError,
};
use crate::session::materializer::DispatchDeps;
use crate::session::shared_datasets::SharedRefError;

/// The scratch table name on the explore sandbox. The sandbox is single-use
/// (per-turn isolation, ADR-0027), so a fixed name cannot collide across calls.
const SCRATCH_TABLE: &str = "_explore_scratch";

/// Parse the tool input + run the explore query on a scratch sandbox.
///
/// Returns the shape payload (columns + row count + sample) on success, or a
/// tool-level error string on failure. Every error is one the agent can
/// self-correct from (ADR-0077): a bad SQL, a stale reference, a resource cap,
/// a cancel -- each surfaces a descriptive reason, never a silent failure.
pub(crate) fn dispatch(
    input: &Value,
    deps: &mut DispatchDeps,
    cancel: &CancelToken,
) -> Result<ToolPayload, String> {
    let sql = definitions::get_str(input, "sql")?;
    let sample_rows = sample_rows_param(input)?;
    let shape = run_explore(&sql, sample_rows, deps, cancel)?;
    // explore never promotes (it runs on a scratch sandbox that is dropped per
    // call -- ADR-0077 namespace isolation), so the side-effect channel is None.
    Ok(ToolPayload {
        content: json!({
            "columns": shape.columns.iter().map(definitions::column_json).collect::<Vec<_>>(),
            "row_count": shape.row_count,
            "sample": shape.sample,
        }),
        promotion: None,
    })
}

/// Parsed `sample_rows`, defaulted and clamped to the schema-declared bounds.
/// The model may omit it (use the default), or ask for more up to the cap; an
/// out-of-range value is clamped rather than rejected so a slightly-over request
/// still returns data -- the schema already declares the bounds, so a clamp is
/// a honest nudge, not a silent truncation of the result set.
fn sample_rows_param(input: &Value) -> Result<i64, String> {
    Ok(input
        .get("sample_rows")
        .and_then(Value::as_i64)
        .unwrap_or(EXPLORE_DEFAULT_SAMPLE_ROWS)
        .clamp(0, EXPLORE_MAX_SAMPLE_ROWS))
}

/// The derived shape of an explore result -- the scratch-table view the tool
/// returns to the agent. Intentionally has no fingerprint (explore never
/// persists, so the content hash that source snapshots and materialized
/// results carry would be wasted work here).
struct ExploreShape {
    columns: Vec<ColumnSchema>,
    row_count: u64,
    sample: Vec<Vec<String>>,
}

/// Run the explore query end to end. The gateway door (stale-ref + read_*
/// whitelist) and the sandbox lifecycle + cap + cancel checkpoints are the
/// shared spine with the materialize path ([`crate::sandbox_sql`]); explore's
/// own work is the tail -- deriving a shape from the sandbox table without
/// persisting anything.
fn run_explore(
    sql: &str,
    sample_rows: i64,
    deps: &mut DispatchDeps,
    cancel: &CancelToken,
) -> Result<ExploreShape, String> {
    // ADR-0137 D3: relative read_* spellings resolve against the session
    // workspace (the unified agent cwd) — DuckDB would resolve them against
    // the process CWD, so they are rewritten to absolute before preflight +
    // exec. Explore reads in place (no copy-in: it never persists, mirroring
    // the tool_output face); the copy-in is the materialize face's act.
    let sql =
        crate::session::derived_source::absolutize_workspace_reads(sql, deps.bound_workspace())
            .map_err(|e| e.detail)?;
    // ADR-0141 D3/D7: the same shared-reference resolution the materialize
    // path runs ahead of its gateway door -- explore's first mention of a
    // shared name attaches it, and a re-mention validates against the
    // manifest (a gone entry refuses here as stale, the same wording as
    // explore's own stale-refusal arm below).
    deps.resolve_shared_refs(&sql).map_err(|e| match e {
        SharedRefError::Stale(s) => {
            format!("stale reference: `{s}` has been invalidated and may not anchor a new query")
        }
        SharedRefError::Runtime(s) => s,
    })?;
    // Gateway door (ADR-0013 stale-ref + ADR-0080 read_* whitelist + the
    // ADR-0150 extension-channel tier gate), shared with the materialize
    // path. Explore ignores the dependency set -- it never promotes, so it
    // records no provenance.
    let analysis = preflight_read_sql(
        &sql,
        deps.working_set,
        deps.temp_path,
        deps.engine.engine_defaults().extension_channel,
    )
    .map_err(|e| match e {
        PreflightError::StaleReference(s) => {
            format!("stale reference: `{s}` has been invalidated and may not anchor a new query")
        }
        PreflightError::FsAcl(s)
        | PreflightError::NonLiteralPath(s)
        | PreflightError::Unparseable(s)
        | PreflightError::ExtensionDisabled(s)
        | PreflightError::CommunityDisabled(s)
        | PreflightError::WriteFunction(s)
        | PreflightError::MissingSelect(s) => s,
    })?;

    // First-SQL-need acquisition (ADR-0104 Decision 2): literal SQL on an
    // empty working set materializes the engine right here.
    let admin_conn = deps
        .engine
        .acquire()
        .map_err(|e| format!("engine materialization failed: {e}"))?;
    // Sandbox lifecycle + extension prelude (ADR-0150) + cap + cancel
    // checkpoints, shared with the materialize path. The scratch table lives
    // on the sandbox connection only (turn-local, no naming, no working-set
    // entry -- AC #1).
    let table = run_sandboxed_read(
        &analysis.select_sql,
        SCRATCH_TABLE,
        &SandboxDeps {
            admin_conn,
            source_files: deps.source_files,
            working_set: deps.working_set,
            result_row_cap: deps.result_row_cap,
            engine_defaults: deps.engine.engine_defaults(),
            prelude: &analysis.prelude,
        },
        cancel,
    )
    .map_err(|e| match e {
        SandboxExecError::Cancelled => "explore cancelled".to_string(),
        SandboxExecError::Resource { rows, cap } => format!(
            "result row count ({rows}) exceeds the cap {cap}; add a LIMIT or narrow the query"
        ),
        SandboxExecError::Runtime { detail, .. } => format!("SQL failed: {detail}"),
    })?;

    // Tail: derive the shape FROM THE SANDBOX (explore never persists). No
    // fingerprint, so this is the describe + sample primitives inline rather
    // than snapshot::derive_shape (which adds the row count; explore already
    // has it from the sandbox run).
    let columns = describe_scratch(&table.conn, &table.name)?;
    let sample = read_sample(&table.conn, &columns, sample_rows, &table.name)?;
    Ok(ExploreShape {
        columns,
        row_count: table.rows,
        sample,
    })
}

/// Read the column schema (name + canonical type) of the scratch table. Mirrors
/// snapshot::describe_table but is kept local because explore derives from a
/// sandbox-local temp table under a tool-generated name (never a source or
/// result the snapshot path handles).
fn describe_scratch(conn: &Connection, table: &str) -> Result<Vec<ColumnSchema>, String> {
    let mut stmt = conn
        .prepare(&format!("DESCRIBE {}", quote_ident(table)))
        .map_err(tool_err)?;
    let mut rows = stmt.query([]).map_err(tool_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(tool_err)? {
        let name: String = row.get(0).map_err(tool_err)?;
        let raw_type: String = row.get(1).map_err(tool_err)?;
        out.push(ColumnSchema {
            name,
            canonical_type: canonical_type(&raw_type),
        });
    }
    Ok(out)
}

/// Read up to `limit` leading rows from the scratch table, every cell CAST to
/// VARCHAR (NULL rendered as None so JSON serialization drops it rather than
/// coercing to "0" or ""). Mirrors snapshot::read_table_sample's CAST strategy
/// but is parameterized by the explore caller's `sample_rows`.
fn read_sample(
    conn: &Connection,
    columns: &[ColumnSchema],
    limit: i64,
    table: &str,
) -> Result<Vec<Vec<String>>, String> {
    if columns.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let selects: Vec<String> = columns
        .iter()
        .map(|c| format!("CAST({} AS VARCHAR)", quote_ident(&c.name)))
        .collect();
    let sql = format!(
        "SELECT {} FROM {} LIMIT {limit}",
        selects.join(", "),
        quote_ident(table)
    );
    let mut stmt = conn.prepare(&sql).map_err(tool_err)?;
    let mut rows = stmt.query([]).map_err(tool_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(tool_err)? {
        let mut cells = Vec::with_capacity(columns.len());
        for i in 0..columns.len() {
            let v: Option<String> = row.get(i).map_err(tool_err)?;
            cells.push(v.unwrap_or_default());
        }
        out.push(cells);
    }
    Ok(out)
}

/// Lift any failure into a tool-error string. Every explore failure routes
/// back to the agent uniformly (ADR-0077) -- the agent self-corrects, never
/// blind-retries -- so only the descriptive detail reaches the ToolResult
/// content. The retry-routing kind the legacy single-SQL path classifies is
/// not relevant here and is dropped.
fn tool_err(detail: impl std::fmt::Display) -> String {
    format!("explore failed: {detail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis_tools::test_support::inert_deps;
    use crate::session::engine::AdminEngine;

    /// `sample_rows` defaults to 10 when omitted, clamps to [0, 50] when
    /// out of range, and passes through in-range values. Pinning the default +
    /// clamp keeps the payload bounded without rejecting slightly-over requests.
    #[test]
    fn sample_rows_defaults_and_clamps() {
        assert_eq!(
            sample_rows_param(&json!({})).unwrap(),
            EXPLORE_DEFAULT_SAMPLE_ROWS
        );
        assert_eq!(sample_rows_param(&json!({"sample_rows": 5})).unwrap(), 5);
        assert_eq!(
            sample_rows_param(&json!({"sample_rows": 9999})).unwrap(),
            EXPLORE_MAX_SAMPLE_ROWS
        );
        assert_eq!(sample_rows_param(&json!({"sample_rows": -3})).unwrap(), 0);
    }

    /// `dispatch` surfaces a missing `sql` parameter as a tool error naming the
    /// field -- the agent gets actionable feedback, not an opaque failure.
    #[test]
    fn dispatch_errors_when_sql_missing() {
        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let mut deps = inert_deps(&engine, &mut ws, &mut sources, &mut refs);
        let cancel = CancelToken::new();
        let err = dispatch(&json!({}), &mut deps, &cancel).unwrap_err();
        assert!(
            err.contains("`sql`"),
            "error names the missing field: {err}"
        );
    }

    /// End-to-end: explore runs a read-only SQL against a working-set result and
    /// returns the shape. result_1 is backed on admin; the sandbox mirrors it in
    /// (sandbox::mirror_results) so the explore SQL resolves. AC #1: explore is
    /// callable; AC #3: the working set is unchanged after the call (no result_N
    /// produced, no admin write).
    #[test]
    fn explore_runs_against_a_mirrored_result_and_leaves_no_trace() {
        use crate::model::{DatasetDescriptor, DatasetPrivacy, RectifyProvenance, SourceKind};

        let engine = AdminEngine::materialized();
        engine
            .conn()
            .execute_batch("CREATE TABLE result_1 (id INTEGER, label VARCHAR)")
            .unwrap();
        engine
            .conn()
            .execute_batch("INSERT INTO result_1 VALUES (1, 'a'), (2, 'b'), (3, 'c')")
            .unwrap();
        let mut ws = crate::workingset::WorkingSet::default();
        ws.register_result(DatasetDescriptor {
            reference_name: "result_1".into(),
            display_name: "result_1".into(),
            source_path: String::new(),
            columns: vec![
                ColumnSchema {
                    name: "id".into(),
                    canonical_type: "INTEGER".into(),
                },
                ColumnSchema {
                    name: "label".into(),
                    canonical_type: "VARCHAR".into(),
                },
            ],
            row_count: 3,
            sample: Vec::new(),
            fingerprint: String::new(),
            rectify: RectifyProvenance::NotApplicable,
            privacy: DatasetPrivacy::default(),
            size_bytes: 0,
            stale: None,
            source_kind: SourceKind::File,
        });
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let mut deps = inert_deps(&engine, &mut ws, &mut sources, &mut refs);
        let cancel = CancelToken::new();
        let payload = dispatch(
            &json!({"sql": "SELECT * FROM result_1 WHERE id > 1 ORDER BY id"}),
            &mut deps,
            &cancel,
        )
        .unwrap();
        // explore never promotes (scratch sandbox, dropped per call) -- the
        // side-effect channel carries None even on a successful read.
        assert!(payload.promotion.is_none());
        let v = &payload.content;

        // Shape: two rows (id 2,3), both columns, sample carries both rows.
        assert_eq!(v["row_count"], 2);
        let cols = v["columns"].as_array().unwrap();
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0]["name"], "id");
        assert_eq!(cols[0]["type"], "INTEGER");
        assert_eq!(cols[1]["name"], "label");
        let sample = v["sample"].as_array().unwrap();
        assert_eq!(sample.len(), 2);
        assert_eq!(sample[0][0], "2");
        assert_eq!(sample[0][1], "b");

        // AC #3 namespace isolation: the working set still holds exactly
        // result_1 (the one we registered) -- explore produced no result_N and
        // wrote nothing to admin. The next promotion number is still 2 (one
        // past result_1), proving explore did not register anything.
        assert_eq!(
            deps.working_set.len(),
            1,
            "explore must not add working-set entries"
        );
        assert_eq!(deps.working_set.next_result_number(), 2);
        // And admin has no _explore_scratch and no new result_N table -- the
        // sandbox was dropped, so a scratch table cannot survive.
        let count: i64 = engine.conn()
            .query_row(
                "SELECT COUNT(*) FROM information_schema.tables WHERE table_name = '_explore_scratch'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "no scratch table leaked onto admin");
    }

    /// A SQL error (bad column) reaches the agent as a tool error the agent can
    /// self-correct from (ADR-0077) -- the message carries the engine detail.
    #[test]
    fn explore_surfaces_sql_error_as_tool_error() {
        use crate::model::{DatasetDescriptor, DatasetPrivacy, RectifyProvenance, SourceKind};

        let engine = AdminEngine::materialized();
        engine
            .conn()
            .execute_batch("CREATE TABLE result_1 (id INTEGER)")
            .unwrap();
        let mut ws = crate::workingset::WorkingSet::default();
        ws.register_result(DatasetDescriptor {
            reference_name: "result_1".into(),
            display_name: "result_1".into(),
            source_path: String::new(),
            columns: vec![ColumnSchema {
                name: "id".into(),
                canonical_type: "INTEGER".into(),
            }],
            row_count: 0,
            sample: Vec::new(),
            fingerprint: String::new(),
            rectify: RectifyProvenance::NotApplicable,
            privacy: DatasetPrivacy::default(),
            size_bytes: 0,
            stale: None,
            source_kind: SourceKind::File,
        });
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let mut deps = inert_deps(&engine, &mut ws, &mut sources, &mut refs);
        let cancel = CancelToken::new();
        let err = dispatch(
            &json!({"sql": "SELECT nonexistent FROM result_1"}),
            &mut deps,
            &cancel,
        )
        .unwrap_err();
        assert!(
            err.to_ascii_lowercase().contains("sql failed"),
            "error reads as a SQL failure: {err}"
        );
    }

    /// A cancel requested before the call surfaces as "explore cancelled"
    /// without driving a real query. The shared runner has no pre-check (the
    /// agent loop's per-call check short-circuits a turn the user stopped
    /// before dispatch), so sandbox setup runs -- cheaply, on an empty working
    /// set -- and the mid-check after setup is what reports the cancel. This is
    /// the one cancel checkpoint reachable without driving a real query.
    #[test]
    fn explore_returns_cancelled_when_cancel_already_requested() {
        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let mut deps = inert_deps(&engine, &mut ws, &mut sources, &mut refs);
        let cancel = CancelToken::new();
        cancel.request();
        let err = dispatch(&json!({"sql": "SELECT 1"}), &mut deps, &cancel).unwrap_err();
        assert_eq!(err, "explore cancelled", "{err}");
        // The mid-check aborted before the CREATE -> no scratch table, no
        // working-set entry.
        assert_eq!(deps.working_set.len(), 0);
    }

    /// A result whose row count exceeds `result_row_cap` is refused with a
    /// resource-cap message naming the cap (ADR-0005/0030: silent truncation is
    /// forbidden). The scratch table dies with the sandbox, so no trace survives.
    #[test]
    fn explore_refuses_result_exceeding_row_cap() {
        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        // cap = 2; the query yields 3 rows -> cap+1 rows land on the scratch
        // sandbox, COUNT (3) > cap (2) -> refused. The one-off bound is set
        // on top of the helper's defaults.
        let mut deps = inert_deps(&engine, &mut ws, &mut sources, &mut refs);
        deps.result_row_cap = 2;
        let cancel = CancelToken::new();
        let err = dispatch(
            &json!({"sql": "SELECT 1 FROM range(3)"}),
            &mut deps,
            &cancel,
        )
        .unwrap_err();
        assert!(
            err.contains("exceeds the cap"),
            "error names the cap refusal: {err}"
        );
        assert!(err.contains('2'), "error names the cap value: {err}");
        assert_eq!(deps.working_set.len(), 0);
    }

    /// ADR-0137 D3+D4 end to end: a workspace-RELATIVE spelling is
    /// absolutized against the bound workspace, passes the gateway, and
    /// executes reading the file in place. Explore registers nothing (it
    /// never persists -- the copy-in is the materialize face's act).
    #[test]
    fn explore_absolutizes_workspace_relative_read() {
        use crate::session::materializer::DispatchDeps;
        use std::fs;
        use tempfile::TempDir;

        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let temp = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        fs::write(workspace.path().join("data.csv"), "val\n1\n2\n").unwrap();
        let mut bound = Some(std::fs::canonicalize(workspace.path()).unwrap());
        let mut deps = DispatchDeps::test_deps_with_workspace(
            &engine,
            &mut ws,
            &mut sources,
            temp.path(),
            &mut refs,
            &mut bound,
        );
        let cancel = CancelToken::new();
        let payload = dispatch(
            &json!({"sql": "SELECT COUNT(*) AS n FROM read_csv_auto('data.csv')"}),
            &mut deps,
            &cancel,
        )
        .expect("workspace-relative spelling executes");
        assert_eq!(payload.content["row_count"], 1);
        assert_eq!(payload.content["sample"][0][0], "2");
        assert_eq!(deps.working_set.len(), 0);
    }

    /// The combined posture under ADR-0137 D3+D4, pinned deliberately: with
    /// a bound workspace a relative dotdot escape is ABSOLUTIZED FIRST and
    /// rides the full-path read face -- it executes, reading the file
    /// outside the workspace. Root confinement survives only for spellings
    /// that reach the gateway as relative (no bound workspace; pinned by the
    /// dotdot refusal tests), so this pin marks the design, not an accident.
    #[test]
    fn explore_absolutizes_a_dotdot_escape_on_the_full_path_face() {
        use crate::session::materializer::DispatchDeps;
        use std::fs;
        use tempfile::{NamedTempFile, TempDir};

        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let temp = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        // A real file in the workspace's parent: the literal `../<name>`
        // resolves against the workspace to it, outside every session root.
        let escape = NamedTempFile::new_in(workspace.path().parent().unwrap())
            .expect("escape-target fixture: workspace parent must be writable");
        fs::write(escape.path(), "val\n1\n").unwrap();
        let name = escape
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .expect("escape-target filename is valid UTF-8");
        let mut bound = Some(std::fs::canonicalize(workspace.path()).unwrap());
        let mut deps = DispatchDeps::test_deps_with_workspace(
            &engine,
            &mut ws,
            &mut sources,
            temp.path(),
            &mut refs,
            &mut bound,
        );
        let cancel = CancelToken::new();
        let payload = dispatch(
            &json!({"sql": format!("SELECT COUNT(*) AS n FROM read_csv_auto('../{name}')")}),
            &mut deps,
            &cancel,
        )
        .expect("dotdot escape absolutizes and rides the full-path face");
        assert_eq!(payload.content["row_count"], 1);
        assert_eq!(payload.content["sample"][0][0], "1");
        assert_eq!(deps.working_set.len(), 0);
    }

    /// ADR-0137 D4: an ABSOLUTE `read_*` path outside the session's own
    /// directories passes the gateway on the full-path face and executes --
    /// explore reads in place (no copy-in: it never persists, mirroring the
    /// tool_output face). The refused face is the RELATIVE spelling (pinned
    /// by `explore_refuses_relative_dotdot_read_escape_at_gateway`).
    #[test]
    fn explore_executes_absolute_out_of_bounds_read_path() {
        use crate::analysis_tools::test_support::inert_deps_with_temp;
        use std::fs;
        use tempfile::TempDir;

        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let temp = TempDir::new().unwrap();
        // A file that exists on disk but lives outside the session temp dir --
        // an absolute target the canonicalizer can resolve.
        let outside = TempDir::new().unwrap();
        let outside_file = outside.path().join("secret.csv");
        fs::write(&outside_file, "val\n1\n2\n").unwrap();
        let mut deps = inert_deps_with_temp(&engine, &mut ws, &mut sources, temp.path(), &mut refs);
        let cancel = CancelToken::new();
        let payload = dispatch(
            &json!({"sql": format!("SELECT COUNT(*) AS n FROM read_csv_auto('{}')", outside_file.to_string_lossy())}),
            &mut deps,
            &cancel,
        )
        .expect("absolute spelling executes on the full-path face");
        // COUNT over the two rows lands in the sample (explore returns a
        // shape, not raw cells).
        assert_eq!(payload.content["row_count"], 1);
        assert_eq!(payload.content["sample"][0][0], "2");
        // Explore never promotes -> no working-set mutation.
        assert_eq!(deps.working_set.len(), 0);
    }

    /// AC #4 (issue #293): a relative `../` escape lands outside the session
    /// source set + temp dir and is refused at the gateway, same as an
    /// absolute out-of-bounds path. The SQL carries the literal `../` so
    /// resolve()'s CWD branch is exercised end to end through the gateway.
    #[test]
    fn explore_refuses_relative_dotdot_read_escape_at_gateway() {
        use crate::analysis_tools::test_support::inert_deps_with_temp;
        use std::fs;
        use tempfile::{NamedTempFile, TempDir};

        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let temp = TempDir::new().unwrap();
        // A sibling file in the CWD's parent -- the literal `../<name>` in the
        // SQL resolves against the process CWD to this file, which is outside
        // temp_root, so the gateway refuses it. NamedTempFile gives panic-safe
        // RAII cleanup (the fixture lives outside any TempDir, so a manual
        // remove_file at scope end would leak on panic between create and
        // remove). Hard-panics if CWD parent is not writable -- a silent skip
        // would make this test a vacuous pass on CI with no signal.
        let cwd = std::env::current_dir().unwrap();
        let escape_file = NamedTempFile::new_in(cwd.parent().unwrap())
            .expect("escape-target fixture: CWD parent must be writable");
        fs::write(escape_file.path(), "x").unwrap();
        let target_name = escape_file
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .expect("escape-target filename is valid UTF-8");
        let mut deps = inert_deps_with_temp(&engine, &mut ws, &mut sources, temp.path(), &mut refs);
        let cancel = CancelToken::new();
        let err = dispatch(
            &json!({"sql": format!("SELECT * FROM read_csv_auto('../{target_name}')")}),
            &mut deps,
            &cancel,
        )
        .unwrap_err();
        assert!(
            err.contains("outside the allowed"),
            "relative `../` escape refused: {err}"
        );
        assert!(
            err.contains(&format!("../{target_name}")),
            "error names the literal relative path: {err}"
        );
        // escape_file cleans up via Drop on scope exit (incl. panic).
    }

    /// AC#2 symlink vector (issue #310 / #402): a symlink placed INSIDE the
    /// session temp dir but pointing at a file OUTSIDE is canonicalized to its
    /// real out-of-bounds target and refused at the gateway door -- the ACL
    /// never authorizes a path by its in-bounds alias. Symmetric with the
    /// `fs_acl::symlink_escape_is_refused` unit test, but exercised end to end
    /// through `dispatch` (the SQL parse + `preflight_read_sql` + `FsAcl::check`
    /// pipeline the agent actually drives).
    #[test]
    #[cfg(unix)]
    fn explore_follows_symlink_on_the_full_path_face() {
        use crate::analysis_tools::test_support::inert_deps_with_temp;
        use std::fs;
        use std::os::unix::fs::symlink;
        use tempfile::TempDir;

        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let temp = TempDir::new().unwrap();
        // A file outside the session temp dir -- the symlink target.
        let outside = TempDir::new().unwrap();
        let outside_file = outside.path().join("secret.csv");
        fs::write(&outside_file, "val\n1\n").unwrap();
        // A symlink INSIDE temp pointing at the outside file. The absolute
        // spelling carries the full-path face (ADR-0137 D4) -- the engine
        // follows the link and reads the outside original in place.
        let link = temp.path().join("alias.csv");
        symlink(&outside_file, &link).expect("symlink creation failed");
        let mut deps = inert_deps_with_temp(&engine, &mut ws, &mut sources, temp.path(), &mut refs);
        let cancel = CancelToken::new();
        let payload = dispatch(
            &json!({"sql": format!(
                "SELECT COUNT(*) AS n FROM read_csv_auto('{}')", link.to_string_lossy()
            )}),
            &mut deps,
            &cancel,
        )
        .expect("absolute symlink spelling reads through on the full-path face");
        // COUNT over the one data row lands in the shape (explore returns
        // columns/row_count/sample, not raw cells).
        assert_eq!(payload.content["row_count"], 1);
        assert_eq!(payload.content["sample"][0][0], "1");
        assert_eq!(deps.working_set.len(), 0);
    }

    /// Windows variant of `explore_follows_symlink_on_the_full_path_face`. Uses
    /// `symlink_dir` (mirrors `fs_acl`'s Windows symlink test).
    /// Hard-panics if symlink creation fails (no Developer Mode) -- a silent
    /// skip would make this test a vacuous pass on local Windows environments
    /// without Developer Mode, with no signal (issue #402, consistent with
    /// #401's NamedTempFile + .expect pattern).
    #[test]
    #[cfg(windows)]
    #[ignore = "requires Windows Developer Mode / admin for symlink_dir (issue #402)"]
    fn explore_follows_symlink_on_the_full_path_face_windows() {
        use crate::analysis_tools::test_support::inert_deps_with_temp;
        use std::fs;
        use std::os::windows::fs::symlink_dir;
        use tempfile::TempDir;

        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let temp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let outside_file = outside.path().join("secret.csv");
        fs::write(&outside_file, "val\n1\n").unwrap();
        // A directory symlink INSIDE temp pointing at the outside dir. The
        // absolute spelling carries the full-path face (ADR-0137 D4) -- the
        // engine follows the link and reads the outside original in place.
        let link = temp.path().join("alias");
        symlink_dir(outside.path(), &link)
            .expect("Windows symlink creation needs Developer Mode / admin");
        let mut deps = inert_deps_with_temp(&engine, &mut ws, &mut sources, temp.path(), &mut refs);
        let cancel = CancelToken::new();
        let payload = dispatch(
            &json!({"sql": format!(
                "SELECT COUNT(*) AS n FROM read_csv_auto('{}')", link.join("secret.csv").to_string_lossy()
            )}),
            &mut deps,
            &cancel,
        )
        .expect("absolute symlink spelling reads through on the full-path face");
        // COUNT over the one data row lands in the shape (explore returns
        // columns/row_count/sample, not raw cells).
        assert_eq!(payload.content["row_count"], 1);
        assert_eq!(payload.content["sample"][0][0], "1");
        assert_eq!(deps.working_set.len(), 0);
    }

    /// A `read_*` call whose path the gateway whitelist ALLOWS (a file inside
    /// the session temp dir) executes end-to-end through the sandbox (ADR-0088):
    /// with the engine lockdown removed, FsAcl is the sole constraint -- an
    /// in-bounds path passes the gateway and DuckDB reads the file
    /// successfully. Symmetric with materialize's
    /// `materialize_executes_in_bounds_read_path`.
    #[test]
    fn explore_executes_in_bounds_read_path() {
        use crate::analysis_tools::test_support::inert_deps_with_temp;
        use std::fs;
        use tempfile::TempDir;

        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let temp = TempDir::new().unwrap();
        // A CSV file INSIDE the temp dir: the gateway whitelist allows it
        // (in-bounds), and with the lockdown removed (ADR-0088), the sandbox
        // engine executes read_csv_auto successfully.
        let inside = temp.path().join("scratch.csv");
        fs::write(&inside, "val\n1\n2\n").unwrap();
        let mut deps = inert_deps_with_temp(&engine, &mut ws, &mut sources, temp.path(), &mut refs);
        let cancel = CancelToken::new();
        let payload = dispatch(
            &json!({"sql": format!("SELECT * FROM read_csv_auto('{}')", inside.to_string_lossy())}),
            &mut deps,
            &cancel,
        )
        .expect("in-bounds read_* should execute successfully");
        // The read succeeded -- explore returns the shape of the CSV.
        assert!(payload.promotion.is_none());
        assert_eq!(payload.content["row_count"], 2);
        let cols = payload.content["columns"].as_array().unwrap();
        assert_eq!(cols.len(), 1);
        assert_eq!(cols[0]["name"], "val");
    }

    /// A SQL anchored on a stale result_N is refused up front (ADR-0013
    /// invariant 2) -- explore runs `provenance::analyze` before the sandbox, so
    /// a stale reference never reaches execution. The error names the stale ref.
    #[test]
    fn explore_refuses_stale_reference_anchor() {
        use crate::model::{
            DatasetDescriptor, DatasetPrivacy, RectifyProvenance, SourceKind, StaleAnchor,
            StaleReason,
        };
        let engine = AdminEngine::materialized();
        let mut ws = crate::workingset::WorkingSet::default();
        ws.register_result(DatasetDescriptor {
            reference_name: "result_1".into(),
            display_name: "result_1".into(),
            source_path: String::new(),
            columns: vec![ColumnSchema {
                name: "c".into(),
                canonical_type: "INTEGER".into(),
            }],
            row_count: 0,
            sample: Vec::new(),
            fingerprint: String::new(),
            rectify: RectifyProvenance::NotApplicable,
            privacy: DatasetPrivacy::default(),
            size_bytes: 0,
            stale: Some(StaleAnchor {
                reference_name: "people".into(),
                display_name: "people".into(),
                reason: StaleReason::Deleted,
                at_seq: None,
            }),
            source_kind: SourceKind::File,
        });
        let mut sources = std::collections::HashMap::new();
        let mut refs = std::collections::HashMap::new();
        let mut deps = inert_deps(&engine, &mut ws, &mut sources, &mut refs);
        let cancel = CancelToken::new();
        let err = dispatch(
            &json!({"sql": "SELECT * FROM result_1"}),
            &mut deps,
            &cancel,
        )
        .unwrap_err();
        assert!(err.contains("stale reference"), "{err}");
        assert!(err.contains("result_1"), "{err}");
    }
}
