//! File ingestion pipeline on [`Session`] (ADR-0053 Decision 5 precedent).
//!
//! The methods that bring external files into the session: the `ingest`
//! dispatch entry (structured CSV/Parquet/JSON + Excel .xlsx), the Excel
//! auto-tidy / guided-rectify paths, and the snapshot release helpers shared
//! with resume and source-lifecycle removal. A physical move out of
//! `session/mod.rs` for locality -- NOT a deep module: ADR-0053 Decision 5
//! established the precedent (source lifecycle moved the same way), so they
//! stay `&mut Session` methods and only the physical location changes.
//!
//! The impl block is a sibling of the ones in `session/mod.rs` and
//! `session/source_lifecycle.rs`: Rust lets a descendant module
//! (`session::ingest`) add methods to a type defined in the ancestor
//! (`session`) and reach its private fields. `release_snapshot` /
//! `detach_snapshot` are `pub(super)` because `resume_sources` (in
//! `resume.rs`) and `commit_removal` (in `source_lifecycle.rs`) call them across
//! module boundaries.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use calamine::Data;

use crate::ingest;
use crate::ingest::schema::{attach_sql, quote_ident};
use crate::model::{
    DatasetDescriptor, DatasetPrivacy, LoadError, LoadOutcome, RectifyProvenance, SheetGuidance,
    SourceKind, SourceLifecycleKind,
};

/// The parsed sheets of a workbook parked on the guided-load dialog (issue
/// #750): `read_non_empty_sheets` already parsed the workbook fully for the
/// `NeedsGuidance` outcome, and holding that parse until the dialog resolves
/// serves two duty faces -- preview-window paging is zero-reparse, and the
/// guided commit lands exactly the parse the dialog showed
/// (land-what-was-shown, never a re-read of a file that may have changed
/// under the open dialog). Keyed by the source path the guidance was built
/// from, so a superseding ingest's retention can never serve a stale dialog's
/// window request (the lookup misses instead). Ephemeral -- never persisted,
/// gone on session drop; the lifecycle is set-on-NeedsGuidance /
/// drop-on-guided-commit / drop-on-dialog-cancel.
pub(super) struct GuidanceRetention {
    source_path: String,
    sheets: Arc<Vec<ingest::excel::SheetRows>>,
}

impl GuidanceRetention {
    /// Path-key match shared by the peek, the post-commit drop, and the
    /// preview window -- one derivation, so the three call sites can never
    /// drift apart.
    fn is_for(&self, path: impl AsRef<Path>) -> bool {
        self.source_path == path.as_ref().to_string_lossy()
    }
}

/// Derive the sanitized reference name off the path stem or fail with the
/// shared Io error -- one wording for both the file and directory faces.
fn reference_name_or_fail(path: &Path) -> Result<String, LoadError> {
    ingest::derive_reference_name(path).ok_or_else(|| LoadError::Io {
        detail: "无法从路径推导数据集名".into(),
    })
}

impl super::Session {
    /// Ingest a file. Transactional: on any failure the working set is unchanged
    /// (bad files never pollute the session -- PRD AC7). CSV/Parquet/JSON share
    /// one copy-in path -- only the DuckDB reader differs (ADR-0032 shared
    /// contract, no format-specific branches). Excel (.xlsx) goes through
    /// [`Self::ingest_excel`]: each sheet becomes its own Dataset.
    pub fn ingest(&mut self, path: &Path) -> LoadOutcome {
        let dispatched = ingest::dispatch(path);
        match dispatched {
            // Legacy .xls is rejected up front with an actionable hint (ADR-0015)
            // -- never reaches copy-in, leaves the working set untouched.
            ingest::Dispatched::Xls => LoadOutcome::Error(LoadError::LegacyExcel),
            ingest::Dispatched::Xlsx => self.ingest_excel(path),
            _ => {
                let Some(reader) = ingest::reader_for(&dispatched) else {
                    let requested = match dispatched {
                        ingest::Dispatched::Unsupported(ext) => ext,
                        // Unreachable today (Xls/Xlsx are handled above); kept
                        // total so a future variant can't silently fall through.
                        _ => String::new(),
                    };
                    return LoadOutcome::Error(LoadError::UnsupportedFormat { requested });
                };
                self.ingest_structured(path, reader)
            }
        }
    }

    /// Ingest an external directory as a reference-form dataset (ADR-0156):
    /// the definition is the directory root + the fixed recursive parquet
    /// glob -- no copy-in, no snapshot, no `source_files` entry. Validates
    /// fail-fast (zero match, schema uniformity, D2/D3), computes the
    /// descriptor metadata from parquet footers (D5), binds the view on the
    /// admin engine, and registers. Transactional like [`Self::ingest`]: on
    /// any failure the working set is unchanged.
    pub fn ingest_directory(&mut self, path: &Path) -> LoadOutcome {
        let reference_name = match reference_name_or_fail(path) {
            // ADR-0141 D6: the private face yields to the shared vocabulary.
            Ok(n) => super::shared_datasets::deconflict_with_shared(
                &n,
                &self.working_set,
                self.runtime_facts.workspace.as_deref(),
                Some(&self.shared_attaches),
            ),
            Err(e) => return LoadOutcome::Error(e),
        };
        // ADR-0037 display label: the readable directory name, de-conflicted
        // at the display layer like every source.
        let raw_display = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(reference_name.as_str());
        let display_name = self.working_set.deconflict_display(raw_display);

        let descriptor = match self.ingest_directory_as(path, &reference_name, &display_name) {
            Ok(d) => d,
            Err(e) => return LoadOutcome::Error(e),
        };
        // ADR-0040: the add rides the same lifecycle event as a file upload.
        let source = self.persister.source_ref_for(&descriptor);
        self.append_source_event(SourceLifecycleKind::Added, source);
        LoadOutcome::Loaded(descriptor)
    }

    /// The rebuild half of the directory face, shared by the private ingest
    /// and the resume replay (which owns the reference name + display label
    /// already -- `resume_ingest_at`'s contract, no derive / de-conflict /
    /// event). Validates fail-fast, computes metadata from parquet footers
    /// (the replay path has no companion to carry it), binds the view, and
    /// registers; on any failure the working set is unchanged.
    pub(super) fn ingest_directory_as(
        &mut self,
        path: &Path,
        reference_name: &str,
        display_name: &str,
    ) -> Result<DatasetDescriptor, LoadError> {
        // All engine reads happen before any working-set mutation, in one
        // immutable borrow scope -- the register half below needs `&mut`.
        // Glob metacharacters in the raw path (ADR-0156 D2) would make the
        // recursive glob misread the picked root -- refuse before any
        // engine read so the working set stays untouched either way.
        if ingest::directory::root_has_glob_metacharacters(path) {
            return Err(LoadError::DirectoryGlobEscape);
        }
        let glob = ingest::directory::directory_glob(path);
        let (columns, row_count, sample) = (|| -> Result<_, LoadError> {
            let conn = self.admin_engine.acquire().map_err(|e| LoadError::Other {
                detail: format!("engine unavailable: {e}"),
            })?;
            let files = ingest::directory::list_parquet_files(conn, &glob)?;
            if files.is_empty() {
                // Zero match (D3's ingest-time existence check): fail fast
                // with the self-correcting wording the UI owns.
                return Err(LoadError::DirectoryNoParquet);
            }
            let columns = ingest::directory::verify_schema_uniform(conn, &files)
                .map_err(|detail| LoadError::DirectorySchemaMismatch { detail })?;
            let row_count = ingest::directory::count_glob_rows(conn, &glob)?;
            let sample = ingest::directory::read_glob_sample(conn, &columns, &glob)?;
            Ok((columns, row_count, sample))
        })()?;

        // Bind the view: the CREATE's read_parquet bind is the existence
        // check (D3). A race between the listing above and this statement
        // (every file deleted in between) surfaces here as an honest Io.
        self.admin_engine
            .execute_batch(&ingest::directory::directory_view_sql(reference_name, path))
            .map_err(|e| LoadError::Io {
                detail: format!("failed to bind directory view: {e}"),
            })?;

        let descriptor = DatasetDescriptor {
            reference_name: reference_name.to_string(),
            display_name: display_name.to_string(),
            source_path: path.to_string_lossy().to_string(),
            columns,
            row_count,
            sample,
            // A live source tracks no content identity (ADR-0156 D3):
            // the reference name IS the identity, like a materialized
            // result's.
            fingerprint: String::new(),
            // No snapshot exists to size: 0 renders no size line (issue
            // #1485's never-a-fake-value contract).
            size_bytes: 0,
            rectify: RectifyProvenance::NotApplicable,
            privacy: DatasetPrivacy::default(),
            stale: None,
            source_kind: SourceKind::DirectoryView,
        };
        self.working_set.register(descriptor.clone());
        Ok(descriptor)
    }

    /// Detach a source's read-only snapshot + drop it from the working set,
    /// WITHOUT appending a lifecycle event or cascading stale. Used during
    /// resume re-link / drift retry: the source is being re-ingested under
    /// the same name (re-link) or abandoned mid-resume (Rebuild), so the snapshot
    /// file must be released before a new copy-in can attach under the same
    /// name. Best-effort + logged I/O (mirrors `commit_removal`): a failure
    /// leaves a ghost attachment, but the working set is the source of truth
    /// and the session temp dir is wiped on drop.
    pub(super) fn detach_snapshot(&mut self, reference_name: &str) {
        // Shared best-effort I/O lives in `release_snapshot`.
        self.release_snapshot(reference_name);
    }

    /// Release a source's snapshot: DETACH the catalog + delete the snapshot
    /// file + drop the working-set entry. Best-effort + logged I/O shared by
    /// [`Self::detach_snapshot`] (resume re-link / drift retry) and
    /// [`Self::commit_removal`] (source removal). A failure leaves a ghost
    /// attachment or a stray temp file, but the working set (source of truth)
    /// still reflects the removal; the session temp dir is wiped on drop.
    pub(super) fn release_snapshot(&mut self, reference_name: &str) {
        // Reference-form removal (ADR-0156 D6): drop the session's view;
        // the external directory is untouched -- no snapshot to DETACH, no
        // file to delete, no reader provenance. The next per-turn sandbox
        // stops creating the view once the working-set entry is gone.
        let is_directory_view = self
            .working_set
            .get(reference_name)
            .map(|d| d.source_kind == SourceKind::DirectoryView)
            .unwrap_or(false);
        if is_directory_view {
            if let Err(e) = self.admin_engine.execute_batch(&format!(
                "DROP VIEW IF EXISTS {};",
                quote_ident(reference_name)
            )) {
                log::warn!(
                    target: "toptopduck::session",
                    "DROP VIEW failed for {reference_name}: {e}"
                );
            }
            self.working_set.remove(reference_name);
            return;
        }
        if let Err(e) = self
            .admin_engine
            .execute_batch(&format!("DETACH {};", quote_ident(reference_name)))
        {
            log::warn!(
                target: "toptopduck::session",
                "DETACH failed for {reference_name}: {e}"
            );
        }
        let snapshot_path = self
            .source_files
            .remove(reference_name)
            .unwrap_or_else(|| self.snapshot_dir().join(format!("{reference_name}.duckdb")));
        // The reader entry is registration provenance (ADR-0137 D4) -- it
        // retires with the snapshot, so a later manual re-registration under
        // the same name can never inherit a stale reader.
        self.persister.source_readers.remove(reference_name);
        if let Err(e) = fs::remove_file(&snapshot_path) {
            log::warn!(
                target: "toptopduck::session",
                "snapshot file removal failed for {reference_name}: {e}"
            );
        }
        self.working_set.remove(reference_name);
        // Invalidate any derived-source dedup cache entry pointing at this ref
        // (issue #440): a later materialize referencing the same tool_output
        // file must re-stage + re-register, not reuse the dangling name.
        self.tool_output_refs
            .retain(|_, v| v.ref_name != reference_name);
    }

    fn ingest_structured(&mut self, path: &Path, reader: &str) -> LoadOutcome {
        let reference_name = match reference_name_or_fail(path) {
            // ADR-0141 D6: the private face yields to the shared vocabulary.
            Ok(n) => super::shared_datasets::deconflict_with_shared(
                &n,
                &self.working_set,
                self.runtime_facts.workspace.as_deref(),
                Some(&self.shared_attaches),
            ),
            Err(e) => return LoadOutcome::Error(e),
        };

        // copy-in must succeed before the working set is touched.
        let snap =
            match ingest::loader::copy_in(path, &self.snapshot_dir(), &reference_name, reader) {
                Ok(s) => s,
                Err(e) => return LoadOutcome::Error(e),
            };

        // Attach the snapshot read-only (ADR-0005 engine-level enforcement);
        // the user-supplied source path is bound as a parameter during
        // copy-in (see ingest::loader).
        let attach_sql = attach_sql(&snap.file_path.to_string_lossy(), &reference_name);
        if let Err(e) = self.admin_engine.execute_batch(&attach_sql) {
            if let Err(io_err) = std::fs::remove_file(&snap.file_path) {
                log::warn!(
                    target: "toptopduck::session",
                    "snapshot file removal failed during ingest_structured for {reference_name}: {io_err}"
                );
            }
            return LoadOutcome::Error(LoadError::Other {
                detail: format!("failed to mount snapshot: {e}"),
            });
        }

        // Stat BEFORE the file_path move, while the path is still borrowable;
        // the writing connection is long dropped (copy_in closed it), so the
        // on-disk size is final (issue #1485).
        let size_bytes = crate::session::snapshot::snapshot_len(&snap.file_path);
        // Record the attached snapshot's file so the sandbox can re-attach it
        // READ_ONLY (ADR-0005 read_* closure). file_path is moved here; the
        // descriptor below takes snap's remaining fields.
        self.source_files
            .insert(reference_name.clone(), snap.file_path);

        // ADR-0037: the display label is the readable original filename stem (the
        // SQL-safe reference name is sanitized above), display-layer de-conflicted
        // so two sources sharing a stem never show identical labels in the UI
        // (slice 4a, issue #8).
        let raw_display = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(reference_name.as_str());
        let display_name = self.working_set.deconflict_display(raw_display);

        let descriptor = DatasetDescriptor {
            reference_name: reference_name.clone(),
            display_name,
            source_path: path.to_string_lossy().to_string(),
            columns: snap.columns,
            row_count: snap.row_count,
            sample: snap.sample,
            fingerprint: snap.fingerprint,
            size_bytes,
            rectify: RectifyProvenance::NotApplicable,
            privacy: DatasetPrivacy::default(),
            stale: None,
            source_kind: SourceKind::File,
        };
        self.working_set.register(descriptor.clone());
        // ADR-0040: a successful add appends a source lifecycle event -- a
        // first-class thread entry that is NOT a turn (no question, no outcome),
        // so it never enters the LLM window or advances result_N. The event
        // carries the new source's full spec (ADR-0163 D3).
        let source = self.persister.source_ref_for(&descriptor);
        self.append_source_event(SourceLifecycleKind::Added, source);
        LoadOutcome::Loaded(descriptor)
    }

    /// Ingest a .xlsx workbook (ADR-0148): best-effort auto-tidy each sheet
    /// (ADR-0015) for its two-state -- the detected header row as the dialog's
    /// pre-fill guess (AutoTidied), or the failure reason (NeedsGuidance) --
    /// then park the WHOLE workbook on [`LoadOutcome::NeedsGuidance`] no matter
    /// the tidy outcome. Every import goes through the confirmation dialog and
    /// commits only via [`Self::ingest_guided`] with the user's per-sheet
    /// acceptance; the old full-green direct-commit branch is gone (a tidy
    /// guess is never confirmation -- ADR-0015's trust baseline). The payload
    /// carries each sheet's raw preview so the dialog renders without a second
    /// parse. Formula cells use their cached value (ADR-0015). The working set
    /// stays untouched here.
    fn ingest_excel(&mut self, path: &Path) -> LoadOutcome {
        let sheets = match ingest::excel::read_non_empty_sheets(path) {
            Ok(s) => s,
            Err(e) => return LoadOutcome::Error(e),
        };

        let states = ingest::excel::guidance_states(&sheets);
        let request = ingest::excel::build_guidance(path, &sheets, &states);
        // Retain the parse for zero-reparse preview paging (issue #750) and
        // the commit's land-what-was-shown reuse; dropped on guided commit /
        // dialog cancel (see GuidanceRetention).
        self.guidance_retained = Some(GuidanceRetention {
            source_path: path.to_string_lossy().to_string(),
            sheets: Arc::new(sheets),
        });
        LoadOutcome::NeedsGuidance(request)
    }

    /// Commit an Excel workbook the user confirmed on the dialog (ADR-0015
    /// guided path / ADR-0148 per-sheet confirmation / ADR-0042 user
    /// decisions). ONLY sheets with a guidance entry load -- the dialog sends
    /// one entry per CHECKED sheet, so an absent entry means the user left
    /// that sheet unticked and it is skipped. An empty selection is rejected
    /// as a defensive floor (the dialog disables its submit; this catches any
    /// client that bypasses it). Each loaded sheet is rectified by its
    /// [`SheetRectify`] (header row + skipped rows) and forward-filled over
    /// merged cells, then loaded with `rectify = User(...)` recorded on the
    /// descriptor. Transactional like [`Self::ingest`]. When the path matches
    /// the [`GuidanceRetention`] parked at NeedsGuidance time, the commit
    /// reuses that parse -- land-what-was-shown, mirroring the shared face's
    /// `add_guided` peek of its parked preview (`workspace/datasets.rs`); a
    /// miss (a fresh session committing without a preview, or a superseded
    /// parse) re-parses the workbook.
    pub fn ingest_guided(&mut self, path: &Path, guidance: &[SheetGuidance]) -> LoadOutcome {
        // Peek (never take): is_for keys the peek, the post-commit drop,
        // and the window alike, so a retention for another path is never
        // served here.
        let sheets = match self.guidance_retained.as_ref().filter(|r| r.is_for(path)) {
            Some(retained) => Arc::clone(&retained.sheets),
            None => match ingest::excel::read_non_empty_sheets(path) {
                Ok(s) => Arc::new(s),
                Err(e) => return LoadOutcome::Error(e),
            },
        };
        if guidance.is_empty() {
            return LoadOutcome::Error(LoadError::Parse {
                detail: ingest::excel::NO_SHEET_SELECTED.into(),
            });
        }

        // Apply each checked sheet's user rectify; skip the rest. Guidance
        // entries naming a sheet the workbook doesn't have are ignored (the
        // lookup keys off the workbook's sheets). Any out-of-range header_row
        // aborts before copy-in so no partial load escapes (transactional --
        // ADR-0042).
        let entries: Vec<(String, Vec<Vec<Data>>, RectifyProvenance)> = match sheets
            .iter()
            .filter_map(|sheet| {
                guidance
                    .iter()
                    .find(|g| g.name == sheet.name)
                    .map(|g| (sheet, g.rectify.clone()))
            })
            .map(|(sheet, rectify)| {
                let rows = ingest::excel::apply_rectify(sheet, &rectify)?;
                Ok::<_, LoadError>((sheet.name.clone(), rows, RectifyProvenance::User(rectify)))
            })
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(e) => e,
            Err(e) => return LoadOutcome::Error(e),
        };
        // Every entry named a sheet the workbook doesn't have: same defensive
        // floor as the empty-selection guard above.
        if entries.is_empty() {
            return LoadOutcome::Error(LoadError::Parse {
                detail: ingest::excel::NO_SHEET_SELECTED.into(),
            });
        }
        // A checked entry that missed every workbook sheet means the checked
        // names and the workbook's sheets disagree: on the fresh-parse leg
        // that is the file changing under the open dialog (a peek hit can
        // only get here via a fabricated payload -- the guidance was built
        // from the same parse). The survivors still commit, but the dropped
        // picks get a trace instead of vanishing silently.
        let missed: Vec<&str> = guidance
            .iter()
            .map(|g| g.name.as_str())
            .filter(|name| {
                !entries
                    .iter()
                    .any(|(matched, _, _)| matched.as_str() == *name)
            })
            .collect();
        if !missed.is_empty() {
            log::warn!("guided commit ignored checked sheets absent from the workbook: {missed:?}");
        }

        match self.commit_excel(path, entries) {
            Ok(active) => {
                // The dialog resolves on a successful commit: drop THIS path's
                // retained parse (issue #750). A failed commit keeps it -- the
                // dialog stays open for retry and its paging must keep working.
                if self
                    .guidance_retained
                    .as_ref()
                    .is_some_and(|r| r.is_for(path))
                {
                    self.guidance_retained = None;
                }
                LoadOutcome::Loaded(active)
            }
            Err(e) => LoadOutcome::Error(e),
        }
    }

    /// Serve one preview window for a sheet parked on the guided-load dialog
    /// (issue #750), from the retained parse -- no workbook re-read. Rows are
    /// `[offset .. offset + limit)` clamped to the sheet's row count, rendered
    /// exactly like the first inlined window. `limit` is clamped to the
    /// preview window size, pinning the pager's window contract at this
    /// boundary (IPC input is untrusted). `None` when nothing is retained
    /// for the (path, sheet) pair -- a stale dialog whose guidance was
    /// committed, discarded, or superseded; the command layer maps the miss to
    /// an engine error.
    pub fn guidance_window(
        &self,
        path: &str,
        sheet_name: &str,
        offset: usize,
        limit: usize,
    ) -> Option<Vec<Vec<String>>> {
        let retained = self.guidance_retained.as_ref().filter(|r| r.is_for(path))?;
        let sheet = retained.sheets.iter().find(|s| s.name == sheet_name)?;
        Some(ingest::excel::render_preview_window(
            sheet,
            offset,
            limit.min(ingest::excel::GUIDANCE_PREVIEW_ROWS),
        ))
    }

    /// Drop the retained guidance parse (issue #750): the dialog-cancel path.
    /// Idempotent -- a second discard finds nothing.
    pub fn discard_guidance_retention(&mut self) {
        self.guidance_retained = None;
    }

    /// Attach every `(display name, tidied rows, rectify)` entry as a read-only
    /// snapshot and register them atomically. De-conflicts both reference names
    /// and display labels up front (against the working set + each other) so
    /// duplicate sanitized names never collide at ATTACH time and no two sheets
    /// show identical labels in the UI (ADR-0037). Rolls back on any failure
    /// (AC6/AC7). Returns the active (last) descriptor.
    fn commit_excel(
        &mut self,
        path: &Path,
        entries: Vec<(String, Vec<Vec<Data>>, RectifyProvenance)>,
    ) -> Result<DatasetDescriptor, LoadError> {
        // The batch is a private registration face: seed the reserved set
        // with the shared vocabulary (ADR-0141 D6 -- a sheet named like a
        // manifest entry or a sticky 挂名 yields, same as ingest_structured
        // and the derived staging).
        let mut reserved_ref: HashSet<String> = super::shared_datasets::shared_reserved_names(
            self.runtime_facts.workspace.as_deref(),
            Some(&self.shared_attaches),
        );
        let mut reserved_disp: HashSet<String> = HashSet::new();
        // De-conflict both names up front against the working set, the
        // reservation seed, AND each other: reference names (SQL-safe
        // machine name) so two sheets that sanitize alike never collide at
        // ATTACH time, display labels so two sheets sharing a name never
        // show identical labels in the UI (ADR-0037, slice 4a issue #8).
        let resolved: Vec<(String, String)> = entries
            .iter()
            .map(|(display, _, _)| {
                let reference = self
                    .working_set
                    .deconflict_with(&ingest::sanitize_sheet_name(display), &reserved_ref);
                reserved_ref.insert(reference.clone());
                let display = self
                    .working_set
                    .deconflict_display_with(display, &reserved_disp);
                reserved_disp.insert(display.clone());
                (reference, display)
            })
            .collect();

        // Copy-in + attach each entry; roll back on any failure. Panic-safety
        // invariant (carried from slice 3a): `attach_sheet` does only infallible
        // ops after ATTACH succeeds, so a just-attached snapshot never escapes
        // rollback -- keep it so when editing.
        let mut attached: Vec<String> = Vec::with_capacity(entries.len());
        let mut descriptors: Vec<DatasetDescriptor> = Vec::with_capacity(entries.len());
        for ((_, rows, rectify), (reference_name, display_name)) in
            entries.into_iter().zip(&resolved)
        {
            match self.attach_sheet(
                path,
                display_name,
                reference_name,
                &rows,
                rectify,
                &mut attached,
            ) {
                Ok(d) => descriptors.push(d),
                Err(e) => {
                    self.rollback_excel(&attached);
                    return Err(e);
                }
            }
        }

        // All attached: commit atomically. Callers guard entries non-empty
        // (the guided path rejects an empty selection before reaching here),
        // but prefer a returned error over a reachable panic regardless.
        let Some(active) = descriptors.last().cloned() else {
            return Err(LoadError::Parse {
                detail: "工作簿不含任何含数据的 sheet".into(),
            });
        };
        for d in descriptors {
            // ADR-0040: each added sheet appends its own Add event, so a
            // multi-sheet workbook shows one event per sheet in the thread.
            // The event carries the sheet's full source spec (ADR-0163 D3).
            let source = self.persister.source_ref_for(&d);
            self.working_set.register(d);
            self.append_source_event(SourceLifecycleKind::Added, source);
        }
        Ok(active)
    }

    /// Copy-in one tidied sheet's rows to a read-only snapshot and attach it.
    /// On failure the snapshot file is removed; the caller records successful
    /// attaches (`attached`) for transactional rollback.
    fn attach_sheet(
        &mut self,
        path: &Path,
        display_name: &str,
        reference_name: &str,
        rows: &[Vec<Data>],
        rectify: RectifyProvenance,
        attached: &mut Vec<String>,
    ) -> Result<DatasetDescriptor, LoadError> {
        // tidied rows -> temp CSV -> read_csv_auto copy-in. DuckDB infers types
        // from the CSV, keeping the single-source-of-truth contract (ADR-0032).
        let csv_path =
            ingest::excel::write_sheet_csv(rows, display_name, &self.temp_path, reference_name)?;
        // If copy-in fails the temp CSV must still be cleaned up -- the snapshot
        // file is copy_in's own responsibility, but the CSV is ours to remove.
        let snap = match ingest::loader::copy_in(
            &csv_path,
            &self.snapshot_dir(),
            reference_name,
            "read_csv_auto",
        ) {
            Ok(s) => s,
            Err(e) => {
                if let Err(io_err) = fs::remove_file(&csv_path) {
                    log::warn!(
                        target: "toptopduck::session",
                        "temp CSV removal failed for {reference_name}: {io_err}"
                    );
                }
                return Err(e);
            }
        };
        // The temp CSV is only needed during copy-in; the snapshot holds the data.
        let _ = fs::remove_file(&csv_path);

        let attach_sql = attach_sql(&snap.file_path.to_string_lossy(), reference_name);
        if let Err(e) = self.admin_engine.execute_batch(&attach_sql) {
            if let Err(io_err) = fs::remove_file(&snap.file_path) {
                log::warn!(
                    target: "toptopduck::session",
                    "snapshot file removal failed during attach_sheet for {reference_name}: {io_err}"
                );
            }
            return Err(LoadError::Other {
                detail: format!("挂载快照失败：{e}"),
            });
        }
        attached.push(reference_name.to_string());
        // Same stat-before-move as the unguided path (issue #1485).
        let size_bytes = crate::session::snapshot::snapshot_len(&snap.file_path);
        // Record the attached snapshot's file for the sandbox re-attach path
        // (ADR-0005 read_* closure). file_path is moved here; the descriptor
        // below takes the remaining fields.
        self.source_files
            .insert(reference_name.to_string(), snap.file_path);

        Ok(DatasetDescriptor {
            reference_name: reference_name.to_string(),
            display_name: display_name.to_string(),
            source_path: path.to_string_lossy().to_string(),
            columns: snap.columns,
            row_count: snap.row_count,
            sample: snap.sample,
            fingerprint: snap.fingerprint,
            size_bytes,
            rectify,
            privacy: DatasetPrivacy::default(),
            stale: None,
            source_kind: SourceKind::File,
        })
    }

    /// Detach already-attached excel snapshots and delete their files (rollback).
    /// Best-effort: a DETACH or remove_file failure is logged, not swallowed
    /// silently. A failed DETACH can leave a ghost attachment on the connection
    /// (breaking a later same-name re-ATTACH), and on Windows a held handle can
    /// make remove_file fail too -- logging keeps either failure diagnosable.
    fn rollback_excel(&mut self, attached: &[String]) {
        for reference_name in attached.iter().rev() {
            if let Err(e) = self
                .admin_engine
                .execute_batch(&format!("DETACH {};", quote_ident(reference_name)))
            {
                log::warn!(
                    target: "toptopduck::session",
                    "DETACH failed during excel rollback for {reference_name}: {e}"
                );
            }
            // The snapshot file lives in the session tree (attach_sheet's
            // copy-in); `source_files` holds the recorded path, with the
            // snapshot-dir join as the fallback (mirrors release_snapshot).
            let snapshot_path = self
                .source_files
                .remove(reference_name)
                .unwrap_or_else(|| self.snapshot_dir().join(format!("{reference_name}.duckdb")));
            if let Err(e) = fs::remove_file(&snapshot_path) {
                log::warn!(
                    target: "toptopduck::session",
                    "snapshot file removal failed during excel rollback for {reference_name}: {e}"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write one parquet file into `dir` off an in-memory engine -- the
    /// shared fixture for the reference-form face's session-level tests.
    fn write_parquet(dir: &std::path::Path, name: &str, select: &str) {
        let conn = duckdb::Connection::open_in_memory().expect("mem engine");
        let file = dir.join(name).display().to_string().replace('\\', "/");
        conn.execute_batch(&format!("COPY ({select}) TO '{file}' (FORMAT PARQUET);"))
            .expect("write parquet");
    }

    /// ADR-0156 D1/D5: a directory with uniform parquet files ingests as a
    /// reference-form dataset -- metadata computed at ingest (footer reads),
    /// registered with the DirectoryView source kind, derived as its own
    /// provenance arm, and NO snapshot file in the session tree.
    #[test]
    fn ingest_directory_registers_a_reference_form_dataset() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_parquet(dir.path(), "a.parquet", "SELECT 1 AS a, 'x' AS b");
        write_parquet(dir.path(), "b.parquet", "SELECT 2 AS a, 'y' AS b");
        let mut session = crate::session::Session::new().expect("session");
        let d = match session.ingest_directory(dir.path()) {
            LoadOutcome::Loaded(d) => d,
            other => panic!("expected Loaded, got {other:?}"),
        };
        assert_eq!(d.source_kind, SourceKind::DirectoryView);
        // The reference name derives from the directory name (sanitized --
        // a tempdir's leading dot is stripped; pinning the exact spelling
        // would test sanitize_identifier, not this face).
        assert!(!d.reference_name.is_empty());
        assert_eq!(d.row_count, 2, "the footer-level count covers both files");
        assert_eq!(d.columns.len(), 2);
        assert_eq!(d.sample.len(), 2);
        // No snapshot exists: no source-files entry, no store file.
        assert!(!session.source_files.contains_key(&d.reference_name));
        assert!(!session
            .snapshot_dir()
            .join(format!("{}.duckdb", d.reference_name))
            .exists());
        // The read face derives the reference-form arm.
        let rows = session.list_rows();
        assert_eq!(
            rows[0].provenance,
            crate::model::DatasetProvenance::DirectoryView
        );
    }

    /// ADR-0156 D4 consumers: sql_from hands out the bare quoted name for a
    /// directory dataset, and that form queries the bound view -- the
    /// two-part file-source form would resolve its first part as a
    /// catalog/schema and miss the view, breaking the detail preview, the
    /// LLM sql_ref, and the sample tool.
    #[test]
    fn the_sql_from_form_queries_the_bound_directory_view() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_parquet(dir.path(), "a.parquet", "SELECT 1 AS a, 'x' AS b");
        let mut session = crate::session::Session::new().expect("session");
        let d = match session.ingest_directory(dir.path()) {
            LoadOutcome::Loaded(d) => d,
            other => panic!("expected Loaded, got {other:?}"),
        };
        let from = session
            .working_set
            .sql_from(&d.reference_name)
            .expect("registered");
        assert_eq!(from, format!("\"{}\"", d.reference_name));
        let admin = session.admin_engine.acquire().expect("engine");
        let n: i64 = admin
            .query_row(&format!("SELECT COUNT(*) FROM {from}"), [], |r| r.get(0))
            .expect("the sql_from form resolves against the bound view");
        assert_eq!(n, 1);
    }

    /// ADR-0156 D2: a schema mismatch fails ingest transactionally -- the
    /// working set is unchanged and the error names the odd file.
    #[test]
    fn ingest_directory_fails_on_schema_mismatch_without_polluting() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_parquet(dir.path(), "a.parquet", "SELECT 1 AS a, 'x' AS b");
        write_parquet(dir.path(), "odd.parquet", "SELECT 1 AS a");
        let mut session = crate::session::Session::new().expect("session");
        match session.ingest_directory(dir.path()) {
            LoadOutcome::Error(crate::model::LoadError::DirectorySchemaMismatch { detail }) => {
                assert!(detail.contains("odd.parquet"), "detail: {detail}");
            }
            other => panic!("expected DirectorySchemaMismatch, got {other:?}"),
        }
        assert_eq!(
            session.working_set.len(),
            0,
            "transactional: nothing registered"
        );
    }

    /// ADR-0156 D2: zero parquet files fail ingest with the self-correcting
    /// error (the UI names the parquet-only constraint).
    #[test]
    fn ingest_directory_fails_on_zero_match() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("notes.txt"), "not parquet").expect("txt");
        let mut session = crate::session::Session::new().expect("session");
        match session.ingest_directory(dir.path()) {
            LoadOutcome::Error(crate::model::LoadError::DirectoryNoParquet) => {}
            other => panic!("expected DirectoryNoParquet, got {other:?}"),
        }
        assert_eq!(session.working_set.len(), 0);
    }

    /// ADR-0156 D2: a root holding glob metacharacters fails ingest before
    /// any engine read -- the recursive glob is spliced with the raw path,
    /// so a bracketed name would read as a character class and a starred
    /// name would sweep sibling directories past the picked root. The
    /// working set is unchanged.
    #[test]
    fn ingest_directory_fails_on_glob_metacharacters_in_the_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bracketed = dir.path().join("Reports[old]");
        std::fs::create_dir(&bracketed).expect("bracketed dir");
        write_parquet(&bracketed, "a.parquet", "SELECT 1 AS a, 'x' AS b");
        let mut session = crate::session::Session::new().expect("session");
        match session.ingest_directory(&bracketed) {
            LoadOutcome::Error(crate::model::LoadError::DirectoryGlobEscape) => {}
            other => panic!("expected DirectoryGlobEscape, got {other:?}"),
        }
        assert_eq!(session.working_set.len(), 0);
    }

    /// The reference name de-conflicts like any source (ADR-0022 name_N):
    /// re-ingesting the same directory root takes the suffixed name, never
    /// a collision.
    #[test]
    fn ingest_directory_deconflicts_a_repeated_directory_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_parquet(dir.path(), "a.parquet", "SELECT 1 AS a");
        let mut session = crate::session::Session::new().expect("session");
        let first = match session.ingest_directory(dir.path()) {
            LoadOutcome::Loaded(d) => d,
            other => panic!("expected Loaded, got {other:?}"),
        };
        let second = match session.ingest_directory(dir.path()) {
            LoadOutcome::Loaded(d) => d,
            other => panic!("expected Loaded, got {other:?}"),
        };
        assert_ne!(first.reference_name, second.reference_name);
        assert!(second
            .reference_name
            .starts_with(&format!("{}_", first.reference_name)));
        assert_eq!(session.working_set.len(), 2);
    }

    /// ADR-0156 D6: removal drops the session's view and leaves the
    /// external directory untouched -- the files are still there and still
    /// loadable afterwards.
    #[test]
    fn removing_a_directory_dataset_leaves_the_external_directory_intact() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_parquet(dir.path(), "a.parquet", "SELECT 1 AS a");
        let mut session = crate::session::Session::new().expect("session");
        let d = match session.ingest_directory(dir.path()) {
            LoadOutcome::Loaded(d) => d,
            other => panic!("expected Loaded, got {other:?}"),
        };
        // The sole source: removal is a plain management action (ADR-0158).
        session.remove_source(&d.reference_name).expect("remove");
        assert_eq!(session.working_set.len(), 0);
        // The view is gone from the admin engine...
        let conn = session.admin_engine.acquire().expect("engine");
        assert!(
            conn.execute_batch(&format!(
                "SELECT * FROM {};",
                quote_ident(&d.reference_name)
            ))
            .is_err(),
            "the view is dropped with the dataset"
        );
        // ...and the external files survived.
        assert!(dir.path().join("a.parquet").exists());
        // Re-ingesting the same root works (the name is free again).
        assert!(matches!(
            session.ingest_directory(dir.path()),
            LoadOutcome::Loaded(_)
        ));
    }

    /// The Loaded descriptor's size_bytes must equal the store file's final
    /// on-disk length (issue #1485): the stat runs after the writing
    /// connection drops, and DuckDB flushes the main file on close -- a
    /// mid-open stat reads a partial figure, so this equality pins the
    /// ordering, not just that a stat happened.
    #[test]
    fn loaded_size_bytes_equals_the_store_file_length() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("people.csv");
        fs::write(&src, "id,name\n1,a\n2,b\n").expect("csv");
        let mut session = crate::session::Session::new().expect("session");
        let d = match session.ingest(&src) {
            LoadOutcome::Loaded(d) => d,
            other => panic!("expected Loaded, got {other:?}"),
        };
        let store = session
            .snapshot_dir()
            .join(format!("{}.duckdb", d.reference_name));
        let len = fs::metadata(&store).expect("store file").len();
        assert_eq!(d.size_bytes, len);
    }

    /// ADR-0141 D6 on the Excel batch (issue #1597): a sheet named like a
    /// bound workspace's manifest entry is a private registration and yields
    /// -- the committed reference name takes people_2, so the attach table's
    /// territory never holds a private row (which the provenance read face
    /// would badge as shared).
    #[test]
    fn excel_sheet_names_yield_to_the_shared_vocabulary() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The manifest entry whose name the sheet collides with.
        let src = dir.path().join("people.csv");
        fs::write(&src, "name,score\nAda,9\n").expect("csv");
        let workspace = tempfile::tempdir().expect("workspace");
        crate::workspace::datasets::add(workspace.path(), &src).expect("add");
        // One-sheet workbook named exactly like the manifest entry.
        let mut book = rust_xlsxwriter::Workbook::new();
        let sheet = book.add_worksheet();
        sheet.set_name("people").expect("sheet name");
        sheet.write_string(0, 0, "name").expect("header cell");
        sheet.write_string(1, 0, "Bo").expect("data cell");
        let book_path = dir.path().join("book.xlsx");
        book.save(&book_path).expect("save");

        let mut session = crate::session::Session::new().expect("session");
        session.set_workspace(std::fs::canonicalize(workspace.path()).expect("canonical"));
        match session.ingest(&book_path) {
            LoadOutcome::NeedsGuidance(_) => {}
            other => panic!("expected NeedsGuidance, got {other:?}"),
        }
        // The dialog's ticked sheet: the first row is the header, nothing
        // skipped.
        let outcome = session.ingest_guided(
            &book_path,
            &[crate::model::SheetGuidance {
                name: "people".into(),
                rectify: crate::model::SheetRectify {
                    header_row: 1,
                    skip_rows: vec![],
                },
            }],
        );
        match outcome {
            LoadOutcome::Loaded(d) => assert_eq!(
                d.reference_name, "people_2",
                "the sheet yields, the manifest keeps its name"
            ),
            other => panic!("expected Loaded, got {other:?}"),
        }
    }

    #[test]
    fn replace_source_refuses_a_directory_dataset_before_copy_in() {
        // The directory branch of the class guard (issue #1712): a reference-form
        // dataset is a VIEW, not an attached snapshot, so a replace would fail
        // at DETACH. The refusal lands before any dispatch/copy-in.
        let dir = tempfile::tempdir().expect("tempdir");
        write_parquet(dir.path(), "a.parquet", "SELECT 1 AS a");
        let mut session = crate::session::Session::new().expect("session");
        let dataset = match session.ingest_directory(dir.path()) {
            LoadOutcome::Loaded(d) => d,
            other => panic!("expected Loaded, got {other:?}"),
        };

        match session.replace_source(
            &dataset.reference_name,
            std::path::Path::new("/nonexistent.csv"),
        ) {
            LoadOutcome::Error(crate::model::LoadError::Other { detail }) => {
                assert!(
                    detail.contains("directory"),
                    "the refusal names the class: {detail}"
                );
            }
            other => panic!("expected a typed refusal, got {other:?}"),
        }
        assert!(
            session.get(&dataset.reference_name).is_some(),
            "the directory dataset descriptor is untouched"
        );
    }
}
