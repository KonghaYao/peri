//! 单个围栏的实例状态机：帧、待执行/运行中任务、错误与提示。
//!
//! 从 `preview.rs` 拆出以控制文件规模；[`super::PreviewEngine`] 负责会话、全局预算
//! 与任务挑选，这里只维护「一个围栏看到什么、什么时候该排队」的确定性状态。

use std::sync::Arc;
use std::time::Instant;

use super::super::engine::RenderEngine;
use super::super::frame::FailureKind;
use super::super::layout::MAX_LAYOUT_SOURCE_BYTES;
use super::super::stream::{DiagramMode, MermaidStream};
use super::{COALESCE, JobKind, PreviewContent, PreviewNotice, PreviewView};

#[derive(Debug, Clone)]
pub(super) struct FrameState {
    pub(super) lines: Arc<Vec<String>>,
    /// 请求列宽（重排世代）。
    pub(super) width: usize,
    /// 帧实际显示宽（CJK 两列），横滚上界。
    pub(super) frame_width: usize,
    /// 帧内容的实际生产者：limu 回退 mermaid-text 时按 mermaid-text 处理。
    pub(super) engine: RenderEngine,
    /// 请求分派时的引擎，也是几何缓存键的引擎；用于淘汰时精确匹配。
    pub(super) dispatch: RenderEngine,
    /// 该帧的行是否由共享几何缓存持有、可被 `evict_geometry_to` 释放。
    ///
    /// transcript 的 `mermaid_bytes` 只统计可回收的帧：不能释放的帧若也计入，
    /// 预算会永久压缩 VM 行缓存，却无法通过淘汰几何腾出空间。
    pub(super) accounted: bool,
    pub(super) source: Arc<String>,
    pub(super) bytes: usize,
    /// 内联裁剪前的总行数；`None` 表示帧完整。
    pub(super) clipped: Option<usize>,
}

impl FrameState {
    pub(super) fn new(
        lines: Arc<Vec<String>>,
        width: usize,
        engine: RenderEngine,
        dispatch: RenderEngine,
        accounted: bool,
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
            dispatch,
            accounted,
            source,
            clipped: None,
        }
    }

    /// 记录内联裁剪前的总行数；仅 limu 非 flowchart 的内联帧会设置。
    pub(super) fn with_clipped(mut self, clipped: Option<usize>) -> Self {
        self.clipped = clipped;
        self
    }

    /// 计入 transcript 预算的字节；非缓存帧为 0（账实一致）。
    fn accounted_bytes(&self) -> usize {
        if self.accounted { self.bytes } else { 0 }
    }
}

#[derive(Debug)]
pub(super) struct PendingJob {
    pub(super) due: Instant,
    pub(super) kind: JobKind,
    pub(super) mode: DiagramMode,
    pub(super) engine: RenderEngine,
    pub(super) source: Arc<String>,
    pub(super) width: usize,
    pub(super) version: u64,
    pub(super) epoch: u64,
}

#[derive(Debug)]
pub(super) struct RunningJob {
    pub(super) kind: JobKind,
    pub(super) engine: RenderEngine,
    pub(super) version: u64,
    pub(super) epoch: u64,
}

#[derive(Debug)]
pub(super) struct FenceState {
    pub(super) accessed: u64,
    pub(super) mode: DiagramMode,
    pub(super) stream: MermaidStream,
    pub(super) source_seen: String,
    pub(super) width: usize,
    pub(super) closed: bool,
    pub(super) frozen: bool,
    pub(super) epoch: u64,
    pub(super) version: u64,
    pub(super) trusted: String,
    pub(super) trusted_end: usize,
    pub(super) drawable: bool,
    pub(super) paused: Option<String>,
    pub(super) open_scope: Option<(String, usize)>,
    pub(super) over_budget: bool,
    pub(super) frame: Option<FrameState>,
    pub(super) final_frame: Option<FrameState>,
    pub(super) pending: Option<PendingJob>,
    pub(super) running: Option<RunningJob>,
    pub(super) last_commit: Option<Instant>,
    pub(super) final_input: Option<(usize, String)>,
    pub(super) error: Option<String>,
    pub(super) error_kind: Option<FailureKind>,
    pub(super) error_input: Option<(usize, String)>,
    /// 与错误分离：limu 预览失败时保留上一帧，但同一输入不重复排队。
    pub(super) failed_preview: Option<(usize, String)>,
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
pub(super) struct ViewDigest {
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
    pub(super) fn digest(&self) -> ViewDigest {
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

    pub(super) fn reset(&mut self, epoch: u64) {
        let accessed = self.accessed;
        *self = Self {
            accessed,
            epoch,
            ..Self::default()
        };
    }

    pub(super) fn clear_pending(&mut self) {
        self.pending = None;
    }

    /// 滚动离开会撤销尚未开始的任务；回到视口时源码与列宽都可能没变，
    /// 仍需在缺少对应帧与任务时补排一次，否则预览会一直停留在源码。
    pub(super) fn needs_preview_job(&self, source: &str, width: usize) -> bool {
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

    pub(super) fn schedule_preview(
        &mut self,
        engine: RenderEngine,
        source: &str,
        width: usize,
        now: Instant,
        queue_full: bool,
    ) {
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
            engine,
            source,
            width,
            version: self.version,
            epoch: self.epoch,
        });
    }

    pub(super) fn schedule_final(
        &mut self,
        engine: RenderEngine,
        source: &str,
        width: usize,
        now: Instant,
        queue_full: bool,
    ) {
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
            engine,
            source,
            width,
            version: self.version,
            epoch: self.epoch,
        });
    }

    pub(super) fn clear_stale_error(&mut self, input: &str, width: usize) {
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

    pub(super) fn set_error(
        &mut self,
        kind: FailureKind,
        reason: String,
        width: usize,
        source: &str,
    ) {
        self.error = Some(reason);
        self.error_kind = Some(kind);
        self.error_input = Some((width, source.to_string()));
    }

    pub(super) fn view(&self, source: &str) -> PreviewView {
        self.view_with(source, true)
    }

    /// `include_tail == false`：帧只展示已确认部分。消息区渲染先于观察，
    /// 追加 chunk 或 resize 时复用上一张可信帧，未确认尾部不再内联源码。
    pub(super) fn view_with(&self, source: &str, include_tail: bool) -> PreviewView {
        let content = if let Some(frame) = &self.final_frame {
            PreviewContent::Frame {
                lines: Arc::clone(&frame.lines),
                tail: String::new(),
                layout_bytes: frame.accounted_bytes(),
                layout_width: frame.width,
                frame_width: frame.frame_width,
                engine: frame.engine,
                clipped: frame.clipped,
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
                layout_bytes: frame.accounted_bytes(),
                layout_width: frame.width,
                frame_width: frame.frame_width,
                engine: frame.engine,
                clipped: frame.clipped,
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
    pub(super) fn notice(&self, source: &str) -> Option<PreviewNotice> {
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
        } else if let Some(total) = self.clipped_total() {
            let shown = self
                .final_frame
                .as_ref()
                .or(self.frame.as_ref())
                .map_or(0, |frame| frame.lines.len());
            Some(PreviewNotice::Clipped { shown, total })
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
    pub(super) fn has_reusable_frame(&self, source: &str) -> bool {
        source.starts_with(self.source_seen.as_str())
            && (self.frame.is_some() || self.final_frame.is_some())
    }

    /// 当前展示帧的裁剪前总行数；与 `view_with` 的帧优先级一致。
    fn clipped_total(&self) -> Option<usize> {
        self.final_frame
            .as_ref()
            .or(self.frame.as_ref())
            .and_then(|frame| frame.clipped)
    }
}
