//! 消息区行布局回归：复制按钮、行宽/间距、内联图片与 Mermaid 围栏。
//!
//! 按关注点拆成子文件；共享的构造/断言辅助仍来自父模块 `render::tests`。

use super::{
    Instant, TuiAssistantBubble, TuiRenderUnit, all_text, assistant_bubble_with_text,
    is_blank_separator, line_text, semantic_copy_tests,
};
use crate::kit::entry_render_cache::EntryRenderOptions;
use crate::kit::message_area::grid::GridSpec;
use crate::kit::message_area::grid::ZoneTransition;
use crate::kit::message_area::render;
use unicode_width::UnicodeWidthStr;

mod copy_button;
mod images;
mod line_width;
mod mermaid;
