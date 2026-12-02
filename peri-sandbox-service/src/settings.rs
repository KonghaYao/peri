//! 旧 settings 的**只读**解析（`PERI_SANDBOX_SETTINGS`，默认
//! `~/.peri-sandbox/settings.json`）。
//!
//! schema 与 Bun `instance/options.ts` 的 `settingsSchema`（strictObject）一致：
//! `periPath`/`periSha256` 必填，未知键拒绝。原生模式不写新键、不生成默认文件；
//! `periPath`/`periSha256` 只在后续的「外置基线」worker 模式里使用，S1 只证明
//! 旧文件读得懂、读不懂时报明确错误。
//!
//! 与 Bun 的差异（S1 有意为之）：默认路径缺失时不合成默认 settings，而是报告
//! `absent`；`sandboxesRoot` 只校验形状，不要求存在——原生服务的根目录以
//! `PERI_SWARM_SANDBOXES_ROOT` 为准，这个字段不参与守护进程启动。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::config::{home_dir, is_normalized_absolute, SETTINGS_ENV};
use crate::errors::{ErrorCode, SwarmError};

/// 默认 settings 相对主目录的位置。
const DEFAULT_SETTINGS_SUFFIX: &str = ".peri-sandbox/settings.json";
/// `vaultCredentialHosts` 上限（与 Bun schema 一致）。
const MAX_CREDENTIAL_HOSTS: usize = 64;

/// 旧 settings 文件中的一组资源额度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// 允许出网的普通域名。
    pub allowed_domains: Vec<String>,
    /// 运行时可读路径（规范绝对路径）。
    pub runtime_read_paths: Vec<String>,
    /// `^[1-9]\d*[KMGT]$`。
    pub memory_max: String,
    /// 正整数。
    pub tasks_max: u64,
    /// `^[1-9]\d*%$`。
    pub cpu_quota: String,
    /// 精确凭据主机（可空）。
    pub vault_credential_hosts: Vec<String>,
}

/// 解析后的 settings。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// 单实例沙箱根（本 crate 不使用，只校验形状）。
    pub sandboxes_root: PathBuf,
    /// 外置 Peri 可执行文件。
    pub peri_path: PathBuf,
    /// 外置 Peri 的 sha256（64 位小写 hex）。
    pub peri_sha256: String,
    /// 默认 profile 名。
    pub default_profile: Option<String>,
    /// systemd unit 前缀。
    pub unit_prefix: Option<String>,
    /// 至少一个 profile。
    pub profiles: BTreeMap<String, Profile>,
    /// 启动超时（毫秒）。
    pub startup_timeout_ms: Option<u64>,
    /// 停止超时（毫秒）。
    pub stop_timeout_ms: Option<u64>,
}

/// settings 来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSource {
    /// 读到并解析成功。
    File,
    /// 默认路径不存在（Bun 在此合成默认值；原生 S1 只报告缺失）。
    Absent,
}

impl SettingsSource {
    /// doctor 输出用的字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Absent => "absent",
        }
    }
}

/// 一次读取的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsReport {
    /// 解析到的绝对路径（无论是否存在）。
    pub path: PathBuf,
    /// 来源。
    pub source: SettingsSource,
    /// 解析成功时的内容。
    pub settings: Option<Settings>,
}

/// 解析 settings 路径：显式值（含相对路径，按当前目录解析）优先，空值回落默认。
pub fn resolve_settings_path(
    value: Option<&str>,
    home: Option<&Path>,
) -> Result<PathBuf, SwarmError> {
    match value {
        Some(value) if !value.is_empty() => {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                Ok(path)
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(path))
                    .map_err(|error| {
                        SwarmError::new(
                            ErrorCode::InvalidOptions,
                            format!("cannot resolve {SETTINGS_ENV} against the current directory: {error}"),
                        )
                    })
            }
        }
        _ => {
            let home = home.ok_or_else(|| {
                SwarmError::new(
                    ErrorCode::InvalidOptions,
                    format!("cannot determine the home directory for the default {SETTINGS_ENV}."),
                )
            })?;
            Ok(home.join(DEFAULT_SETTINGS_SUFFIX))
        }
    }
}

/// 读取 settings；显式路径缺失即失败，默认路径缺失返回 `absent`。
pub fn load(path: &Path, explicit: bool) -> Result<SettingsReport, SwarmError> {
    if !path.exists() {
        if explicit {
            return Err(SwarmError::new(
                ErrorCode::InvalidOptions,
                format!("Sandbox settings not found: {}", path.display()),
            ));
        }
        return Ok(SettingsReport {
            path: path.to_path_buf(),
            source: SettingsSource::Absent,
            settings: None,
        });
    }
    let text = std::fs::read_to_string(path).map_err(|error| {
        SwarmError::new(
            ErrorCode::InvalidOptions,
            format!("Cannot read sandbox settings: {}: {error}", path.display()),
        )
    })?;
    let value: Value = serde_json::from_str(&text).map_err(|error| {
        SwarmError::new(
            ErrorCode::InvalidOptions,
            format!("Cannot parse sandbox settings: {}: {error}", path.display()),
        )
    })?;
    let settings = parse_settings(&value).map_err(|detail| {
        SwarmError::new(
            ErrorCode::InvalidOptions,
            format!("Invalid sandbox settings: {detail}."),
        )
    })?;
    Ok(SettingsReport {
        path: path.to_path_buf(),
        source: SettingsSource::File,
        settings: Some(settings),
    })
}

/// 解析环境变量并读取 settings；供 `doctor` 使用。
pub fn load_from_env() -> Result<SettingsReport, SwarmError> {
    let value = std::env::var(SETTINGS_ENV).ok();
    load_from_value(value.as_deref(), home_dir().as_deref())
}

/// 可注入的读取入口（测试用）。
pub fn load_from_value(
    value: Option<&str>,
    home: Option<&Path>,
) -> Result<SettingsReport, SwarmError> {
    let path = resolve_settings_path(value, home)?;
    load(&path, value.is_some_and(|value| !value.is_empty()))
}

fn parse_settings(value: &Value) -> Result<Settings, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "root must be an object".to_owned())?;
    strict_keys(
        object,
        &[
            "sandboxesRoot",
            "periPath",
            "periSha256",
            "defaultProfile",
            "unitPrefix",
            "profiles",
            "startupTimeoutMs",
            "stopTimeoutMs",
        ],
    )?;
    let sandboxes_root = absolute_path_field(object, "sandboxesRoot")?;
    let peri_path = absolute_path_field(object, "periPath")?;
    let peri_sha256 = required_string(object, "periSha256")?;
    if !is_sha256_hex(peri_sha256) {
        return Err("periSha256 must be 64 lowercase hex characters".to_owned());
    }
    let default_profile = optional_string(object, "defaultProfile")?;
    if default_profile.is_some_and(str::is_empty) {
        return Err("defaultProfile must be non-empty".to_owned());
    }
    let unit_prefix = optional_string(object, "unitPrefix")?;
    if let Some(prefix) = unit_prefix {
        if !is_unit_prefix(prefix) {
            return Err("unitPrefix must match ^[a-z][a-z0-9-]*-$".to_owned());
        }
    }
    let startup_timeout_ms = optional_positive_integer(object, "startupTimeoutMs")?;
    let stop_timeout_ms = optional_positive_integer(object, "stopTimeoutMs")?;

    let profiles_value = object
        .get("profiles")
        .ok_or_else(|| "missing field profiles".to_owned())?;
    let profiles_object = profiles_value
        .as_object()
        .ok_or_else(|| "profiles must be an object".to_owned())?;
    if profiles_object.is_empty() {
        return Err("at least one profile required".to_owned());
    }
    let mut profiles = BTreeMap::new();
    for (name, profile) in profiles_object {
        if name.is_empty() {
            return Err("profile name must be non-empty".to_owned());
        }
        let parsed =
            parse_profile(profile).map_err(|detail| format!("profiles.{name}.{detail}"))?;
        profiles.insert(name.clone(), parsed);
    }
    if let Some(default_profile) = default_profile {
        if !profiles.contains_key(default_profile) {
            return Err(format!(
                "references unknown defaultProfile: {default_profile}"
            ));
        }
    }
    Ok(Settings {
        sandboxes_root,
        peri_path,
        peri_sha256: peri_sha256.to_owned(),
        default_profile: default_profile.map(str::to_owned),
        unit_prefix: unit_prefix.map(str::to_owned),
        profiles,
        startup_timeout_ms,
        stop_timeout_ms,
    })
}

fn parse_profile(value: &Value) -> Result<Profile, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "profile must be an object".to_owned())?;
    strict_keys(
        object,
        &[
            "allowedDomains",
            "runtimeReadPaths",
            "memoryMax",
            "tasksMax",
            "cpuQuota",
            "vaultCredentialHosts",
        ],
    )?;
    let allowed_domains = string_array(object, "allowedDomains")?;
    for domain in &allowed_domains {
        if !is_domain_name(domain) {
            return Err(format!(
                "allowedDomains entry must be a plain domain: {domain}"
            ));
        }
    }
    let runtime_read_paths = string_array(object, "runtimeReadPaths")?;
    for path in &runtime_read_paths {
        if !is_normalized_absolute(path) {
            return Err("runtimeReadPaths must contain normalized absolute paths".to_owned());
        }
    }
    let memory_max = required_string(object, "memoryMax")?;
    if !is_memory_max(memory_max) {
        return Err("memoryMax must match ^[1-9]\\d*[KMGT]$".to_owned());
    }
    let tasks_max = object
        .get("tasksMax")
        .and_then(Value::as_u64)
        .filter(|value| *value > 0)
        .ok_or_else(|| "tasksMax must be a positive integer".to_owned())?;
    let cpu_quota = required_string(object, "cpuQuota")?;
    if !is_cpu_quota(cpu_quota) {
        return Err("cpuQuota must match ^[1-9]\\d*%$".to_owned());
    }
    let vault_credential_hosts = string_array(object, "vaultCredentialHosts")?;
    if vault_credential_hosts.len() > MAX_CREDENTIAL_HOSTS {
        return Err(format!(
            "vaultCredentialHosts must have at most {MAX_CREDENTIAL_HOSTS} entries"
        ));
    }
    let mut seen: Vec<String> = Vec::new();
    for host in &vault_credential_hosts {
        let normalized = normalize_credential_host(host)?;
        if seen.contains(&normalized) {
            return Err(format!(
                "vaultCredentialHosts contains a duplicate: {normalized}"
            ));
        }
        seen.push(normalized);
    }
    Ok(Profile {
        allowed_domains,
        runtime_read_paths,
        memory_max: memory_max.to_owned(),
        tasks_max,
        cpu_quota: cpu_quota.to_owned(),
        vault_credential_hosts,
    })
}

fn strict_keys(object: &Map<String, Value>, expected: &[&str]) -> Result<(), String> {
    for key in object.keys() {
        if !expected.contains(&key.as_str()) {
            return Err(format!("unknown field {key}"));
        }
    }
    Ok(())
}

fn required_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} must be a string"))
}

fn optional_string<'a>(
    object: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn absolute_path_field(object: &Map<String, Value>, key: &str) -> Result<PathBuf, String> {
    let value = required_string(object, key)?;
    if !is_normalized_absolute(value) {
        return Err(format!("{key} must be a normalized absolute path"));
    }
    Ok(PathBuf::from(value))
}

fn optional_positive_integer(
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|value| *value > 0)
            .map(Some)
            .ok_or_else(|| format!("{key} must be a positive integer")),
    }
}

fn string_array(object: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    match object.get(key) {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("{key} must contain strings"))
            })
            .collect(),
        Some(_) => Err(format!("{key} must be an array")),
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_unit_prefix(value: &str) -> bool {
    let mut bytes = value.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    if !value.ends_with('-') {
        return false;
    }
    value
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_memory_max(value: &str) -> bool {
    let Some((number, unit)) = value.split_at_checked(value.len().saturating_sub(1)) else {
        return false;
    };
    matches!(unit, "K" | "M" | "G" | "T")
        && !number.is_empty()
        && !number.starts_with('0')
        && number.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_cpu_quota(value: &str) -> bool {
    let Some(number) = value.strip_suffix('%') else {
        return false;
    };
    !number.is_empty()
        && !number.starts_with('0')
        && number.bytes().all(|byte| byte.is_ascii_digit())
}

/// `domainName`：普通 DNS 名（无通配、无端口）。
fn is_domain_name(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    value.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

/// 精确凭据主机：ASCII DNS 名或规范 IPv4，无 scheme/端口/通配/尾点。
fn normalize_credential_host(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > 253 || !raw.is_ascii() {
        return Err(
            "vaultCredentialHosts entry must be an ASCII DNS name or IPv4 address".to_owned(),
        );
    }
    if raw != raw.trim()
        || raw.bytes().any(|byte| {
            byte.is_ascii_whitespace()
                || matches!(
                    byte,
                    b'/' | b'\\' | b'@' | b'?' | b'#' | b'%' | b'[' | b']' | b':'
                )
        })
        || raw.ends_with('.')
    {
        return Err(
            "vaultCredentialHosts entry must be an exact host without scheme, path or port"
                .to_owned(),
        );
    }
    if raw.contains('*') {
        return Err("vaultCredentialHosts entry must not be a wildcard".to_owned());
    }
    let lower = raw.to_ascii_lowercase();
    if is_canonical_ipv4(&lower) {
        return Ok(lower);
    }
    if !is_domain_name(&lower) {
        return Err(
            "vaultCredentialHosts entry must be a canonical DNS name or IPv4 address".to_owned(),
        );
    }
    Ok(lower)
}

fn is_canonical_ipv4(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 3
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (part == &"0" || !part.starts_with('0'))
                && part.parse::<u8>().is_ok()
        })
}

#[cfg(test)]
#[path = "settings_test.rs"]
mod tests;
