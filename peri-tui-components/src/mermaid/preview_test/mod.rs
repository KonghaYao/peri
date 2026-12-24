//! 预览状态机测试：按关注点拆分到子文件，每个文件只覆盖一类行为。

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::mermaid::engine;
use crate::mermaid::fence::{
    FenceClose, FenceKind, MermaidFence, MermaidFenceKey, MermaidMessageIdentity, MermaidMessageRef,
};
use crate::mermaid::frame::{RenderFailure, RenderOutput};
use crate::mermaid::stream::DiagramMode;

pub(crate) use crate::mermaid::layout::{
    GEOMETRY_BUDGET, MAX_LAYOUT_SOURCE_BYTES, MAX_PENDING_JOBS,
};

use super::{
    JobKind, PreviewContent, PreviewEngine, PreviewNotice, PreviewView, RenderJob, failure_notice,
    rebuild_history,
};

mod block;
mod budget;
mod clip;
mod dispatch;
mod failures;
mod final_render;
mod history;
mod peek;
mod scheduling;
mod uncached;

fn fence(body: &str, closed: bool) -> MermaidFence {
    MermaidFence {
        kind: FenceKind::Backtick,
        marker_len: 3,
        language: "mermaid".to_string(),
        info: "mermaid".to_string(),
        open_start: 0,
        body_start: 10,
        body_end: 10 + body.len(),
        end: 10 + body.len() + if closed { 4 } else { 0 },
        close: if closed {
            FenceClose::Closed
        } else {
            FenceClose::Open
        },
        opener_confirmed: true,
        opening_line: "```mermaid".to_string(),
        raw: body.to_string(),
        source: body.to_string(),
    }
}

fn key(name: &str) -> MermaidFenceKey {
    MermaidFenceKey {
        message: MermaidMessageIdentity {
            session_id: "session".to_string(),
            message: MermaidMessageRef::Persistent(name.to_string()),
        },
        open_start: 0,
    }
}

fn frame_text(view: &PreviewView) -> String {
    match &view.content {
        PreviewContent::Frame { lines, .. } => lines.join("\n"),
        PreviewContent::Source => panic!("expected a rendered frame"),
    }
}

fn frame_tail(view: &PreviewView) -> Option<&str> {
    match &view.content {
        PreviewContent::Frame { tail, .. } => Some(tail),
        PreviewContent::Source => None,
    }
}

/// 分别覆盖流式前缀和闭合终稿的渲染入口。
fn render_job(job: &RenderJob) -> Result<RenderOutput, RenderFailure> {
    match job.kind {
        JobKind::Preview => engine::render_inline(job.source.as_str(), job.mode, job.width),
        JobKind::Final => engine::render_final(job.source.as_str(), job.mode, job.width),
    }
}

fn publish(engine: &mut PreviewEngine, now: Instant) -> bool {
    let Some(job) = engine.take_due(now) else {
        return false;
    };
    let result = render_job(&job);
    engine.complete(job, result, now)
}
