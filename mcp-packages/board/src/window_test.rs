use super::*;
use crate::input::BoardInstanceInput;
use serde_json::Value;
use std::fs;
use tempfile::TempDir;

struct BoardFixture {
    temp: TempDir,
    root: PathBuf,
    storage: PathBuf,
}

impl BoardFixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).unwrap();
        let storage = temp.path().join("private");
        Self {
            temp,
            root: fs::canonicalize(root).unwrap(),
            storage,
        }
    }

    fn input(&self, session: &str) -> BoardInstanceInput {
        BoardInstanceInput::with_storage(
            self.root.clone(),
            session.to_owned(),
            Some(self.storage.clone()),
        )
    }

    fn other_board(&self) -> BoardInstanceInput {
        let root = self.temp.path().join("second");
        fs::create_dir_all(&root).unwrap();
        BoardInstanceInput::with_storage(
            fs::canonicalize(root).unwrap(),
            "session".to_owned(),
            Some(self.storage.clone()),
        )
    }

    async fn scope(&self, input: &BoardInstanceInput) -> BoardScope {
        input.scope().await.unwrap()
    }
}

fn metadata(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[tokio::test]
async fn window_slots_allocate_lowest_free_and_reuse_same_window() {
    let fixture = BoardFixture::new();
    let alpha = fixture.input("alpha");
    let beta = fixture.input("beta");
    let scope = fixture.scope(&alpha).await;

    let first = WindowInstance::new();
    assert!(Uuid::parse_str(first.instance_id()).is_ok());
    let a = first.bind(&alpha).await;
    assert_eq!(a.slot, 1);
    assert_eq!(a.instance_id, first.instance_id());
    // Same window, different session on the same Board reuses the same slot lock.
    assert_eq!(first.bind(&beta).await, a);
    // Clones of the host-level handle share the window identity and slot cache.
    assert_eq!(first.clone().bind(&alpha).await, a);

    let second = WindowInstance::new();
    let third = WindowInstance::new();
    let b = second.bind(&alpha).await;
    let c = third.bind(&alpha).await;
    assert_eq!((b.slot, c.slot), (2, 3));
    assert_ne!(a.instance_id, b.instance_id);
    assert_ne!(b.instance_id, c.instance_id);

    let board_dir = scope
        .data
        .join("board-windows")
        .join(safe_component(&scope.board_id));
    for slot in 1..=3 {
        let path = board_dir.join(format!("slot-{slot}.lock"));
        let meta = metadata(&path);
        assert_eq!(meta["kind"], "window-slot");
        assert_eq!(meta["slot"], slot);
        assert_eq!(meta["pid"], std::process::id());
        assert!(meta["startedAt"].is_u64());
    }
    let slot_one = metadata(&board_dir.join("slot-1.lock"));
    assert_eq!(slot_one["instanceId"], first.instance_id());
    let slot_two = metadata(&board_dir.join("slot-2.lock"));
    assert_eq!(slot_two["instanceId"], second.instance_id());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&board_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    // Dropping a window releases its slot lock; the lowest free slot is reused
    // and lock files are retained as diagnostics.
    drop(second);
    let fourth = WindowInstance::new();
    let d = fourth.bind(&alpha).await;
    assert_eq!(d.slot, 2);
    assert_eq!(d.instance_id, fourth.instance_id());
    assert!(board_dir.join("slot-2.lock").is_file());
    assert_eq!(
        metadata(&board_dir.join("slot-2.lock"))["instanceId"],
        fourth.instance_id()
    );

    // Another Board in the same data directory has its own slot namespace and
    // still starts at 1; the same window identity is reused per Board.
    let other = fixture.other_board();
    let other_scope = fixture.scope(&other).await;
    assert_ne!(scope.board_id, other_scope.board_id);
    let other_binding = first.bind(&other).await;
    assert_eq!(other_binding.instance_id, first.instance_id());
    assert_eq!(other_binding.slot, 1);
    let other_slot = other_scope
        .data
        .join("board-windows")
        .join(safe_component(&other_scope.board_id))
        .join("slot-1.lock");
    assert!(other_slot.is_file());
}

#[tokio::test]
async fn window_wake_locks_leave_board_schema_v2_strict() {
    let fixture = BoardFixture::new();
    let input = fixture.input("alpha");
    let scope = fixture.scope(&input).await;
    let window = WindowInstance::new();
    let identity = window.bind(&input).await;
    assert_eq!(identity.slot, 1);
    let wake = BoardWake::prepare(&input, &identity).await;
    assert_eq!(wake.role(), WakeRole::Owner);

    let project = input.project().await.unwrap();
    drop(project);
    input.close().await.unwrap();

    let db = rusqlite::Connection::open(scope.data.join("board.sqlite")).unwrap();
    let version: i32 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 2);
    let tables: Vec<String> = db
        .prepare(
            "SELECT name FROM sqlite_schema
             WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        tables,
        [
            "board_events",
            "board_state",
            "boards",
            "peri_attempt",
            "peri_delivery",
            "peri_feed",
            "peri_member",
            "peri_plan",
            "peri_result",
        ]
    );
    let columns: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('boards') ORDER BY cid")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(columns, ["board_id"]);
    drop(db);
    wake.release();
}

#[tokio::test]
async fn wake_lock_has_one_owner_and_observer_can_upgrade_after_release() {
    let fixture = BoardFixture::new();
    let lock_handle = fixture.input("alpha");
    let other_handle = fixture.input("alpha");
    let w1 = WindowIdentity::new("window-1", 1);
    let w2 = WindowIdentity::new("window-2", 2);

    let wake1 = BoardWake::prepare(&lock_handle, &w1).await;
    assert_eq!(wake1.role(), WakeRole::Owner);
    let scope = fixture.scope(&lock_handle).await;
    let wake_dir = scope
        .data
        .join("board-wake")
        .join(safe_component(&scope.board_id));
    let path = wake_dir.join(format!("{}.lock", safe_component("alpha")));
    assert!(path.is_file());
    assert_eq!(metadata(&path)["kind"], "wake");
    assert_eq!(metadata(&path)["instanceId"], "window-1");
    assert_eq!(metadata(&path)["slot"], 1);
    assert_eq!(metadata(&path)["pid"], std::process::id());

    let wake2 = BoardWake::prepare(&other_handle, &w2).await;
    assert_eq!(wake2.role(), WakeRole::Observer);
    assert_eq!(wake2.try_upgrade(), WakeRole::Observer);

    // Different session ids hold independent wake locks.
    let beta = fixture.input("beta");
    let wake_beta = BoardWake::prepare(&beta, &w1).await;
    assert_eq!(wake_beta.role(), WakeRole::Owner);

    // Releasing the owner lock lets a surviving observer take over.
    wake1.release();
    assert_eq!(wake2.try_upgrade(), WakeRole::Owner);
    assert!(path.is_file(), "lock file must not be deleted on release");
    assert_eq!(metadata(&path)["instanceId"], "window-2");

    // A new handle still sees the upgraded owner as held.
    let w3 = WindowIdentity::new("window-3", 3);
    let wake3 = BoardWake::prepare(&lock_handle, &w3).await;
    assert_eq!(wake3.role(), WakeRole::Observer);
    wake2.release();
    assert_eq!(wake3.try_upgrade(), WakeRole::Owner);

    // Direct primitive matches the shared handle behavior.
    let lock = SessionWakeLock::prepare(&lock_handle).await.unwrap();
    assert!(matches!(lock.try_acquire(&w1), WakeAttempt::Observer));
    wake3.release();
    let owner = match lock.try_acquire(&w1) {
        WakeAttempt::Owner(owner) => owner,
        other => panic!("expected owner after release, got {other:?}"),
    };
    assert_eq!(owner.path(), path.as_path());
    drop(owner);
    assert_eq!(wake_beta.role(), WakeRole::Owner);
}

#[tokio::test]
async fn wake_paths_encode_session_components_and_reject_traversal() {
    for raw in ["../escape", "a/b\\c", "..", "", "会话/../x"] {
        let encoded = safe_component(raw);
        assert!(!encoded.is_empty());
        assert!(
            !encoded.contains('/') && !encoded.contains('\\'),
            "{encoded}"
        );
        assert!(encoded != "." && encoded != "..", "{encoded}");
        assert!(
            encoded
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '%')),
            "unexpected component {encoded}"
        );
    }
    let long = "x".repeat(600);
    let bounded = safe_component(&long);
    assert!(bounded.len() <= 200, "{}", bounded.len());
    assert_ne!(safe_component(&"y".repeat(600)), safe_component(&long));

    let fixture = BoardFixture::new();
    let input = fixture.input("../../outside");
    let scope = fixture.scope(&input).await;
    let wake = BoardWake::prepare(&input, &WindowIdentity::new("w", 1)).await;
    assert_eq!(wake.role(), WakeRole::Owner);
    let lock = SessionWakeLock::prepare(&input).await.unwrap();
    let expected_parent = scope.data.join("board-wake").join(&scope.board_id);
    assert_eq!(lock.path().parent().unwrap(), expected_parent);
    assert!(lock.path().starts_with(scope.data.join("board-wake")));
    assert!(lock
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .ends_with(".lock"));
    assert!(!fixture.temp.path().join("outside.lock").exists());
    assert!(!fixture.temp.path().join("..").join("outside.lock").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn private_lock_dirs_reject_symlinks() {
    use std::os::unix::fs::symlink;

    let fixture = BoardFixture::new();
    let input = fixture.input("alpha");
    let scope = fixture.scope(&input).await;
    fs::create_dir_all(&scope.data).unwrap();
    let target = fixture.temp.path().join("outside-target");
    fs::create_dir_all(&target).unwrap();

    symlink(&target, scope.data.join("board-wake")).unwrap();
    let wake = BoardWake::prepare(&input, &WindowIdentity::new("w", 1)).await;
    assert_eq!(wake.role(), WakeRole::LegacyWakeAll);
    assert!(wake.is_degraded());
    assert!(fs::read_dir(&target).unwrap().next().is_none());

    symlink(&target, scope.data.join("board-windows")).unwrap();
    let instance = WindowInstance::new();
    assert_eq!(instance.bind(&input).await.slot, 0);
    assert!(fs::read_dir(&target).unwrap().next().is_none());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&scope.data).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}

#[tokio::test]
async fn lock_directory_or_lock_errors_are_explicit_legacy_wake_all() {
    let fixture = BoardFixture::new();
    let input = fixture.input("alpha");
    let scope = fixture.scope(&input).await;
    fs::create_dir_all(&scope.data).unwrap();
    // A regular file where the private wake root must be created.
    fs::write(scope.data.join("board-wake"), b"not a directory").unwrap();
    let blocked = BoardWake::prepare(&input, &WindowIdentity::new("w", 1)).await;
    assert_eq!(blocked.role(), WakeRole::LegacyWakeAll);
    assert!(blocked.is_degraded());
    assert_eq!(blocked.try_upgrade(), WakeRole::LegacyWakeAll);

    // Valid private directories but an unusable lock target (a directory at
    // the computed lock file path).
    let fixture = BoardFixture::new();
    let input = fixture.input("alpha");
    let scope = fixture.scope(&input).await;
    let board_dir = scope
        .data
        .join("board-wake")
        .join(safe_component(&scope.board_id));
    fs::create_dir_all(&board_dir).unwrap();
    fs::create_dir(board_dir.join(format!("{}.lock", safe_component("alpha")))).unwrap();
    let broken = BoardWake::prepare(&input, &WindowIdentity::new("w", 1)).await;
    assert_eq!(broken.role(), WakeRole::LegacyWakeAll);
    assert!(broken.is_degraded());
    assert_eq!(broken.try_upgrade(), WakeRole::LegacyWakeAll);

    // A slot lock failure is diagnostic only: the window still binds with
    // diagnostic slot 0 and never blocks admission.
    let fixture = BoardFixture::new();
    let input = fixture.input("alpha");
    let scope = fixture.scope(&input).await;
    fs::create_dir_all(&scope.data).unwrap();
    fs::write(scope.data.join("board-windows"), b"not a directory").unwrap();
    let instance = WindowInstance::new();
    assert_eq!(instance.bind(&input).await.slot, 0);
}
