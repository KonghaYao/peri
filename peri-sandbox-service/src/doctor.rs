//! `doctor`：本地自检，不启动 provider、不创建目录、不写文件。
//!
//! 输出一次结构化 JSON（[`DoctorReport`]），`main` 的 `doctor` 子命令与测试都消费
//! 同一份报告：`supported`、`platform`、`bind`、`sandboxesRoot`（存在性与权限位）、
//! `settings`（来源）、发行物/可执行文件、SRT CLI、实际 `provider` 与
//! `providerSelection`，以及逐项 `checks`。退出码语义与 Bun `cli.ts` 一致：全部通过
//! 0，否则 1。
//!
//! 检查项与失败语义：
//!
//! - `platform`：只支持 macOS/Linux；非 unix（含 Windows）明确报
//!   `unsupported_environment`，保持 stub。
//! - `executable`：worker 可执行文件必须存在且可执行。
//! - `srt`：非 `direct` provider 需要已配置的 SRT CLI（[`SRT_CLI_ENV`]）。
//! - `provider`：选择值合法、平台匹配、隔离前提可用（`sandbox-exec`、
//!   `bwrap`/`socat`/`bash`、`systemd-run` + cgroup v2），且要求非特权账户。
//! - `root`：绝对路径、真实目录、0700；**缺失根目录按仓内既有 doctor 语义算失败**
//!   （`serve` 会创建它；doctor 不创建、不清理）。
//! - `bind` / `token`：绑定合法；非 loopback 必须配置 Bearer。
//!
//! 资源额度差异随 `providerWarning` 报出：只有 `systemd-user-unit` 有 cgroup 级别的
//! CPU/内存/进程数上限。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::{
    home_dir, inspect_sandboxes_root, ServeConfig, BIND_ENV, DEFAULT_BIND, PROVIDER_ENV,
    SETTINGS_ENV,
};
use crate::errors::SwarmError;
use crate::lifecycle::launch::{service_runtime, SrtRuntime, SRT_CLI_ENV};
use crate::lifecycle::provider::service_selection;
use crate::lifecycle::provider::{ProviderKind, DEFAULT_SELECTION};
use crate::settings::{self, SettingsSource};

pub use crate::lifecycle::provider::select_provider;

/// 单项检查结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckOutcome {
    /// 是否通过。
    pub ok: bool,
    /// 失败原因；通过时省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CheckOutcome {
    fn passed() -> Self {
        Self {
            ok: true,
            error: None,
        }
    }

    fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(error.into()),
        }
    }
}

/// `doctor` 的完整报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorReport {
    /// 全部检查通过；`main` 用它决定退出码。
    pub supported: bool,
    /// 宿主平台（`macos`/`linux`/…）。
    pub platform: String,
    /// 生效的监听地址。
    pub bind: String,
    /// 是否配置了外层 Bearer。
    pub auth: bool,
    /// 沙箱根目录（未规范化，便于指出用户配置的路径）。
    pub sandboxes_root: String,
    /// 根目录是否存在。
    pub root_exists: bool,
    /// 根目录权限位（八进制）；不存在或非 Unix 平台为 `null`。
    pub root_mode: Option<String>,
    /// 即将被拉起的 worker 可执行文件。
    pub executable: String,
    /// SRT CLI 入口；`direct` 未配置时为 `null`。
    pub srt_cli: Option<String>,
    /// settings 路径。
    pub settings: String,
    /// settings 来源：`file`/`absent`/`error`。
    pub settings_source: String,
    /// 实际 provider；选择非法时为 `null`。
    pub provider: Option<String>,
    /// 资源额度差异告警；provider 提供 cgroup 额度时为 `null`。
    pub provider_warning: Option<String>,
    /// 原始选择值。
    pub provider_selection: String,
    /// 逐项检查。
    pub checks: BTreeMap<String, CheckOutcome>,
    /// 首个失败原因（方便日志检索）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 宿主探针。生产只用 [`Self::system`]；测试用 [`Self::fixed`] 注入固定结果，
/// 避免依赖本机 PATH、`/sys/fs/cgroup` 或有效 uid。
#[derive(Debug, Clone)]
pub enum EnvironmentProbe {
    /// 真实文件系统、PATH 与有效 uid。
    System,
    /// 固定结果。
    Fixed {
        /// 存在且可执行的文件。
        executables: BTreeSet<PathBuf>,
        /// PATH 上可解析的命令名。
        commands: BTreeSet<String>,
        /// `/sys/fs/cgroup/cgroup.controllers` 是否存在。
        cgroup_v2: bool,
        /// 当前账户是否非特权。
        unprivileged: bool,
    },
}

impl EnvironmentProbe {
    /// 真实宿主。
    #[must_use]
    pub fn system() -> Self {
        Self::System
    }

    /// 空固定探针（测试起点）。
    #[must_use]
    pub fn fixed() -> Self {
        Self::Fixed {
            executables: BTreeSet::new(),
            commands: BTreeSet::new(),
            cgroup_v2: false,
            unprivileged: true,
        }
    }

    /// 声明一个存在且可执行的文件。
    #[must_use]
    pub fn with_executable(mut self, path: impl Into<PathBuf>) -> Self {
        if let Self::Fixed { executables, .. } = &mut self {
            executables.insert(path.into());
        }
        self
    }

    /// 声明 PATH 上可解析的命令。
    #[must_use]
    pub fn with_command(mut self, name: &str) -> Self {
        if let Self::Fixed { commands, .. } = &mut self {
            commands.insert(name.to_owned());
        }
        self
    }

    /// 声明 cgroup v2 是否可用。
    #[must_use]
    pub fn with_cgroup_v2(mut self, value: bool) -> Self {
        if let Self::Fixed { cgroup_v2, .. } = &mut self {
            *cgroup_v2 = value;
        }
        self
    }

    /// 声明有效 uid 是否非特权。
    #[must_use]
    pub fn with_unprivileged(mut self, value: bool) -> Self {
        if let Self::Fixed { unprivileged, .. } = &mut self {
            *unprivileged = value;
        }
        self
    }

    fn unprivileged(&self) -> bool {
        match self {
            Self::System => {
                #[cfg(unix)]
                {
                    // SAFETY: geteuid 无参数、无内存副作用。
                    unsafe { libc::geteuid() != 0 }
                }
                #[cfg(not(unix))]
                {
                    true
                }
            }
            Self::Fixed { unprivileged, .. } => *unprivileged,
        }
    }

    fn executable(&self, path: &Path) -> bool {
        match self {
            Self::System => is_executable_file(path),
            Self::Fixed { executables, .. } => executables.contains(path),
        }
    }

    fn command(&self, name: &str) -> bool {
        match self {
            Self::System => std::env::var_os("PATH")
                .map(|path| {
                    std::env::split_paths(&path).any(|directory| {
                        !directory.as_os_str().is_empty()
                            && is_executable_file(&directory.join(name))
                    })
                })
                .unwrap_or(false),
            Self::Fixed { commands, .. } => commands.contains(name),
        }
    }

    fn cgroup_v2(&self) -> bool {
        match self {
            Self::System => Path::new("/sys/fs/cgroup/cgroup.controllers").is_file(),
            Self::Fixed { cgroup_v2, .. } => *cgroup_v2,
        }
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `doctor` 的输入；`run` 从进程环境构建，测试直接构造。
pub struct DoctorInput {
    /// 已解析的 serve 配置。
    pub config: ServeConfig,
    /// 宿主平台。
    pub platform: String,
    /// `PERI_SANDBOX_PROVIDER` 原始值。
    pub provider_selection: String,
    /// settings 读取结果。
    pub settings: Result<settings::SettingsReport, SwarmError>,
    /// settings 路径（读取失败时仍可打印）。
    pub settings_path: Option<PathBuf>,
    /// worker 可执行文件。
    pub executable: PathBuf,
    /// SRT CLI 解析结果。
    pub srt: Result<Option<SrtRuntime>, SwarmError>,
    /// 宿主探针。
    pub probe: EnvironmentProbe,
}

/// 从进程环境生成报告。
#[must_use]
pub fn run(disabled_srt: bool) -> DoctorReport {
    let platform = std::env::consts::OS.to_owned();
    let bind_raw = std::env::var(BIND_ENV).unwrap_or_else(|_| DEFAULT_BIND.to_owned());
    let selection = service_selection(&platform, disabled_srt);
    let (config, provider_selection) = match ServeConfig::from_env()
        .and_then(|config| selection.map(|selection| (config, selection)))
    {
        Ok(resolved) => resolved,
        Err(error) => {
            return DoctorReport {
                supported: false,
                platform,
                bind: bind_raw,
                auth: false,
                sandboxes_root: std::env::var(crate::config::ROOT_ENV).unwrap_or_default(),
                root_exists: false,
                root_mode: None,
                executable: current_executable(),
                srt_cli: std::env::var(SRT_CLI_ENV).ok(),
                settings: std::env::var(SETTINGS_ENV).unwrap_or_default(),
                settings_source: "error".to_owned(),
                provider: None,
                provider_warning: None,
                provider_selection: std::env::var(PROVIDER_ENV)
                    .unwrap_or_else(|_| DEFAULT_SELECTION.to_owned()),
                checks: BTreeMap::from([(
                    "config".to_owned(),
                    CheckOutcome::failed(error.to_string()),
                )]),
                error: Some(error.to_string()),
            };
        }
    };
    let settings_value = std::env::var(SETTINGS_ENV).ok();
    let home = home_dir();
    let settings_path =
        settings::resolve_settings_path(settings_value.as_deref(), home.as_deref()).ok();
    let settings = settings::load_from_value(settings_value.as_deref(), home.as_deref());
    let srt_value = std::env::var_os(SRT_CLI_ENV);
    let executable = PathBuf::from(current_executable());
    let srt = select_provider(&platform, &provider_selection)
        .and_then(|provider| service_runtime(provider, srt_value.as_deref(), &executable));
    report(DoctorInput {
        config,
        platform,
        provider_selection,
        settings,
        settings_path,
        executable,
        srt,
        probe: EnvironmentProbe::system(),
    })
}

fn current_executable() -> String {
    std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|error| format!("<unknown: {error}>"))
}

/// 生成报告：逐项检查，`supported` 为全部通过。
#[must_use]
pub fn report(input: DoctorInput) -> DoctorReport {
    let DoctorInput {
        config,
        platform,
        provider_selection,
        settings,
        settings_path,
        executable,
        srt,
        probe,
    } = input;
    let mut checks = BTreeMap::new();
    let mut first_error: Option<String> = None;

    let platform_check = if matches!(platform.as_str(), "macos" | "linux") {
        CheckOutcome::passed()
    } else {
        CheckOutcome::failed(format!(
            "unsupported_environment: unsupported platform: {platform} (only macos and linux have providers)"
        ))
    };
    record(&mut checks, &mut first_error, "platform", platform_check);

    let executable_check = if probe.executable(&executable) {
        CheckOutcome::passed()
    } else {
        CheckOutcome::failed(format!(
            "worker executable is missing or not executable: {}",
            executable.display()
        ))
    };
    record(
        &mut checks,
        &mut first_error,
        "executable",
        executable_check,
    );

    let provider = select_provider(&platform, &provider_selection);
    let srt_path = match &srt {
        Ok(Some(runtime)) => Some(runtime.cli().to_path_buf()),
        _ => None,
    };
    record(
        &mut checks,
        &mut first_error,
        "srt",
        srt_check(&provider, &srt, &probe),
    );
    record(
        &mut checks,
        &mut first_error,
        "provider",
        provider_check(&provider, &probe),
    );

    let root = inspect_sandboxes_root(&config.sandboxes_root);
    let (root_exists, root_mode) = match &root {
        Ok(inspection) => (
            inspection.exists,
            inspection.mode.map(|mode| format!("{mode:04o}")),
        ),
        Err(_) => (false, None),
    };
    let root_check = match &root {
        Ok(inspection) if inspection.exists => CheckOutcome::passed(),
        Ok(_) => CheckOutcome::failed(format!(
            "sandboxes root does not exist: {}",
            config.sandboxes_root.display()
        )),
        Err(error) => CheckOutcome::failed(error.to_string()),
    };
    record(&mut checks, &mut first_error, "root", root_check);

    let (settings_display, settings_source, settings_check) = match settings {
        Ok(report) => {
            let source = match report.source {
                SettingsSource::File => "file",
                SettingsSource::Absent => "absent",
            };
            (report.path, source, CheckOutcome::passed())
        }
        Err(error) => (
            settings_path.unwrap_or_default(),
            "error",
            CheckOutcome::failed(error.to_string()),
        ),
    };
    record(&mut checks, &mut first_error, "settings", settings_check);

    let bind_check = match config.bind.socket_addrs() {
        Ok(_) => CheckOutcome::passed(),
        Err(error) => CheckOutcome::failed(error.to_string()),
    };
    record(&mut checks, &mut first_error, "bind", bind_check);
    let token_ok = config.bind.is_loopback() || config.token.is_some();
    let token_check = if token_ok {
        CheckOutcome::passed()
    } else {
        CheckOutcome::failed(format!(
            "non-loopback bind {} requires a non-empty outer Bearer token",
            config.bind.display()
        ))
    };
    record(&mut checks, &mut first_error, "token", token_check);

    let provider_warning = provider
        .as_ref()
        .ok()
        .and_then(|kind| kind.resource_quota_warning());
    DoctorReport {
        supported: checks.values().all(|check| check.ok),
        platform,
        bind: config.bind.display(),
        auth: config.token.is_some(),
        sandboxes_root: config.sandboxes_root.display().to_string(),
        root_exists,
        root_mode,
        executable: executable.display().to_string(),
        srt_cli: srt_path.map(|path| path.display().to_string()),
        settings: settings_display.display().to_string(),
        settings_source: settings_source.to_owned(),
        provider: provider.ok().map(|kind| kind.as_str().to_owned()),
        provider_warning,
        provider_selection,
        checks,
        error: first_error,
    }
}

/// 非 `direct` provider 需要已配置的 SRT CLI。
fn srt_check(
    provider: &Result<ProviderKind, SwarmError>,
    srt: &Result<Option<SrtRuntime>, SwarmError>,
    probe: &EnvironmentProbe,
) -> CheckOutcome {
    match provider {
        Err(_) => CheckOutcome::passed(),
        Ok(ProviderKind::Direct) => CheckOutcome::passed(),
        Ok(kind) => match srt {
            Err(error) => CheckOutcome::failed(error.to_string()),
            Ok(None) => CheckOutcome::failed(format!(
                "{SRT_CLI_ENV} is not set; provider {} needs the SRT CLI",
                kind.as_str()
            )),
            Ok(Some(runtime)) if !probe.executable(runtime.cli()) => CheckOutcome::failed(format!(
                "SRT CLI is missing or not executable: {}",
                runtime.cli().display()
            )),
            Ok(Some(_)) => CheckOutcome::passed(),
        },
    }
}

/// provider 的平台与隔离前提。
fn provider_check(
    provider: &Result<ProviderKind, SwarmError>,
    probe: &EnvironmentProbe,
) -> CheckOutcome {
    let provider = match provider {
        Err(error) => return CheckOutcome::failed(error.to_string()),
        Ok(provider) => provider,
    };
    if *provider == ProviderKind::Direct {
        return CheckOutcome::passed();
    }
    if !probe.unprivileged() {
        return CheckOutcome::failed(format!(
            "unsupported_environment: provider {} requires an unprivileged account",
            provider.as_str()
        ));
    }
    match provider {
        ProviderKind::MacosProcessGroup => {
            if probe.executable(Path::new("/usr/bin/sandbox-exec")) {
                CheckOutcome::passed()
            } else {
                CheckOutcome::failed(
                    "unsupported_environment: macOS sandbox-exec is unavailable".to_owned(),
                )
            }
        }
        ProviderKind::LinuxProcessGroup => {
            for name in ["bwrap", "socat", "bash"] {
                if !probe.command(name) {
                    return CheckOutcome::failed(format!(
                        "unsupported_environment: required Linux sandbox executable unavailable: {name}"
                    ));
                }
            }
            CheckOutcome::passed()
        }
        ProviderKind::SystemdUserUnit => {
            if !probe.cgroup_v2() {
                return CheckOutcome::failed(
                    "unsupported_environment: cgroup v2 unavailable".to_owned(),
                );
            }
            for name in ["systemd-run", "systemctl"] {
                if !probe.command(name) {
                    return CheckOutcome::failed(format!(
                        "unsupported_environment: systemd user manager unavailable: {name}"
                    ));
                }
            }
            CheckOutcome::passed()
        }
        ProviderKind::Direct => CheckOutcome::passed(),
    }
}

fn record(
    checks: &mut BTreeMap<String, CheckOutcome>,
    first_error: &mut Option<String>,
    name: &str,
    outcome: CheckOutcome,
) {
    if let Some(error) = outcome.error.as_ref() {
        first_error.get_or_insert_with(|| error.clone());
    }
    checks.insert(name.to_owned(), outcome);
}

#[cfg(test)]
#[path = "doctor_test.rs"]
mod tests;
