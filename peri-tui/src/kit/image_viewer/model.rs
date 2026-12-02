//! 查看器共享领域类型：来源身份、版本门、恢复目标与降级状态。
//!
//! 这些类型只表达「查看器看到了什么、属于哪个会话/版本」，不包含几何与线程；
//! 几何在 [`super::geometry`]，请求队列在 [`super::request`]，状态机在
//! [`super::state`]。

use crate::kit::image_view::{ImageSource, UploadId};
use crate::kit::terminal_caps::{GraphicsProtocol, TerminalCaps};

/// 查看器图源身份（拥有所有权，可跨后台线程携带）。
///
/// 与 [`ImageSource`] 的借用形态一一对应；文件路径保留原始写法（`file://`
/// 仍由 `image_view` 解析），查看器不自行 canonicalize。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ViewerSourceId {
    File(String),
    Uploaded(UploadId),
}

impl ViewerSourceId {
    #[must_use]
    pub(crate) fn as_image_source(&self) -> ImageSource<'_> {
        match self {
            Self::File(raw) => ImageSource::File(raw),
            Self::Uploaded(id) => ImageSource::Uploaded(*id),
        }
    }
}

/// 解码请求的版本门。
///
/// 只有四项同时相等才允许把结果写回查看器：会话、查看器代次（打开/关闭/切图/
/// 会话重置递增）、图源身份与来源版本（文件 mtime+len / 上传仓库 epoch）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DecodeStamp {
    pub session: u64,
    pub epoch: u64,
    pub source: ViewerSourceId,
    pub version: u64,
}

/// 编码请求的版本门：解码门 + 画布/变换/后端。
///
/// `transform` 在缩放、平移、画布变化时递增；`cell_px` 与 `protocol` 覆盖字体
/// 尺寸和图形协议变化。任一字段不同，旧帧都不能再绘制或回写失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EncodeStamp {
    pub decode: DecodeStamp,
    pub transform: u64,
    pub cell_px: (u16, u16),
    pub protocol: GraphicsProtocol,
    pub canvas_px: (u32, u32),
}

/// 打开前的跟随模式（关闭时原样交还阶段 3b）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ViewerFollow {
    #[default]
    FollowBottom,
    BrowseHistory,
}

/// 稳定阅读锚点：条目身份 + 条目内视觉行偏移。
///
/// 查看器不解释身份格式；阶段 3b 用现有的 `EntryKey` / `ReadingAnchor` 建立
/// 映射。`entry` 为空表示没有可恢复锚点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadingAnchorKey {
    pub entry: String,
    pub row: usize,
}

/// 关闭查看器后需要恢复的 UI 目标。
///
/// 查看器只保存、不应用：打开时由阶段 3b 捕获，关闭时经
/// [`super::state::ImageViewer::close`] 原样交还。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct RestoreTarget {
    pub follow: ViewerFollow,
    pub anchor: Option<ReadingAnchorKey>,
    /// 打开前键盘焦点所在条目槽位；`None` 表示输入区持有焦点。
    pub focused_entry: Option<usize>,
    /// 打开前输入区是否持有焦点。
    pub input_focus: bool,
}

/// 查看器可见状态（渲染层按此选择文案/降级）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ViewerStatus {
    /// 未打开。
    #[default]
    Idle,
    /// 解码或编码进行中。
    Loading,
    /// 当前帧可绘制。
    Ready,
    /// 读取/解码/编码失败（固定文案，不暴露原因）。
    Failed,
    /// 终端无可用图形协议或缺少单元格尺寸。
    NoProtocol,
    /// 终端过小，放不下外框与画布。
    TooSmall,
}

impl ViewerStatus {
    /// 状态文案 i18n key；`Ready/Idle` 不显示文案。
    #[must_use]
    pub(crate) fn text_key(self) -> Option<&'static str> {
        match self {
            Self::Loading => Some("image-viewer-status-loading"),
            Self::Failed => Some("image-viewer-status-error"),
            Self::NoProtocol => Some("image-viewer-status-no-protocol"),
            Self::TooSmall => Some("image-viewer-status-too-small"),
            Self::Ready | Self::Idle => None,
        }
    }
}

/// 图形后端清理计划：关闭/覆盖/调整大小/切图时告知渲染层如何恢复底层。
///
/// 查看器不直接写终端转义序列；`kit::image_preview` 仍是唯一协议边界。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewerCleanup {
    /// 占位符从 buffer 消失即由图形后端自动清理（Kitty）。
    Automatic,
    /// 协议无法保证自动清理；渲染层必须整片重绘，并展示说明文案。
    Repaint,
    /// 没有绘制过像素层（无协议），无需清理。
    Nothing,
}

impl ViewerCleanup {
    /// 按当前/旧终端能力给出清理计划。
    #[must_use]
    pub(crate) fn for_caps(caps: &TerminalCaps) -> Self {
        match caps.graphics {
            GraphicsProtocol::Kitty => Self::Automatic,
            GraphicsProtocol::Sixel => Self::Repaint,
            GraphicsProtocol::ITerm2 | GraphicsProtocol::None => Self::Nothing,
        }
    }

    /// 无法安全清理时返回给渲染层展示的 i18n key。
    #[must_use]
    pub(crate) fn status_key(self) -> Option<&'static str> {
        match self {
            Self::Repaint => Some("image-viewer-cleanup-repaint"),
            Self::Automatic | Self::Nothing => None,
        }
    }
}

/// [`super::state::ImageViewer::close`] 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewerClose {
    /// 打开前捕获的恢复目标；重复关闭或会话重置后为 `None`。
    pub restore: Option<RestoreTarget>,
    pub cleanup: ViewerCleanup,
}

#[cfg(test)]
#[path = "model_test.rs"]
mod tests;
