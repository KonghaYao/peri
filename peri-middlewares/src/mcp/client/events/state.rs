//! Events 订阅的**客户端自有状态**：cursor + 最近 `eventId` 去重环。
//!
//! 规范把订阅状态完全交给客户端（"Client-Owned Subscription State"），cursor 是
//! 不透明位置，`eventId` 去重「按订阅」生效且要跨崩溃 / 重启继续（SEP-3415
//! §Event Occurrences）。因此状态必须落盘，且键要把订阅身份完整编码：
//!
//! ```text
//! ~/.peri/cache/mcp/events/v1/<sha256(server + 传输指纹 + 事件名 + 规范化 arguments)>.json
//! ```
//!
//! 传输指纹变化（stdio 的 command/args、HTTP 的 url）⇒ 换文件，等价于「从现在
//! 开始」，不会把另一条链路的 cursor 用到新 server 上。
//!
//! 文件损坏或 `version` 不符按**无状态**处理并重写：宁可丢一段可恢复历史，
//! 也不能把无法解释的位置发给 server。

use std::collections::HashSet;
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
#[cfg(any(test, feature = "test-support"))]
use std::sync::Arc;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use sha2::Digest;
use sha2::Sha256;

/// 状态文件版本；不符即视为无状态。
pub(crate) const EVENT_STATE_VERSION: u32 = 1;
/// 去重环容量（最近 `eventId`）。
pub(crate) const MAX_RECENT_EVENT_IDS: usize = 256;
/// 状态文件上限：正常远小于它；超出按异常处理，拒绝写入（不截断 cursor）。
const MAX_STATE_FILE_BYTES: usize = 64 * 1024;

/// 一条订阅的持久化键（已哈希，不含 server 名 / 参数明文）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct EventStateKey {
    digest: String,
}

impl EventStateKey {
    /// 由订阅身份构造键：server + 传输指纹 + 事件名 + 规范化 arguments。
    pub(crate) fn new(
        server: &str,
        transport_fingerprint: &str,
        event: &str,
        arguments: Option<&Value>,
    ) -> Self {
        let canonical_arguments = arguments
            .map(canonical_json)
            .unwrap_or_else(|| "{}".to_string());
        let mut hasher = Sha256::new();
        hasher.update(EVENT_STATE_VERSION.to_string().as_bytes());
        hasher.update(b"\n");
        hasher.update(server.as_bytes());
        hasher.update(b"\n");
        hasher.update(transport_fingerprint.as_bytes());
        hasher.update(b"\n");
        hasher.update(event.as_bytes());
        hasher.update(b"\n");
        hasher.update(canonical_arguments.as_bytes());
        let digest = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self { digest }
    }

    /// 状态文件名（不含扩展名）；只含十六进制摘要。
    pub(crate) fn file_stem(&self) -> &str {
        &self.digest
    }
}

/// 有界的 `eventId` 去重环（`VecDeque` 保序 + `HashSet` 查重）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DedupRing {
    order: VecDeque<String>,
    seen: HashSet<String>,
}

impl DedupRing {
    /// 环容量。
    pub(crate) const CAPACITY: usize = MAX_RECENT_EVENT_IDS;

    /// 从持久化的 id 列表重建（超出容量时保留**最后** `CAPACITY` 条）。
    pub(crate) fn from_ids(ids: impl IntoIterator<Item = String>) -> Self {
        let mut ring = Self::default();
        for id in ids {
            ring.insert(&id);
        }
        ring
    }

    /// 记录一个 `eventId`；首次出现返回 `true`，重复返回 `false`。
    pub(crate) fn insert(&mut self, event_id: &str) -> bool {
        if self.contains(event_id) {
            return false;
        }
        self.seen.insert(event_id.to_string());
        self.order.push_back(event_id.to_string());
        while self.order.len() > Self::CAPACITY {
            if let Some(evicted) = self.order.pop_front() {
                self.seen.remove(&evicted);
            }
        }
        true
    }

    pub(crate) fn contains(&self, event_id: &str) -> bool {
        self.seen.contains(event_id)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub(crate) fn ids(&self) -> impl Iterator<Item = &str> {
        self.order.iter().map(String::as_str)
    }
}

/// 一条订阅的已恢复状态。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EventCursorState {
    /// `None` 表示无从续传（事件类型不支持 replay，或从未拿到过 cursor）。
    pub(crate) cursor: Option<String>,
    pub(crate) recent: DedupRing,
}

impl EventCursorState {
    /// 记录成功投递的 `eventId`；重复返回 `false`（调用方跳过投递）。
    pub(crate) fn admit(&mut self, event_id: &str) -> bool {
        self.recent.insert(event_id)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventStateFile {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent_event_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
}

/// 跨进程的订阅状态存储。
#[derive(Clone)]
pub(crate) struct McpEventStateStore {
    root: PathBuf,
    /// 测试根目录：生命周期与存储绑定，避免落到真实 `~/.peri`。
    #[cfg(any(test, feature = "test-support"))]
    _test_root: Option<Arc<tempfile::TempDir>>,
}

impl Default for McpEventStateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl McpEventStateStore {
    pub(crate) fn new() -> Self {
        let base = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
        Self {
            root: base
                .join(".peri")
                .join("cache")
                .join("mcp")
                .join("events")
                .join("v1"),
            #[cfg(any(test, feature = "test-support"))]
            _test_root: None,
        }
    }

    /// 隔离的测试根（`test-support`：跨 crate 集成测试共用同一夹具）。
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn isolated_for_test() -> Self {
        let test_root = Arc::new(tempfile::tempdir().expect("创建 MCP events 测试目录失败"));
        Self {
            root: test_root.path().to_path_buf(),
            _test_root: Some(test_root),
        }
    }

    /// 键对应的状态文件路径。
    pub(crate) fn path_for(&self, key: &EventStateKey) -> PathBuf {
        self.root.join(format!("{}.json", key.file_stem()))
    }

    /// 读取状态；缺失 / 损坏 / 版本不符都返回 `None`（按「从现在开始」处理）。
    ///
    /// 同步小文件 IO（≤ 64 KiB）：调用点是低频的投递 / 心跳路径，单次阻塞可忽略，
    /// 且不需要跨 await 持锁。
    pub(crate) fn load(&self, key: &EventStateKey) -> Option<EventCursorState> {
        let path = self.path_for(key);
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => return None,
        };
        if metadata.len() > MAX_STATE_FILE_BYTES as u64 {
            tracing::warn!(
                bytes = metadata.len(),
                "MCP events 状态文件超限，按无状态处理"
            );
            return None;
        }
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(%error, "MCP events 状态读取失败，按无状态处理");
                return None;
            }
        };
        let Ok(file) = serde_json::from_slice::<EventStateFile>(&bytes) else {
            tracing::warn!("MCP events 状态文件无法解析，按无状态处理");
            return None;
        };
        if file.version != EVENT_STATE_VERSION {
            tracing::warn!(
                version = file.version,
                expected = EVENT_STATE_VERSION,
                "MCP events 状态版本不符，按无状态处理"
            );
            return None;
        }
        Some(EventCursorState {
            cursor: file.cursor.filter(|cursor| !cursor.is_empty()),
            recent: DedupRing::from_ids(file.recent_event_ids),
        })
    }

    /// 写入状态（同目录临时文件 + `rename` 原子替换）。
    ///
    /// `cursor` 为 `None` 时**不写** `cursor` 字段：规范要求不支持 replay 的类型
    /// 不得持久化位置，写回 `null` 会让旧位置有机会复活。整条状态为空时删除文件。
    pub(crate) fn save(&self, key: &EventStateKey, state: &EventCursorState) {
        let path = self.path_for(key);
        if state.cursor.is_none() && state.recent.is_empty() {
            if path.exists() {
                if let Err(error) = fs::remove_file(&path) {
                    tracing::warn!(%error, "MCP events 状态清理失败");
                }
            }
            return;
        }
        let file = EventStateFile {
            version: EVENT_STATE_VERSION,
            cursor: state.cursor.clone(),
            recent_event_ids: state.recent.ids().map(str::to_string).collect(),
            updated_at: Some(peri_time::now_utc_rfc3339()),
        };
        let payload = self.serialize_within_limit(&path, file);
        let Some(payload) = payload else {
            return;
        };
        if let Err(error) = self.write_atomically(&path, &payload) {
            tracing::warn!(%error, "MCP events 状态写入失败");
        }
    }

    /// 序列化状态；超出 [`MAX_STATE_FILE_BYTES`] 时按 cursor 语义处理。
    ///
    /// - `cursor: Some(..)`：普通快照，保持「拒绝写入、旧文件不动」的既有行为；
    /// - `cursor: None`：清空游标的契约优先于去重历史——裁剪最旧 `eventId` 到预算内，
    ///   避免旧 cursor 因超限保存失败而在重启后复活。全裁完仍超限（只剩
    ///   `cursor:null`）时删除文件，与空状态等价。
    fn serialize_within_limit(&self, path: &PathBuf, mut file: EventStateFile) -> Option<Vec<u8>> {
        let mut payload = serialize_state(&file)?;
        if payload.len() <= MAX_STATE_FILE_BYTES {
            return Some(payload);
        }
        if file.cursor.is_some() {
            tracing::warn!(
                bytes = payload.len(),
                limit = MAX_STATE_FILE_BYTES,
                "MCP events 状态超限，拒绝写入"
            );
            return None;
        }
        let retained = file.recent_event_ids.len();
        while payload.len() > MAX_STATE_FILE_BYTES && !file.recent_event_ids.is_empty() {
            file.recent_event_ids.remove(0);
            payload = serialize_state(&file)?;
        }
        if payload.len() > MAX_STATE_FILE_BYTES {
            // 只剩 `cursor:null` 与空环：删除旧文件，绝不恢复旧 cursor。
            if let Err(error) = fs::remove_file(path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(%error, "MCP events 状态清理失败");
                }
            }
            return None;
        }
        if file.recent_event_ids.len() != retained {
            tracing::warn!(
                bytes = payload.len(),
                retained = file.recent_event_ids.len(),
                trimmed = retained - file.recent_event_ids.len(),
                "MCP events 清空 cursor 时去重环超限，已裁剪最旧条目"
            );
        }
        Some(payload)
    }

    fn write_atomically(&self, path: &PathBuf, payload: &[u8]) -> std::io::Result<()> {
        let parent = path.parent().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "state path has no parent")
        })?;
        fs::create_dir_all(parent)?;
        let temporary = parent.join(format!(
            ".{}.{}.tmp",
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("state"),
            std::process::id()
        ));
        fs::write(&temporary, payload)?;
        fs::rename(&temporary, path)
    }
}

/// 状态文件序列化（失败只告警，不 panic）。
fn serialize_state(file: &EventStateFile) -> Option<Vec<u8>> {
    match serde_json::to_vec(file) {
        Ok(payload) => Some(payload),
        Err(error) => {
            tracing::warn!(%error, "MCP events 状态序列化失败");
            None
        }
    }
}

/// 规范化 JSON（对象键排序、紧凑输出），用作哈希材料。
///
/// 不能依赖 `serde_json::Map` 的当前实现恰好有序：显式排序后，
/// 同一组 arguments 无论书写顺序都命中同一状态文件。
fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            let mut rendered = String::from("{");
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index > 0 {
                    rendered.push(',');
                }
                rendered.push_str(&Value::String(key.clone()).to_string());
                rendered.push(':');
                rendered.push_str(&canonical_json(value));
            }
            rendered.push('}');
            rendered
        }
        Value::Array(items) => {
            let mut rendered = String::from("[");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    rendered.push(',');
                }
                rendered.push_str(&canonical_json(item));
            }
            rendered.push(']');
            rendered
        }
        other => other.to_string(),
    }
}
