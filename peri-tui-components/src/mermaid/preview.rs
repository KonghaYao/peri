//! 流式预览状态机：可信前缀、最后可信帧、80ms 提交节流与版本校验。
//!
//! 这个模块不碰线程与 UI；全局 store 负责把 [`PreviewEngine::take_due`] 的结果
//! 交给后台任务，完成后用 [`PreviewEngine::complete`] 回传。只有仍然匹配会话、
//! 图实例、前缀版本与布局参数的结果才会发布。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::fence::{MermaidFence, MermaidFenceKey, MermaidMessageIdentity};

use super::engine::{self, EnginePolicy, RenderEngine};
use super::frame::{FailureKind, RenderFailure, RenderOutput};
use super::layout::{
    GeometryCache, LayoutKey, LayoutKind, MAX_LAYOUT_OUTPUT_BYTES, MAX_LAYOUT_SOURCE_BYTES,
    MAX_PENDING_JOBS, MAX_UNCACHED_FRAME_BYTES, UNCACHED_FRAME_BUDGET, cacheable, geometry_bytes,
};
use super::stream::DiagramMode;

mod history;
mod state;
mod types;

pub use history::{HistoryReplay, rebuild_history};
use state::{FenceState, FrameState, RunningJob};
pub(crate) use types::failure_notice;
pub use types::{PreviewContent, PreviewNotice, PreviewView};

/// 连续输入时最多每 80ms 提交一次新的可信前缀。
pub const COALESCE: Duration = Duration::from_millis(80);

const MAX_STATES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Preview,
    Final,
}

#[derive(Debug)]
pub struct RenderJob {
    pub key: MermaidFenceKey,
    pub kind: JobKind,
    pub mode: DiagramMode,
    pub engine: RenderEngine,
    pub source: Arc<String>,
    pub width: usize,
    version: u64,
    epoch: u64,
}

/// 预览状态机。测试可直接用注入的 `Instant` 驱动它，不依赖线程与真实时间。
///
/// 构造时对进程策略拍快照（`Copy`）：提交任务、验收结果与图型识别都读同一份，
/// 不受环境变量在运行期变化影响；测试用 [`Self::with_policy`] 注入显式策略。
#[derive(Debug)]
pub struct PreviewEngine {
    policy: EnginePolicy,
    states: HashMap<MermaidFenceKey, FenceState>,
    geometry: GeometryCache,
    message_revisions: HashMap<MermaidMessageIdentity, u64>,
    current_session: Option<String>,
    clock: u64,
    revision: u64,
    layouts: u64,
}

impl Default for PreviewEngine {
    /// 生产默认：启动后第一次调用时读取进程策略。
    fn default() -> Self {
        Self::with_policy(engine::policy())
    }
}

impl PreviewEngine {
    /// 生产入口：启动后第一次调用时读取进程策略。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 显式策略入口：测试与诊断用，隔离宿主环境变量。
    #[must_use]
    pub fn with_policy(policy: EnginePolicy) -> Self {
        Self {
            policy,
            states: HashMap::new(),
            geometry: GeometryCache::default(),
            message_revisions: HashMap::new(),
            current_session: None,
            clock: 0,
            revision: 0,
            layouts: 0,
        }
    }

    /// 本状态机遵守的引擎策略快照。
    #[must_use]
    pub fn policy(&self) -> EnginePolicy {
        self.policy
    }

    #[cfg(test)]
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    #[cfg(test)]
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.states
            .values()
            .filter(|state| state.pending.is_some())
            .count()
    }

    /// 实际排版次数（缓存命中不计）；验收与诊断使用。
    #[must_use]
    pub fn layouts(&self) -> u64 {
        self.layouts
    }

    #[must_use]
    pub fn message_revision(&self, message: &MermaidMessageIdentity) -> u64 {
        self.message_revisions.get(message).copied().unwrap_or(0)
    }

    /// 当前几何缓存保留的字节数；验收与诊断使用。
    #[must_use]
    pub fn retained_geometry_bytes(&self) -> usize {
        self.geometry.retained_bytes()
    }

    /// 全部不可缓存预览帧的合计字节；验收与诊断使用。
    #[must_use]
    pub fn uncached_frame_bytes(&self) -> usize {
        self.states
            .values()
            .filter_map(|state| state.frame.as_ref())
            .filter(|frame| !frame.accounted)
            .map(|frame| frame.bytes)
            .sum()
    }

    fn bump_message(&mut self, key: &MermaidFenceKey) {
        let revision = self
            .message_revisions
            .entry(key.message.clone())
            .or_insert(0);
        *revision = revision.wrapping_add(1);
    }

    /// 进入会话：释放上一会话的实例状态（排队/运行中任务随之失效），几何保留。
    fn enter_session(&mut self, session_id: &str) {
        if self.current_session.as_deref() == Some(session_id) {
            return;
        }
        if let Some(previous) = self.current_session.take() {
            self.states
                .retain(|key, _| key.message.session_id != previous);
            self.message_revisions
                .retain(|message, _| message.session_id != previous);
        }
        self.current_session = Some(session_id.to_string());
    }

    /// 只读几何：缓存命中时无需实例状态（滚动离开再回到原位可直接复用）。
    fn geometry_for(
        &mut self,
        kind: LayoutKind,
        engine: RenderEngine,
        source: &Arc<String>,
        width: usize,
    ) -> Option<FrameState> {
        let key = LayoutKey::new(kind, engine, Arc::clone(source), width);
        let (lines, bytes, clipped) = self.geometry.get_with_bytes(&key)?;
        Some(
            FrameState::new(
                lines,
                width,
                engine,
                engine,
                true,
                Arc::clone(source),
                bytes,
            )
            .with_clipped(clipped),
        )
    }

    /// 淘汰几何到给定预算，并释放仍引用被淘汰条目的实例帧。
    pub fn evict_geometry_to(&mut self, budget: usize) {
        let removed = self.geometry.evict_to(budget);
        self.release_evicted_frames(&removed);
    }

    /// 清掉仍展示这些几何键的实例帧；帧只持有共享行分配，几何已不在缓存里时
    /// 保留它只会让内存越过几何预算。缺帧会在下一次观察时重新排队。
    fn release_evicted_frames(&mut self, removed: &[LayoutKey]) {
        for key in removed {
            for state in self.states.values_mut() {
                let matches = |frame: &Option<FrameState>| {
                    frame.as_ref().is_some_and(|frame| {
                        frame.width == key.width
                            && frame.dispatch == key.engine
                            && frame.source == key.source
                    })
                };
                if key.kind == LayoutKind::Final && matches(&state.final_frame) {
                    state.final_frame = None;
                }
                if key.kind == LayoutKind::Preview && matches(&state.frame) {
                    state.frame = None;
                }
            }
        }
    }

    /// 淘汰不可缓存预览帧到独立预算内；终稿帧与可缓存几何不参与。
    ///
    /// 只看 `accessed` 近似可见性：可见围栏每帧都会 `observe` 刷新 `accessed`，
    /// 离屏围栏只被 `peek`；不可见项自然最旧。运行中的实例跳过（其帧刚装入或
    /// 即将更新），全部在跑时本轮放弃，下次装入再试。帧被清掉后由
    /// `needs_preview_job` 在下次观察时自然重排。
    fn evict_uncached_frames(&mut self) {
        let mut total = self.uncached_frame_bytes();
        while total > UNCACHED_FRAME_BUDGET {
            let victim = self
                .states
                .iter()
                .filter(|(_, state)| state.running.is_none())
                .filter(|(_, state)| state.frame.as_ref().is_some_and(|frame| !frame.accounted))
                .min_by_key(|(_, state)| state.accessed)
                .map(|(key, _)| key.clone());
            let Some(key) = victim else {
                break;
            };
            let Some(state) = self.states.get_mut(&key) else {
                break;
            };
            let Some(frame) = state.frame.take() else {
                break;
            };
            total = total.saturating_sub(frame.bytes);
        }
    }

    /// 观察一个围栏的最新正文，返回当前可展示的帧与提示。
    pub fn observe(
        &mut self,
        key: MermaidFenceKey,
        fence: &MermaidFence,
        width: usize,
        frozen: bool,
        now: Instant,
    ) -> PreviewView {
        let policy = self.policy;
        self.enter_session(&key.message.session_id);
        self.clock = self.clock.wrapping_add(1);
        if self.states.len() >= MAX_STATES && !self.states.contains_key(&key) {
            self.evict_one();
        }
        let queue_full = self
            .states
            .values()
            .filter(|state| state.pending.is_some())
            .count()
            >= MAX_PENDING_JOBS;
        let clock = self.clock;
        let state = self.states.entry(key.clone()).or_default();
        let digest_before = state.digest();
        state.accessed = clock;
        state.frozen = frozen;
        let source = fence.source.as_str();
        state.over_budget = source.len() > MAX_LAYOUT_SOURCE_BYTES;
        if !state.source_seen.is_empty() && !source.starts_with(state.source_seen.as_str()) {
            let epoch = state.epoch.wrapping_add(1);
            state.reset(epoch);
        }
        if state.source_seen.as_str() != source {
            state.source_seen.clear();
            state.source_seen.push_str(source);
        }
        let closed = fence.closed();
        let reopened = state.closed && !closed;
        state.closed = closed;
        if reopened {
            // 暂定闭合被后续 token 延长时，上一张终稿仍是最后可信帧。
            state.frame = state.final_frame.take().or_else(|| state.frame.take());
            state.final_input = None;
            // 与一次性输入同一口径：重开后旧失败不再代表当前前缀。
            state.error = None;
            state.error_kind = None;
            state.error_input = None;
            state.version = state.version.wrapping_add(1);
        }
        if state.mode == DiagramMode::Unknown {
            state.mode = policy.detect_mode(source, closed);
        }
        let width_changed = state.width != width;
        state.width = width;
        if width_changed {
            // 布局参数变化不等 80ms 节流；它是重排，不是新的流式前缀。
            state.last_commit = None;
        }

        if state.mode.streams() {
            if closed {
                state.clear_pending();
                state.paused = None;
                state.open_scope = None;
                state.clear_stale_error(source, width);
                if state.error.is_none() {
                    if state
                        .final_input
                        .as_ref()
                        .is_none_or(|(w, s)| *w != width || s != source)
                    {
                        state.version = state.version.wrapping_add(1);
                        state.final_input = Some((width, source.to_string()));
                    }
                    state.schedule_final(
                        policy.engine_for(state.mode),
                        source,
                        width,
                        now,
                        queue_full,
                    );
                }
            } else {
                let update = state.stream.observe(source, false);
                let trusted = update.trusted.to_string();
                let trusted_end = update.trusted_end;
                let drawable = update.drawable;
                let paused = update.paused.map(str::to_string);
                let open_scope = update
                    .open_scope
                    .map(|scope| (scope.label.to_string(), scope.statements));
                let is_paused = update.paused.is_some();
                let source_changed = trusted != state.trusted;
                let trusted_changed = source_changed || drawable != state.drawable;
                state.trusted = trusted;
                state.trusted_end = trusted_end;
                state.drawable = drawable;
                state.paused = paused;
                state.open_scope = open_scope;
                let trusted_input = state.trusted.clone();
                if source_changed || width_changed {
                    // 输入变了：上一次失败不再代表当前前缀，允许重新尝试。
                    state.failed_preview = None;
                }
                state.clear_stale_error(&trusted_input, width);
                if is_paused {
                    state.clear_pending();
                } else if (trusted_changed || width_changed) && state.drawable {
                    state.version = state.version.wrapping_add(1);
                    state.schedule_preview(
                        policy.engine_for(state.mode),
                        &trusted_input,
                        width,
                        now,
                        queue_full,
                    );
                } else if state.drawable && state.needs_preview_job(&trusted_input, width) {
                    // 队列满或任务被撤销时不能留下空档：下一帧仍会重试。
                    state.schedule_preview(
                        policy.engine_for(state.mode),
                        &trusted_input,
                        width,
                        now,
                        queue_full,
                    );
                }
            }
        } else if state.mode.renders_when_closed() && closed {
            state.clear_pending();
            state.paused = None;
            state.open_scope = None;
            state.clear_stale_error(source, width);
            if state.error.is_none() {
                if state
                    .final_input
                    .as_ref()
                    .is_none_or(|(w, s)| *w != width || s != source)
                {
                    state.version = state.version.wrapping_add(1);
                    state.final_input = Some((width, source.to_string()));
                }
                state.schedule_final(
                    policy.engine_for(state.mode),
                    source,
                    width,
                    now,
                    queue_full,
                );
            }
        } else {
            state.clear_pending();
        }

        let changed = state.digest() != digest_before;
        let view = state.view(source);
        if changed {
            self.bump_message(&key);
        }
        view
    }

    /// 只读当前可展示帧：不创建实例、不排队。
    ///
    /// 精确命中返回与 `observe` 相同的视图（含未确认尾部）；源码追加或列宽
    /// 变化时，只要仍是已观察前缀且手上有帧，就复用旧帧并省略尾部——消息区
    /// 每帧先渲染后观察，这一步避免流式期间闪回整段源码。无帧或源码被替换
    /// 才回退 `Source`。
    pub fn peek(
        &mut self,
        key: &MermaidFenceKey,
        fence: &MermaidFence,
        width: usize,
    ) -> PreviewView {
        self.enter_session(&key.message.session_id);
        let source = fence.source.as_str();
        if let Some(state) = self.states.get(key)
            && state.source_seen == source
            && state.width == width
        {
            return state.view(source);
        }
        if fence.closed() {
            let policy = self.policy;
            let mode = match self.states.get(key) {
                Some(state) if state.mode != DiagramMode::Unknown => state.mode,
                _ => policy.detect_mode(source, true),
            };
            let engine = policy.engine_for(mode);
            if let Some(frame) = self.geometry_for(
                LayoutKind::Final,
                engine,
                &Arc::new(source.to_string()),
                width,
            ) {
                // 缓存命中恢复裁剪元数据与提示：终稿几何只保存前 20 行，
                // 不能把复用帧当成完整图。
                let shown = frame.lines.len();
                let notice = frame
                    .clipped
                    .map(|total| PreviewNotice::Clipped { shown, total });
                return PreviewView {
                    content: PreviewContent::Frame {
                        lines: frame.lines,
                        tail: String::new(),
                        layout_bytes: frame.bytes,
                        layout_width: frame.width,
                        frame_width: frame.frame_width,
                        engine: frame.engine,
                        clipped: frame.clipped,
                    },
                    notice,
                };
            }
        }
        if let Some(state) = self.states.get(key)
            && state.has_reusable_frame(source)
        {
            return state.view_with(source, false);
        }
        PreviewView {
            content: PreviewContent::Source,
            notice: None,
        }
    }

    /// 运行前查几何缓存：相同源码/列宽/后端只排版一次。
    #[must_use]
    pub fn cached_output(&mut self, job: &RenderJob) -> Option<RenderOutput> {
        let kind = match job.kind {
            JobKind::Preview => LayoutKind::Preview,
            JobKind::Final => LayoutKind::Final,
        };
        if !cacheable(kind, job.engine) {
            return None;
        }
        let key = LayoutKey::new(kind, job.engine, Arc::clone(&job.source), job.width);
        self.geometry
            .get_with_bytes(&key)
            .map(|(lines, _, clipped)| match clipped {
                // 终稿几何可能只保存裁剪后的前 20 行；命中时恢复总行数，
                // 否则后续帧会静默显示成完整图。
                Some(total) => RenderOutput::from_clipped_lines(lines, job.engine, total),
                None => RenderOutput::from_lines(lines, job.engine),
            })
    }

    /// 详情全图的几何命中：不建任务、不计入 `layouts`（预览排版次数）。
    #[must_use]
    pub fn cached_full_frame(
        &mut self,
        engine: RenderEngine,
        source: &Arc<String>,
        width: usize,
    ) -> Option<Arc<Vec<String>>> {
        let key = LayoutKey::new(LayoutKind::Full, engine, Arc::clone(source), width);
        self.geometry.get(&key)
    }

    /// 存入详情全图的几何；与聊天终稿共享几何预算，不计入 `layouts`。
    ///
    /// 插入触发的淘汰可能移除聊天终稿帧，按既有规则释放实例引用。
    pub fn store_full_frame(
        &mut self,
        engine: RenderEngine,
        source: Arc<String>,
        width: usize,
        lines: Arc<Vec<String>>,
    ) {
        let key = LayoutKey::new(LayoutKind::Full, engine, source, width);
        // 详情全图从不裁剪；缓存条目只记完整行，`clipped` 恒为 `None`。
        let (_, evicted) = self.geometry.insert(key, lines, None);
        self.release_evicted_frames(&evicted);
    }

    /// 快速滚动后取消未开始的离屏任务；运行中的结果仍由版本校验丢弃。
    pub fn retract_unseen(
        &mut self,
        visible: &std::collections::HashSet<MermaidFenceKey>,
        known: &std::collections::HashSet<MermaidFenceKey>,
    ) {
        for (key, state) in &mut self.states {
            if state.pending.is_some() && known.contains(key) && !visible.contains(key) {
                state.pending = None;
            }
        }
    }

    /// 取走一个到期任务并标记为运行中。运行中的图实例不会再入队。
    pub fn take_due(&mut self, now: Instant) -> Option<RenderJob> {
        let mut chosen: Option<(MermaidFenceKey, Instant)> = None;
        for (key, state) in &self.states {
            if state.running.is_some() {
                continue;
            }
            if let Some(pending) = &state.pending
                && pending.due <= now
                && chosen
                    .as_ref()
                    .is_none_or(|(_, earliest)| pending.due < *earliest)
            {
                chosen = Some((key.clone(), pending.due));
            }
        }
        let (key, _) = chosen?;
        let state = self
            .states
            .get_mut(&key)
            .expect("the selected key belongs to the engine state map");
        let pending = state
            .pending
            .take()
            .expect("the selected state has a pending job");
        state.running = Some(RunningJob {
            kind: pending.kind,
            engine: pending.engine,
            version: pending.version,
            epoch: pending.epoch,
        });
        Some(RenderJob {
            key,
            kind: pending.kind,
            mode: pending.mode,
            engine: pending.engine,
            source: pending.source,
            width: pending.width,
            version: pending.version,
            epoch: pending.epoch,
        })
    }

    /// 距离下一个到期任务还有多久；无任务时返回 `None`。
    #[must_use]
    pub fn wait_duration(&self, now: Instant) -> Option<Duration> {
        self.states
            .values()
            .filter(|state| state.running.is_none())
            .filter_map(|state| state.pending.as_ref())
            .map(|pending| pending.due.saturating_duration_since(now))
            .min()
    }

    /// 回传排版结果。版本、列宽、闭合状态或实例已变化时返回 `false` 并丢弃。
    pub fn complete(
        &mut self,
        job: RenderJob,
        result: Result<RenderOutput, RenderFailure>,
        now: Instant,
    ) -> bool {
        let Some(state) = self.states.get_mut(&job.key) else {
            return false;
        };
        if self.current_session.as_deref() != Some(job.key.message.session_id.as_str()) {
            return false;
        }
        let Some(running) = state.running.as_ref() else {
            return false;
        };
        if running.version != job.version
            || running.epoch != job.epoch
            || running.kind != job.kind
            || running.engine != job.engine
        {
            return false;
        }
        state.running = None;
        let current = state.epoch == job.epoch
            && state.width == job.width
            && state.version == job.version
            && job.engine == self.policy.engine_for(state.mode)
            && match job.kind {
                JobKind::Preview => !state.closed,
                JobKind::Final => state.closed && state.source_seen.as_str() == job.source.as_str(),
            };
        if !current {
            return false;
        }
        match result {
            Ok(output) => {
                let bytes = geometry_bytes(output.lines());
                if bytes > MAX_LAYOUT_OUTPUT_BYTES {
                    let reason = RenderFailure::with_kind(
                        FailureKind::Budget,
                        "rendered diagram exceeds the layout budget",
                    );
                    if job.kind == JobKind::Final {
                        state.frame = None;
                        state.final_frame = None;
                        state.clear_pending();
                    }
                    state.set_error(
                        reason.kind(),
                        reason.reason().to_string(),
                        job.width,
                        job.source.as_str(),
                    );
                    self.revision = self.revision.wrapping_add(1);
                    self.bump_message(&job.key);
                    return true;
                }
                let producer = output.engine();
                let clipped = output.clipped();
                let lines = output.into_lines();
                let kind = match job.kind {
                    JobKind::Preview => LayoutKind::Preview,
                    JobKind::Final => LayoutKind::Final,
                };
                let cached = cacheable(kind, job.engine);
                if !cached && job.kind == JobKind::Preview && bytes > MAX_UNCACHED_FRAME_BYTES {
                    // 不可缓存的预览帧没有几何淘汰路径；单帧过大时丢弃新帧、保留
                    // 上一张成功帧，并记下同一输入避免每帧重复排队。
                    tracing::debug!(
                        target: "mermaid",
                        bytes,
                        limit = MAX_UNCACHED_FRAME_BYTES,
                        "limu preview frame exceeds the uncached frame budget; keeping the last frame"
                    );
                    state.failed_preview = Some((job.width, job.source.to_string()));
                    return false;
                }
                let (inserted, evicted) = if cached {
                    self.geometry.insert(
                        LayoutKey::new(kind, job.engine, Arc::clone(&job.source), job.width),
                        Arc::clone(&lines),
                        clipped,
                    )
                } else {
                    (false, Vec::new())
                };
                if inserted || !cached {
                    // 不缓存的后端（limu Preview）每次都是真实排版。
                    self.layouts = self.layouts.wrapping_add(1);
                }
                let frame = FrameState::new(
                    lines,
                    job.width,
                    producer,
                    job.engine,
                    cached,
                    Arc::clone(&job.source),
                    bytes,
                )
                .with_clipped(clipped);
                match job.kind {
                    JobKind::Preview => {
                        state.frame = Some(frame);
                        state.last_commit = Some(now);
                        if let Some(pending) = &mut state.pending {
                            let earliest = now.checked_add(COALESCE).unwrap_or(now);
                            if pending.due < earliest {
                                pending.due = earliest;
                            }
                        }
                    }
                    JobKind::Final => {
                        state.final_frame = Some(frame);
                        state.pending = None;
                    }
                }
                state.error = None;
                state.error_kind = None;
                state.error_input = None;
                state.failed_preview = None;
                self.release_evicted_frames(&evicted);
                if !cached && job.kind == JobKind::Preview {
                    // 独立池只收不可缓存预览帧；终稿帧仍在几何预算内。
                    self.evict_uncached_frames();
                }
                self.revision = self.revision.wrapping_add(1);
                self.bump_message(&job.key);
                true
            }
            Err(error) => {
                let reason = error.reason().to_string();
                let kind = error.kind();
                if job.kind == JobKind::Final {
                    state.frame = None;
                    state.final_frame = None;
                    state.clear_pending();
                    state.set_error(kind, reason, job.width, job.source.as_str());
                    self.revision = self.revision.wrapping_add(1);
                    self.bump_message(&job.key);
                    return true;
                }
                if job.engine == RenderEngine::Limu
                    && matches!(
                        kind,
                        FailureKind::Syntax | FailureKind::Empty | FailureKind::Budget
                    )
                {
                    // 流式前缀上的 limu 解析/布局/预算失败：保留上一张成功帧、不闪错误；
                    // 同一输入记下来，避免每帧重复排队。
                    tracing::debug!(
                        target: "mermaid",
                        reason = %reason,
                        "limu preview failed; keeping the last frame"
                    );
                    state.failed_preview = Some((job.width, job.source.to_string()));
                    return false;
                }
                state.set_error(kind, reason, job.width, job.source.as_str());
                self.revision = self.revision.wrapping_add(1);
                self.bump_message(&job.key);
                true
            }
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn view(&self, key: &MermaidFenceKey) -> Option<PreviewView> {
        let state = self.states.get(key)?;
        Some(state.view(&state.source_seen))
    }

    fn evict_one(&mut self) {
        let key = self
            .states
            .iter()
            .filter(|(_, state)| state.running.is_none())
            .min_by_key(|(_, state)| state.accessed)
            .map(|(key, _)| key.clone());
        if let Some(key) = key {
            self.states.remove(&key);
        }
    }
}

#[cfg(test)]
#[path = "preview_test/mod.rs"]
mod tests;
