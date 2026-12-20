//! The file belongs exclusively to Peri Board. Never adopt another application's
//! SQLite file or repair a missing table by silently recreating an empty one.
use crate::domain::{invalid, Result};
use rusqlite::backup::Backup;
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const APPLICATION_ID: i32 = 0x5045_5242; // PERB
const FORMAT: i32 = 2;
const V1_FORMAT: i32 = 1;
const WAIT: Duration = Duration::from_secs(5);
const UNSUPPORTED_FORMAT: &str = "unsupported Peri Board database format";
const INCOMPLETE_SCHEMA: &str = "incomplete Peri Board database schema";
const BACKUP_SUFFIX: &str = ".v1.bak";

const STORAGE_SCHEMA_V2: &str = "
CREATE TABLE boards (board_id TEXT PRIMARY KEY) STRICT;
CREATE TABLE board_state (
    board_id TEXT PRIMARY KEY REFERENCES boards ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision>=0), body BLOB NOT NULL
) STRICT;
CREATE TABLE board_events (
    board_id TEXT NOT NULL REFERENCES boards ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK(seq>0), body BLOB NOT NULL,
    PRIMARY KEY (board_id, seq)
) STRICT;";

// Exact v1 layout, kept only to validate and migrate existing files. New
// databases never use the owner columns, and no transitional objects remain.
const STORAGE_SCHEMA_V1: &str = "
CREATE TABLE boards (
    board_id TEXT PRIMARY KEY,
    owner_id TEXT, generation INTEGER NOT NULL DEFAULT 0 CHECK(generation>=0),
    expires_ms INTEGER,
    CHECK ((owner_id IS NULL) = (expires_ms IS NULL))
) STRICT;
CREATE TABLE board_state (
    board_id TEXT PRIMARY KEY REFERENCES boards ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision>=0), body BLOB NOT NULL
) STRICT;
CREATE TABLE board_events (
    board_id TEXT NOT NULL REFERENCES boards ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK(seq>0), body BLOB NOT NULL,
    PRIMARY KEY (board_id, seq)
) STRICT;";

const TABLES: [&str; 9] = [
    "boards",
    "board_state",
    "board_events",
    "peri_plan",
    "peri_attempt",
    "peri_result",
    "peri_feed",
    "peri_member",
    "peri_delivery",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Detected {
    Empty,
    V1,
    V2,
    Unsupported,
}

fn detect_format(app: i32, version: i32) -> Detected {
    match (app, version) {
        (0, 0) => Detected::Empty,
        (APPLICATION_ID, V1_FORMAT) => Detected::V1,
        (APPLICATION_ID, FORMAT) => Detected::V2,
        _ => Detected::Unsupported,
    }
}

/// Previous releases accepted only `(PERB, 1)`. A v2 file must fall into
/// their unsupported-format arm instead of being opened or downgraded.
#[cfg(test)]
fn legacy_detect_format(app: i32, version: i32) -> Detected {
    match (app, version) {
        (0, 0) => Detected::Empty,
        (APPLICATION_ID, V1_FORMAT) => Detected::V1,
        _ => Detected::Unsupported,
    }
}

fn normalize_sql(sql: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for ch in sql.chars() {
        match ch {
            '"' | ';' => {}
            c if c.is_whitespace() => space = true,
            c => {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                out.push(c.to_ascii_lowercase());
            }
        }
    }
    out
}

fn schema_objects(sql: &str) -> BTreeMap<String, (String, String)> {
    let db = Connection::open_in_memory().expect("in-memory schema reference");
    db.execute_batch(sql).expect("valid schema reference");
    let mut stmt = db
        .prepare("SELECT type, name, sql FROM sqlite_schema WHERE sql IS NOT NULL")
        .expect("schema query");
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .expect("schema rows");
    let mut objects = BTreeMap::new();
    for row in rows {
        let (kind, name, sql) = row.expect("schema row");
        objects.insert(name, (kind, normalize_sql(&sql)));
    }
    objects
}

fn storage_schema(v1: bool) -> String {
    let boards = if v1 {
        STORAGE_SCHEMA_V1
    } else {
        STORAGE_SCHEMA_V2
    };
    format!(
        "{boards}\n{}\n{}",
        crate::domain::SCHEMA,
        crate::factory::SCHEMA
    )
}

static V1_OBJECTS: LazyLock<BTreeMap<String, (String, String)>> =
    LazyLock::new(|| schema_objects(&storage_schema(true)));
static V2_OBJECTS: LazyLock<BTreeMap<String, (String, String)>> =
    LazyLock::new(|| schema_objects(&storage_schema(false)));

fn validate_schema(db: &Connection, expected: &BTreeMap<String, (String, String)>) -> Result<()> {
    let mut stmt = db.prepare("SELECT type, name, sql FROM sqlite_schema WHERE sql IS NOT NULL")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut actual = BTreeMap::new();
    for row in rows {
        let (kind, name, sql) = row?;
        actual.insert(name, (kind, normalize_sql(&sql)));
    }
    if actual != *expected {
        return Err(invalid(INCOMPLETE_SCHEMA));
    }
    Ok(())
}

fn table_counts(db: &Connection) -> Result<BTreeMap<&'static str, i64>> {
    let mut counts = BTreeMap::new();
    for table in TABLES {
        let count: i64 =
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
        counts.insert(table, count);
    }
    Ok(counts)
}

fn verify_event_consistency(db: &Connection) -> Result<()> {
    let orphan: i64 = db.query_row(
        "SELECT count(*) FROM boards b
         LEFT JOIN board_state s USING(board_id)
         LEFT JOIN peri_feed f USING(board_id)
         WHERE s.board_id IS NULL OR f.board_id IS NULL",
        [],
        |r| r.get(0),
    )?;
    if orphan != 0 {
        return Err(invalid(
            "Board migration found a board without state or feed",
        ));
    }
    let state_less: i64 = db.query_row(
        "SELECT count(*) FROM (
             SELECT board_id FROM board_state
             UNION ALL
             SELECT board_id FROM board_events
         ) child LEFT JOIN boards USING(board_id)
         WHERE boards.board_id IS NULL",
        [],
        |r| r.get(0),
    )?;
    if state_less != 0 {
        return Err(invalid("Board migration found orphan board data"));
    }
    let mut states = db.prepare("SELECT board_id, revision, body FROM board_state")?;
    let mut rows = states.query([])?;
    while let Some(row) = rows.next()? {
        let board_id: String = row.get(0)?;
        let body: Vec<u8> = row.get(2)?;
        let snapshot: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|_| invalid("Board snapshot is not valid JSON"))?;
        let seq = snapshot
            .get("seq")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let embedded_empty = snapshot
            .get("events")
            .and_then(serde_json::Value::as_array)
            .is_none_or(Vec::is_empty);
        if !embedded_empty {
            return Err(invalid("Board snapshot contains an unapplied event log"));
        }
        let mut events =
            db.prepare("SELECT seq, body FROM board_events WHERE board_id=?1 ORDER BY seq")?;
        let mut list = events.query([&board_id])?;
        let mut count = 0_u64;
        while let Some(event) = list.next()? {
            let event_seq: u64 = event.get(0)?;
            count += 1;
            if event_seq != count {
                return Err(invalid("Board event log is not a contiguous sequence"));
            }
            let raw: Vec<u8> = event.get(1)?;
            let value: serde_json::Value = serde_json::from_slice(&raw)
                .map_err(|_| invalid("Board event is not valid JSON"))?;
            let cursor = value.get("cursor").and_then(serde_json::Value::as_str);
            let id = value.get("id").and_then(serde_json::Value::as_str);
            if cursor != Some(count.to_string().as_str()) || id != cursor {
                return Err(invalid("Board event log order does not match its body"));
            }
        }
        if count != seq {
            return Err(invalid(
                "Board event log disagrees with the stored snapshot",
            ));
        }
    }
    Ok(())
}

fn integrity_check(db: &Connection) -> Result<()> {
    let mut stmt = db.prepare("PRAGMA integrity_check")?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if rows.as_slice() != ["ok"] {
        return Err(invalid("Board database failed integrity_check"));
    }
    Ok(())
}

fn foreign_key_check(db: &Connection) -> Result<()> {
    let violations: i64 =
        db.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })?;
    if violations != 0 {
        return Err(invalid("Board database has foreign key violations"));
    }
    Ok(())
}

fn verify_private_file(metadata: &fs::Metadata) -> Result<()> {
    if !metadata.is_file() {
        return Err(invalid("Board database must be a regular file, not a link"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 || metadata.mode() & 0o077 != 0 {
            return Err(invalid(
                "Board database must be private and have no hard links",
            ));
        }
    }
    Ok(())
}

fn private_file(path: &Path) -> Result<()> {
    // Inspect existing paths before create_new. Windows reports an existing
    // directory as PermissionDenied instead of AlreadyExists, which would hide
    // the non-regular-file diagnosis and skip the symlink check.
    match fs::symlink_metadata(path) {
        Ok(metadata) => return verify_private_file(&metadata),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // Create with private permissions from the first byte, including on hosts
    // with permissive umasks. Never follow links or chmod an unrelated file.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            // A directory placed at the path between the metadata check and
            // create_new also surfaces as PermissionDenied on Windows.
            if let Ok(metadata) = fs::symlink_metadata(path) {
                return verify_private_file(&metadata);
            }
            return Err(e.into());
        }
    }
    let metadata = fs::symlink_metadata(path)?;
    verify_private_file(&metadata)
}

fn backup_path(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("{name}{BACKUP_SUFFIX}"))
}

fn temporary_backup_path(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    path.with_file_name(format!("{name}.{}.{nanos}.tmp", std::process::id()))
}

fn write_v1_backup(path: &Path) -> Result<PathBuf> {
    let final_path = backup_path(path);
    if final_path.exists() {
        private_file(&final_path)?;
    }
    let temp = temporary_backup_path(path);
    private_file(&temp)?;
    let result = (|| -> Result<()> {
        let source = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        source.busy_timeout(WAIT)?;
        let mut destination = Connection::open_with_flags(
            &temp,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        {
            let backup = Backup::new(&source, &mut destination)?;
            backup.run_to_completion(100, Duration::ZERO, None)?;
        }
        let app: i32 = destination.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 =
            destination.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if (app, version) != (APPLICATION_ID, V1_FORMAT) {
            return Err(invalid("Board backup verification failed"));
        }
        validate_schema(&destination, &V1_OBJECTS)?;
        integrity_check(&destination)?;
        // Keep the backup as a single self-contained file even when the source
        // runs in WAL mode.
        let mode: String = destination.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
        if mode != "delete" {
            return Err(invalid("Board backup could not leave WAL mode"));
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            fs::rename(&temp, &final_path)?;
            Ok(final_path)
        }
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(error)
        }
    }
}

fn migrate_v1(tx: &Transaction<'_>, path: &Path) -> Result<()> {
    // Exact v1 shape first, then a recoverable backup before any write.
    validate_schema(tx, &V1_OBJECTS)?;
    write_v1_backup(path)?;
    let before = table_counts(tx)?;
    // SQLite's table-rebuild procedure runs with foreign_keys=OFF (set by the
    // caller before this transaction). Dropping boards while foreign_keys=ON
    // would cascade-delete every child table.
    tx.execute_batch(
        "CREATE TABLE boards_rebuilt (board_id TEXT PRIMARY KEY) STRICT;
         INSERT INTO boards_rebuilt(board_id) SELECT board_id FROM boards ORDER BY board_id;
         DROP TABLE boards;
         ALTER TABLE boards_rebuilt RENAME TO boards;",
    )?;
    validate_schema(tx, &V2_OBJECTS)?;
    let after = table_counts(tx)?;
    if before != after {
        return Err(invalid("Board migration changed table row counts"));
    }
    verify_event_consistency(tx)?;
    foreign_key_check(tx)?;
    integrity_check(tx)?;
    tx.pragma_update(None, "user_version", FORMAT)?;
    Ok(())
}

fn initialize(db: &mut Connection, path: &Path) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let app: i32 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match detect_format(app, version) {
        Detected::Empty => {
            let empty: bool =
                tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                    r.get(0)
                })?;
            if !empty {
                return Err(invalid(
                    "refusing to initialize an unrelated SQLite database",
                ));
            }
            tx.execute_batch(STORAGE_SCHEMA_V2)?;
            tx.execute_batch(crate::domain::SCHEMA)?;
            tx.execute_batch(crate::factory::SCHEMA)?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", FORMAT)?;
        }
        Detected::V1 => migrate_v1(&tx, path)?,
        Detected::V2 => validate_schema(&tx, &V2_OBJECTS)?,
        Detected::Unsupported => return Err(invalid(UNSUPPORTED_FORMAT)),
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn open(path: &Path) -> Result<Connection> {
    // SQLITE_OPEN_NOFOLLOW also rejects paths whose parent contains a symlink
    // (for example macOS /var/folders). Resolve the parent and keep the file
    // name so private_file still verifies the final component is not a link.
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| invalid("Board database requires a file path"))?;
    let path = fs::canonicalize(parent)?.join(name);
    private_file(&path)?;
    let mut db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(WAIT)?;
    // foreign_keys must be disabled outside a transaction for the v1 rebuild;
    // every connection re-enables and verifies enforcement before use.
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=OFF;")?;
    initialize(&mut db, &path)?;
    db.execute_batch("PRAGMA foreign_keys=ON;")?;
    let enabled: i32 = db.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    if enabled != 1 {
        return Err(invalid("Board database requires foreign key enforcement"));
    }
    // journal_mode persists, so only enable it after validating the file.
    // Another opener may be finishing initialization. SQLite can skip the
    // busy handler when upgrading to WAL; only retry this idempotent pragma.
    let start = Instant::now();
    let mode: String = loop {
        match db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0)) {
            Err(error)
                if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
                    && start.elapsed() < WAIT =>
            {
                std::thread::sleep(Duration::from_millis(20))
            }
            result => break result?,
        }
    };
    if mode != "wal" {
        return Err(invalid("Board database requires SQLite WAL mode"));
    }
    Ok(db)
}

#[cfg(test)]
pub(super) fn v1_schema() -> String {
    storage_schema(true)
}

#[cfg(test)]
pub(super) fn validate(db: &Connection, v1: bool) -> Result<()> {
    validate_schema(db, if v1 { &V1_OBJECTS } else { &V2_OBJECTS })
}

#[cfg(test)]
pub(super) fn backup_location(path: &Path) -> PathBuf {
    backup_path(path)
}

#[cfg(test)]
#[path = "database_test.rs"]
mod tests;
