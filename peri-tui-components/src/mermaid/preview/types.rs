//! 预览状态机对外暴露的视图类型：内容、提示与失败口径。
//!
//! 拆出 `preview.rs` 以控制状态机文件规模；类型与映射逻辑不依赖状态机内部字段。

use std::sync::Arc;

use crate::mermaid::engine::RenderEngine;
use crate::mermaid::frame::{FailureKind, RenderFailure};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewNotice {
    Unclosed,
    Interrupted(String),
    Failed(String),
    UnknownStatement,
    /// 图型没有可用的字符图布局：只给简短原因，完整源码由详情面板回退。
    Unsupported(String),
    /// 源码或排版结果超过几何预算：只给简短原因，源码由详情面板回退。
    TooLarge {
        bytes: usize,
    },
    /// 内联帧超出消息区行预算：显示前 `shown` 行，`total` 是完整行数。
    Clipped {
        shown: usize,
        total: usize,
    },
    OpenScope {
        label: String,
        statements: usize,
    },
}

/// 终稿失败的直接展示口径：能力边界用 `Unsupported`，其余用 `Failed`。
#[must_use]
pub(crate) fn failure_notice(error: &RenderFailure) -> PreviewNotice {
    if error.kind() == FailureKind::Unsupported {
        PreviewNotice::Unsupported(error.reason().to_string())
    } else {
        PreviewNotice::Failed(error.reason().to_string())
    }
}

#[derive(Debug, Clone)]
pub enum PreviewContent {
    /// 没有可用帧：详情面板回退完整源码，消息区只显示占位或短原因。
    Source,
    Frame {
        lines: Arc<Vec<String>>,
        /// 尚未确认的源码尾部；只有详情面板显示在图下方，消息区不追加。
        tail: String,
        /// 可被共享几何缓存淘汰释放的字节；非缓存帧为 0。transcript 的
        /// `mermaid_bytes` 只统计可回收内存，避免预算被永远无法释放的帧压缩。
        layout_bytes: usize,
        /// 本次排版的请求列宽，也是重排世代。
        layout_width: usize,
        /// 帧的最大显示列宽（CJK 按两列），横向滚动上界。
        frame_width: usize,
        /// 帧内容的实际生产者；limu 回退 mermaid-text 时按 mermaid-text 处理。
        engine: RenderEngine,
        /// 裁剪前的总行数；`None` 表示帧完整。
        clipped: Option<usize>,
    },
}

#[derive(Debug, Clone)]
pub struct PreviewView {
    pub content: PreviewContent,
    pub notice: Option<PreviewNotice>,
}
