//! The materialize step, abstracted behind a trait (ADR-0053).
//!
//! "Execute provider SQL on a sandboxed instance + install result_N onto
//! admin + derive its shape + register the working set" is the promotion
//! mechanism behind the `materialize` built-in tool (ADR-0077): the agent
//! runtimes' shared dispatch core ([`crate::session::turn_dispatch`]) routes the tool here,
//! and a tool-level [`ExecErrorKind`] routes back to the model for
//! self-correction rather than failing the turn. Splitting the step behind
//! [`Materializer`] lets a unit test inject a scripted [`ExecErrorKind`]
//! without touching DuckDB -- the resume replay + tool dispatch paths become
//! precisely testable (Resource / StaleReference / Runtime), where the live
//! path could only reach those branches indirectly via real SQL.
//!
//! The trait is object-safe (no generics, no `Self` return) so the `Session`
//! holds `Box<dyn Materializer>` -- dyn, not generic, so it does not
//! parameterize `commands.rs` / `lib.rs` (ADR-0053 Decision 4). Live state
//! (admin engine, source paths, working set, caps) is aggregated in the
//! Session root and borrowed per turn via [`DispatchDeps`]; the materializer owns
//! none of it (ADR-0053 Decision 4 -- stateless, owned by none).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use duckdb::Connection;

use crate::cancel::CancelToken;
use crate::guardrail::{ExecError, ExecErrorKind};
use crate::ingest::schema::quote_ident;
use crate::model::{DatasetDescriptor, DatasetPrivacy, RectifyProvenance, SourceKind};
use crate::sandbox_sql::{
    preflight_read_sql, run_sandboxed_read, PreflightError, SandboxDeps, SandboxExecError,
};
use crate::session::engine::AdminEngine;
use crate::session::shared_datasets::SharedRefError;
use crate::session::{derived_source, sandbox, snapshot::derive_shape};
use crate::workingset::WorkingSet;

/// Cached derived-source registration (issue #440). Stores the catalog ref
/// name alongside a file fingerprint (mtime + size) so a cache hit can detect
/// that the underlying `tool_output` file was overwritten since first
/// registration — avoiding silent stale-data reuse (review H1).
#[derive(Clone, Debug)]
pub(crate) struct CachedDerivedRef {
    pub ref_name: String,
    mtime: SystemTime,
    size: u64,
}

impl CachedDerivedRef {
    /// Capture the catalog ref name + file fingerprint at registration time.
    /// Falls back to `UNIX_EPOCH` / size 0 if metadata is unavailable, which
    /// forces a mismatch on the next lookup (safe — just re-registers).
    pub(crate) fn new(ref_name: String, path: &Path) -> Self {
        let (mtime, size) = std::fs::metadata(path)
            .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()))
            .unwrap_or((SystemTime::UNIX_EPOCH, 0));
        Self {
            ref_name,
            mtime,
            size,
        }
    }

    /// True if the file at `path` still matches the fingerprint captured at
    /// registration time (mtime + size). A mismatch means the file was
    /// overwritten since first registration (review H1).
    pub(crate) fn file_matches(&self, path: &Path) -> bool {
        std::fs::metadata(path)
            .map(|m| {
                m.modified().unwrap_or(SystemTime::UNIX_EPOCH) == self.mtime && m.len() == self.size
            })
            .unwrap_or(false)
    }
}

/// The shared session state a tool dispatch borrows (ADR-0053 Decision 4):
/// the on-demand admin engine source, the source snapshot paths and
/// reader-recording carrier, the mutable working set and resource caps, the
/// temp path and snapshot drop dir, the workspace axis (registry record,
/// binding slot, lazy-mint root), and the tool-output reference cache.
/// Aggregated in the Session root and borrowed per turn -- the materializer
/// is stateless and owns none of this.
///
/// Disjoint borrows via a struct let one call site hand a materializer
/// `&mut working_set` alongside `&engine` / `&mut source_files` / `&temp_path`
/// without widening to `&mut Session`. The `&mut source_files` lets a
/// materialize step register derived sources mid-turn (issue #433,
/// ADR-0087 D4).
pub(crate) struct DispatchDeps<'a> {
    /// The on-demand admin engine source (ADR-0104 Decision 2): turn assembly
    /// borrows the unit WITHOUT resolving the connection -- only the actual
    /// consumers (built-in tools, derived-source attach, ghost rollback)
    /// resolve it at their execution point. The reference never crosses
    /// threads; it lives inside the session lock for the turn's duration.
    pub engine: &'a AdminEngine,
    /// `&mut` so a materialize step can register derived sources (issue #433,
    /// ADR-0087 D4): a `read_*` referencing a `tool_output` file or a durable
    /// full-path original (ADR-0137 D4) triggers copy_in + ATTACH, inserting
    /// a new snapshot path here.
    pub source_files: &'a mut HashMap<String, std::path::PathBuf>,
    /// The reader-recording carrier (ADR-0137 D4): `Some` borrows the
    /// persister's `source_readers` map so a derived registration records
    /// the fn-named reader and the resume legs refill it, for `SourceRef`
    /// persistence at settle. `None` (test constructors) disconnects
    /// recording, mirroring the workspace axis.
    pub source_readers: Option<&'a mut HashMap<String, String>>,
    pub working_set: &'a mut WorkingSet,
    pub result_row_cap: u64,
    pub result_count_cap: usize,
    pub temp_path: &'a Path,
    /// The workspace registry's record face (ADR-0138, issue #1384):
    /// `Some` borrows the session's seated ledger so a FRESH default mint
    /// through [`Self::launch_dir`] records the workspace's first use;
    /// `None` (test constructors, the resume replay) disconnects
    /// recording, mirroring the workspace axis.
    pub workspace_registry: Option<&'a crate::workspace::WorkspaceRegistry>,
    /// The session's workspace binding slot (ADR-0137, issue #1381):
    /// borrowed `&mut` from the session's runtime facts so the FIRST
    /// disk-need moment (CLI launch or workspace-tool call, issue #1896)
    /// mints the default timestamped workspace through the session's single
    /// storage (the mint then reaches the next recipe persist). `None`
    /// (test constructors) disconnects the axis -- the launch cwd then
    /// stays the session temp dir. Read by [`DispatchDeps::launch_dir`] and
    /// [`DispatchDeps::ensure_workspace`].
    pub workspace: Option<&'a mut Option<PathBuf>>,
    /// The lazy-mint source -- the fixed product-domain workspaces root,
    /// the DEFAULT sessions root's sibling (ADR-0137, issue #1381); `None`
    /// disables minting. Consulted only through [`DispatchDeps::launch_dir`]
    /// / [`DispatchDeps::ensure_workspace`]: a seated root is ignored while
    /// the `workspace` slot is disconnected (test constructors).
    pub workspaces_root: Option<PathBuf>,
    /// Where source copy-in drops `<ref>.duckdb` snapshots: the bound session
    /// tree's `snapshots/` (ADR-0136 D1) or the temp dir (unbound). Owned --
    /// computed once at deps assembly from the session's binding.
    pub snapshot_dir: PathBuf,
    /// Session-level ephemeral cache: referenced file path to a cached
    /// derived-source registration (issue #440; generalized to full-path
    /// references by ADR-0137 D4 — tool_output keys are the literal path,
    /// full-path keys the canonical one). Prevents re-staging + re-copy_in +
    /// re-ATTACH when the same file is referenced across multiple materialize
    /// calls. Each entry stores the catalog ref name plus a file fingerprint
    /// (mtime + size) for staleness detection. Lives on Session, cleared on
    /// drop. Not persisted to recipe — resume reconstructs refs from recipe
    /// SQL.
    pub tool_output_refs: &'a mut HashMap<String, CachedDerivedRef>,
    /// The session's shared-dataset attach table (ADR-0141 D3/D6/D9): the lazy
    /// attach + fingerprint validation resolve through it before the gateway
    /// door. `None` (test constructors) disconnects the shared face -- shared
    /// references then behave as plain unknown names.
    pub shared_attaches: Option<&'a mut crate::session::shared_datasets::SharedAttaches>,
}

impl<'a> DispatchDeps<'a> {
    /// The cwd for an agent-authored process launch (ADR-0137, issue #1381):
    /// the bound workspace, lazily minted at the first disk-need moment (CLI
    /// launch or workspace-tool call, issue #1896) when the session was
    /// created without a directory. Falls back to the session temp dir only
    /// while no workspace exists and minting is unavailable (disconnected
    /// axis / no mint source / test constructors). Facade over
    /// [`crate::session::workspace::launch_cwd`] -- the CLI-tool dispatch arm
    /// resolves its spawn cwd here so the built-in runtime's relative-path
    /// base matches the external runtime's cwd.
    pub(crate) fn launch_dir(&mut self) -> Result<PathBuf, String> {
        crate::session::workspace::launch_cwd(
            self.workspace.as_deref_mut(),
            self.workspaces_root.as_deref(),
            self.temp_path,
            self.workspace_registry,
        )
    }

    /// Ensure the workspace for a workspace-tool call (issue #1896): the
    /// same lazy-mint mount point as [`Self::launch_dir`] -- a directory-less
    /// session's first workspace-tool call mints, binds and records the
    /// default timestamped workspace, and an already-bound directory that was
    /// reclaimed is re-created. Returns `None` when no workspace is bound
    /// afterwards (disconnected axis, no mint source, or a failed
    /// mint): the tool arm then
    /// refuses with `no session workspace is bound`. Reuses `launch_dir`'s
    /// mount point (one mint/bind/record/rebuild implementation), so
    /// #1406's "no lazy mint from a write" premise narrows to the
    /// disconnected-axis / mint-less / failed-mint domain.
    pub(crate) fn ensure_workspace(&mut self) -> Option<PathBuf> {
        // A disconnected axis stays disconnected even with a seated root
        // (test constructors): never mint without a slot to bind.
        self.workspace.as_ref()?;
        // Fallible mint/rebuild: on Err the slot stays unbound after a
        // fresh mint (-> None, the refusal pin) or keeps the bound path
        // after a failed rebuild (the wildcard walks report their own
        // cannot-read error; a wildcard-free glob naming folds a missing
        // root into "no files matched"). The model cannot act on the io
        // detail, so the refusal stays configuration-shaped and the
        // dropped Err is warn-logged for the operator trail (ADR-0077).
        if let Err(detail) = self.launch_dir() {
            log::warn!(
                target: "toptopduck::session",
                "workspace mint/rebuild failed for a workspace-tool call: {detail}"
            );
        }
        self.bound_workspace().map(Path::to_path_buf)
    }

    /// The bound workspace path, if the axis is connected AND a workspace is
    /// bound (ADR-0137). Read-only view for SQL read-path resolution: the
    /// derived-source faces absolutize relative `read_*` spellings against
    /// it. A SQL read never mints -- minting stays at the launch or
    /// workspace-tool moment (`launch_dir` / `ensure_workspace`, issue
    /// #1896).
    pub(crate) fn bound_workspace(&self) -> Option<&Path> {
        self.workspace.as_deref().and_then(|slot| slot.as_deref())
    }

    /// ADR-0141 D3/D7: resolve the SQL's shared-dataset references ahead of
    /// the gateway door -- a first mention lazily attaches (hard link +
    /// READ_ONLY attach + register), and an already-referenced attach
    /// validates against the workspace manifest (a fingerprint change
    /// re-attaches the new content; a gone entry retires the name + cascade
    /// and refuses, as stale). No-op for unbound sessions (or a disconnected
    /// shared axis).
    pub(crate) fn resolve_shared_refs(&mut self, sql: &str) -> Result<(), SharedRefError> {
        if let (Some(workspace), Some(attaches)) = (
            self.bound_workspace().map(std::path::Path::to_path_buf),
            self.shared_attaches.as_deref_mut(),
        ) {
            crate::session::shared_datasets::resolve_refs(
                sql,
                self.engine,
                self.source_files,
                self.working_set,
                &self.snapshot_dir,
                &workspace,
                attaches,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
impl<'a> DispatchDeps<'a> {
    /// Build `DispatchDeps` with default caps (1 000 rows / 100 results) over a
    /// materialized in-memory engine + real temp dir. The one DispatchDeps
    /// constructor carrying the cap literals; every other fixture (the tools
    /// `test_support` wrappers, resume, gateway) delegates here so the field
    /// list stays in one place.
    pub(crate) fn test_deps(
        engine: &'a AdminEngine,
        ws: &'a mut WorkingSet,
        source_files: &'a mut HashMap<String, std::path::PathBuf>,
        temp_path: &'a Path,
        tool_output_refs: &'a mut HashMap<String, CachedDerivedRef>,
    ) -> Self {
        DispatchDeps {
            engine,
            source_files,
            source_readers: None,
            working_set: ws,
            result_row_cap: 1_000,
            result_count_cap: 100,
            temp_path,
            workspace: None,
            workspaces_root: None,
            workspace_registry: None,
            snapshot_dir: temp_path.to_path_buf(),
            tool_output_refs,
            shared_attaches: None,
        }
    }

    /// [`Self::test_deps`] with the workspace axis connected and a bound
    /// path (ADR-0137 D3) — for the relative read_* resolution faces.
    pub(crate) fn test_deps_with_workspace<'b>(
        engine: &'a AdminEngine,
        ws: &'a mut WorkingSet,
        source_files: &'a mut HashMap<String, std::path::PathBuf>,
        temp_path: &'a Path,
        tool_output_refs: &'a mut HashMap<String, CachedDerivedRef>,
        workspace: &'b mut Option<std::path::PathBuf>,
    ) -> Self
    where
        'b: 'a,
    {
        let mut deps =
            DispatchDeps::test_deps(engine, ws, source_files, temp_path, tool_output_refs);
        deps.workspace = Some(workspace);
        deps
    }
}

/// Execute provider SQL + materialize `result_N` + register the working set
/// (ADR-0053). The trait is object-safe: no generic methods, no `Self` return,
/// so a `Box<dyn Materializer>` lands cleanly on the Session -- shared by the
/// agent loop's `materialize` tool dispatch and the Resumer -- without
/// type-parameterizing it.
///
/// Stateless by contract -- all live state rides `deps`. `RealMaterializer`
/// is a zero-sized struct; a test injects `FakeMaterializer` to script an
/// `ExecErrorKind` per call without touching DuckDB.
pub(crate) trait Materializer: Send {
    /// Run the provider SQL on a sandboxed instance, install `result_name`
    /// onto admin, derive its shape, register it in the working set, and run
    /// stale-result GC. The caller computes `result_name` (a failed attempt
    /// registers nothing, so `next_result_number` is stable across retries --
    /// ADR-0022); resume passes the recipe's recorded name verbatim so a
    /// stale gap does not renumber the live chain.
    fn try_materialize(
        &self,
        sql: &str,
        cancel: &CancelToken,
        result_name: String,
        deps: &mut DispatchDeps,
    ) -> Result<DatasetDescriptor, ExecError>;
}

/// The production materializer: runs provider SQL on a sandboxed instance,
/// installs the result on admin, derives its shape, registers it, and reclaims
/// the oldest stale results past the cap. Structurally a move of the pre-
/// refactor `Session::try_materialize` (ADR-0053), with one behavior change in
/// #334: the path now also runs the FsAcl `read_*` whitelist (shared with
/// explore via `sandbox_sql::preflight_read_sql`), so an out-of-bounds
/// `read_*` surfaces as a structured error. Stateless; the `RealMaterializer`
/// value carries no data and exists only to anchor the `impl`.
pub(crate) struct RealMaterializer;

impl Materializer for RealMaterializer {
    fn try_materialize(
        &self,
        sql: &str,
        cancel: &CancelToken,
        result_name: String,
        deps: &mut DispatchDeps,
    ) -> Result<DatasetDescriptor, ExecError> {
        // result_N is max+1, never reused (ADR-0022). The caller computes the
        // name: the live turn path derives next_result_number per attempt (a
        // failed attempt registers nothing, so N is stable across retries);
        // Resumer::replay passes the recipe's recorded name verbatim so a stale
        // gap (e.g. result_1 dead, result_2 live) does not renumber the live
        // turn -- the chain recreates each result_N under its stable identity.

        // Derived source persistence (issue #433, ADR-0087 D4; extended to
        // full-path references by ADR-0137 D4): detect read_* calls
        // referencing eligible files, copy each into a
        // persistent snapshot + ATTACH + register in the working set, and
        // rewrite the SQL to use catalog references ("ref".data). This MUST
        // run before preflight — provenance::analyze only tracks
        // TableFactor::Table (catalog refs), not TableFactor::Function
        // (read_csv_auto), so the rewrite is a hard requirement for stale
        // cascade coverage. On resume, the recipe's SQL already has catalog
        // refs (recorded from the rewritten SQL), so this is a no-op then.
        let sql = derived_source::process(sql, deps)?;

        // ADR-0141 D3/D7: resolve the SQL's shared-dataset references ahead
        // of the gateway door (lazy first attach + manifest validation).
        // No-op for unbound sessions.
        deps.resolve_shared_refs(&sql).map_err(|e| match e {
            SharedRefError::Stale(s) => ExecError::new(ExecErrorKind::StaleReference, s),
            SharedRefError::Runtime(s) => ExecError::new(ExecErrorKind::Runtime, s),
        })?;

        // Gateway door (ADR-0013 stale-ref + ADR-0080 read_* whitelist + the
        // ADR-0150 extension-channel tier gate), shared with the explore
        // path. The materialize path also runs the FsAcl whitelist (issue
        // #334) so an out-of-bounds read_* becomes a structured "outside the
        // allowed area" error.
        // refs are held for the post-install provenance record (issue #40).
        let analysis = preflight_read_sql(
            &sql,
            deps.working_set,
            deps.temp_path,
            deps.engine.engine_defaults().extension_channel,
        )
        .map_err(|e| match e {
            PreflightError::StaleReference(s) => ExecError::new(ExecErrorKind::StaleReference, s),
            PreflightError::FsAcl(s)
            | PreflightError::NonLiteralPath(s)
            | PreflightError::Unparseable(s)
            | PreflightError::ExtensionDisabled(s)
            | PreflightError::CommunityDisabled(s)
            | PreflightError::WriteFunction(s)
            | PreflightError::MissingSelect(s) => ExecError::new(ExecErrorKind::Runtime, s),
        })?;

        // Acquire the admin connection once at this execution point (ADR-0104
        // Decision 2): this is the materialization point when the turn's SQL
        // is the session's first need, and the steps below (sandbox mirror,
        // install, derive, rollback) all reuse the same borrow.
        let admin = deps.engine.acquire().map_err(|e| {
            ExecError::new(
                ExecErrorKind::Runtime,
                format!("engine materialization failed: {e}"),
            )
        })?;

        // Sandbox lifecycle + extension prelude (ADR-0150) + cap + cancel
        // checkpoints, shared with the explore path. The new result_N lands
        // on the sandbox first; the tail below installs it onto admin.
        let table = run_sandboxed_read(
            &analysis.select_sql,
            &result_name,
            &SandboxDeps {
                admin_conn: admin,
                source_files: deps.source_files,
                working_set: deps.working_set,
                result_row_cap: deps.result_row_cap,
                engine_defaults: deps.engine.engine_defaults(),
                prelude: &analysis.prelude,
            },
            cancel,
        )
        .map_err(|e| match e {
            SandboxExecError::Cancelled => {
                ExecError::new(ExecErrorKind::Cancelled, "查询已取消".to_string())
            }
            SandboxExecError::Resource { rows, cap } => ExecError::new(
                ExecErrorKind::Resource,
                format!("结果行数（{rows}）超过上限 {cap}"),
            ),
            SandboxExecError::Runtime { kind, detail } => ExecError::new(kind, detail),
        })?;

        // Install the new result onto admin (Value mirror). A failure can leave
        // a partial result_N on admin, so roll it back (ADR-0022 never-reused).
        if let Err(e) = sandbox::install_result(admin, &table.conn, &result_name, &result_name) {
            let detail = rollback_result(admin, &result_name, e.detail);
            return Err(ExecError::new(ExecErrorKind::Runtime, detail));
        }

        // Derive the result's shape from admin's installed table -- the same
        // shape-only derivation a source snapshot uses (DRY); the result
        // carries no fingerprint (identity = the reference name, issue #1507).
        // A derive failure still rolls back result_N (an orphan table would
        // wedge later turns, ADR-0022).
        let shape = match derive_shape(admin, &result_name) {
            Ok(shape) => shape,
            Err(e) => {
                let detail = rollback_result(admin, &result_name, e.to_string());
                return Err(ExecError::new(ExecErrorKind::Runtime, detail));
            }
        };
        let descriptor = DatasetDescriptor {
            reference_name: result_name.clone(),
            display_name: result_name.clone(),
            source_path: String::new(), // derived -- no source file (ADR-0004)
            columns: shape.columns,
            row_count: shape.row_count,
            sample: shape.sample,
            fingerprint: String::new(), // no identity: a result IS its name
            // A result lives in the session DB, no snapshot file (ADR-0024).
            size_bytes: 0,
            rectify: RectifyProvenance::NotApplicable,
            privacy: DatasetPrivacy::default(),
            stale: None,
            source_kind: SourceKind::File,
        };
        // Record the just-materialized result's provenance (issue #40,
        // ADR-0025): the dependency set the pre-check computed. The cascade
        // reads this on a later source delete to find dependents. Recorded
        // under `result_name` (stable identity) AFTER register_result, so the
        // member_names snapshot at analyze time already excluded this new
        // result -- no self-dependency. `analysis.refs` was pre-intersected
        // with the then-live working set (members present at the parse moment).
        deps.working_set.register_result(descriptor.clone());
        deps.working_set
            .record_provenance(&result_name, analysis.refs, analysis.precision);

        // GC cap (ADR-0013 M=100, issue #42): if the result_N total now
        // exceeds the cap, auto-reclaim the oldest stale results. The fresh
        // result is active (stale is None), so it is never a candidate; active
        // results survive even when older than every stale result. Reclaimed
        // results keep their producing turn in the thread (visible history) --
        // only their data becomes unreferenceable.
        let reclaimed = gc_stale_results(deps);
        if !reclaimed.is_empty() {
            log::info!(
                target: "toptopduck::session",
                "GC 回收最老 stale：{}",
                reclaimed.join(", ")
            );
        }
        Ok(descriptor)
    }
}

/// Auto-reclaim the oldest stale results when the `result_N` count exceeds the
/// cap (ADR-0013, issue #42). GC runs only against stale results -- active
/// results are never auto-deleted. For each candidate: drop the physical table
/// (best-effort; an orphan from a failed DROP is harmless -- the working-set
/// removal below is the authority on "gone", and the session temp dir is wiped
/// on drop either way), then remove the registry entry (reference name +
/// result membership + provenance edge). The producing turn stays in the
/// thread. The new result's number is unaffected -- `next_result_number`
/// scans only registered results, so a GC'd number becomes a permanent hole
/// (ADR-0022). Returns the reclaimed names so the caller can log the
/// reclaim's reach.
fn gc_stale_results(deps: &mut DispatchDeps) -> Vec<String> {
    let candidates = deps.working_set.gc_stale_candidates(deps.result_count_cap);
    for name in &candidates {
        let drop_sql = format!("DROP TABLE {}", quote_ident(name));
        if let Err(e) = deps.engine.execute_batch(&drop_sql) {
            // Best-effort, and deliberately warn (not error). The asymmetry
            // vs `rollback_result`'s error-grade DROP is grounded in ADR-0022:
            // rollback drops an UN-registered result_N, so an orphan makes the
            // next `next_result_number` (max over registered names) reuse N and
            // clash on CREATE -> wedge. GC drops an already-registered older
            // result_K, and the `remove` below drops it from the registry, so
            // the next number is max(remaining)+1 > K -- the orphan never
            // collides with a future CREATE. warn keeps a recurring engine
            // failure observable without overstating a non-wedging cleanup miss.
            log::warn!(
                target: "toptopduck::session",
                "GC DROP of stale {name} failed: {e}"
            );
        }
        deps.working_set.remove(name);
    }
    candidates
}

/// Drop a just-created result_N table and fold any cleanup failure into the
/// reported detail. An orphan result_N would make the next attempt's
/// `next_result_number` reuse N and clash on CREATE, wedging every later turn
/// (ADR-0022 never-reused) -- the M1 regression. Surfacing the DROP failure
/// keeps a wedged session observable instead of silently masked.
fn rollback_result(conn: &Connection, result_name: &str, detail: String) -> String {
    let drop_sql = format!("DROP TABLE {}", quote_ident(result_name));
    match conn.execute_batch(&drop_sql) {
        Ok(()) => detail,
        Err(drop_err) => {
            // Session-wedge-grade failure: an orphan result_N makes the next
            // attempt reuse N and clash on CREATE, wedging every later turn
            // (ADR-0022). Log at error so it is observable server-side, not
            // just folded into the user-facing reason string.
            log::error!(
                target: "toptopduck::session",
                "rollback DROP of {result_name} failed: {drop_err}; session may wedge on next result_N reuse (ADR-0022)"
            );
            format!(
                "{detail}; cleanup DROP of {result_name} also failed: {drop_err} (orphan table may wedge later turns)"
            )
        }
    }
}

/// Re-export so the Resumer / tool-dispatch unit tests can name the fake
/// without reaching into the `fake` submodule. Forward-declared before the
/// mod (Rust resolves item references after collecting the whole file);
/// placed here rather than after `mod fake` so clippy does not flag it as a
/// post-test-module item.
#[cfg(test)]
pub(crate) use fake::FakeMaterializer;

#[cfg(test)]
mod fake {
    //! Scripted materializer stand-in (ADR-0053): mirrors
    //! `provider::fake::FakeProvider` so a Resumer / tool-dispatch unit test
    //! injects a precise `ExecErrorKind` (or a canned `DatasetDescriptor` on
    //! success) per call, with no DuckDB and no filesystem.

    use super::{DispatchDeps, Materializer};
    use crate::cancel::CancelToken;
    use crate::guardrail::{ExecError, ExecErrorKind};
    use crate::model::DatasetDescriptor;

    /// A scripted materializer: returns the queued results in order, clamping
    /// to the last once the queue is exhausted (mirrors `FakeProvider`'s
    /// clamp, so `[Resource]` sticks on every call -- "always Resource"). An
    /// empty queue degrades to a synthetic Runtime error so a misconfigured
    /// test never invents a success.
    pub(crate) struct FakeMaterializer {
        results: Vec<Result<DatasetDescriptor, ExecError>>,
        /// Draw cursor (`Cell` for the `&self` trait signature).
        calls: std::cell::Cell<usize>,
    }

    impl FakeMaterializer {
        pub(crate) fn new(results: Vec<Result<DatasetDescriptor, ExecError>>) -> Self {
            Self {
                results,
                calls: std::cell::Cell::new(0),
            }
        }
    }

    impl Materializer for FakeMaterializer {
        fn try_materialize(
            &self,
            _sql: &str,
            _cancel: &CancelToken,
            _result_name: String,
            deps: &mut DispatchDeps,
        ) -> Result<DatasetDescriptor, ExecError> {
            let n = self.calls.get();
            self.calls.set(n + 1);
            let idx = n.min(self.results.len().saturating_sub(1));
            match self.results.get(idx).cloned() {
                // Mirror RealMaterializer's working-set side effect so a
                // Resumer unit test can assert "K-1 results preserved in the
                // working set" after a replay without touching DuckDB. Only
                // register_result is mirrored -- GC + provenance are not
                // observable from the tests that consume this fake, so they
                // stay out (KISS).
                Some(Ok(descriptor)) => {
                    deps.working_set.register_result(descriptor.clone());
                    Ok(descriptor)
                }
                Some(Err(e)) => Err(e),
                None => Err(ExecError::new(ExecErrorKind::Runtime, "fake".to_string())),
            }
        }
    }
}

/// End-to-end tests for [`RealMaterializer::try_materialize()`] with real
/// DuckDB + filesystem (issue #439 AC4). The existing materializer tests use
/// [`FakeMaterializer`] and never exercise the derived-source branch.
#[cfg(test)]
mod real_tests {
    use super::{DispatchDeps, Materializer, RealMaterializer};
    use crate::cancel::CancelToken;
    use crate::model::{StaleAnchor, StaleReason};
    use crate::session::engine::AdminEngine;
    use crate::session::TOOL_OUTPUT_DIR_NAME;
    use crate::workingset::WorkingSet;
    use std::collections::HashMap;
    use tempfile::TempDir;

    #[test]
    fn try_materialize_persists_tool_output_derived_source() {
        // A TABLE(read_csv_auto(...)) pointing at a tool_output CSV triggers
        // derived_source::process (copy_in + ATTACH + register), the SQL is
        // rewritten to a catalog ref, and the result is materialized from the
        // rewritten SQL — the full RealMaterializer pipeline (issue #439 AC4).
        // The TABLE() form exercises the TableFunction rewrite gap fix (AC1)
        // through the complete pipeline.
        let temp = TempDir::new().unwrap();
        let tool_output_dir = temp.path().join(TOOL_OUTPUT_DIR_NAME);
        std::fs::create_dir_all(&tool_output_dir).unwrap();
        let csv_path = tool_output_dir.join("data.csv");
        std::fs::write(&csv_path, "id,name\n1,alice\n2,bob\n").unwrap();

        let engine = AdminEngine::materialized();
        let mut ws = WorkingSet::default();
        let mut sources = HashMap::new();
        let mut refs = HashMap::new();

        let sql = format!(
            "SELECT * FROM TABLE(read_csv_auto('{}'))",
            csv_path.to_string_lossy()
        );
        let cancel = CancelToken::new();
        let mat = RealMaterializer;

        let mut deps =
            DispatchDeps::test_deps(&engine, &mut ws, &mut sources, temp.path(), &mut refs);
        let descriptor = mat
            .try_materialize(&sql, &cancel, "result_1".to_string(), &mut deps)
            .expect("materialize succeeds");

        // The result was materialized.
        assert_eq!(descriptor.reference_name, "result_1");
        assert_eq!(descriptor.row_count, 2);
        assert!(ws.is_result("result_1"));

        // The derived source was registered as a non-result source.
        let d = ws.get("data").expect("derived source registered");
        assert_eq!(d.row_count, 2);
        assert!(!ws.is_result("data"), "data is a source, not a result");

        // result_1 has the data on admin.
        let count: i64 = engine
            .conn()
            .query_row("SELECT COUNT(*) FROM result_1", [], |r| r.get(0))
            .expect("result_1 exists on admin");
        assert_eq!(count, 2);

        // AC1 regression guard: the rewrite produced a catalog ref
        // ("data".data), so provenance::analyze recorded the result_1 -> data
        // dependency edge. A cascade from data must reach result_1. Without
        // the rewrite (the bug), provenance misses data — analyze only follows
        // TableFactor::Table, not TableFunction — so the cascade would not
        // reach result_1 and this assertion fails.
        let cascaded = ws.cascade_stale(
            "data",
            StaleAnchor {
                reference_name: "data".to_string(),
                display_name: "data".to_string(),
                reason: StaleReason::Deleted,
                at_seq: None,
            },
        );
        assert!(
            cascaded.contains(&"result_1".to_string()),
            "provenance edge result_1 -> data exists (rewrite happened): {cascaded:?}"
        );
    }

    /// A `read_csv_auto('<tool_output>')` inside a scalar subquery in the
    /// projection is reached by the new expression walker (issue #441
    /// AC#1 + AC#4). Without `rewrite_set_expr` walking projection
    /// expressions, the FROM clause inside the subquery would never be
    /// rewritten — provenance misses the derived source and resume breaks.
    #[test]
    fn try_materialize_rewrites_scalar_read_in_projection() {
        let temp = TempDir::new().unwrap();
        let tool_output_dir = temp.path().join(TOOL_OUTPUT_DIR_NAME);
        std::fs::create_dir_all(&tool_output_dir).unwrap();
        let csv_path = tool_output_dir.join("data.csv");
        std::fs::write(&csv_path, "id,name\n1,alice\n2,bob\n").unwrap();

        let engine = AdminEngine::materialized();
        let mut ws = WorkingSet::default();
        let mut sources = HashMap::new();
        let mut refs = HashMap::new();

        // read_csv_auto inside a scalar subquery in the projection. The
        // subquery's FROM has the read_* call. Before issue #441,
        // rewrite_set_expr only walked top-level FROM — a subquery nested in
        // a projection Expr was unreachable, so the SQL retained the original
        // read_csv_auto call (provenance missed it, resume breaks).
        let sql = format!(
            "SELECT (SELECT count(*) FROM read_csv_auto('{}')) AS cnt",
            csv_path.to_string_lossy()
        );
        let cancel = CancelToken::new();
        let mat = RealMaterializer;

        let mut deps =
            DispatchDeps::test_deps(&engine, &mut ws, &mut sources, temp.path(), &mut refs);
        let descriptor = mat
            .try_materialize(&sql, &cancel, "result_1".to_string(), &mut deps)
            .expect("materialize succeeds");

        assert_eq!(descriptor.reference_name, "result_1");

        // The derived source was registered.
        assert!(
            ws.get("data").is_some(),
            "derived source registered for scalar read"
        );

        // The rewritten SQL executed — result_1 has the count.
        let count: i64 = engine
            .conn()
            .query_row("SELECT cnt FROM result_1", [], |r| r.get(0))
            .expect("result_1 exists and has cnt column");
        assert_eq!(count, 2, "scalar subquery returned correct count");

        // Provenance tracks the derived source (AC#4). The catalog ref
        // "data".data appears inside a scalar subquery in the projection.
        // Without collect_expr_subqueries in provenance::collect_set_expr,
        // this edge is missed.
        let cascaded = ws.cascade_stale(
            "data",
            StaleAnchor {
                reference_name: "data".to_string(),
                display_name: "data".to_string(),
                reason: StaleReason::Deleted,
                at_seq: None,
            },
        );
        assert!(
            cascaded.contains(&"result_1".to_string()),
            "provenance edge exists for scalar read rewrite: {cascaded:?}"
        );
    }
}
