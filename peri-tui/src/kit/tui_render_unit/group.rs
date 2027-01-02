use super::fold::{EntryStatus, FoldState, FoldTarget, fold_for_status};

use super::unit::TuiRenderUnit;
use std::ops::ControlFlow;

/// Visit groups in display order, including groups inside compacted entries.
pub(crate) fn visit_subagents<'a, T>(
    items: impl IntoIterator<Item = &'a TuiRenderUnit>,
    visit: &mut impl FnMut(&'a TuiSubAgentGroup) -> ControlFlow<T>,
) -> ControlFlow<T> {
    for item in items {
        match item {
            TuiRenderUnit::TuiSubAgentGroup(group) => {
                visit(group)?;
                visit_subagents(&group.view_models, visit)?;
            }
            TuiRenderUnit::TuiCollapsedGroup(group) => visit_subagents(&group.view_models, visit)?,
            _ => {}
        }
    }
    ControlFlow::Continue(())
}

/// A resumed child has one agent ID and multiple occurrences. Always give the
/// exact occurrence priority, even when an earlier legacy ID happens to match.
pub(crate) fn find_subagent_group_in_view_models<'a>(
    items: &'a im::Vector<TuiRenderUnit>,
    selected_id: &str,
) -> Option<&'a TuiSubAgentGroup> {
    let mut fallback = None;
    let exact = visit_subagents(items, &mut |group| {
        if group.instance_id == selected_id {
            return ControlFlow::Break(group);
        }
        if fallback.is_none() && group.agent_id == selected_id {
            fallback = Some(group);
        }
        ControlFlow::Continue(())
    });
    exact.break_value().or(fallback)
}

/// System notification -- centered banner for model switches, compact, etc.
#[derive(Debug, Clone)]
pub struct TuiSystemNote {
    pub text: String,
    pub level: TuiNoteLevel,
    /// 内容哈希——rebuild 时用于检测是否需重新渲染
    pub content_hash: u64,
    /// 是否作为独立行展示：不折进正文空档过程组（压缩状态/完成提示等本地状态行）。
    pub standalone: bool,
}

tui_impl_partial_eq!(TuiSystemNote: text, level);

/// Severity of a system note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiNoteLevel {
    Info,
    Warning,
    Error,
}

/// Sub-agent message group -- bounded by start/stop events.
///
/// Nested `view_models` render inside a collapsible container.
#[derive(Debug, Clone)]
pub struct TuiSubAgentGroup {
    /// TUI-local occurrence identity; unlike agent_id this changes on resume.
    pub instance_id: String,
    pub agent_id: String,
    pub agent_name: String,
    /// Nested view models produced by the sub-agent.
    pub view_models: im::Vector<TuiRenderUnit>,
    /// Disposable live preview was clipped or released; this is not durable coverage.
    pub preview_omitted: bool,
    /// Whether the group is currently collapsed（详情面板语义；消息区折叠由 fold 驱动）。
    pub collapsed: bool,
    /// Whether the sub-agent is still streaming.
    pub is_running: bool,
    /// 后台异步运行（跨 turn）。运行中显示静态 `running` 标记而不是 loading 动画；
    /// 参与 hash/PartialEq（缓存失效）。
    pub is_background: bool,
    /// Parent 终态唯一事实源——`SubagentStopped.is_error`；nested child tool
    /// error 不提升 block error。参与 hash/PartialEq（终态变化必须刷新缓存）。
    pub is_error: bool,
    /// Genuine parent error 的可见原因（`SubagentStopped.result` 非空时保存）；
    /// 不覆盖 header 的 result 摘要。参与 hash/PartialEq。
    pub error_reason: Option<String>,
    /// 折叠状态——折叠 pass（spec §7 表）与用户覆盖（FOLD_OVERRIDES）驱动。
    pub fold: FoldState,
    /// 用户手动操作过折叠状态——自动策略免疫（spec §7）。
    pub user_modified: bool,
    /// 内容哈希——rebuild 时用于检测是否需重新渲染
    pub content_hash: u64,
}

/// Incremental digest of a published child sequence. Contains only each child's input
/// hash and its rolling result; retaining this cache never keeps a discarded body alive.
#[derive(Debug, Clone, Default)]
pub(crate) struct SubAgentProjection {
    prefix: Vec<(u64, u64)>,
}

impl SubAgentProjection {
    pub(crate) fn reserved_bytes(&self) -> usize {
        self.prefix.capacity() * std::mem::size_of::<(u64, u64)>()
    }

    pub(crate) fn child_hash(
        &mut self,
        previous: Option<&im::Vector<TuiRenderUnit>>,
        items: &im::Vector<TuiRenderUnit>,
    ) -> u64 {
        let stable = match previous {
            // The panel passes the previous publication that produced these checkpoints.
            Some(old) if old.len() == self.prefix.len() => super::common_render_prefix(old, items),
            // Accumulators explicitly discard invalidated projections. Compare their cheap
            // input hashes when there is no prior body to borrow.
            _ => self
                .prefix
                .iter()
                .zip(items)
                .take_while(|((hash, _), vm)| *hash == vm.content_hash())
                .count(),
        };
        self.prefix.truncate(stable);
        let mut hash = self.prefix.last().map_or(0, |(_, hash)| *hash);
        for slot in stable..items.len() {
            let part = items[slot].content_hash();
            hash = super::hash::tui_hash_combine(hash, part);
            self.prefix.push((part, hash));
        }
        if self.prefix.capacity() > self.prefix.len().saturating_mul(2) {
            self.prefix.shrink_to_fit();
        }
        hash
    }
}

impl TuiSubAgentGroup {
    /// 组构造的唯一入口：状态 → running/error/fold 的映射与内容哈希在此一次算清。
    ///
    /// 消息区累计器（`SubAgentAccumulator::view_model`）与详情面板
    /// （`find_live_detail_subagent`）都走这里，避免两处各写一遍字段与
    /// `fold_for_status`/`recompute_hash` 的组合。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        instance_id: String,
        agent_id: String,
        agent_name: String,
        view_models: im::Vector<TuiRenderUnit>,
        preview_omitted: bool,
        status: EntryStatus,
        is_background: bool,
        error_reason: Option<String>,
    ) -> Self {
        let hash = Self::child_hash(&view_models);
        Self::with_child_hash(
            instance_id,
            agent_id,
            agent_name,
            view_models,
            preview_omitted,
            status,
            is_background,
            error_reason,
            hash,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_child_hash(
        instance_id: String,
        agent_id: String,
        agent_name: String,
        view_models: im::Vector<TuiRenderUnit>,
        preview_omitted: bool,
        status: EntryStatus,
        is_background: bool,
        error_reason: Option<String>,
        child_hash: u64,
    ) -> Self {
        let mut group = Self {
            instance_id,
            agent_id,
            agent_name,
            view_models,
            preview_omitted,
            collapsed: false,
            is_running: status == EntryStatus::Running,
            is_background,
            is_error: status == EntryStatus::Error,
            error_reason,
            fold: fold_for_status(FoldTarget::SubAgent, status),
            user_modified: false,
            content_hash: 0,
        };
        group.set_hash(child_hash);
        group
    }
}

impl TuiSubAgentGroup {
    /// \[G1\] 内容哈希公式单点——`SubAgentAccumulator::view_model` 构造与折叠 pass
    /// 共用（含 fold + user_modified：状态变化必须触发分片渲染缓存重建）。
    pub fn recompute_hash(&mut self) {
        self.set_hash(Self::child_hash(&self.view_models));
    }

    fn child_hash(items: &im::Vector<TuiRenderUnit>) -> u64 {
        items.iter().fold(0, |acc, vm| {
            super::hash::tui_hash_combine(acc, vm.content_hash())
        })
    }

    fn set_hash(&mut self, child_hash_total: u64) {
        let mut h = super::hash::tui_hash_combine(0, super::hash::tui_hash_str(&self.instance_id));
        h = super::hash::tui_hash_combine(h, super::hash::tui_hash_str(&self.agent_id));
        h = super::hash::tui_hash_combine(h, super::hash::tui_hash_str(&self.agent_name));
        h = super::hash::tui_hash_combine(h, self.view_models.len() as u64);
        h = super::hash::tui_hash_combine(h, u64::from(self.preview_omitted));
        h = super::hash::tui_hash_combine(h, 0); // collapsed 恒为 false（详情面板保持展开；消息区折叠由 fold 驱动）
        h = super::hash::tui_hash_combine(h, u64::from(self.is_running));
        h = super::hash::tui_hash_combine(h, u64::from(self.is_background));
        h = super::hash::tui_hash_combine(h, u64::from(self.is_error));
        h = super::hash::tui_hash_combine(
            h,
            self.error_reason
                .as_deref()
                .map(super::hash::tui_hash_str)
                .unwrap_or(0),
        );
        h = super::hash::tui_hash_combine(h, super::fold::fold_state_code(self.fold));
        h = super::hash::tui_hash_combine(h, u64::from(self.user_modified));
        h = super::hash::tui_hash_combine(h, child_hash_total);
        self.content_hash = h;
    }
}

tui_impl_partial_eq!(TuiSubAgentGroup: instance_id, agent_id, agent_name, view_models, preview_omitted, collapsed, is_running, is_background, is_error, error_reason, fold, user_modified);

/// 正文空档折叠组——相邻正文段落之间的过程单元（工具 / thinking / 通知等）。
///
/// 快照装配时由 `acp_events/render/publication.rs` 的正文空档分组 pass 生成：
/// 连续非正文单元合成一个组，默认 `Collapsed` 单行；点击/Enter 切换整组折叠，
/// 展开后组内成员保留各自的折叠状态。
#[derive(Debug, Clone)]
pub struct TuiCollapsedGroup {
    /// 稳定组身份——取首个成员的持久/本地身份键（`tool:<id>` / `reasoning:<id>` 等）。
    /// 流式追加只在组尾新增成员，键不变，用户展开选择与渲染缓存键因此保持稳定。
    pub key: String,
    /// 单行摘要（成员类型统计，如 `Read 2 · Thought 1`）。
    pub title: String,
    /// 组内成员数（折叠时隐藏的单元数）。
    pub count: u32,
    /// 组内失败单元数（error 工具 / error 级通知）——组行保留失败信号。
    pub failed_count: u32,
    /// 组内成员（展开时渲染）。
    pub view_models: Vec<TuiRenderUnit>,
    /// 当前折叠态——用户覆盖（FOLD_OVERRIDES）或默认 `Collapsed`。
    pub fold: FoldState,
    /// 是否为当前 turn 的尾部工作组——只由 publication 置位，历史/回放/完成组恒
    /// false；参与 hash/PartialEq，标记翻转必须触发该 slot 的渲染缓存重建。
    pub is_working: bool,
    /// 内容哈希——rebuild 时用于检测是否需重新渲染
    pub content_hash: u64,
}

impl TuiCollapsedGroup {
    /// \[G1\] 内容哈希公式单点——分组 pass 构造与折叠切换共用。
    /// 成员变化（摘要/数量/失败数/成员内容）必须触发按 hash 分片的渲染缓存重建。
    pub fn recompute_hash(&mut self) {
        let mut child_hash_total: u64 = 0;
        for vm in self.view_models.iter() {
            child_hash_total = super::hash::tui_hash_combine(child_hash_total, vm.content_hash());
            // Cached member hit rows carry identities omitted by the standalone
            // bubble and reminder hashes. Tool cards already hash their tool ID.
            let identity = match vm {
                TuiRenderUnit::TuiAssistantBubble(b) if b.reasoning.is_some() => {
                    b.message_id.as_deref().map(super::hash::tui_hash_str)
                }
                TuiRenderUnit::TuiSystemReminder(r) => Some(r.reminder_id),
                _ => None,
            };
            if let Some(id) = identity {
                child_hash_total = super::hash::tui_hash_combine(child_hash_total, id);
            }
        }
        let mut h = super::hash::tui_hash_combine(0, super::hash::tui_hash_str(&self.key));
        h = super::hash::tui_hash_combine(h, super::hash::tui_hash_str(&self.title));
        h = super::hash::tui_hash_combine(h, u64::from(self.count));
        h = super::hash::tui_hash_combine(h, u64::from(self.failed_count));
        h = super::hash::tui_hash_combine(h, self.view_models.len() as u64);
        h = super::hash::tui_hash_combine(h, child_hash_total);
        h = super::hash::tui_hash_combine(h, super::fold::fold_state_code(self.fold));
        h = super::hash::tui_hash_combine(h, u64::from(self.is_working));
        self.content_hash = h;
    }
}

tui_impl_partial_eq!(TuiCollapsedGroup: key, title, count, failed_count, view_models, fold, is_working);

/// Visual separator between iteration rounds.
#[derive(Debug, Clone)]
pub struct TuiDivider {
    /// Optional label rendered next to the line (e.g. "Round 3").
    pub label: Option<String>,
    /// 内容哈希——rebuild 时用于检测是否需重新渲染
    pub content_hash: u64,
}

tui_impl_partial_eq!(TuiDivider: label);

/// §6.9 活动 turn 的 todo 进度摘要——`3/7 tasks · Running tests`。
///
/// 由 `push_view_models` 从 `TODO_ITEMS` 派生（快照后处理，非 segment 缓存），
/// 插在当前 turn 的最终回答之前；turn 结束后随 current_turn 一起消失。
#[derive(Debug, Clone)]
pub struct TuiTodoSummary {
    /// 摘要文本（含完成数/总数与 in-progress 项内容）。
    pub text: String,
    /// 内容哈希——todo 内容变化时触发按 hash 分片的渲染缓存重建。
    pub content_hash: u64,
}

impl TuiTodoSummary {
    /// 从摘要文本构造（hash = f(text)）。
    #[must_use]
    pub fn new(text: String) -> Self {
        let content_hash = super::hash::tui_hash_str(&text);
        Self { text, content_hash }
    }
}

tui_impl_partial_eq!(TuiTodoSummary: text);
