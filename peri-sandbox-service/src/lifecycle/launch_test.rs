use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::*;
use crate::errors::ErrorCode;
use crate::lifecycle::provider::select_provider;
use crate::lifecycle::worker::LaunchFailureCode;

const SANDBOX_ID: &str = "sbx_0123456789abcdef0123456789abcdef";
const RUN_ID: &str = "run_0123456789abcdef01234567";

fn spec() -> WorkerSpec {
    WorkerSpec {
        sandbox_id: SANDBOX_ID.to_owned(),
        run_id: RUN_ID.to_owned(),
        workspace_path: PathBuf::from(format!("/srv/sandboxes/{SANDBOX_ID}/workspace")),
    }
}

fn sandbox_root() -> PathBuf {
    PathBuf::from(format!("/srv/sandboxes/{SANDBOX_ID}"))
}

fn executable() -> PathBuf {
    PathBuf::from("/opt/peri/bin/peri-sandbox")
}

fn srt() -> SrtRuntime {
    SrtRuntime::new("/opt/srt/bin/srt")
}

fn plan(provider: ProviderKind) -> LaunchPlan {
    plan_for(
        provider,
        &spec(),
        &executable(),
        Some(&srt()),
        &SystemdLimits::default(),
    )
    .unwrap()
}

#[test]
fn direct_plan_reuses_the_worker_argv() {
    let plan = plan_for(
        ProviderKind::Direct,
        &spec(),
        &executable(),
        Some(&srt()),
        &SystemdLimits::default(),
    )
    .unwrap();
    assert_eq!(plan.provider, ProviderKind::Direct);
    assert_eq!(plan.program, executable());
    assert_eq!(plan.args, worker_args(&spec().workspace_path));
    assert_eq!(plan.current_dir, spec().workspace_path);
    assert!(plan.env.is_none(), "direct inherits the host environment");
}

#[cfg(unix)]
#[test]
fn macos_plan_wraps_the_worker_in_the_srt_cli() {
    let plan = plan(ProviderKind::MacosProcessGroup);
    assert_eq!(plan.program, srt().cli());
    let args = plan.render_args();
    assert_eq!(
        &args[..4],
        [
            "--settings",
            "/srv/sandboxes/sbx_0123456789abcdef0123456789abcdef/policy.json",
            "--",
            "/opt/peri/bin/peri-sandbox",
        ]
    );
    assert_eq!(
        &args[4..],
        [
            "mcp-start",
            "peri",
            "--capability",
            "workspace",
            "--stdio",
            "--confine-to-workspace",
            "--workspace",
            "/srv/sandboxes/sbx_0123456789abcdef0123456789abcdef/workspace",
        ]
    );
    assert_eq!(plan.current_dir, sandbox_root());
    assert_eq!(
        plan.env_value("HOME"),
        Some(sandbox_root().join("home").display().to_string())
    );
    assert_eq!(
        plan.env_value("TMPDIR"),
        Some("/private/tmp/peri-0123456789abcdef".to_owned()),
        "macOS tmp follows Bun macTmpPath"
    );
    assert_eq!(
        plan.env_value("GIT_TEMPLATE_DIR"),
        Some(
            sandbox_root()
                .join("home/.git-template")
                .display()
                .to_string()
        )
    );
    assert_eq!(plan.env_value("LANG"), Some("en_US.UTF-8".to_owned()));
    let path = plan.env_value("PATH").unwrap();
    assert!(path.starts_with("/opt/peri/bin:"), "{path}");
    assert!(path.contains("/opt/homebrew/bin"), "{path}");
}

#[cfg(unix)]
#[test]
fn linux_process_group_plan_matches_the_bun_shape() {
    let plan = plan(ProviderKind::LinuxProcessGroup);
    assert_eq!(plan.program, srt().cli());
    assert_eq!(
        plan.env_value("TMPDIR"),
        Some(sandbox_root().join("home/tmp").display().to_string())
    );
    assert_eq!(
        plan.env_value("CLAUDE_CODE_TMPDIR"),
        Some(sandbox_root().join("home/tmp/claude").display().to_string())
    );
    assert_eq!(plan.env_value("LANG"), Some("C.UTF-8".to_owned()));
    assert!(!plan.env_value("PATH").unwrap().contains("/opt/homebrew"));
}

#[cfg(unix)]
#[test]
fn systemd_plan_carries_unit_limits_and_env_i() {
    let limits = SystemdLimits {
        memory_max: "2G".to_owned(),
        tasks_max: 64,
        cpu_quota: "50%".to_owned(),
    };
    let plan = plan_for(
        ProviderKind::SystemdUserUnit,
        &spec(),
        &executable(),
        Some(&srt()),
        &limits,
    )
    .unwrap();
    assert_eq!(plan.program, PathBuf::from("systemd-run"));
    assert!(plan.env.is_none(), "systemd-run inherits the user session");
    let args = plan.render_args();
    assert_eq!(args[0], "--user");
    assert!(args.contains(&"--pipe".to_owned()));
    assert!(args.contains(&"--wait".to_owned()));
    assert!(args.contains(&format!("--unit=peri-sbx-{SANDBOX_ID}-{RUN_ID}.service")));
    assert!(args.contains(&format!("--working-directory=/srv/sandboxes/{SANDBOX_ID}")));
    assert!(args.contains(&"MemoryMax=2G".to_owned()));
    assert!(args.contains(&"TasksMax=64".to_owned()));
    assert!(args.contains(&"CPUQuota=50%".to_owned()));
    assert!(args.contains(&"KillMode=control-group".to_owned()));
    assert!(args.contains(&"PrivateTmp=yes".to_owned()));
    let separator = args.iter().position(|arg| arg == "--").unwrap();
    assert_eq!(args[separator + 1], "/usr/bin/env");
    assert_eq!(args[separator + 2], "-i");
    assert!(args.iter().any(|arg| arg.starts_with("PATH=")));
    assert!(args
        .iter()
        .any(|arg| arg == &format!("HOME={}", sandbox_root().join("home").display())));
    assert!(args.contains(&"TMPDIR=/tmp".to_owned()));
    assert!(args.contains(&"/usr/bin/setsid".to_owned()));
    assert!(args.contains(&"/opt/srt/bin/srt".to_owned()));
    assert!(args
        .contains(&"/srv/sandboxes/sbx_0123456789abcdef0123456789abcdef/policy.json".to_owned()));
    let tail: Vec<String> = worker_args(&spec().workspace_path)
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(&args[args.len() - tail.len()..], tail.as_slice());
}

#[test]
fn isolated_providers_refuse_a_missing_srt_cli() {
    for provider in [
        ProviderKind::MacosProcessGroup,
        ProviderKind::LinuxProcessGroup,
        ProviderKind::SystemdUserUnit,
    ] {
        let error = plan_for(
            provider,
            &spec(),
            &executable(),
            None,
            &SystemdLimits::default(),
        )
        .unwrap_err();
        assert_eq!(error.code(), LaunchFailureCode::StartFailed);
        assert!(error.message().contains(SRT_CLI_ENV), "{}", error.message());
        assert!(error.message().contains(provider.as_str()));
    }
}

#[test]
fn selection_drives_the_actual_provider_and_shape() {
    let cases = [
        ("linux", "auto", ProviderKind::SystemdUserUnit),
        ("macos", "auto", ProviderKind::MacosProcessGroup),
        ("linux", "process-group", ProviderKind::LinuxProcessGroup),
        ("linux", "systemd", ProviderKind::SystemdUserUnit),
        ("macos", "macos", ProviderKind::MacosProcessGroup),
        ("macos", "direct", ProviderKind::Direct),
        ("linux", "direct", ProviderKind::Direct),
    ];
    for (platform, selection, expected) in cases {
        let provider = select_provider(platform, selection).unwrap();
        assert_eq!(provider, expected, "{platform}/{selection}");
        let plan = plan(provider);
        assert_eq!(plan.provider, expected, "{platform}/{selection}");
        match expected {
            ProviderKind::Direct => {
                assert_eq!(plan.program, executable(), "{platform}/{selection}");
                assert!(plan.env.is_none(), "direct inherits the environment");
            }
            ProviderKind::SystemdUserUnit => {
                assert_eq!(plan.program, PathBuf::from("systemd-run"));
                assert!(
                    plan.render_args().contains(&"/opt/srt/bin/srt".to_owned()),
                    "{platform}/{selection} must run the SRT CLI inside the unit"
                );
            }
            _ => {
                assert_eq!(plan.program, srt().cli(), "{platform}/{selection}");
                assert!(plan.env.is_some(), "isolated providers fix the environment");
            }
        }
    }
}

#[test]
fn auto_and_explicit_selections_build_the_same_plan() {
    let auto = select_provider("linux", "auto").unwrap();
    let explicit = select_provider("linux", "systemd").unwrap();
    assert_eq!(plan(auto), plan(explicit));
    let auto = select_provider("macos", "auto").unwrap();
    let explicit = select_provider("macos", "macos").unwrap();
    assert_eq!(plan(auto), plan(explicit));
}

#[test]
fn systemd_unit_name_matches_the_bun_prefix() {
    assert_eq!(
        systemd_unit(SANDBOX_ID, RUN_ID),
        "peri-sbx-sbx_0123456789abcdef0123456789abcdef-run_0123456789abcdef01234567.service"
    );
}

#[test]
fn seccomp_flag_is_the_single_spelling() {
    assert_eq!(SRT_SECCOMP_FLAG, "--srt-apply-seccomp");
}

#[test]
fn layout_derives_tmp_from_the_platform() {
    let linux = layout_for(ProviderKind::LinuxProcessGroup, &spec()).unwrap();
    assert_eq!(linux.sandbox_root, sandbox_root());
    assert_eq!(linux.policy, sandbox_root().join("policy.json"));
    assert_eq!(linux.tmp, sandbox_root().join("home/tmp"));
    let macos = layout_for(ProviderKind::MacosProcessGroup, &spec()).unwrap();
    assert_eq!(
        macos.tmp,
        PathBuf::from("/private/tmp/peri-0123456789abcdef")
    );
}

#[cfg(unix)]
#[test]
fn srt_cli_value_must_be_absolute() {
    let runtime = srt_runtime_from_value(Some(OsStr::new("/opt/srt/bin/srt"))).unwrap();
    assert_eq!(runtime.unwrap().cli(), Path::new("/opt/srt/bin/srt"));
    assert!(srt_runtime_from_value(None).unwrap().is_none());
    assert!(srt_runtime_from_value(Some(OsStr::new("")))
        .unwrap()
        .is_none());
    let error = srt_runtime_from_value(Some(OsStr::new("bin/srt"))).unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidConfig);
    assert!(error.message().contains(SRT_CLI_ENV));
}

#[test]
fn direct_does_not_read_the_srt_cli_variable() {
    // `direct` 与 doctor 同义：非法相对路径也不阻塞无隔离 provider。
    let srt = srt_runtime_for_provider(ProviderKind::Direct, Some(OsStr::new("bin/srt"))).unwrap();
    assert!(srt.is_none());
    let error =
        srt_runtime_for_provider(ProviderKind::MacosProcessGroup, Some(OsStr::new("bin/srt")))
            .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidConfig);
}

#[test]
fn direct_worker_environment_scrubs_the_management_token() {
    let plan = plan_for(
        ProviderKind::Direct,
        &spec(),
        &executable(),
        Some(&srt()),
        &SystemdLimits::default(),
    )
    .unwrap();
    assert!(plan.env.is_none(), "direct still inherits the host env");
    let mut command = tokio::process::Command::new("true");
    apply_launch_environment(&mut command, &plan);
    let removed: Vec<&OsStr> = command
        .as_std()
        .get_envs()
        .filter(|(_, value)| value.is_none())
        .map(|(key, _)| key)
        .collect();
    assert_eq!(removed.len(), WORKER_ENV_SCRUB.len());
    assert!(removed.contains(&OsStr::new(crate::config::TOKEN_ENV)));
}

#[test]
fn an_srt_plan_clears_the_host_environment() {
    let plan = plan(ProviderKind::MacosProcessGroup);
    let mut command = tokio::process::Command::new("true");
    apply_launch_environment(&mut command, &plan);
    let explicit: Vec<&OsStr> = command
        .as_std()
        .get_envs()
        .filter(|(_, value)| value.is_some())
        .map(|(key, _)| key)
        .collect();
    assert!(explicit.contains(&OsStr::new("HOME")));
    assert!(
        !explicit.contains(&OsStr::new(crate::config::TOKEN_ENV)),
        "SRT plans never carry the outer token"
    );
}

#[cfg(unix)]
#[test]
fn local_systemd_plan_keeps_managed_home_and_uses_selected_workspace_and_unit_prefix() {
    let provider = ProviderKind::SystemdUserUnit;
    let mut layout = layout_for(provider, &spec()).unwrap();
    layout.workspace = "/tmp/caller-owned".into();
    let plan = plan_with_layout(
        provider,
        &spec(),
        &executable(),
        Some(&srt()),
        &SystemdLimits::default(),
        &layout,
        Some("custom-"),
    )
    .unwrap();
    let args = plan.render_args();
    assert!(args.contains(&format!("--unit=custom-{SANDBOX_ID}-{RUN_ID}.service")));
    assert!(args.contains(&format!("HOME={}", sandbox_root().join("home").display())));
    assert_eq!(args.last().unwrap(), "/tmp/caller-owned");
}
