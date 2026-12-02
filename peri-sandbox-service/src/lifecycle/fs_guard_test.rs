//! 目录守卫：macOS tmp 信任校验、0700 创建、符号链接拒绝与停止清理。
//!
//! 使用临时目录构造 `SandboxLayout`（macOS provider 但 tmp 指向 tempdir），避免测试
//! 触碰真实 `/private/tmp`。

use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::PathBuf;

use super::*;

const SANDBOX_ID: &str = "sbx_0123456789abcdef0123456789abcdef";

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    layout: SandboxLayout,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("sandboxes");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sandbox_root = root.join(SANDBOX_ID);
        let layout = SandboxLayout {
            sandbox_root: sandbox_root.clone(),
            workspace: sandbox_root.join("workspace"),
            home: sandbox_root.join("home"),
            tmp: directory.path().join("macos-tmp"),
            policy: sandbox_root.join("policy.json"),
        };
        Self {
            _directory: directory,
            root,
            layout,
        }
    }

    fn prepare(&self) -> Result<(), SwarmError> {
        prepare_layout(ProviderKind::MacosProcessGroup, &self.layout)
    }
}

fn mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_symlinked_macos_tmp_is_rejected_and_never_written_through() {
    let fixture = Fixture::new();
    let attacker = fixture._directory.path().join("attacker");
    std::fs::create_dir(&attacker).unwrap();
    std::fs::set_permissions(&attacker, std::fs::Permissions::from_mode(0o777)).unwrap();
    symlink(&attacker, &fixture.layout.tmp).unwrap();

    let error = fixture.prepare().unwrap_err();
    assert_eq!(error.code(), ErrorCode::Conflict);
    assert_eq!(
        error.message(),
        format!("untrusted sandbox tmp: {}", fixture.layout.tmp.display())
    );
    assert!(
        fixture.layout.tmp.is_symlink(),
        "the guard must not replace the attacker's link"
    );
    assert!(
        !attacker.join("claude").exists(),
        "the sandbox must not write through the symlink"
    );
}

#[test]
fn a_wide_or_foreign_macos_tmp_is_rejected() {
    let fixture = Fixture::new();
    std::fs::create_dir(&fixture.layout.tmp).unwrap();
    std::fs::set_permissions(&fixture.layout.tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
    let error = fixture.prepare().unwrap_err();
    assert_eq!(error.code(), ErrorCode::Conflict);
    assert!(error.message().contains("untrusted sandbox tmp"));

    std::fs::set_permissions(&fixture.layout.tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
    let owner = std::fs::metadata(&fixture.layout.tmp).unwrap().uid();
    validate_trusted_tmp(&fixture.layout.tmp, owner).unwrap();
    let error = validate_trusted_tmp(&fixture.layout.tmp, owner + 1).unwrap_err();
    assert_eq!(error.code(), ErrorCode::Conflict);
    assert!(error.message().contains("untrusted sandbox tmp"));
}

#[test]
fn a_clean_layout_creates_every_directory_with_0700() {
    let fixture = Fixture::new();
    fixture.prepare().unwrap();
    for directory in [
        fixture.layout.sandbox_root.clone(),
        fixture.layout.workspace.clone(),
        fixture.layout.home.clone(),
        fixture.layout.home.join(".config"),
        fixture.layout.home.join(".git-template"),
        fixture.layout.tmp.clone(),
        fixture.layout.tmp.join("claude"),
    ] {
        assert!(directory.is_dir(), "{} must exist", directory.display());
        assert_eq!(
            mode(&directory),
            0o700,
            "{} must be 0700",
            directory.display()
        );
    }
    assert!(
        !fixture.layout.home.join("tmp").exists(),
        "the macOS layout keeps TMPDIR outside home"
    );
}

#[test]
fn a_process_group_layout_creates_home_tmp_and_claude() {
    let fixture = Fixture::new();
    // 非 macOS 布局与 `launch::layout_for` 一致：TMPDIR = `home/tmp`，
    // `CLAUDE_CODE_TMPDIR` = `home/tmp/claude`。
    let layout = SandboxLayout {
        tmp: fixture.layout.home.join("tmp"),
        ..fixture.layout.clone()
    };
    prepare_layout(ProviderKind::LinuxProcessGroup, &layout).unwrap();
    for directory in [layout.tmp.clone(), layout.tmp.join("claude")] {
        assert!(directory.is_dir(), "{} must exist", directory.display());
        assert_eq!(
            mode(&directory),
            0o700,
            "{} must be 0700",
            directory.display()
        );
    }
    assert!(
        !fixture.layout.tmp.exists(),
        "the process-group layout must not create the macOS tmp path"
    );
}

#[test]
fn a_symlink_inside_the_managed_root_is_rejected() {
    let fixture = Fixture::new();
    let outside = fixture._directory.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    symlink(&outside, &fixture.layout.sandbox_root).unwrap();

    let error = fixture.prepare().unwrap_err();
    assert_eq!(error.code(), ErrorCode::Conflict);
    assert!(
        error.message().contains("symlink in managed path"),
        "{}",
        error.message()
    );
    assert!(!outside.join("workspace").exists());
}

#[test]
fn workspace_preparation_rejects_a_symlinked_sandbox_root() {
    let fixture = Fixture::new();
    let outside = fixture._directory.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    symlink(&outside, &fixture.layout.sandbox_root).unwrap();

    let error = prepare_workspace(
        &fixture.root,
        &fixture.layout.sandbox_root,
        &fixture.layout.workspace,
    )
    .unwrap_err();
    assert_eq!(error.code(), ErrorCode::Conflict);
    assert!(!outside.join("workspace").exists());
}

#[test]
fn stop_removes_a_trusted_tmp_and_refuses_an_untrusted_one() {
    let fixture = Fixture::new();
    fixture.prepare().unwrap();
    assert!(fixture.layout.tmp.is_dir());

    remove_macos_tmp(&fixture.layout.tmp).unwrap();
    assert!(!fixture.layout.tmp.exists(), "trusted tmp is removed");

    let attacker = fixture._directory.path().join("attacker");
    std::fs::create_dir(&attacker).unwrap();
    symlink(&attacker, &fixture.layout.tmp).unwrap();
    let error = remove_macos_tmp(&fixture.layout.tmp).unwrap_err();
    assert_eq!(error.code(), ErrorCode::Conflict);
    assert!(error.message().contains("untrusted sandbox tmp"));
    assert!(
        attacker.is_dir(),
        "an untrusted tmp target must not be deleted"
    );
}
