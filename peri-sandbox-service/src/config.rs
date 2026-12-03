//! 环境变量解析：bind、token、沙箱根目录与 idle 阈值。
//!
//! 原生服务要求非空 `PERI_SWARM_BUN_TOKEN`，默认监听 `127.0.0.1:8081`。
//! 非 loopback 还需显式开启 `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK`。

use std::ffi::{OsStr, OsString};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};

use crate::auth::ExpectedToken;
use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::launch::SRT_CLI_ENV;

/// 默认监听地址。
pub const DEFAULT_BIND: &str = "127.0.0.1:8081";
/// 默认沙箱根目录（相对主目录）。
pub const DEFAULT_ROOT_SUFFIX: &str = ".peri-swarm/sandboxes";
/// 默认 idle 阈值：30 分钟。
pub const DEFAULT_IDLE_MS: u64 = 30 * 60_000;

/// 监听地址环境变量。
pub const BIND_ENV: &str = "PERI_SWARM_BUN_BIND";
/// 非 loopback 监听开关。
pub const ALLOW_NON_LOOPBACK_ENV: &str = "PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK";
/// 外层 Bearer token。
pub const TOKEN_ENV: &str = "PERI_SWARM_BUN_TOKEN";
/// 沙箱根目录。
pub const ROOT_ENV: &str = "PERI_SWARM_SANDBOXES_ROOT";
/// idle 回收阈值（毫秒，`0` 关闭）。
pub const IDLE_ENV: &str = "PERI_SWARM_IDLE_MS";
/// settings 文件路径。
pub const SETTINGS_ENV: &str = "PERI_SANDBOX_SETTINGS";
/// provider 选择（`auto`/`systemd`/`process-group`）。
pub const PROVIDER_ENV: &str = "PERI_SANDBOX_PROVIDER";

const LEGACY_HTTP_ENV: &str = "PERI_SANDBOX_LEGACY_HTTP";
const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "::1", "localhost"];

/// 一次 `serve` 的完整配置。
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// 监听地址。
    pub bind: BindAddress,
    /// 原生服务必需的外层 Bearer。
    pub token: ExpectedToken,
    /// 沙箱根目录（尚未创建/校验）。
    pub sandboxes_root: PathBuf,
    /// idle 阈值；`0` 关闭回收（扫描在 `idle`/`lifecycle`）。
    pub idle_ms: u64,
}

impl ServeConfig {
    /// 从真实进程环境解析；token 只读一次。
    pub fn from_env() -> Result<Self, SwarmError> {
        Self::from_lookup(&|name| std::env::var_os(name), home_dir().as_deref())
    }

    /// 可注入的环境读取入口。
    pub fn from_lookup(
        lookup: &dyn Fn(&str) -> Option<OsString>,
        home: Option<&Path>,
    ) -> Result<Self, SwarmError> {
        if lookup(LEGACY_HTTP_ENV).as_deref() == Some(OsStr::new("1")) {
            return Err(SwarmError::new(
                ErrorCode::InvalidConfig,
                format!("{LEGACY_HTTP_ENV}=1 is unsupported by the native v1 sandbox service."),
            ));
        }
        if lookup(SRT_CLI_ENV).is_some_and(|value| !value.is_empty()) {
            return Err(SwarmError::new(
                ErrorCode::InvalidConfig,
                format!("{SRT_CLI_ENV} must be unset or empty. The sandbox service embeds SRT."),
            ));
        }
        let read_text = |name| {
            lookup(name)
                .map(|value| {
                    value.into_string().map_err(|_| {
                        SwarmError::new(
                            ErrorCode::InvalidConfig,
                            format!("{name} must be valid UTF-8."),
                        )
                    })
                })
                .transpose()
        };
        let token =
            ExpectedToken::from_env_value(read_text(TOKEN_ENV)?.as_deref())?.ok_or_else(|| {
                SwarmError::new(
                    ErrorCode::InvalidConfig,
                    format!("{TOKEN_ENV} is required."),
                )
            })?;
        let allow_non_loopback =
            parse_allow_non_loopback(read_text(ALLOW_NON_LOOPBACK_ENV)?.as_deref())?;
        let bind = BindAddress::parse(
            read_text(BIND_ENV)?.as_deref().unwrap_or(DEFAULT_BIND),
            BindPolicy {
                allow_non_loopback,
                token_present: true,
            },
        )?;
        let sandboxes_root = resolve_sandboxes_root(read_text(ROOT_ENV)?.as_deref(), home)?;
        let idle_ms = resolve_idle_ms(read_text(IDLE_ENV)?.as_deref())?;
        Ok(Self {
            bind,
            token,
            sandboxes_root,
            idle_ms,
        })
    }
}

/// 非 loopback 绑定策略。
#[derive(Debug, Clone, Copy, Default)]
pub struct BindPolicy {
    /// `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK` 为真。
    pub allow_non_loopback: bool,
    /// 是否配置了外层 Bearer。
    pub token_present: bool,
}

/// `host:port` 监听地址。IPv6 允许 `[::1]:8081` 形式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindAddress {
    /// 主机名或 IP 字面量。
    pub hostname: String,
    /// 端口（1..=65535）。
    pub port: u16,
}

impl BindAddress {
    /// 解析与策略校验；非法值一律 `invalid_config`。
    pub fn parse(value: &str, policy: BindPolicy) -> Result<Self, SwarmError> {
        let trimmed = value.trim();
        let (hostname, port_text) = if let Some(rest) = trimmed.strip_prefix('[') {
            let Some(end) = rest.find(']') else {
                return Err(invalid_bind(value));
            };
            let hostname = &rest[..end];
            let Some(port_text) = rest[end + 1..].strip_prefix(':') else {
                return Err(invalid_bind(value));
            };
            (hostname, port_text)
        } else {
            let Some(separator) = trimmed.rfind(':') else {
                return Err(invalid_bind(value));
            };
            if separator == 0 {
                return Err(invalid_bind(value));
            }
            (&trimmed[..separator], &trimmed[separator + 1..])
        };
        if !LOOPBACK_HOSTS.contains(&hostname) {
            if !policy.allow_non_loopback {
                return Err(SwarmError::new(
                    ErrorCode::InvalidConfig,
                    format!(
                        "{BIND_ENV} host must be loopback; set {ALLOW_NON_LOOPBACK_ENV}=1 only behind a trusted \
                         ingress and with {TOKEN_ENV} set: {hostname}"
                    ),
                ));
            }
            if !policy.token_present {
                return Err(SwarmError::new(
                    ErrorCode::InvalidConfig,
                    format!("non-loopback {BIND_ENV} requires a non-empty {TOKEN_ENV}: {hostname}"),
                ));
            }
        }
        let digits = port_text;
        if digits.is_empty()
            || digits.len() > 5
            || !digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(SwarmError::new(
                ErrorCode::InvalidConfig,
                format!("{BIND_ENV} port must be an integer: {value}"),
            ));
        }
        let port: u16 = digits.parse().map_err(|_| {
            SwarmError::new(
                ErrorCode::InvalidConfig,
                format!("{BIND_ENV} port must be between 1 and 65535: {value}"),
            )
        })?;
        if port == 0 {
            return Err(SwarmError::new(
                ErrorCode::InvalidConfig,
                format!("{BIND_ENV} port must be between 1 and 65535: {value}"),
            ));
        }
        Ok(Self {
            hostname: hostname.to_owned(),
            port,
        })
    }

    /// 启动期解析为具体地址；只接受 loopback 字面量与平台解析结果。
    pub fn socket_addrs(&self) -> Result<Vec<SocketAddr>, SwarmError> {
        if let Ok(ip) = self.hostname.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, self.port)]);
        }
        let resolved = (self.hostname.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|error| {
                SwarmError::new(
                    ErrorCode::InvalidConfig,
                    format!(
                        "{BIND_ENV} host cannot be resolved: {}: {error}",
                        self.hostname
                    ),
                )
            })?;
        let addresses: Vec<SocketAddr> = resolved.collect();
        if addresses.is_empty() {
            return Err(SwarmError::new(
                ErrorCode::InvalidConfig,
                format!("{BIND_ENV} host cannot be resolved: {}", self.hostname),
            ));
        }
        Ok(addresses)
    }

    /// 日志与投影用的 `host:port`（IPv6 带方括号）。
    #[must_use]
    pub fn display(&self) -> String {
        if self.hostname.contains(':') && !self.hostname.starts_with('[') {
            format!("[{}]:{}", self.hostname, self.port)
        } else {
            format!("{}:{}", self.hostname, self.port)
        }
    }

    /// 是否 loopback 三值之一。
    #[must_use]
    pub fn is_loopback(&self) -> bool {
        LOOPBACK_HOSTS.contains(&self.hostname.as_str())
    }
}

fn invalid_bind(value: &str) -> SwarmError {
    SwarmError::new(
        ErrorCode::InvalidConfig,
        format!("{BIND_ENV} must be host:port: {value}"),
    )
}

/// `PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK`：`1/true/yes/on` 或
/// `0/false/no/off`；其他取值启动失败而不是猜测。
pub fn parse_allow_non_loopback(value: Option<&str>) -> Result<bool, SwarmError> {
    let Some(value) = value else {
        return Ok(false);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(SwarmError::new(
            ErrorCode::InvalidConfig,
            format!(
                "{ALLOW_NON_LOOPBACK_ENV} must be one of 1/true/yes/on or 0/false/no/off: {value}"
            ),
        )),
    }
}

/// `PERI_SWARM_SANDBOXES_ROOT`：空值回落默认；必须绝对。
pub fn resolve_sandboxes_root(
    value: Option<&str>,
    home: Option<&Path>,
) -> Result<PathBuf, SwarmError> {
    match value {
        Some(value) if !value.is_empty() => {
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return Err(SwarmError::new(
                    ErrorCode::InvalidConfig,
                    format!("{ROOT_ENV} must be an absolute path."),
                ));
            }
            Ok(path)
        }
        _ => {
            let home = home.ok_or_else(|| {
                SwarmError::new(
                    ErrorCode::InvalidConfig,
                    format!("cannot determine the home directory for the default {ROOT_ENV}."),
                )
            })?;
            Ok(home.join(DEFAULT_ROOT_SUFFIX))
        }
    }
}

/// `PERI_SWARM_IDLE_MS`：非负整数（毫秒），空值取默认，`0` 关闭回收。
pub fn resolve_idle_ms(value: Option<&str>) -> Result<u64, SwarmError> {
    let Some(value) = value else {
        return Ok(DEFAULT_IDLE_MS);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_IDLE_MS);
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(SwarmError::new(
            ErrorCode::InvalidConfig,
            format!("{IDLE_ENV} must be a non-negative integer (milliseconds)."),
        ));
    }
    trimmed.parse::<u64>().map_err(|_| {
        SwarmError::new(
            ErrorCode::InvalidConfig,
            format!("{IDLE_ENV} is too large."),
        )
    })
}

/// 主目录：`$HOME` 优先（要求绝对路径），否则 `dirs::home_dir()`。
///
/// 与仓库其他 CLI 的约定一致；Bun 的 `os.homedir()` 在 Unix 上同样优先 `$HOME`。
#[must_use]
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(dirs::home_dir)
}

/// 根目录的只读观测结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootInspection {
    /// 根目录是否存在。
    pub exists: bool,
    /// Unix 权限位（如 `0o700`）；非 Unix 平台为 `None`。
    pub mode: Option<u32>,
}

/// 只读检查根目录：符号链接/非目录/权限宽于 0700 都是 `invalid_config`。
///
/// 不创建目录；`serve` 用 [`prepare_sandboxes_root`] 创建后再复用同一检查。
pub fn inspect_sandboxes_root(root: &Path) -> Result<RootInspection, SwarmError> {
    let metadata = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RootInspection {
                exists: false,
                mode: None,
            });
        }
        Err(error) => {
            return Err(SwarmError::new(
                ErrorCode::InvalidConfig,
                format!(
                    "sandboxes root cannot be inspected: {}: {error}",
                    root.display()
                ),
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(SwarmError::new(
            ErrorCode::InvalidConfig,
            format!(
                "sandboxes root must be a real directory: {}",
                root.display()
            ),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(SwarmError::new(
                ErrorCode::InvalidConfig,
                format!("sandboxes root must be private (0700): {}", root.display()),
            ));
        }
        Ok(RootInspection {
            exists: true,
            mode: Some(mode),
        })
    }
    #[cfg(not(unix))]
    {
        Ok(RootInspection {
            exists: true,
            mode: None,
        })
    }
}

/// 创建（缺失时，0700）并校验根目录，返回规范化路径。
///
/// 与 Bun `prepareSwarmRoot` 一致：目录已存在时不改权限，只校验；
/// 权限宽于 0700 直接失败，避免静默放宽已存在的目录。
pub fn prepare_sandboxes_root(root: &Path) -> Result<PathBuf, SwarmError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)
            .map_err(|error| {
                SwarmError::new(
                    ErrorCode::InvalidConfig,
                    format!(
                        "sandboxes root cannot be created: {}: {error}",
                        root.display()
                    ),
                )
            })?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(root).map_err(|error| {
            SwarmError::new(
                ErrorCode::InvalidConfig,
                format!(
                    "sandboxes root cannot be created: {}: {error}",
                    root.display()
                ),
            )
        })?;
    }
    inspect_sandboxes_root(root)?;
    std::fs::canonicalize(root).map_err(|error| {
        SwarmError::new(
            ErrorCode::InvalidConfig,
            format!(
                "sandboxes root cannot be canonicalized: {}: {error}",
                root.display()
            ),
        )
    })
}

/// 存储进 `bindings.json` 的路径必须是规范绝对路径（无条件 `..`/`.`/重复分隔符）。
///
/// Bun 用 `isAbsolute(value) && resolve(value) === value`；这里逐组件复核，
/// 不解析符号链接。
#[must_use]
pub fn is_normalized_absolute(value: &str) -> bool {
    let path = Path::new(value);
    if !path.is_absolute() {
        return false;
    }
    if value.contains("//") || (value.len() > 1 && value.ends_with(std::path::MAIN_SEPARATOR)) {
        return false;
    }
    path.components().all(|component| {
        matches!(
            component,
            Component::RootDir | Component::Prefix(_) | Component::Normal(_)
        )
    })
}

#[cfg(test)]
#[path = "config_test.rs"]
mod tests;
