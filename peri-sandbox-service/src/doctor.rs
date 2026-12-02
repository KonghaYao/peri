//! `doctor`：本地自检，不启动 provider、不创建目录、不写文件。
//!
//! 输出一次 JSON：`supported`、`platform`、`bind`、`sandboxesRoot`（含存在性与
//! 权限位）、`settings`（含来源）、实际 `provider` 与 `providerSelection`，以及逐项
//! `checks`。退出码语义与 Bun `cli.ts` 一致：全部通过 0，否则 1。
//!
//! S1 只做**选择与形状检测**：provider 映射照 Bun `providerFor`（`auto` 在 Linux
//! 仍映射 `systemd-user-unit`），真实可用性探针留给 S6。

use std::collections::BTreeMap;

use serde::Serialize;

use crate::config::{
    home_dir, inspect_sandboxes_root, ServeConfig, BIND_ENV, DEFAULT_BIND, PROVIDER_ENV,
    SETTINGS_ENV,
};
use crate::errors::{ErrorCode, SwarmError};
use crate::settings::{self, SettingsSource};

/// provider 种类；字符串与 Bun `SandboxProviderKind` 一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// macOS 进程组（`sandbox-exec`）。
    MacosProcessGroup,
    /// Linux systemd transient unit。
    SystemdUserUnit,
    /// Linux 进程组（镜像默认）。
    LinuxProcessGroup,
}

impl ProviderKind {
    /// 线协议/日志字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MacosProcessGroup => "macos-process-group",
            Self::SystemdUserUnit => "systemd-user-unit",
            Self::LinuxProcessGroup => "linux-process-group",
        }
    }
}

/// 按 Bun `providerFor` 的规则选择 provider。
///
/// `platform` 用 Rust 的 `std::env::consts::OS`（`macos`/`linux`/…）。
pub fn select_provider(platform: &str, selection: &str) -> Result<ProviderKind, SwarmError> {
    let selection = selection.trim();
    match selection {
        "auto" => match platform {
            "macos" => Ok(ProviderKind::MacosProcessGroup),
            "linux" => Ok(ProviderKind::SystemdUserUnit),
            other => Err(SwarmError::new(
                ErrorCode::UnsupportedEnvironment,
                format!("Unsupported platform: {other}"),
            )),
        },
        "systemd" => {
            if platform == "linux" {
                Ok(ProviderKind::SystemdUserUnit)
            } else {
                Err(SwarmError::new(
                    ErrorCode::UnsupportedEnvironment,
                    format!("{PROVIDER_ENV}=systemd requires linux, not {platform}"),
                ))
            }
        }
        "process-group" => {
            if platform == "linux" {
                Ok(ProviderKind::LinuxProcessGroup)
            } else {
                Err(SwarmError::new(
                    ErrorCode::UnsupportedEnvironment,
                    format!("{PROVIDER_ENV}=process-group requires linux, not {platform}"),
                ))
            }
        }
        other => Err(SwarmError::new(
            ErrorCode::InvalidOptions,
            format!("{PROVIDER_ENV} must be auto, systemd or process-group: {other}"),
        )),
    }
}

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
    /// 沙箱根目录（未规范化，便于指出用户配置的路径）。
    pub sandboxes_root: String,
    /// 根目录是否存在。
    pub root_exists: bool,
    /// 根目录权限位（八进制）；不存在或非 Unix 平台为 `null`。
    pub root_mode: Option<String>,
    /// settings 路径。
    pub settings: String,
    /// settings 来源：`file`/`absent`/`error`。
    pub settings_source: String,
    /// 实际 provider；选择非法时为 `null`。
    pub provider: Option<String>,
    /// 原始选择值。
    pub provider_selection: String,
    /// 逐项检查。
    pub checks: BTreeMap<String, CheckOutcome>,
    /// 首个失败原因（方便日志检索）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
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
    pub settings_path: Option<std::path::PathBuf>,
}

/// 从进程环境生成报告。
#[must_use]
pub fn run() -> DoctorReport {
    let platform = std::env::consts::OS.to_owned();
    let bind_raw = std::env::var(BIND_ENV).unwrap_or_else(|_| DEFAULT_BIND.to_owned());
    let provider_selection = std::env::var(PROVIDER_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "auto".to_owned());
    let config = match ServeConfig::from_env() {
        Ok(config) => config,
        Err(error) => {
            return DoctorReport {
                supported: false,
                platform,
                bind: bind_raw,
                sandboxes_root: std::env::var(crate::config::ROOT_ENV).unwrap_or_default(),
                root_exists: false,
                root_mode: None,
                settings: std::env::var(SETTINGS_ENV).unwrap_or_default(),
                settings_source: "error".to_owned(),
                provider: None,
                provider_selection,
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
    report(DoctorInput {
        config,
        platform,
        provider_selection,
        settings,
        settings_path,
    })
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
    } = input;
    let mut checks = BTreeMap::new();
    let mut first_error: Option<String> = None;
    checks.insert("bind".to_owned(), CheckOutcome::passed());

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

    let provider = select_provider(&platform, &provider_selection);
    let provider_check = match &provider {
        Ok(_) => CheckOutcome::passed(),
        Err(error) => CheckOutcome::failed(error.to_string()),
    };
    record(&mut checks, &mut first_error, "provider", provider_check);

    DoctorReport {
        supported: checks.values().all(|check| check.ok),
        platform,
        bind: config.bind.display(),
        sandboxes_root: config.sandboxes_root.display().to_string(),
        root_exists,
        root_mode,
        settings: settings_display.display().to_string(),
        settings_source: settings_source.to_owned(),
        provider: provider.ok().map(|kind| kind.as_str().to_owned()),
        provider_selection,
        checks,
        error: first_error,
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
