//! S6 provider launcher 集成：选择结果 → 实际 argv → 起停，全部走同一份 plan。
//!
//! 本机没有真实的 SRT（`@anthropic-ai/sandbox-runtime` 未安装）与 macOS
//! `sandbox-exec` 隔离环境，因此这里用一个**假的 SRT CLI**：它把收到的 argv 记录到
//! 文件，再 `exec` `--` 之后的命令（真实 worker = 同一二进制的隐藏 `mcp-start`）。
//! 覆盖的是 launcher 的 argv 形状、SRT preflight（policy/SRT CLI）与 `ProcessTree`
//! 停止路径；**不**覆盖 SRT 的真实隔离语义（见任务契约与报告的 NOT_RUN 项）。
//!
//! 脚本由 `tests/provider_launcher.rs` 在临时目录生成，不进入仓库。

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use peri_sandbox::lifecycle::launch::SrtRuntime;
use peri_sandbox::lifecycle::provider::ProviderKind;
use peri_sandbox::lifecycle::worker::{LaunchFailureCode, ProcessLauncher, WorkerSpec};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_peri-sandbox"))
}

fn spec(root: &Path, sandbox_id: &str) -> WorkerSpec {
    WorkerSpec {
        sandbox_id: sandbox_id.to_owned(),
        run_id: "run_0123456789abcdef01234567".to_owned(),
        workspace_path: root.join(sandbox_id).join("workspace"),
    }
}

/// 假 SRT CLI：`--settings <policy> -- <program> <args…>`；记录 argv 后原样 exec。
fn fake_srt(directory: &Path) -> (PathBuf, PathBuf) {
    let script = directory.join("fake-srt.sh");
    let argv_file = directory.join("argv.txt");
    let body = format!(
        "#!/bin/sh\nset -e\nprintf '%s\\n' \"$@\" > '{}'\nshift 2\nshift\nexec \"$@\"\n",
        argv_file.display()
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script, argv_file)
}

fn prepare_sandbox(root: &Path, sandbox_id: &str) -> PathBuf {
    let sandbox = root.join(sandbox_id);
    let workspace = sandbox.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(sandbox.join("policy.json"), "{}").unwrap();
    workspace
}

fn launcher(script: &Path, provider: ProviderKind) -> ProcessLauncher {
    ProcessLauncher::with_executable(
        binary(),
        provider,
        Some(SrtRuntime::new(script)),
        Duration::from_secs(45),
        Duration::from_secs(5),
    )
}

/// macOS 的布局把 TMPDIR 固定到 `/private/tmp/peri-<16 位>`。
#[cfg(target_os = "macos")]
fn macos_tmp_path(sandbox_id: &str) -> PathBuf {
    let suffix: String = sandbox_id.chars().skip(4).take(16).collect();
    Path::new("/private/tmp").join(format!("peri-{suffix}"))
}

/// 测试结束清理；正常路径由 worker 的 `removeMacTmp` 等价实现删除。
#[cfg(target_os = "macos")]
fn remove_macos_tmp(sandbox_id: &str) {
    let _ = std::fs::remove_dir_all(macos_tmp_path(sandbox_id));
}

/// 本平台的默认隔离 provider（`auto` 在 macOS 选 macOS 进程组，其余选 Linux 进程组）。
#[cfg(target_os = "macos")]
const PLATFORM_PROVIDER: ProviderKind = ProviderKind::MacosProcessGroup;
#[cfg(not(target_os = "macos"))]
const PLATFORM_PROVIDER: ProviderKind = ProviderKind::LinuxProcessGroup;

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_provider_starts_the_worker_through_the_srt_shape_and_stops_it() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    let sandbox_id = "sbx_11111111111111111111111111111111";
    let workspace = prepare_sandbox(&root, sandbox_id);
    let (script, argv_file) = fake_srt(directory.path());
    let launcher = launcher(&script, ProviderKind::MacosProcessGroup);
    assert_eq!(launcher.provider(), ProviderKind::MacosProcessGroup);

    let launched = launcher
        .start_with_report(spec(&root, sandbox_id))
        .await
        .unwrap();
    let tmp = macos_tmp_path(sandbox_id);
    assert_eq!(
        std::fs::metadata(&tmp).unwrap().permissions().mode() & 0o777,
        0o700,
        "a clean macOS tmp is 0700 (Bun makeDirectories)"
    );
    assert_eq!(
        std::fs::metadata(tmp.join("claude"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700,
        "the claude tmp is 0700"
    );
    assert_eq!(launched.server.name, "peri");
    assert!(launched.tools.iter().any(|tool| tool == "Read"));

    let argv = std::fs::read_to_string(&argv_file).unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    assert_eq!(argv[0], "--settings");
    assert_eq!(
        argv[1],
        root.join(sandbox_id)
            .join("policy.json")
            .display()
            .to_string()
    );
    assert_eq!(argv[2], "--");
    assert_eq!(argv[3], binary().display().to_string());
    let workspace = workspace.display().to_string();
    assert_eq!(
        &argv[4..],
        [
            "mcp-start",
            "peri",
            "--capability",
            "workspace",
            "--stdio",
            "--confine-to-workspace",
            "--workspace",
            workspace.as_str(),
        ]
    );

    launched.worker.stop().await.unwrap();
    assert!(
        !macos_tmp_path(sandbox_id).exists(),
        "stopping a macOS worker removes its trusted tmp (Bun removeMacTmp)"
    );
    remove_macos_tmp(sandbox_id);
}

#[tokio::test]
async fn linux_process_group_provider_uses_the_same_argv_and_stops() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    let sandbox_id = "sbx_22222222222222222222222222222222";
    prepare_sandbox(&root, sandbox_id);
    let (script, argv_file) = fake_srt(directory.path());
    let launcher = launcher(&script, ProviderKind::LinuxProcessGroup);

    let launched = launcher
        .start_with_report(spec(&root, sandbox_id))
        .await
        .unwrap();
    let argv = std::fs::read_to_string(&argv_file).unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    assert_eq!(argv[0], "--settings");
    assert_eq!(argv[2], "--");
    assert_eq!(argv[3], binary().display().to_string());
    assert_eq!(argv[4], "mcp-start");
    launched.worker.stop().await.unwrap();
    let tmp = root.join(sandbox_id).join("home/tmp");
    assert!(
        tmp.is_dir(),
        "process-group layout creates the fixed TMPDIR"
    );
    let claude = tmp.join("claude");
    assert!(
        claude.is_dir(),
        "process-group layout creates CLAUDE_CODE_TMPDIR"
    );
    for directory in [&tmp, &claude] {
        assert_eq!(
            std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700,
            "{} must be 0700",
            directory.display()
        );
    }
}

#[tokio::test]
async fn selected_provider_is_the_one_that_runs() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    let sandbox_id = "sbx_33333333333333333333333333333333";
    prepare_sandbox(&root, sandbox_id);
    let (script, _argv) = fake_srt(directory.path());
    let launcher = launcher(&script, PLATFORM_PROVIDER);
    let plan = launcher.plan(&spec(&root, sandbox_id)).unwrap();
    assert_eq!(plan.provider, PLATFORM_PROVIDER);
    assert_eq!(plan.program, script);
    let launched = launcher
        .start_with_report(spec(&root, sandbox_id))
        .await
        .unwrap();
    launched.worker.stop().await.unwrap();
    #[cfg(target_os = "macos")]
    remove_macos_tmp(sandbox_id);
}

#[tokio::test]
async fn a_missing_srt_cli_fails_instead_of_falling_back_to_direct() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    let sandbox_id = "sbx_44444444444444444444444444444444";
    prepare_sandbox(&root, sandbox_id);
    let launcher = ProcessLauncher::with_executable(
        binary(),
        ProviderKind::LinuxProcessGroup,
        None,
        Duration::from_secs(5),
        Duration::from_secs(2),
    );
    let error = launcher
        .start_with_report(spec(&root, sandbox_id))
        .await
        .unwrap_err();
    assert_eq!(error.code(), LaunchFailureCode::StartFailed);
    assert!(
        error.message().contains("PERI_SANDBOX_SRT_CLI"),
        "{}",
        error.message()
    );
}

#[tokio::test]
async fn a_missing_policy_file_fails_before_spawn() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    let sandbox_id = "sbx_55555555555555555555555555555555";
    let workspace = root.join(sandbox_id).join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let (script, argv_file) = fake_srt(directory.path());
    let launcher = launcher(&script, ProviderKind::LinuxProcessGroup);
    let error = launcher
        .start_with_report(spec(&root, sandbox_id))
        .await
        .unwrap_err();
    assert_eq!(error.code(), LaunchFailureCode::StartFailed);
    assert!(
        error.message().contains("policy is missing"),
        "{}",
        error.message()
    );
    assert!(
        !argv_file.exists(),
        "the SRT CLI must not be spawned without a policy"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn stopping_with_a_swapped_macos_tmp_reports_incomplete_and_keeps_the_target() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    let sandbox_id = "sbx_66666666666666666666666666666666";
    prepare_sandbox(&root, sandbox_id);
    let (script, _argv) = fake_srt(directory.path());
    let launcher = launcher(&script, ProviderKind::MacosProcessGroup);
    remove_macos_tmp(sandbox_id);

    let launched = launcher
        .start_with_report(spec(&root, sandbox_id))
        .await
        .unwrap();
    let tmp = macos_tmp_path(sandbox_id);
    assert!(tmp.is_dir(), "the trusted tmp is created before spawn");

    // 攻击者替换 tmp：停止必须拒绝删除，并把不可信状态报给 manager。
    std::fs::remove_dir_all(&tmp).unwrap();
    let attacker = directory.path().join("attacker");
    std::fs::create_dir(&attacker).unwrap();
    std::os::unix::fs::symlink(&attacker, &tmp).unwrap();

    let error = launched.worker.stop().await.unwrap_err();
    assert!(
        error.message().contains("untrusted sandbox tmp"),
        "{}",
        error.message()
    );
    assert!(attacker.is_dir(), "the attacker target must not be deleted");
    assert!(tmp.is_symlink());

    std::fs::remove_file(&tmp).unwrap();
    remove_macos_tmp(sandbox_id);
}

#[tokio::test]
async fn a_non_executable_srt_cli_fails_before_spawn() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    let sandbox_id = "sbx_77777777777777777777777777777777";
    prepare_sandbox(&root, sandbox_id);
    let script = directory.path().join("not-executable-srt.sh");
    std::fs::write(&script, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
    let argv_file = directory.path().join("argv.txt");
    let launcher = ProcessLauncher::with_executable(
        binary(),
        ProviderKind::LinuxProcessGroup,
        Some(SrtRuntime::new(&script)),
        Duration::from_secs(5),
        Duration::from_secs(2),
    );
    let error = launcher
        .start_with_report(spec(&root, sandbox_id))
        .await
        .unwrap_err();
    assert_eq!(error.code(), LaunchFailureCode::StartFailed);
    assert!(
        error.message().contains("not an executable file"),
        "{}",
        error.message()
    );
    assert!(!argv_file.exists(), "the SRT CLI must not be spawned");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_precreated_macos_tmp_symlink_is_rejected_before_spawn() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("sandboxes");
    let sandbox_id = "sbx_88888888888888888888888888888888";
    prepare_sandbox(&root, sandbox_id);
    let (script, argv_file) = fake_srt(directory.path());
    let launcher = launcher(&script, ProviderKind::MacosProcessGroup);
    remove_macos_tmp(sandbox_id);

    let attacker = directory.path().join("attacker");
    std::fs::create_dir(&attacker).unwrap();
    let tmp = macos_tmp_path(sandbox_id);
    std::os::unix::fs::symlink(&attacker, &tmp).unwrap();

    let error = launcher
        .start_with_report(spec(&root, sandbox_id))
        .await
        .unwrap_err();
    assert_eq!(error.code(), LaunchFailureCode::Conflict);
    assert_eq!(
        error.message(),
        format!("untrusted sandbox tmp: {}", tmp.display())
    );
    assert!(!argv_file.exists(), "the SRT CLI must not be spawned");
    assert!(
        !attacker.join("claude").exists(),
        "the sandbox must not write through the attacker's symlink"
    );

    std::fs::remove_file(&tmp).unwrap();
}
