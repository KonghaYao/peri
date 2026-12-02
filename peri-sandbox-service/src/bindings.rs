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
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// 提交闸门（测试专用）：把一次提交精确停在一个阶段上，让测试能取消外层请求或
/// 并发删除，而不依赖延时撞窗口。
///
/// 两个阶段对应两次不同的竞态：`BEFORE_LOCK` 停在拿 bindings 表锁之前（提交任务
/// 已创建、内存已登记、绑定尚未落盘），`BEFORE_WRITE` 停在持表锁写盘之前。
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct CommitGate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    armed: std::sync::atomic::AtomicU8,
}

/// 闸门未武装。
#[cfg(test)]
const GATE_OFF: u8 = 0;
/// 停在拿 bindings 表锁之前。
#[cfg(test)]
const GATE_BEFORE_LOCK: u8 = 1;
/// 停在持表锁写盘之前。
#[cfg(test)]
const GATE_BEFORE_WRITE: u8 = 2;

#[cfg(test)]
impl CommitGate {
    /// 武装闸门：下一次提交停在写盘前（已持表锁）。
    pub(crate) fn arm(&self) {
        self.armed.store(GATE_BEFORE_WRITE, Ordering::SeqCst);
    }

    /// 武装闸门：下一次提交停在拿 bindings 表锁之前。
    pub(crate) fn arm_before_lock(&self) {
        self.armed.store(GATE_BEFORE_LOCK, Ordering::SeqCst);
    }

    /// 等到一次提交进入闸门。
    pub(crate) async fn entered(&self) {
        self.entered.notified().await;
    }

    /// 放行被停住的提交。
    pub(crate) fn release(&self) {
        self.release.notify_one();
    }

    async fn pass(&self, phase: u8) {
        if self
            .armed
            .compare_exchange(phase, GATE_OFF, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        self.entered.notify_one();
        self.release.notified().await;
    }
}

/// `bindings.json` 的读写入口。
///
/// `load` 是启动期同步路径（只读一次）；`record`/`forget` 串行化写入，供 HTTP
/// 处理使用。提交（写盘 + 内存表替换）在独立的 owned 任务里完成：调用方 future
/// 被丢弃时提交仍会跑完，不会出现「磁盘已写、内存未替换」或半途而废的状态。
///
/// manager 的身份提交必须在自己的提交锁内完成，因此走 [`Self::record_inline`] /
/// [`Self::forget_inline`]：由 manager 的 owned 提交任务提供取消安全性，写入不再
/// 派生第二个任务。
#[derive(Debug)]
pub struct BindingsStore {
    path: PathBuf,
    sqlite: Option<SqlitePool>,
    entries: std::sync::Arc<tokio::sync::Mutex<BTreeMap<String, Binding>>>,
    #[cfg(test)]
    commit_gate: std::sync::Mutex<Option<std::sync::Arc<CommitGate>>>,
}

impl BindingsStore {
    /// 读取 `<root>/bindings.json`；文件缺失视为空表，损坏或权限过宽即失败。
    pub fn load(root: &Path) -> Result<Self, SwarmError> {
        let path = root.join(BINDINGS_FILE);
        let entries = load_bindings(&path)?;
        Ok(Self {
            path,
            sqlite: None,
            entries: std::sync::Arc::new(tokio::sync::Mutex::new(entries)),
            #[cfg(test)]
            commit_gate: std::sync::Mutex::new(None),
        })
    }

    pub(crate) async fn from_sqlite(path: PathBuf, pool: SqlitePool) -> Result<Self, SwarmError> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT id, payload FROM sandbox_bindings")
                .fetch_all(&pool)
                .await
                .map_err(database_error)?;
        let entries = rows
            .into_iter()
            .map(|(id, value)| serde_json::from_str(&value).map(|binding| (id, binding)))
            .collect::<Result<_, _>>()
            .map_err(database_error)?;
        Ok(Self {
            path,
            sqlite: Some(pool),
            entries: std::sync::Arc::new(tokio::sync::Mutex::new(entries)),
            #[cfg(test)]
            commit_gate: std::sync::Mutex::new(None),
        })
    }

    pub(crate) fn is_v1(&self) -> bool {
        self.sqlite.is_some()
    }

    pub(crate) async fn runtime_owned(&self, id: &str) -> Result<bool, SwarmError> {
        match &self.sqlite {
            Some(database) => {
                sqlx::query_scalar("SELECT runtime_owned FROM sandboxes WHERE id = ?")
                    .bind(id)
                    .fetch_optional(database)
                    .await
                    .map(|owned: Option<bool>| owned.unwrap_or(false))
                    .map_err(database_error)
            }
            None => Ok(false),
        }
    }

    pub(crate) async fn set_runtime_owned(&self, id: &str, owned: bool) -> Result<(), SwarmError> {
        if let Some(database) = &self.sqlite {
            sqlx::query("UPDATE sandboxes SET runtime_owned = ? WHERE id = ?")
                .bind(owned)
                .bind(id)
                .execute(database)
                .await
                .map_err(database_error)?;
        }
        Ok(())
    }

    /// 测试钩子：安装并返回提交闸门。
    #[cfg(test)]
    pub(crate) fn commit_gate(&self) -> std::sync::Arc<CommitGate> {
        let gate = std::sync::Arc::new(CommitGate::default());
        *self
            .commit_gate
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(std::sync::Arc::clone(&gate));
        gate
    }

    /// 测试钩子：取当前闸门（提交任务在写盘前经过它）。
    #[cfg(test)]
    fn gate(&self) -> Option<std::sync::Arc<CommitGate>> {
        self.commit_gate
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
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
    /// 候选表先渲染并 flush，落盘成功后才整体替换内存表；任何一步失败时内存表
    /// 保持调用前状态，重试会再次写盘。写盘与内存表替换在 owned 任务里完成，
    /// 调用方被取消（future 丢弃）不会中断提交。
    pub async fn record(&self, logical_env_id: &str, binding: Binding) -> Result<(), SwarmError> {
        self.commit_detached(logical_env_id, Change::Record(binding))
            .await
    }

    /// 删除一条绑定并按候选表重写文件。
    ///
    /// 只有 `DELETE ?deleteData=true` 使用：数据目录与绑定一起消失，下次预留重新
    /// 分配身份。成功返回即代表磁盘上已没有该绑定；内存表缺键时同样重写文件，
    /// 不把「内存不知道」当成 no-op。
    pub async fn forget(&self, logical_env_id: &str) -> Result<(), SwarmError> {
        self.commit_detached(logical_env_id, Change::Forget).await
    }

    /// 在调用方任务内完成一次提交。
    ///
    /// 调用方必须是 manager 的 owned 提交任务：它在持有该环境的提交锁期间调用，
    /// 取消安全由外层任务保证。写入不派生第二个任务，因此提交锁覆盖「写盘 +
    /// 内存替换」的全过程，close 的 `forget` 不会与迟到的写入交错。
    pub(crate) async fn record_inline(
        &self,
        logical_env_id: &str,
        binding: Binding,
    ) -> Result<(), SwarmError> {
        apply_commit(
            std::sync::Arc::clone(&self.entries),
            self.path.clone(),
            self.sqlite.clone(),
            logical_env_id.to_owned(),
            Change::Record(binding),
            self.hook(),
        )
        .await
    }

    /// 在调用方任务内删除一条绑定；取消安全同 [`Self::record_inline`]。
    pub(crate) async fn forget_inline(&self, logical_env_id: &str) -> Result<(), SwarmError> {
        apply_commit(
            std::sync::Arc::clone(&self.entries),
            self.path.clone(),
            self.sqlite.clone(),
            logical_env_id.to_owned(),
            Change::Forget,
            self.hook(),
        )
        .await
    }

    /// 串行提交：owned 任务持有表锁完成「候选表 + 写盘 + 内存表替换」。
    ///
    /// 任务与调用方 future 无关：请求取消只会丢掉等待结果，提交仍会完成或按
    /// 落盘失败保持原表。
    async fn commit_detached(
        &self,
        logical_env_id: &str,
        change: Change,
    ) -> Result<(), SwarmError> {
        let task = tokio::spawn(apply_commit(
            std::sync::Arc::clone(&self.entries),
            self.path.clone(),
            self.sqlite.clone(),
            logical_env_id.to_owned(),
            change,
            self.hook(),
        ));
        task.await.map_err(|error| {
            SwarmError::new(
                ErrorCode::BindingsInvalid,
                format!("bindings commit task failed: {error}"),
            )
        })?
    }

    /// 测试钩子：当前闸门；生产构建没有闸门。
    fn hook(&self) -> CommitHook {
        #[cfg(test)]
        {
            self.gate()
        }
        #[cfg(not(test))]
        {
            None
        }
    }
}

/// 提交前的测试闸门槽；生产构建用空类型保证没有运行期开销。
#[cfg(test)]
type CommitHook = Option<std::sync::Arc<CommitGate>>;
/// 提交前的测试闸门槽；生产构建用空类型保证没有运行期开销。
#[cfg(not(test))]
type CommitHook = Option<std::convert::Infallible>;

/// 一次提交对内存表的改动；候选表始终从最新已提交状态出发。
enum Change {
    Record(Binding),
    Forget,
}

/// 单一提交实现：候选表 →（可选闸门）→ 写盘 → 内存表替换。
async fn apply_commit(
    entries: std::sync::Arc<tokio::sync::Mutex<BTreeMap<String, Binding>>>,
    path: PathBuf,
    sqlite: Option<SqlitePool>,
    key: String,
    change: Change,
    hook: CommitHook,
) -> Result<(), SwarmError> {
    #[cfg(test)]
    if let Some(gate) = hook.as_ref() {
        gate.pass(GATE_BEFORE_LOCK).await;
    }
    #[cfg(not(test))]
    let _ = hook;
    let mut entries = entries.lock_owned().await;
    if let Some(pool) = sqlite {
        match change {
            Change::Record(binding) => {
                let value = serde_json::to_string(&binding).map_err(database_error)?;
                sqlx::query(
                    "INSERT INTO sandbox_bindings (id, payload) VALUES (?, ?) \
                     ON CONFLICT(id) DO UPDATE SET payload = excluded.payload",
                )
                .bind(&key)
                .bind(value)
                .execute(&pool)
                .await
                .map_err(database_error)?;
                entries.insert(key, binding);
            }
            Change::Forget => {
                sqlx::query("DELETE FROM sandbox_bindings WHERE id = ?")
                    .bind(&key)
                    .execute(&pool)
                    .await
                    .map_err(database_error)?;
                entries.remove(&key);
            }
        }
        return Ok(());
    }
    let mut candidate = entries.clone();
    match change {
        Change::Record(binding) => {
            candidate.insert(key, binding);
        }
        Change::Forget => {
            candidate.remove(&key);
        }
    }
    let text = render(&candidate)?;
    #[cfg(test)]
    if let Some(gate) = hook.as_ref() {
        gate.pass(GATE_BEFORE_WRITE).await;
    }
    flush(&path, text).await?;
    *entries = candidate;
    Ok(())
}

fn database_error(error: impl std::fmt::Display) -> SwarmError {
    SwarmError::new(
        ErrorCode::BindingsInvalid,
        format!("sandbox registry: {error}"),
    )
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

pub(crate) fn load_bindings(path: &Path) -> Result<BTreeMap<String, Binding>, SwarmError> {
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
