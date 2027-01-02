//! Thread MQ（持久收件箱）的跨层契约：入队输入、存储事实与操作结果。
//!
//! 这些类型是 `SessionResources` 的 MQ 行为面与业务侧之间唯一的形状：业务方拿不到
//! SQL、表行或事务，存储 adapter 也不解释业务语义。字段与
//! `docs/design/14-thread-mq.md`「队列中的数据」所列字段一一对应——`enqueued_at` 只出现在
//! [`MqEntry`]/[`MqWatermark`]（存储生成），[`MqInput`] 里没有这个位置。
//!
//! 术语：
//!
//! - **移交（hand off）**：MQ 行在同一事务里写入 `messages` 并被删除。移交后 MQ 不再
//!   持有该消息，表里也不留终态或墓碑。
//! - **水位（watermark）**：`(enqueued_at, id)` 二元组。它是唯一的消费顺序键，不引入
//!   `seq` 或放行序号。

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::messages::MessageId;
use crate::session::{
    ExecutionBinding, MessageKind, MessagePolicy, MessageSource, PluginSelection,
};
use crate::session_resources::{SessionResourceResult, SessionResources};
use crate::store::PersistedPayload;
use crate::system_reminder::TrustedSystemReminder;
use crate::thread::ThreadId;

/// 一次入队请求：调用方给内容，存储给入队时间与目标。
///
/// 不接受 `thread_id` 或 `enqueued_at`：目标由已绑定 thread 的调用入口决定，入队时间
/// 由存储端生成；重试复用同一个 [`MessageId`]，不得改写既有行的时间。
#[derive(Debug, Clone)]
pub struct MqInput {
    pub id: MessageId,
    pub kind: MessageKind,
    pub source: MessageSource,
    pub payload: PersistedPayload,
    pub policy: MessagePolicy,
    /// 用户输入的原始编辑器文本；其他来源为 `None`。
    pub original_draft: Option<String>,
    /// 与该 input_id 冻结的插件选择；写入 `payload_json`，重启后可恢复。
    pub plugin_selections: Vec<PluginSelection>,
}

/// `thread_mq` 中一行的事实，不含任何运行期状态。
#[derive(Debug, Clone)]
pub struct MqEntry {
    pub id: MessageId,
    /// 存储端生成的 UTC 时间，固定 `YYYY-MM-DDTHH:MM:SS.ffffffZ`。
    pub enqueued_at: String,
    pub kind: MessageKind,
    pub source: MessageSource,
    pub payload: PersistedPayload,
    pub policy: MessagePolicy,
    pub original_draft: Option<String>,
    /// 用户输入随行持久化的插件选择；其他来源为空。
    pub plugin_selections: Vec<PluginSelection>,
}

impl MqEntry {
    /// 本行的消费顺序键。
    pub fn watermark(&self) -> MqWatermark {
        MqWatermark {
            enqueued_at: self.enqueued_at.clone(),
            id: self.id,
        }
    }

    /// 控制面判定所需的轻量投影：策略与来源可见，正文不复制。
    pub fn header(&self) -> MqHeader {
        MqHeader {
            id: self.id,
            enqueued_at: self.enqueued_at.clone(),
            kind: self.kind,
            source: self.source.clone(),
            policy: self.policy.clone(),
        }
    }
}

/// MQ 控制面事实：不含 `payload`，用于存在性/策略/水位判定。
///
/// 布尔与计数查询不应该为了读策略而解码 64 KiB 正文；adapter 应只投影这些列。
#[derive(Debug, Clone)]
pub struct MqHeader {
    pub id: MessageId,
    pub enqueued_at: String,
    pub kind: MessageKind,
    pub source: MessageSource,
    pub policy: MessagePolicy,
}

impl MqHeader {
    /// 本行的消费顺序键。
    pub fn watermark(&self) -> MqWatermark {
        MqWatermark {
            enqueued_at: self.enqueued_at.clone(),
            id: self.id,
        }
    }
}

/// 与 [`MqFilter`] 相同的投影过滤，只是作用于 header。
///
/// 输入必须已按 `(enqueued_at, id)` 升序；语义与 `mq_query` 的过滤保持一致。
pub fn filter_headers(
    headers: impl IntoIterator<Item = MqHeader>,
    filter: &MqFilter,
) -> Vec<MqHeader> {
    let limit = filter.limit.unwrap_or(usize::MAX);
    let mut selected = Vec::new();
    for header in headers {
        if !filter.includes_input(&header.source, header.id) {
            continue;
        }
        if !filter.sources.is_empty() && !filter.sources.contains(&header.source) {
            continue;
        }
        if !filter.kinds.is_empty() && !filter.kinds.contains(&header.kind) {
            continue;
        }
        if let Some(after) = &filter.after {
            if header.watermark() <= *after {
                continue;
            }
        }
        selected.push(header);
        if selected.len() >= limit {
            break;
        }
    }
    selected
}

/// 消费顺序键：先 `enqueued_at`，时间相同再按消息 ID 稳定排序。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MqWatermark {
    pub enqueued_at: String,
    pub id: MessageId,
}

impl MqWatermark {
    #[must_use]
    pub fn new(enqueued_at: impl Into<String>, id: MessageId) -> Self {
        Self {
            enqueued_at: enqueued_at.into(),
            id,
        }
    }
}

impl PartialOrd for MqWatermark {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MqWatermark {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.enqueued_at.cmp(&other.enqueued_at).then_with(|| {
            // 消息 ID 是 UUID v7：同一时间戳内的字典序即创建顺序。
            self.id.as_uuid().cmp(&other.id.as_uuid())
        })
    }
}

/// 关闭结算要写入历史的一条提醒：稳定消息身份 + 已校验内容。
///
/// 身份由调用方按内容算出（同 ID 同内容幂等），存储只负责在删除 MQ 行的同一提交里
/// 落这一条，不重新解释业务语义。
#[derive(Debug, Clone)]
pub struct RetainedReminder {
    pub id: MessageId,
    pub reminder: TrustedSystemReminder,
}

/// 一次限定查询：只表达投影用途，不暴露任意 SQL。
#[derive(Debug, Clone, Default)]
pub struct MqFilter {
    /// 只要用户待发输入（待发送区投影）。
    pub user_input_only: bool,
    /// 仅限制 UserInput。None 查询全部草稿，空选择只查询其他来源。
    pub selected_user_inputs: Option<Vec<MessageId>>,
    /// 只保留这些来源；为空表示不按来源过滤。
    pub sources: Vec<MessageSource>,
    /// 只保留这些 `MessageKind`；为空表示不按 Kind 过滤。
    ///
    /// SQLite 通过参数筛选，远端在同一候选快照中过滤。
    pub kinds: Vec<MessageKind>,
    /// 严格晚于该水位的行。
    pub after: Option<MqWatermark>,
    /// 上限；按 `(enqueued_at, id)` 升序取前 N 条。
    pub limit: Option<usize>,
}

impl MqFilter {
    pub fn includes_input(&self, source: &MessageSource, id: MessageId) -> bool {
        if *source == MessageSource::UserInput {
            self.selected_user_inputs
                .as_ref()
                .is_none_or(|ids| ids.contains(&id))
        } else {
            !self.user_input_only
        }
    }
}

/// 入队结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MqEnqueueDisposition {
    /// 本次新接纳并已提交。
    Inserted,
    /// 同一 ID 的同一内容已在 MQ：复用原接纳结果（含原 `enqueued_at`）。
    Existing,
    /// 同一 ID 已在本 thread 历史：不再创建 MQ 行或处理轮次。
    AlreadyHandedOff,
}

/// 入队结果。只有 [`Inserted`](MqEnqueueDisposition::Inserted)/[`Existing`](MqEnqueueDisposition::Existing) 的
/// `entry.enqueued_at` 是持久事实；`AlreadyHandedOff` 的 entry 是请求内容的投影
/// （历史表不保存入队时间，MQ 行也已不存在）。
#[derive(Debug, Clone)]
pub struct MqEnqueueOutcome {
    pub disposition: MqEnqueueDisposition,
    pub entry: MqEntry,
}

/// 取消结论：返回被删除的整行（含原稿），不留撤回副本。
///
/// 变体尺寸不齐是刻意的：`Cancelled` 必须携带整行（原稿与策略都在里面），取消是低频操作，
/// 为一个字段更小的枚举把行装箱只会把「整行」这件事藏到第二层。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum MqCancelOutcome {
    Cancelled(MqEntry),
    /// 并发 Receive 已提交：消息在历史里，不能回删历史冒充取消。
    AlreadyHandedOff,
    /// 当前 MQ 与历史都没有这个 ID。
    NotFound,
}

/// Receive 对单行的处置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MqReceiveDisposition {
    /// 写入历史后删除 MQ 行。
    Commit,
    /// 只删除已失效的 MQ 行，不写历史（旧 run 绑定的控制消息）。
    Suppress,
}

/// Receive 选中项：调用方给出它读到的行，存储按 `enqueued_at` 复核新鲜度。
#[derive(Debug, Clone)]
pub struct MqReceiveItem {
    pub entry: MqEntry,
    pub disposition: MqReceiveDisposition,
}

/// Receive 许可的用途：模型执行 or 同 thread 生命周期结算（不获得模型运行资格）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MqReceivePurpose {
    ModelLoop,
    NonModelSettlement,
}

/// 一次原子移交的选择集合。
#[derive(Debug, Clone)]
pub struct MqReceiveSelection {
    pub items: Vec<MqReceiveItem>,
    pub purpose: MqReceivePurpose,
    pub execution: ExecutionBinding,
}

/// 单行的移交结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MqReceiveStatus {
    /// 本次写入历史并删除 MQ 行。
    Committed,
    /// 同 thread 历史已有同 ID 同内容：只删除 MQ 行。
    AlreadyPresent,
    /// 只删除了失效的 MQ 行，未写历史。
    Suppressed,
    /// MQ 行不存在或 `enqueued_at` 不再是选择时的值：什么都没写。
    Missing,
    /// 同 ID 的历史内容不同或属于其他 thread：删除 MQ 行、不写历史。
    Conflict,
}

/// 单行的移交结果；`entry` 是存储读到的行（`Missing` 为 `None`）。
#[derive(Debug, Clone)]
pub struct MqReceiveItemOutcome {
    pub id: MessageId,
    pub status: MqReceiveStatus,
    pub entry: Option<MqEntry>,
}

/// 一次 Receive 的逐项结果，顺序与选择一致。
#[derive(Debug, Clone)]
pub struct MqReceiveOutcome {
    pub items: Vec<MqReceiveItemOutcome>,
}

/// 单条显式发送的结论。
///
/// `Accepted` 只表示已写入本次发送选择——消息仍在 MQ，尚未移交；判定 `HandedOff` /
/// `AlreadyInHistory` 必须由存储按消息 ID 查询历史的持久事实，不能凭内存推断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MqSendStatus {
    /// 已接纳到发送选择，等待中的移交确认超时；消息仍在 MQ。
    Accepted,
    /// 本次发送后确认已移交给历史（MQ 行已删除、历史已有该 ID）。
    HandedOff,
    /// 发送前历史里已有该 ID：不重复接纳，也不制造第二次投递。
    AlreadyInHistory,
    /// 当前 MQ 与历史都没有该 ID。
    NotFound,
    /// 后端无法回答「历史是否已有该 ID」：结论未知，调用方不得当作不存在。
    Unknown,
}

/// 单条发送结果；`entry` 是接纳时读到的 MQ 行投影（`Accepted`/`HandedOff` 才有）。
#[derive(Debug, Clone)]
pub struct MqSendItemOutcome {
    pub id: MessageId,
    pub status: MqSendStatus,
    pub entry: Option<MqEntry>,
}

/// 一次显式发送的逐项结论。
///
/// 发送不写历史、不生成本地回执（`docs/design/14-thread-mq.md`「显式发送」）；移交只能由 Receive
/// 完成，因此「已移交」必须有存储事实支撑，超时只报告 `Accepted`。
#[derive(Debug, Clone, Default)]
pub struct MqSendOutcome {
    pub items: Vec<MqSendItemOutcome>,
}

impl MqSendOutcome {
    pub fn status_of(&self, id: &MessageId) -> Option<MqSendStatus> {
        self.items
            .iter()
            .find(|item| item.id == *id)
            .map(|item| item.status)
    }

    /// 已进入发送选择的消息行（`Accepted` / `HandedOff`）。
    pub fn accepted(&self) -> Vec<&MqEntry> {
        self.items
            .iter()
            .filter_map(|item| {
                matches!(
                    item.status,
                    MqSendStatus::Accepted | MqSendStatus::HandedOff
                )
                .then_some(item.entry.as_ref())
                .flatten()
            })
            .collect()
    }

    /// 存储已确定「不在待发区」的 ID（已在历史或不存在）。
    ///
    /// 只包含确定的否定事实；`Unknown` 表示无法确认，不属于 missing。
    pub fn missing(&self) -> Vec<MessageId> {
        self.items
            .iter()
            .filter(|item| {
                matches!(
                    item.status,
                    MqSendStatus::AlreadyInHistory | MqSendStatus::NotFound
                )
            })
            .map(|item| item.id)
            .collect()
    }

    /// 无法确认是否已移交的 ID（仅 `Unknown`）：调用方不得当作不存在。
    pub fn unconfirmed(&self) -> Vec<MessageId> {
        self.items
            .iter()
            .filter(|item| item.status == MqSendStatus::Unknown)
            .map(|item| item.id)
            .collect()
    }
}

// ─── ThreadMqStore ───────────────────────────────────────────────────────────

/// 测试用的提交门：(进入通知, 放行信号)。
#[cfg(any(test, feature = "test-support"))]
pub type ReceiveGate = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

/// 持久 MQ 的事实操作面：业务门面的**唯一**事实来源。
///
/// 实现必须满足 `SessionResources` 的 MQ 语义（`docs/design/14-thread-mq.md`「存储提交边界」）：
/// 入队判定顺序「历史 → MQ → 条件插入」，Receive 是原子移交，取消物理删除行。
/// 门面只在内存里保留唤醒信号与运行期发送选择，不复制任何行。
#[async_trait]
pub trait ThreadMqStore: Send + Sync {
    async fn mq_enqueue(
        &self,
        thread_id: &ThreadId,
        input: MqInput,
    ) -> SessionResourceResult<MqEnqueueOutcome>;

    async fn mq_query(
        &self,
        thread_id: &ThreadId,
        filter: MqFilter,
    ) -> SessionResourceResult<Vec<MqEntry>>;

    /// 只读控制面投影：与 [`Self::mq_query`] 同过滤语义，但不要求 adapter 解码正文。
    ///
    /// 默认实现退回完整查询；具备列投影能力的 adapter 必须覆盖。
    async fn mq_headers(
        &self,
        thread_id: &ThreadId,
        filter: MqFilter,
    ) -> SessionResourceResult<Vec<MqHeader>> {
        Ok(self
            .mq_query(thread_id, filter)
            .await?
            .into_iter()
            .map(|entry| entry.header())
            .collect())
    }

    /// 本 thread 的 MQ 行数；默认退回完整查询。
    async fn mq_count(&self, thread_id: &ThreadId) -> SessionResourceResult<usize> {
        Ok(self.mq_query(thread_id, MqFilter::default()).await?.len())
    }

    /// 本 thread 是否至少有一条 MQ 行；默认退回完整查询。
    async fn mq_exists(&self, thread_id: &ThreadId) -> SessionResourceResult<bool> {
        Ok(!self
            .mq_query(thread_id, MqFilter::default())
            .await?
            .is_empty())
    }

    /// 本 thread 的最大 `(enqueued_at, id)`；默认退回完整查询。
    async fn mq_watermark(
        &self,
        thread_id: &ThreadId,
    ) -> SessionResourceResult<Option<MqWatermark>> {
        Ok(self
            .mq_query(thread_id, MqFilter::default())
            .await?
            .last()
            .map(MqEntry::watermark))
    }

    async fn mq_cancel(
        &self,
        thread_id: &ThreadId,
        id: MessageId,
    ) -> SessionResourceResult<MqCancelOutcome>;

    async fn mq_receive(
        &self,
        thread_id: &ThreadId,
        selection: MqReceiveSelection,
    ) -> SessionResourceResult<MqReceiveOutcome>;

    async fn mq_clear(&self, thread_id: &ThreadId) -> SessionResourceResult<()>;

    /// 该 ID 是否已作为本 thread 的历史消息持久存在。
    ///
    /// 只读、按稳定 ID 查询；`false` 是有界查询给出的否定事实，不是「没读到」。
    async fn mq_history_contains(
        &self,
        thread_id: &ThreadId,
        id: MessageId,
    ) -> SessionResourceResult<bool>;

    /// 入队是否无需 I/O：为 true 时调用方可以在同步能力面里等到提交结果。
    fn supports_immediate_enqueue(&self) -> bool {
        false
    }

    /// 仅测试：让下一次原子提交在写入前暂停；默认实现忽略门控。
    #[cfg(feature = "test-support")]
    fn install_receive_gate(&self, _gate: ReceiveGate) {}

    /// 仅测试：暂停下一次 enqueue 提交，供“撤回与入队交错”竞态测试使用。
    #[cfg(any(test, feature = "test-support"))]
    fn install_enqueue_gate(&self, _gate: ReceiveGate) {}

    /// 仅测试：让下一次 MQ 查询在读取前暂停；默认实现忽略门控。
    #[cfg(feature = "test-support")]
    fn install_query_gate(&self, _gate: ReceiveGate) {}
}

/// [`ThreadMqStore`] 的 `SessionResources` 转发实现：生产路径的唯一适配器。
#[derive(Clone)]
pub struct SessionResourcesMqStore {
    resources: Arc<dyn SessionResources>,
}

impl SessionResourcesMqStore {
    #[must_use]
    pub fn new(resources: Arc<dyn SessionResources>) -> Self {
        Self { resources }
    }
}

impl std::fmt::Debug for SessionResourcesMqStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionResourcesMqStore").finish()
    }
}

#[async_trait]
impl ThreadMqStore for SessionResourcesMqStore {
    async fn mq_enqueue(
        &self,
        thread_id: &ThreadId,
        input: MqInput,
    ) -> SessionResourceResult<MqEnqueueOutcome> {
        self.resources.mq_enqueue(thread_id, input).await
    }

    async fn mq_query(
        &self,
        thread_id: &ThreadId,
        filter: MqFilter,
    ) -> SessionResourceResult<Vec<MqEntry>> {
        self.resources.mq_query(thread_id, filter).await
    }

    async fn mq_headers(
        &self,
        thread_id: &ThreadId,
        filter: MqFilter,
    ) -> SessionResourceResult<Vec<MqHeader>> {
        self.resources.mq_headers(thread_id, filter).await
    }

    async fn mq_count(&self, thread_id: &ThreadId) -> SessionResourceResult<usize> {
        self.resources.mq_count(thread_id).await
    }

    async fn mq_exists(&self, thread_id: &ThreadId) -> SessionResourceResult<bool> {
        self.resources.mq_exists(thread_id).await
    }

    async fn mq_watermark(
        &self,
        thread_id: &ThreadId,
    ) -> SessionResourceResult<Option<MqWatermark>> {
        self.resources.mq_watermark(thread_id).await
    }

    async fn mq_cancel(
        &self,
        thread_id: &ThreadId,
        id: MessageId,
    ) -> SessionResourceResult<MqCancelOutcome> {
        self.resources.mq_cancel(thread_id, id).await
    }

    async fn mq_receive(
        &self,
        thread_id: &ThreadId,
        selection: MqReceiveSelection,
    ) -> SessionResourceResult<MqReceiveOutcome> {
        self.resources.mq_receive(thread_id, selection).await
    }

    async fn mq_clear(&self, thread_id: &ThreadId) -> SessionResourceResult<()> {
        self.resources.mq_clear(thread_id).await
    }

    async fn mq_history_contains(
        &self,
        thread_id: &ThreadId,
        id: MessageId,
    ) -> SessionResourceResult<bool> {
        self.resources.mq_history_contains(thread_id, id).await
    }

    #[cfg(feature = "test-support")]
    fn install_receive_gate(&self, gate: ReceiveGate) {
        self.resources.install_receive_gate(gate);
    }

    #[cfg(feature = "test-support")]
    fn install_query_gate(&self, gate: ReceiveGate) {
        self.resources.install_query_gate(gate);
    }
}
