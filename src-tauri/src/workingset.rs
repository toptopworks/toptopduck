//! Working set registry (ADR-0022 / ADR-0037). Tracks loaded source Datasets
//! and de-conflicts reference names. It holds no "current" pointer: the
//! resolved current table is derived from the turn history by
//! [`crate::turn_window::resolve_active`] (ADR-0158).

use std::collections::{HashMap, HashSet};

use crate::model::{
    DatasetDescriptor, DatasetPrivacy, DeleteImpactEntry, LineageKind, LineageNode,
    LineagePrecision, LineageView, RenameError, StaleAnchor,
};

/// One result's provenance edge (ADR-0159 D1/D3): the working-set reference
/// names its producing SQL read, plus how that set was determined. A precise
/// edge names its actual dependencies; a conservative edge names none and is
/// sensitive to any source event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceEdge {
    pub deps: HashSet<String>,
    pub precision: LineagePrecision,
}

/// Hard ceiling on the number of registered `result_N` (ADR-0013 M=100). When
/// a freshly materialized result pushes the count over the cap, the oldest
/// stale results are auto-reclaimed; active results are never auto-deleted.
/// This constant is now ONLY the default-value source: the persisted,
/// user-tunable copy lives on `Tunables.result_count_cap` (#1446 -- the
/// create/resume command layer snapshots it onto each session via
/// [`crate::session::Session::set_result_count_cap`]; tests lower the same
/// setter for a fast, deterministic GC trigger).
pub const DEFAULT_RESULT_COUNT_CAP: usize = 100;

#[derive(Debug, Default)]
pub struct WorkingSet {
    datasets: Vec<DatasetDescriptor>,
    /// Reference names that are materialized turn results (main-DB physical
    /// tables, ADR-0024) vs uploaded sources (attached read-only catalogs,
    /// ADR-0012). Drives the FROM form in SQL and row reads, and lets
    /// [`Self::next_result_number`] scan only results. Tracked explicitly (not
    /// by name pattern) so a source whose sanitized name happens to look like
    /// `result_N` can never be mistaken for a derived result.
    results: HashSet<String>,
    /// The never-reuse waterline for result_N minting (ADR-0022 monotonic
    /// numbering): the smallest number the next mint may take. Resume seeds
    /// it from every result_N name recorded in the recipe's history, so a
    /// replay-degraded turn's recorded result -- present in the recipe but
    /// absent from the working set -- can never be re-minted and collide
    /// with the original on the recovery replay. Monotone (never lowered),
    /// in-memory only, like the rest of the working set; registered results
    /// need no floor help -- the scan below already sees them.
    next_result_floor: u64,
    /// Lineage graph (issue #40, ADR-0025/0040, ADR-0159): result_N -> the
    /// upstream references its producing SQL read (sources + other results),
    /// plus the edge's precision. Recorded at materialization by parsing the
    /// provider SQL. A parse failure records a conservative edge that names no
    /// members and is sensitive to every source event. Memory-only; the
    /// companion snapshots it as a validated cache (ADR-0159 D2).
    provenance: HashMap<String, ProvenanceEdge>,
}

impl WorkingSet {
    /// De-conflict a candidate against both the working set and an extra reserved
    /// set -- used when reserving several names in one batch (e.g. an Excel
    /// workbook's sheets) before any are registered, so two sheets that sanitize
    /// to the same name don't collide at ATTACH time.
    pub fn deconflict_with(&self, candidate: &str, reserved: &HashSet<String>) -> String {
        let taken = |n: &str| self.taken(n) || reserved.contains(n);
        deconflict_loop(candidate, taken, |c, n| format!("{c}_{n}"))
    }

    /// Whether a reference name is currently held by any member (source or
    /// result). Pub for the shared-dataset attach resolver (ADR-0141 D6: the
    /// occupancy check behind "私有让位，共享保名").
    pub fn taken(&self, name: &str) -> bool {
        self.datasets.iter().any(|d| d.reference_name == name)
    }

    /// De-conflict a candidate display label at the display layer (ADR-0037):
    /// returns the first label not already shown by another dataset. Format:
    /// `label`, `label (2)`, `label (3)`, ... -- human-readable, distinct from
    /// the SQL-safe `_2` suffix used for reference names (which the user never
    /// sees in SQL-free flows). Keeps the UI free of two identical labels.
    pub fn deconflict_display(&self, candidate: &str) -> String {
        self.deconflict_display_with(candidate, &HashSet::new())
    }

    /// De-conflict a candidate display label against both the working set and an
    /// extra reserved set -- the display-layer twin of [`Self::deconflict_with`],
    /// used when reserving several labels in one batch (e.g. an Excel workbook's
    /// sheets) before any are registered, so two sheets sharing a name don't both
    /// show the same label.
    pub fn deconflict_display_with(&self, candidate: &str, reserved: &HashSet<String>) -> String {
        let taken = |n: &str| self.display_taken(n) || reserved.contains(n);
        deconflict_loop(candidate, taken, |c, n| format!("{c} ({n})"))
    }

    fn display_taken(&self, display: &str) -> bool {
        self.datasets.iter().any(|d| d.display_name == display)
    }

    /// Register a dataset under its reference name.
    pub fn register(&mut self, dataset: DatasetDescriptor) {
        self.datasets.push(dataset);
    }

    /// Replace a dataset's snapshot in place under the same reference name
    /// (ADR-0042, issue #11 slice 4b). The reference name is stable, so every
    /// existing reference (SQL FROM, the recipe chain) now resolves to the new
    /// snapshot's data -- only the dataset body changes (columns / row count /
    /// sample / fingerprint / source path / rectify); the display label comes
    /// from the incoming descriptor (a user rename is meant to survive a
    /// replace). Returns `false` (a logic bug, not a user error) when the name
    /// isn't registered; callers check first.
    pub fn replace(&mut self, descriptor: DatasetDescriptor) -> bool {
        let reference_name = descriptor.reference_name.clone();
        let Some(slot) = self
            .datasets
            .iter_mut()
            .find(|d| d.reference_name == reference_name)
        else {
            return false;
        };
        *slot = descriptor;
        true
    }

    pub fn list(&self) -> &[DatasetDescriptor] {
        &self.datasets
    }

    pub fn get(&self, reference_name: &str) -> Option<&DatasetDescriptor> {
        self.datasets
            .iter()
            .find(|d| d.reference_name == reference_name)
    }

    /// Resolve a registered dataset a read-shaped tool may reference, refusing an
    /// unknown name or a stale `result_N` anchor (ADR-0013 invariant 2). Shared by
    /// the `describe` + `sample` tools so the unknown + stale refusal wording is
    /// identical across them -- the agent reads one consistent error shape and can
    /// self-correct (ADR-0077). `verb` is the action the caller was about to take
    /// ("referenced" / "read"), phrased to fit "... may not be {verb}".
    pub fn resolve_readable(
        &self,
        reference_name: &str,
        verb: &str,
    ) -> Result<&DatasetDescriptor, String> {
        let descriptor = self.get(reference_name).ok_or_else(|| {
            format!("unknown dataset: `{reference_name}` is not in the working set")
        })?;
        if let Some(anchor) = &descriptor.stale {
            return Err(format!(
                "stale dataset: `{reference_name}` was invalidated by `{}` and may not be {verb}",
                anchor.reference_name
            ));
        }
        Ok(descriptor)
    }

    /// Rename a dataset's display label (ADR-0037): changes **only** the display
    /// name, never the reference name -- so every existing reference (SQL FROM,
    /// the recipe chain) stays valid, and no dependency is
    /// rewritten or propagated. The new label must be unique at the display
    /// layer; a collision with *another* dataset's label is rejected (a rename is
    /// an explicit user action, so silent de-conflict would surprise). Renaming
    /// to the dataset's own current label is a no-op and allowed. The label is
    /// trimmed; a blank result is rejected. Returns the updated descriptor.
    pub fn rename_display(
        &mut self,
        reference_name: &str,
        new_display: &str,
    ) -> Result<DatasetDescriptor, RenameError> {
        let idx = self
            .datasets
            .iter()
            .position(|d| d.reference_name == reference_name)
            .ok_or_else(|| RenameError::NotFound(reference_name.to_string()))?;
        // Trim before any check: surrounding whitespace must not perturb
        // display-layer uniqueness, and a blank label is rejected (ADR-0037).
        let label = new_display.trim();
        if label.is_empty() {
            return Err(RenameError::InvalidLabel);
        }
        // Collision is against OTHER datasets only -- a no-op rename to this
        // dataset's own current label is allowed (it changes nothing).
        let taken_by_other = self
            .datasets
            .iter()
            .enumerate()
            .any(|(i, d)| i != idx && d.display_name == label);
        if taken_by_other {
            return Err(RenameError::DisplayTaken(label.to_string()));
        }
        self.datasets[idx].display_name = label.to_string();
        Ok(self.datasets[idx].clone())
    }

    /// Set a dataset's privacy controls. See [`crate::session::Session::set_privacy`]
    /// -- this is the storage-layer implementation. Returns the updated
    /// descriptor, or `None` when the reference name isn't registered (the
    /// command maps that to a typed `RemoveSourceError::NotFound`, issue #127).
    pub fn set_privacy(
        &mut self,
        reference_name: &str,
        privacy: DatasetPrivacy,
    ) -> Option<DatasetDescriptor> {
        let slot = self
            .datasets
            .iter_mut()
            .find(|d| d.reference_name == reference_name)?;
        // Normalize: dedup + sort for deterministic storage (set semantics at the
        // type-usage level; Vec is kept for serde compatibility).
        let mut cols = privacy.type_only_columns;
        cols.retain(|c| !c.trim().is_empty());
        cols.sort();
        cols.dedup();
        slot.privacy = DatasetPrivacy {
            type_only_columns: cols,
            ..privacy
        };
        Some(slot.clone())
    }

    /// Register a materialized turn result (ADR-0003/0024): a Dataset that
    /// lives as a main-DB physical table (not an attached snapshot). The
    /// resolved "current table" (the most recent live result) is computed from
    /// the thread by [`crate::turn_window::resolve_active`] (issue #27), not
    /// stored here. The result is referenceable like any source
    /// (shared FROM namespace), and its name is recorded in `results` so
    /// [`Self::sql_from`] picks the main-table form (`"<ref>"`) over the
    /// source-attached form (`"<ref>".data`).
    pub fn register_result(&mut self, dataset: DatasetDescriptor) {
        let reference_name = dataset.reference_name.clone();
        self.datasets.push(dataset);
        self.results.insert(reference_name);
    }

    /// Raise the never-reuse waterline (ADR-0022). Resume seeding: `floor` is
    /// the highest result_N the recipe has ever recorded, plus one -- every
    /// promotion the history holds (live, stale, or replay-degraded) counts,
    /// so a number recorded while it was not in the working set is never
    /// re-minted. Monotone: a lower floor never lowers the field.
    pub fn raise_result_floor(&mut self, floor: u64) {
        self.next_result_floor = self.next_result_floor.max(floor);
    }

    /// The next result number: one past the max existing `result_N`, starting
    /// at 1 (ADR-0022 monotonic, never reused -- deleted results leave gaps, the
    /// next takes max+1, never back-filling). Scans only names recorded in
    /// `results`, so a source named `result_1.csv` (sanitized to `result_1` but
    /// NOT a derived result) never inflates the counter.
    pub fn next_result_number(&self) -> u64 {
        self.datasets
            .iter()
            .filter(|d| self.results.contains(&d.reference_name))
            .filter_map(|d| d.reference_name.strip_prefix("result_"))
            .filter_map(|suffix| suffix.parse::<u64>().ok())
            .max()
            .map_or(1, |n| n + 1)
            .max(self.next_result_floor)
    }

    /// Whether `reference_name` is a materialized turn result (main-DB table)
    /// vs an uploaded source (attached read-only catalog).
    pub fn is_result(&self, reference_name: &str) -> bool {
        self.results.contains(reference_name)
    }

    /// A clone of the provenance graph (result name -> edge) -- the settle
    /// capture face for the companion meta (ADR-0136), so the resume hit path
    /// restores the stale cascade's input without re-parsing the recorded SQL.
    /// The companion treats this as a validated cache, not a second authority
    /// (ADR-0159 D2).
    pub fn provenance_map(&self) -> HashMap<String, ProvenanceEdge> {
        self.provenance.clone()
    }

    /// The verbatim SQL FROM fragment for a dataset, or `None` if it isn't
    /// registered. A copy-in source is an attached read-only catalog,
    /// referenced as `"<ref>".data` (ADR-0012); a directory dataset is a
    /// bare view in the main catalog (ADR-0156 D4), referenced by its
    /// quoted name like a derived result (ADR-0024). The identifier is
    /// tool-generated (sanitized reference name / `result_N`), so quoting
    /// it is safe.
    pub fn sql_from(&self, reference_name: &str) -> Option<String> {
        if !self.taken(reference_name) {
            return None;
        }
        let quoted = quote_reference(reference_name);
        if self.is_result(reference_name) {
            return Some(quoted);
        }
        // A directory dataset binds as a bare view in main, not an attached
        // catalog -- the two-part form would resolve its first part as a
        // catalog/schema and miss the view.
        if self
            .get(reference_name)
            .is_some_and(|d| d.source_kind == crate::model::SourceKind::DirectoryView)
        {
            return Some(quoted);
        }
        Some(format!("{quoted}.data"))
    }

    /// Remove a dataset from the working set by reference name, returning the
    /// removed descriptor (or `None` when the name isn't registered). Used by the
    /// delete-source path (issues #38/#40): the descriptor's display label rides
    /// the `Deleted` source lifecycle event so the thread can still name what was
    /// removed after the dataset is gone. Drops any `result_N` membership entry
    /// and the provenance graph edge -- all bookkeeping: the session's
    /// `commit_removal` runs the stale-cascade first, so a delete may well leave
    /// dependent (now-stale) results registered, but the removed name's own
    /// entries are cleared here so nothing dangles.
    pub fn remove(&mut self, reference_name: &str) -> Option<DatasetDescriptor> {
        let idx = self
            .datasets
            .iter()
            .position(|d| d.reference_name == reference_name)?;
        let removed = self.datasets.remove(idx);
        self.results.remove(reference_name);
        self.provenance.remove(reference_name);
        // Graph integrity (ADR-0159 D5): drop every reverse edge pointing at
        // the removed member, so consumers never see a dangling reference and
        // need no per-traversal skip.
        for edge in self.provenance.values_mut() {
            edge.deps.remove(reference_name);
        }
        Some(removed)
    }

    pub fn len(&self) -> usize {
        self.datasets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.datasets.is_empty()
    }

    // --- Stale cascade (issue #40, ADR-0013/0025/0040) ----------------------
    //
    // Dependent result_N are soft-invalidated when an upstream source is
    // removed: the cascade walks the provenance graph transitively, marking
    // each dependent's descriptor with the StaleAnchor of the Deleted source
    // event. A stale result stays registered (visible: read_rows / thread) but
    // is excluded from the LLM working set and refused as a new SQL reference
    // (ADR-0013 three invariants).

    /// Whether `reference_name` carries a stale anchor (ADR-0013). A
    /// result_N is stale once the cascade marked its descriptor; a
    /// directory source goes stale through the resume degrade
    /// (ADR-0156 D3) -- the only soft-invalidated source form; every
    /// other source is removed outright.
    pub fn is_stale(&self, reference_name: &str) -> bool {
        self.get(reference_name)
            .map(|d| d.stale.is_some())
            .unwrap_or(false)
    }

    /// Reference names of every stale result currently registered (ADR-0013).
    /// Used by the sandbox mirror + window assembler to exclude stale results
    /// from the LLM-visible working set.
    pub fn stale_results(&self) -> Vec<String> {
        self.datasets
            .iter()
            .filter(|d| self.results.contains(&d.reference_name) && d.stale.is_some())
            .map(|d| d.reference_name.clone())
            .collect()
    }

    /// The reference names of stale results to reclaim when the result_N count
    /// exceeds `cap` (ADR-0013, issue #42). Read-only selection -- the caller
    /// drops each physical table, then [`Self::remove`]s the name. Returns the
    /// names ordered oldest-first, taking only as many as the overshoot: if the
    /// count exceeds `cap` by k, at most k stale results come back.
    ///
    /// "Oldest" = smallest `result_N` number: the monotonic never-reused
    /// numbering (ADR-0022) makes the number the authoritative creation order,
    /// so the smallest-N stale result is the earliest-produced. A source whose
    /// sanitized name happens to parse as `result_N` is excluded by the
    /// `results`-set membership filter (mirrors [`Self::next_result_number`]).
    ///
    /// Active results are NEVER selected (ADR-0013: GC only reclaims stale).
    /// When fewer stale results exist than the overshoot, all of them are
    /// returned and the count stays over `cap` -- the cap is a soft ceiling
    /// enforceable only while stale results exist to reclaim. Empty when the
    /// count is at or under `cap`, or when no stale result is available.
    pub fn gc_stale_candidates(&self, cap: usize) -> Vec<String> {
        let over = self.results.len().saturating_sub(cap);
        if over == 0 {
            return Vec::new();
        }
        let mut stale: Vec<(u64, String)> = self
            .datasets
            .iter()
            .filter(|d| self.results.contains(&d.reference_name) && d.stale.is_some())
            .filter_map(|d| {
                d.reference_name
                    .strip_prefix("result_")
                    .and_then(|s| s.parse::<u64>().ok())
                    .map(|n| (n, d.reference_name.clone()))
            })
            .collect();
        stale.sort_by_key(|(n, _)| *n);
        stale.into_iter().take(over).map(|(_, name)| name).collect()
    }

    /// result_N that directly depend on `reference_name` (name it as a member
    /// of their provenance set). The forward edge of the cascade.
    fn dependents_of(&self, reference_name: &str) -> Vec<String> {
        // A conservative result names no members but is sensitive to any
        // SOURCE deletion or replacement (ADR-0159 D3). The subject must be a
        // source, not a result: a result event (discard / GC) must never
        // ripple "backwards" into a result that cannot name its own upstream.
        // A registered result with NO recorded edge degrades the same way
        // (provenance_precision's missing-edge reading), so the walk goes
        // over the result registry, not the edge map -- iterating the map
        // would leave an unrecorded result invisible to every cascade.
        // Self is never its own dependent.
        let conservative_hits = !self.is_result(reference_name);
        self.results
            .iter()
            .filter(|result| {
                if result.as_str() == reference_name {
                    return false;
                }
                match self.provenance.get(result.as_str()) {
                    Some(edge) => {
                        (conservative_hits && edge.precision == LineagePrecision::Conservative)
                            || edge.deps.contains(reference_name)
                    }
                    // No recorded edge: conservative by degrade.
                    None => conservative_hits,
                }
            })
            .cloned()
            .collect()
    }

    /// Record a freshly materialized result's provenance (issue #40,
    /// ADR-0025, ADR-0159): the working-set reference names its SQL named as
    /// FROM/JOIN targets and how the set was determined. The cascade reads
    /// this on a later source event to find dependents; a conservative edge
    /// names no members but hits every source event. A fresh derivation
    /// pre-intersects with the live working set and has already checked no
    /// name is a stale reference (ADR-0013 invariant 2); the resume cache-hit
    /// leg instead records validated persisted edges verbatim, which may
    /// legitimately name stale-but-registered results.
    pub fn record_provenance(
        &mut self,
        result_name: &str,
        deps: HashSet<String>,
        precision: LineagePrecision,
    ) {
        self.provenance
            .insert(result_name.to_string(), ProvenanceEdge { deps, precision });
    }

    /// The precision recorded for a result's edge. A missing edge means the
    /// dependency set is unknown (a legacy record or a rebuild that skipped
    /// the promotion), so it degrades to `Conservative` -- never a fake
    /// "precise, no dependencies". `dependents_of` honors the same degrade:
    /// an unrecorded result hits every source event, and `lineage_view`
    /// terminates it with the sentinel.
    pub fn provenance_precision(&self, reference_name: &str) -> LineagePrecision {
        self.provenance
            .get(reference_name)
            .map(|e| e.precision)
            .unwrap_or(LineagePrecision::Conservative)
    }

    /// Whether a result's edge is a conservative inference (ADR-0159 D3).
    pub fn is_conservative(&self, reference_name: &str) -> bool {
        self.provenance_precision(reference_name) == LineagePrecision::Conservative
    }

    /// The reference names of every currently registered member (sources +
    /// results, stale or active). Consumed by the exact-path SQL analysis
    /// intersection (ADR-0159 D1); a conservative edge names no members.
    pub fn member_names(&self) -> HashSet<String> {
        self.datasets
            .iter()
            .map(|d| d.reference_name.clone())
            .collect()
    }

    /// The original on-disk file paths of every registered source (non-result
    /// datasets with a non-empty `source_path`), in registration order. These
    /// are the files the user handed the session and become the read-only roots
    /// the gateway file-reachability whitelist carries (ADR-0080, issue #293).
    /// A `result_N` has no source path (it is a main-DB table, ADR-0024) and is
    /// excluded by the `results` guard; a source whose path is empty is dropped
    /// -- it cannot be `read_*` anyway. Borrows from `self` so callers consume
    /// the paths without an owning copy.
    pub fn source_paths(&self) -> Vec<&str> {
        self.datasets
            .iter()
            .filter(|d| !self.results.contains(&d.reference_name))
            .filter_map(|d| {
                let path = d.source_path.as_str();
                if path.is_empty() {
                    None
                } else {
                    Some(path)
                }
            })
            .collect()
    }

    /// The transitive closure of live results a source removal would mark
    /// stale (issue #1063): the same traversal [`Self::cascade_stale`]
    /// performs, read-only -- nothing is marked, so the delete-confirm
    /// dialogs can preview the impact without ever mutating the set. Only
    /// registered, currently-active results enter the closure: an
    /// already-stale result keeps its first anchor (ADR-0041) and is neither
    /// collected nor re-expanded, and a name since removed is skipped
    /// (`dependents_of` may lag a removal).
    fn stale_closure_preview(&self, removed_ref: &str) -> Vec<String> {
        let mut frontier: Vec<String> = self.dependents_of(removed_ref);
        let mut newly_stale: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(dep) = frontier.pop() {
            if !seen.insert(dep.clone()) {
                continue;
            }
            let is_live_result = self
                .get(&dep)
                .map(|d| self.results.contains(&dep) && d.stale.is_none())
                .unwrap_or(false);
            if !is_live_result {
                continue;
            }
            newly_stale.push(dep.clone());
            // Ripple: results depending on this result would fall with it.
            frontier.extend(self.dependents_of(&dep));
        }
        newly_stale
    }

    /// The delete-impact preview the confirm dialogs render (issue #1063):
    /// [`Self::stale_closure_preview`] resolved to display labels, in
    /// ascending numeric `result_N` order. Lenient by contract -- an unknown
    /// reference yields an empty list (the preview never blocks the delete;
    /// the removal path reports `NotFound` itself).
    pub fn stale_impact_preview(&self, removed_ref: &str) -> Vec<DeleteImpactEntry> {
        let mut entries: Vec<DeleteImpactEntry> = self
            .stale_closure_preview(removed_ref)
            .into_iter()
            .filter_map(|name| {
                self.get(&name).map(|d| DeleteImpactEntry {
                    conservative: self.is_conservative(&name),
                    reference_name: name,
                    display_name: d.display_name.clone(),
                })
            })
            .collect();
        entries.sort_by_key(|e| {
            e.reference_name
                .strip_prefix("result_")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(u64::MAX)
        });
        entries
    }

    /// The read-only upstream lineage view for one result (ADR-0159 D6):
    /// the root's precision plus direct and transitive dependencies, each
    /// carrying its own. A conservative result terminates expansion with a
    /// sentinel child; a stale node carries the event that invalidated it; a
    /// dependency whose descriptor is gone renders as a ghost leaf. The root
    /// itself is identified by the caller's request; its stale anchor
    /// already renders in the result view's stale disclosure, so it is not
    /// repeated here. Derived purely from the runtime graph -- no
    /// persistence, no working-set mutation.
    pub fn lineage_view(&self, reference_name: &str) -> Option<LineageView> {
        self.get(reference_name)?;
        let precision = self.provenance_precision(reference_name);
        let mut path = HashSet::new();
        path.insert(reference_name.to_string());
        let upstream = if precision == LineagePrecision::Conservative {
            vec![conservative_sentinel()]
        } else {
            self.upstream_nodes(reference_name, &path)
        };
        Some(LineageView {
            precision,
            upstream,
        })
    }

    fn upstream_nodes(&self, reference_name: &str, path: &HashSet<String>) -> Vec<LineageNode> {
        let Some(edge) = self.provenance.get(reference_name) else {
            return Vec::new();
        };
        // Same ascending numeric result_N order as the impact preview, so
        // the two faces of the same graph list identically.
        let mut names: Vec<&String> = edge.deps.iter().collect();
        names.sort_by_key(|n| {
            n.strip_prefix("result_")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(u64::MAX)
        });
        names
            .into_iter()
            .map(|name| self.lineage_node(name, path))
            .collect()
    }

    fn lineage_node(&self, reference_name: &str, path: &HashSet<String>) -> LineageNode {
        let Some(dataset) = self.get(reference_name) else {
            // A dependency whose descriptor is gone (defensive against a
            // descriptor dropped while an edge still names it): keep the row
            // visible as a read-only ghost rather than silently dropping it.
            return LineageNode {
                reference_name: reference_name.to_string(),
                display_name: reference_name.to_string(),
                precision: LineagePrecision::Precise,
                kind: LineageKind::Ghost,
                upstream: Vec::new(),
                invalidated_by: None,
            };
        };
        // Sources are leaves; the view never expands a source's own data.
        if !self.results.contains(reference_name) {
            return LineageNode {
                reference_name: dataset.reference_name.clone(),
                display_name: dataset.display_name.clone(),
                precision: LineagePrecision::Precise,
                kind: LineageKind::Source,
                upstream: Vec::new(),
                invalidated_by: dataset.stale.clone(),
            };
        }
        let precision = self.provenance_precision(reference_name);
        let mut upstream = if path.contains(reference_name) {
            // Cycle guard (defensive: the runtime graph is a DAG).
            Vec::new()
        } else if precision == LineagePrecision::Conservative {
            vec![conservative_sentinel()]
        } else {
            let mut next = path.clone();
            next.insert(reference_name.to_string());
            self.upstream_nodes(reference_name, &next)
        };
        // A deleted source is gone from the graph (D5 cleared the reverse
        // edge); surface it as a read-only ghost derived from the stale
        // anchor. A replaced source still exists, so the anchor stays on the
        // node and renders as its read-only marker.
        let deleted_anchor = dataset
            .stale
            .as_ref()
            .filter(|anchor| self.get(&anchor.reference_name).is_none());
        if let Some(anchor) = deleted_anchor {
            upstream.push(LineageNode {
                reference_name: anchor.reference_name.clone(),
                display_name: anchor.display_name.clone(),
                precision: LineagePrecision::Precise,
                kind: LineageKind::Ghost,
                upstream: Vec::new(),
                invalidated_by: Some(anchor.clone()),
            });
        }
        LineageNode {
            reference_name: dataset.reference_name.clone(),
            display_name: dataset.display_name.clone(),
            precision,
            kind: LineageKind::Result,
            upstream,
            invalidated_by: if deleted_anchor.is_some() {
                None
            } else {
                dataset.stale.clone()
            },
        }
    }

    /// Transitively mark every result_N downstream of `removed_ref` as stale,
    /// each carrying `anchor` (the invalidating source event identity -- Deleted
    /// per #40 or Replaced per #41, for traceability ADR-0040). The walk is the
    /// provenance-graph transitive closure over direct dependents: a source
    /// delete/replace ripples through chained results (result_2 FROM result_1
    /// FROM source). A result already stale keeps its FIRST anchor (the earliest
    /// invalidating event), matching ADR-0041's "终局死轮" (a dead turn is never
    /// revived, so the first death is the truth). Returns the newly-staled names
    /// so the caller can log the cascade's reach. `removed_ref` itself is the
    /// source being deleted/replaced; its dependents (not the source) are what
    /// get marked.
    pub fn cascade_stale(&mut self, removed_ref: &str, anchor: StaleAnchor) -> Vec<String> {
        // One traversal, two consumers: the preview above computes the reach,
        // this marks it (issue #1063) -- the dialogs' impact list and the
        // actual cascade can never drift apart. `dependents_of` scopes the
        // conservative fallback to source subjects (ADR-0159 D3).
        let newly_stale = self.stale_closure_preview(removed_ref);
        for name in &newly_stale {
            self.mark_stale(name, anchor.clone());
        }
        newly_stale
    }

    /// Invalidate a shared-attached source in place and cascade to its
    /// dependents (ADR-0141 D7): the workspace entry behind the attach is
    /// gone or replaced, so the reference turns stale at its next SQL
    /// mention (the lazy, at-reference-time analogue of a private source
    /// removal -- zero new cross-session sync; the replace path calls this
    /// too, then un-marks the name itself). Returns the cascade's reach for
    /// logging.
    pub fn retire_shared_source(
        &mut self,
        reference_name: &str,
        anchor: StaleAnchor,
    ) -> Vec<String> {
        if let Some(slot) = self
            .datasets
            .iter_mut()
            .find(|d| d.reference_name == reference_name)
        {
            slot.stale = Some(anchor.clone());
        }
        self.cascade_stale(reference_name, anchor)
    }

    /// Discard a materialized result (issue #1712, ADR-0158): soft-invalidate
    /// the result itself and its transitive downstream results, keeping every
    /// descriptor and visible row. Mirrors [`Self::retire_shared_source`]'s
    /// shape -- mark the node itself, then cascade -- because the discarded
    /// node is itself a result (unlike a source removal, where the node leaves
    /// the set). A result already stale keeps its first anchor (ADR-0041); the
    /// downstream cascade still runs. Returns the newly-staled names (self
    /// first) for logging.
    pub fn discard_result(&mut self, reference_name: &str, anchor: StaleAnchor) -> Vec<String> {
        let mut newly_stale = Vec::new();
        if let Some(slot) = self
            .datasets
            .iter_mut()
            .find(|d| d.reference_name == reference_name)
        {
            if slot.stale.is_none() {
                slot.stale = Some(anchor.clone());
                newly_stale.push(reference_name.to_string());
            }
        }
        newly_stale.extend(self.cascade_stale(reference_name, anchor));
        newly_stale
    }

    /// Mark one result_N stale by setting its descriptor's anchor. Private --
    /// the only caller is `cascade_stale` (the invalidating event itself is
    /// marked by `discard_result` / `retire_shared_source` before the walk).
    fn mark_stale(&mut self, reference_name: &str, anchor: StaleAnchor) {
        if let Some(slot) = self
            .datasets
            .iter_mut()
            .find(|d| d.reference_name == reference_name)
        {
            slot.stale = Some(anchor);
        }
    }
}

/// The terminal marker under a conservative result (ADR-0159 D3): the view
/// cannot name the dependencies, so expansion stops here.
fn conservative_sentinel() -> LineageNode {
    LineageNode {
        reference_name: String::new(),
        display_name: String::new(),
        precision: LineagePrecision::Conservative,
        kind: LineageKind::ConservativeSentinel,
        upstream: Vec::new(),
        invalidated_by: None,
    }
}

/// Quote a reference name as a SQL identifier (double quotes; embedded quotes
/// doubled). Mirrors `ingest::schema::quote_ident` / `session::quote_alias`;
/// kept local so the working set stays independent of the ingest module. The
/// input is always a tool-generated reference name, never user SQL.
fn quote_reference(name: &str) -> String {
    let escaped = name.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

/// The one suffix walk behind every name de-conflict in the crate: working-set
/// reference names and display labels, the workspace manifest's two layers,
/// the session's attach reservations, and the MCP aggregator's server slugs
/// all ride this. The layers differ only in the taken-test and the suffix
/// format -- `_2` for SQL-safe reference names, ` (2)` for human-readable
/// display labels (ADR-0037's display-layer de-conflict) --
/// so the candidate walk is identical. Lives on the private face because the
/// shared store's schemes are references to the private ingest's scheme
/// (ADR-0141 D6), not a parallel vocabulary. Tries the candidate as-is, then
/// appends successive suffixes from 2 until `is_taken` is satisfied.
pub(crate) fn deconflict_loop(
    candidate: &str,
    is_taken: impl Fn(&str) -> bool,
    suffix: impl Fn(&str, usize) -> String,
) -> String {
    if !is_taken(candidate) {
        return candidate.to_string();
    }
    let mut n = 2;
    loop {
        let candidate = suffix(candidate, n);
        if !is_taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ColumnSchema, RectifyProvenance, SourceKind, StaleAnchor, StaleReason};

    fn descriptor(name: &str) -> DatasetDescriptor {
        descriptor_with(name, name)
    }

    /// A descriptor whose reference name and display label are independent -- the
    /// shape the ingest path actually produces (sanitized reference vs readable
    /// label, ADR-0037).
    fn descriptor_with(reference_name: &str, display_name: &str) -> DatasetDescriptor {
        DatasetDescriptor {
            reference_name: reference_name.to_string(),
            display_name: display_name.to_string(),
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
    fn deconflict_with_keeps_first_unused_name() {
        let ws = WorkingSet::default();
        assert_eq!(ws.deconflict_with("orders", &HashSet::new()), "orders");
    }

    #[test]
    fn deconflict_with_appends_suffix_on_collision() {
        // The working-set occupancy leg (the reserved-set leg is pinned below):
        // an empty reserved set leaves the walk against registered names only.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("orders"));
        assert_eq!(ws.deconflict_with("orders", &HashSet::new()), "orders_2");
        ws.register(descriptor("orders_2"));
        assert_eq!(ws.deconflict_with("orders", &HashSet::new()), "orders_3");
    }

    #[test]
    fn deconflict_with_honours_reserved_set() {
        // Batch reservation (e.g. an Excel workbook's sheets): two sheets that
        // sanitize to the same name must not collide before any is registered.
        let ws = WorkingSet::default();
        let mut reserved = HashSet::new();
        assert_eq!(ws.deconflict_with("orders", &reserved), "orders");
        reserved.insert("orders".to_string());
        assert_eq!(ws.deconflict_with("orders", &reserved), "orders_2");
        reserved.insert("orders_2".to_string());
        assert_eq!(ws.deconflict_with("orders", &reserved), "orders_3");
    }

    #[test]
    fn deconflict_display_keeps_first_unused_label() {
        let ws = WorkingSet::default();
        assert_eq!(ws.deconflict_display("Orders"), "Orders");
    }

    #[test]
    fn deconflict_display_appends_human_readable_suffix_on_collision() {
        // Two sources sharing a stem must not show identical labels: the second
        // gets a human-readable "(2)" suffix -- distinct from the reference
        // name's "_2" (ADR-0037 display-layer de-conflict).
        let mut ws = WorkingSet::default();
        ws.register(descriptor_with("orders", "Orders"));
        assert_eq!(ws.deconflict_display("Orders"), "Orders (2)");
        ws.register(descriptor_with("orders_2", "Orders (2)"));
        assert_eq!(ws.deconflict_display("Orders"), "Orders (3)");
    }

    #[test]
    fn deconflict_display_with_honours_reserved_set() {
        // Batch reservation (an Excel workbook's sheets): two sheets whose names
        // collide at the display layer must not both show the same label before
        // any is registered.
        let ws = WorkingSet::default();
        let mut reserved = HashSet::new();
        assert_eq!(ws.deconflict_display_with("Sheet1", &reserved), "Sheet1");
        reserved.insert("Sheet1".to_string());
        assert_eq!(
            ws.deconflict_display_with("Sheet1", &reserved),
            "Sheet1 (2)"
        );
    }

    #[test]
    fn rename_display_changes_only_label_not_reference() {
        // ADR-0037 core invariant: renaming touches only the display name. The
        // reference name is untouched, so every reference stays valid.
        let mut ws = WorkingSet::default();
        ws.register(descriptor_with("orders", "Orders"));
        let resolved = ws.rename_display("orders", "Q3 订单").unwrap();
        // returned descriptor carries the unchanged reference + updated label
        assert_eq!(resolved.reference_name, "orders");
        assert_eq!(resolved.display_name, "Q3 订单");
        let d = ws.get("orders").unwrap();
        assert_eq!(d.reference_name, "orders"); // unchanged in working set
        assert_eq!(d.display_name, "Q3 订单"); // updated in working set
    }

    #[test]
    fn rename_display_rejects_collision_with_another_dataset() {
        // Display-layer uniqueness: renaming onto another dataset's label is
        // rejected, leaving the working set unchanged (explicit user action --
        // least surprise; ADR-0037 allows reject).
        let mut ws = WorkingSet::default();
        ws.register(descriptor_with("orders", "Orders"));
        ws.register(descriptor_with("people", "People"));
        let err = ws.rename_display("orders", "People").unwrap_err();
        assert_eq!(err, RenameError::DisplayTaken("People".into()));
        // rejected rename left the label untouched
        assert_eq!(ws.get("orders").unwrap().display_name, "Orders");
    }

    #[test]
    fn rename_display_allows_noop_rename_to_own_label() {
        // Renaming to the dataset's own current label changes nothing and is
        // allowed (not a collision with another dataset).
        let mut ws = WorkingSet::default();
        ws.register(descriptor_with("orders", "Orders"));
        ws.rename_display("orders", "Orders").unwrap();
        assert_eq!(ws.get("orders").unwrap().display_name, "Orders");
    }

    #[test]
    fn rename_display_rejects_blank_label() {
        // A display label must be visible: empty / whitespace-only answers are
        // rejected (the UI trims first, but the working set is the authority).
        let mut ws = WorkingSet::default();
        ws.register(descriptor_with("orders", "Orders"));
        for blank in ["", "   ", "\t"] {
            let err = ws.rename_display("orders", blank).unwrap_err();
            assert_eq!(err, RenameError::InvalidLabel);
        }
        // rejected rename left the label untouched
        assert_eq!(ws.get("orders").unwrap().display_name, "Orders");
    }

    #[test]
    fn rename_display_trims_surrounding_whitespace() {
        // Surrounding whitespace is trimmed before storage so it never perturbs
        // display-layer uniqueness: "  Q3  " becomes "Q3".
        let mut ws = WorkingSet::default();
        ws.register(descriptor_with("orders", "Orders"));
        let resolved = ws.rename_display("orders", "  Q3 订单  ").unwrap();
        assert_eq!(resolved.display_name, "Q3 订单");
        assert_eq!(ws.get("orders").unwrap().display_name, "Q3 订单");
    }

    #[test]
    fn rename_display_rejects_unknown_reference() {
        let mut ws = WorkingSet::default();
        ws.register(descriptor("orders"));
        let err = ws.rename_display("nope", "X").unwrap_err();
        assert_eq!(err, RenameError::NotFound("nope".into()));
    }

    #[test]
    fn replace_takes_over_reference_name() {
        // AC1 (issue #11): a replace swaps the dataset body under the same
        // reference name -- columns/sample/fingerprint change, the name
        // doesn't, and no second entry appears (ADR-0158: no pointer moves).
        let mut ws = WorkingSet::default();
        ws.register(descriptor_with("orders", "Orders"));
        let original = ws.get("orders").unwrap().clone();

        let mut replacement = descriptor_with("orders", "Orders v2");
        replacement.row_count = 99;
        replacement.fingerprint = "newfp".into();
        assert!(ws.replace(replacement));

        assert_eq!(ws.len(), 1); // taken over, not added
        let d = ws.get("orders").unwrap();
        assert_eq!(d.reference_name, "orders"); // name stable
        assert_eq!(d.row_count, 99); // body replaced
        assert_eq!(d.fingerprint, "newfp");
        assert_ne!(d.fingerprint, original.fingerprint);
    }

    #[test]
    fn replace_returns_false_for_unknown_reference() {
        let mut ws = WorkingSet::default();
        ws.register(descriptor("orders"));
        assert!(!ws.replace(descriptor("nope")));
        assert_eq!(ws.len(), 1); // unchanged
    }

    #[test]
    fn set_privacy_updates_the_descriptor_in_place() {
        // ADR-0011, issue #9: the per-dataset privacy config lands on the stored
        // descriptor and is returned, so the command boundary reflects it
        // immediately and the (future) #1 window assembler reads it back.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("orders"));
        // sanity: ships the ADR-0011 default
        assert!(ws.get("orders").unwrap().privacy.send_samples);

        let cfg = DatasetPrivacy {
            send_samples: false,
            type_only_columns: vec!["secret".into()],
        };
        let resolved = ws.set_privacy("orders", cfg.clone()).unwrap();
        assert_eq!(resolved.reference_name, "orders");
        assert_eq!(resolved.privacy, cfg); // returned
        assert_eq!(ws.get("orders").unwrap().privacy, cfg); // and stored
    }

    #[test]
    fn set_privacy_returns_none_for_unknown_reference() {
        // A single-failure op (unknown name) -> None, not a typed error; the
        // command maps None to an error string. No phantom dataset is created.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("orders"));
        assert!(ws.set_privacy("nope", DatasetPrivacy::default()).is_none());
        assert_eq!(ws.len(), 1); // unchanged
    }

    // --- Materialized turn results (issue #22) --------------------------------
    //
    // ADR-0022/0024: a turn result is a Dataset like any source, sharing the
    // FROM namespace, but stored as a main-DB physical table (not an attached
    // snapshot). Its number is session-monotonic and never reused.

    fn result_descriptor(name: &str) -> DatasetDescriptor {
        DatasetDescriptor {
            reference_name: name.to_string(),
            display_name: name.to_string(),
            source_path: String::new(),
            columns: vec![ColumnSchema {
                name: "c".into(),
                canonical_type: "INTEGER".into(),
            }],
            row_count: 1,
            sample: vec![vec!["1".into()]],
            fingerprint: name.into(),
            rectify: RectifyProvenance::NotApplicable,
            privacy: DatasetPrivacy::default(),
            size_bytes: 0,
            stale: None,
            source_kind: SourceKind::File,
        }
    }

    #[test]
    fn next_result_number_starts_at_one_with_only_sources() {
        let mut ws = WorkingSet::default();
        ws.register(descriptor("people"));
        assert_eq!(ws.next_result_number(), 1); // no results yet
    }

    #[test]
    fn result_number_is_monotonic_and_one_past_max() {
        // ADR-0022: result_N = max(existing)+1, monotonic, never reused.
        let mut ws = WorkingSet::default();
        ws.register_result(result_descriptor("result_1"));
        assert_eq!(ws.next_result_number(), 2);
        ws.register_result(result_descriptor("result_2"));
        assert_eq!(ws.next_result_number(), 3);
        // a gap leaves 6 as the next -- numbers are never back-filled.
        ws.register_result(result_descriptor("result_5"));
        assert_eq!(ws.next_result_number(), 6);
    }

    #[test]
    fn result_floor_reserves_recorded_numbers() {
        // ADR-0022 never-reuse waterline: resume seeds the floor from the
        // recipe's recorded names, so a number whose result is absent from
        // the working set (a replay-degraded turn's recorded promotion) is
        // never re-minted and never collides on the recovery replay.
        let mut ws = WorkingSet::default();
        ws.register_result(result_descriptor("result_1"));
        assert_eq!(ws.next_result_number(), 2);
        // The recipe holds result_1..result_3; the working set only
        // result_1 -- the floor carries the recorded maximum.
        ws.raise_result_floor(4);
        assert_eq!(
            ws.next_result_number(),
            4,
            "the floor outranks the working-set scan"
        );
        // Monotone: a later lower seed never lowers the waterline.
        ws.raise_result_floor(2);
        assert_eq!(ws.next_result_number(), 4, "the floor never lowers");
    }

    #[test]
    fn a_source_named_like_a_result_does_not_inflate_the_counter() {
        // A source whose sanitized name collides with the result_N pattern
        // (e.g. result_9.csv -> result_9) is NOT a derived result and must not
        // be scanned by next_result_number.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("result_9"));
        assert_eq!(ws.next_result_number(), 1);
        assert!(!ws.is_result("result_9"));
    }

    #[test]
    fn sql_from_picks_catalog_form_for_source_and_table_form_for_result() {
        // A source FROM is "<ref>".data (attached read-only catalog); a result
        // FROM is "<ref>" (main-DB physical table). Same namespace, distinct
        // storage forms.
        let mut ws = WorkingSet::default();
        ws.register(descriptor_with("people", "People"));
        assert_eq!(ws.sql_from("people").as_deref(), Some(r#""people".data"#));
        ws.register_result(result_descriptor("result_1"));
        assert_eq!(ws.sql_from("result_1").as_deref(), Some(r#""result_1""#));
    }

    #[test]
    fn sql_from_picks_the_bare_name_for_a_directory_view() {
        // ADR-0156 D4: a directory dataset binds as a bare view in the main
        // catalog, not an attached catalog -- the two-part form would resolve
        // its first part as a catalog/schema and never find the view, breaking
        // every consumer of the reference-name face (detail preview, the LLM
        // sql_ref, the sample tool).
        let mut ws = WorkingSet::default();
        let mut logs = descriptor_with("logs", "Logs");
        logs.source_kind = SourceKind::DirectoryView;
        ws.register(logs);
        assert_eq!(ws.sql_from("logs").as_deref(), Some(r#""logs""#));
    }

    #[test]
    fn sql_from_returns_none_for_unknown_reference() {
        let ws = WorkingSet::default();
        assert!(ws.sql_from("nope").is_none());
    }

    #[test]
    fn source_paths_lists_sources_excluding_results() {
        // ADR-0080 / issue #293: the gateway file-reachability whitelist
        // carries the original file paths of uploaded sources as its read-only
        // roots. A derived result_N has no source path (it is a main-DB table,
        // ADR-0024), so even though it shares the FROM namespace with sources
        // it never contributes a root. Registration order is preserved.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("people")); // source_path "/people.csv"
        ws.register(descriptor("orders")); // source_path "/orders.csv"
        ws.register_result(result_descriptor("result_1")); // source_path ""
        assert_eq!(ws.source_paths(), vec!["/people.csv", "/orders.csv"]);
    }

    // --- Source removal (issue #38) -------------------------------------------

    #[test]
    fn remove_drops_a_source_and_keeps_the_rest() {
        // The delete-source happy path: one source is removed, the others stay,
        // and the removed descriptor comes back so the caller can stamp a
        // Deleted event with its display label.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("orders"));
        ws.register(descriptor("people"));

        let removed = ws.remove("orders").expect("orders registered");
        assert_eq!(removed.reference_name, "orders");
        assert_eq!(removed.display_name, "orders"); // label preserved for the event
        assert_eq!(ws.len(), 1);
        assert!(ws.get("orders").is_none()); // gone from the namespace
        assert!(ws.get("people").is_some()); // untouched
    }

    #[test]
    fn remove_returns_none_for_unknown_reference() {
        // Removing a name that was never registered (or already removed) is a
        // no-op returning None; the working set is unchanged.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("orders"));
        assert!(ws.remove("nope").is_none());
        assert_eq!(ws.len(), 1);
        // idempotent on the live name too: a second remove after the first is None
        ws.remove("orders");
        assert!(ws.remove("orders").is_none());
    }

    // --- GC cap (issue #42, ADR-0013) -----------------------------------------
    //
    // M=100 default: result_N total over the cap -> auto-reclaim the oldest
    // stale; active results are never auto-deleted. These unit tests pin the
    // selection policy in isolation; the session-level GC (physical-table DROP
    // + thread preservation) is exercised at the black-box seam in
    // `lifecycle_blackbox.rs`.

    fn anchor() -> StaleAnchor {
        StaleAnchor {
            reference_name: "src".into(),
            display_name: "src".into(),
            reason: StaleReason::Deleted,
            at_seq: None,
        }
    }

    /// Register a result_N and mark it stale -- the GC-eligible shape. Uses the
    /// private `mark_stale` (accessible from the child test module) so the test
    /// doesn't have to stand up a provenance graph just to exercise selection.
    fn register_stale_result(ws: &mut WorkingSet, name: &str) {
        ws.register_result(result_descriptor(name));
        ws.mark_stale(name, anchor());
    }

    #[test]
    fn gc_returns_empty_when_results_at_or_under_cap() {
        // AC1 (issue #42): no overshoot -> nothing to reclaim. At-cap and
        // under-cap both yield an empty selection.
        let mut ws = WorkingSet::default();
        register_stale_result(&mut ws, "result_1");
        ws.register_result(result_descriptor("result_2"));
        assert!(ws.gc_stale_candidates(2).is_empty(), "at cap -> nothing");
        assert!(ws.gc_stale_candidates(5).is_empty(), "under cap -> nothing");
    }

    #[test]
    fn gc_picks_oldest_stale_when_result_count_exceeds_cap() {
        // AC2 (issue #42): over cap -> the oldest stale result(s) are selected,
        // ordered by creation (smallest result_N first).
        let mut ws = WorkingSet::default();
        ws.register(descriptor("people")); // a source -- not counted, not selectable
        register_stale_result(&mut ws, "result_1");
        register_stale_result(&mut ws, "result_2");
        ws.register_result(result_descriptor("result_3")); // active
                                                           // 3 results, cap 2 -> overshoot 1 -> oldest stale (result_1) selected.
        assert_eq!(ws.gc_stale_candidates(2), vec!["result_1".to_string()]);
    }

    #[test]
    fn gc_takes_only_as_many_as_the_overshoot() {
        // Over cap by k -> at most k stale results, oldest-first. GC restores
        // the cap; it never over-reclaims past the overshoot.
        let mut ws = WorkingSet::default();
        register_stale_result(&mut ws, "result_1");
        register_stale_result(&mut ws, "result_2");
        register_stale_result(&mut ws, "result_3");
        register_stale_result(&mut ws, "result_4");
        // 4 results, cap 2 -> overshoot 2 -> result_1, result_2.
        assert_eq!(
            ws.gc_stale_candidates(2),
            vec!["result_1".to_string(), "result_2".to_string()]
        );
    }

    #[test]
    fn gc_never_selects_active_results_even_when_over_cap() {
        // AC3 (issue #42): active (non-stale) results are never selected, even
        // when they are older than every stale result or the count is far over.
        let mut ws = WorkingSet::default();
        ws.register_result(result_descriptor("result_1")); // active, oldest
        ws.register_result(result_descriptor("result_2")); // active
        register_stale_result(&mut ws, "result_3"); // stale, youngest
                                                    // 3 results, cap 1 -> overshoot 2, but only 1 stale exists -> just
                                                    // result_3. result_1/result_2 (active) never selected despite being
                                                    // older and the count being 3x the cap.
        assert_eq!(ws.gc_stale_candidates(1), vec!["result_3".to_string()]);
    }

    #[test]
    fn gc_returns_empty_when_no_stale_results_to_reclaim() {
        // Over cap but every result active -> nothing can be reclaimed. The
        // count stays over the soft cap (active is never auto-deleted). This is
        // the safety-valve escape hatch: GC is best-effort, not a hard limit.
        let mut ws = WorkingSet::default();
        ws.register_result(result_descriptor("result_1"));
        ws.register_result(result_descriptor("result_2"));
        ws.register_result(result_descriptor("result_3"));
        assert!(
            ws.gc_stale_candidates(2).is_empty(),
            "no stale results -> nothing to GC even over cap"
        );
    }

    #[test]
    fn gc_excludes_sources_named_like_a_result() {
        // A source whose sanitized name is `result_1` lives in `datasets` but
        // not in `results` -> never counted toward the cap, never selected
        // (mirrors next_result_number's result-set guard).
        let mut ws = WorkingSet::default();
        ws.register(descriptor("result_1")); // a SOURCE named result_1
        register_stale_result(&mut ws, "result_2");
        // 1 actual result (result_2), cap 0 -> overshoot 1 -> only the real
        // result_2 is selected; the source-named result_1 is left registered.
        assert_eq!(ws.gc_stale_candidates(0), vec!["result_2".to_string()]);
        assert!(
            ws.get("result_1").is_some(),
            "source named result_1 is not a reclaim target"
        );
    }

    #[test]
    fn remove_clears_provenance_edge() {
        // AC2 (issue #42): GC reclaims via `remove`, whose contract includes
        // clearing the provenance edge. Without it, a later source delete's
        // cascade would still treat the GC'd result as a dependent. The
        // `is_live_result` guard in `cascade_stale` skips an unregistered name
        // today, so a stale edge is latent cruft rather than an active bug --
        // this test pins the contract so a future `remove` rewrite can't
        // silently drop it. The session-layer GC path (DROP + `remove`) rides
        // on this guarantee for AC2's "lineage entry reclaimed" limb.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("people"));
        ws.register_result(result_descriptor("result_1"));
        let mut deps = HashSet::new();
        deps.insert("people".to_string());
        ws.record_provenance("result_1", deps, LineagePrecision::Precise);
        assert!(
            !ws.dependents_of("people").is_empty(),
            "result_1 depends on people before the remove"
        );
        ws.remove("result_1");
        assert!(
            ws.dependents_of("people").is_empty(),
            "provenance edge cleared -- a GC'd result is no longer a dependent"
        );
    }

    // --- Delete-impact preview (issue #1063) -----------------------------------
    //
    // The delete-confirm dialogs' impact list reads `stale_closure_preview`:
    // the same traversal `cascade_stale` performs, read-only. These tests pin
    // the contract the UI relies on -- preview reach == cascade reach,
    // already-stale results stay out (they keep their first anchor, ADR-0041),
    // and a preview never mutates.

    /// people <- result_1 <- result_2 (chained ripple), orders <- result_3
    /// (independent branch).
    fn ws_with_chained_provenance() -> WorkingSet {
        let mut ws = WorkingSet::default();
        ws.register(descriptor("people"));
        ws.register(descriptor("orders"));
        ws.register_result(result_descriptor("result_1"));
        ws.register_result(result_descriptor("result_2"));
        ws.register_result(result_descriptor("result_3"));
        let mut deps = HashSet::new();
        deps.insert("people".to_string());
        ws.record_provenance("result_1", deps, LineagePrecision::Precise);
        let mut deps = HashSet::new();
        deps.insert("result_1".to_string());
        ws.record_provenance("result_2", deps, LineagePrecision::Precise);
        let mut deps = HashSet::new();
        deps.insert("orders".to_string());
        ws.record_provenance("result_3", deps, LineagePrecision::Precise);
        ws
    }

    #[test]
    fn stale_closure_preview_matches_the_cascade_reach() {
        // Removing "people" must fall result_1 AND result_2 (the ripple) and
        // never result_3 -- and the preview must reach exactly what the
        // cascade marks, since the two share one traversal.
        let ws = ws_with_chained_provenance();
        let mut preview = ws.stale_closure_preview("people");
        preview.sort();

        let mut ws = ws_with_chained_provenance();
        let mut cascade = ws.cascade_stale("people", anchor());
        cascade.sort();
        assert_eq!(
            preview,
            vec!["result_1".to_string(), "result_2".to_string()]
        );
        assert_eq!(preview, cascade, "preview and cascade must share one reach");
    }

    #[test]
    fn stale_closure_preview_excludes_already_stale_results() {
        // An already-stale result keeps its first anchor (ADR-0041): it
        // neither enters the closure nor re-expands it -- result_2 hangs off
        // the stale result_1, so removing "people" marks nothing new through
        // that branch. A live result depending on the removed source directly
        // still enters.
        let mut ws = ws_with_chained_provenance();
        ws.mark_stale("result_1", anchor());
        let mut deps = HashSet::new();
        deps.insert("people".to_string());
        ws.record_provenance("result_3", deps, LineagePrecision::Precise);
        assert_eq!(ws.stale_closure_preview("people"), vec!["result_3"]);
    }

    #[test]
    fn stale_closure_preview_does_not_mutate_the_working_set() {
        // The preview marks nothing -- the cascade that runs afterwards still
        // reaches the full closure, which is what makes the shared traversal
        // safe for the confirm dialog to call before any delete.
        let mut ws = ws_with_chained_provenance();
        let preview = ws.stale_closure_preview("people");
        assert_eq!(preview.len(), 2);
        assert!(ws.stale_results().is_empty(), "a preview marks nothing");
        let mut cascade = ws.cascade_stale("people", anchor());
        cascade.sort();
        assert_eq!(
            cascade,
            vec!["result_1".to_string(), "result_2".to_string()]
        );
    }

    #[test]
    fn stale_closure_preview_is_empty_without_dependents() {
        // No result depends on "ghost" (unknown or edge-less names alike) --
        // the empty closure is the UI's "no results are affected" signal.
        let ws = ws_with_chained_provenance();
        assert!(ws.stale_closure_preview("ghost").is_empty());
    }

    #[test]
    fn stale_impact_preview_lists_display_names_in_ascending_result_order() {
        // The dialogs render the entries verbatim: numeric result order (2
        // before 10 -- string order would put result_10 first) with each
        // display label resolved from the descriptor.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("people"));
        for name in ["result_2", "result_10"] {
            let mut d = result_descriptor(name);
            d.display_name = format!("表 {name}");
            ws.register_result(d);
        }
        let mut deps = HashSet::new();
        deps.insert("people".to_string());
        ws.record_provenance("result_2", deps.clone(), LineagePrecision::Precise);
        ws.record_provenance("result_10", deps, LineagePrecision::Precise);

        assert_eq!(
            ws.stale_impact_preview("people"),
            vec![
                DeleteImpactEntry {
                    reference_name: "result_2".into(),
                    display_name: "表 result_2".into(),
                    conservative: false,
                },
                DeleteImpactEntry {
                    reference_name: "result_10".into(),
                    display_name: "表 result_10".into(),
                    conservative: false,
                },
            ]
        );
    }

    #[test]
    fn stale_impact_preview_is_empty_for_an_unknown_reference() {
        // Lenient by contract: the preview is a read-only convenience for the
        // confirm dialog and never blocks the delete -- the removal path
        // reports NotFound itself.
        let ws = ws_with_chained_provenance();
        assert!(ws.stale_impact_preview("ghost").is_empty());
    }

    // --- Lineage precision and the upstream view (ADR-0159) -------------------

    fn record_conservative(ws: &mut WorkingSet, name: &str) {
        ws.record_provenance(name, HashSet::new(), LineagePrecision::Conservative);
    }

    #[test]
    fn conservative_result_cascades_from_any_source_event() {
        // ADR-0159 D3: a conservative result names no members but is
        // sensitive to every source event, so a removal of an unrelated
        // source still invalidates it -- preview and cascade agree.
        let mut ws = ws_with_chained_provenance();
        record_conservative(&mut ws, "result_3");
        let mut preview = ws.stale_closure_preview("people");
        preview.sort();
        assert_eq!(
            preview,
            vec![
                "result_1".to_string(),
                "result_2".to_string(),
                "result_3".to_string()
            ]
        );
        let mut cascade = ws.cascade_stale("people", anchor());
        cascade.sort();
        assert_eq!(cascade, preview);
        assert_eq!(
            ws.get("result_3").unwrap().stale.as_ref().unwrap().reason,
            StaleReason::Deleted
        );
    }

    #[test]
    fn conservative_result_does_not_fall_backwards_from_a_result_event() {
        // ADR-0159 D3 scopes the conservative fallback to SOURCE events. A
        // conservative upstream result must not be treated as depending on a
        // downstream result: discarding the downstream one would otherwise
        // invalidate its own ancestor.
        let mut ws = WorkingSet::default();
        ws.register(descriptor("people"));
        ws.register_result(result_descriptor("result_1"));
        ws.register_result(result_descriptor("result_2"));
        record_conservative(&mut ws, "result_1");
        let mut deps = HashSet::new();
        deps.insert("result_1".to_string());
        ws.record_provenance("result_2", deps, LineagePrecision::Precise);

        let newly = ws.discard_result("result_2", discard_anchor("result_2"));
        assert_eq!(newly, vec!["result_2"], "only the discard subject falls");
        assert!(
            ws.get("result_1").unwrap().stale.is_none(),
            "the upstream conservative result stays live"
        );

        // A source deletion still reaches it (the safety direction).
        assert!(ws
            .cascade_stale("people", anchor())
            .contains(&"result_1".to_string()));
    }

    #[test]
    fn stale_impact_preview_marks_conservative_entries() {
        let mut ws = ws_with_chained_provenance();
        record_conservative(&mut ws, "result_3");
        let entries = ws.stale_impact_preview("people");
        let by_name = |name: &str| {
            entries
                .iter()
                .find(|e| e.reference_name == name)
                .expect("entry present")
        };
        assert!(by_name("result_3").conservative, "conservative inference");
        assert!(!by_name("result_1").conservative, "precise edge");
    }

    #[test]
    fn remove_clears_reverse_edges_pointing_at_the_removed_member() {
        // ADR-0159 D5: removal clears other results' edges to the name, so
        // the graph holds no dangling reference.
        let mut ws = ws_with_chained_provenance();
        ws.remove("people").expect("people registered");
        let edge = ws
            .provenance_map()
            .remove("result_1")
            .expect("result_1 edge");
        assert!(!edge.deps.contains("people"));
        assert!(ws.stale_closure_preview("people").is_empty());
    }

    #[test]
    fn lineage_view_shows_direct_and_transitive_dependencies() {
        let ws = ws_with_chained_provenance();
        let view = ws.lineage_view("result_2").expect("result_2 registered");
        assert_eq!(view.precision, LineagePrecision::Precise);
        assert_eq!(view.upstream.len(), 1);
        let result_1 = &view.upstream[0];
        assert_eq!(result_1.reference_name, "result_1");
        assert_eq!(result_1.kind, LineageKind::Result);
        assert_eq!(result_1.upstream.len(), 1);
        assert_eq!(result_1.upstream[0].reference_name, "people");
        assert_eq!(result_1.upstream[0].kind, LineageKind::Source);
    }

    #[test]
    fn lineage_view_terminates_a_conservative_result_with_a_sentinel() {
        let mut ws = ws_with_chained_provenance();
        record_conservative(&mut ws, "result_2");
        let view = ws.lineage_view("result_2").expect("registered");
        assert_eq!(view.precision, LineagePrecision::Conservative);
        assert_eq!(view.upstream.len(), 1);
        assert_eq!(view.upstream[0].kind, LineageKind::ConservativeSentinel);
        assert!(view.upstream[0].upstream.is_empty(), "sentinel is a leaf");
    }

    #[test]
    fn lineage_view_carries_the_invalidating_anchor_as_a_ghost() {
        // A deleted source is gone from the graph (D5), so the read-only
        // ghost is derived from the stale anchor rather than a dangling edge.
        let mut ws = ws_with_chained_provenance();
        ws.cascade_stale(
            "people",
            StaleAnchor {
                reference_name: "people".into(),
                display_name: "people".into(),
                reason: StaleReason::Deleted,
                at_seq: None,
            },
        );
        ws.remove("people").expect("people registered");
        // Root result_2 -> transitive result_1, which was invalidated by the
        // now-deleted source. The removed name has no reverse edge, so the
        // ghost is derived from result_1's anchor.
        let view = ws.lineage_view("result_2").expect("registered");
        assert_eq!(view.upstream.len(), 1);
        let result_1 = &view.upstream[0];
        assert_eq!(result_1.reference_name, "result_1");
        assert_eq!(result_1.upstream.len(), 1);
        let ghost = &result_1.upstream[0];
        assert_eq!(ghost.kind, LineageKind::Ghost);
        assert_eq!(ghost.reference_name, "people");
        assert_eq!(
            ghost
                .invalidated_by
                .as_ref()
                .expect("anchor carried")
                .reason,
            StaleReason::Deleted
        );
        assert!(ghost.upstream.is_empty(), "a ghost is a read-only leaf");
    }

    #[test]
    fn lineage_view_keeps_a_replaced_source_as_a_live_leaf() {
        // Replaced, not deleted (ADR-0159 D6): the source still exists under
        // the same reference name, so it stays a live source leaf -- never a
        // ghost -- and the invalidated intermediate result keeps its own
        // "updated" anchor rather than pushing a same-name ghost child.
        let mut ws = ws_with_chained_provenance();
        ws.cascade_stale(
            "people",
            StaleAnchor {
                reference_name: "people".into(),
                display_name: "people".into(),
                reason: StaleReason::Replaced,
                at_seq: None,
            },
        );
        // The replacement swaps the descriptor but keeps the name
        // registered -- the source's return is the proof of liveness.
        assert!(ws.replace(descriptor("people")));
        let view = ws.lineage_view("result_2").expect("registered");
        assert_eq!(view.upstream.len(), 1);
        let result_1 = &view.upstream[0];
        assert_eq!(result_1.kind, LineageKind::Result);
        assert_eq!(
            result_1
                .invalidated_by
                .as_ref()
                .expect("marker kept on the result")
                .reason,
            StaleReason::Replaced
        );
        // Exactly one child, a live source -- the same-name ghost never
        // appears alongside it.
        assert_eq!(result_1.upstream.len(), 1);
        assert_eq!(result_1.upstream[0].kind, LineageKind::Source);
        assert_eq!(result_1.upstream[0].reference_name, "people");
        assert!(result_1.upstream[0].invalidated_by.is_none());
    }

    #[test]
    fn an_unrecorded_result_cascades_like_a_conservative_one() {
        // A registered result with NO recorded edge degrades to conservative
        // (provenance_precision); dependents_of walks the result registry,
        // not the edge map, so the degrade reaches cascade and preview alike
        // -- never a silent "precise, no dependencies" blind spot.
        let mut ws = ws_with_chained_provenance();
        ws.provenance.remove("result_1");
        // Removing "orders" hits result_3 (recorded dep) AND the unrecorded
        // result_1 (conservative degrade), whose ripple pulls result_2.
        let mut preview = ws.stale_closure_preview("orders");
        preview.sort();
        assert_eq!(
            preview,
            vec![
                "result_1".to_string(),
                "result_2".to_string(),
                "result_3".to_string()
            ]
        );
        let entry = ws
            .stale_impact_preview("orders")
            .into_iter()
            .find(|e| e.reference_name == "result_1")
            .expect("unrecorded result listed");
        assert!(entry.conservative, "labeled as an inference");
    }

    // --- Result discard (issue #1712, ADR-0158) -------------------------------
    //
    // Discard soft-invalidates the result itself and its downstream results:
    // descriptors and rows stay, tool references and the LLM window drop it,
    // and GC may reclaim it later. The self-mark is the one difference from a
    // source delete, whose subject leaves the set.

    fn discard_anchor(reference_name: &str) -> StaleAnchor {
        StaleAnchor {
            reference_name: reference_name.into(),
            display_name: reference_name.into(),
            reason: StaleReason::Discarded,
            at_seq: None,
        }
    }

    #[test]
    fn discard_marks_self_and_downstream_stale_keeping_the_rows() {
        // people <- result_1 <- result_2, independent result_3. Discarding
        // result_1 stales result_1 AND result_2, never result_3, and every
        // descriptor stays registered (the history row and detail face remain).
        let mut ws = ws_with_chained_provenance();

        let mut newly_stale = ws.discard_result("result_1", discard_anchor("result_1"));
        newly_stale.sort();
        assert_eq!(
            newly_stale,
            vec!["result_1".to_string(), "result_2".to_string()]
        );

        assert!(ws.get("result_1").is_some(), "the discarded row stays");
        assert!(ws.get("result_2").is_some(), "a downstream row stays");
        assert!(ws.get("result_3").is_some(), "an unrelated result stays");
        assert_eq!(
            ws.get("result_1").unwrap().stale.as_ref().unwrap().reason,
            StaleReason::Discarded
        );
        assert_eq!(
            ws.get("result_2").unwrap().stale.as_ref().unwrap().reason,
            StaleReason::Discarded
        );
        assert!(
            ws.get("result_3").unwrap().stale.is_none(),
            "an unrelated result is untouched"
        );

        // Tool-reference face and LLM-window face both key off stale.
        assert!(ws.resolve_readable("result_1", "read").is_err());
        let mut stale = ws.stale_results();
        stale.sort();
        assert_eq!(stale, vec!["result_1".to_string(), "result_2".to_string()]);
    }

    #[test]
    fn discard_keeps_an_already_stale_results_first_anchor() {
        // ADR-0041: the first invalidating event is the truth. A result already
        // staled by a source delete is not re-anchored by a later discard, and
        // an already-stale downstream is not re-reported.
        let mut ws = ws_with_chained_provenance();
        ws.cascade_stale("people", anchor()); // Deleted: result_1 + result_2

        let newly_stale = ws.discard_result("result_1", discard_anchor("result_1"));
        assert!(newly_stale.is_empty(), "both were already stale");
        let result_1 = ws.get("result_1").unwrap();
        assert_eq!(
            result_1.stale.as_ref().unwrap().reason,
            StaleReason::Deleted,
            "the first anchor wins"
        );
    }

    #[test]
    fn discard_makes_the_result_gc_eligible() {
        // The descriptor stays in `results` (unlike remove), now stale -- so
        // ADR-0013's stale-only GC sees it as a reclaim candidate.
        let mut ws = ws_with_chained_provenance();
        ws.discard_result("result_1", discard_anchor("result_1"));

        // 3 results, cap 2 -> overshoot 1 -> reclaim the oldest stale
        // (result_1).
        assert_eq!(ws.gc_stale_candidates(2), vec!["result_1".to_string()]);
    }
}
