//! Safe snapshots of live SQLite databases.
//!
//! Agents write their conversation databases in WAL mode. Copying a `.db` with
//! `cp` can capture a torn state, so we use the SQLite online backup API: open
//! the source read-only, stream it into a fresh database, then atomically rename
//! that snapshot into the archive.

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, backup::Backup};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

// A standalone online backup can differ in size from its source plus WAL.
// Check the snapshot's own page count without opening SQLite or creating sidecars.
pub(super) fn snapshot_size_matches(path: &Path, size: u64) -> Result<bool> {
    let mut header = [0; 100];
    if size < header.len() as u64 {
        return Ok(false);
    }
    fs::File::open(path)?.read_exact(&mut header)?;
    // SQLite only considers the in-header page count valid when these counters match.
    if &header[..16] != b"SQLite format 3\0" || header[24..28] != header[92..96] {
        return Ok(false);
    }
    let page_size = match u16::from_be_bytes([header[16], header[17]]) {
        1 => 65_536,
        n if n >= 512 && n.is_power_of_two() => u64::from(n),
        _ => return Ok(false),
    };
    let pages = u32::from_be_bytes([header[28], header[29], header[30], header[31]]);
    Ok(size == page_size * u64::from(pages))
}

// A read-only connection to a closed WAL database would create -wal and -shm
// files in the source directory. Only skip WAL processing for a checkpointed
// database. Never retry a live WAL as immutable: that loses committed rows.
fn idle_wal(path: &Path) -> Result<bool> {
    let mut header = [0; 20];
    let mut file = fs::File::open(path)?;
    if file.metadata()?.len() < header.len() as u64 {
        return Ok(false);
    }
    file.read_exact(&mut header)?;
    if header[18..] != [2, 2] {
        return Ok(false);
    }
    let wal = sidecar(path, "-wal").try_exists()?;
    let shm = sidecar(path, "-shm").try_exists()?;
    if wal != shm {
        anyhow::bail!("incomplete SQLite WAL sidecars for {}", path.display());
    }
    Ok(!wal)
}

pub fn open_read_only(path: &Path) -> Result<Connection> {
    open_source(path, idle_wal(path)?)
}

fn open_source(path: &Path, idle: bool) -> Result<Connection> {
    if idle {
        return open_immutable(path);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(path, flags)
        .with_context(|| format!("opening SQLite database {}", path.display()))
}

/// Snapshot `src` into `dest`. `dest` must not exist. Returns a cheap content
/// counter (rows in the main metadata table, or tables as a fallback) so callers
/// can detect a database that got smaller.
pub fn backup_to(src: &Path, dest: &Path) -> Result<u64> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::util::create_private(dest)
        .with_context(|| format!("reserving snapshot {}", dest.display()))?;
    let result = backup_reserved(src, dest);
    if result.is_err() {
        let _ = fs::remove_file(dest);
    }
    result
}

fn backup_reserved(src: &Path, dest: &Path) -> Result<u64> {
    let modified = fs::metadata(src)?.modified()?;
    let idle = idle_wal(src)?;
    let conn = open_source(src, idle)?;
    let count = do_backup(conn, dest)?;
    if idle && (!idle_wal(src)? || fs::metadata(src)?.modified()? != modified) {
        anyhow::bail!("SQLite source changed during snapshot: {}", src.display());
    }
    Ok(count)
}

fn do_backup(conn: Connection, dest: &Path) -> Result<u64> {
    let mut dst =
        Connection::open(dest).with_context(|| format!("creating snapshot {}", dest.display()))?;
    {
        let backup = Backup::new(&conn, &mut dst)?;
        backup.run_to_completion(512, Duration::from_millis(2), None)?;
    }
    drop(dst);
    drop(conn);
    let check = Connection::open(dest)?;
    let rows = content_count(&check).unwrap_or(0);
    drop(check);
    Ok(rows)
}

fn open_immutable(path: &Path) -> Result<Connection> {
    let path = std::path::absolute(path)?;
    let encoded = path
        .to_str()
        .context("non-UTF-8 SQLite path")?
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23");
    let uri = format!("file:{encoded}?immutable=1");
    Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening SQLite database {} (immutable)", path.display()))
}

/// Cheap measure of how much content a database holds. Prefers agent-specific
/// tables; falls back to the table count so an unknown schema still gets a
/// monotonic-ish check.
pub fn row_count(path: &Path) -> Result<u64> {
    if !path.exists() {
        return Ok(0);
    }
    let conn = open_read_only(path)?;
    let n = content_count(&conn).unwrap_or(0);
    Ok(n)
}

fn content_count(conn: &Connection) -> Result<u64> {
    for table in ["gen_metadata", "steps", "threads", "conversation_summaries"] {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [table],
            |r| r.get(0),
        )?;
        if exists {
            let sql = format!("SELECT count(*) FROM \"{table}\"");
            let n: i64 = conn.query_row(&sql, [], |r| r.get(0))?;
            return Ok(n.max(0) as u64);
        }
    }
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table'",
        [],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as u64)
}

/// Read a single integer/string value from the archived Codex state database.
pub fn query_text_rows(path: &Path, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
    let conn = open_read_only(path)?;
    let mut stmt = conn.prepare(sql)?;
    let cols = stmt.column_count();
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut vals = Vec::with_capacity(cols);
        for i in 0..cols {
            let v: Option<String> = row
                .get::<_, Option<String>>(i)
                .or_else(|_| {
                    row.get::<_, Option<i64>>(i)
                        .map(|v| v.map(|n| n.to_string()))
                })
                .unwrap_or(None);
            vals.push(v);
        }
        out.push(vals);
    }
    Ok(out)
}

/// Copy a database snapshot to a new path (used by tests).
pub fn copy_snapshot(src: &Path, dest: &Path) -> Result<()> {
    let tmp = PathBuf::from(format!("{}.tmp", dest.display()));
    backup_to(src, &tmp)?;
    fs::rename(&tmp, dest)?;
    Ok(())
}
