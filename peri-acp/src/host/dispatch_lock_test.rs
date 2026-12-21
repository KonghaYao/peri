use super::{acquire, lock_path, try_acquire};
use peri_agent::resources::open_session_resources_with;

#[tokio::test]
async fn independent_handles_contend_and_can_take_over_after_drop() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("threads.db");
    let first = open_session_resources_with(Some(database.clone()))
        .await
        .unwrap();
    #[cfg(unix)]
    let alias = {
        let path = dir.path().join("alias.db");
        tokio::fs::symlink(&database, &path).await.unwrap();
        path
    };
    #[cfg(not(unix))]
    let alias = database.clone();
    let second = open_session_resources_with(Some(alias)).await.unwrap();
    let thread = "shared".to_owned();
    let owner = acquire(first.as_ref(), &thread).await.unwrap().unwrap();
    assert!(owner.is_local());
    assert!(acquire(second.as_ref(), &thread).await.unwrap().is_none());

    drop(owner);
    assert!(
        tokio::fs::try_exists(lock_path(&database, &thread).unwrap())
            .await
            .unwrap()
    );
    let next = acquire(second.as_ref(), &thread).await.unwrap().unwrap();
    assert!(next.is_local());
    assert!(acquire(first.as_ref(), &thread).await.unwrap().is_none());
}

#[tokio::test]
async fn separate_databases_and_threads_do_not_serialize_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let first = open_session_resources_with(Some(dir.path().join("one.db")))
        .await
        .unwrap();
    let second = open_session_resources_with(Some(dir.path().join("two.db")))
        .await
        .unwrap();
    let thread = "A".to_owned();
    let _owner = acquire(first.as_ref(), &thread).await.unwrap().unwrap();
    let other_database = acquire(second.as_ref(), &thread).await.unwrap().unwrap();
    let other_thread = acquire(first.as_ref(), &"a".to_owned())
        .await
        .unwrap()
        .unwrap();
    assert!(other_database.is_local() && other_thread.is_local());
}

#[tokio::test]
async fn read_only_resources_do_not_create_a_lock_file() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("threads.db");
    let _writer = open_session_resources_with(Some(database.clone()))
        .await
        .unwrap();
    let reader = peri_resources::sessions::SessionResourcesImpl::open_existing_read_only(&database)
        .await
        .unwrap();
    let thread = "history".to_owned();
    let guard = acquire(&reader, &thread).await.unwrap().unwrap();
    assert!(!guard.is_local());
    assert!(
        !tokio::fs::try_exists(lock_path(&database, &thread).unwrap())
            .await
            .unwrap()
    );
}

#[test]
fn unusual_thread_ids_never_become_path_components() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("library.db");
    let thread = "../private/🔒\\..\0".repeat(1024);
    let path = lock_path(&database, &thread).unwrap();
    assert_eq!(path.parent(), Some(dir.path()));
    let key = path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix(".peri-dispatch-")
        .unwrap()
        .strip_suffix(".lock")
        .unwrap();
    assert_eq!(key.len(), 64);
    assert!(key
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
    let _guard = try_acquire(&path).unwrap().unwrap();
    assert!(try_acquire(&path).unwrap().is_none());
}

#[test]
fn invalid_or_unopenable_lock_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = lock_path(&dir.path().join("threads.db"), "thread").unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(try_acquire(&path).is_err());
    assert!(try_acquire(&dir.path().join("missing/lock")).is_err());
    #[cfg(unix)]
    {
        let link = dir.path().join("symlink");
        let file = dir.path().join("other-file");
        std::fs::write(&file, b"other").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(try_acquire(&link).is_err());
    }
}

#[cfg(unix)]
#[test]
fn database_names_with_distinct_non_utf8_bytes_have_distinct_locks() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join(OsStr::from_bytes(b"library-\xff.db"));
    let second = dir.path().join(OsStr::from_bytes(b"library-\xfe.db"));
    let _first = try_acquire(&lock_path(&first, "same").unwrap())
        .unwrap()
        .unwrap();
    assert!(try_acquire(&lock_path(&second, "same").unwrap())
        .unwrap()
        .is_some());
}

#[cfg(windows)]
#[test]
fn database_case_aliases_contend_for_the_same_lock() {
    let dir = tempfile::tempdir().unwrap();
    let first = lock_path(&dir.path().join("Threads.db"), "same").unwrap();
    let second = lock_path(&dir.path().join("THREADS.DB"), "same").unwrap();
    let _first = try_acquire(&first).unwrap().unwrap();
    assert!(try_acquire(&second).unwrap().is_none());
}
