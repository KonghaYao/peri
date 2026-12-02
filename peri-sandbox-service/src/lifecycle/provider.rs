//! `PERI_SANDBOX_PROVIDER` 选择与 doctor 打印。
//!
//! `auto` 保持 Bun `providerFor` 的兼容映射（darwin→`macos-process-group`、
//! linux→`systemd-user-unit`），并新增 `macos` 与 `direct` 两个显式值。S2 只有
//! `direct` launcher 真正拉起 worker（本 bin + 隐藏 `mcp-start`）；systemd /
//! process-group / macOS 隔离在 S6 接入。

use crate::config::PROVIDER_ENV;
use crate::errors::{ErrorCode, SwarmError};

/// 未设置时的选择值。
pub const DEFAULT_SELECTION: &str = "auto";

/// provider 种类；`as_str` 与 Bun `SandboxProviderKind` 同名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// 同一二进制直接拉起隐藏 `mcp-start`（本地/测试；S2 唯一可执行路径）。
    Direct,
    /// macOS 进程组（`sandbox-exec`，S6）。
    MacosProcessGroup,
    /// Linux systemd transient unit（S6）。
    SystemdUserUnit,
    /// Linux 进程组（镜像默认，S6）。
    LinuxProcessGroup,
}

impl ProviderKind {
    /// 线协议/日志字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::MacosProcessGroup => "macos-process-group",
            Self::SystemdUserUnit => "systemd-user-unit",
            Self::LinuxProcessGroup => "linux-process-group",
        }
    }
}

/// 按选择值解析 provider；`platform` 用 `std::env::consts::OS`。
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
        // 本地/测试：同二进制直连，不经过 SRT。
        "direct" => Ok(ProviderKind::Direct),
        "macos" => {
            if platform == "macos" {
                Ok(ProviderKind::MacosProcessGroup)
            } else {
                Err(SwarmError::new(
                    ErrorCode::UnsupportedEnvironment,
                    format!("{PROVIDER_ENV}=macos requires macos, not {platform}"),
                ))
            }
        }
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
            format!(
                "{PROVIDER_ENV} must be auto, systemd, process-group, macos or direct: {other}"
            ),
        )),
    }
}

/// 从进程环境读取原始选择值；空值回落 `auto`。
#[must_use]
pub fn selection_from_env() -> String {
    std::env::var(PROVIDER_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_SELECTION.to_owned())
}

#[cfg(test)]
#[path = "provider_test.rs"]
mod tests;
