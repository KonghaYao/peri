//! 查看器后台解码/编码：每阶段只保留一个执行中任务 + 一个合并后的最新请求。
//!
//! 设计约束（规格 §2）：
//! - 解码与编码各是一个 [`Stage`]：`in-flight` 期间的多次请求只保留最后一次；
//! - 完成事件写入结果队列并唤醒 `RENDER_HEARTBEAT`；UI 在 effect 边界调用
//!   [`crate::kit::image_viewer::state::ImageViewer::poll`] 取回；
//! - 结果携带完整版本戳，是否接受由查看器状态统一判定；本模块不做业务判断，
//!   也不把失败原因映射成用户文案。
//!
//! 线程 panic / spawn 失败按失败结果回写（与 `image_view::cache` 同口径），
//! 不允许后台线程静默占住阶段槽位。
//!
//! 全局队列假设进程内同一时刻只有一个查看器（阶段 3b 只挂载一个本地状态）；
//! `reset` 会清空两阶段，因此不要为多个 surface 复用同一队列。

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use image::DynamicImage;
use parking_lot::Mutex;
use ratatui::layout::Rect;

use crate::kit::atoms::RENDER_HEARTBEAT;
use crate::kit::image_preview::InlineImage;
use crate::kit::image_preview::InlineImageEncoder;
use crate::kit::image_view;
use crate::kit::image_view::sizing::Placement;
use crate::kit::terminal_caps::TerminalCaps;

use super::geometry::SourceWindow;
use super::model::{DecodeStamp, EncodeStamp, ViewerSourceId};

/// 结果队列上限：正常情况下同阶段只有一个 in-flight，队列只为吸收
/// 重置前迟到的完成事件；超出后丢弃最旧结果（值钱的是最新一帧）。
const MAX_OUTCOMES: usize = 8;

/// 查看器请求版本（effect 依赖用）。
static VIEWER_REVISION: AtomicU64 = AtomicU64::new(0);

static QUEUE: Mutex<Option<Queue>> = Mutex::new(None);

/// 解码完成结果。
#[derive(Debug)]
pub(crate) struct DecodeOutcome {
    pub stamp: DecodeStamp,
    pub result: Result<Arc<DynamicImage>, &'static str>,
}

/// 编码完成结果；`rect` 是请求时算好的画布内绘制矩形。
#[derive(Debug)]
pub(crate) struct EncodeOutcome {
    pub stamp: EncodeStamp,
    pub rect: Rect,
    pub result: Result<Arc<InlineImage>, &'static str>,
}

/// 请求版本；阶段 3b 可把它放进 effect 依赖，配合 `RENDER_HEARTBEAT` 唤醒。
#[must_use]
pub(crate) fn revision() -> u64 {
    VIEWER_REVISION.load(Ordering::SeqCst)
}

// ── 单阶段合并槽 ─────────────────────────────────────────────────────────

/// 一次 [`Stage::submit`] 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StageSubmit<J> {
    /// 当前没有 in-flight：调用方应立即启动该任务。
    Start { ticket: u64, job: J },
    /// 已有同版本任务在跑：无需重复启动。
    Ignored,
    /// 已有其他任务在跑：替换待执行槽位（只保留最新请求）。
    Merged,
}

/// 一次 [`Stage::complete`] 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StageCompletion<J> {
    /// ticket 是否仍是当前 in-flight；`false` 表示结果已过期（重置后的迟到完成）。
    pub accepted: bool,
    /// 合并槽里等待的最新任务；调用方在释放锁后启动它。
    pub next: Option<(u64, J)>,
}

/// 一个阶段：`in-flight` + 一个合并后的最新待执行请求。
#[derive(Debug)]
pub(crate) struct Stage<J> {
    inflight: Option<(u64, J)>,
    pending: Option<J>,
    /// 单调递增，重置时不清零——迟到的旧 ticket 不能重新命中。
    next_ticket: u64,
}

impl<J> Default for Stage<J> {
    fn default() -> Self {
        Self {
            inflight: None,
            pending: None,
            next_ticket: 0,
        }
    }
}

impl<J: Clone + PartialEq> Stage<J> {
    /// 提交请求：空闲则启动；同版本在跑则忽略；不同版本则替换待执行槽位。
    pub(crate) fn submit(&mut self, job: J) -> StageSubmit<J> {
        if let Some((_, current)) = &self.inflight {
            if *current == job {
                return StageSubmit::Ignored;
            }
            self.pending = Some(job);
            return StageSubmit::Merged;
        }
        self.start(job)
    }

    fn start(&mut self, job: J) -> StageSubmit<J> {
        self.next_ticket = self.next_ticket.wrapping_add(1);
        let ticket = self.next_ticket;
        self.inflight = Some((ticket, job.clone()));
        StageSubmit::Start { ticket, job }
    }

    /// 完成某 ticket：接受后取出合并槽里的最新任务并立即占位。
    pub(crate) fn complete(&mut self, ticket: u64) -> StageCompletion<J> {
        if self.inflight.as_ref().map(|(current, _)| *current) != Some(ticket) {
            return StageCompletion {
                accepted: false,
                next: None,
            };
        }
        self.inflight = None;
        let next = self.pending.take().map(|job| match self.start(job) {
            StageSubmit::Start { ticket, job } => (ticket, job),
            StageSubmit::Ignored | StageSubmit::Merged => unreachable!("start 恒返回 Start"),
        });
        StageCompletion {
            accepted: true,
            next,
        }
    }

    /// 丢弃 in-flight 与合并槽；ticket 计数保持单调。
    pub(crate) fn clear(&mut self) {
        self.inflight = None;
        self.pending = None;
    }

    #[cfg(test)]
    pub(crate) fn inflight_len(&self) -> usize {
        usize::from(self.inflight.is_some())
    }

    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        usize::from(self.pending.is_some())
    }
}

// ── 任务 ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct DecodeJob {
    stamp: DecodeStamp,
    source: ViewerSourceId,
}

impl PartialEq for DecodeJob {
    fn eq(&self, other: &Self) -> bool {
        self.stamp == other.stamp
    }
}

#[derive(Debug, Clone)]
struct EncodeJob {
    stamp: EncodeStamp,
    image: Arc<DynamicImage>,
    window: SourceWindow,
    rect: Rect,
    caps: TerminalCaps,
}

impl PartialEq for EncodeJob {
    fn eq(&self, other: &Self) -> bool {
        self.stamp == other.stamp
    }
}

// ── 队列 ─────────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
struct Queue {
    decode: Stage<DecodeJob>,
    encode: Stage<EncodeJob>,
    decode_outcomes: VecDeque<DecodeOutcome>,
    encode_outcomes: VecDeque<EncodeOutcome>,
}

fn queue() -> &'static Mutex<Option<Queue>> {
    &QUEUE
}

fn with_queue<T>(f: impl FnOnce(&mut Queue) -> T) -> T {
    let mut guard = queue().lock();
    let queue = guard.get_or_insert_with(Queue::default);
    f(queue)
}

fn push_decode(queue: &mut Queue, outcome: DecodeOutcome) {
    if queue.decode_outcomes.len() >= MAX_OUTCOMES {
        queue.decode_outcomes.pop_front();
    }
    queue.decode_outcomes.push_back(outcome);
}

fn push_encode(queue: &mut Queue, outcome: EncodeOutcome) {
    if queue.encode_outcomes.len() >= MAX_OUTCOMES {
        queue.encode_outcomes.pop_front();
    }
    queue.encode_outcomes.push_back(outcome);
}

fn wake() {
    VIEWER_REVISION.fetch_add(1, Ordering::SeqCst);
    RENDER_HEARTBEAT.set(RENDER_HEARTBEAT.get().wrapping_add(1));
}

// ── 对外请求 ─────────────────────────────────────────────────────────────

/// 请求解码（幂等合并）。重复的同版本请求不会重复起线程。
pub(crate) fn request_decode(stamp: DecodeStamp, source: ViewerSourceId) {
    let job = DecodeJob { stamp, source };
    let start = with_queue(|queue| queue.decode.submit(job));
    if let StageSubmit::Start { ticket, job } = start {
        spawn_decode(ticket, job);
    }
}

/// 请求编码（幂等合并）。`window` 是可见源区域，`rect` 是画布内目标格矩形。
pub(crate) fn request_encode(
    stamp: EncodeStamp,
    image: Arc<DynamicImage>,
    window: SourceWindow,
    rect: Rect,
    caps: TerminalCaps,
) {
    let job = EncodeJob {
        stamp,
        image,
        window,
        rect,
        caps,
    };
    let start = with_queue(|queue| queue.encode.submit(job));
    if let StageSubmit::Start { ticket, job } = start {
        spawn_encode(ticket, job);
    }
}

/// 取走当前所有完成结果；查看器逐个按版本门接受/丢弃。
pub(crate) fn take_outcomes() -> (Vec<DecodeOutcome>, Vec<EncodeOutcome>) {
    with_queue(|queue| {
        (
            queue.decode_outcomes.drain(..).collect(),
            queue.encode_outcomes.drain(..).collect(),
        )
    })
}

/// 关闭/切图/会话重置：丢弃阶段槽与待取结果。
///
/// 在跑线程无法取消，但迟到的完成事件会因 ticket 不再匹配而被忽略。
pub(crate) fn reset() {
    with_queue(|queue| {
        queue.decode.clear();
        queue.encode.clear();
        queue.decode_outcomes.clear();
        queue.encode_outcomes.clear();
    });
}

// ── 线程 ─────────────────────────────────────────────────────────────────

fn spawn_decode(ticket: u64, job: DecodeJob) {
    let stamp = job.stamp.clone();
    let failure_stamp = stamp.clone();
    let spawned = std::thread::Builder::new()
        .name("peri-viewer-decode".to_string())
        .spawn(move || {
            let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                image_view::load_image(job.source.as_image_source())
            }))
            .unwrap_or(Err("panic"));
            finish_decode(ticket, stamp, result);
        });
    if spawned.is_err() {
        finish_decode(ticket, failure_stamp, Err("spawn"));
    }
}

fn finish_decode(ticket: u64, stamp: DecodeStamp, result: Result<DynamicImage, &'static str>) {
    let result = result.map(Arc::new);
    let (accepted, next) = with_queue(|queue| {
        let completion = queue.decode.complete(ticket);
        if !completion.accepted {
            return (false, None);
        }
        push_decode(queue, DecodeOutcome { stamp, result });
        (true, completion.next)
    });
    if let Some((ticket, job)) = next {
        spawn_decode(ticket, job);
    }
    if accepted {
        wake();
    }
}

fn spawn_encode(ticket: u64, job: EncodeJob) {
    let stamp = job.stamp.clone();
    let failure_stamp = stamp.clone();
    let rect = job.rect;
    let spawned = std::thread::Builder::new()
        .name("peri-viewer-encode".to_string())
        .spawn(move || {
            let result =
                std::panic::catch_unwind(AssertUnwindSafe(|| encode(&job))).unwrap_or(Err("panic"));
            finish_encode(ticket, stamp, rect, result);
        });
    if spawned.is_err() {
        finish_encode(ticket, failure_stamp, rect, Err("spawn"));
    }
}

fn finish_encode(
    ticket: u64,
    stamp: EncodeStamp,
    rect: Rect,
    result: Result<InlineImage, &'static str>,
) {
    let result = result.map(Arc::new);
    let (accepted, next) = with_queue(|queue| {
        let completion = queue.encode.complete(ticket);
        if !completion.accepted {
            return (false, None);
        }
        push_encode(
            queue,
            EncodeOutcome {
                stamp,
                rect,
                result,
            },
        );
        (true, completion.next)
    });
    if let Some((ticket, job)) = next {
        spawn_encode(ticket, job);
    }
    if accepted {
        wake();
    }
}

fn encode(job: &EncodeJob) -> Result<InlineImage, &'static str> {
    let window = &job.window;
    if window.source_w == 0
        || window.source_h == 0
        || window.dest_w == 0
        || window.dest_h == 0
        || job.rect.width == 0
        || job.rect.height == 0
    {
        return Err("geometry");
    }
    let cropped = job.image.crop_imm(
        window.source_x,
        window.source_y,
        window.source_w,
        window.source_h,
    );
    let placement = Placement {
        pixels: (window.dest_w, window.dest_h),
        cols: job.rect.width,
        rows: job.rect.height,
        x_offset: 0,
    };
    let cell_px = Some(job.stamp.cell_px).filter(|(w, h)| *w > 0 && *h > 0);
    let encoder = InlineImageEncoder::for_caps(&job.caps, cell_px).ok_or("protocol")?;
    encoder
        .encode_placement(cropped, &placement)
        .ok_or("encode")
}

#[cfg(test)]
#[path = "request_test.rs"]
mod tests;
