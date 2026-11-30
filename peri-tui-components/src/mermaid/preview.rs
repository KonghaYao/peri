//! 流式预览状态机：可信前缀、最后可信帧、80ms 提交节流与版本校验。
//!
//! 这个模块不碰线程与 UI；全局 store 负责把 [`PreviewEngine::take_due`] 的结果
//! 交给后台任务，完成后用 [`PreviewEngine::complete`] 回传。只有仍然匹配会话、
//! 图实例、前缀版本与布局参数的结果才会发布。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::fence::{MermaidFence, MermaidFenceKey, MermaidMessageIdentity};

use super::engine::{self, RenderEngine};
use super::frame::{FailureKind, RenderFailure, RenderOutput};
use super::layout::{
    GeometryCache, LayoutKey, LayoutKind, MAX_LAYOUT_OUTPUT_BYTES, MAX_LAYOUT_SOURCE_BYTES,
    MAX_PENDING_JOBS, cacheable, geometry_bytes,
};
use super::stream::{DiagramMode, MermaidStream, detect_mode};

mod history;
mod types;

pub use history::{HistoryReplay, rebuild_history};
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

#[derive(Debug, Clone)]
struct FrameState {
    lines: Arc<Vec<String>>,
    /// 请求列宽（重排世代）。
    width: usize,
    /// 帧实际显示宽（CJK 两列），横滚上界。
    frame_width: usize,
    engine: RenderEngine,
    source: Arc<String>,
    bytes: usize,
}

impl FrameState {
    fn with_bytes(
        lines: Arc<Vec<String>>,
        width: usize,
        engine: RenderEngine,
        source: Arc<String>,
        bytes: usize,
    ) -> Self {
        let frame_width = crate::h_viewport::content_width(&lines);
        Self {
            bytes,
            lines,
            width,
            frame_width,
            engine,
            source,
        }
    }
}

#[derive(Debug)]
struct PendingJob {
    due: Instant,
    kind: JobKind,
    mode: DiagramMode,
    engine: RenderEngine,
    source: Arc<String>,
    width: usize,
    version: u64,
    epoch: u64,
}

#[derive(Debug)]
struct RunningJob {
    kind: JobKind,
    engine: RenderEngine,
    version: u64,
    epoch: u64,
}

#[derive(Debug)]
struct FenceState {
    accessed: u64,
    mode: DiagramMode,
    stream: MermaidStream,
    source_seen: String,
    width: usize,
    closed: bool,
    frozen: bool,
    epoch: u64,
    version: u64,
    trusted: String,
    trusted_end: usize,
    drawable: bool,
    paused: Option<String>,
    open_scope: Option<(String, usize)>,
    over_budget: bool,
    frame: Option<FrameState>,
    final_frame: Option<FrameState>,
    pending: Option<PendingJob>,
    running: Option<RunningJob>,
    last_commit: Option<Instant>,
    final_input: Option<(usize, String)>,
    error: Option<String>,
    error_kind: Option<FailureKind>,
    error_input: Option<(usize, String)>,
    /// 与错误分离：limu 预览失败时保留上一帧，但同一输入不重复排队。
    failed_preview: Option<(usize, String)>,
}

impl Default for FenceState {
    fn default() -> Self {
        Self {
            accessed: 0,
            mode: DiagramMode::Unknown,
            stream: MermaidStream::new(),
            source_seen: String::new(),
            width: 0,
            closed: false,
            frozen: false,
            epoch: 0,
            version: 0,
            trusted: String::new(),
            trusted_end: 0,
            drawable: false,
            paused: None,
            open_scope: None,
            over_budget: false,
            frame: None,
            final_frame: None,
            pending: None,
            running: None,
            last_commit: None,
            final_input: None,
            error: None,
            error_kind: None,
            error_input: None,
            failed_preview: None,
        }
    }
}

/// 一次观察前后可展示内容是否变化；用于只让其所属消息失效。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewDigest {
    version: u64,
    trusted_end: usize,
    width: usize,
    error: Option<String>,
    paused: bool,
    open_scope: Option<(String, usize)>,
    has_frame: bool,
    has_final: bool,
    over_budget: bool,
    closed: bool,
    frozen: bool,
}

impl FenceState {
    fn digest(&self) -> ViewDigest {
        ViewDigest {
            version: self.version,
            trusted_end: self.trusted_end,
            width: self.width,
            error: self.error.clone(),
            paused: self.paused.is_some(),
            open_scope: self.open_scope.clone(),
            has_frame: self.frame.is_some(),
            has_final: self.final_frame.is_some(),
            over_budget: self.over_budget,
            closed: self.closed,
            frozen: self.frozen,
        }
    }

    fn reset(&mut self, epoch: u64) {
        let accessed = self.accessed;
        *self = Self {
            accessed,
            epoch,
            ..Self::default()
        };
    }

    fn clear_pending(&mut self) {
        self.pending = None;
    }

    /// 滚动离开会撤销尚未开始的任务；回到视口时源码与列宽都可能没变，
    /// 仍需在缺少对应帧与任务时补排一次，否则预览会一直停留在源码。
    fn needs_preview_job(&self, source: &str, width: usize) -> bool {
        if self.running.is_some() {
            return false;
        }
        if self
            .error_input
            .as_ref()
            .is_some_and(|(error_width, error_source)| {
                *error_width == width && error_source == source
            })
        {
            return false;
        }
        if self
            .failed_preview
            .as_ref()
            .is_some_and(|(failed_width, failed_source)| {
                *failed_width == width && failed_source == source
            })
        {
            return false;
        }
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.width == width && frame.source.as_str() == source)
        {
            return false;
        }
        !self.pending.as_ref().is_some_and(|pending| {
            pending.kind == JobKind::Preview
                && pending.width == width
                && pending.source.as_str() == source
        })
    }

    fn schedule_preview(&mut self, source: &str, width: usize, now: Instant, queue_full: bool) {
        let source = Arc::new(source.to_string());
        if source.len() > MAX_LAYOUT_SOURCE_BYTES {
            self.pending = None;
            return;
        }
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.width == width && frame.source == source)
        {
            self.pending = None;
            return;
        }
        if queue_full {
            self.pending = None;
            return;
        }
        let due = self.last_commit.map_or(now, |last| {
            last.checked_add(COALESCE).unwrap_or(now).max(now)
        });
        self.pending = Some(PendingJob {
            due,
            kind: JobKind::Preview,
            mode: self.mode,
            engine: engine::engine_for(self.mode),
            source,
            width,
            version: self.version,
            epoch: self.epoch,
        });
    }

    fn schedule_final(&mut self, source: &str, width: usize, now: Instant, queue_full: bool) {
        let source = Arc::new(source.to_string());
        if source.len() > MAX_LAYOUT_SOURCE_BYTES {
            self.pending = None;
            return;
        }
        if self
            .final_frame
            .as_ref()
            .is_some_and(|frame| frame.width == width && frame.source.as_str() == source.as_str())
        {
            self.pending = None;
            return;
        }
        if queue_full {
            self.pending = None;
            return;
        }
        self.pending = Some(PendingJob {
            due: now,
            kind: JobKind::Final,
            mode: self.mode,
            engine: engine::engine_for(self.mode),
            source,
            width,
            version: self.version,
            epoch: self.epoch,
        });
    }

    fn clear_stale_error(&mut self, input: &str, width: usize) {
        if self
            .error_input
            .as_ref()
            .is_some_and(|(error_width, error_source)| {
                *error_width == width && error_source == input
            })
        {
            return;
        }
        self.error = None;
        self.error_kind = None;
        self.error_input = None;
    }

    fn set_error(&mut self, kind: FailureKind, reason: String, width: usize, source: &str) {
        self.error = Some(reason);
        self.error_kind = Some(kind);
        self.error_input = Some((width, source.to_string()));
    }

    fn view(&self, source: &str) -> PreviewView {
        self.view_with(source, true)
    }

    /// `include_tail == false`：帧只展示已确认部分。消息区渲染先于观察，
    /// 追加 chunk 或 resize 时复用上一张可信帧，未确认尾部不再内联源码。
    fn view_with(&self, source: &str, include_tail: bool) -> PreviewView {
        let content = if let Some(frame) = &self.final_frame {
            PreviewContent::Frame {
                lines: Arc::clone(&frame.lines),
                tail: String::new(),
                layout_bytes: frame.bytes,
                layout_width: frame.width,
                frame_width: frame.frame_width,
                engine: frame.engine,
            }
        } else if let Some(frame) = &self.frame {
            let tail = if include_tail && self.trusted_end <= source.len() {
                source[self.trusted_end..].to_string()
            } else {
                String::new()
            };
            PreviewContent::Frame {
                lines: Arc::clone(&frame.lines),
                tail,
                layout_bytes: frame.bytes,
                layout_width: frame.width,
                frame_width: frame.frame_width,
                engine: frame.engine,
            }
        } else {
            PreviewContent::Source
        };
        PreviewView {
            content,
            notice: self.notice(source),
        }
    }

    /// 提示口径由 `view` 与 `view_with` 共用，避免两条展示路径给出不同原因。
    fn notice(&self, source: &str) -> Option<PreviewNotice> {
        if let Some(reason) = &self.error {
            return Some(match self.error_kind {
                Some(FailureKind::Unsupported) => PreviewNotice::Unsupported(reason.clone()),
                _ => PreviewNotice::Failed(reason.clone()),
            });
        }
        if self.over_budget {
            Some(PreviewNotice::TooLarge {
                bytes: source.len(),
            })
        } else if self.paused.is_some() {
            Some(PreviewNotice::UnknownStatement)
        } else if self.closed && !self.mode.renders_when_closed() {
            Some(PreviewNotice::Unsupported(
                "diagram type is not drawn inline".to_string(),
            ))
        } else if !self.closed && self.frozen {
            Some(PreviewNotice::Unclosed)
        } else {
            self.open_scope
                .as_ref()
                .map(|(label, statements)| PreviewNotice::OpenScope {
                    label: label.clone(),
                    statements: *statements,
                })
        }
    }

    /// 源码是已观察前缀、且手上还有可用帧：`peek` 可以复用旧帧。
    fn has_reusable_frame(&self, source: &str) -> bool {
        source.starts_with(self.source_seen.as_str())
            && (self.frame.is_some() || self.final_frame.is_some())
    }
}

/// 预览状态机。测试可直接用注入的 `Instant` 驱动它，不依赖线程与真实时间。
#[derive(Debug, Default)]
pub struct PreviewEngine {
    states: HashMap<MermaidFenceKey, FenceState>,
    geometry: GeometryCache,
    message_revisions: HashMap<MermaidMessageIdentity, u64>,
    current_session: Option<String>,
    clock: u64,
    revision: u64,
    layouts: u64,
}

impl PreviewEngine {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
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
        let (lines, bytes) = self.geometry.get_with_bytes(&key)?;
        Some(FrameState::with_bytes(
            lines,
            width,
            engine,
            Arc::clone(source),
            bytes,
        ))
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
                            && frame.engine == key.engine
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

    /// 观察一个围栏的最新正文，返回当前可展示的帧与提示。
    pub fn observe(
        &mut self,
        key: MermaidFenceKey,
        fence: &MermaidFence,
        width: usize,
        frozen: bool,
        now: Instant,
    ) -> PreviewView {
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
            state.error = None;
            state.error_input = None;
            state.version = state.version.wrapping_add(1);
        }
        if state.mode == DiagramMode::Unknown {
            state.mode = detect_mode(source, closed);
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
                    state.schedule_final(source, width, now, queue_full);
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
                    state.schedule_preview(&trusted_input, width, now, queue_full);
                } else if state.drawable && state.needs_preview_job(&trusted_input, width) {
                    // 队列满或任务被撤销时不能留下空档：下一帧仍会重试。
                    state.schedule_preview(&trusted_input, width, now, queue_full);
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
                state.schedule_final(source, width, now, queue_full);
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
            let mode = match self.states.get(key) {
                Some(state) if state.mode != DiagramMode::Unknown => state.mode,
                _ => detect_mode(source, true),
            };
            let engine = engine::engine_for(mode);
            if let Some(frame) = self.geometry_for(
                LayoutKind::Final,
                engine,
                &Arc::new(source.to_string()),
                width,
            ) {
                return PreviewView {
                    content: PreviewContent::Frame {
                        lines: frame.lines,
                        tail: String::new(),
                        layout_bytes: frame.bytes,
                        layout_width: frame.width,
                        frame_width: frame.frame_width,
                        engine: frame.engine,
                    },
                    notice: None,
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
        self.geometry.get(&key).map(RenderOutput::from_lines)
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
            && job.engine == engine::engine_for(state.mode)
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
                let lines = output.into_lines();
                let kind = match job.kind {
                    JobKind::Preview => LayoutKind::Preview,
                    JobKind::Final => LayoutKind::Final,
                };
                let cached = cacheable(kind, job.engine);
                let (inserted, evicted) = if cached {
                    self.geometry.insert(
                        LayoutKey::new(kind, job.engine, Arc::clone(&job.source), job.width),
                        Arc::clone(&lines),
                    )
                } else {
                    (false, Vec::new())
                };
                if inserted || !cached {
                    // 不缓存的后端（limu Preview）每次都是真实排版。
                    self.layouts = self.layouts.wrapping_add(1);
                }
                let frame = FrameState::with_bytes(
                    lines,
                    job.width,
                    job.engine,
                    Arc::clone(&job.source),
                    bytes,
                );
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
                    && matches!(kind, FailureKind::Syntax | FailureKind::Empty)
                {
                    // 流式前缀上的 limu 解析/布局失败：保留上一张成功帧、不闪错误；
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
#[path = "preview_test.rs"]
mod tests;
