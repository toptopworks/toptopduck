//! Source lifecycle I/O orchestration on [`Session`] (ADR-0053 Decision 5, issue #67).
//!
//! These are the methods that change the set of loaded sources:
//! replace_source (re-upload onto an existing name), remove_source (delete),
//! and the private commit/event helpers (commit_removal, append_source_event).
//! They are a physical move out of
//! `session/mod.rs` for locality -- NOT a deep module: ADR-0053 Decision 5 evaluated
//! extracting them as an independent object and found it moves complexity
//! rather than concentrating it (the removal tests do not pass without the
//! `&mut Session` reach), so they stay `&mut Session` methods and only the
//! physical location changes. The testable kernel (cascade_stale / active /
//! deconflict) already lives in [`WorkingSet`]; what remains here is ATTACH /
//! DETACH orchestration, snapshot-file deletion, and atomic recipe persistence.
//!
//! The impl block is a sibling of the ones in `session/mod.rs` and
//! `session/ingest.rs`: Rust lets a descendant module
//! (`session::source_lifecycle`) add methods to a type defined in the ancestor
//! (`session`) and reach its private fields and helpers across sibling modules.
//! `release_snapshot` (in `session::ingest`) is `pub(super)` so
//! `commit_removal` here can call it; `append_source_event` below is also
//! `pub(super)` so the add-path helpers (`ingest_structured`, `commit_excel`)
//! now in `session::ingest` can record `Added` events.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::ingest;
use crate::ingest::schema::{attach_sql, quote_ident};
use crate::model::{
    DatasetDescriptor, DeleteImpactEntry, DiscardEvent, DiscardImpactPreview, DiscardResultError,
    LoadError, LoadOutcome, RectifyProvenance, RemoveSourceError, SourceKind, SourceLifecycleEvent,
    SourceLifecycleKind, SourceRef, StaleAnchor, StaleReason,
};
use crate::turn_window;

impl super::Session {
    /// Remove a source Dataset from the working set (issue #38, ADR-0040). The
    /// source-removal path: detaches the read-only snapshot, deletes its file,
    /// drops the dataset from the shared namespace, and appends a `Deleted`
    /// source lifecycle event to the thread. The event is first-class (always
    /// visible, occupies a timeline slot) but NOT a turn -- it never enters the
    /// LLM window or advances result_N.
    ///
    /// Removal is a plain management action (ADR-0158): there is no stored
    /// "current source" to protect, so any source -- including the one just
    /// uploaded -- can be removed. Dependent results no longer block removal
    /// either: the stale-cascade engine (#40) transitively marks every
    /// downstream `result_N` stale on commit.
    ///
    /// DETACH and snapshot-file removal are best-effort + logged (never silently
    /// swallowed): a failure leaves a ghost attachment or a stray temp file, but
    /// the working set (the source of truth) still reflects the removal and the
    /// session temp dir is wiped on drop. The session Mutex serializes this
    /// against an in-flight turn (correctness); the frontend's shared `loading`
    /// flag additionally disables source-management UI during the ADR-0040
    /// execution window (UX), so no in-flight guard is needed here.
    pub fn remove_source(&mut self, reference_name: &str) -> Result<(), RemoveSourceError> {
        // Snapshot the descriptor before any mutation: its display label rides
        // the Deleted event (the thread must still name what was removed after
        // the dataset is gone).
        let descriptor = self
            .working_set
            .get(reference_name)
            .ok_or_else(|| RemoveSourceError::NotFound(reference_name.to_string()))?
            .clone();

        // Class guard (issue #1712): a materialized result is discarded, never
        // removed. Removing its descriptor would drop the `results` membership
        // (so GC could no longer see the physical table) while leaving the
        // table behind -- an orphan beyond ADR-0013's reclaim path.
        if self.working_set.is_result(reference_name) {
            return Err(RemoveSourceError::Materialized(reference_name.to_string()));
        }

        self.commit_removal(&descriptor);
        Ok(())
    }

    /// Discard a materialized result (issue #1712, ADR-0158): soft-invalidate
    /// the result and its transitive downstream results. The descriptor stays
    /// registered (the history row and the detail face remain), the physical
    /// table is not dropped, and no source lifecycle event is appended --
    /// discard is not a source event. Since ADR-0163 D3/D8 the discard itself
    /// IS recorded: a non-rendered `Discard` transcript event takes the next
    /// `seq` (through the unified commit protocol), and the discarded result +
    /// transitive downstream carry that `seq` as their stale anchor's `at_seq`.
    /// Because the result is still in the `results` set and now stale,
    /// ADR-0013's GC may reclaim it later; meanwhile `resolve_readable` refuses
    /// it as a tool target and `stale_results` keeps it out of the LLM window.
    pub fn discard_result(&mut self, reference_name: &str) -> Result<(), DiscardResultError> {
        let Some(descriptor) = self.working_set.get(reference_name).cloned() else {
            return Err(DiscardResultError::NotFound(reference_name.to_string()));
        };
        if !self.working_set.is_result(reference_name) {
            return Err(DiscardResultError::NotMaterialized(
                reference_name.to_string(),
            ));
        }

        // The Discard event lands first: it occupies the next transcript seq,
        // and the cascade anchors point at it (ADR-0163 D3/D8).
        let seq = self.persister.next_seq_after(&self.timeline);
        self.timeline
            .push(super::TimelineEntry::Discard(DiscardEvent {
                reference_name: reference_name.to_string(),
                display_name: descriptor.display_name.clone(),
            }));
        let newly_stale = self.working_set.discard_result(
            reference_name,
            StaleAnchor {
                reference_name: reference_name.to_string(),
                display_name: descriptor.display_name.clone(),
                reason: StaleReason::Discarded,
                at_seq: Some(seq),
            },
        );
        if newly_stale.is_empty() {
            // Nothing live to invalidate (already stale, no live downstream):
            // roll back the uncommitted event so a repeated discard stays a
            // no-op.
            self.timeline.pop();
            return Ok(());
        }
        log::info!(
            target: "toptopduck::session",
            "弃用结果「{reference_name}」级联失效：{}",
            newly_stale.join(", ")
        );
        // Persist the Discard event + the stale anchors through the unified
        // commit protocol (transcript append, then recipe rewrite): the recipe
        // promotion records read `stale` from the live descriptor. Without this
        // write, a discard followed by a close would come back live on resume.
        self.persist_if_bound();
        Ok(())
    }

    /// The discard-confirm dialog's preview (issue #1712): the live downstream
    /// results a discard would invalidate, plus the result that would become
    /// the next question's default. Read-only and lenient -- an unknown name
    /// yields an empty downstream list and the current default -- because the
    /// commit path reports the typed refusal itself (`NotFound` /
    /// `NotMaterialized`). The next-active exclusion is exactly the set the
    /// discard would mark stale (self + live downstream), so the preview and
    /// the committed `resolve_active` cannot disagree.
    pub fn discard_impact_preview(&self, reference_name: &str) -> DiscardImpactPreview {
        // A discard is a result event, not a source event: `dependents_of`
        // scopes the conservative fallback to source subjects (ADR-0159 D3),
        // so no conservative result enters this reach.
        let downstream = self.working_set.stale_impact_preview(reference_name);
        let mut excluded: HashSet<String> = downstream
            .iter()
            .map(|entry| entry.reference_name.clone())
            .collect();
        excluded.insert(reference_name.to_string());
        let next_active =
            turn_window::resolve_active_excluding(&self.working_set, &self.turns(), &excluded)
                .and_then(|name| {
                    self.working_set.get(&name).map(|d| DeleteImpactEntry {
                        conservative: self.working_set.is_conservative(&name),
                        reference_name: name,
                        display_name: d.display_name.clone(),
                    })
                });
        DiscardImpactPreview {
            downstream,
            next_active,
        }
    }

    /// Commit a source removal: DETACH the read-only snapshot catalog, delete
    /// its snapshot file, drop the working-set entry, and append a `Deleted`
    /// lifecycle event. One place that owns
    /// the best-effort I/O + event append). All I/O here is best-effort +
    /// logged: a failure leaves a ghost attachment or a stray temp file, but
    /// the working set (source of truth) still reflects the removal and the
    /// session temp dir is wiped on drop. The session Mutex serializes this
    /// against an in-flight turn; the frontend's shared `loading` flag adds the
    /// ADR-0040 execution-window UX guard, so no in-flight guard is needed here.
    fn commit_removal(&mut self, descriptor: &DatasetDescriptor) {
        let reference_name = descriptor.reference_name.as_str();
        let display_name = descriptor.display_name.as_str();
        // The Deleted event occupies the next transcript seq; capture its
        // source spec BEFORE the snapshot release retires the reader entry
        // (ADR-0163 D3/D8).
        let seq = self.persister.next_seq_after(&self.timeline);
        let source = self.persister.source_ref_for(descriptor);
        // Cascade stale (issue #40, ADR-0013/0025/0040): before the source
        // leaves the working set, transitively mark every result_N downstream
        // of it (direct + via chained results) as stale, each carrying this
        // Deleted event's identity + seq as its traceability anchor. Stale
        // results stay registered (visible) -- only the source is removed
        // below.
        let newly_stale = self.working_set.cascade_stale(
            reference_name,
            StaleAnchor {
                reference_name: reference_name.to_string(),
                display_name: display_name.to_string(),
                reason: StaleReason::Deleted,
                at_seq: Some(seq),
            },
        );
        if !newly_stale.is_empty() {
            log::info!(
                target: "toptopduck::session",
                "删除源「{reference_name}」级联失效：{}", newly_stale.join(", ")
            );
        }

        // Release the snapshot (DETACH + remove file + drop working-set entry).
        // Shared with `detach_snapshot`; best-effort + logged I/O. A failure
        // leaves a ghost attachment or a stray temp file, but the working set
        // (source of truth) already reflects the removal and the session temp
        // dir is wiped on drop.
        self.release_snapshot(reference_name);

        // Append the Deleted event. The descriptor still carries the display
        // label, so the event names what was removed.
        self.append_source_event(SourceLifecycleKind::Deleted, source);
    }

    /// Re-upload a file onto an existing dataset's reference name (ADR-0042,
    /// issue #11 slice 4b): a fresh snapshot takes over the name and the old
    /// snapshot is discarded. Distinct from [`Self::ingest`] (add): the reference
    /// name to take over is explicit, and the new snapshot does **not** receive a
    /// de-conflicted new name.
    ///
    /// Transactional up to the file swap. The new snapshot is pre-attached under
    /// a `__swap` alias and confirmed readable **before** the old one is touched,
    /// so any failure up to and including that confirmation (copy-in parse, new-
    /// snapshot mount, swap/release, old-DETACH) leaves the working set and the
    /// old snapshot untouched and still queryable. Only after the new snapshot is
    /// confirmed is the old one detached and its file removed; the swap file is
    /// then promoted to the formal name (or attached in place when the rename is
    /// blocked by a lingering old handle). That promote operates on an already-
    /// verified file, so the post-confirm steps are deterministic file moves plus
    /// a re-ATTACH of the same file under the reference name.
    ///
    /// Only structured files (CSV/Parquet/JSON) are supported here -- they map
    /// 1:1 to a single snapshot taking over the name. Excel workbooks (multi-
    /// sheet semantics, guided rectify) need their own replace path and are out
    /// of scope for this slice; passing one returns an error and leaves the
    /// working set untouched. `.xls` is rejected with the same actionable hint as
    /// ingest. This is also the sole way to fix a mis-inferred type or a bad
    /// rectify: source snapshots are read-only, so the data can only be swapped
    /// by re-uploading (ADR-0020).
    pub fn replace_source(&mut self, reference_name: &str, path: &Path) -> LoadOutcome {
        // The reference name must already be loaded -- a replace targets an
        // existing source, it never creates one.
        let existing = match self.working_set.get(reference_name) {
            Some(d) => d.clone(),
            None => {
                return LoadOutcome::Error(LoadError::UnknownDataset {
                    reference_name: reference_name.to_string(),
                })
            }
        };

        // Class guard (issue #1712): replace is a source-only action, and only
        // for a session-private upload. A materialized result lives in the
        // main database (DETACH would fail); a directory dataset is a VIEW
        // (DETACH would fail); a shared alias is a read-only ATTACH owned by
        // the workspace (DETACH would silently succeed, then copy-in would
        // overwrite the alias with a private snapshot). Refuse all three
        // before any copy-in, so the working set and the engine stay untouched.
        if let Some(detail) = self.replace_class_refusal(reference_name) {
            return LoadOutcome::Error(LoadError::Other { detail });
        }

        // Dispatch the new file. Same front door as ingest: .xls rejected up
        // front; structured formats go to copy-in; .xlsx is refused here (its
        // multi-sheet / guided replace semantics are a separate slice).
        let dispatched = ingest::dispatch(path);
        let reader = match dispatched {
            ingest::Dispatched::Xls => return LoadOutcome::Error(LoadError::LegacyExcel),
            ingest::Dispatched::Xlsx => {
                return LoadOutcome::Error(LoadError::Other {
                    detail:
                        "xlsx replace is not supported (multi-sheet semantics pending); use a structured file"
                            .into(),
                });
            }
            _ => match ingest::reader_for(&dispatched) {
                Some(r) => r,
                None => {
                    let requested = match dispatched {
                        ingest::Dispatched::Unsupported(ext) => ext,
                        _ => String::new(),
                    };
                    return LoadOutcome::Error(LoadError::UnsupportedFormat { requested });
                }
            },
        };

        // Copy-in the new file under a swap stem: the old snapshot's file
        // (`<ref>.duckdb`) is still attached and held, so the new one must land
        // elsewhere first. copy_in clears any stale swap file from a prior failed
        // attempt before writing.
        let swap_alias = format!("{reference_name}__swap");
        let new_snap =
            match ingest::loader::copy_in(path, &self.snapshot_dir(), &swap_alias, reader) {
                Ok(s) => s,
                Err(e) => return LoadOutcome::Error(e),
            };

        // Confirm the new snapshot mounts BEFORE retiring the old one: pre-attach
        // it under the swap alias (distinct from `<ref>`, so both co-exist). A
        // mount failure here means the new file is unusable -- the swap file is
        // removed and the old snapshot stays attached and queryable, working set
        // untouched. This front-loads the only non-deterministic failure (can the
        // engine open this snapshot?) ahead of any destructive step, so a bad new
        // file never costs the user the old one.
        let swap_path = new_snap.file_path.to_string_lossy().into_owned();
        if let Err(e) = self
            .admin_engine
            .execute_batch(&attach_sql(&swap_path, &swap_alias))
        {
            log::warn!(
                target: "toptopduck::session",
                "pre-attach of new snapshot failed during replace for {reference_name}: {e}"
            );
            let _ = fs::remove_file(&new_snap.file_path);
            return LoadOutcome::Error(LoadError::Other {
                // English technical detail for the fold (issue #131): the primary
                // message is the fixed catalog wording; the DuckDB attach error
                // rides in the technical-details fold, not the primary message.
                detail: format!("failed to mount new snapshot: {e}"),
            });
        }
        // Release the swap file's handle so the promote step can rename it. This
        // DETACHes the very attachment just confirmed, so it cannot fail for a
        // file-content reason; on failure the old snapshot is still attached and
        // queryable, so we abort before any damage (the swap file is best-effort
        // removed, though the held handle may keep it until session drop).
        if let Err(e) = self
            .admin_engine
            .execute_batch(&format!("DETACH {};", quote_ident(&swap_alias)))
        {
            log::warn!(
                target: "toptopduck::session",
                "DETACH swap failed during replace for {reference_name}: {e}"
            );
            let _ = fs::remove_file(&new_snap.file_path);
            return LoadOutcome::Error(LoadError::Other {
                detail: format!("failed to release new snapshot: {e}"),
            });
        }

        // New snapshot confirmed -- retire the old one. DETACH first to release
        // the old file's handle (Windows won't remove a held file); if DETACH
        // fails the old snapshot is still attached and usable, so the swap file is
        // orphaned and removed, and the error is reported with the working set
        // untouched.
        if let Err(e) = self
            .admin_engine
            .execute_batch(&format!("DETACH {};", quote_ident(reference_name)))
        {
            log::warn!(
                target: "toptopduck::session",
                "DETACH old failed during replace for {reference_name}: {e}"
            );
            let _ = fs::remove_file(&new_snap.file_path);
            return LoadOutcome::Error(LoadError::Other {
                detail: format!("failed to release old snapshot: {e}"),
            });
        }
        // Old detached -- remove its file from the tree (where the snapshot
        // lives). Best-effort (mirrors rollback_excel): a remove failure
        // (e.g. a lingering handle on Windows) is logged, then the promote
        // step falls back to attaching the swap file in place.
        let formal = self.snapshot_dir().join(format!("{reference_name}.duckdb"));
        if let Err(e) = fs::remove_file(&formal) {
            log::warn!(
                target: "toptopduck::session",
                "old snapshot file removal during replace for {reference_name}: {e}"
            );
        }
        // Promote the swap file to the formal name when possible; if rename
        // fails (the old file couldn't be cleared), attach the swap file where
        // it is -- both files live in the tree, resident until session delete.
        let attach_path = match fs::rename(&new_snap.file_path, &formal) {
            Ok(()) => formal.to_string_lossy().into_owned(),
            Err(e) => {
                log::warn!(
                    target: "toptopduck::session",
                    "rename swap->formal during replace for {reference_name}: {e}"
                );
                swap_path
            }
        };
        // Post-confirm window -- unrecoverable from here on. The old snapshot
        // is already detached and its file best-effort removed, so a failure at
        // this final ATTACH leaves the session half-attached: `reference_name`
        // has no attachment, yet `working_set` still holds the stale descriptor
        // (it is updated only after this succeeds). In practice this ATTACH
        // cannot fail -- the same file attached successfully in the pre-attach
        // step, and the session is single-threaded under its Mutex -- so the
        // only realistic triggers are OS-level (e.g. an AV scan locking the
        // renamed path). Recovery is a session restart; accepted as the
        // implementation-level cost of skipping a swap-then-cleanup round-trip
        // (not an ADR-level decision -- a second attach-pass would complicate
        // the replace path for a near-zero-probability OS-level failure).
        if let Err(e) = self
            .admin_engine
            .execute_batch(&attach_sql(&attach_path, reference_name))
        {
            return LoadOutcome::Error(LoadError::Other {
                detail: format!("failed to mount new snapshot: {e}"),
            });
        }

        // Record the post-replace attached file (formal name, or the swap path
        // when the rename fallback fired) for the sandbox re-attach path.
        self.source_files
            .insert(reference_name.to_string(), PathBuf::from(&attach_path));
        // The descriptor's size stats the attached file (the data body, issue
        // #1485); the writing connection is long dropped, so the figure is final.
        let size_bytes = crate::session::snapshot::snapshot_len(Path::new(&attach_path));
        // A replace re-bases the source on extension dispatch (the new file
        // was read by ITS extension) -- drop any recorded reader so the
        // recipe does not carry the old registration's fn-named reader over
        // a different file shape (ADR-0137 D4).
        self.persister.source_readers.remove(reference_name);

        // Capture the carried-over display label before the descriptor swap --
        // the Replaced event + cascade anchor name what was replaced, and a
        // future carry-over rule change must not retroactively alter either.
        let display_name = existing.display_name.clone();

        // Cascade stale (issue #41, ADR-0025/0041): before the new descriptor
        // commits, transitively mark every result_N downstream of this source
        // stale, each carrying this Replaced event's identity with reason =
        // Replaced. The reference name is stable (the new snapshot just took it
        // over), so the cascade keys correctly; a result already stale keeps
        // its first anchor (ADR-0041 终局死轮). Mirrors `commit_removal`'s
        // delete-cascade -- distinct in reason, and in that the source stays
        // registered (the descriptor swap happens just below). The Replaced
        // event's transcript seq (ADR-0163 D3/D8) anchors the cascade.
        let seq = self.persister.next_seq_after(&self.timeline);
        let newly_stale = self.working_set.cascade_stale(
            reference_name,
            StaleAnchor {
                reference_name: reference_name.to_string(),
                display_name: display_name.clone(),
                reason: StaleReason::Replaced,
                at_seq: Some(seq),
            },
        );
        if !newly_stale.is_empty() {
            log::info!(
                target: "toptopduck::session",
                "换源「{reference_name}」级联失效：{}", newly_stale.join(", ")
            );
        }

        // Commit: update the descriptor in place. The reference name is stable
        // (every existing reference now resolves to the new data); the display
        // label carries over (a user rename survives the replace, ADR-0037); the
        // privacy config carries over too (issue #9 AC4: a source's privacy
        // intent survives a re-upload -- entries for columns that no longer exist
        // are ignored at read time, ADR-0011); the body reflects the new snapshot.
        // A source itself is never stale (the cascade marks result_N, not the
        // source descriptor).
        let updated = DatasetDescriptor {
            reference_name: reference_name.to_string(),
            display_name: existing.display_name,
            source_path: path.to_string_lossy().to_string(),
            columns: new_snap.columns,
            row_count: new_snap.row_count,
            sample: new_snap.sample,
            fingerprint: new_snap.fingerprint,
            size_bytes,
            rectify: RectifyProvenance::NotApplicable,
            privacy: existing.privacy,
            stale: None,
            source_kind: SourceKind::File,
        };
        // `replace` returns `false` only on an unregistered name -- a logic bug,
        // not a user error (the `existing` lookup at the top confirmed
        // registration, and the cascade above marks result_N, not the source
        // descriptor). Assert so a future regression can't silently leave the
        // source unswapped while the Replaced event still lands below.
        assert!(
            self.working_set.replace(updated.clone()),
            "replace_source targets a confirmed-existing source"
        );

        // Append the Replaced source lifecycle event (ADR-0040, issue #41):
        // first-class in the thread (always visible, occupies a slot) but NOT a
        // turn -- never enters the LLM window or advances result_N. The display
        // label was captured above so the event still names what was replaced;
        // the event carries the taking-over source's full spec (ADR-0163 D3).
        let source = self.persister.source_ref_for(&updated);
        self.append_source_event(SourceLifecycleKind::Replaced, source);

        LoadOutcome::Loaded(updated)
    }

    /// The replace class guard's refusal detail (issue #1712), or `None` when
    /// the name is a session-private upload (the only replaceable class). Kept
    /// as a small seam so the three refusals share one place and the reason is
    /// spelled once.
    fn replace_class_refusal(&self, reference_name: &str) -> Option<String> {
        if self.working_set.is_result(reference_name) {
            return Some(
                "replace is not supported for materialized results; discard the result and re-ask instead"
                    .into(),
            );
        }
        if self
            .working_set
            .get(reference_name)
            .is_some_and(|d| d.source_kind == SourceKind::DirectoryView)
        {
            return Some(
                "replace is not supported for directory datasets; remove the reference and add the directory again"
                    .into(),
            );
        }
        if self.shared_attaches.record(reference_name).is_some() {
            return Some(
                "replace is not supported for shared datasets; the workspace owns their data"
                    .into(),
            );
        }
        None
    }

    /// Append a source lifecycle event (Added / Deleted / Replaced) to
    /// the conversation thread and atomically persist the recipe (ADR-0034 /
    /// ADR-0040). The event snapshots the source's full spec (ADR-0163 D3):
    /// the caller passes the `SourceRef` captured at event time -- the new
    /// source for Added/Replaced, the last spec for Deleted.
    ///
    /// `pub(super)`: callers span both this module (`commit_removal`,
    /// `replace_source`) and the add-path helpers in `session::ingest`
    /// (`ingest_directory`, `ingest_structured`, `commit_excel`), which record
    /// `Added` events. The parent cannot reach a child-module private method,
    /// so the minimal visibility that still names the boundary is `pub(super)`.
    pub(super) fn append_source_event(&mut self, kind: SourceLifecycleKind, source: SourceRef) {
        self.timeline
            .push(super::TimelineEntry::Source(SourceLifecycleEvent {
                kind,
                reference_name: source.reference_name.clone(),
                display_name: source.display_name.clone(),
                source: Some(source),
            }));
        // ADR-0034 / ADR-0040: a source lifecycle operation also lands its
        // terminal state to the recipe atomically (changing the current
        // source set is a recipe mutation, not just a thread entry).
        self.persist_if_bound();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ColumnSchema, DatasetPrivacy};

    fn descriptor(reference_name: &str) -> DatasetDescriptor {
        DatasetDescriptor {
            reference_name: reference_name.to_string(),
            display_name: reference_name.to_string(),
            source_path: format!("/{reference_name}.csv"),
            columns: vec![ColumnSchema {
                name: "c".into(),
                canonical_type: "INTEGER".into(),
            }],
            row_count: 1,
            sample: vec![vec!["1".into()]],
            fingerprint: reference_name.into(),
            rectify: RectifyProvenance::NotApplicable,
            privacy: DatasetPrivacy::default(),
            size_bytes: 0,
            stale: None,
            source_kind: SourceKind::File,
        }
    }

    #[test]
    fn replace_refuses_a_shared_alias_before_copy_in() {
        // The shared branch of the class guard (issue #1712): a workspace
        // alias is a read-only ATTACH owned by the workspace. Replacing it
        // would DETACH the link and copy a private snapshot over the same
        // name -- the guard must refuse before any copy-in.
        let mut session = super::super::Session::new().expect("session");
        let alias = session
            .shared_attaches
            .resolve_or_assign("shared_people", &session.working_set);
        session.working_set.register(descriptor(&alias));

        match session.replace_source(&alias, Path::new("/nonexistent.csv")) {
            LoadOutcome::Error(LoadError::Other { detail }) => {
                assert!(
                    detail.contains("shared"),
                    "the refusal names the class: {detail}"
                );
            }
            other => panic!("expected a typed refusal, got {other:?}"),
        }
        assert!(
            session.get(&alias).is_some(),
            "the shared alias descriptor is untouched"
        );
    }
}
