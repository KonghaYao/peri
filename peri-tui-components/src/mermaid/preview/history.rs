//! 历史重建：闭合正文复用实时终稿的引擎入口；前半段重建最后可信帧并标记未闭合。
//!
//! 纯搬移自 `preview.rs` 后接入引擎分派，行为与实时预览一致；单独成文件是为了让
//! 预览状态机留在 `STD-SIZE-001` 的可审阅范围内。历史路径没有后台线程，渲染在
//! 调用方线程同步完成。
//!
//! 策略以调用方传入的快照为准（消息区用后台状态机的同一份），这样历史重放与
//! 实时终稿不会因为「谁先读了环境变量」而选出不同后端。未闭合时的提示也与
//! 冻结的实时输入一致：流式图型只在有可确认前缀时给帧 + `Unclosed`，其余图型
//! 只给 `Unclosed` 提示。

use super::{PreviewContent, PreviewNotice, failure_notice};
use crate::mermaid::engine::{EnginePolicy, RenderEngine};
use crate::mermaid::fence::MermaidFence;
#[cfg(test)]
use crate::mermaid::stream::DiagramMode;
use crate::mermaid::stream::MermaidStream;

pub struct HistoryReplay {
    #[cfg(test)]
    pub mode: DiagramMode,
    pub content: PreviewContent,
    pub notice: Option<PreviewNotice>,
}

pub fn rebuild_history(
    policy: EnginePolicy,
    fence: &MermaidFence,
    width: usize,
    interrupted: Option<&str>,
) -> HistoryReplay {
    let source = fence.source.as_str();
    let mode = policy.detect_mode(source, fence.closed());
    let mut replay = HistoryReplay {
        #[cfg(test)]
        mode,
        content: PreviewContent::Source,
        notice: None,
    };
    if !mode.renders_when_closed() {
        if fence.closed() {
            replay.notice = Some(PreviewNotice::Unsupported(
                "diagram type is not drawn inline".to_string(),
            ));
        }
        return replay;
    }
    if fence.closed() {
        match policy.render_final(source, mode, width) {
            Ok(output) => {
                let engine = output.engine();
                let clipped = output.clipped();
                let lines = output.into_lines();
                replay.notice = clipped_notice(clipped, lines.len());
                replay.content = frame_content(lines, String::new(), width, engine, clipped);
            }
            Err(error) => {
                replay.notice = Some(failure_notice(&error));
            }
        }
        return replay;
    }
    if !mode.streams() {
        // 非流式图型（block 等）未闭合：不排队、不画图；冻结时提示尚未闭合。
        replay.notice = Some(match interrupted {
            Some(reason) => PreviewNotice::Interrupted(reason.to_string()),
            None => PreviewNotice::Unclosed,
        });
        return replay;
    }
    let mut stream = MermaidStream::new();
    let update = stream.observe(source, false);
    replay.notice = Some(match interrupted {
        Some(reason) => PreviewNotice::Interrupted(reason.to_string()),
        None => PreviewNotice::Unclosed,
    });
    if update.paused.is_some() {
        replay.notice = Some(PreviewNotice::UnknownStatement);
        return replay;
    }
    if !update.drawable {
        return replay;
    }
    match policy.render_inline(update.trusted, mode, width) {
        Ok(output) => {
            let tail = source[update.trusted_end..].to_string();
            let engine = output.engine();
            let clipped = output.clipped();
            let lines = output.into_lines();
            // 未闭合提示优先于裁剪提示：历史重放需要先说明正文不完整。
            replay.content = frame_content(lines, tail, width, engine, clipped);
        }
        Err(error) => {
            replay.notice = Some(failure_notice(&error));
        }
    }
    replay
}

fn clipped_notice(clipped: Option<usize>, shown: usize) -> Option<PreviewNotice> {
    clipped.map(|total| PreviewNotice::Clipped { shown, total })
}

/// 历史帧同步渲染、没有几何缓存外的引用方：内容就是一次性渲染结果，
/// 但其字节不被 `evict_geometry_to` 持有，按实时口径不计入 transcript 预算。
fn frame_content(
    lines: std::sync::Arc<Vec<String>>,
    tail: String,
    width: usize,
    engine: RenderEngine,
    clipped: Option<usize>,
) -> PreviewContent {
    PreviewContent::Frame {
        frame_width: crate::h_viewport::content_width(&lines),
        layout_bytes: 0,
        layout_width: width,
        engine,
        lines,
        tail,
        clipped,
    }
}
