//! RecipePersister: the session's persistence concern, extracted as a deep
//! module (issue #415). Owns the persistence binding, the projection
//! ([`Self::build_recipe`] / [`Self::project`]), the dual-file commit loop
//! ([`Self::save_if_bound`] + `recipe.json` atomic write + `transcript.jsonl`
//! append, ADR-0163), conflict resolution, and the single-writer gate
//! ([`Self::bind`] / [`Self::adopt_resumed`] / [`Self::release_key`]).
//!
//! ## Commit protocol (ADR-0163 D4)
//!
//! A terminal event writes `transcript.jsonl` FIRST (append one row with
//! `seq = last_seq + 1`, `ts = now` and fsync), then atomically rewrites
//! `recipe.json` (state + advanced `last_seq`). A crash between the two leaves
//! the event uncommitted: rows past `last_seq` are ignored on read and
//! truncated before the next write. Header-only mutations (rename, model /
//! thought / posture / workspace) rewrite `recipe.json` only -- they consume
//! no `seq` and never append a transcript row. The projection compares the
//! live timeline against the committed timeline prefix (`timeline_seq_map`),
//! so any new timeline entries automatically go through the append protocol
//! and unchanged timelines take the header-only path.
//!
//! ## Legacy v7 lazy upgrade (ADR-0163 D5)
//!
//! A resumed v7 session adopts the in-memory migrated transcript rows and
//! `last_seq`; opening never rewrites the file. The first persistence write
//! (terminal or header) sees `legacy_layout` and writes a full
//! `transcript.jsonl` via temp + rename BEFORE atomically rewriting
//! `recipe.json` as v8 -- crashing between the two leaves the old v7 recipe
//! intact and an orphan transcript that the next upgrade overwrites.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::persistence::recipe::{
    Recipe, RecipeOutcome, RecipePromotion, RecipeTurn, RecipeTurnPromotions, SourceRef,
    TurnTimestamps,
};
use crate::persistence::registry::{canonicalize_recipe, release, try_acquire};
use crate::persistence::transcript::{
    append_transcript_lines, transcript_matches_cursor, transcript_path_for, truncate_transcript,
    unix_ms_now, write_transcript_atomic, TranscriptEntry, TranscriptLine,
};
use crate::persistence::{save_atomic, SaveError};
use crate::workingset::WorkingSet;

use super::TimelineEntry;

/// Why a `recipe.json` auto-write was suspended (ADR-0035 Decision 3, issue #50).
/// Surfaced to the decision face by the NON-consuming
/// [`RecipePersister::peek_pending_conflict`] (issue #1715);
/// [`RecipePersister::take_pending_conflict`] is the decision-action consume.
/// The engine NEVER silently clobbers the externally-edited file; the caller
/// resolves the conflict via [`RecipePersister::conflict_keep_mine`] /
/// [`RecipePersister::conflict_save_as_new`] (and drop + reopen for reload).
#[derive(Debug, Clone, serde::Serialize)]
pub struct PendingConflict {
    /// The bound `recipe.json` path whose on-disk content diverged.
    pub path: PathBuf,
    /// The hash the session recorded after its last successful write -- what
    /// the session believes the disk file SHOULD look like.
    pub expected_hash: String,
    /// The hash the session just computed from the file on disk -- evidence
    /// that an external edit (another window, a text editor, a sync tool)
    /// changed the file under us.
    pub found_hash: String,
}

/// SHA-256 of a `recipe.json` file's bytes (ADR-0035 Decision 3, issue #50). Used as the
/// pre-write external-change baseline: the persister records this after every
/// successful write and compares the file's current hash before the next write.
/// Returns `Ok(None)` when the file does not exist -- a missing file is not a
/// conflict (the next write recreates it; there is nothing on disk to clobber),
/// so the caller proceeds without a baseline.
pub(super) fn hash_file(path: &Path) -> Result<Option<String>, std::io::Error> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // ADR-0086 / issue #364 review I3: the bytes->hex step is shared via
    // crate::util::sha256_hex (also used by the skills module's content hash).
    Ok(Some(crate::util::sha256_hex(&bytes)))
}

/// One projection of the live working set + timeline (ADR-0163): the v8
/// recipe, plus any transcript rows that have not been committed yet and the
/// full timeline-index -> transcript-seq map once those rows are appended.
struct Projection {
    recipe: Recipe,
    new_lines: Vec<TranscriptLine>,
    seqs: Vec<Option<u64>>,
}

/// The session's persistence concern (issue #415): owns the `recipe.json`
/// binding, the `transcript.jsonl` commit state, the external-change
/// baseline, the single-writer registry key, and the projection from the
/// live working set + timeline to a persisted [`Recipe`] + transcript rows.
///
/// The persister does NOT own a [`Drop`] impl -- the single-writer key's
/// release path is [`Session::Drop`](super::Session), which calls
/// [`Self::release_key`] BEFORE firing the drop signal. A separate Drop on
/// this struct would introduce a second release path and break the explicit
/// ordering guarantee.
pub(super) struct RecipePersister {
    /// The copy-in reader each programmatically registered source was read
    /// with (ADR-0137 D4): the write-through state for the persisted
    /// `SourceRef.reader` -- registration records here, `build_recipe`
    /// reads here, and the removal / replace paths clear entries so a ref
    /// name never inherits a stale reader from a prior registration.
    /// Absent entries (manual-ingest sources) dispatch by extension on
    /// replay, exactly as before.
    pub(super) source_readers: HashMap<String, String>,
    /// The bound `recipe.json` path (ADR-0034). When `Some`, every terminal turn
    /// and source lifecycle event atomically rewrites the recipe at this path.
    recipe_path: Option<PathBuf>,
    /// The user-facing session name (ADR-0034). Carried in the recipe header.
    session_name: Option<String>,
    /// The most recent per-turn atomic-write failure (ADR-0034).
    persist_error: Option<SaveError>,
    /// The canonical form of [`Self::recipe_path`] (ADR-0035 Decision 3): the
    /// registry key under which this persister holds the file.
    recipe_canonical: Option<PathBuf>,
    /// SHA-256 of the `recipe.json` file's bytes as of the last successful write
    /// (ADR-0035 Decision 3).
    last_written_hash: Option<String>,
    /// A pre-write external-change conflict surfaced by the hash check
    /// (ADR-0035 Decision 3).
    pending_conflict: Option<PendingConflict>,
    /// The session's immutable discovery snapshot (ADR-0119 Decision 3):
    /// set once (creation / resume adoption) through the session-side
    /// setter -- the only writer today, so this copy cannot drift (the
    /// accessor's debug check trips on a future bypass) -- and layered
    /// onto every build ([`Recipe::with_discovery_snapshot`]).
    discovery_snapshot: Vec<String>,
    /// Committed transcript rows (`seq` 1..=`last_seq`), the in-memory mirror
    /// of the on-disk `transcript.jsonl` (ADR-0163 D4). Empty for an unbound
    /// / fresh session; adopted from disk (or the v7 in-memory split) on
    /// resume.
    transcript: Vec<TranscriptLine>,
    /// Highest committed transcript `seq` -- the recipe `last_seq` commit
    /// boundary (ADR-0163 D4).
    last_seq: u64,
    /// Seq assigned to each timeline entry in the committed prefix, parallel
    /// to `timeline[..timeline_seq_map.len()]` (`None` for a legacy Skill
    /// entry that has no transcript row). Its length also acts as the
    /// committed timeline cursor: entries at or past it are new events.
    timeline_seq_map: Vec<Option<u64>>,
    /// Byte length of the committed transcript prefix on disk.
    committed_bytes: u64,
    /// The on-disk transcript may carry an uncommitted tail past
    /// `committed_bytes` (crash between transcript append and recipe rewrite,
    /// or a failed recipe save after an append); the next write truncates it
    /// before appending (ADR-0163 D4).
    tail_dirty: bool,
    /// The session was loaded from a pre-v8 single-file recipe; the next
    /// write lazily upgrades the layout (transcript atomically first, then
    /// recipe, ADR-0163 D5).
    legacy_layout: bool,
    /// The next write must atomically rewrite the whole transcript (a fresh
    /// bind path, save-as-new, keep-mine overwrite) rather than append.
    needs_full_write: bool,
}

impl RecipePersister {
    /// A fresh, unbound persister -- no `recipe.json` path, no baseline, no errors.
    pub(super) fn new() -> Self {
        Self {
            source_readers: HashMap::new(),
            recipe_path: None,
            session_name: None,
            persist_error: None,
            recipe_canonical: None,
            last_written_hash: None,
            pending_conflict: None,
            discovery_snapshot: Vec::new(),
            transcript: Vec::new(),
            last_seq: 0,
            timeline_seq_map: Vec::new(),
            committed_bytes: 0,
            tail_dirty: false,
            legacy_layout: false,
            needs_full_write: false,
        }
    }

    /// The bound `recipe.json` path, if any (ADR-0034).
    pub(super) fn recipe_path(&self) -> Option<&Path> {
        self.recipe_path.as_deref()
    }

    /// The user-facing session name, if bound to a `recipe.json` (ADR-0034).
    pub(super) fn session_name(&self) -> Option<&str> {
        self.session_name.as_deref()
    }

    /// Set the session name (for rename, ADR-0060, or first-turn auto-name,
    /// ADR-0089 Decision 4). Does NOT persist -- the caller follows with
    /// [`Self::save_if_bound`].
    pub(super) fn set_session_name(&mut self, name: String) {
        self.session_name = Some(name);
    }

    /// Set the discovery snapshot (ADR-0119 Decision 3): called once, from
    /// the session-side setter (`Session::set_discovery_snapshot`), at
    /// creation and at resume adoption -- immutable afterwards, so the
    /// persister-held copy cannot drift from the session's today (the
    /// accessor's debug check guards a future direct-write bypass).
    pub(super) fn set_discovery_snapshot(&mut self, names: Vec<String>) {
        self.discovery_snapshot = names;
    }

    /// The persister-held copy of the discovery snapshot, read by the
    /// consistency debug-check in [`Session::discovery_snapshot`] (issue
    /// #989 F): the session-side setter remains the only writer, so the two
    /// copies agree unless a future session-construction path writes a
    /// field directly.
    pub(super) fn discovery_snapshot(&self) -> &[String] {
        &self.discovery_snapshot
    }

    // --- Projection --------------------------------------------------------

    /// Project the live working set + timeline into a persisted [`Recipe`]
    /// (ADR-0034/0036/0041/0078/0084/0086/0163). The persister supplies the
    /// `recipe.json` path (for relative-path resolution, ADR-0036 Decision 4)
    /// and the session name; the working set and timeline are passed by
    /// reference because they live on [`Session`](super::Session).
    ///
    /// The recipe's `turns` carry per-turn promotions keyed by the owning
    /// timeline entry's transcript `seq`; the transcript rows themselves omit
    /// promotions. `last_seq` is the effective commit boundary: the committed
    /// `last_seq` plus however many new transcript rows this projection will
    /// append (read-only callers see the state as if the pending events had
    /// committed).
    pub(super) fn build_recipe(
        &self,
        working_set: &WorkingSet,
        timeline: &[TimelineEntry],
        config: &super::SessionRuntimeFacts,
    ) -> Recipe {
        self.project(working_set, timeline, config, None).recipe
    }

    /// Project the full effective transcript rows for inspection: the
    /// committed rows plus any rows the next write would append (ADR-0163).
    /// Mirrors [`Self::build_recipe`] for the log half (test/diagnostic
    /// facade; no side effects, no `ts` stamped on projected rows).
    pub(super) fn build_transcript_lines(
        &self,
        working_set: &WorkingSet,
        timeline: &[TimelineEntry],
        config: &super::SessionRuntimeFacts,
    ) -> Vec<TranscriptLine> {
        let projection = self.project(working_set, timeline, config, None);
        let mut all = self.transcript.clone();
        all.extend(projection.new_lines);
        all
    }

    /// The seq the next appended transcript row will occupy (ADR-0163 D4):
    /// the committed `last_seq` plus the pending non-Skill timeline entries
    /// plus one. Callers that need the causal `at_seq` BEFORE the event lands
    /// (source cascades, discards) read this; the projection assigns the same
    /// number once the entry is pushed.
    pub(super) fn next_seq_after(&self, timeline: &[TimelineEntry]) -> u64 {
        let committed = self.timeline_seq_map.len();
        let pending = timeline
            .iter()
            .skip(committed)
            .filter(|entry| !matches!(entry, TimelineEntry::Skill(_)))
            .count() as u64;
        self.last_seq + pending + 1
    }

    /// Project one working-set descriptor to its portable [`SourceRef`]
    /// (ADR-0036 Decision 4 hybrid paths: `source_path` always absolute,
    /// `relative_path` set when in the recipe directory subtree). Shared by
    /// the recipe `sources` projection and the source lifecycle events that
    /// snapshot the source spec (ADR-0163 D3/D8).
    pub(super) fn source_ref_for(&self, d: &crate::model::DatasetDescriptor) -> SourceRef {
        let duck_dir = self.recipe_path.as_deref().and_then(Path::parent);
        let relative_path = duck_dir
            .and_then(|dir| Path::new(&d.source_path).strip_prefix(dir).ok())
            .map(|rel| {
                rel.components()
                    .filter_map(|c| c.as_os_str().to_str())
                    .collect::<Vec<_>>()
                    .join("/")
            });
        SourceRef {
            reference_name: d.reference_name.clone(),
            display_name: d.display_name.clone(),
            source_path: d.source_path.clone(),
            relative_path,
            rectify: d.rectify.clone(),
            fingerprint: d.fingerprint.clone(),
            reader: self.source_readers.get(&d.reference_name).cloned(),
            source_kind: d.source_kind,
        }
    }

    /// The shared projection behind `build_recipe` and `persist`: computes the
    /// recipe, any new transcript rows (stamped with `now_ts`), and the full
    /// timeline -> seq map.
    fn project(
        &self,
        working_set: &WorkingSet,
        timeline: &[TimelineEntry],
        config: &super::SessionRuntimeFacts,
        now_ts: Option<u64>,
    ) -> Projection {
        let committed_cursor = self.timeline_seq_map.len();
        debug_assert!(
            committed_cursor <= timeline.len(),
            "timeline shrank below the committed transcript cursor ({committed_cursor} > {})",
            timeline.len()
        );
        let mut seqs: Vec<Option<u64>> = self.timeline_seq_map.clone();
        let mut next_seq = self.last_seq;
        let mut new_lines: Vec<TranscriptLine> = Vec::new();

        for entry in timeline.iter().skip(committed_cursor) {
            if matches!(entry, TimelineEntry::Skill(_)) {
                // Legacy Skill events have no transcript row (ADR-0163 D6);
                // no live or resumed path can produce one today (resumed
                // timelines rebuild from TranscriptEntry, which has no Skill
                // variant) -- the None keeps this projection total and the
                // cursor aligned regardless.
                seqs.push(None);
                continue;
            }
            next_seq += 1;
            seqs.push(Some(next_seq));
            let payload = match entry {
                TimelineEntry::Turn {
                    record,
                    audit,
                    preserved,
                } => {
                    let turn = match preserved {
                        Some(original) => (**original).clone(),
                        None => Self::turn_from_record(record, audit),
                    };
                    TranscriptEntry::turn_from(turn)
                }
                TimelineEntry::Source(ev) => TranscriptEntry::Source(ev.clone()),
                TimelineEntry::SharedAttach(ev) => TranscriptEntry::SharedAttach(ev.clone()),
                TimelineEntry::Discard(ev) => TranscriptEntry::Discard(ev.clone()),
                TimelineEntry::Skill(_) => unreachable!("handled above"),
            };
            new_lines.push(TranscriptLine::new(next_seq, now_ts, payload));
        }

        // Per-turn promotion chains (ADR-0163 D3): recorded from the current
        // working set for live turns, or carried verbatim from the preserved
        // original for a replay-degraded turn. A Materialized turn whose every
        // promotion was GC'd (no surviving descriptor) records no chain.
        let turns: Vec<RecipeTurnPromotions> = timeline
            .iter()
            .zip(seqs.iter())
            .filter_map(|(entry, seq)| {
                let TimelineEntry::Turn {
                    record, preserved, ..
                } = entry
                else {
                    return None;
                };
                let turn_seq = (*seq)?;
                let promotions = match preserved {
                    Some(original) => match &original.outcome {
                        RecipeOutcome::Materialized { promotions, .. } => promotions.clone(),
                        _ => Vec::new(),
                    },
                    None => Self::promotions_from_record(record, working_set),
                };
                if promotions.is_empty() {
                    None
                } else {
                    Some(RecipeTurnPromotions {
                        turn_seq,
                        promotions,
                    })
                }
            })
            .collect();

        let effective_last_seq = next_seq;
        let sources = self.project_sources(working_set, timeline);
        let recipe = Recipe::build(
            self.session_name.clone().unwrap_or_default(),
            sources,
            turns,
        )
        .expect(
            "RecipePersister::build_recipe produces a recipe satisfying Recipe::build invariants",
        )
        .with_last_seq(effective_last_seq)
        // ADR-0095 (+ ADR-0102's last_runtime): layer the session-level
        // runtime facts onto the header so every auto-write persists the
        // selections + the discovery cache + the last turn's runtime.
        .with_session_runtime_facts(
            config.model.clone(),
            config.thought_level.clone(),
            config.cached_discovered.clone(),
            config.last_runtime.clone(),
        )
        // ADR-0119 Decision 3: the session's immutable discovery snapshot
        // rides the header so resume restores it explicitly.
        .with_discovery_snapshot(self.discovery_snapshot.clone())
        // ADR-0137 (issue #1381): the workspace binding rides the header
        // from the SAME session-level facts the runtime selections use.
        // ADR-0154: the posture pair's endpoint scope rides the same facts.
        .with_posture_endpoint(config.posture_endpoint.clone())
        .with_workspace(config.workspace.clone());

        Projection {
            recipe,
            new_lines,
            seqs,
        }
    }

    /// The current source set projection (ADR-0036 Decision 4 hybrid paths:
    /// `source_path` always absolute, `relative_path` set when in the recipe
    /// directory subtree).
    fn project_sources(
        &self,
        working_set: &WorkingSet,
        timeline: &[TimelineEntry],
    ) -> Vec<SourceRef> {
        // ADR-0141 D9: shared attaches ride the transcript events, never the
        // sources -- resume restores them from the workspace store.
        let shared_names: std::collections::HashSet<&str> = timeline
            .iter()
            .filter_map(|entry| match entry {
                TimelineEntry::SharedAttach(ev) => Some(ev.reference_name.as_str()),
                _ => None,
            })
            .collect();
        working_set
            .list()
            .iter()
            .filter(|d| !working_set.is_result(&d.reference_name))
            .filter(|d| !shared_names.contains(&d.reference_name.as_str()))
            .map(|d| self.source_ref_for(d))
            .collect()
    }

    /// Build the transcript-row turn for a live timeline turn (the outcome's
    /// Materialized branch drops promotions; the promotion chain goes to the
    /// recipe `turns` separately).
    fn turn_from_record(record: &crate::model::TurnRecord, audit: &super::TurnAudit) -> RecipeTurn {
        let outcome = match &record.outcome {
            crate::model::TurnOutcome::Materialized {
                viz: _,
                body,
                assumption,
                ..
            } => RecipeOutcome::Materialized {
                promotions: Vec::new(),
                body: body.clone(),
                assumption: assumption.clone(),
            },
            crate::model::TurnOutcome::Textual {
                text_kind,
                body,
                assumption,
            } => RecipeOutcome::Textual {
                text_kind: *text_kind,
                body: body.clone(),
                assumption: assumption.clone(),
            },
            crate::model::TurnOutcome::Failed(failure) => RecipeOutcome::Failed(failure.clone()),
            crate::model::TurnOutcome::Cancelled(reason) => RecipeOutcome::Cancelled(*reason),
        };
        let mut turn = RecipeTurn::with_audit(
            record.question.clone(),
            outcome,
            audit.trace().to_vec(),
            audit.provenance().clone(),
            TurnTimestamps {
                asked_at: record.asked_at,
                settled_at: record.settled_at,
            },
        );
        turn.invocations = record.invocations.clone();
        turn.artifacts = record.artifacts.clone();
        turn.usage = audit.usage().cloned();
        turn.occupancy = audit.occupancy();
        turn
    }

    /// Project one live turn's promotion chain from the current working set
    /// (ADR-0084): every promotion whose result_N still has a descriptor is
    /// recorded with its current display label + stale anchor; a promotion
    /// whose result is gone (GC'd / removed) is dropped.
    fn promotions_from_record(
        record: &crate::model::TurnRecord,
        working_set: &WorkingSet,
    ) -> Vec<RecipePromotion> {
        let crate::model::TurnOutcome::Materialized { promotions, .. } = &record.outcome else {
            return Vec::new();
        };
        promotions
            .iter()
            .filter_map(|p| {
                let descriptor = working_set.get(&p.dataset.reference_name)?;
                Some(RecipePromotion {
                    reference_name: p.dataset.reference_name.clone(),
                    display_name: descriptor.display_name.clone(),
                    sql: p.sql.clone(),
                    stale: descriptor.stale.clone(),
                })
            })
            .collect()
    }

    // --- Write loop --------------------------------------------------------

    /// Write the recipe + transcript at the bound path (ADR-0163 D4 commit
    /// protocol). Terminal events append transcript rows first, then atomically
    /// rewrite `recipe.json`; header-only writes (unchanged timeline) rewrite
    /// `recipe.json` only. Lazily upgrades a v7 session's layout on first write.
    fn persist(
        &mut self,
        working_set: &WorkingSet,
        timeline: &[TimelineEntry],
        config: &super::SessionRuntimeFacts,
    ) -> Result<(), SaveError> {
        let Some(path) = self.recipe_path.clone() else {
            return Ok(());
        };
        let projection = self.project(working_set, timeline, config, unix_ms_now());
        let transcript_path = transcript_path_for(&path);

        // Transcript external-change guard: before any append, the on-disk
        // file must still match the committed cursor. Appending onto a file
        // that was deleted / truncated / replaced / externally appended to
        // while the session was open would land committed rows at wrong
        // offsets and brick the next open (read_transcript's line-number
        // check) -- the full-layout rewrite from the in-memory mirror is the
        // self-heal the single-file flow had for the same trigger.
        let transcript_damaged = !projection.new_lines.is_empty()
            && !transcript_matches_cursor(&transcript_path, self.committed_bytes, self.tail_dirty);

        if self.needs_full_write || self.legacy_layout || transcript_damaged {
            // Full-layout path: fresh bind / save-as-new / keep-mine, the v7
            // lazy upgrade, or the transcript-damage self-heal above.
            // Transcript lands atomically first (temp + rename), then the
            // recipe -- a crash between the two leaves the prior recipe
            // intact and an orphan transcript overwritten on the next
            // upgrade.
            let mut lines: Vec<TranscriptLine> = self.transcript.clone();
            lines.extend(projection.new_lines.iter().cloned());
            let written_len =
                write_transcript_atomic(&transcript_path, &lines).map_err(SaveError::Io)?;
            save_atomic(&path, &projection.recipe)?;
            self.commit_state(projection, lines, written_len);
            return Ok(());
        }

        // Incremental terminal/header path.
        let appended_bytes = if projection.new_lines.is_empty() {
            // Header-only write: recipe.json only -- never touches the
            // transcript. Any uncommitted tail stays ignored by readers until
            // the next append truncates it (ADR-0163 D4).
            0
        } else {
            if self.tail_dirty {
                truncate_transcript(&transcript_path, self.committed_bytes)
                    .map_err(SaveError::Io)?;
                self.tail_dirty = false;
            }
            match append_transcript_lines(&transcript_path, &projection.new_lines) {
                Ok(n) => n,
                Err(e) => {
                    // A failed/partial append may have left bytes past the
                    // committed boundary; mark dirty so the next append
                    // truncates back to committed_bytes first.
                    self.tail_dirty = true;
                    return Err(SaveError::Io(e));
                }
            }
        };
        if let Err(e) = save_atomic(&path, &projection.recipe) {
            if appended_bytes > 0 {
                // The appended rows are now an uncommitted tail past the old
                // recipe's last_seq; the next append truncates them.
                self.tail_dirty = true;
            }
            return Err(e);
        }
        if appended_bytes > 0 {
            self.committed_bytes += appended_bytes;
            self.transcript.extend(projection.new_lines.iter().cloned());
        }
        self.last_seq = projection.recipe.last_seq;
        self.timeline_seq_map = projection.seqs;
        Ok(())
    }

    /// Commit the in-memory transcript state after a full-layout write
    /// succeeded (both files on disk).
    fn commit_state(
        &mut self,
        projection: Projection,
        lines: Vec<TranscriptLine>,
        written_len: u64,
    ) {
        self.transcript = lines;
        self.last_seq = projection.recipe.last_seq;
        self.timeline_seq_map = projection.seqs;
        self.committed_bytes = written_len;
        self.tail_dirty = false;
        self.legacy_layout = false;
        self.needs_full_write = false;
    }

    /// Compute the post-write baseline hash for a path (ADR-0035 Decision 3).
    /// Returns `None` on a read failure -- the caller should keep the prior
    /// baseline in that case (at worst a false conflict on the next write,
    /// resolved by the user -- never a silent clobber).
    fn compute_baseline(path: &Path) -> Option<String> {
        hash_file(path).ok().flatten()
    }

    /// Fire [`Self::persist`] after a terminal event, capturing a failure
    /// instead of propagating (ADR-0035 honest signal). Runs the external-
    /// change hash check before writing; suspends the auto-write and stashes
    /// a [`PendingConflict`] when the on-disk file diverged.
    pub(super) fn save_if_bound(
        &mut self,
        working_set: &WorkingSet,
        timeline: &[TimelineEntry],
        config: &super::SessionRuntimeFacts,
    ) {
        let Some(path) = self.recipe_path.clone() else {
            return; // unbound -- in-memory-only session, nothing to persist.
        };
        // While a conflict is pending, the auto-write is SUSPENDED.
        if self.pending_conflict.is_some() {
            return;
        }
        // External-change check (ADR-0035 Decision 3, issue #50).
        if let Some(baseline) = self.last_written_hash.clone() {
            match hash_file(&path) {
                Ok(Some(current)) if current != baseline => {
                    self.pending_conflict = Some(PendingConflict {
                        path: path.clone(),
                        expected_hash: baseline,
                        found_hash: current,
                    });
                    log::warn!(
                        target: "toptopduck::session",
                        "检测到 recipe.json 外部变更，挂起自动写盘：{}",
                        path.display()
                    );
                    return;
                }
                Ok(_) => {} // Match (or file missing) -> proceed.
                Err(e) => {
                    // Fail-safe (ADR-0035 Decision 3): a hash read failure
                    // might hide an external edit we cannot see (Windows
                    // share lock, AV scan, permission flip). Suspend the
                    // write and surface a conflict so the user decides.
                    self.pending_conflict = Some(PendingConflict {
                        path: path.clone(),
                        expected_hash: baseline,
                        found_hash: format!("<read failed: {e}>"),
                    });
                    log::warn!(
                        target: "toptopduck::session",
                        "外部变更检测读 recipe.json 失败，保守挂起自动写盘：{}",
                        path.display()
                    );
                    return;
                }
            }
        }
        if let Err(e) = self.persist(working_set, timeline, config) {
            log::error!(target: "toptopduck::session", "自动保存 recipe.json 失败：{e}");
            self.persist_error = Some(e);
            return;
        }
        // Successful write -- refresh the baseline.
        if let Some(h) = Self::compute_baseline(&path) {
            self.last_written_hash = Some(h);
        }
    }

    // --- Bind / adopt / release (single-writer gate) -----------------------

    /// Bind to a `recipe.json` path (ADR-0034/0035 Decision 3). Canonicalizes the
    /// path, acquires the single-writer registry key (releasing the old one if
    /// re-binding to a different path), sets the path + name, and performs the
    /// first full-layout write + baseline seed.
    ///
    /// On persist failure: the binding still takes effect (in-memory state is
    /// correct; the next turn's `save_if_bound` retries the full write).
    /// `last_written_hash` is LEFT AS NONE on purpose.
    pub(super) fn bind(
        &mut self,
        path: PathBuf,
        session_name: String,
        working_set: &WorkingSet,
        timeline: &[TimelineEntry],
        config: &super::SessionRuntimeFacts,
    ) -> Result<(), SaveError> {
        let canonical = canonicalize_recipe(&path).map_err(|e| SaveError::Io(e.to_string()))?;
        // Single-writer gate: re-binding the SAME canonical path is an update;
        // any other path goes through try_acquire.
        if self.recipe_canonical.as_deref() != Some(canonical.as_path()) {
            if !try_acquire(&canonical) {
                return Err(SaveError::AlreadyOpen(canonical));
            }
            if let Some(old) = self.recipe_canonical.take() {
                release(&old);
            }
        }
        self.recipe_canonical = Some(canonical);
        self.recipe_path = Some(path);
        self.session_name = Some(session_name);
        self.needs_full_write = true;
        let result = self.persist(working_set, timeline, config);
        if result.is_ok() {
            if let Some(h) = self.recipe_path.as_deref().and_then(Self::compute_baseline) {
                self.last_written_hash = Some(h);
            }
            self.pending_conflict = None;
        }
        result
    }

    /// Adopt a resumed `recipe.json` binding (ADR-0035 resume path). The
    /// single-writer key is acquired externally by `open_recipe`'s
    /// `OpenRecipeGuard`; this method records the canonical path for later
    /// release, the session name, and the external-change baseline. The
    /// transcript commit state follows via [`Self::adopt_transcript_state`]
    /// once resume finishes using the loaded rows.
    pub(super) fn adopt_resumed(
        &mut self,
        path: PathBuf,
        canonical: PathBuf,
        session_name: String,
        baseline_hash: Option<String>,
    ) {
        self.recipe_path = Some(path);
        self.recipe_canonical = Some(canonical);
        self.session_name = Some(session_name);
        self.last_written_hash = baseline_hash;
        self.timeline_seq_map = Vec::new();
    }

    /// Adopt the loaded transcript rows + commit-boundary state after resume
    /// rebuilt the timeline from the joined transcript/recipe pair (ADR-0163).
    pub(super) fn adopt_transcript_state(
        &mut self,
        transcript: Vec<TranscriptLine>,
        last_seq: u64,
        legacy_layout: bool,
        committed_bytes: u64,
        has_uncommitted_tail: bool,
    ) {
        self.transcript = transcript;
        self.last_seq = last_seq;
        self.committed_bytes = committed_bytes;
        self.tail_dirty = has_uncommitted_tail;
        self.legacy_layout = legacy_layout;
        self.needs_full_write = false;
    }

    /// Record the committed timeline prefix -> transcript seq map after
    /// resume rebuilt the timeline from the joined transcript/recipe pair.
    pub(super) fn adopt_timeline_seq_map(&mut self, seqs: Vec<Option<u64>>) {
        self.timeline_seq_map = seqs;
    }

    /// Release the single-writer registry key, if held (ADR-0035 Decision 3).
    /// Idempotent -- calling when unbound is a no-op.
    pub(super) fn release_key(&mut self) {
        if let Some(canonical) = self.recipe_canonical.take() {
            release(&canonical);
        }
    }

    // --- Conflict resolution ----------------------------------------------

    /// Resolve a pending conflict with "Keep Mine" (ADR-0035 Decision 3):
    /// force-write the in-memory recipe + transcript, overwriting the
    /// externally-edited file. Refreshes the baseline hash and clears the
    /// pending conflict. Full-layout write (atomic transcript first, then
    /// recipe) so an externally edited/legacy file cannot leave a stale
    /// transcript beside our recipe.
    pub(super) fn conflict_keep_mine(
        &mut self,
        working_set: &WorkingSet,
        timeline: &[TimelineEntry],
        config: &super::SessionRuntimeFacts,
    ) -> Result<(), SaveError> {
        // Ungated by design: the ADR-0035 bypass hazard lives at the IPC
        // boundary, so the `conflict_keep_mine` COMMAND gates on the pending
        // slot instead (issue #1715 review).
        let path = self.recipe_path.clone().ok_or_else(|| {
            SaveError::Io("no recipe.json path bound; cannot resolve conflict".into())
        })?;
        self.needs_full_write = true;
        self.persist(working_set, timeline, config)?;
        if let Some(h) = Self::compute_baseline(&path) {
            self.last_written_hash = Some(h);
        }
        self.pending_conflict = None;
        Ok(())
    }

    /// Resolve a pending conflict with "Save As New" (ADR-0035 Decision 3):
    /// write to a NEW path, re-bind, release the old key. The new path must
    /// not be held by another session.
    pub(super) fn conflict_save_as_new(
        &mut self,
        new_path: PathBuf,
        working_set: &WorkingSet,
        timeline: &[TimelineEntry],
        config: &super::SessionRuntimeFacts,
    ) -> Result<(), SaveError> {
        let canonical = canonicalize_recipe(&new_path).map_err(|e| SaveError::Io(e.to_string()))?;
        if self.recipe_canonical.as_deref() == Some(canonical.as_path()) {
            return Err(SaveError::AlreadyOpen(canonical));
        }
        if !try_acquire(&canonical) {
            return Err(SaveError::AlreadyOpen(canonical));
        }
        let projection = self.project(working_set, timeline, config, unix_ms_now());
        let mut lines: Vec<TranscriptLine> = self.transcript.clone();
        lines.extend(projection.new_lines.iter().cloned());
        let transcript_path = transcript_path_for(&new_path);
        let written_len = match write_transcript_atomic(&transcript_path, &lines) {
            Ok(n) => n,
            Err(e) => {
                release(&canonical);
                return Err(SaveError::Io(e));
            }
        };
        if let Err(e) = save_atomic(&new_path, &projection.recipe) {
            // Release the just-acquired key so a retry / another session can
            // target the same path; the conflict stays pending.
            release(&canonical);
            return Err(e);
        }
        if let Some(old) = self.recipe_canonical.take() {
            release(&old);
        }
        self.recipe_canonical = Some(canonical);
        self.last_written_hash = Self::compute_baseline(&new_path);
        self.recipe_path = Some(new_path);
        self.commit_state(projection, lines, written_len);
        self.pending_conflict = None;
        Ok(())
    }

    // --- Error / conflict accessors ---------------------------------------

    /// Take (read + clear) the most recent per-turn persistence failure.
    pub(super) fn take_persist_error(&mut self) -> Option<SaveError> {
        self.persist_error.take()
    }

    /// Take (read + clear) the pending external-change conflict.
    pub(super) fn take_pending_conflict(&mut self) -> Option<PendingConflict> {
        self.pending_conflict.take()
    }

    /// NON-consuming snapshot of the pending external-change conflict
    /// (issue #1715): the frontend's poll channel. Unlike
    /// [`Self::take_pending_conflict`] this keeps the poll idempotent.
    pub(super) fn peek_pending_conflict(&self) -> Option<PendingConflict> {
        self.pending_conflict.clone()
    }

    /// NON-consuming snapshot of the persist outcome, for callers that need
    /// an immediate verdict right after their own `save_if_bound` call (the
    /// ADR-0095 set command, issue #529): `Err` carries the typed write
    /// failure, `Ok` with `true` means a write landed, `Ok` with `false`
    /// means the write was SUSPENDED on a pending conflict.
    pub(super) fn persist_outcome(&self) -> Result<bool, SaveError> {
        if let Some(e) = self.persist_error.as_ref() {
            return Err(e.clone());
        }
        if self.pending_conflict.is_some() {
            return Ok(false);
        }
        Ok(true)
    }
}

impl Default for RecipePersister {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        CancelledReason, DatasetDescriptor, SourceKind, SourceLifecycleEvent, SourceLifecycleKind,
        TextKind, TurnOutcome, TurnRecord,
    };
    use crate::persistence::recipe::{
        RecipeOutcome, RecipeTraceEntry, RecipeTraceRound, RuntimeKind,
        TurnProvenance as PersistedTurnProvenance,
    };
    use crate::persistence::transcript::{TranscriptEntry, TranscriptLine};
    use crate::persistence::RECIPE_FORMAT_VERSION;
    // TurnAudit is pub(super) in session/mod.rs -- reachable from this child.
    use super::super::TurnAudit;

    /// Project the uncommitted transcript rows for a timeline (the persisted
    /// Turn/Source rows the write path would append).
    fn projected_lines(
        persister: &RecipePersister,
        ws: &WorkingSet,
        timeline: &[TimelineEntry],
    ) -> Vec<TranscriptLine> {
        persister
            .project(
                ws,
                timeline,
                &crate::session::SessionRuntimeFacts::default(),
                None,
            )
            .new_lines
    }

    fn turn_of(line: &TranscriptLine) -> &RecipeTurn {
        match &line.entry {
            TranscriptEntry::Turn(t) => t,
            other => panic!("expected Turn row, got {other:?}"),
        }
    }

    /// Minimal source descriptor for projection tests: name + path, empty
    /// columns / sample, no rectify, no stale.
    fn test_source(reference_name: &str, source_path: &str) -> DatasetDescriptor {
        DatasetDescriptor {
            reference_name: reference_name.into(),
            display_name: reference_name.into(),
            source_path: source_path.into(),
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

    /// A Turn timeline entry with the given question + outcome + an empty
    /// audit (BuiltIn runtime, no skills, no trace).
    fn turn_entry(question: &str, outcome: TurnOutcome) -> TimelineEntry {
        TimelineEntry::Turn {
            record: TurnRecord {
                question: question.into(),
                outcome,
                trace: Vec::new(),
                provenance: Default::default(),
                asked_at: None,
                settled_at: None,
                invocations: Vec::new(),
                artifacts: Vec::new(),
                usage: None,
                occupancy: None,
            },
            audit: TurnAudit::test_new(
                Vec::new(),
                PersistedTurnProvenance {
                    runtime: Some(RuntimeKind::BuiltIn),
                    adapter_id: None,
                    adapter_display_name: None,
                    skills: Vec::new(),
                },
            ),
            preserved: None,
        }
    }

    /// A Source lifecycle event timeline entry.
    fn source_event(reference_name: &str) -> TimelineEntry {
        TimelineEntry::Source(SourceLifecycleEvent {
            kind: SourceLifecycleKind::Added,
            reference_name: reference_name.into(),
            display_name: reference_name.into(),
            source: None,
        })
    }

    // --- Projection: empty persister --------------------------------------

    #[test]
    fn build_recipe_for_unbound_persister_is_empty() {
        let persister = RecipePersister::new();
        let ws = WorkingSet::default();
        let recipe =
            persister.build_recipe(&ws, &[], &crate::session::SessionRuntimeFacts::default());
        assert_eq!(recipe.format_version(), RECIPE_FORMAT_VERSION);
        assert!(recipe.sources.is_empty());
        assert!(recipe.turns.is_empty());
        assert_eq!(recipe.last_seq, 0);
        assert!(recipe.session_name.is_empty());
    }

    #[test]
    fn build_recipe_carries_session_name() {
        let mut persister = RecipePersister::new();
        persister.set_session_name("my session".into());
        let ws = WorkingSet::default();
        let recipe =
            persister.build_recipe(&ws, &[], &crate::session::SessionRuntimeFacts::default());
        assert_eq!(recipe.session_name, "my session");
    }

    // --- Projection: source filtering + path resolution -------------------

    #[test]
    fn build_recipe_projects_sources_and_filters_results() {
        let mut ws = WorkingSet::default();
        ws.register(test_source("people", "/data/people.csv"));
        ws.register_result(test_source("result_1", "/tmp/result_1")); // a result, filtered out

        let persister = RecipePersister::new();
        let recipe =
            persister.build_recipe(&ws, &[], &crate::session::SessionRuntimeFacts::default());
        assert_eq!(recipe.sources.len(), 1, "result_N is filtered out");
        assert_eq!(recipe.sources[0].reference_name, "people");
    }

    #[test]
    fn build_recipe_records_relative_path_for_in_subtree_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let duck = dir.path().join("recipe.json");
        let csv = dir.path().join("data.csv");

        let mut ws = WorkingSet::default();
        ws.register(test_source("people", csv.to_str().unwrap()));

        let mut persister = RecipePersister::new();
        persister.recipe_path = Some(duck);

        let recipe =
            persister.build_recipe(&ws, &[], &crate::session::SessionRuntimeFacts::default());
        let src = &recipe.sources[0];
        assert_eq!(
            src.relative_path.as_deref(),
            Some("data.csv"),
            "in-subtree source carries a relative path"
        );
        assert!(
            std::path::Path::new(&src.source_path).is_absolute(),
            "absolute path is always present"
        );
    }

    #[test]
    fn build_recipe_omits_relative_path_for_out_of_subtree_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let duck = dir.path().join("recipe.json");
        // A source in a DIFFERENT tempdir (outside the recipe.json subtree).
        let other_dir = tempfile::tempdir().expect("other tempdir");
        let csv = other_dir.path().join("outside.csv");

        let mut ws = WorkingSet::default();
        ws.register(test_source("people", csv.to_str().unwrap()));

        let mut persister = RecipePersister::new();
        persister.recipe_path = Some(duck);

        let recipe =
            persister.build_recipe(&ws, &[], &crate::session::SessionRuntimeFacts::default());
        assert!(
            recipe.sources[0].relative_path.is_none(),
            "out-of-subtree source has no relative path"
        );
    }

    // --- Projection: timeline (turns, sources, skills) --------------------

    #[test]
    fn build_recipe_projects_textual_turn() {
        let ws = WorkingSet::default();
        let timeline = vec![turn_entry(
            "hello",
            TurnOutcome::Textual {
                text_kind: TextKind::Agent,
                body: "hi there".into(),
                assumption: None,
            },
        )];

        let persister = RecipePersister::new();
        let recipe = persister.build_recipe(
            &ws,
            &timeline,
            &crate::session::SessionRuntimeFacts::default(),
        );
        assert!(
            recipe.turns.is_empty(),
            "Textual turn records no promotion chain"
        );
        assert_eq!(recipe.last_seq, 1, "committed boundary counts the new turn");
        let lines = projected_lines(&persister, &ws, &timeline);
        assert_eq!(lines.len(), 1);
        let t = turn_of(&lines[0]);
        assert_eq!(lines[0].seq, 1);
        assert_eq!(t.question, "hello");
        assert!(matches!(t.outcome, RecipeOutcome::Textual { .. }));
        assert_eq!(
            t.provenance.runtime,
            Some(RuntimeKind::BuiltIn),
            "audit provenance round-trips"
        );
    }

    /// Issue #883: the live-to-recipe mapping carries the cancel reason -- a
    /// silent drop here would permanently degrade every persisted watchdog
    /// kill to a manual cancel, contradicting the version-history note's
    /// "a resumed watchdog kill still presents the timeout" (the serde
    /// round-trip pin tests the codec, not this mapping).
    #[test]
    fn build_recipe_projects_cancelled_reason() {
        let ws = WorkingSet::default();
        let timeline = vec![turn_entry(
            "stalled",
            TurnOutcome::Cancelled(Some(CancelledReason::NoProgress)),
        )];

        let persister = RecipePersister::new();
        let lines = projected_lines(&persister, &ws, &timeline);
        assert_eq!(lines.len(), 1);
        let t = turn_of(&lines[0]);
        assert_eq!(
            t.outcome,
            RecipeOutcome::Cancelled(Some(CancelledReason::NoProgress)),
            "the watchdog kill's reason survives persistence"
        );
    }

    #[test]
    fn build_recipe_projects_source_lifecycle_event() {
        let ws = WorkingSet::default();
        let timeline = vec![source_event("people")];

        let persister = RecipePersister::new();
        let recipe = persister.build_recipe(
            &ws,
            &timeline,
            &crate::session::SessionRuntimeFacts::default(),
        );
        assert!(recipe.turns.is_empty());
        assert_eq!(recipe.last_seq, 1);
        let lines = projected_lines(&persister, &ws, &timeline);
        assert_eq!(lines.len(), 1);
        assert!(matches!(
            &lines[0].entry,
            TranscriptEntry::Source(ev) if ev.reference_name == "people"
        ));
    }

    #[test]
    fn build_recipe_harvests_trace_and_provenance_from_audit() {
        // A turn whose audit carries a non-empty trace + External provenance.
        let trace = vec![RecipeTraceRound {
            thinking: None,
            text: None,
            calls: vec![RecipeTraceEntry {
                summary_detail: None,
                name: "explore".into(),
                operation_kind: crate::approval::OperationKind::Read,
                summary: "SELECT 1".into(),
                success: true,
                result_excerpt: String::new(),
                failure_detail: None,
                lines_added: None,
                lines_removed: None,
                replacements: None,
                sub_rounds: None,
            }],
        }];
        let provenance = PersistedTurnProvenance {
            runtime: Some(RuntimeKind::External),
            adapter_id: Some("gemini-cli".into()),
            adapter_display_name: None,
            skills: vec![],
        };

        let timeline = vec![TimelineEntry::Turn {
            record: TurnRecord {
                question: "q".into(),
                outcome: TurnOutcome::Textual {
                    text_kind: TextKind::Agent,
                    body: "a".into(),
                    assumption: None,
                },
                trace: Vec::new(),
                provenance: Default::default(),
                asked_at: None,
                settled_at: None,
                invocations: Vec::new(),
                artifacts: Vec::new(),
                usage: None,
                occupancy: None,
            },
            audit: TurnAudit::test_new(trace.clone(), provenance.clone()),
            preserved: None,
        }];

        let persister = RecipePersister::new();
        let lines = projected_lines(&persister, &WorkingSet::default(), &timeline);
        assert_eq!(lines.len(), 1);
        let t = turn_of(&lines[0]);
        assert_eq!(t.trace, trace, "trace round-trips from audit");
        assert_eq!(
            t.provenance, provenance,
            "provenance round-trips from audit (External preserved)"
        );
    }

    #[test]
    fn build_recipe_carries_the_materialized_terminal_text_body() {
        // #847: the turn's prose answer rides the persisted outcome's `body`
        // -- a resumed conversation restores it verbatim from there, so the
        // projection must carry it through.
        let mut ws = WorkingSet::default();
        ws.register_result(test_source("result_1", "/tmp/r1"));

        let timeline = vec![TimelineEntry::Turn {
            record: TurnRecord {
                question: "q1".into(),
                outcome: TurnOutcome::Materialized {
                    promotions: vec![crate::model::Promotion {
                        dataset: test_source("result_1", "/tmp/r1"),
                        sql: "SELECT 1".into(),
                    }],
                    viz: None,
                    body: Some("## 报告\n\n统计完成。".into()),
                    assumption: None,
                },
                trace: Vec::new(),
                provenance: Default::default(),
                asked_at: None,
                settled_at: None,
                invocations: Vec::new(),
                artifacts: Vec::new(),
                usage: None,
                occupancy: None,
            },
            audit: TurnAudit::test_new(Vec::new(), Default::default()),
            preserved: None,
        }];

        let persister = RecipePersister::new();
        let recipe = persister.build_recipe(
            &ws,
            &timeline,
            &crate::session::SessionRuntimeFacts::default(),
        );
        assert_eq!(recipe.turns.len(), 1, "the promotion chain lands in turns");
        assert_eq!(recipe.turns[0].turn_seq, 1);
        assert_eq!(recipe.turns[0].promotions[0].reference_name, "result_1");
        let lines = projected_lines(&persister, &ws, &timeline);
        let t = turn_of(&lines[0]);
        match &t.outcome {
            RecipeOutcome::Materialized {
                body, promotions, ..
            } => {
                assert_eq!(body.as_deref(), Some("## 报告\n\n统计完成。"));
                assert!(
                    promotions.is_empty(),
                    "transcript turn strips promotions: {promotions:?}"
                );
            }
            other => panic!("expected Materialized, got {other:?}"),
        }
    }

    #[test]
    fn build_recipe_writes_a_replay_degraded_turn_back_verbatim() {
        // Replay preservation: a Failed timeline entry carrying its original
        // Materialized recipe entry projects BACK as that recorded entry --
        // the working set holds no descriptor for the broken result (replay
        // never re-materialized it), so the normal projection would drop the
        // turn entirely and destroy the recorded history.
        use crate::persistence::recipe::{RecipeOutcome, RecipePromotion, RecipeTurn};

        let original = RecipeTurn::without_audit(
            "q_break".to_string(),
            RecipeOutcome::Materialized {
                promotions: vec![RecipePromotion {
                    reference_name: "result_2".into(),
                    display_name: "result_2".into(),
                    sql: "SELECT * FROM read_csv_auto('dead')".into(),
                    stale: None,
                }],
                body: Some("the answer that shipped".into()),
                assumption: None,
            },
        );

        // The working set holds nothing for result_2 (the replay broke), and
        // the timeline renders the honest Failed degrade.
        let ws = WorkingSet::default();
        let timeline = vec![TimelineEntry::Turn {
            record: TurnRecord {
                question: "q_break".into(),
                outcome: TurnOutcome::Failed(crate::model::TurnFailure::Execute {
                    detail: "replay broke".into(),
                }),
                trace: Vec::new(),
                provenance: Default::default(),
                asked_at: None,
                settled_at: None,
                invocations: Vec::new(),
                artifacts: Vec::new(),
                usage: None,
                occupancy: None,
            },
            audit: TurnAudit::test_new(Vec::new(), Default::default()),
            preserved: Some(Box::new(original.clone())),
        }];

        let persister = RecipePersister::new();
        let recipe = persister.build_recipe(
            &ws,
            &timeline,
            &crate::session::SessionRuntimeFacts::default(),
        );
        assert_eq!(recipe.turns.len(), 1);
        assert_eq!(recipe.turns[0].turn_seq, 1);
        assert_eq!(
            recipe.turns[0].promotions[0].reference_name, "result_2",
            "the recorded promotion chain survives verbatim"
        );
        let lines = projected_lines(&persister, &ws, &timeline);
        assert_eq!(lines.len(), 1);
        let t = turn_of(&lines[0]);
        assert_eq!(t.question, "q_break");
        assert!(
            matches!(t.outcome, RecipeOutcome::Materialized { .. }),
            "the recorded outcome shape survives: {:?}",
            t.outcome
        );
    }

    #[test]
    fn build_recipe_writes_the_degraded_tail_back_verbatim() {
        // ADR-0035 Decision 2 (recurrence calibration): EVERY turn degraded
        // by the replay -- the break turn and each never-attempted turn
        // after it -- carries its original entry and projects back
        // verbatim. The recorded tail is never dropped by a persist, so a
        // persistent break cause cannot shred the turns each intervening
        // session added.
        use crate::persistence::recipe::{RecipeOutcome, RecipePromotion, RecipeTurn};

        let original_turn = |q: &str, name: &str| {
            RecipeTurn::without_audit(
                q.to_string(),
                RecipeOutcome::Materialized {
                    promotions: vec![RecipePromotion {
                        reference_name: name.into(),
                        display_name: name.into(),
                        sql: format!("SELECT 1 AS {name}"),
                        stale: None,
                    }],
                    body: None,
                    assumption: None,
                },
            )
        };
        let degraded = |q: &str, name: &str, detail: &str| TimelineEntry::Turn {
            record: TurnRecord {
                question: q.into(),
                outcome: TurnOutcome::Failed(crate::model::TurnFailure::Execute {
                    detail: detail.into(),
                }),
                trace: Vec::new(),
                provenance: Default::default(),
                asked_at: None,
                settled_at: None,
                invocations: Vec::new(),
                artifacts: Vec::new(),
                usage: None,
                occupancy: None,
            },
            audit: TurnAudit::test_new(Vec::new(), Default::default()),
            preserved: Some(Box::new(original_turn(q, name))),
        };

        let timeline = vec![
            degraded("q_break", "result_2", "replay broke at result_2"),
            degraded(
                "q_tail",
                "result_3",
                "not attempted: replay stopped earlier",
            ),
        ];

        let persister = RecipePersister::new();
        let recipe = persister.build_recipe(
            &WorkingSet::default(),
            &timeline,
            &crate::session::SessionRuntimeFacts::default(),
        );
        assert_eq!(recipe.turns.len(), 2, "the degraded tail is never dropped");
        for (i, name) in ["result_2", "result_3"].iter().enumerate() {
            assert_eq!(recipe.turns[i].turn_seq, i as u64 + 1);
            assert_eq!(&recipe.turns[i].promotions[0].reference_name, name);
        }
        let lines = projected_lines(&persister, &WorkingSet::default(), &timeline);
        assert_eq!(lines.len(), 2);
        for (line, q) in lines.iter().zip(["q_break", "q_tail"]) {
            let t = turn_of(line);
            assert_eq!(t.question, q);
            assert!(matches!(t.outcome, RecipeOutcome::Materialized { .. }));
        }
    }

    #[test]
    fn build_recipe_drops_materialized_turn_with_no_surviving_promotions() {
        // A Materialized turn whose result_1 is NOT in the working set (GC'd)
        // -> the turn is dropped (ADR-0041 GC exception).
        let ws = WorkingSet::default();
        // No result_1 registered -> promotion will be filtered -> turn dropped.

        let timeline = vec![TimelineEntry::Turn {
            record: TurnRecord {
                question: "q1".into(),
                outcome: TurnOutcome::Materialized {
                    promotions: vec![crate::model::Promotion {
                        dataset: test_source("result_1", "/tmp/r1"),
                        sql: "SELECT 1".into(),
                    }],
                    viz: None,
                    body: None,
                    assumption: None,
                },
                trace: Vec::new(),
                provenance: Default::default(),
                asked_at: None,
                settled_at: None,
                invocations: Vec::new(),
                artifacts: Vec::new(),
                usage: None,
                occupancy: None,
            },
            audit: TurnAudit::test_new(Vec::new(), Default::default()),
            preserved: None,
        }];

        let persister = RecipePersister::new();
        let recipe = persister.build_recipe(
            &ws,
            &timeline,
            &crate::session::SessionRuntimeFacts::default(),
        );
        assert!(
            recipe.turns.is_empty(),
            "turn with no surviving promotions records no chain"
        );
        // The transcript log still records the terminal event row.
        let lines = projected_lines(&persister, &ws, &timeline);
        assert_eq!(lines.len(), 1);
        assert_eq!(turn_of(&lines[0]).question, "q1");
    }

    // --- Write loop --------------------------------------------------------

    #[test]
    fn save_if_bound_is_noop_when_unbound() {
        let mut persister = RecipePersister::new();
        let ws = WorkingSet::default();
        persister.save_if_bound(&ws, &[], &crate::session::SessionRuntimeFacts::default());
        // No error, no conflict, no state change.
        assert!(persister.take_persist_error().is_none());
        assert!(persister.take_pending_conflict().is_none());
    }

    #[test]
    fn bind_writes_recipe_and_seeds_baseline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("test.json");

        let mut persister = RecipePersister::new();
        let ws = WorkingSet::default();
        persister
            .bind(
                path.clone(),
                "test session".into(),
                &ws,
                &[],
                &crate::session::SessionRuntimeFacts::default(),
            )
            .expect("bind");

        assert_eq!(persister.recipe_path(), Some(path.as_path()));
        assert!(persister.last_written_hash.is_some(), "baseline seeded");
        assert!(path.exists(), "file written");

        let recipe = crate::persistence::read_recipe(&path).expect("read back");
        assert_eq!(recipe.session_name, "test session");
    }

    #[test]
    fn save_if_bound_after_bind_writes_updated_recipe() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("test.json");

        let mut persister = RecipePersister::new();
        let ws = WorkingSet::default();
        persister
            .bind(
                path.clone(),
                "initial".into(),
                &ws,
                &[],
                &crate::session::SessionRuntimeFacts::default(),
            )
            .expect("bind");

        // Change the name and save again.
        persister.set_session_name("updated".into());
        persister.save_if_bound(&ws, &[], &crate::session::SessionRuntimeFacts::default());

        let recipe = crate::persistence::read_recipe(&path).expect("read back");
        assert_eq!(recipe.session_name, "updated");
    }

    #[test]
    fn save_if_bound_detects_external_edit_and_stashes_conflict() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("test.json");

        let mut persister = RecipePersister::new();
        let ws = WorkingSet::default();
        persister
            .bind(
                path.clone(),
                "mine".into(),
                &ws,
                &[],
                &crate::session::SessionRuntimeFacts::default(),
            )
            .expect("bind");

        // Simulate an external edit: overwrite the file AFTER bind seeded the
        // baseline.
        std::fs::write(&path, r#"{"externally":"edited"}"#).expect("external write");

        persister.set_session_name("new content".into());
        persister.save_if_bound(&ws, &[], &crate::session::SessionRuntimeFacts::default());

        let conflict = persister.take_pending_conflict().expect("conflict stashed");
        assert_eq!(conflict.path, path);
        assert!(
            conflict.expected_hash != conflict.found_hash,
            "hashes differ"
        );
    }

    #[test]
    fn conflict_keep_mine_overwrites_and_clears_conflict() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("test.json");

        let mut persister = RecipePersister::new();
        let ws = WorkingSet::default();
        persister
            .bind(
                path.clone(),
                "mine".into(),
                &ws,
                &[],
                &crate::session::SessionRuntimeFacts::default(),
            )
            .expect("bind");

        // External edit -> conflict.
        std::fs::write(&path, r#"{"externally":"edited"}"#).expect("external write");
        persister.save_if_bound(&ws, &[], &crate::session::SessionRuntimeFacts::default());
        assert!(persister.take_pending_conflict().is_some());

        // Simulate re-detection (save_if_bound sets conflict again).
        std::fs::write(&path, r#"{"another":"edit"}"#).expect("external write 2");
        persister.save_if_bound(&ws, &[], &crate::session::SessionRuntimeFacts::default());

        // Keep mine -> overwrites the external edit.
        persister
            .conflict_keep_mine(&ws, &[], &crate::session::SessionRuntimeFacts::default())
            .expect("keep mine succeeds");

        assert!(
            persister.take_pending_conflict().is_none(),
            "conflict cleared"
        );
        let recipe = crate::persistence::read_recipe(&path).expect("read back");
        assert_eq!(recipe.session_name, "mine");
    }

    #[test]
    fn conflict_keep_mine_without_pending_writes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("test.json");

        let mut persister = RecipePersister::new();
        let ws = WorkingSet::default();
        persister
            .bind(
                path.clone(),
                "mine".into(),
                &ws,
                &[],
                &crate::session::SessionRuntimeFacts::default(),
            )
            .expect("bind");

        // External edit with NO conflict armed (save_if_bound has not run
        // since) -- the ungated primitive force-writes by design; the
        // no-pending guard lives one layer up, on the IPC command
        // (conflict_keep_mine_if_pending, pinned in persistence_blackbox).
        std::fs::write(&path, r#"{"externally":"edited"}"#).expect("external write");
        persister
            .conflict_keep_mine(&ws, &[], &crate::session::SessionRuntimeFacts::default())
            .expect("the primitive resolves unconditionally");
        let recipe = crate::persistence::read_recipe(&path).expect("read back");
        assert_eq!(recipe.session_name, "mine");
    }

    #[test]
    fn conflict_save_as_new_writes_new_file_and_rebinds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let old_path = dir.path().join("old.json");
        let new_path = dir.path().join("new.json");

        let mut persister = RecipePersister::new();
        let ws = WorkingSet::default();
        persister
            .bind(
                old_path.clone(),
                "session".into(),
                &ws,
                &[],
                &crate::session::SessionRuntimeFacts::default(),
            )
            .expect("bind");

        // External edit -> conflict.
        std::fs::write(&old_path, r#"{"externally":"edited"}"#).expect("external write");
        persister.save_if_bound(&ws, &[], &crate::session::SessionRuntimeFacts::default());
        assert!(persister.take_pending_conflict().is_some());

        // Re-detect for the resolution path.
        std::fs::write(&old_path, r#"{"another":"edit"}"#).expect("external write 2");
        persister.save_if_bound(&ws, &[], &crate::session::SessionRuntimeFacts::default());

        // Save as new.
        persister
            .conflict_save_as_new(
                new_path.clone(),
                &ws,
                &[],
                &crate::session::SessionRuntimeFacts::default(),
            )
            .expect("save as new");

        assert_eq!(persister.recipe_path(), Some(new_path.as_path()));
        assert!(new_path.exists(), "new file written");
        assert!(
            persister.take_pending_conflict().is_none(),
            "conflict cleared"
        );
    }

    // --- Single-writer gate -----------------------------------------------

    #[test]
    fn adopt_resumed_sets_all_four_fields() {
        let mut persister = RecipePersister::new();
        persister.adopt_resumed(
            PathBuf::from("/tmp/resumed.json"),
            PathBuf::from("/tmp/resumed.json"),
            "resumed".into(),
            Some("abc123".into()),
        );
        assert_eq!(
            persister.recipe_path(),
            Some(std::path::Path::new("/tmp/resumed.json"))
        );
        assert_eq!(persister.session_name(), Some("resumed"));
        assert_eq!(
            persister.last_written_hash,
            Some("abc123".into()),
            "baseline hash set"
        );
    }

    #[test]
    fn release_key_is_idempotent() {
        let mut persister = RecipePersister::new();
        // Unbound -> no-op.
        persister.release_key();
        // After bind -> releases; second call is a no-op.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("gate.json");
        let ws = WorkingSet::default();
        persister
            .bind(
                path,
                "gated".into(),
                &ws,
                &[],
                &crate::session::SessionRuntimeFacts::default(),
            )
            .expect("bind");
        assert!(persister.recipe_canonical.is_some());

        persister.release_key();
        assert!(persister.recipe_canonical.is_none(), "key released");

        // Idempotent: second release is a no-op (no panic).
        persister.release_key();
    }

    #[test]
    fn take_persist_error_clears_on_read() {
        let mut persister = RecipePersister::new();
        // Manually simulate an error (the write loop sets this field).
        persister.persist_error = Some(SaveError::Io("test failure".into()));

        let err = persister.take_persist_error();
        assert!(err.is_some());
        assert!(persister.take_persist_error().is_none(), "cleared on read");
    }
}
