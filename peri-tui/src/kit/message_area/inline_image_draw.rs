//! 消息区内联像素图片的绘制（`post_component_draw`）。
//!
//! 渲染 body 只把可见 slot 的图片放置折算成「槽内绝对视觉行」（纯几何，不触
//! IO）；[`InlineImageDrawHook`] 在 Paragraph 之后按当帧区域画像素协议。
//!
//! 滚动/重排每帧重算，图片随其预留行移动。整图与部分可见图共用切片协议：
//! 上方已滚出的编码行由 `InlineImage::render_rows(skip)` 跳过，只绘制落在
//! 视口内的片段；完全滚出视口的图片不产生放置，占位符随 Paragraph 重绘为空
//! 白（Kitty 的 unicode placeholder 消失即自动清理，不维护 id 表）。

use std::sync::Arc;

use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::buffer::Buffer;
use ratatui_kit::ratatui::layout::Rect;
use ratatui_kit::ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use super::selection::SlotIndex;
use super::vm_cache_slot::VmCacheSlot;
use crate::kit::image_preview::InlineImage;
use crate::kit::image_viewer::ViewerSourceId;

/// 一帧内的图片放置（槽内绝对视觉行 + 消息区内的屏幕列）。
pub(super) struct InlineDraw {
    /// slot 内该图片首行的绝对视觉行（`slot_visual_start + visual_start`）。
    pub(super) vis_row: usize,
    /// 相对消息区 x=0 的正文列起点。
    pub(super) x: u16,
    pub(super) cols: u16,
    pub(super) rows: u16,
    /// 已编码的协议句柄；标签行（等待编码/超预算）没有像素帧。
    pub(super) image: Option<Arc<InlineImage>>,
    /// 标签文案：替代像素，仍保留打开动作。
    pub(super) label: Option<String>,
    /// 稳定条目身份：slot + 内容 hash + 条目内图片出现序号。
    pub(super) slot_index: usize,
    pub(super) vm_hash: u64,
    pub(super) image_ordinal: usize,
    /// 图源身份（查看器打开动作）。
    pub(super) source: ViewerSourceId,
}

/// 完成帧实际画出的图片命中区（按下/松手与打开动作共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InlineImageHit {
    /// 实际绘制矩形（纵向已裁切；横向越界时是标签的可见交集）。
    pub(super) rect: Rect,
    pub(super) slot_index: usize,
    pub(super) vm_hash: u64,
    /// 条目内图片出现序号（稳定身份，跨重排不变）。
    pub(super) image_ordinal: usize,
    pub(super) source: ViewerSourceId,
    /// 横向越界：像素未画，标签替代；仍可打开查看器。
    pub(super) label: bool,
}

/// 渲染 body 与绘制 hook 之间的单帧数据（`State` 句柄跨 hook 顺序共享）。
#[derive(Default)]
pub(super) struct InlineFrame {
    placements: Vec<InlineDraw>,
    scroll_y: usize,
    vis_height: u16,
    /// 当帧组件区域（`pre_component_draw` 写入，比渲染 body 读到的上一帧
    /// `area_rect` 新，resize 当帧也不会画到区域外）。
    area: Option<Rect>,
}

/// 收集可见 slot 的内联图片放置；返回项尚未换算成屏幕坐标。
pub(super) fn collect(
    caches: &[VmCacheSlot],
    index: &SlotIndex,
    scroll_y: usize,
    vis_height: u16,
) -> Vec<InlineDraw> {
    let mut out = Vec::new();
    if vis_height == 0 {
        return out;
    }
    let vp_end = scroll_y.saturating_add(usize::from(vis_height));
    for slot in index.visible_slots(scroll_y, vis_height as usize) {
        let Some(cache) = caches.get(slot) else {
            continue;
        };
        let slot_start = index.slot_visual_start(slot).unwrap_or(0);
        for info in &cache.entry.artifacts.image_lines {
            let Some(placement) = info.inline.as_ref() else {
                continue;
            };
            let Some(entry) = cache.wrap_map.get(info.logical_idx) else {
                continue;
            };
            let vis_row = slot_start.saturating_add(entry.visual_start);
            // 与视口有任何交集就保留；绘制阶段按可见行裁切并跳过上方编码行。
            // 完全滚出视口（上方或下方）才丢弃，避免无谓的协议写入。
            if vis_row >= vp_end || vis_row.saturating_add(usize::from(placement.rows)) <= scroll_y
            {
                continue;
            }
            out.push(InlineDraw {
                vis_row,
                x: placement.x_offset,
                cols: placement.cols,
                rows: placement.rows,
                image: placement.image.clone(),
                label: placement.label.clone(),
                slot_index: slot,
                vm_hash: cache.content_hash,
                image_ordinal: info.image_ordinal,
                source: placement.source.clone(),
            });
        }
    }
    out
}

/// 渲染 body 每帧写入本帧放置；`area` 留待 `pre_component_draw` 更新。
pub(super) fn set_frame(
    frame: State<InlineFrame>,
    placements: Vec<InlineDraw>,
    scroll_y: usize,
    vis_height: u16,
) {
    let mut frame = frame.write_no_update();
    frame.placements = placements;
    frame.scroll_y = scroll_y;
    frame.vis_height = vis_height;
}

/// 清空放置（Welcome/空会话，防止 hook 继续画上一会话的图片）。
pub(super) fn clear(frame: State<InlineFrame>) {
    let mut frame = frame.write_no_update();
    frame.placements.clear();
    frame.vis_height = 0;
}

/// 键盘 Tab 选中的内联图片动作（稳定身份，见 [`super::transcript_action::ImageActionKey`]）。
///
/// 只用于绘制焦点标记；真正的动作序列在 `handlers`（Tab 切换、Enter 打开）。
pub(super) use super::transcript_action::ImageActionKey;

/// 当前 Tab 选中的内联图片；与 Mermaid 动作互斥（两者都由同一个动作状态持有）。
pub(super) static INLINE_ACTION_SELECTED: Atom<Option<ImageActionKey>> = Atom::new(|| None);

pub(super) fn select_action(key: Option<ImageActionKey>) {
    INLINE_ACTION_SELECTED.set(key);
}

/// 会话边界/前景切换时清空选中（供 `message_area` 门面转出）。
pub(crate) fn clear_action() {
    select_action(None);
}

/// 绘制一帧内联图片；`clip` 是消息区当帧可见区域（已扣掉底部指示器）。
///
/// 部分可见的图片按可见行裁切：`draw_region` 给出屏幕矩形与需跳过的编码行，
/// 切片协议只写落在 `clip` 内的片段。横向越界时协议无法安全裁切（`SlicedImage`
/// 不支持负 x），改为在可见交集内画可读标签，并保留打开动作的命中区。
#[cfg(test)]
pub(super) fn draw_placements(
    buf: &mut Buffer,
    clip: Rect,
    scroll_y: usize,
    draws: &[InlineDraw],
) -> Vec<InlineImageHit> {
    draw_placements_selected(buf, clip, scroll_y, draws, None)
}

/// 同 [`draw_placements`]，并为键盘选中的图片画出焦点标记。
pub(super) fn draw_placements_selected(
    buf: &mut Buffer,
    clip: Rect,
    scroll_y: usize,
    draws: &[InlineDraw],
    selected: Option<ImageActionKey>,
) -> Vec<InlineImageHit> {
    let mut hits = Vec::new();
    for draw in draws {
        if draw.cols == 0 || draw.rows == 0 {
            continue;
        }
        let Some(region) = crate::kit::image_view::draw::draw_region(
            clip,
            draw.vis_row,
            scroll_y,
            draw.x,
            draw.cols,
            draw.rows,
        ) else {
            continue;
        };
        let focused = selected.is_some_and(|key| {
            key.slot_index == draw.slot_index
                && key.vm_hash == draw.vm_hash
                && key.ordinal == draw.image_ordinal
        });
        // 标签替代像素：自带标签（等待编码/超预算）或运行时横向越界。
        let label = draw.label.is_some() || (draw.image.is_some() && region.horizontal_overflow);
        if let Some(text) = &draw.label {
            draw_status_label(buf, region.rect, text);
        } else if region.horizontal_overflow {
            draw_overflow_label(buf, region.rect);
        } else if let Some(image) = &draw.image {
            image.render_rows(region.rect, usize::from(region.skip_rows), buf);
        } else {
            continue;
        }
        if focused {
            draw_focus_marker(buf, clip, region.rect);
        }
        hits.push(InlineImageHit {
            rect: region.rect,
            slot_index: draw.slot_index,
            vm_hash: draw.vm_hash,
            image_ordinal: draw.image_ordinal,
            source: draw.source.clone(),
            label,
        });
    }
    hits
}

/// 可读状态标签（调用方已按当前语言解析文案）：像素协议不画，避免错宽。
fn draw_status_label(buf: &mut Buffer, rect: Rect, raw: &str) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let text = crate::kit::image_safety::sanitize_for_terminal(raw);
    if text.is_empty() {
        return;
    }
    let text = crate::truncate::truncate_to_width(&text, usize::from(rect.width));
    if text.width() == 0 {
        return;
    }
    let color = peri_theme::atoms::THEME_ATOM
        .state()
        .read()
        .semantic
        .text
        .secondary;
    buf.set_stringn(
        rect.x,
        rect.y,
        &text,
        usize::from(rect.width),
        Style::default().fg(color),
    );
}

/// 键盘焦点标记：图片/标签首行左侧一格（正文列之外，不占用像素格）。
fn draw_focus_marker(buf: &mut Buffer, clip: Rect, rect: Rect) {
    if rect.x <= clip.x || rect.y < clip.top() || rect.y >= clip.bottom() {
        return;
    }
    let color = peri_theme::atoms::THEME_ATOM
        .state()
        .read()
        .semantic
        .text
        .primary;
    buf.set_stringn(
        rect.x.saturating_sub(1),
        rect.y,
        "\u{25b8}",
        1,
        Style::default().fg(color),
    );
}

/// 横向越界时的可读状态标签（像素协议不画，避免被缩放到错误宽度）。
fn draw_overflow_label(buf: &mut Buffer, rect: Rect) {
    draw_status_label(buf, rect, &crate::i18n::tr("image-inline-too-wide"));
}

/// 跨帧持有一帧的放置与视口参数；绘制发生在 Paragraph 之后，避免被文字覆盖。
///
/// 绘制完成后把「实际画出的矩形」写成命中快照：点击 handler 只读完成帧，
/// 滚动/resize/遮挡后的旧按压因矩形或身份变化自然失效。
pub(super) struct InlineImageDrawHook {
    frame: State<InlineFrame>,
    hits: State<Arc<Vec<InlineImageHit>>>,
}

impl InlineImageDrawHook {
    pub(super) fn new(frame: State<InlineFrame>, hits: State<Arc<Vec<InlineImageHit>>>) -> Self {
        Self { frame, hits }
    }
}

impl Hook for InlineImageDrawHook {
    fn pre_component_draw(&mut self, drawer: &mut ComponentDrawer) {
        self.frame.write_no_update().area = Some(drawer.area);
    }

    fn post_component_draw(&mut self, drawer: &mut ComponentDrawer) {
        let frame = self.frame.read();
        let Some(area) = frame.area else {
            *self.hits.write_no_update() = Arc::default();
            return;
        };
        let clip = Rect::new(
            area.x,
            area.y,
            area.width,
            area.height.min(frame.vis_height),
        );
        let selected = *INLINE_ACTION_SELECTED.state().read();
        let hits = draw_placements_selected(
            drawer.buffer_mut(),
            clip,
            frame.scroll_y,
            &frame.placements,
            selected,
        );
        *self.hits.write_no_update() = Arc::new(hits);
    }
}
