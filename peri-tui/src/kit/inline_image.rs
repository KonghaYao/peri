//! 消息区图片的视图模型适配：扫描图片语法 / 上传附件 / 工具图片并发起请求。
//!
//! 图片组件（几何、缓存、编码、上传仓库）在 [`crate::kit::image_view`]；这里只做
//! 「这条消息有哪些图、各自预算多少」的扫描，供消息区 effect 在事件边界调用。
//! 渲染 body 只查 `image_view::lookup`，不经过本模块。

use crate::kit::image_preview;
use crate::kit::image_view::{self, Budget, ImageSource, UploadId};
use crate::kit::message_area::SlotIndex;
use crate::kit::terminal_caps::TerminalCaps;
use crate::kit::tui_render_unit::TuiRenderUnit;
use peri_tui_components::markdown::image_links;
use ratatui_kit::prelude::{Hooks, UseEffect};
use std::{ops::Range, sync::Arc};

/// 单张内联图片的默认行数上限：`min(18, max(1, floor(0.4 × H)))` 的封顶值。
pub(crate) const MAX_ROWS: u16 = 18;

/// 用户气泡与工具卡多图总行数的封顶值：`min(24, max(1, floor(0.6 × H)))`。
pub(crate) const GROUP_MAX_ROWS: u16 = 24;

/// 单个工具卡最多渲染/请求的图片数（一次工具调用返回大量图片时限制编码线程）。
pub(crate) const TOOL_IMAGE_MAX: usize = 4;

/// Bound both the notification queue and the session upload cache before cloning base64.
pub(crate) fn bounded_tool_images<'a, T>(
    input: impl Iterator<Item = (&'a str, &'a str)>,
    mut accept: impl FnMut(&'a str, &'a str) -> T,
) -> (Vec<T>, u32) {
    let mut images = Vec::new();
    let mut omitted = 0u32;
    for (mime, payload) in input {
        if images.len() >= TOOL_IMAGE_MAX
            || payload.is_empty()
            || payload.len() > image_view::cache::MAX_UPLOAD_BASE64_BYTES
        {
            omitted = omitted.saturating_add(1);
        } else {
            images.push(accept(mime, payload));
        }
    }
    (images, omitted)
}

/// Keep only upload identities on tool cards. Binary payloads live in the session's
/// bounded upload cache and are released at the existing session boundary.
pub(crate) fn retain_tool_result_images(
    event: &crate::kit::stream_data::TuiToolEnded,
) -> (Vec<UploadId>, u32) {
    let (images, omitted) = bounded_tool_images(
        event
            .images
            .iter()
            .map(|image| (image.mime_type.as_str(), image.base64.as_str())),
        |mime, payload| {
            let id = UploadId::from_payload(payload, mime);
            image_view::retain_upload(id, Arc::from(payload));
            id
        },
    );
    (images, event.images_omitted.saturating_add(omitted))
}

/// 未经过视口测量的渲染入口（测试、嵌套成员）的
/// 保守消息区高度：取 60 行正好让两个默认上限都封顶（18 / 24）。
pub(crate) const DEFAULT_AREA_HEIGHT: u16 = 60;

/// 单图行预算：`min(18, max(1, floor(0.4 × H)))`。
///
/// `H` 是 `MsgAreaTracker` 报告的消息区分配高度；「新输出」提示条只参与裁剪，
/// 不从这里扣除，避免开关提示条时缩略图跨预算阈值反复变化。
#[must_use]
pub(crate) fn single_image_rows(area_height: u16) -> u16 {
    let proportional = (u32::from(area_height) * 2 / 5) as u16;
    proportional.clamp(1, MAX_ROWS)
}

/// 用户气泡/工具卡多图总行预算：`min(24, max(1, floor(0.6 × H)))`。
#[must_use]
pub(crate) fn group_image_rows(area_height: u16) -> u16 {
    let proportional = (u32::from(area_height) * 3 / 5) as u16;
    proportional.clamp(1, GROUP_MAX_ROWS)
}

/// 单图预算（列宽 + H 派生行数）。
#[must_use]
pub(crate) fn single_budget(cols: u16, area_height: u16) -> Budget {
    Budget::new(cols, single_image_rows(area_height))
}

#[derive(Clone, PartialEq, Eq)]
struct ImageRequestViewport {
    scope: Arc<str>,
    occurrence: u64,
    generation: u64,
    slots: Range<usize>,
    content_cols: u16,
    process_cols: u16,
    area_height: u16,
    caps: TerminalCaps,
}

/// Schedule encodes after layout using the visible rows and the same width/height budget as
/// the renderer. A child viewport owns its own source and must also wake when an encoder
/// completes or releases a deferred job, even after the main turn finishes.
pub(crate) fn register_visible_requests(
    hooks: &mut Hooks,
    viewport: Option<(&SlotIndex, u64, usize, usize)>,
) {
    let request = viewport.and_then(|(index, generation, top, height)| {
        let (items, grid, context) = index.source_context()?;
        let slots = index.visible_slots(top, height);
        if slots.is_empty() {
            return None;
        }
        let key = ImageRequestViewport {
            scope: Arc::clone(&context.env.source_scope),
            occurrence: context.occurrence,
            generation,
            slots,
            content_cols: u16::try_from(grid.content_width()).unwrap_or(u16::MAX),
            process_cols: u16::try_from(grid.process_content_width()).unwrap_or(u16::MAX),
            area_height: context.image_area_height,
            caps: context.env.caps,
        };
        Some((items, key))
    });
    let viewport = request.as_ref().map(|(_, key)| key.clone());
    let cell_px = image_preview::cell_pixel_size();
    hooks.use_effect(
        move || {
            if let Some((items, view)) = request {
                for slot in view.slots {
                    if let Some(vm) = items.get(slot) {
                        request_vm_images(
                            vm,
                            view.content_cols,
                            view.process_cols,
                            view.area_height,
                            &view.caps,
                            cell_px,
                        );
                    }
                }
            }
        },
        (viewport, image_view::revision(), cell_px),
    );
}

/// 扫描一条消息中的图片并发起请求（effect 边界调用，非 render body）。
///
/// - assistant 走完整 markdown 扫描（整行仅图片语法与空白）；
/// - 用户气泡：手输图片行 + 上传附件（摘要查询，载荷在 `image_view` 仓库）；
/// - 工具卡：事件边界登记过的工具图片。
///
/// `area_height` 是 `MsgAreaTracker` 报告的消息区分配高度，用于派生单图/多图
/// 行预算；预算键仍由列宽、行上限、单元格像素、协议与图源版本组成。
pub(crate) fn request_vm_images(
    vm: &TuiRenderUnit,
    content_cols: u16,
    process_cols: u16,
    area_height: u16,
    caps: &TerminalCaps,
    cell_px: Option<(u16, u16)>,
) {
    match vm {
        TuiRenderUnit::TuiAssistantBubble(bubble) => {
            let cols = if bubble.is_brief() {
                process_cols
            } else {
                content_cols
            };
            let budget = single_budget(cols, area_height);
            // 只请求渲染器可能替换的独占行图片（整行仅图片语法与空白）。
            for line in bubble.text.lines() {
                for url in image_line_urls(line) {
                    image_view::request(ImageSource::File(&url), budget, caps, cell_px);
                }
            }
        }
        TuiRenderUnit::TuiUserBubble(bubble) => {
            request_user_images(bubble, content_cols, area_height, caps, cell_px);
        }
        TuiRenderUnit::TuiToolCard(card) => {
            let budget = single_budget(process_cols, area_height);
            for id in card.images.iter().take(TOOL_IMAGE_MAX) {
                request_tool_image_with_budget(*id, budget, caps, cell_px);
            }
        }
        _ => {}
    }
}

fn request_user_images(
    bubble: &crate::kit::tui_render_unit::TuiUserBubble,
    content_cols: u16,
    area_height: u16,
    caps: &crate::kit::terminal_caps::TerminalCaps,
    cell_px: Option<(u16, u16)>,
) {
    let budget = single_budget(content_cols, area_height);
    for line in bubble.text.lines() {
        if let Some(url) = standalone_image_url(line) {
            image_view::request(ImageSource::File(&url), budget, caps, cell_px);
        }
    }
    for attachment in &bubble.attachments {
        image_view::request(
            ImageSource::Uploaded(attachment.upload_id()),
            budget,
            caps,
            cell_px,
        );
    }
}

fn request_tool_image_with_budget(
    id: UploadId,
    budget: Budget,
    caps: &crate::kit::terminal_caps::TerminalCaps,
    cell_px: Option<(u16, u16)>,
) {
    image_view::request(ImageSource::Uploaded(id), budget, caps, cell_px);
}

/// 该 VM 是否可能含图片；仅用于缓存失效门控（可能含代码块内的假阳性）。
#[must_use]
pub(crate) fn vm_may_have_image(vm: &TuiRenderUnit) -> bool {
    match vm {
        TuiRenderUnit::TuiAssistantBubble(bubble) => bubble.text.contains("!["),
        TuiRenderUnit::TuiUserBubble(bubble) => {
            bubble.text.contains("![") || !bubble.attachments.is_empty()
        }
        TuiRenderUnit::TuiToolCard(card) => !card.images.is_empty(),
        _ => false,
    }
}

/// 一次渲染所依赖的图片布局印章：全局编码版本 + H 派生的单图/多图行上限。
///
/// 只有印章变化时才重新核对每张图的真实尺寸/展示状态；图片完成、延迟重试
/// 或窗口高度跨阈值都会让印章前进，而「提示条开关」「无关图片完成」不会改变
/// 本消息已渲染的几何。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImageLayoutStamp {
    pub revision: u64,
    pub single_rows: u16,
    pub group_rows: u16,
}

#[must_use]
pub(crate) fn layout_stamp(area_height: u16) -> ImageLayoutStamp {
    ImageLayoutStamp {
        revision: image_view::revision(),
        single_rows: single_image_rows(area_height),
        group_rows: group_image_rows(area_height),
    }
}

/// 单张图片的展示状态（阅读锚点与重排门控共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ImageLayoutState {
    Pending,
    Failed,
    Ready {
        pixels: (u32, u32),
        cols: u16,
        rows: u16,
        x_offset: u16,
    },
}

/// 一张图片的稳定来源键 + 当前展示状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImageLayoutSignature {
    pub source: String,
    pub state: ImageLayoutState,
}

/// 扫描 VM 的图片并快照当前展示状态；与渲染/请求使用同一行预算与查表口径。
///
/// 该函数只做内存查表（`lookup`/`failed`/`upload_available`），在渲染边界与
/// effect 边界都可调用。返回空表示该消息不会产出内联图片。
#[must_use]
pub(crate) fn vm_image_signature(
    vm: &TuiRenderUnit,
    content_cols: u16,
    process_cols: u16,
    area_height: u16,
) -> Vec<ImageLayoutSignature> {
    let mut out = Vec::new();
    match vm {
        TuiRenderUnit::TuiAssistantBubble(bubble) => {
            let cols = if bubble.is_brief() {
                process_cols
            } else {
                content_cols
            };
            let budget = single_budget(cols, area_height);
            for line in bubble.text.lines() {
                for url in image_line_urls(line) {
                    out.push(file_signature(&url, budget));
                }
            }
        }
        TuiRenderUnit::TuiUserBubble(bubble) => {
            let budget = single_budget(content_cols, area_height);
            for line in bubble.text.lines() {
                if let Some(url) = standalone_image_url(line) {
                    out.push(file_signature(&url, budget));
                }
            }
            for attachment in &bubble.attachments {
                out.push(upload_signature(attachment.upload_id(), budget));
            }
        }
        TuiRenderUnit::TuiToolCard(card) => {
            let budget = single_budget(process_cols, area_height);
            for id in card.images.iter().take(TOOL_IMAGE_MAX) {
                out.push(upload_signature(*id, budget));
            }
        }
        _ => {}
    }
    out
}

fn file_signature(url: &str, budget: Budget) -> ImageLayoutSignature {
    ImageLayoutSignature {
        source: format!("file:{url}"),
        state: state_of(&ImageSource::File(url), budget),
    }
}

fn upload_signature(id: UploadId, budget: Budget) -> ImageLayoutSignature {
    ImageLayoutSignature {
        source: format!("upload:{}:{}", id.digest, id.media.mime()),
        state: state_of(&ImageSource::Uploaded(id), budget),
    }
}

fn state_of(source: &ImageSource<'_>, budget: Budget) -> ImageLayoutState {
    if let Some(placement) = image_view::lookup(source, budget) {
        return ImageLayoutState::Ready {
            pixels: placement.pixels,
            cols: placement.cols,
            rows: placement.rows,
            x_offset: placement.x_offset,
        };
    }
    if image_view::failed(source, budget) {
        return ImageLayoutState::Failed;
    }
    // 上传载荷已被会话边界/淘汰清掉时不会再有完成事件，按失败展示 meta 行。
    if let ImageSource::Uploaded(id) = source
        && !image_view::upload_available(*id)
    {
        return ImageLayoutState::Failed;
    }
    ImageLayoutState::Pending
}

/// 整行仅一张图片语法时返回 url；行内混排、多个语法或空 url 返回 `None`。
#[must_use]
pub(crate) fn standalone_image_url(line: &str) -> Option<String> {
    let mut urls = image_line_urls(line);
    (urls.len() == 1).then(|| urls.remove(0))
}

/// 整行仅图片语法与空白时返回该行所有图片 url；行内混排返回空。
///
/// 行级判定是段落级 standalone 的超集（段落还受其它行文本影响），
/// 用于请求调度时宁可多请求，也不漏掉独占段落的图片。
fn image_line_urls(line: &str) -> Vec<String> {
    if !line.contains("![") {
        return Vec::new();
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let links = image_links(trimmed);
    if links.is_empty() {
        return Vec::new();
    }
    let mut gaps = String::new();
    let mut cursor = 0;
    for link in &links {
        if link.byte_start < cursor || link.byte_end > trimmed.len() {
            return Vec::new();
        }
        gaps.push_str(&trimmed[cursor..link.byte_start]);
        cursor = link.byte_end;
    }
    gaps.push_str(&trimmed[cursor..]);
    if !gaps.trim().is_empty() {
        return Vec::new();
    }
    links
        .into_iter()
        .map(|link| link.url.trim().to_string())
        .filter(|url| !url.is_empty())
        .collect()
}

#[cfg(test)]
#[path = "inline_image_test.rs"]
mod tests;
