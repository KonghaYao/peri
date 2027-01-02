//! Implementation leaf for `crate::session::transcript`.

use super::view;
use super::AtomicBatchCommit;
use super::{StagedData, TranscriptEntry};
pub(super) use std::collections::{HashMap, HashSet};
pub(super) use std::fmt::{self, Debug, Formatter};
pub(super) use std::sync::atomic::AtomicU8;
pub(super) use std::sync::atomic::Ordering;
pub(super) use std::sync::Arc;

pub(super) use anyhow::anyhow;

pub(super) use crate::agent::compact_v2::projection::MessageProjectionDirective;
pub(super) use crate::messages::{BaseMessage, MessageId};
pub(super) use crate::thread::ThreadId;

pub(super) use peri_acp_types::session_resources::SessionResources;
pub(super) use peri_acp_types::store::history;
pub(super) use peri_acp_types::store::{MessageFlags, PersistedPayload};
pub(super) use peri_acp_types::system_reminder::{ReminderAudience, TrustedSystemReminder};

pub(super) use super::persistence::{PersistenceBudget, Reservation};

/// 待持久化积压默认上限（条数）。
///
/// 覆盖 channel 队列 + writer 待批量 + in-flight 批次三处；阈值是保守上界，
/// 由 F 阶段按真实后端测量后校准（不得为了跑通而放宽到「等于没有界」）。
pub const DEFAULT_PENDING_MAX_ITEMS: usize = 1024;

/// 待持久化积压默认上限（字节，按 canonical payload 编码长度估算）。
pub const DEFAULT_PENDING_MAX_BYTES: usize = 16 * 1024 * 1024;

// Callers retain the outcome when a cancellable commit owns the transcript.
// An ordinary atomic exchange restores the previous state.
#[derive(Debug, Clone, Default)]
pub struct CompactionCommitState(pub(super) Arc<AtomicU8>);

impl CompactionCommitState {
    #[must_use]
    pub fn is_uncertain(&self) -> bool {
        self.0.load(Ordering::SeqCst) == 1
    }

    #[must_use]
    pub fn has_committed(&self) -> bool {
        self.0.load(Ordering::SeqCst) == 2
    }

    pub(super) fn mark_pending(&self) {
        self.0.store(1, Ordering::SeqCst);
    }

    pub(super) fn restore(&self, state: u8) {
        self.0.store(state, Ordering::SeqCst);
    }

    pub(super) fn mark_committed(&self) {
        self.0.store(2, Ordering::SeqCst);
    }
}

/// Owned handles for a single history transaction. The old view stays
/// readable while the backend commits. A dropped future leaves the shared
/// marker pending so the caller cannot publish a stale copy on cancellation.
struct CompactionWrite {
    store: Arc<dyn SessionResources>,
    thread_id: ThreadId,
    state: CompactionCommitState,
    previous: u8,
}

impl CompactionWrite {
    async fn persist(&self, change: &crate::thread::CompactionChange) -> anyhow::Result<()> {
        if let Err(error) = self.store.apply_compaction(&self.thread_id, change).await {
            if error.effect() == peri_acp_types::session_resources::MutationOutcome::NotApplied {
                self.state.restore(self.previous);
            }
            tracing::error!(%error, uncertain = self.state.is_uncertain(), "compact commit failed");
            return Err(error.into());
        }
        Ok(())
    }
}

// ─── PersistOp ────────────────────────────────────────────────────────────────

/// 持久化操作 — 通过异步通道传递富操作给 writer task
///
/// 普通异步写入携带[预算预留](Reservation)，writer 在效果确定后归还。
/// `CommitBatch` 由共享 pending 信号单飞准入，持有本次不可分交换的原有正文，
/// 不额外深拷贝进普通 Append 积压；Barrier / Shutdown 不占额度。
#[derive(Debug)]
pub enum PersistOp {
    /// 追加新消息（canonical payload）
    Append {
        payload: PersistedPayload,
        reserved: Reservation,
    },
    /// 一次已结算交换的原子持久化；不进入普通 Append 的异步积压。
    CommitBatch(AtomicBatchCommit),
    /// 更新消息标记（投影变更集）
    UpdateFlags {
        id: MessageId,
        flags: MessageFlags,
        reserved: Reservation,
    },
    /// 批量应用 compaction 标记变更（一次完整投影行为，缓存由资源侧维护）
    ApplyCompactionBatch {
        updates: Vec<(MessageId, MessageFlags)>,
        reserved: Reservation,
    },
    /// 确认此前所有持久化操作均已实际调用 store
    Barrier(tokio::sync::oneshot::Sender<anyhow::Result<()>>),
    /// 优雅关闭：flush 剩余积压后退出 writer task（Drop / shutdown_persistence 发送）
    Shutdown,
}

// ─── MessageTranscript ────────────────────────────────────────────────────────

/// 会话消息权威存储（v2）
///
/// 所有外部操作一律按 MessageId 寻址。内部通过 `id_index` 索引表支持 O(1) 查找。
/// `ancestor_len` 标记祖先消息边界，Fork/Background Agent 继承的祖先消息只读。
pub struct MessageTranscript {
    /// 消息列表（顺序即对话时间线）
    pub(super) entries: Vec<TranscriptEntry>,
    /// id → Vec 下标索引表（O(1) 查找）
    pub(super) id_index: HashMap<MessageId, usize>,
    /// messages[..ancestor_len] = 只读祖先消息
    pub(super) ancestor_len: usize,
    /// 两阶段写入暂存区
    pub(super) staged: Option<StagedData>,
    /// 消息标记（truncated / excluded）
    pub(super) flags: HashMap<MessageId, MessageFlags>,
    /// 异步持久化发送端
    pub(super) persist_tx: Option<Arc<tokio::sync::mpsc::UnboundedSender<PersistOp>>>,
    /// 持久化 writer task 的 AbortHandle
    pub(super) persist_handle: Option<tokio::task::AbortHandle>,
    /// 持久化目标 thread id
    pub(super) thread_id: Option<ThreadId>,
    /// 当前执行期间是否已提交异步压缩。
    ///
    /// 此标记不持久化；executor 用它区分异步压缩的合法可见快照和
    /// 取消后可能不完整的临时 transcript。
    pub(super) async_compaction_committed: bool,
    pub(super) compaction_commit_state: CompactionCommitState,
    /// 会话资源门面引用（保留 Arc 让资源在 transcript 存活期间不被释放，
    /// spawned writer task 持有独立 clone）——compact 生命周期等**需要确认结果**的
    /// 写入直接经它执行，不走普通 PersistOp 队列。
    pub(super) session_resources: Option<Arc<dyn SessionResources>>,
    /// 待持久化预算（与 writer 共享）：条数/字节有界，预留失败即 sticky 失败。
    pub(super) budget: Option<Arc<PersistenceBudget>>,
    /// 实例身份（见 [`TranscriptRevision`]）
    pub(super) view_instance: u64,
    /// 内容修订号（见 [`TranscriptRevision`]）
    pub(super) view_revision: u64,
    /// Only destructive edits invalidate a reserved prefix. Appends still invalidate the view.
    pub(super) prefix_generation: u64,
    /// 已提交条目的内容版本缓存；正文仅在 replace/rebuild/破坏性变更后失效。
    pub(super) version_cache: parking_lot::Mutex<HashMap<MessageId, String>>,
}

impl Debug for MessageTranscript {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessageTranscript")
            .field("entries_len", &self.entries.len())
            .field("id_index_len", &self.id_index.len())
            .field("ancestor_len", &self.ancestor_len)
            .field("has_staged", &self.staged.is_some())
            .field("flags_len", &self.flags.len())
            .field("has_persistence", &self.persist_tx.is_some())
            .finish()
    }
}

impl Default for MessageTranscript {
    fn default() -> Self {
        Self::new()
    }
}

/// 持久化提醒的交接端口：资源门面、会话 id、可选的持久化写队列。
pub type IdempotentReminderPort = (
    Arc<dyn SessionResources>,
    ThreadId,
    Option<Arc<tokio::sync::mpsc::UnboundedSender<PersistOp>>>,
);

impl MessageTranscript {
    /// 创建空 Transcript
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            id_index: HashMap::new(),
            ancestor_len: 0,
            staged: None,
            flags: HashMap::new(),
            persist_tx: None,
            persist_handle: None,
            thread_id: None,
            async_compaction_committed: false,
            compaction_commit_state: CompactionCommitState::default(),
            session_resources: None,
            budget: None,
            view_instance: view::next_instance_id(),
            view_revision: 0,
            prefix_generation: 0,
            version_cache: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn push_loaded_payload(&mut self, payload: PersistedPayload) {
        let entry = match payload {
            PersistedPayload::Message(message) => TranscriptEntry::Message(message),
            PersistedPayload::SystemReminder { id, reminder } => {
                TranscriptEntry::Reminder { id, reminder }
            }
        };
        self.id_index.insert(entry.id(), self.entries.len());
        self.entries.push(entry);
        self.bump_append_revision();
    }

    /// 装载主 Agent 已持久化的历史，保持为可压缩的自有消息。
    ///
    /// 与 [`Self::with_ancestor_payloads`] 不同，此路径不移动 `ancestor_len`；普通
    /// 跨 turn 历史属于当前 Agent，只有安全且已解除保护的自有区间可被摘要替换。
    #[must_use]
    pub fn with_own_payloads(mut self, payloads: Vec<PersistedPayload>) -> Self {
        for payload in payloads {
            self.push_loaded_payload(payload);
        }
        self
    }

    /// 装载来源明确的继承 payload，并将其划入只读 ancestor region。
    ///
    /// 调用方若拿到“父快照 + 当前 thread 历史”的平铺列表，必须先恢复来源边界；
    /// 不得把混合 ownership 的列表整体传入本方法。
    #[must_use]
    pub fn with_ancestor_payloads(mut self, payloads: Vec<PersistedPayload>) -> Self {
        for payload in payloads {
            self.push_loaded_payload(payload);
        }
        self.ancestor_len = self.entries.len();
        self
    }

    /// 设置祖先消息（Fork/Background Agent 从父 Agent 继承）
    ///
    /// 祖先消息只读——Compact 仅操作边界之后的自有消息。
    #[must_use]
    pub fn with_ancestor(mut self, messages: Vec<BaseMessage>) -> Self {
        let len = messages.len();
        for msg in &messages {
            let id = msg.id();
            self.id_index.insert(id, self.entries.len());
            self.entries.push(TranscriptEntry::Message(msg.clone()));
        }
        self.ancestor_len = len;
        self.bump_view_revision();
        self
    }

    // ── 查询 ──────────────────────────────────────────────────────────────────

    /// 获取全部条目（不可变引用）
    #[must_use]
    pub fn entries(&self) -> &[TranscriptEntry] {
        &self.entries
    }

    /// 热态当前**有效**（未排除）的 canonical 载荷快照。
    ///
    /// 只覆盖热 transcript 里仍然有效的条目：异步压缩提交成功后，被排除的 own
    /// 历史已经释放，不再出现在这里。需要**完整历史**（含已排除正文）时必须读存储，
    /// 走 [`SessionResources::load_session_history`]，不从热态导出。
    #[must_use]
    pub fn active_payloads(&self) -> Vec<PersistedPayload> {
        self.entries
            .iter()
            .filter(|entry| !self.flags(entry.id()).excluded)
            .cloned()
            .map(|entry| match entry {
                TranscriptEntry::Message(message) => PersistedPayload::Message(message),
                TranscriptEntry::Reminder { id, reminder } => {
                    PersistedPayload::SystemReminder { id, reminder }
                }
            })
            .collect()
    }

    /// 对象级内存快照（只读诊断；不克隆正文）。
    ///
    /// `own` / `inherited` 按 [`Self::ancestor_len`] 分开计量；`reserved` 是
    /// `String` / `Vec` capacity 下界，不是分配器统计。测试与采样共用同一入口。
    #[must_use]
    pub fn memory_snapshot(&self) -> crate::session::memory_probe::TranscriptMemorySnapshot {
        crate::session::memory_probe::transcript_snapshot(
            &self.entries,
            self.ancestor_len,
            &self.flags,
            self.entries.capacity(),
            self.id_index.capacity(),
            self.flags.capacity(),
            self.staged.as_ref(),
        )
    }

    /// DEBUG 未启用时零成本：先检查 target，再构造快照并输出结构化字段。
    pub fn sample_memory(&self, stage: &'static str, origin: &str) {
        if !crate::session::memory_probe::observations_enabled() {
            return;
        }
        crate::session::memory_probe::log_transcript(stage, origin, &self.memory_snapshot());
    }

    /// 获取所有**可见**普通消息（跳过 excluded 与 canonical reminder）
    #[must_use]
    pub fn visible_messages(&self) -> Vec<&BaseMessage> {
        self.entries
            .iter()
            .filter(|entry| !self.flags(entry.id()).excluded)
            .filter_map(TranscriptEntry::as_message)
            .collect()
    }

    /// Projects visible transcript entries for the model. Canonical reminders are encoded only here.
    ///
    /// 只有声明 [`ReminderAudience::Model`] 的 canonical reminder 进入模型请求；
    /// Tui-only / Diagnostics-only / DiagnosticOnly 提醒既不编码也不投递。
    pub fn visible_model_messages(&self) -> anyhow::Result<Vec<BaseMessage>> {
        self.entries
            .iter()
            .filter(|entry| !self.flags(entry.id()).excluded)
            .filter(|entry| entry.visible_to(ReminderAudience::Model))
            .map(TranscriptEntry::project_message)
            .collect()
    }

    pub fn append_system_reminder(&mut self, reminder: TrustedSystemReminder) -> MessageId {
        let id = MessageId::new();
        let idx = self.entries.len();
        self.id_index.insert(id, idx);
        self.entries
            .push(TranscriptEntry::Reminder { id, reminder });
        self.bump_append_revision();
        self.persist_appended_entry(self.entries[idx].clone());
        id
    }

    /// Mirror an already committed, stable-ID reminder into the in-memory view.
    /// The caller must commit through SessionResources first; this path never
    /// enters the asynchronous transcript writer a second time.
    pub fn mirror_committed_reminder(
        &mut self,
        id: MessageId,
        reminder: TrustedSystemReminder,
    ) -> bool {
        if self.id_index.contains_key(&id) {
            return false;
        }
        let idx = self.entries.len();
        self.id_index.insert(id, idx);
        self.entries
            .push(TranscriptEntry::Reminder { id, reminder });
        self.bump_append_revision();
        true
    }

    pub fn mirror_committed_payload(&mut self, payload: PersistedPayload) -> bool {
        if self.id_index.contains_key(&payload.id()) {
            return false;
        }
        self.push_loaded_payload(payload);
        true
    }

    pub fn idempotent_reminder_port(&self) -> Option<IdempotentReminderPort> {
        Some((
            Arc::clone(self.session_resources.as_ref()?),
            self.thread_id.as_ref()?.clone(),
            self.persist_tx_handle(),
        ))
    }

    #[must_use]
    pub fn with_compaction_commit_state(mut self, state: CompactionCommitState) -> Self {
        self.compaction_commit_state = state;
        self
    }

    #[must_use]
    pub fn compaction_commit_state(&self) -> CompactionCommitState {
        self.compaction_commit_state.clone()
    }

    /// 当前执行期间是否已提交异步压缩。
    #[must_use]
    pub fn async_compaction_committed(&self) -> bool {
        self.async_compaction_committed
    }

    /// 标记异步压缩已成功写入持久化存储和内存 transcript。
    pub fn mark_async_compaction_committed(&mut self) {
        self.async_compaction_committed = true;
    }

    /// 每轮执行开始时清空「本轮已提交异步压缩」标记。
    ///
    /// 该标记是**每轮**事实而不是会话历史：`mark_async_compaction_committed` 之后若不复位，
    /// 后续普通 append 会被 Host 误当成新的异步压缩提交，从而每轮多读一次 storage bounds。
    pub fn reset_async_compaction_committed(&mut self) {
        self.async_compaction_committed = false;
    }

    /// 按 id 获取条目（O(1)）
    pub fn get(&self, id: MessageId) -> Option<&TranscriptEntry> {
        self.id_index.get(&id).map(|&idx| &self.entries[idx])
    }

    /// 该 id 之后（时间线更晚）的条目切片；id 已不在 transcript 时返回 `None`。
    ///
    /// 供以稳定身份锚定时间线位置的消费者使用（收缩/重排后位置不再可比）。
    pub fn entries_after(&self, id: MessageId) -> Option<&[TranscriptEntry]> {
        let idx = *self.id_index.get(&id)?;
        Some(&self.entries[idx + 1..])
    }

    /// 祖先消息数量
    #[must_use]
    pub fn ancestor_len(&self) -> usize {
        self.ancestor_len
    }

    /// 消息总数
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    // ── 写入 ──────────────────────────────────────────────────────────────────

    /// 追加单条消息，返回其 MessageId
    ///
    /// 仅用于非 AI 消息（Human / System / 独立 ToolResult）。
    /// AI 消息（含 tool_calls）应使用 staging 流程。
    pub fn append(&mut self, message: BaseMessage) -> MessageId {
        let id = message.id();
        let idx = self.entries.len();
        self.id_index.insert(id, idx);
        self.entries.push(TranscriptEntry::Message(message));
        self.bump_append_revision();
        // 异步持久化（先同步预留额度；无法预留时只留 sticky 失败，不假装已保存）
        self.persist_appended_entry(self.entries[idx].clone());
        id
    }

    /// 批量追加消息，返回所有 MessageId
    pub fn append_batch(&mut self, messages: Vec<BaseMessage>) -> Vec<MessageId> {
        let mut ids = Vec::with_capacity(messages.len());
        for msg in messages {
            let id = msg.id();
            let idx = self.entries.len();
            self.id_index.insert(id, idx);
            self.entries.push(TranscriptEntry::Message(msg));
            ids.push(id);
            self.persist_appended_entry(self.entries[idx].clone());
        }
        if !ids.is_empty() {
            self.bump_append_revision();
        }
        ids
    }

    /// 按 MessageId 替换消息内容（in-place，不改变 id_index）
    ///
    /// 仅更新 `entries` 中的消息本体。ID 不存在时 no-op。
    /// 不触发异步持久化（假设调用方会在后续正常写入路径中持久化）。
    pub fn replace_by_id(&mut self, message: BaseMessage) {
        if let Some(&idx) = self.id_index.get(&message.id()) {
            self.entries[idx] = TranscriptEntry::Message(message);
            // 同长度替换同样改变模型可见内容，必须递增修订号
            self.bump_view_revision();
        }
    }

    // ── Staging ────────────────────────────────────────────────────────────────

    /// 暂存 AI 消息（含 tool_calls），不写入主列表
    ///
    /// 若已有暂存数据，先丢弃旧的（同一轮不应出现两个 AI 消息）。
    pub fn stage_ai_message(&mut self, ai_message: BaseMessage) {
        self.staged = Some(StagedData {
            ai_message,
            tool_results: Vec::new(),
        });
    }

    /// 向暂存区追加 ToolResult
    ///
    /// 必须在 `stage_ai_message` 之后调用，否则 no-op。
    pub fn stage_tool_result(&mut self, tool_result: BaseMessage) {
        if let Some(ref mut staged) = self.staged {
            staged.tool_results.push(tool_result);
        }
    }

    /// 原子提交暂存数据到主列表
    ///
    /// 提交顺序：AI 消息 → ToolResult 列表。
    /// 提交后清空暂存区，触发持久化。
    pub fn commit_staged(&mut self) {
        let staged = match self.staged.take() {
            Some(s) => s,
            None => return,
        };

        // 写入 AI 消息
        let ai_id = staged.ai_message.id();
        let ai_idx = self.entries.len();
        self.id_index.insert(ai_id, ai_idx);
        self.entries
            .push(TranscriptEntry::Message(staged.ai_message));
        self.persist_appended_entry(self.entries[ai_idx].clone());

        // 写入 ToolResult 列表
        for tool_result in staged.tool_results {
            let id = tool_result.id();
            let idx = self.entries.len();
            self.id_index.insert(id, idx);
            self.entries.push(TranscriptEntry::Message(tool_result));
            self.persist_appended_entry(self.entries[idx].clone());
        }
        self.bump_append_revision();
    }

    /// 丢弃暂存数据（Cancel/Error 时调用）
    pub fn discard_staged(&mut self) {
        self.staged = None;
    }

    /// 是否有暂存数据
    #[must_use]
    pub fn has_staged(&self) -> bool {
        self.staged.is_some()
    }

    // ── 标记 ──────────────────────────────────────────────────────────────────

    pub(super) fn can_update_own_flags(&self, id: MessageId) -> bool {
        let allowed = self
            .id_index
            .get(&id)
            .is_some_and(|index| *index >= self.ancestor_len);
        if !allowed {
            tracing::warn!(?id, "ignoring flag mutation outside own transcript region");
        }
        allowed
    }

    /// 设置旧版投影使用的 truncated 标记。
    pub fn set_truncated(&mut self, id: MessageId, value: bool) {
        if !self.can_update_own_flags(id) {
            return;
        }
        self.flags.entry(id).or_default().truncated = value;
        self.bump_view_revision();
        let flags = self.flags[&id].clone();
        self.persist_flags(id, flags);
    }

    /// 设置归档排除标记。
    pub fn set_excluded(&mut self, id: MessageId, value: bool) {
        if !self.can_update_own_flags(id) {
            return;
        }
        self.flags.entry(id).or_default().excluded = value;
        self.bump_view_revision();
        let flags = self.flags[&id].clone();
        self.persist_flags(id, flags);
    }

    /// 记录旧版投影的渲染指令。
    ///
    /// 历史预览指令随消息的 flags 持久化，恢复请求时按记录渲染。
    /// 该方法只适用于需要截断的渲染指令。
    /// 设置 projection 的同时也会设置 truncated=true。
    pub fn set_flags_projection(&mut self, id: MessageId, directive: MessageProjectionDirective) {
        if !self.can_update_own_flags(id) {
            return;
        }
        let existing = self.flags.get(&id).cloned().unwrap_or_default();
        let flags = history::flags_with_projection(&existing, directive);
        self.flags.insert(id, flags.clone());
        self.bump_view_revision();
        self.persist_flags(id, flags);
    }

    /// 清除指定消息的所有标记
    pub fn clear_flags(&mut self, id: MessageId) {
        if !self.can_update_own_flags(id) {
            return;
        }
        self.flags.remove(&id);
        self.bump_view_revision();
        self.persist_flags(id, MessageFlags::default());
    }

    /// 批量恢复消息标记（用于 session 恢复时从持久化存储加载 flags）
    ///
    /// 仅插入非默认标记，不触发持久化（持久化已有完整 flags 数据）。
    pub fn set_flags_batch(&mut self, batch: std::collections::HashMap<MessageId, MessageFlags>) {
        let mut changed = false;
        for (id, flags) in batch {
            if flags != MessageFlags::default() {
                self.flags.insert(id, flags);
                changed = true;
            }
        }
        if changed {
            self.bump_view_revision();
        }
    }

    /// 原子提交 compaction 生命周期到持久化存储及内存 transcript。
    ///
    /// 仅在 store 事务成功后更新内存；事务已经持久化全部变更，不能再排队普通 PersistOp。
    pub async fn commit_compaction_lifecycle(
        &mut self,
        lifecycle: crate::thread::CompactionChange,
    ) -> anyhow::Result<()> {
        let write = self.begin_compaction(&lifecycle)?;
        self.flush_persistence().await?;
        write.persist(&lifecycle).await?;
        self.finish_compaction(&lifecycle)
    }

    /// Validate the candidate against the live prefix *after* the writer has
    /// drained earlier appends. Never swap the live transcript for an empty
    /// one across an await. A concurrent tail append must survive publication.
    pub(crate) async fn commit_async_compaction_lifecycle<T>(
        shared: &parking_lot::RwLock<Self>,
        prepare: impl FnOnce(&Self) -> crate::error::AgentResult<(crate::thread::CompactionChange, T)>,
    ) -> crate::error::AgentResult<T> {
        let tx = shared.read().persist_tx_handle();
        if let Some(tx) = tx {
            if let Err(error) = Self::flush_via_tx(&tx).await {
                shared.read().compaction_commit_state.mark_pending();
                return Err(error.into());
            }
        }
        let (write, lifecycle, prefix, output) = {
            let mut current = shared.write();
            let (lifecycle, output) = prepare(&current)?;
            if current.session_resources.is_none() && current.thread_id.is_none() {
                current.apply_volatile_compaction(&lifecycle);
                current.mark_async_compaction_committed();
                return Ok(output);
            }
            let write = current.begin_compaction(&lifecycle)?;
            (write, lifecycle, current.compact_prefix(), output)
        };
        write.persist(&lifecycle).await?;
        let mut current = shared.write();
        if current.compact_prefix() != prefix || current.has_staged() {
            current.compaction_commit_state.mark_pending();
            return Err(
                anyhow!("history changed during compact commit; reload the session").into(),
            );
        }
        current.finish_compaction(&lifecycle)?;
        current.mark_async_compaction_committed();
        Ok(output)
    }

    fn apply_volatile_compaction(&mut self, lifecycle: &crate::thread::CompactionChange) {
        // Volatile sessions have no other copy of the originals. Keep them
        // excluded in history instead of shrinking the archived payloads.
        let tail = lifecycle.flag_updates.iter().find_map(|(_, flags)| {
            let id = flags.projection.as_ref()?.compact_range.as_ref()?.source?.1;
            self.id_index.get(&id).copied()
        });
        self.apply_compaction_lifecycle_memory(lifecycle);
        if let Some(tail) = tail {
            // Retain the originals *before* their substitute so a rewind
            // through an original can restore the complete prefix.
            self.entries[tail + 1..].rotate_right(1);
        }
        for (index, entry) in self.entries.iter().enumerate().skip(self.ancestor_len) {
            self.id_index.insert(entry.id(), index);
        }
        self.compaction_commit_state.mark_committed();
    }

    fn begin_compaction(
        &self,
        lifecycle: &crate::thread::CompactionChange,
    ) -> anyhow::Result<CompactionWrite> {
        if self.compaction_commit_state.is_uncertain() {
            return Err(anyhow!(
                "compact persistence outcome is unknown; reload the session"
            ));
        }

        let (store, thread_id) = match (&self.session_resources, &self.thread_id) {
            (Some(store), Some(thread_id)) => (store.clone(), thread_id.clone()),
            _ => return Err(anyhow!("compact lifecycle requires persistence")),
        };

        let appended_ids: HashSet<_> = lifecycle
            .appended_messages
            .iter()
            .map(BaseMessage::id)
            .collect();
        for (id, _) in &lifecycle.flag_updates {
            if appended_ids.contains(id) {
                continue;
            }
            if !self.id_index.contains_key(id) {
                return Err(anyhow!(
                    "compact lifecycle flag target id {id:?} not found in transcript"
                ));
            }
            if self.id_index[id] < self.ancestor_len {
                return Err(anyhow!(
                    "compact lifecycle cannot mutate ancestor message {id:?}"
                ));
            }
        }

        // 追加消息的 id 必须与既有历史不冲突：同一 id 已存在或批次内重复都必须在
        // 产生任何副作用之前失败（规则与 adapter 共用，见 store::history）。
        history::ensure_distinct_ids(
            &history::appended_payloads(&lifecycle.appended_messages),
            |id| self.id_index.contains_key(&id),
        )
        .map_err(|error| anyhow!("compact lifecycle rejected: {error}"))?;

        let previous = self.compaction_commit_state.0.load(Ordering::SeqCst);
        self.compaction_commit_state.mark_pending();
        Ok(CompactionWrite {
            store,
            thread_id,
            previous,
            state: self.compaction_commit_state.clone(),
        })
    }

    fn finish_compaction(
        &mut self,
        lifecycle: &crate::thread::CompactionChange,
    ) -> anyhow::Result<()> {
        self.apply_compaction_lifecycle_memory(lifecycle);
        // 收缩夹在「内存标记已应用」与 `mark_committed` 之间：上一行的 store 调用已是
        // 本次 compaction 的 durable commit 点（失败在前直接返回），此刻释放被排除条目
        // 的原文不会让内存领先于磁盘事实；反过来先释放再提交则相反——提交失败时原文
        // 已丢，热态只剩「不确定」，重载也自证不了上一份视图。收缩不改持久化事实，也不
        // 触碰不确定态语义，因此插在这里最紧。
        let memory_before =
            crate::session::memory_probe::observations_enabled().then(|| self.memory_snapshot());
        self.shrink_after_committed_compaction();
        history::restore_compact_order(
            &mut self.entries[self.ancestor_len..],
            &self.flags,
            TranscriptEntry::id,
        )?;
        for (index, entry) in self.entries.iter().enumerate().skip(self.ancestor_len) {
            self.id_index.insert(entry.id(), index);
        }
        if let Some(before) = memory_before {
            crate::session::memory_probe::log_transcript_shrink(
                "full_commit_shrink",
                self.thread_id.as_deref().unwrap_or(""),
                &before,
                &self.memory_snapshot(),
            );
        }
        self.compaction_commit_state.mark_committed();

        Ok(())
    }

    /// 释放被已提交 compact 排除的 own 条目，连同其 id 索引与 flags。
    ///
    /// 只由 [`Self::finish_compaction`] 在 store 确认提交后调用。祖先区
    /// （`entries[..ancestor_len]`）的语义与容量由父会话/冻结继承决定，这里整体不动；
    /// `staged`、持久化句柄与配置字段同样保持原样。System 条目即使带 `excluded` 也保留：
    /// 各类 compact 的 flag 采集都不排除它们，这里不为
    /// 「删除会话身份/协议载体」背书。剩余条目按原顺序重建三个容器，旧容量随之释放。
    pub(super) fn shrink_after_committed_compaction(&mut self) {
        if self.ancestor_len >= self.entries.len() {
            return;
        }
        let mut keep_count = self.ancestor_len;
        let mut released: Vec<MessageId> = Vec::new();
        let entry_items = self.entries.iter().skip(self.ancestor_len);
        for entry in entry_items {
            let excluded = self
                .flags
                .get(&entry.id())
                .is_some_and(|flags| flags.excluded);
            if excluded && !matches!(entry.as_message(), Some(BaseMessage::System { .. })) {
                released.push(entry.id());
            } else {
                keep_count += 1;
            }
        }
        if released.is_empty() {
            return;
        }
        let released: HashSet<MessageId> = released.into_iter().collect();

        let mut entries = Vec::with_capacity(keep_count);
        let mut id_index = HashMap::with_capacity(keep_count);
        for entry in std::mem::take(&mut self.entries) {
            let id = entry.id();
            if released.contains(&id) {
                continue;
            }
            id_index.insert(id, entries.len());
            entries.push(entry);
        }
        self.entries = entries;
        self.id_index = id_index;

        // 只随被释放条目一起丢掉它们的标记；其余标记（truncated / projection 等）
        // 原样保留，收缩不得顺手改写未排除条目的可见性。
        let mut flags = HashMap::with_capacity(self.flags.len().saturating_sub(released.len()));
        for (id, value) in std::mem::take(&mut self.flags) {
            if released.contains(&id) {
                continue;
            }
            flags.insert(id, value);
        }
        self.flags = flags;
    }

    /// 应用已成功持久化的 compaction lifecycle，不发送普通 PersistOp。
    pub(super) fn apply_compaction_lifecycle_memory(
        &mut self,
        lifecycle: &crate::thread::CompactionChange,
    ) {
        history::apply_flag_updates(&mut self.flags, &lifecycle.flag_updates);

        for message in &lifecycle.appended_messages {
            let id = message.id();
            let idx = self.entries.len();
            self.id_index.insert(id, idx);
            self.entries.push(TranscriptEntry::Message(message.clone()));
        }
        self.bump_view_revision();
    }

    // ── 重建 ──────────────────────────────────────────────────────────────────

    /// 用新消息列表替换内部状态（Compact 专用）
    ///
    /// 消费 self，返回新 Transcript。保留 `ancestor_len`、持久化绑定等配置。
    /// `entries` 参数为 `(BaseMessage, MessageFlags)` 对，保留标记。
    #[must_use]
    pub fn rebuild(mut self, entries: Vec<(BaseMessage, MessageFlags)>) -> Self {
        let mut new_entries = Vec::with_capacity(entries.len());
        let mut new_index = HashMap::with_capacity(entries.len());
        let mut new_flags = HashMap::with_capacity(entries.len());

        let paired_items = entries.into_iter().enumerate();
        for (idx, (msg, flags)) in paired_items {
            let id = msg.id();
            new_index.insert(id, idx);
            new_entries.push(TranscriptEntry::Message(msg));
            // 仅存非默认标记
            if flags != MessageFlags::default() {
                new_flags.insert(id, flags);
            }
        }

        Self {
            entries: new_entries,
            id_index: new_index,
            flags: new_flags,
            ancestor_len: self.ancestor_len,
            staged: None,
            persist_tx: self.persist_tx.take(),
            persist_handle: self.persist_handle.take(),
            thread_id: self.thread_id.take(),
            async_compaction_committed: self.async_compaction_committed,
            compaction_commit_state: self.compaction_commit_state.clone(),
            session_resources: self.session_resources.take(),
            budget: self.budget.take(),
            view_instance: self.view_instance,
            // 重建整体替换内容：修订号必须前进（旧视图一律失效）
            view_revision: self.view_revision.wrapping_add(1),
            prefix_generation: self.prefix_generation.wrapping_add(1),
            version_cache: parking_lot::Mutex::new(HashMap::new()),
        }
    }
}
