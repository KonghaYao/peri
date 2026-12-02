//! `PERI_SANDBOX_PROVIDER` 选择与 doctor 打印。
//!
//! `auto` 保持 Bun `providerFor` 的兼容映射（darwin→`macos-process-group`、
//! linux→`systemd-user-unit`），并新增 `macos` 与 `direct` 两个显式值。S6 起四类
//! 真实 provider 都由 [`crate::lifecycle::launch`] 产出同一份 argv 形状：`direct`
//! 直接拉起本 bin 的隐藏 `mcp-start`，其余三类经 SRT CLI 进入隔离环境。
//!
//! 资源额度是 provider 之间的实质差异：只有 `systemd-user-unit` 用 cgroup 强制
//! CPU/内存/进程数上限；镜像默认的 `process-group` 与 macOS 进程组没有等价物。
//! doctor 必须报出实际 provider 并显式提示这一差异（[`ProviderKind::resource_quota_warning`]）。

use crate::config::PROVIDER_ENV;
use crate::errors::{ErrorCode, SwarmError};

/// 未设置时的选择值。
pub const DEFAULT_SELECTION: &str = "auto";

/// provider 种类；`as_str` 与 Bun `SandboxProviderKind` 同名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// 同一二进制直接拉起隐藏 `mcp-start`（本地/测试，无额外隔离）。
    Direct,
    /// macOS 进程组（SRT CLI + `sandbox-exec`）。
    MacosProcessGroup,
    /// Linux systemd transient unit（SRT CLI + cgroup）。
    SystemdUserUnit,
    /// Linux 进程组（SRT CLI，镜像默认；无 cgroup 资源额度）。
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

    /// 是否提供 cgroup 等价的硬资源额度（Bun 只有 `systemd-user-unit` 提供）。
    #[must_use]
    pub fn has_resource_limits(self) -> bool {
        matches!(self, Self::SystemdUserUnit)
    }

    /// doctor 的差异提示：实际 provider 与 systemd 的额度差异。
    ///
    /// `auto` 的旧映射（Linux→systemd）与镜像默认 `process-group` 的冲突按设计
    /// §10 处理：保留旧映射，由 doctor 报出实际值与这条告警，而不是改写选择语义。
    #[must_use]
    pub fn resource_quota_warning(self) -> Option<String> {
        if self.has_resource_limits() {
            return None;
        }
        Some(format!(
            "resource quotas (CPU/memory/pids) are only enforced by the equivalent \
             systemd-user-unit provider; {} runs without cgroup limits",
            self.as_str()
        ))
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

/// Explicitly select the unsandboxed service mode. The library's direct launcher
/// also serves the short-lived metadata probe.
pub fn service_selection(platform: &str, disabled_srt: bool) -> Result<String, SwarmError> {
    if disabled_srt {
        return Ok("direct".to_owned());
    }
    let selection = std::env::var(PROVIDER_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            if platform == "linux" {
                "process-group".to_owned()
            } else {
                DEFAULT_SELECTION.to_owned()
            }
        });
    if selection.trim() == "direct" {
        return Err(SwarmError::new(
            ErrorCode::InvalidConfig,
            "the direct provider requires --disabled-srt",
        ));
    }
    Ok(selection)
}

#[cfg(test)]
#[path = "provider_test.rs"]
mod tests;
