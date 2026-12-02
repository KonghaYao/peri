//! 锚定原子写：目录创建、覆盖、符号链接/保留布局、提交前后复核、回滚与超时。

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::errors::ErrorCode;

use super::super::write::WriteHooks;
use super::write_confined;

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("root");
        fs::create_dir_all(root.join("sbx_test").join("workspace")).unwrap();
        Self {
            _directory: directory,
            root,
        }
    }

    fn workspace(&self) -> PathBuf {
        self.root.join("sbx_test").join("workspace")
    }
}

fn far_deadline() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn components(rest: &[&str]) -> Vec<String> {
    let mut names = vec!["sbx_test".to_owned(), "workspace".to_owned()];
    names.extend(rest.iter().map(|name| (*name).to_owned()));
    names
}

fn temporary_names(directory: &PathBuf) -> Vec<String> {
    fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".peri-") && name.ends_with(".tmp"))
        .collect()
}

fn assert_error(result: Result<(), crate::errors::SwarmError>, code: ErrorCode, message: &str) {
    let error = result.expect_err("write must fail");
    assert_eq!(error.code(), code);
    assert_eq!(error.message(), message);
}

#[test]
fn creates_missing_directories_and_replaces_atomically() {
    let fixture = Fixture::new();
    write_confined(
        &fixture.root,
        &components(&["a", "b", "c.txt"]),
        b"hello",
        far_deadline(),
        WriteHooks::default(),
    )
    .unwrap();

    let target = fixture.workspace().join("a/b/c.txt");
    assert_eq!(fs::read(&target).unwrap(), b"hello");
    let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let directory_mode = fs::metadata(fixture.workspace().join("a"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(directory_mode, 0o700);
    assert!(temporary_names(&fixture.workspace().join("a/b")).is_empty());

    write_confined(
        &fixture.root,
        &components(&["a", "b", "c.txt"]),
        b"second",
        far_deadline(),
        WriteHooks::default(),
    )
    .unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"second");
    assert!(temporary_names(&fixture.workspace().join("a/b")).is_empty());
}

#[test]
fn empty_files_and_workspace_root_layout_are_supported() {
    let fixture = Fixture::new();
    write_confined(
        &fixture.root,
        &components(&["empty.txt"]),
        b"",
        far_deadline(),
        WriteHooks::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(fixture.workspace().join("empty.txt")).unwrap(),
        b""
    );
}

#[test]
fn refuses_symlinked_directories_and_targets_without_touching_outside() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let outside_file = outside.join("target.txt");
    fs::write(&outside_file, b"outside").unwrap();

    // 父目录是符号链接：不跟随、不写入锚点之外。
    symlink(&outside, fixture.workspace().join("link")).unwrap();
    assert_error(
        write_confined(
            &fixture.root,
            &components(&["link", "escape.txt"]),
            b"nope",
            far_deadline(),
            WriteHooks::default(),
        ),
        ErrorCode::FileConflict,
        "workspace layout is not a managed directory.",
    );
    assert!(!outside.join("escape.txt").exists());

    // 目标本身是符号链接：按冲突拒绝，外部文件保持原样。
    symlink(&outside_file, fixture.workspace().join("alias.txt")).unwrap();
    assert_error(
        write_confined(
            &fixture.root,
            &components(&["alias.txt"]),
            b"nope",
            far_deadline(),
            WriteHooks::default(),
        ),
        ErrorCode::FileConflict,
        "target exists and is not a regular file.",
    );
    assert_eq!(fs::read(&outside_file).unwrap(), b"outside");
}

#[test]
fn refuses_directory_targets_and_non_directory_layout() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.workspace().join("dir")).unwrap();
    assert_error(
        write_confined(
            &fixture.root,
            &components(&["dir"]),
            b"nope",
            far_deadline(),
            WriteHooks::default(),
        ),
        ErrorCode::FileConflict,
        "target exists and is not a regular file.",
    );

    let broken = Fixture::new();
    fs::remove_dir_all(broken.workspace()).unwrap();
    fs::write(broken.root.join("sbx_test").join("workspace"), b"file").unwrap();
    assert_error(
        write_confined(
            &broken.root,
            &components(&["a.txt"]),
            b"nope",
            far_deadline(),
            WriteHooks::default(),
        ),
        ErrorCode::FileConflict,
        "workspace layout is not a managed directory.",
    );
}

#[test]
fn missing_root_is_a_conflict() {
    let fixture = Fixture::new();
    fs::remove_dir_all(fixture.root.join("sbx_test")).unwrap();
    fs::remove_dir_all(&fixture.root).unwrap();
    assert_error(
        write_confined(
            &fixture.root,
            &components(&["a.txt"]),
            b"nope",
            far_deadline(),
            WriteHooks::default(),
        ),
        ErrorCode::FileConflict,
        "workspace root is not a real directory.",
    );
}

#[test]
fn replaced_directory_between_checks_rolls_back_only_its_own_temp() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let moved = fixture.root.join("sbx_test").join("workspace-moved");
    let hook_workspace = workspace.clone();
    let hook_moved = moved.clone();
    let hooks = WriteHooks {
        before_commit: Some(Box::new(move || {
            fs::rename(&hook_workspace, &hook_moved).unwrap();
            fs::create_dir(&hook_workspace).unwrap();
        })),
        ..WriteHooks::default()
    };
    assert_error(
        write_confined(
            &fixture.root,
            &components(&["a.txt"]),
            b"payload",
            far_deadline(),
            hooks,
        ),
        ErrorCode::FileConflict,
        "workspace directory changed while writing.",
    );

    // 临时文件写在旧目录里，回滚按旧目录 fd 删除；新目录完全没有写入。
    assert!(temporary_names(&moved).is_empty());
    assert!(!moved.join("a.txt").exists());
    assert!(fs::read_dir(&workspace).unwrap().next().is_none());
}

#[test]
fn deadline_before_commit_removes_the_temp_and_reports_unknown() {
    let fixture = Fixture::new();
    let hooks = WriteHooks {
        before_commit: Some(Box::new(|| std::thread::sleep(Duration::from_millis(80)))),
        ..WriteHooks::default()
    };
    let deadline = Instant::now() + Duration::from_millis(20);
    assert_error(
        write_confined(
            &fixture.root,
            &components(&["slow.txt"]),
            b"payload",
            deadline,
            hooks,
        ),
        ErrorCode::WriteOutcomeUnknown,
        "confined workspace write timed out; the file may have been committed.",
    );
    assert!(!fixture.workspace().join("slow.txt").exists());
    assert!(temporary_names(&fixture.workspace()).is_empty());
}

#[test]
fn expired_deadline_fails_before_any_file_is_created() {
    let fixture = Fixture::new();
    let deadline = Instant::now();
    assert_error(
        write_confined(
            &fixture.root,
            &components(&["late", "file.txt"]),
            b"payload",
            deadline,
            WriteHooks::default(),
        ),
        ErrorCode::WriteOutcomeUnknown,
        "confined workspace write timed out; the file may have been committed.",
    );
    assert!(!fixture.workspace().join("late").exists());
}
