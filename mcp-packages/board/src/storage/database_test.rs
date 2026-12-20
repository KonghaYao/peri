use super::*;
use crate::storage::{sql, PeriSqliteBackend};
use rs_board::{core::Request, Backend, EmbeddedBoard};
use rusqlite::params;
use serde_json::json;
use std::collections::BTreeMap;
use tempfile::tempdir;

const DATA_TABLES: [&str; 8] = [
    "board_state",
    "board_events",
    "peri_plan",
    "peri_attempt",
    "peri_result",
    "peri_feed",
    "peri_member",
    "peri_delivery",
];

struct BoardSeed {
    id: &'static str,
    revision: i64,
    body: Vec<u8>,
    events: Vec<(i64, Vec<u8>)>,
}

fn generated_boards() -> Vec<BoardSeed> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("seed.sqlite");
    for (id, texts) in [
        ("project", &["alpha", "beta"][..]),
        ("other", &["gamma"][..]),
    ] {
        let board = EmbeddedBoard::new(PeriSqliteBackend::open(&path, id).unwrap());
        for text in texts {
            let request = Request::new("POST", "/messages")
                .as_user(crate::domain::PRINCIPAL, None)
                .with_body(json!({"channel":"work","text":text}));
            board
                .transact(|commands, _| commands.execute(&request))
                .unwrap();
        }
    }
    let db = Connection::open(&path).unwrap();
    ["project", "other"]
        .into_iter()
        .map(|id| {
            let (revision, body): (i64, Vec<u8>) = db
                .query_row(
                    "SELECT revision, body FROM board_state WHERE board_id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let mut stmt = db
                .prepare("SELECT seq, body FROM board_events WHERE board_id=?1 ORDER BY seq")
                .unwrap();
            let events = stmt
                .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            BoardSeed {
                id,
                revision,
                body,
                events,
            }
        })
        .collect()
}

fn create_v1(path: &Path, journal: &str) -> Connection {
    let seeds = generated_boards();
    private_file(path).unwrap();
    let db = Connection::open(path).unwrap();
    let mode: String = db
        .query_row(&format!("PRAGMA journal_mode={journal}"), [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, journal.to_ascii_lowercase());
    db.execute_batch(&v1_schema()).unwrap();
    db.pragma_update(None, "application_id", APPLICATION_ID)
        .unwrap();
    db.pragma_update(None, "user_version", V1_FORMAT).unwrap();
    db.execute_batch(
        "INSERT INTO boards(board_id, owner_id, generation, expires_ms) VALUES
            ('project', NULL, 0, NULL),
            ('other', 'legacy-owner', 7, 123456789);
         INSERT INTO peri_plan(board_id,session_id,request_id,digest,channel,phase) VALUES
            ('project','session-a','request-1','sha256:digest-1','work','open'),
            ('project','session-b','request-2','sha256:digest-2','ops','paused'),
            ('project','session-c','request-3','sha256:digest-3','work','canceled');
         INSERT INTO peri_feed(board_id,event_cursor,generation) VALUES
            ('project','5',5),
            ('other','0',0);
         INSERT INTO peri_member(board_id,actor,joined_generation,inbox_cursor,watch_channel,watch_since,scan_seq) VALUES
            ('project','coordinator',5,3,'work',1000,7),
            ('project','human',5,0,NULL,NULL,NULL),
            ('other','coordinator',0,0,NULL,NULL,NULL);
         INSERT INTO peri_delivery(board_id,session_id,delivery_id,state,actor,task_id,message_id) VALUES
            ('project','session-a','delivery-1','pending','coordinator','task-1','message-1'),
            ('project','session-a','delivery-2','acked',NULL,NULL,NULL),
            ('other','session-z','delivery-z','acked',NULL,NULL,NULL);",
    )
    .unwrap();
    for seed in &seeds {
        db.execute(
            "INSERT INTO board_state(board_id,revision,body) VALUES(?1,?2,?3)",
            params![seed.id, seed.revision, seed.body],
        )
        .unwrap();
        for (seq, body) in &seed.events {
            db.execute(
                "INSERT INTO board_events(board_id,seq,body) VALUES(?1,?2,?3)",
                params![seed.id, seq, body],
            )
            .unwrap();
        }
    }
    let live = br#"{"id":"task-live","epoch":1,"token":"token-1","until":"2030-01-01T00:00:00Z"}"#;
    db.execute(
        "INSERT INTO peri_attempt(board_id,task_id,epoch,claim_key,actor,revision,
             started_ms,ended_ms,proof,settlement_digest,outcome)
         VALUES('project','task-live',1,'claim-live','contractor-1',2,1000,NULL,?1,NULL,NULL)",
        params![&live[..]],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO peri_attempt(board_id,task_id,epoch,claim_key,actor,revision,
             started_ms,ended_ms,proof,settlement_digest,outcome)
         VALUES('project','task-done',1,'claim-done','contractor-2',3,1000,2000,NULL,'sha256:settled','completed');
         INSERT INTO peri_attempt(board_id,task_id,epoch,claim_key,actor,revision,
             started_ms,ended_ms,proof,settlement_digest,outcome)
         VALUES('project','task-done',2,'claim-done-2','contractor-3',4,3000,4000,NULL,'sha256:failed','failed');
         INSERT INTO peri_attempt(board_id,task_id,epoch,claim_key,actor,revision,
             started_ms,ended_ms,proof,settlement_digest,outcome)
         VALUES('project','task-cancel',1,'claim-cancel','contractor-4',1,5000,6000,NULL,NULL,'canceled');",
    )
    .unwrap();
    db.execute(
        "INSERT INTO peri_result(board_id,task_id,epoch,body) VALUES('project','task-done',1,?1)",
        params![&b"{\"status\":\"done\"}"[..]],
    )
    .unwrap();
    let violations: i64 = db
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(violations, 0);
    db
}

fn dump_table(db: &Connection, table: &str) -> Vec<Vec<String>> {
    let columns: Vec<String> = db
        .prepare(&format!(
            "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
        ))
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let exprs: Vec<String> = columns.iter().map(|c| format!("quote({c})")).collect();
    let list = exprs.join(",");
    let mut stmt = db
        .prepare(&format!("SELECT {list} FROM {table} ORDER BY {list}"))
        .unwrap();
    stmt.query_map([], |row| {
        (0..columns.len())
            .map(|i| row.get::<_, String>(i))
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .unwrap()
    .collect::<rusqlite::Result<Vec<_>>>()
    .unwrap()
}

fn dump(db: &Connection, tables: &[&str]) -> BTreeMap<String, Vec<Vec<String>>> {
    tables
        .iter()
        .map(|table| ((*table).to_owned(), dump_table(db, table)))
        .collect()
}

fn open_error(path: &Path, board_id: &str) -> crate::domain::DomainError {
    match PeriSqliteBackend::open(path, board_id) {
        Ok(_) => panic!("open unexpectedly succeeded"),
        Err(error) => error,
    }
}

#[test]
fn migrates_v1_preserves_rows_and_writes_restorable_private_backup() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let fixture = create_v1(&path, "WAL");
    validate(&fixture, true).unwrap();
    let before = dump(&fixture, &TABLES);
    let before_counts = table_counts(&fixture).unwrap();
    let project_body: Vec<u8> = fixture
        .query_row(
            "SELECT body FROM board_state WHERE board_id='project'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let project_revision: u64 = fixture
        .query_row(
            "SELECT revision FROM board_state WHERE board_id='project'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut events_stmt = fixture
        .prepare("SELECT seq, body FROM board_events WHERE board_id='project' ORDER BY seq")
        .unwrap();
    let project_events: Vec<(u64, Vec<u8>)> = events_stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(!project_events.is_empty());
    drop(events_stmt);
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    assert!(fs::metadata(&wal).unwrap().len() > 0);
    let backup = backup_path(&path);
    assert!(!backup.exists());

    let mut backend = PeriSqliteBackend::open(&path, "project").unwrap();
    let revision = backend
        .transaction(|rows, host| {
            let loaded = rows.load()?;
            assert_eq!(loaded.snapshot, project_body);
            assert_eq!(loaded.events, project_events);
            assert_eq!(
                host.db
                    .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                    .map_err(sql)?,
                "wal"
            );
            assert_eq!(
                host.db
                    .query_row("PRAGMA foreign_keys", [], |r| r.get::<_, u32>(0))
                    .map_err(sql)?,
                1
            );
            rows.revision()
        })
        .unwrap();
    assert_eq!(revision, project_revision);
    drop(backend);

    let db = Connection::open(&path).unwrap();
    let app: i32 = db
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .unwrap();
    let version: i32 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!((app, version), (APPLICATION_ID, FORMAT));
    validate(&db, false).unwrap();
    for table in DATA_TABLES {
        assert_eq!(dump_table(&db, table), before[table], "table {table}");
    }
    assert_eq!(table_counts(&db).unwrap(), before_counts);
    let ids: Vec<String> = db
        .prepare("SELECT board_id FROM boards ORDER BY board_id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(ids, ["other", "project"]);
    let columns: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('boards') ORDER BY cid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(columns, ["board_id"]);
    let residue: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema
             WHERE name LIKE '%rebuilt%' OR sql LIKE '%owner_id%' OR sql LIKE '%expires_ms%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(residue, 0);
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    let violations: i64 = db
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(violations, 0);
    assert_eq!(legacy_detect_format(app, version), Detected::Unsupported);
    drop(db);

    assert!(backup.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(&backup).unwrap();
        assert!(metadata.is_file());
        assert_eq!(metadata.nlink(), 1);
        assert_eq!(metadata.mode() & 0o077, 0);
    }
    let backup_db = Connection::open(&backup).unwrap();
    let backup_app: i32 = backup_db
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .unwrap();
    let backup_version: i32 = backup_db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!((backup_app, backup_version), (APPLICATION_ID, V1_FORMAT));
    validate(&backup_db, true).unwrap();
    assert_eq!(dump(&backup_db, &TABLES), before);
    assert_eq!(table_counts(&backup_db).unwrap(), before_counts);
    assert_eq!(
        backup_db
            .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "delete"
    );
    drop(backup_db);

    let backup_bytes = fs::read(&backup).unwrap();
    let mut again = PeriSqliteBackend::open(&path, "project").unwrap();
    again
        .transaction(|rows, _| {
            assert_eq!(rows.revision()?, project_revision);
            assert!(!rows.load()?.events.is_empty());
            Ok(())
        })
        .unwrap();
    drop(again);
    assert_eq!(fs::read(&backup).unwrap(), backup_bytes);
    drop(fixture);

    let mut names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["board.sqlite", "board.sqlite.v1.bak"]);

    let restored = dir.path().join("restored.sqlite");
    private_file(&restored).unwrap();
    fs::write(&restored, &backup_bytes).unwrap();
    let restored_db = Connection::open(&restored).unwrap();
    validate(&restored_db, true).unwrap();
    assert_eq!(
        detect_format(APPLICATION_ID, V1_FORMAT),
        Detected::V1,
        "restored backup remains readable as v1"
    );
    drop(restored_db);
    let restored_backend = PeriSqliteBackend::open(&restored, "project").unwrap();
    drop(restored_backend);
    let restored_db = Connection::open(&restored).unwrap();
    validate(&restored_db, false).unwrap();
    for table in DATA_TABLES {
        assert_eq!(dump_table(&restored_db, table), before[table]);
    }
    assert!(backup_path(&restored).exists());
}

#[test]
fn migrates_v1_from_delete_journal_mode() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let fixture = create_v1(&path, "DELETE");
    let before = dump(&fixture, &DATA_TABLES);
    let project_revision: u64 = fixture
        .query_row(
            "SELECT revision FROM board_state WHERE board_id='project'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    drop(fixture);
    assert!(!PathBuf::from(format!("{}-wal", path.display())).exists());

    let mut backend = PeriSqliteBackend::open(&path, "project").unwrap();
    let revision = backend
        .transaction(|rows, host| {
            assert_eq!(
                host.db
                    .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                    .map_err(sql)?,
                "wal"
            );
            assert_eq!(
                host.db
                    .query_row("PRAGMA foreign_keys", [], |r| r.get::<_, u32>(0))
                    .map_err(sql)?,
                1
            );
            rows.revision()
        })
        .unwrap();
    assert_eq!(revision, project_revision);
    drop(backend);

    let db = Connection::open(&path).unwrap();
    validate(&db, false).unwrap();
    for table in DATA_TABLES {
        assert_eq!(dump_table(&db, table), before[table]);
    }
    drop(db);
    let backup = Connection::open(backup_path(&path)).unwrap();
    validate(&backup, true).unwrap();
}

#[test]
fn failed_v1_migration_rolls_back_and_keeps_the_v1_backup() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let fixture = create_v1(&path, "WAL");
    let bad = br#"{"id":"1","cursor":"99","type":"message.posted","payload":{}}"#;
    fixture
        .execute(
            "UPDATE board_events SET body=?1 WHERE board_id='project' AND seq=1",
            params![&bad[..]],
        )
        .unwrap();
    let before = dump(&fixture, &TABLES);
    let backup = backup_path(&path);
    assert!(!backup.exists());

    let error = open_error(&path, "project");
    assert!(error.to_string().contains("event log"), "{error}");

    validate(&fixture, true).unwrap();
    assert_eq!(dump(&fixture, &TABLES), before);
    assert_eq!(
        fixture
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap(),
        V1_FORMAT
    );
    let transitional: i64 = fixture
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='boards_rebuilt'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(transitional, 0);

    assert!(backup.exists());
    let backup_db = Connection::open(&backup).unwrap();
    validate(&backup_db, true).unwrap();
    assert_eq!(dump(&backup_db, &TABLES), before);
    assert_eq!(
        backup_db
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap(),
        V1_FORMAT
    );
    drop(backup_db);
    drop(fixture);
    let leftovers: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn backup_failure_leaves_v1_database_byte_for_byte_untouched() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let fixture = create_v1(&path, "WAL");
    let before = dump(&fixture, &TABLES);
    drop(fixture);
    let bytes = fs::read(&path).unwrap();
    let backup = backup_path(&path);
    fs::create_dir(&backup).unwrap();

    let error = open_error(&path, "project");
    assert!(error.to_string().contains("regular file"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), bytes);

    let db = Connection::open(&path).unwrap();
    validate(&db, true).unwrap();
    assert_eq!(dump(&db, &TABLES), before);
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap(),
        V1_FORMAT
    );
}

#[test]
fn private_file_rejects_directories_and_links_before_creation() {
    let dir = tempdir().unwrap();
    let occupied = dir.path().join("occupied.sqlite");
    fs::create_dir(&occupied).unwrap();
    let error = open_error(&occupied, "project");
    assert!(error.to_string().contains("regular file"), "{error}");
    assert!(occupied.is_dir());

    let storage = dir.path().join("storage");
    fs::create_dir(&storage).unwrap();
    let path = storage.join("board.sqlite");
    fs::create_dir(&path).unwrap();
    let error = private_file(&path).unwrap_err();
    assert!(error.to_string().contains("regular file"), "{error}");
    assert!(path.is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let target = dir.path().join("target.sqlite");
        fs::write(&target, b"unrelated").unwrap();
        let link = dir.path().join("link.sqlite");
        symlink(&target, &link).unwrap();
        let error = private_file(&link).unwrap_err();
        assert!(error.to_string().contains("regular file"), "{error}");
        assert_eq!(fs::read(&target).unwrap(), b"unrelated");

        let dangling = dir.path().join("dangling.sqlite");
        symlink(dir.path().join("missing.sqlite"), &dangling).unwrap();
        let error = private_file(&dangling).unwrap_err();
        assert!(error.to_string().contains("regular file"), "{error}");
        assert!(!dir.path().join("missing.sqlite").exists());
    }
}

#[test]
fn rejects_shape_or_format_mismatches_without_migration_writes() {
    let dir = tempdir().unwrap();

    let extra_column = dir.path().join("extra-column.sqlite");
    let fixture = create_v1(&extra_column, "WAL");
    drop(fixture);
    let db = Connection::open(&extra_column).unwrap();
    db.execute("ALTER TABLE boards ADD COLUMN unexpected TEXT", [])
        .unwrap();
    drop(db);
    let bytes = fs::read(&extra_column).unwrap();
    let error = open_error(&extra_column, "project");
    assert!(
        error.to_string().contains("incomplete Peri Board"),
        "{error}"
    );
    assert_eq!(fs::read(&extra_column).unwrap(), bytes);
    assert!(!backup_path(&extra_column).exists());

    let missing = dir.path().join("missing.sqlite");
    let fixture = create_v1(&missing, "WAL");
    fixture.execute("DROP TABLE peri_delivery", []).unwrap();
    drop(fixture);
    let error = open_error(&missing, "project");
    assert!(
        error.to_string().contains("incomplete Peri Board"),
        "{error}"
    );
    assert!(!backup_path(&missing).exists());

    let index = dir.path().join("index.sqlite");
    let fixture = create_v1(&index, "WAL");
    fixture
        .execute_batch(
            "DROP INDEX peri_live_attempt;
             CREATE INDEX peri_live_attempt ON peri_attempt(board_id, task_id);",
        )
        .unwrap();
    drop(fixture);
    let error = open_error(&index, "project");
    assert!(
        error.to_string().contains("incomplete Peri Board"),
        "{error}"
    );
    assert!(!backup_path(&index).exists());

    let extra_object = dir.path().join("extra-object.sqlite");
    let fixture = create_v1(&extra_object, "WAL");
    fixture
        .execute("CREATE TABLE migration_scratch(x INTEGER) STRICT", [])
        .unwrap();
    drop(fixture);
    let error = open_error(&extra_object, "project");
    assert!(
        error.to_string().contains("incomplete Peri Board"),
        "{error}"
    );
    assert!(!backup_path(&extra_object).exists());

    let fake_v2 = dir.path().join("fake-v2.sqlite");
    let fixture = create_v1(&fake_v2, "WAL");
    fixture.pragma_update(None, "user_version", FORMAT).unwrap();
    drop(fixture);
    let error = open_error(&fake_v2, "project");
    assert!(
        error.to_string().contains("incomplete Peri Board"),
        "{error}"
    );
    assert!(!backup_path(&fake_v2).exists());
    let db = Connection::open(&fake_v2).unwrap();
    let columns: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('boards') ORDER BY cid")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert!(columns.iter().any(|name| name == "owner_id"));

    let fresh = dir.path().join("fresh-v2.sqlite");
    drop(PeriSqliteBackend::open(&fresh, "project").unwrap());
    let db = Connection::open(&fresh).unwrap();
    db.execute("ALTER TABLE boards ADD COLUMN owner_id TEXT", [])
        .unwrap();
    drop(db);
    let error = open_error(&fresh, "project");
    assert!(
        error.to_string().contains("incomplete Peri Board"),
        "{error}"
    );
    assert!(!backup_path(&fresh).exists());

    let dropped_index = dir.path().join("dropped-index.sqlite");
    drop(PeriSqliteBackend::open(&dropped_index, "project").unwrap());
    let db = Connection::open(&dropped_index).unwrap();
    db.execute("DROP INDEX peri_live_attempt", []).unwrap();
    drop(db);
    let error = open_error(&dropped_index, "project");
    assert!(
        error.to_string().contains("incomplete Peri Board"),
        "{error}"
    );
    assert!(!backup_path(&dropped_index).exists());

    let future = dir.path().join("future.sqlite");
    drop(PeriSqliteBackend::open(&future, "project").unwrap());
    let db = Connection::open(&future).unwrap();
    db.pragma_update(None, "user_version", FORMAT + 1).unwrap();
    drop(db);
    let error = open_error(&future, "project");
    assert_eq!(error.to_string(), UNSUPPORTED_FORMAT);

    let other_app = dir.path().join("other-app.sqlite");
    drop(PeriSqliteBackend::open(&other_app, "project").unwrap());
    let db = Connection::open(&other_app).unwrap();
    db.pragma_update(None, "application_id", 12345).unwrap();
    drop(db);
    let error = open_error(&other_app, "project");
    assert_eq!(error.to_string(), UNSUPPORTED_FORMAT);
}

#[test]
fn concurrent_openers_migrate_v1_once_and_all_observe_v2() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("board.sqlite");
    let fixture = create_v1(&path, "WAL");
    let before = dump(&fixture, &TABLES);
    let before_counts = table_counts(&fixture).unwrap();
    let project_revision: u64 = fixture
        .query_row(
            "SELECT revision FROM board_state WHERE board_id='project'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    let barrier = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let barrier = &barrier;
            let path = &path;
            handles.push(scope.spawn(move || {
                barrier.wait();
                let mut backend = PeriSqliteBackend::open(path, "project").unwrap();
                backend
                    .transaction(|rows, host| {
                        assert_eq!(rows.revision()?, project_revision);
                        let generation: i64 = host
                            .db
                            .query_row(
                                "SELECT generation FROM peri_feed WHERE board_id='project'",
                                [],
                                |r| r.get(0),
                            )
                            .map_err(sql)?;
                        assert_eq!(generation, 5);
                        let attempts: i64 = host
                            .db
                            .query_row(
                                "SELECT count(*) FROM peri_attempt WHERE board_id='project'",
                                [],
                                |r| r.get(0),
                            )
                            .map_err(sql)?;
                        assert_eq!(attempts, 4);
                        Ok(())
                    })
                    .unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });
    drop(fixture);

    let db = Connection::open(&path).unwrap();
    validate(&db, false).unwrap();
    for table in DATA_TABLES {
        assert_eq!(dump_table(&db, table), before[table]);
    }
    assert_eq!(table_counts(&db).unwrap(), before_counts);
    let backup = Connection::open(backup_path(&path)).unwrap();
    validate(&backup, true).unwrap();
    assert_eq!(dump(&backup, &TABLES), before);
    drop(backup);
    drop(db);

    let mut names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["board.sqlite", "board.sqlite.v1.bak"]);
}
