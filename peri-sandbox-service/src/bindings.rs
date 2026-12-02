//! `<root>/bindings.json` v1：逻辑环境 → 沙箱身份。
//!
//! 文件形状与 Bun `swarm/bindings.ts` 相同：
//! `{version:1,bindings:{<logicalEnvId>:{sandboxId,workspacePath,lastRunId,lastUsedAt}}}`，
//! 字段 camelCase、路径绝对、`lastRunId` 可为 `null`。文件必须是普通文件且 0600；
//! 写入走「同目录独占临时文件 → 写 → fsync → 0600 → rename」，读者不会看到半截文件。
//!
//! 只持久化路由元数据，token 永不落盘。对象键按字典序输出（Bun 用插入序），
//! 不影响 JSON 语义；`lastUsedAt` 只接受 RFC3339（Bun 的 `Date.parse` 更宽）。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::DateTime;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::config::is_normalized_absolute;
use crate::errors::{ErrorCode, SwarmError};

/// 绑定文件名（相对根目录）。
pub const BINDINGS_FILE: &str = "bindings.json";
/// 沙箱 id 前缀。
const SANDBOX_ID_PREFIX: &str = "sbx_";
/// 派生身份的领域分隔前缀；与 Bun `deriveSandboxId` 逐字节一致。
const SANDBOX_ID_SEED: &str = "peri-sandbox-session:";
/// 派生 id 的十六进制长度。
const SANDBOX_ID_HEX_LEN: usize = 32;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 一个逻辑环境的持久身份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    /// `sbx_` + 32 hex。
    pub sandbox_id: String,
    /// `<root>/<sandboxId>/workspace` 的规范绝对路径。
    pub workspace_path: String,
    /// 最近一次运行的 run id；`null` 表示从未启动或已被重新预留。
    pub last_run_id: Option<String>,
    /// 最近一次预留/使用的 RFC3339 时间戳。
    pub last_used_at: String,
}

/// 由逻辑环境 id 派生稳定沙箱 id：`sbx_` + `sha256("peri-sandbox-session:"+id)[0..32]`。
#[must_use]
pub fn derive_sandbox_id(logical_env_id: &str) -> String {
    let digest = Sha256::digest(format!("{SANDBOX_ID_SEED}{logical_env_id}").as_bytes());
    let mut id = String::with_capacity(SANDBOX_ID_PREFIX.len() + SANDBOX_ID_HEX_LEN);
    id.push_str(SANDBOX_ID_PREFIX);
    for byte in digest.iter().take(SANDBOX_ID_HEX_LEN / 2) {
        id.push(hex_digit(byte >> 4));
        id.push(hex_digit(byte & 0x0f));
    }
    id
}

fn hex_digit(value: u8) -> char {
    char::from(if value < 10 {
        b'0' + value
    } else {
        b'a' + (value - 10)
    })
}

/// `sbx_[a-f0-9]{32}`。
#[must_use]
pub fn is_sandbox_id(value: &str) -> bool {
    value.strip_prefix(SANDBOX_ID_PREFIX).is_some_and(|hex| {
        hex.len() == SANDBOX_ID_HEX_LEN
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// 托管工作区路径：`<root>/<sandboxId>/workspace`。
pub fn workspace_path(root: &Path, sandbox_id: &str) -> Result<String, SwarmError> {
    let path = root.join(sandbox_id).join("workspace");
    path.to_str().map(str::to_owned).ok_or_else(|| {
        SwarmError::new(
            ErrorCode::InvalidConfig,
            format!("workspace path is not valid UTF-8: {}", path.display()),
        )
    })
}

/// `bindings.json` 的读写入口。
///
/// `load` 是启动期同步路径（只读一次）；`record` 串行化写入，供 HTTP 处理使用。
#[derive(Debug)]
pub struct BindingsStore {
    path: PathBuf,
    entries: tokio::sync::Mutex<BTreeMap<String, Binding>>,
}

impl BindingsStore {
    /// 读取 `<root>/bindings.json`；文件缺失视为空表，损坏或权限过宽即失败。
    pub fn load(root: &Path) -> Result<Self, SwarmError> {
        let path = root.join(BINDINGS_FILE);
        let entries = load_bindings(&path)?;
        Ok(Self {
            path,
            entries: tokio::sync::Mutex::new(entries),
        })
    }

    /// 绑定文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 读取一条绑定。
    pub async fn get(&self, logical_env_id: &str) -> Option<Binding> {
        self.entries.lock().await.get(logical_env_id).cloned()
    }

    /// 写入一条绑定并原子替换文件；成功返回以持久写入成功为前提。
    ///
    /// 先在候选表上渲染并 flush，落盘成功后才整体替换内存表；任何一步失败时
    /// 内存表保持调用前状态，重试会再次写盘。
    pub async fn record(&self, logical_env_id: &str, binding: Binding) -> Result<(), SwarmError> {
        let mut entries = self.entries.lock().await;
        let mut candidate = entries.clone();
        candidate.insert(logical_env_id.to_owned(), binding);
        let text = render(&candidate)?;
        flush(&self.path, text).await?;
        *entries = candidate;
        Ok(())
    }

    /// 删除一条绑定并原子替换文件；键不存在时是 no-op。
    ///
    /// 只有 `DELETE ?deleteData=true` 使用：数据目录与绑定一起消失，下次预留重新
    /// 分配身份。与 [`Self::record`] 相同，落盘成功后才替换内存表。
    pub async fn forget(&self, logical_env_id: &str) -> Result<(), SwarmError> {
        let mut entries = self.entries.lock().await;
        if !entries.contains_key(logical_env_id) {
            return Ok(());
        }
        let mut candidate = entries.clone();
        candidate.remove(logical_env_id);
        let text = render(&candidate)?;
        flush(&self.path, text).await?;
        *entries = candidate;
        Ok(())
    }
}

/// 把已渲染的 JSON 原子写回 `<root>/bindings.json`。
async fn flush(path: &Path, text: String) -> Result<(), SwarmError> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || write_atomic(&path, &text))
        .await
        .map_err(|error| {
            SwarmError::new(
                ErrorCode::BindingsInvalid,
                format!("bindings writer task failed: {error}"),
            )
        })?
}

#[derive(Serialize)]
struct BindingsFile<'a> {
    version: u8,
    bindings: &'a BTreeMap<String, Binding>,
}

fn render(entries: &BTreeMap<String, Binding>) -> Result<String, SwarmError> {
    let file = BindingsFile {
        version: 1,
        bindings: entries,
    };
    let text = serde_json::to_string_pretty(&file).map_err(|error| {
        SwarmError::new(
            ErrorCode::BindingsInvalid,
            format!("bindings cannot be serialized: {error}"),
        )
    })?;
    Ok(format!("{text}\n"))
}

fn load_bindings(path: &Path) -> Result<BTreeMap<String, Binding>, SwarmError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => {
            return Err(SwarmError::new(
                ErrorCode::BindingsInvalid,
                format!("cannot read bindings file: {}: {error}", path.display()),
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(SwarmError::new(
            ErrorCode::BindingsInvalid,
            format!("bindings path must be a regular file: {}", path.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(SwarmError::new(
                ErrorCode::BindingsInsecure,
                format!("bindings file must be private (0600): {}", path.display()),
            ));
        }
    }
    let text = std::fs::read_to_string(path).map_err(|error| {
        SwarmError::new(
            ErrorCode::BindingsInvalid,
            format!("cannot read bindings file: {}: {error}", path.display()),
        )
    })?;
    parse_bindings(&text, path)
}

/// 严格解析 v1 文件：未知字段、类型不符与非法身份都按 `bindings_invalid` 拒绝。
fn parse_bindings(text: &str, path: &Path) -> Result<BTreeMap<String, Binding>, SwarmError> {
    let value: Value = serde_json::from_str(text).map_err(|error| {
        SwarmError::new(
            ErrorCode::BindingsInvalid,
            format!(
                "bindings file is not valid JSON: {}: {error}",
                path.display()
            ),
        )
    })?;
    parse_bindings_value(&value).map_err(|detail| {
        SwarmError::new(
            ErrorCode::BindingsInvalid,
            format!(
                "bindings file does not match the expected schema: {}: {detail}",
                path.display()
            ),
        )
    })
}

fn parse_bindings_value(value: &Value) -> Result<BTreeMap<String, Binding>, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "root must be an object".to_owned())?;
    require_keys(object, &["version", "bindings"])?;
    if object.get("version").and_then(Value::as_u64) != Some(1) {
        return Err("version must be 1".to_owned());
    }
    let bindings = object
        .get("bindings")
        .and_then(Value::as_object)
        .ok_or_else(|| "bindings must be an object".to_owned())?;
    let mut entries = BTreeMap::new();
    for (logical_env_id, entry) in bindings {
        entries.insert(logical_env_id.clone(), parse_binding(entry)?);
    }
    Ok(entries)
}

fn parse_binding(value: &Value) -> Result<Binding, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "binding must be an object".to_owned())?;
    require_keys(
        object,
        &["sandboxId", "workspacePath", "lastRunId", "lastUsedAt"],
    )?;
    let sandbox_id = string_field(object, "sandboxId")?;
    if !is_sandbox_id(sandbox_id) {
        return Err("sandboxId must match sbx_[a-f0-9]{32}".to_owned());
    }
    let workspace_path = string_field(object, "workspacePath")?;
    if !is_normalized_absolute(workspace_path) {
        return Err("workspacePath must be a normalized absolute path".to_owned());
    }
    let last_run_id = match object.get("lastRunId") {
        Some(Value::Null) => None,
        Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
        _ => return Err("lastRunId must be a non-empty string or null".to_owned()),
    };
    let last_used_at = string_field(object, "lastUsedAt")?;
    if DateTime::parse_from_rfc3339(last_used_at).is_err() {
        return Err("lastUsedAt must be an RFC3339 timestamp".to_owned());
    }
    Ok(Binding {
        sandbox_id: sandbox_id.to_owned(),
        workspace_path: workspace_path.to_owned(),
        last_run_id,
        last_used_at: last_used_at.to_owned(),
    })
}

fn require_keys(object: &Map<String, Value>, expected: &[&str]) -> Result<(), String> {
    for key in object.keys() {
        if !expected.contains(&key.as_str()) {
            return Err(format!("unknown field {key}"));
        }
    }
    for key in expected {
        if !object.contains_key(*key) {
            return Err(format!("missing field {key}"));
        }
    }
    Ok(())
}

fn string_field<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} must be a string"))
}

/// 同目录独占临时文件 → 写 → fsync → 0600 → rename。
///
/// 与 Bun `writeAtomic` 一致：失败时尽力删除临时文件，成功后目标要么是旧内容、
/// 要么是完整新内容。
fn write_atomic(path: &Path, text: &str) -> Result<(), SwarmError> {
    let failure = |error: std::io::Error| {
        SwarmError::new(
            ErrorCode::BindingsInvalid,
            format!("cannot replace bindings file: {}: {error}", path.display()),
        )
    };
    let directory = path.parent().ok_or_else(|| {
        SwarmError::new(
            ErrorCode::BindingsInvalid,
            format!("bindings path has no parent directory: {}", path.display()),
        )
    })?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            SwarmError::new(
                ErrorCode::BindingsInvalid,
                format!("bindings file name is not valid UTF-8: {}", path.display()),
            )
        })?;
    let nonce = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.subsec_nanos());
    let temporary = directory.join(format!(
        ".{file_name}.{}.{nanos:09x}{nonce:08x}.tmp",
        std::process::id()
    ));

    let result = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&temporary, path)
    })();

    if let Err(error) = result {
        let _ = std::fs::remove_file(&temporary);
        return Err(failure(error));
    }
    Ok(())
}

#[cfg(test)]
#[path = "bindings_test.rs"]
mod tests;
