//! Atomic `recipe.json` file IO (ADR-0034/0035): every per-turn persistence write
//! is a temp-file + rename whole-file rewrite, so a crash mid-write never
//! leaves a corrupt recipe (it leaves either the prior complete recipe or
//! the next complete one -- never a half-written file). The temp file lands
//! in the SAME directory as the target so the rename is intra-volume (atomic
//! on NTFS / POSIX local filesystems).
//!
//! The recipe is small text, so a whole-file rewrite per terminal turn is
//! the KISS choice (ADR-0034 explicitly defers journaling). Resume reads
//! the file back and verifies `format_version` before touching any source
//! (ADR-0036 honest-refuse on a higher version).

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::persistence::migration::{migrate_to_v7, split_v7_to_v8};
use crate::persistence::recipe::{Recipe, RECIPE_FORMAT_VERSION};
use crate::persistence::transcript::{
    read_transcript, transcript_path_for, write_transcript_atomic, TranscriptEntry,
    TranscriptError, TranscriptLine,
};

use serde_json::Value;

/// Suffix appended to the target file name for the temp file. Same directory
/// as the target so the `rename` is intra-volume (atomic). The temp file is
/// overwritten each save -- truncated on the Default face, removed and
/// recreated on the Private face (mode() only applies at creation, so a
/// stale temp carrying a wider mode must not be reused) -- never appended
/// to.
const TMP_SUFFIX: &str = ".tmp";

/// Why a save failed. Every failure leaves the prior recipe file (if any)
/// untouched: a serialize error happens before any IO; an IO or rename
/// failure leaves the temp file behind but the target unchanged. The temp
/// is best-effort cleaned up on a rename failure. `AlreadyOpen` is the
/// ADR-0035 Decision 3 single-writer refusal -- the canonical path is already held
/// by another Session in this process, so the save never touches the file.
///
/// Crosses IPC serde-structured (issue #120): `#[serde(tag = "kind", content =
/// "data")]`, the adjacently-tagged shape the rest of the wire contract uses.
/// Returned by the `take_persist_error` command as `Option<SaveError>` so the
/// frontend narrows on `kind` and renders a locale message; the `data` strings
/// (io/serde/rename detail, the AlreadyOpen path) ride the technical-details
/// fold. ADR-0029: the save path never touches the API key, so the detail is
/// safe to surface. The hand-written `Display` below stays Rust-log-only.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum SaveError {
    Serialize(String),
    Io(String),
    Rename(String),
    /// ADR-0035 Decision 3 / issue #50: the canonical `recipe.json` path is already held
    /// open by another Session in this process. The save is refused BEFORE
    /// any IO so the existing file is never clobbered. Carries the canonical
    /// path so the UI can name exactly which file is double-open.
    AlreadyOpen(PathBuf),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            // Artifact-neutral wording: the atomic-write protocol serves
            // both recipes and the organization sidecar, so the message
            // must not name `recipe.json` for a failed `index.json` write.
            Self::Serialize(d) => write!(f, "serialize failed: {d}"),
            Self::Io(d) => write!(f, "write temp file failed: {d}"),
            Self::Rename(d) => write!(f, "replace failed: {d}"),
            Self::AlreadyOpen(p) => {
                write!(
                    f,
                    "the recipe file is already open in this process: {}",
                    p.display()
                )
            }
        }
    }
}
impl std::error::Error for SaveError {}

/// Why a read failed. `VersionMismatch` is the ADR-0036 honest-refuse case:
/// a file made by a newer app must not be silently mis-parsed. `Migration`
/// preserves the typed [`MigrationError`] so a failing transform names its
/// field/gap instead of flattening to a string at this boundary.
///
/// Crosses IPC serde-structured (issue #120): `#[serde(tag = "kind", content =
/// "data")]`, the adjacently-tagged shape the rest of the wire contract uses.
/// Nests inside `ResumeError::Load` (the `open_recipe` command's typed reject),
/// so the frontend recurses `ResumeError::Load.data.kind` to render the
/// version-mismatch "please upgrade" hint or the io/parse/migration detail.
/// Distinct from [`crate::model::LoadError`] (the ingest error). The
/// hand-written `Display` below stays Rust-log-only.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum LoadError {
    Io(String),
    Parse(String),
    /// ADR-0036: a higher format_version means a newer app made the file. The
    /// honest answer is "please upgrade" (ADR-0017 capability boundary at the
    /// format layer) -- never a heuristic guess at the new layout.
    VersionMismatch {
        found: u32,
        supported: u32,
    },
    /// ADR-0036 forward migration failed: the file's `format_version` is below
    /// the current app's, but a per-version transform rejected the shape (a
    /// missing/ill-typed field, or a gap in the migration chain -- no
    /// transform registered for the source version). Carries the typed error
    /// so the UI can name the failing step rather than a flattened string.
    Migration(crate::persistence::migration::MigrationError),
}

impl From<crate::persistence::migration::MigrationError> for LoadError {
    fn from(e: crate::persistence::migration::MigrationError) -> Self {
        Self::Migration(e)
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Io(d) => write!(f, "read recipe.json failed: {d}"),
            Self::Parse(d) => write!(f, "parse recipe.json failed: {d}"),
            Self::VersionMismatch { found, supported } => write!(
                f,
                "this recipe.json was made by a newer app (format_version={found}); \
                 current app supports only {supported}, please upgrade"
            ),
            // Delegate to MigrationError's Display (names the failing step /
            // field) -- preserve the typed error instead of flattening.
            Self::Migration(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for LoadError {}

/// The temp-file path for a target (same directory, name + TMP_SUFFIX).
/// Public so a caller / test can locate a stale temp after a simulated
/// mid-write crash.
pub fn temp_path_for(target: &Path) -> Option<PathBuf> {
    let file_name = target.file_name()?.to_str()?;
    Some(target.with_file_name(format!("{file_name}{TMP_SUFFIX}")))
}

/// Which permissions face an atomic write takes (issue #1348). The repo
/// convention for "pick a face" is an enum (cf. `ProbeKind`, `SaveError`)
/// so call sites self-document instead of passing a bare bool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritePerms {
    /// Mode-at-creation privacy (issue #1341: files that may carry plaintext
    /// keys): 0600 at temp-open time on Unix, so the final file never exists
    /// with wider perms -- not even in the create->chmod window a post-hoc
    /// permissions pass would leave open. Windows user-profile files already
    /// carry an owner-private default ACL, so no special-casing there.
    Private,
    /// Plain `File::create` posture: umask default on Unix (cache sidecars
    /// and other non-secret artifacts).
    Default,
}

/// Why the shared atomic-write core failed. Two failure sites only: the
/// temp-file stage (create/write/fsync) and the rename stage. Either way the
/// prior target is untouched; a rename failure best-effort removes the temp.
/// Domain errors (`SaveError`, app-config's `WriteError`) map the two
/// variants losslessly via `From`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomicWriteError {
    Io(String),
    Rename(String),
}

impl std::fmt::Display for AtomicWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Io(d) => write!(f, "write temp file failed: {d}"),
            Self::Rename(d) => write!(f, "replace failed: {d}"),
        }
    }
}
impl std::error::Error for AtomicWriteError {}

impl From<AtomicWriteError> for SaveError {
    fn from(e: AtomicWriteError) -> Self {
        match e {
            AtomicWriteError::Io(d) => SaveError::Io(d),
            AtomicWriteError::Rename(d) => SaveError::Rename(d),
        }
    }
}

/// The shared atomic-write core (issue #1348): write `contents` to
/// `<target>.tmp` in the same directory, `fsync`, then rename over the
/// target. The rename is atomic on the same volume; a crash before rename
/// leaves the prior target intact and a stale temp behind (overwritten on
/// the next write). Does NOT create parent directories -- each caller's
/// directory contract stays what it was. Zero-dependency on purpose (std +
/// serde only): the persistence crate split lifts this file whole.
pub fn write_str_atomic(
    target: &Path,
    contents: &str,
    perms: WritePerms,
) -> Result<(), AtomicWriteError> {
    let tmp = temp_path_for(target)
        .ok_or_else(|| AtomicWriteError::Io("could not derive temp file path".into()))?;

    {
        #[cfg(unix)]
        let mut file = if matches!(perms, WritePerms::Private) {
            // mode() only applies when the open creates the file; a stale
            // temp from an older build may carry a wider mode, so drop it
            // first and guarantee a fresh 0600 create.
            let _ = fs::remove_file(&tmp);
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
        } else {
            std::fs::File::create(&tmp)
        }
        .map_err(|e| AtomicWriteError::Io(e.to_string()))?;
        #[cfg(not(unix))]
        let mut file = {
            // The default ACL on Windows user-profile files is already
            // owner-private; the perms face needs no special-casing.
            let _ = perms;
            std::fs::File::create(&tmp)
        }
        .map_err(|e| AtomicWriteError::Io(e.to_string()))?;
        file.write_all(contents.as_bytes())
            .map_err(|e| AtomicWriteError::Io(e.to_string()))?;
        // fsync the data before the rename so a crash right after the rename
        // never leaves a 0-byte / partially-flushed target. Best-effort on
        // platforms where fsync is a no-op for some FS.
        file.sync_all()
            .map_err(|e| AtomicWriteError::Io(e.to_string()))?;
    }

    if let Err(e) = fs::rename(&tmp, target) {
        // Clean up the temp so it doesn't pile up across saves; the target is
        // untouched (the rename never happened). A failed remove here is
        // swallowed -- it would mask the real (rename) failure.
        let _ = fs::remove_file(&tmp);
        return Err(AtomicWriteError::Rename(e.to_string()));
    }
    Ok(())
}

/// Write any JSON-serializable document atomically (recipes and the
/// organization sidecar share this crash-posture): serialize to JSON
/// (pretty, for human-readable artifacts and git-friendly diffs), then one
/// ride on the shared atomic-write core.
pub fn save_atomic<T: serde::Serialize>(target: &Path, value: &T) -> Result<(), SaveError> {
    // pretty + sorted keys is unnecessary (serde_json::to_string_pretty keeps
    // struct order, which is stable), so plain pretty suffices and reads
    // cleanly in a text editor / git diff.
    let json =
        serde_json::to_string_pretty(value).map_err(|e| SaveError::Serialize(e.to_string()))?;
    write_str_atomic(target, &json, WritePerms::Default).map_err(SaveError::from)
}

/// Read a recipe, routing on `format_version` (ADR-0036 Decision 1). The file
/// is parsed to [`Value`] BEFORE the typed deserialize so an older shape can be
/// reshaped first: equal (v8) -> deserialize directly; lower (v0..v7) ->
/// forward-migrate to v7 via [`migrate_to_v7`] and split in memory into the
/// v8 recipe + transcript pair via [`split_v7_to_v8`] (ADR-0163 D5), returning
/// the recipe and discarding the in-memory transcript rows; higher -> honest
/// refuse. A missing or non-numeric `format_version` is an honest Parse error
/// -- the field is mandatory on every v1+ recipe.json.
///
/// The forward-migrate path returns the recipe in memory; persistence of the
/// migrated shape lands on the next normal auto-write / header write (ADR-0163
/// D5 lazy upgrade), so `read_recipe` itself stays side-effect free and never
/// touches `transcript.jsonl`.
pub fn read_recipe(path: &Path) -> Result<Recipe, LoadError> {
    Ok(read_recipe_document(path)?.recipe)
}

/// The recipe plus, when the file was pre-v8, the in-memory migrated
/// transcript rows needed by the lazy v7 -> v8 upgrade (ADR-0163 D5). `None`
/// means the file is already a v8 recipe and the caller must not expect a
/// migration transcript.
pub struct RecipeDocument {
    pub recipe: Recipe,
    pub legacy_transcript: Option<Vec<TranscriptLine>>,
    /// The `format_version` the file carried (before any in-memory
    /// migration). Lets `read_session` distinguish a v7 lazy-upgrade
    /// document from an older v0..v6 file that still migrates eagerly at
    /// resume (ADR-0036 / ADR-0163 D5).
    pub source_format_version: u32,
}

/// Read a recipe document and route on `format_version` (see [`read_recipe`]).
pub fn read_recipe_document(path: &Path) -> Result<RecipeDocument, LoadError> {
    let text = fs::read_to_string(path).map_err(|e| LoadError::Io(e.to_string()))?;
    let value: Value = serde_json::from_str(&text).map_err(|e| LoadError::Parse(e.to_string()))?;
    let raw = value
        .get("format_version")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| LoadError::Parse("format_version missing or non-numeric".into()))?;
    // Reject an out-of-range version instead of truncating with `as u32`: a
    // hand-edited file with format_version > u32::MAX would wrap and route
    // to a wrong branch (e.g. 2^32+1 -> 1 -> treated as current, bypassing
    // the honest-refuse). External input -- ADR-0034 / ADR-0036 never silent.
    let version = u32::try_from(raw)
        .map_err(|_| LoadError::Parse(format!("format_version out of u32 range: {raw}")))?;
    if version > RECIPE_FORMAT_VERSION {
        return Err(LoadError::VersionMismatch {
            found: version,
            supported: RECIPE_FORMAT_VERSION,
        });
    }
    let (recipe, legacy_transcript) = if version < RECIPE_FORMAT_VERSION {
        // `?` lifts MigrationError into LoadError::Migration via From,
        // preserving the typed error (ADR-0036) instead of flattening to a
        // Parse string at this boundary.
        let v7 = migrate_to_v7(value, version)?;
        let (recipe, lines) = split_v7_to_v8(v7)?;
        (recipe, Some(lines))
    } else {
        let recipe: Recipe =
            serde_json::from_value(value).map_err(|e| LoadError::Parse(e.to_string()))?;
        (recipe, None)
    };
    validate_recipe(&recipe)?;
    Ok(RecipeDocument {
        recipe,
        legacy_transcript,
        source_format_version: version,
    })
}

/// Parse-time structural validation shared by every read path: unique source
/// reference names, unique `turns` `turn_seq` keys (a duplicated key would
/// make the transcript join ambiguous), and unique promotion `reference_name`
/// across `turns`. A hand-edited / corrupted recipe.json is external input,
/// so all three surface as honest parse errors.
fn validate_recipe(recipe: &Recipe) -> Result<(), LoadError> {
    let mut seen = HashSet::new();
    for src in &recipe.sources {
        if !seen.insert(&src.reference_name) {
            return Err(LoadError::Parse(format!(
                "duplicate source reference name: {}",
                src.reference_name
            )));
        }
    }
    let mut seen_seq = HashSet::new();
    let mut seen_results = HashSet::new();
    for turn in &recipe.turns {
        if !seen_seq.insert(turn.turn_seq) {
            return Err(LoadError::Parse(format!(
                "duplicate turn_seq in recipe turns: {}",
                turn.turn_seq
            )));
        }
        for promotion in &turn.promotions {
            if !seen_results.insert(&promotion.reference_name) {
                return Err(LoadError::Parse(format!(
                    "duplicate result reference name in recipe turns: {}",
                    promotion.reference_name
                )));
            }
        }
    }
    Ok(())
}

/// A session loaded from its `recipe.json` + `transcript.jsonl` pair, or from
/// a v7 single-file recipe migrated in memory (ADR-0163 D5).
#[derive(Debug)]
pub struct LoadedSession {
    pub recipe: Recipe,
    pub transcript: Vec<TranscriptLine>,
    /// `true` when the file on disk is a pre-v8 single-file recipe: the
    /// transcript rows are in-memory only and a persistence write upgrades
    /// the layout (transcript atomically first, then recipe).
    pub legacy_v7: bool,
    /// `true` when that pre-v8 file is exactly v7: resume does NOT rewrite it
    /// on open; the layout upgrade waits for the next real persistence write
    /// (terminal event / header edit, ADR-0163 D5). Older v0..v6 files keep
    /// ADR-0036's eager post-resume migrate-and-persist.
    pub lazy_upgrade: bool,
    /// Byte size of the committed transcript prefix on disk (0 for legacy).
    pub committed_bytes: u64,
    /// `true` when the v8 transcript file carried an uncommitted tail past
    /// `recipe.last_seq`; the next write truncates it before appending.
    pub has_uncommitted_tail: bool,
}

/// Read a full session: the recipe document plus (for v8) its transcript
/// validated against `recipe.last_seq`, or (for v7) the in-memory split.
/// `recipe.json` is read first because it is the sole version authority.
pub fn read_session(path: &Path) -> Result<LoadedSession, LoadError> {
    let doc = read_recipe_document(path)?;
    if let Some(transcript) = doc.legacy_transcript {
        return Ok(LoadedSession {
            recipe: doc.recipe,
            transcript,
            legacy_v7: true,
            lazy_upgrade: doc.source_format_version
                == crate::persistence::migration::LAST_SINGLE_FILE_FORMAT_VERSION,
            committed_bytes: 0,
            has_uncommitted_tail: false,
        });
    }
    let transcript_path = transcript_path_for(path);
    let loaded = read_transcript(&transcript_path, doc.recipe.last_seq).map_err(|e| match e {
        TranscriptError::Io(d) | TranscriptError::Missing(d) => LoadError::Io(d),
        TranscriptError::Parse(d) | TranscriptError::Corrupt(d) => LoadError::Parse(d),
    })?;
    validate_turn_join(&doc.recipe, &loaded.lines)?;
    Ok(LoadedSession {
        recipe: doc.recipe,
        transcript: loaded.lines,
        legacy_v7: false,
        lazy_upgrade: false,
        committed_bytes: loaded.committed_bytes,
        has_uncommitted_tail: loaded.has_uncommitted_tail,
    })
}

/// Validate the `recipe.turns` -> transcript join (ADR-0163 D3): every
/// recorded promotion chain must point at a real transcript `Turn` row; a
/// dangling `turn_seq` is corruption, not a silent drop.
fn validate_turn_join(recipe: &Recipe, lines: &[TranscriptLine]) -> Result<(), LoadError> {
    for turn in &recipe.turns {
        let found = lines.iter().any(|line| {
            line.seq == turn.turn_seq && matches!(line.entry, TranscriptEntry::Turn(_))
        });
        if !found {
            return Err(LoadError::Parse(format!(
                "recipe turns entry turn_seq={} has no matching transcript Turn row",
                turn.turn_seq
            )));
        }
    }
    Ok(())
}

/// Persist a recipe read for a header-only edit (rename, ADR-0163 D4/D5): a
/// pre-v8 document upgrades lazily -- the migrated transcript is written
/// atomically first (temp + rename), then the recipe is atomically rewritten
/// as v8; a v8 document rewrites only `recipe.json` (no seq consumed, no
/// transcript append). `legacy_transcript` is `Some` iff the document was
/// pre-v8.
pub fn write_recipe_header(
    path: &Path,
    recipe: &Recipe,
    legacy_transcript: Option<&[TranscriptLine]>,
) -> Result<(), SaveError> {
    if let Some(lines) = legacy_transcript {
        let transcript_path = transcript_path_for(path);
        write_transcript_atomic(&transcript_path, lines).map_err(SaveError::Io)?;
    }
    save_atomic(path, recipe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RectifyProvenance, SourceKind};
    use crate::persistence::recipe::{RecipePromotion, RecipeTurnPromotions, SourceRef};

    fn sample_recipe(name: &str) -> Recipe {
        // Review H7 (issue #55): construct via the invariant-validating
        // build() -- the format_version field is now private, so struct-literal
        // construction from outside the recipe module is impossible.
        Recipe::build(
            name.into(),
            vec![SourceRef {
                reference_name: "people".into(),
                display_name: "people".into(),
                source_path: "/data/people.csv".into(),
                relative_path: None,
                rectify: RectifyProvenance::NotApplicable,
                fingerprint: "fp".into(),
                reader: None,
                source_kind: SourceKind::File,
            }],
            vec![RecipeTurnPromotions {
                turn_seq: 1,
                promotions: vec![RecipePromotion {
                    reference_name: "result_1".into(),
                    display_name: "result_1".into(),
                    sql: "SELECT 1".into(),
                    stale: None,
                }],
            }],
        )
        .expect("sample_recipe satisfies Recipe::build invariants")
        .with_last_seq(1)
    }

    #[test]
    fn save_then_read_round_trips() {
        // ADR-0034: write a recipe, read it back, get the same recipe -- the
        // recipe.json is a faithful portable document of the working set.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recipe.json");
        let recipe = sample_recipe("round-trip");
        save_atomic(&path, &recipe).expect("save");
        let back = read_recipe(&path).expect("read");
        assert_eq!(back, recipe);
    }

    #[test]
    fn save_leaves_no_temp_file_behind() {
        // ADR-0034 atomic write: a successful save renames the temp over the
        // target, so no `.tmp` litters the directory (a stale temp would pile
        // up across saves without this).
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recipe.json");
        save_atomic(&path, &sample_recipe("clean")).expect("save");
        let tmp = temp_path_for(&path).expect("temp path");
        assert!(!tmp.exists(), "temp file must not linger after save");
        assert!(path.exists(), "target file exists");
    }

    #[test]
    fn save_overwrites_an_existing_file_atomically() {
        // ADR-0034 per-turn rewrite: each terminal turn rewrites the whole
        // file. A second save on the same path replaces the first recipe
        // entirely (not appended, not merged).
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recipe.json");
        save_atomic(&path, &sample_recipe("first")).expect("save 1");
        save_atomic(&path, &sample_recipe("second")).expect("save 2");
        let back = read_recipe(&path).expect("read");
        assert_eq!(back.session_name, "second");
    }

    #[test]
    fn read_refuses_a_higher_format_version() {
        // ADR-0036 honest-refuse: a file made by a newer app (higher
        // format_version) must NOT be silently mis-parsed. The error names
        // both versions so the user understands they must upgrade.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("future.json");
        // Hand-write a recipe whose format_version is ahead of v1.
        let future = format!(
            "{{\"format_version\":{future},\"session_name\":\"x\",\"sources\":[],\"history\":[]}}",
            future = RECIPE_FORMAT_VERSION + 1
        );
        fs::write(&path, &future).expect("write");
        match read_recipe(&path) {
            Err(LoadError::VersionMismatch { found, supported }) => {
                assert_eq!(found, RECIPE_FORMAT_VERSION + 1);
                assert_eq!(supported, RECIPE_FORMAT_VERSION);
            }
            other => panic!("expected VersionMismatch, got {other:?}"),
        }
    }

    #[test]
    fn read_surfaces_a_corrupt_file_as_parse_error() {
        // ADR-0036 / ADR-0017 honest-degrade: a file that is not a valid recipe
        // surfaces as a parse error, not a silent empty recipe.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("broken.json");
        fs::write(&path, b"not json {").expect("write");
        assert!(matches!(read_recipe(&path), Err(LoadError::Parse(_))));
    }

    #[test]
    fn read_recipe_migrates_a_lower_version_to_current() {
        // ADR-0036 forward migration: a file whose format_version is BELOW the
        // current app version is reshaped through the migration pipeline and
        // returned as a current-version Recipe -- not refused. Uses the
        // synthetic v0 shape (sources missing display_name; outcome carries
        // the legacy outcome_kind discriminator) so both migration kinds are
        // exercised at the read boundary.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("v0.json");
        let v0 = serde_json::json!({
            "format_version": 0,
            "session_name": "v0 分析",
            "sources": [{
                "reference_name": "people",
                "source_path": "/data/people.csv",
                "fingerprint": "fp",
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
            "active": "result_1",
        });
        fs::write(&path, serde_json::to_string(&v0).unwrap()).expect("write");

        let recipe = read_recipe(&path).expect("migrated read");
        assert_eq!(recipe.format_version(), RECIPE_FORMAT_VERSION);
        assert_eq!(
            recipe.sources[0].display_name, "people",
            "default display_name filled by the v0->v1 transform",
        );
        // The outcome discriminator was renamed so the Materialized variant
        // deserialized; the v7 split moved the promotion chain to `turns`.
        assert_eq!(recipe.last_seq, 1, "one kept history entry -> seq 1");
        assert_eq!(recipe.turns.len(), 1);
        assert_eq!(recipe.turns[0].turn_seq, 1);
        assert_eq!(recipe.turns[0].promotions.len(), 1);
        assert_eq!(recipe.turns[0].promotions[0].reference_name, "result_1");
    }

    #[test]
    fn read_recipe_rejects_duplicate_promotion_reference_names() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recipe.json");
        let dup = serde_json::json!({
            "format_version": RECIPE_FORMAT_VERSION,
            "session_name": "dup",
            "sources": [],
            "last_seq": 2,
            "turns": [
                {"turn_seq": 1, "promotions": [
                    {"reference_name": "result_1", "display_name": "result_1", "sql": "SELECT 1"}
                ]},
                {"turn_seq": 2, "promotions": [
                    {"reference_name": "result_1", "display_name": "result_1", "sql": "SELECT 2"}
                ]}
            ]
        });
        fs::write(&path, serde_json::to_string(&dup).unwrap()).expect("write");
        match read_recipe(&path) {
            Err(LoadError::Parse(msg)) => {
                assert!(msg.contains("duplicate result reference name"), "{msg}")
            }
            other => panic!("expected honest duplicate parse error, got {other:?}"),
        }
    }

    #[test]
    fn read_session_loads_a_v8_pair_and_reports_clean_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recipe.json");
        let recipe = sample_recipe("pair");
        let line = TranscriptLine::new(
            1,
            Some(1234),
            TranscriptEntry::turn_from(crate::persistence::recipe::RecipeTurn::without_audit(
                "q",
                crate::persistence::recipe::RecipeOutcome::Materialized {
                    promotions: Vec::new(),
                    body: None,
                    assumption: None,
                },
            )),
        );
        save_atomic(&path, &recipe).expect("save recipe");
        write_transcript_atomic(&transcript_path_for(&path), std::slice::from_ref(&line))
            .expect("save transcript");
        let loaded = read_session(&path).expect("read session");
        assert!(!loaded.legacy_v7);
        assert!(!loaded.has_uncommitted_tail);
        assert_eq!(loaded.transcript, vec![line]);
        assert_eq!(loaded.recipe, recipe);
    }

    #[test]
    fn read_session_migrates_a_v7_file_in_memory_without_touching_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recipe.json");
        let v7 = serde_json::json!({
            "format_version": 7,
            "session_name": "legacy",
            "sources": [],
            "history": [
                {"entry": "Skill", "data": {"kind": "Mount", "name": "sql-coach"}},
                {"entry": "Turn", "data": {
                    "question": "q",
                    "outcome": {"kind": "Materialized", "data": {
                        "promotions": [{
                            "reference_name": "result_1",
                            "display_name": "result_1",
                            "sql": "SELECT 1"
                        }],
                        "body": "ok"
                    }}
                }},
                {"entry": "Source", "data": {
                    "kind": "Added", "reference_name": "people", "display_name": "people"
                }}
            ]
        });
        let original = serde_json::to_string_pretty(&v7).unwrap();
        fs::write(&path, &original).expect("write v7");

        let loaded = read_session(&path).expect("v7 session reads");
        assert!(loaded.legacy_v7, "pre-v8 file flagged for lazy upgrade");
        assert_eq!(loaded.recipe.last_seq, 2, "Skill dropped, two entries kept");
        assert_eq!(loaded.recipe.turns.len(), 1);
        assert_eq!(loaded.recipe.turns[0].turn_seq, 1);
        assert_eq!(loaded.transcript.len(), 2);
        assert_eq!(loaded.transcript[0].seq, 1);
        assert_eq!(
            loaded.transcript[0].ts, None,
            "migrated rows honest-degrade ts"
        );
        assert!(matches!(
            loaded.transcript[1].entry,
            TranscriptEntry::Source(_)
        ));
        // Opening never rewrites the file nor creates a transcript.
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!transcript_path_for(&path).exists());
    }

    #[test]
    fn read_session_rejects_a_transcript_with_a_missing_committed_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recipe.json");
        let recipe = sample_recipe("missing-row");
        save_atomic(&path, &recipe).expect("save recipe");
        // recipe declares last_seq=1 but transcript.jsonl is absent.
        match read_session(&path) {
            Err(LoadError::Io(_)) => {}
            other => panic!("expected honest missing-transcript error, got {other:?}"),
        }
    }

    #[test]
    fn read_session_rejects_a_dangling_turns_turn_seq() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recipe.json");
        let recipe = sample_recipe("dangling");
        save_atomic(&path, &recipe).expect("save recipe");
        // Committed transcript row is a Source, not a Turn for turn_seq=1.
        let line = TranscriptLine::new(
            1,
            None,
            TranscriptEntry::Source(crate::model::SourceLifecycleEvent {
                kind: crate::model::SourceLifecycleKind::Added,
                reference_name: "people".into(),
                display_name: "people".into(),
                source: None,
            }),
        );
        write_transcript_atomic(&transcript_path_for(&path), &[line]).expect("save transcript");
        match read_session(&path) {
            Err(LoadError::Parse(msg)) => assert!(msg.contains("turn_seq=1"), "{msg}"),
            other => panic!("expected dangling join parse error, got {other:?}"),
        }
    }
}
