//! 历史重建：闭合正文复用实时终稿的引擎入口；前半段重建最后可信帧并标记未闭合。
//!
//! 纯搬移自 `preview.rs` 后接入引擎分派，行为与实时预览一致；单独成文件是为了让
//! 预览状态机留在 `STD-SIZE-001` 的可审阅范围内。历史路径没有后台线程，渲染在
//! 调用方线程同步完成。

use super::{PreviewContent, PreviewNotice, failure_notice};
use crate::mermaid::engine;
use crate::mermaid::fence::MermaidFence;
use crate::mermaid::layout::geometry_bytes;
use crate::mermaid::stream::{DiagramMode, MermaidStream, detect_mode};

pub struct HistoryReplay {
    #[cfg(test)]
    pub mode: DiagramMode,
    pub content: PreviewContent,
    pub notice: Option<PreviewNotice>,
}

pub fn rebuild_history(
    fence: &MermaidFence,
    width: usize,
    interrupted: Option<&str>,
) -> HistoryReplay {
    let source = fence.source.as_str();
    let mode = detect_mode(source, fence.closed());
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
        match engine::render_final(source, mode, width) {
            Ok(output) => {
                let lines = output.into_lines();
                replay.content = frame_content(lines, String::new(), width, mode);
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
    match engine::render_inline(update.trusted, mode, width) {
        Ok(output) => {
            let tail = source[update.trusted_end..].to_string();
            let lines = output.into_lines();
            replay.content = frame_content(lines, tail, width, mode);
        }
        Err(error) => {
            replay.notice = Some(failure_notice(&error));
        }
    }
    replay
}

fn frame_content(
    lines: std::sync::Arc<Vec<String>>,
    tail: String,
    width: usize,
    mode: DiagramMode,
) -> PreviewContent {
    PreviewContent::Frame {
        frame_width: crate::h_viewport::content_width(&lines),
        layout_bytes: geometry_bytes(&lines),
        layout_width: width,
        engine: engine::engine_for(mode),
        lines,
        tail,
    }
}
