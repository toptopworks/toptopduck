//! Append-only session event log `transcript.jsonl` (ADR-0163 D2/D4).
//!
//! Each line is a self-describing event object:
//! `{"seq": u64, "ts": Option<u64>, "entry": "Turn"|"Source"|"SharedAttach"|"Discard", "data": {...}}`
//! -- the existing adjacently-tagged PascalCase convention, `seq` monotonic
//! from 1, and `ts` the write-time Unix ms (omitted when absent, e.g. v7
//! migrated rows honest-degrade to `None`). There is no header, footer or
//! independent version field: the version authority is `recipe.json`, and a
//! transcript is always routed through `recipe.last_seq` (the commit boundary,
//! ADR-0163 D4).
//!
//! Read rule: rows `1..=last_seq` must be present, contiguous and
//! well-formed -- any missing, truncated or malformed line inside the
//! committed boundary is an honest error (never silently dropped). Content
//! after the committed boundary (`seq > last_seq`, or a trailing partial /
//! garbled line once `last_seq` rows have been read) is an uncommitted tail:
//! ignored on read and truncated before the next write so `seq` can never
//! duplicate.
//!
//! The `Turn` payload is a [`RecipeTurn`] whose `Materialized` outcome carries
//! only `body` / `assumption` (`promotions` is omitted from the wire form and
//! lives in `recipe.json`'s `turns`, joined by the turn's `seq`, ADR-0163 D3).

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::Error as DeError;
use serde::ser::Error as SerError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::model::{DiscardEvent, SharedAttachEvent, SourceLifecycleEvent};
use crate::persistence::io::{write_str_atomic, WritePerms};
use crate::persistence::recipe::{RecipeOutcome, RecipeTurn};

/// The transcript file name beside `recipe.json` (ADR-0163 D1).
pub const TRANSCRIPT_FILE_NAME: &str = "transcript.jsonl";

/// The sibling transcript path for a recipe path (same directory).
pub fn transcript_path_for(recipe_path: &Path) -> PathBuf {
    recipe_path.with_file_name(TRANSCRIPT_FILE_NAME)
}

/// One event in the transcript log. The wire shape is the adjacently-tagged
/// `{ "entry": "Turn", "data": {...} }` object (PascalCase variants).
// The Turn variant dwarfs the lifecycle events (same posture as the former
// RecipeEntry): the transcript is a load/parse-time structure, not a hot
// loop, so the size rides.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "entry", content = "data")]
pub enum TranscriptEntry {
    Turn(RecipeTurn),
    Source(SourceLifecycleEvent),
    SharedAttach(SharedAttachEvent),
    Discard(DiscardEvent),
}

impl Serialize for TranscriptEntry {
    /// Serialization is the enforcement point for the transcript Turn wire
    /// shape (ADR-0163 D3/D4): promotions always ride `recipe.json`'s `turns`,
    /// so a Turn row strips them even if a caller constructed
    /// [`Self::Turn`] from a full in-memory [`RecipeTurn`].
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        #[allow(clippy::large_enum_variant)]
        #[derive(Serialize)]
        #[serde(tag = "entry", content = "data")]
        enum Wire<'a> {
            Turn(RecipeTurn),
            Source(&'a SourceLifecycleEvent),
            SharedAttach(&'a SharedAttachEvent),
            Discard(&'a DiscardEvent),
        }
        match self {
            Self::Turn(turn) => {
                let mut stripped = turn.clone();
                if let RecipeOutcome::Materialized { promotions, .. } = &mut stripped.outcome {
                    promotions.clear();
                }
                Wire::Turn(stripped).serialize(serializer)
            }
            Self::Source(ev) => Wire::Source(ev).serialize(serializer),
            Self::SharedAttach(ev) => Wire::SharedAttach(ev).serialize(serializer),
            Self::Discard(ev) => Wire::Discard(ev).serialize(serializer),
        }
    }
}

impl TranscriptEntry {
    /// Build the transcript `Turn` payload from a full in-memory turn: the
    /// promotion chain moves to `recipe.json`'s `turns` and is stripped from
    /// the logged outcome (ADR-0163 D3/D4).
    pub fn turn_from(mut turn: RecipeTurn) -> Self {
        if let RecipeOutcome::Materialized { promotions, .. } = &mut turn.outcome {
            promotions.clear();
        }
        Self::Turn(turn)
    }
}

/// One transcript line: an envelope carrying `seq`, optional write-time `ts`
/// (Unix ms), and the adjacently-tagged event payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptLine {
    pub seq: u64,
    pub ts: Option<u64>,
    pub entry: TranscriptEntry,
}

impl TranscriptLine {
    pub fn new(seq: u64, ts: Option<u64>, entry: TranscriptEntry) -> Self {
        Self { seq, ts, entry }
    }
}

impl Serialize for TranscriptLine {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        use serde::ser::SerializeMap;
        let payload = serde_json::to_value(&self.entry).map_err(SerError::custom)?;
        let obj = payload
            .as_object()
            .ok_or_else(|| SerError::custom("transcript entry must serialize to an object"))?;
        let mut map = serializer.serialize_map(Some(2 + obj.len()))?;
        map.serialize_entry("seq", &self.seq)?;
        if let Some(ts) = &self.ts {
            map.serialize_entry("ts", ts)?;
        }
        for (key, value) in obj {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for TranscriptLine {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let mut obj = match value {
            serde_json::Value::Object(obj) => obj,
            _ => return Err(DeError::custom("transcript line is not a JSON object")),
        };
        let seq = obj
            .remove("seq")
            .ok_or_else(|| DeError::custom("transcript line missing seq"))?
            .as_u64()
            .ok_or_else(|| DeError::custom("transcript line seq is not a u64 integer"))?;
        let ts = match obj.remove("ts") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| DeError::custom("transcript line ts is not a u64 integer"))?,
            ),
        };
        let entry: TranscriptEntry = serde_json::from_value(serde_json::Value::Object(obj))
            .map_err(|e| DeError::custom(format!("transcript line payload: {e}")))?;
        Ok(TranscriptLine { seq, ts, entry })
    }
}

/// One JSON line (without the trailing newline).
pub fn serialize_line(line: &TranscriptLine) -> Result<String, serde_json::Error> {
    serde_json::to_string(line)
}

/// Serialize a full transcript as newline-terminated JSONL.
pub fn serialize_lines(lines: &[TranscriptLine]) -> Result<String, serde_json::Error> {
    let mut out = String::new();
    for line in lines {
        out.push_str(&serde_json::to_string(line)?);
        out.push('\n');
    }
    Ok(out)
}

/// Why reading a transcript failed. Anything inside the committed boundary is
/// an honest typed failure; only the uncommitted tail is silently ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptError {
    Io(String),
    /// The file is absent while the recipe declares committed rows.
    Missing(String),
    /// A committed line failed to parse.
    Parse(String),
    /// A committed line's `seq` broke the 1..=N contiguous sequence, or the
    /// file ended before `last_seq` rows were found.
    Corrupt(String),
}

impl std::fmt::Display for TranscriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(d) => write!(f, "read transcript.jsonl failed: {d}"),
            Self::Missing(d) => write!(f, "{d}"),
            Self::Parse(d) => write!(f, "parse transcript.jsonl failed: {d}"),
            Self::Corrupt(d) => write!(f, "corrupt transcript.jsonl: {d}"),
        }
    }
}
impl std::error::Error for TranscriptError {}

/// The committed transcript as read back against `last_seq`, plus the byte
/// offset where the committed prefix ends (the truncation point for any
/// uncommitted tail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedTranscript {
    pub lines: Vec<TranscriptLine>,
    pub committed_bytes: u64,
    pub has_uncommitted_tail: bool,
}

/// Read `path` against the recipe's `last_seq` commit boundary.
///
/// - Missing file: fine only when `last_seq == 0` (a fresh session has no
///   events yet); otherwise an honest [`TranscriptError::Missing`].
/// - Lines are parsed only until `last_seq` rows are collected; everything
///   after that point is an uncommitted tail and ignored (even if it is a
///   truncated or garbled partial line) -- the tail bytes are never UTF-8
///   decoded at all, so a torn multi-byte character there cannot fail the
///   read (ADR-0163 D4).
/// - Within the committed prefix: decode, parse, or `seq`-contiguity errors
///   and a premature EOF are honest errors.
pub fn read_transcript(path: &Path, last_seq: u64) -> Result<LoadedTranscript, TranscriptError> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if last_seq == 0 {
                return Ok(LoadedTranscript {
                    lines: Vec::new(),
                    committed_bytes: 0,
                    has_uncommitted_tail: false,
                });
            }
            return Err(TranscriptError::Missing(format!(
                "transcript.jsonl is missing while recipe declares last_seq={last_seq}"
            )));
        }
        Err(e) => return Err(TranscriptError::Io(e.to_string())),
    };

    let mut lines: Vec<TranscriptLine> = Vec::new();
    let mut offset: usize = 0;
    let mut has_uncommitted_tail = false;

    for chunk in bytes.split_inclusive(|b| *b == b'\n') {
        if lines.len() as u64 == last_seq {
            has_uncommitted_tail = offset < bytes.len();
            break;
        }
        let line_no = lines.len() + 1;
        let without_nl = chunk.strip_suffix(b"\n").unwrap_or(chunk);
        let without_cr = without_nl.strip_suffix(b"\r").unwrap_or(without_nl);
        let text = std::str::from_utf8(without_cr)
            .map_err(|e| TranscriptError::Parse(format!("line {line_no}: {e}")))?;
        let line: TranscriptLine = serde_json::from_str(text)
            .map_err(|e| TranscriptError::Parse(format!("line {line_no}: {e}")))?;
        if line.seq != line_no as u64 {
            return Err(TranscriptError::Corrupt(format!(
                "line {line_no}: expected seq {line_no}, found {}",
                line.seq
            )));
        }
        lines.push(line);
        offset += chunk.len();
    }

    if (lines.len() as u64) < last_seq {
        return Err(TranscriptError::Corrupt(format!(
            "transcript has {} committed lines but recipe declares last_seq={last_seq}",
            lines.len()
        )));
    }
    Ok(LoadedTranscript {
        lines,
        committed_bytes: offset as u64,
        has_uncommitted_tail,
    })
}

/// Atomically rewrite the whole transcript (temp file + rename): the lazy
/// v7 -> v8 upgrade path and full-layout writes (ADR-0163 D5).
pub fn write_transcript_atomic(path: &Path, lines: &[TranscriptLine]) -> Result<u64, String> {
    let text = serialize_lines(lines).map_err(|e| format!("serialize transcript failed: {e}"))?;
    let len = text.len() as u64;
    write_str_atomic(path, &text, WritePerms::Default)
        .map_err(|e| e.to_string())
        .map(|()| len)
}

/// Append new committed lines to the transcript (write + fsync). Returns the
/// number of bytes appended (including a separator newline when the existing
/// file lacked a terminating newline).
pub fn append_transcript_lines(path: &Path, lines: &[TranscriptLine]) -> Result<u64, String> {
    let text = serialize_lines(lines).map_err(|e| format!("serialize transcript failed: {e}"))?;
    let needs_newline = file_lacks_trailing_newline(path).map_err(|e| e.to_string())?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    let mut written: u64 = 0;
    if needs_newline {
        file.write_all(b"\n").map_err(|e| e.to_string())?;
        written += 1;
    }
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    written += text.len() as u64;
    Ok(written)
}

fn file_lacks_trailing_newline(path: &Path) -> std::io::Result<bool> {
    let len = match fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if len == 0 {
        return Ok(false);
    }
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// Truncate the transcript to `committed_bytes`, dropping any uncommitted
/// tail before the next append/write (ADR-0163 D4).
pub fn truncate_transcript(path: &Path, committed_bytes: u64) -> Result<(), String> {
    match OpenOptions::new().write(true).open(path) {
        Ok(file) => {
            file.set_len(committed_bytes).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && committed_bytes == 0 => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Whether the on-disk transcript still agrees with the writer's committed
/// cursor. A clean cursor expects exactly `committed_bytes` on disk; a
/// `tail_dirty` cursor tolerates extra uncommitted bytes (its own failed
/// append or a resume-adopted tail -- the next append truncates them first).
/// Anything else -- file deleted, truncated, replaced, externally appended
/// to, or unreadable -- means the append offset can no longer be trusted,
/// and the caller must rewrite the whole transcript from its in-memory
/// mirror instead of appending (the transcript counterpart of the recipe
/// external-change check, ADR-0035 Decision 3).
pub fn transcript_matches_cursor(path: &Path, committed_bytes: u64, tail_dirty: bool) -> bool {
    match fs::metadata(path) {
        Ok(meta) => {
            let len = meta.len();
            if tail_dirty {
                len >= committed_bytes
            } else {
                len == committed_bytes
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => committed_bytes == 0,
        Err(_) => false,
    }
}

/// Current wall-clock time as Unix epoch milliseconds (`None` before epoch).
pub fn unix_ms_now() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SourceLifecycleEvent, SourceLifecycleKind};
    use crate::persistence::recipe::{RecipePromotion, TurnTimestamps};

    fn source_event(name: &str) -> TranscriptEntry {
        TranscriptEntry::Source(SourceLifecycleEvent {
            kind: SourceLifecycleKind::Added,
            reference_name: name.into(),
            display_name: name.into(),
            source: None,
        })
    }

    fn materialized_turn(question: &str, promotion: &str) -> TranscriptEntry {
        let turn = RecipeTurn::with_audit(
            question,
            RecipeOutcome::Materialized {
                promotions: vec![RecipePromotion {
                    reference_name: promotion.into(),
                    display_name: promotion.into(),
                    sql: "SELECT 1".into(),
                    stale: None,
                }],
                body: Some("done".into()),
                assumption: None,
            },
            Vec::new(),
            Default::default(),
            TurnTimestamps::default(),
        );
        TranscriptEntry::turn_from(turn)
    }

    #[test]
    fn line_wire_shape_is_flat_with_stripped_promotions() {
        let line = TranscriptLine::new(2, Some(1700), materialized_turn("q", "result_1"));
        let value = serde_json::to_value(&line).expect("serialize");
        assert_eq!(value["seq"], 2);
        assert_eq!(value["ts"], 1700);
        assert_eq!(value["entry"], "Turn");
        assert!(
            value["data"]["outcome"]["data"].get("promotions").is_none(),
            "transcript Turn outcome carries no promotions (ADR-0163 D3/D4): {value}"
        );
        assert_eq!(value["data"]["outcome"]["data"]["body"], "done");
        // ts is omitted when None.
        let untimed = TranscriptLine::new(1, None, source_event("people"));
        let value = serde_json::to_value(&untimed).expect("serialize");
        assert!(value.get("ts").is_none(), "None ts omits the key");
    }

    #[test]
    fn serialization_strips_promotions_even_from_a_directly_built_turn() {
        // ADR-0163 D3/D4: promotions belong to recipe.json's `turns`; even a
        // TranscriptEntry::Turn constructed directly from a full in-memory
        // RecipeTurn must never serialize them.
        let turn = RecipeTurn::without_audit(
            "q",
            RecipeOutcome::Materialized {
                promotions: vec![RecipePromotion {
                    reference_name: "result_1".into(),
                    display_name: "result_1".into(),
                    sql: "SELECT 1".into(),
                    stale: None,
                }],
                body: Some("done".into()),
                assumption: None,
            },
        );
        let line = TranscriptLine::new(1, None, TranscriptEntry::Turn(turn));
        let value = serde_json::to_value(&line).expect("serialize");
        assert!(
            value["data"]["outcome"]["data"].get("promotions").is_none(),
            "promotions are stripped at the serialization boundary: {value}"
        );
        let back: TranscriptLine = serde_json::from_value(value).expect("deserialize");
        let TranscriptEntry::Turn(turn) = back.entry else {
            panic!("expected Turn row");
        };
        let RecipeOutcome::Materialized { promotions, .. } = turn.outcome else {
            panic!("expected Materialized outcome");
        };
        assert!(
            promotions.is_empty(),
            "deserialized transcript turns carry no promotion chain"
        );
    }

    #[test]
    fn transcript_lines_round_trip_through_jsonl() {
        let lines = vec![
            TranscriptLine::new(1, None, source_event("people")),
            TranscriptLine::new(2, Some(42), materialized_turn("q", "result_1")),
        ];
        let text = serialize_lines(&lines).expect("serialize");
        assert_eq!(text.lines().count(), 2, "one JSON object per line");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("transcript.jsonl");
        write_transcript_atomic(&path, &lines).expect("write");
        let loaded = read_transcript(&path, 2).expect("read");
        assert_eq!(loaded.lines, lines);
        assert!(!loaded.has_uncommitted_tail);
    }

    #[test]
    fn read_ignores_a_tail_of_undecodable_bytes() {
        // ADR-0163 D4: the uncommitted tail is never decoded. An append torn
        // mid-write through a multi-byte character (power loss between
        // write_all and sync_all) must not fail the read of the intact
        // committed prefix -- the tail bytes are skipped, not interpreted.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("transcript.jsonl");
        let committed = vec![TranscriptLine::new(1, None, source_event("people"))];
        let committed_text = serialize_lines(&committed).expect("serialize");
        // 0xE6 0x97 is a torn 3-byte UTF-8 sequence (one continuation short).
        let mut bytes = committed_text.into_bytes();
        bytes.extend_from_slice(&[0xE6, 0x97]);
        fs::write(&path, &bytes).expect("seed torn tail");

        let loaded = read_transcript(&path, 1).expect("committed prefix still opens");
        assert_eq!(loaded.lines, committed);
        assert!(loaded.has_uncommitted_tail);
        assert_eq!(
            loaded.committed_bytes as usize,
            bytes.len() - 2,
            "truncation point is the end of the committed row, before the torn bytes"
        );
    }

    #[test]
    fn read_ignores_a_trailing_uncommitted_line_and_reports_truncation_offset() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("transcript.jsonl");
        let committed = vec![
            TranscriptLine::new(1, None, source_event("people")),
            TranscriptLine::new(2, Some(42), materialized_turn("q", "result_1")),
        ];
        let committed_text = serialize_lines(&committed).expect("serialize");
        let tail = serialize_line(&TranscriptLine::new(3, Some(99), source_event("orders")))
            .expect("serialize");
        fs::write(&path, format!("{committed_text}{tail}\n")).expect("seed tail");

        let loaded = read_transcript(&path, 2).expect("read");
        assert_eq!(loaded.lines, committed);
        assert!(loaded.has_uncommitted_tail);
        assert_eq!(loaded.committed_bytes, committed_text.len() as u64);

        // Write-before-append truncates the tail so seq can never duplicate.
        truncate_transcript(&path, loaded.committed_bytes).expect("truncate");
        let new_line = TranscriptLine::new(3, Some(100), source_event("orders"));
        append_transcript_lines(&path, std::slice::from_ref(&new_line)).expect("append");
        let loaded = read_transcript(&path, 3).expect("read committed");
        assert!(!loaded.has_uncommitted_tail);
        assert_eq!(loaded.lines.len(), 3);
        assert_eq!(loaded.lines[2], new_line);
    }

    #[test]
    fn read_ignores_a_garbled_partial_tail_line() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("transcript.jsonl");
        let committed = vec![TranscriptLine::new(1, None, source_event("people"))];
        let committed_text = serialize_lines(&committed).expect("serialize");
        // A crash mid-append leaves an unparseable partial line past the last
        // committed boundary.
        fs::write(&path, format!("{committed_text}{{\"seq\":2,\"ts\":")).expect("seed partial");
        let loaded = read_transcript(&path, 1).expect("uncommitted partial tail ignored");
        assert_eq!(loaded.lines, committed);
        assert!(loaded.has_uncommitted_tail);
        assert_eq!(loaded.committed_bytes, committed_text.len() as u64);
    }

    #[test]
    fn read_reports_a_bad_line_inside_the_committed_boundary() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("transcript.jsonl");
        let line1 = serialize_line(&TranscriptLine::new(1, None, source_event("people")))
            .expect("serialize");
        fs::write(
            &path,
            format!("{line1}\n{{\"seq\":2,\"entry\":\"Source\"\n"),
        )
        .expect("seed bad line");
        match read_transcript(&path, 2) {
            Err(TranscriptError::Parse(msg)) => assert!(msg.contains("line 2"), "{msg}"),
            other => panic!("expected honest parse error, got {other:?}"),
        }
    }

    #[test]
    fn read_reports_missing_or_out_of_order_committed_rows() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("transcript.jsonl");
        let line1 = serialize_line(&TranscriptLine::new(1, None, source_event("people")))
            .expect("serialize");
        // Missing committed rows: only 1 line on disk while last_seq=2.
        fs::write(&path, format!("{line1}\n")).expect("seed short file");
        match read_transcript(&path, 2) {
            Err(TranscriptError::Corrupt(msg)) => assert!(msg.contains("committed lines"), "{msg}"),
            other => panic!("expected corrupt error, got {other:?}"),
        }
        // Out-of-order/duplicate seq inside the boundary.
        let line3 = serialize_line(&TranscriptLine::new(3, None, source_event("orders")))
            .expect("serialize");
        fs::write(&path, format!("{line1}\n{line3}\n")).expect("seed gap file");
        match read_transcript(&path, 2) {
            Err(TranscriptError::Corrupt(msg)) => assert!(msg.contains("expected seq 2"), "{msg}"),
            other => panic!("expected corrupt error, got {other:?}"),
        }
    }

    #[test]
    fn missing_transcript_is_fine_only_when_last_seq_is_zero() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("transcript.jsonl");
        let loaded = read_transcript(&path, 0).expect("fresh session has no transcript yet");
        assert!(loaded.lines.is_empty());
        assert!(!loaded.has_uncommitted_tail);
        match read_transcript(&path, 1) {
            Err(TranscriptError::Missing(_)) => {}
            other => panic!("expected missing error, got {other:?}"),
        }
    }

    #[test]
    fn discard_line_uses_the_adjacently_tagged_shape_and_round_trips() {
        let line = TranscriptLine::new(
            3,
            Some(9),
            TranscriptEntry::Discard(DiscardEvent {
                reference_name: "result_1".into(),
                display_name: "结果一".into(),
            }),
        );
        let value = serde_json::to_value(&line).expect("serialize");
        assert_eq!(value["seq"], 3);
        assert_eq!(value["entry"], "Discard");
        assert_eq!(value["data"]["reference_name"], "result_1");
        assert_eq!(value["data"]["display_name"], "结果一");
        let back: TranscriptLine = serde_json::from_value(value).expect("deserialize");
        assert_eq!(back, line);
    }

    #[test]
    fn append_separates_a_file_that_lacks_a_trailing_newline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("transcript.jsonl");
        let line1 = TranscriptLine::new(1, None, source_event("people"));
        fs::write(&path, serialize_line(&line1).expect("serialize")).expect("seed no newline");
        let line2 = TranscriptLine::new(2, Some(7), source_event("orders"));
        append_transcript_lines(&path, std::slice::from_ref(&line2)).expect("append");
        let loaded = read_transcript(&path, 2).expect("read");
        assert_eq!(loaded.lines, vec![line1, line2]);
        assert!(!loaded.has_uncommitted_tail);
    }
}
