//! The reference-form directory dataset face (ADR-0156): a user-picked
//! directory root plus the fixed recursive parquet glob IS the dataset
//! definition -- no copy-in, no snapshot. Ingest validates the directory
//! (zero-match and schema uniformity fail fast, D2/D3), computes the
//! descriptor's metadata from parquet footers (D5), and binds the view;
//! every later query reads the directory as it currently stands
//! (live-source semantics, D3). Writes against the view are refused by
//! the engine's bind layer -- read_parquet-backed views are not
//! insertable -- so no guard code exists on any face (D4).

use std::path::Path;

use duckdb::Connection;

use crate::ingest::schema::{canonical_type, quote_ident, render_cell};
use crate::model::{ColumnSchema, LoadError};

/// The fixed recursive glob (ADR-0156 D2): every parquet file under the
/// root at any depth; non-parquet files are ignored by the glob without
/// warning. Forward slashes only -- DuckDB's glob matching normalizes on
/// `/`, and a Windows backslash root must not break the pattern.
pub fn directory_glob(root: &Path) -> String {
    format!(
        "{}/{}",
        root.display().to_string().replace('\\', "/"),
        "**/*.parquet"
    )
}

/// Whether the raw path holds characters the glob engine treats as
/// metacharacters (ADR-0156 D2). The recursive glob is spliced with the
/// path verbatim, so a name like `Reports[old]` reads as a character class
/// (the literal directory stops matching) and a starred name silently
/// sweeps sibling directories past the picked root. Ingest refuses such
/// roots up front so the glob always means the directory the user picked.
pub fn root_has_glob_metacharacters(root: &Path) -> bool {
    let path = root.display().to_string();
    path.contains('[') || path.contains('*') || path.contains('?')
}

/// The view statement binding the glob under the sanitized reference name
/// (ADR-0156 D3/D4). `OR REPLACE` keeps every bind site idempotent --
/// ingest, resume rebuild, and a same-name re-ingest all rebind rather
/// than collide. The CREATE binds `read_parquet`, and binding IS the
/// existence check: a gone directory or an emptied glob fails the
/// statement, which is exactly the resume-time degradation signal.
pub fn directory_view_sql(reference_name: &str, root: &Path) -> String {
    let glob = directory_glob(root).replace('\'', "''");
    format!(
        "CREATE OR REPLACE VIEW {} AS SELECT * FROM read_parquet('{}');",
        quote_ident(reference_name),
        glob
    )
}

/// List the parquet files the glob resolves to, in glob order.
pub fn list_parquet_files(conn: &Connection, glob: &str) -> Result<Vec<String>, LoadError> {
    let sql = format!("SELECT file FROM glob('{}')", glob.replace('\'', "''"));
    let mut stmt = conn.prepare(&sql).map_err(io_err)?;
    let mut rows = stmt.query([]).map_err(io_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(io_err)? {
        out.push(row.get(0).map_err(io_err)?);
    }
    Ok(out)
}

/// One parquet file's column schema, read off the footer (schema-on-read:
/// a DESCRIBE over read_parquet never scans the data body).
fn describe_parquet_file(
    conn: &Connection,
    file: &str,
) -> Result<Vec<(String, String)>, LoadError> {
    let sql = format!(
        "DESCRIBE SELECT * FROM read_parquet('{}')",
        file.replace('\'', "''")
    );
    let mut stmt = conn.prepare(&sql).map_err(parse_err)?;
    let mut rows = stmt.query([]).map_err(parse_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(parse_err)? {
        // DESCRIBE columns: column_name(0), column_type(1), null(2), ...
        out.push((
            row.get(0).map_err(parse_err)?,
            row.get(1).map_err(parse_err)?,
        ));
    }
    Ok(out)
}

/// Verify every file shares one column schema (ADR-0156 D2:
/// `union_by_name` is off, so a mismatch must fail ingest naming the
/// difference -- the user can self-correct by fixing or excluding the
/// odd file). Returns the shared schema as descriptor columns; `Err`
/// carries the English technical detail for the frontend's folded
/// details region.
pub fn verify_schema_uniform(
    conn: &Connection,
    files: &[String],
) -> Result<Vec<ColumnSchema>, String> {
    let Some(first) = files.first() else {
        return Err("no parquet files to verify".into());
    };
    let base = describe_parquet_file(conn, first)
        .map_err(|e| format!("failed to read schema of {first}: {e}"))?;
    for file in &files[1..] {
        let schema = describe_parquet_file(conn, file)
            .map_err(|e| format!("failed to read schema of {file}: {e}"))?;
        if schema != base {
            return Err(schema_mismatch_detail(first, file, &base, &schema));
        }
    }
    Ok(base
        .into_iter()
        .map(|(name, raw)| ColumnSchema {
            name,
            canonical_type: canonical_type(&raw),
        })
        .collect())
}

/// The mismatch detail: the odd file plus a one-line diff against the
/// first file -- column count first (the coarse difference), else the
/// first column that differs by name or type.
fn schema_mismatch_detail(
    base_file: &str,
    odd_file: &str,
    base: &[(String, String)],
    odd: &[(String, String)],
) -> String {
    if base.len() != odd.len() {
        format!(
            "{odd_file} has {} columns, {} has {}",
            odd.len(),
            base_file,
            base.len()
        )
    } else {
        for (i, ((bn, bt), (on, ot))) in base.iter().zip(odd).enumerate() {
            if bn != on {
                return format!(
                    "{odd_file} column {} is \"{on}\", {} has \"{bn}\"",
                    i + 1,
                    base_file
                );
            }
            if bt != ot {
                return format!("{odd_file} column \"{on}\" is {ot}, {} has {bt}", base_file);
            }
        }
        // Lengths equal and no column differs -- unreachable via the
        // equality check; kept so the function is total.
        format!("{odd_file} differs from {base_file}")
    }
}

/// Total row count over the glob (ADR-0156 D5): count(*) on parquet
/// reads the footers only, never the data body.
pub fn count_glob_rows(conn: &Connection, glob: &str) -> Result<u64, LoadError> {
    let sql = format!(
        "SELECT COUNT(*) FROM read_parquet('{}')",
        glob.replace('\'', "''")
    );
    let count: i64 = conn.query_row(&sql, [], |r| r.get(0)).map_err(parse_err)?;
    Ok(count.max(0) as u64)
}

/// The first sample rows over the glob, rendered as strings (ADR-0026
/// rendering -- every cell CAST to VARCHAR so mixed types read uniform).
pub fn read_glob_sample(
    conn: &Connection,
    columns: &[ColumnSchema],
    glob: &str,
) -> Result<Vec<Vec<String>>, LoadError> {
    if columns.is_empty() {
        return Ok(Vec::new());
    }
    let selects: Vec<String> = columns
        .iter()
        .map(|c| format!("CAST({} AS VARCHAR)", quote_ident(&c.name)))
        .collect();
    let sql = format!(
        "SELECT {} FROM read_parquet('{}') LIMIT 3",
        selects.join(", "),
        glob.replace('\'', "''")
    );
    let mut stmt = conn.prepare(&sql).map_err(parse_err)?;
    let mut rows = stmt.query([]).map_err(parse_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(parse_err)? {
        let mut cells = Vec::with_capacity(columns.len());
        for i in 0..columns.len() {
            let v: Option<String> = row.get(i).map_err(parse_err)?;
            cells.push(render_cell(v.as_deref()));
        }
        out.push(cells);
    }
    Ok(out)
}

fn io_err(e: duckdb::Error) -> LoadError {
    LoadError::Io {
        detail: e.to_string(),
    }
}

fn parse_err(e: duckdb::Error) -> LoadError {
    LoadError::Parse {
        detail: e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write a parquet file into `dir` off an in-memory engine: the fixture
    /// factory every test here shares (the engine writes real parquet, the
    /// face under test re-reads it -- no synthetic footer mocking).
    fn write_parquet(dir: &Path, name: &str, select: &str) {
        let conn = Connection::open_in_memory().expect("mem engine");
        let file = dir.join(name).display().to_string().replace('\\', "/");
        conn.execute_batch(&format!("COPY ({select}) TO '{file}' (FORMAT PARQUET);"))
            .expect("write parquet");
    }

    #[test]
    fn glob_normalizes_windows_separators() {
        let glob = directory_glob(Path::new(r"C:\data\logs"));
        assert_eq!(glob, "C:/data/logs/**/*.parquet");
    }

    #[test]
    fn view_sql_binds_the_glob_under_the_quoted_name() {
        let sql = directory_view_sql("logs", Path::new("/data/logs"));
        assert_eq!(
            sql,
            "CREATE OR REPLACE VIEW \"logs\" AS SELECT * FROM read_parquet('/data/logs/**/*.parquet');"
        );
    }

    #[test]
    fn view_sql_doubles_embedded_single_quotes() {
        // A directory under an apostrophe-bearing user name must render
        // intact (the attach_sql escape posture).
        let sql = directory_view_sql("d", Path::new("/home/o'brien/data"));
        assert!(sql.contains("read_parquet('/home/o''brien/data/**/*.parquet')"));
    }

    /// ADR-0156 D4: writes against the view are refused by the engine's
    /// bind layer with zero guard code -- a read_parquet-backed view is not
    /// an insertable relation. AC: the INSERT errors (readably, at bind).
    #[test]
    fn insert_into_the_view_is_refused_by_the_engine() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_parquet(dir.path(), "a.parquet", "SELECT 1 AS a");
        let conn = Connection::open_in_memory().expect("mem engine");
        conn.execute_batch(&directory_view_sql("logs", dir.path()))
            .expect("create view");
        let err = conn
            .execute_batch("INSERT INTO logs VALUES (2);")
            .expect_err("insert into a read_parquet view must fail");
        assert!(
            !err.to_string().is_empty(),
            "the engine names the reason: {err}"
        );
    }

    /// The zero-match fast fail (ADR-0156 D2/D3): an empty directory (or
    /// one whose files are all non-parquet) fails ingest, never a silent
    /// zero-row dataset.
    #[test]
    fn zero_match_fails_fast() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = &Connection::open_in_memory().expect("mem engine");
        let files = list_parquet_files(conn, &directory_glob(dir.path())).expect("glob");
        assert!(files.is_empty());
    }

    /// Schema uniformity (ADR-0156 D2): files sharing a schema verify; the
    /// odd file names itself in the detail (AC: the wording is
    /// self-correcting -- the user can fix or exclude the named file).
    #[test]
    fn schema_mismatch_names_the_odd_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_parquet(dir.path(), "a.parquet", "SELECT 1 AS a, 'x' AS b");
        write_parquet(dir.path(), "b.parquet", "SELECT 1 AS a, 'x' AS b");
        write_parquet(dir.path(), "c.parquet", "SELECT 1 AS a");
        let conn = &Connection::open_in_memory().expect("mem engine");
        let files = list_parquet_files(conn, &directory_glob(dir.path())).expect("glob");
        let err = verify_schema_uniform(conn, &files).expect_err("mismatch");
        assert!(
            err.contains("c.parquet"),
            "detail names the odd file: {err}"
        );
        // The count difference is the coarse face of the diff.
        assert!(
            err.contains("2 columns") || err.contains("1 columns"),
            "{err}"
        );
    }

    #[test]
    fn uniform_schema_yields_descriptor_columns_and_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_parquet(dir.path(), "a.parquet", "SELECT 1 AS a, 'x' AS b");
        write_parquet(dir.path(), "b.parquet", "SELECT 2 AS a, 'y' AS b");
        let conn = &Connection::open_in_memory().expect("mem engine");
        let glob = directory_glob(dir.path());
        let files = list_parquet_files(conn, &glob).expect("glob");
        let columns = verify_schema_uniform(conn, &files).expect("uniform");
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0].name, "a");
        // count(*) on parquet reads the footers only (ADR-0156 D5).
        assert_eq!(count_glob_rows(conn, &glob).expect("count"), 2);
        let sample = read_glob_sample(conn, &columns, &glob).expect("sample");
        assert_eq!(sample.len(), 2);
        assert_eq!(sample[0].len(), 2);
    }

    /// ADR-0156 D2: the raw path is spliced into the recursive glob
    /// verbatim, so glob metacharacters in the root must be detectable
    /// before any engine read -- a bracketed name reads as a character
    /// class (the literal directory stops matching) and a starred name
    /// silently sweeps sibling directories past the picked root.
    #[test]
    fn glob_metacharacter_roots_are_detectable() {
        assert!(root_has_glob_metacharacters(Path::new("/x/Reports[old]")));
        assert!(root_has_glob_metacharacters(Path::new("/x/data*")));
        assert!(root_has_glob_metacharacters(Path::new("/x/what?")));
        assert!(!root_has_glob_metacharacters(Path::new("/x/plain")));
        assert!(!root_has_glob_metacharacters(Path::new(
            "C:\\Users\\someone\\plain data"
        )));
    }
}
