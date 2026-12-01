//! 把预览状态转成消息区行；消息区不内联源码，源码只在详情面板可见。

use std::time::Instant;

use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::h_viewport::HorizontalViewport;
use peri_tui_components::mermaid::engine::RenderEngine;
use peri_tui_components::scrollbar::{HorizontalBar, horizontal_scrollbar_line};
use peri_tui_components::text::slice_by_width;
use ratatui_kit::ratatui::style::{Color, Modifier, Style};
use ratatui_kit::ratatui::text::{Line, Span};

use crate::i18n;
use crate::kit::markdown::{MermaidFence, MermaidFenceKey, MermaidMessageRef, MermaidSegment};
use crate::kit::tui_render_unit::TuiRenderUnit;

use super::hscroll::{self, OffsetPolicy};
use super::preview::{PreviewContent, PreviewNotice, rebuild_history};
use super::store;

/// 帧的横向视口元数据：绘制滚动条与命中换算共用同一组数字。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MermaidHView {
    pub(crate) viewport: usize,
    pub(crate) max_offset: usize,
    /// 帧行数（含滚动条行），用于确定可横向滚动的屏幕行范围。
    pub(crate) rows: usize,
    /// 滚动条行相对围栏首行的逻辑偏移；`None` 表示视口太窄放不下条。
    pub(crate) bar_line: Option<usize>,
    pub(crate) bar: Option<HorizontalBar>,
    /// 本次排版的请求列宽（重排世代），resize 命中按它识别。
    pub(crate) layout_width: usize,
    /// 重排后偏移策略，由帧的引擎决定。
    pub(crate) offset_policy: OffsetPolicy,
}

fn offset_policy(engine: RenderEngine) -> OffsetPolicy {
    match engine {
        RenderEngine::MermaidText => OffsetPolicy::Keep,
        RenderEngine::Limu => OffsetPolicy::ResetOnReflow,
    }
}

/// 围栏所在的展示面：消息区（chat）不内联源码，详情面板保留源码回退与尾部。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MermaidSurface {
    Chat,
    Detail,
}

/// 一处围栏的渲染结果：行 + 横向视口。
pub(crate) struct FenceRender {
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) h_view: Option<MermaidHView>,
}

/// 一处围栏在消息行里的位置与调度信息。
#[derive(Debug, Clone)]
pub(crate) struct FenceSpan {
    pub(crate) key: MermaidFenceKey,
    pub(crate) fence: std::sync::Arc<MermaidFence>,
    pub(crate) width: usize,
    pub(crate) frozen: bool,
    /// 消息内逻辑行范围（wrap 前，end 为开区间）。
    pub(crate) logical: std::ops::Range<usize>,
    pub(crate) layout_bytes: usize,
    /// 正文前缀宽度（围栏首列在消息行内的偏移），横向条命中用。
    pub(crate) prefix: usize,
    pub(crate) h_view: Option<MermaidHView>,
}

impl FenceSpan {
    /// 稳定块内的局部范围 → 整条消息的绝对范围。
    #[must_use]
    pub(crate) fn shifted(&self, delta: usize) -> Self {
        Self {
            key: self.key.clone(),
            fence: std::sync::Arc::clone(&self.fence),
            width: self.width,
            frozen: self.frozen,
            logical: self.logical.start.saturating_add(delta)
                ..self.logical.end.saturating_add(delta),
            layout_bytes: self.layout_bytes,
            prefix: self.prefix,
            h_view: self.h_view,
        }
    }
}

/// 一处围栏的稳定身份：会话 + 消息 + 原文位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreviewScope {
    session_id: String,
    message: MermaidMessageRef,
}

impl PreviewScope {
    #[must_use]
    pub(crate) fn for_bubble(
        session_id: impl Into<String>,
        message_id: Option<&str>,
        started_at: Option<Instant>,
        content_hash: u64,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            message: MermaidMessageRef::for_bubble(message_id, started_at, content_hash),
        }
    }

    #[must_use]
    pub(crate) fn message_identity(&self) -> crate::kit::markdown::MermaidMessageIdentity {
        crate::kit::markdown::MermaidMessageIdentity {
            session_id: self.session_id.clone(),
            message: self.message.clone(),
        }
    }

    #[must_use]
    pub(crate) fn key(&self, open_start: usize) -> MermaidFenceKey {
        MermaidFenceKey {
            message: crate::kit::markdown::MermaidMessageIdentity {
                session_id: self.session_id.clone(),
                message: self.message.clone(),
            },
            open_start,
        }
    }
}

/// 消息区展示行：有可信帧时显示图（chat 不拼接未确认源码尾部）；无帧时 chat
/// 显示占位或短原因，详情面板保持源码回退。直接渲染入口（测试/嵌套渲染）使用；
/// 消息区走 [`display_lines_peek`]。
pub(crate) fn display_lines(
    segment: &MermaidSegment,
    scope: &PreviewScope,
    width: usize,
    frozen: bool,
    foreground: Color,
    surface: MermaidSurface,
) -> FenceRender {
    let key = scope.key(segment.fence.open_start);
    let selected = super::action_selected(&key);
    if frozen && !store::worker_running() {
        // 无后台线程（CLI/测试）时，历史消息直接按同一纯函数重建，
        // 避免留下永不发布的待排版任务。
        // 历史重放与实时终稿共用后台状态机的策略快照，避免两处各自读环境变量。
        let replay = rebuild_history(store::policy(), &segment.fence, width, None);
        return render_content(
            segment,
            &key,
            replay.content,
            replay.notice,
            width,
            foreground,
            selected,
            surface,
        );
    }
    let view = store::observe(key.clone(), &segment.fence, width, frozen);
    render_content(
        segment,
        &key,
        view.content,
        view.notice,
        width,
        foreground,
        selected,
        surface,
    )
}

/// 消息区渲染路径：只读取当前帧，不排队。可见性调度由 transcript 用围栏
/// 视觉范围与视口相交后统一发起，避免离屏消息触发排版。
pub(crate) fn display_lines_peek(
    segment: &MermaidSegment,
    scope: &PreviewScope,
    width: usize,
    _frozen: bool,
    foreground: Color,
) -> (FenceRender, usize) {
    let key = scope.key(segment.fence.open_start);
    let view = store::peek(key.clone(), &segment.fence, width);
    let bytes = content_bytes(&view.content);
    let selected = super::action_selected(&key);
    (
        render_content(
            segment,
            &key,
            view.content,
            view.notice,
            width,
            foreground,
            selected,
            MermaidSurface::Chat,
        ),
        bytes,
    )
}

fn content_bytes(content: &PreviewContent) -> usize {
    match content {
        PreviewContent::Source => 0,
        PreviewContent::Frame { layout_bytes, .. } => *layout_bytes,
    }
}

/// 把预览视图转成围栏行。
///
/// 消息区（[`MermaidSurface::Chat`]）不内联源码：无帧时只显示「图表生成中」或
/// 短原因，有帧时不追加未确认尾部；完整源码只属于详情面板。动作行始终保留，
/// 它也是无帧/失败/不支持时打开图的唯一入口。
#[allow(clippy::too_many_arguments)]
fn render_content(
    segment: &MermaidSegment,
    key: &MermaidFenceKey,
    content: PreviewContent,
    notice: Option<PreviewNotice>,
    width: usize,
    foreground: Color,
    action_selected: bool,
    surface: MermaidSurface,
) -> FenceRender {
    let chat = surface == MermaidSurface::Chat;
    let mut h_view = None;
    let mut lines = match content {
        PreviewContent::Source if chat => {
            let placeholder = match notice {
                Some(notice) => notice_line(notice, foreground),
                None => generating_line(foreground),
            };
            return FenceRender {
                lines: vec![placeholder, open_action_line(foreground, action_selected)],
                h_view: None,
            };
        }
        PreviewContent::Source => segment.lines.clone(),
        PreviewContent::Frame {
            lines,
            tail,
            layout_width,
            frame_width,
            engine,
            ..
        } => {
            let viewport = HorizontalViewport::new(width, frame_width);
            let policy = offset_policy(engine);
            // 不溢出时也要读一次：`offset_for` 在该分支返回 0 并清掉旧列，
            // 否则帧变窄再变宽会从陈旧列恢复。
            let offset = hscroll::offset_for(
                key,
                viewport.viewport(),
                viewport.content(),
                layout_width,
                policy,
            );
            let mut rendered = frame_lines(&lines, foreground, viewport, offset);
            let bar = viewport.bar(u16::try_from(width).unwrap_or(u16::MAX), offset);
            let bar_line = bar.map(|bar| {
                let index = rendered.len();
                rendered.push(horizontal_bar_row(bar, width));
                index
            });
            if viewport.overflows() {
                h_view = Some(MermaidHView {
                    viewport: viewport.viewport(),
                    max_offset: viewport.max_offset(),
                    rows: rendered.len(),
                    bar_line,
                    bar,
                    layout_width,
                    offset_policy: policy,
                });
            }
            if !chat && !tail.is_empty() {
                rendered.push(Line::default());
                for line in tail.lines() {
                    rendered.push(Line::from(Span::styled(
                        line.to_string(),
                        Style::default().fg(foreground),
                    )));
                }
            }
            rendered
        }
    };
    if let Some(notice) = notice {
        lines.push(notice_line(notice, foreground));
    }
    lines.push(open_action_line(foreground, action_selected));
    FenceRender { lines, h_view }
}

/// 无可用帧时的消息区占位：不透露围栏源码，只说明图还在生成。
fn generating_line(foreground: Color) -> Line<'static> {
    Line::from(Span::styled(
        i18n::tr("mermaid-generating"),
        Style::default().fg(foreground).add_modifier(Modifier::DIM),
    ))
}

/// 只做一次低成本判断，避免预览版本变化时重算无关消息。
#[must_use]
pub(crate) fn vm_might_have_mermaid(vm: &TuiRenderUnit) -> bool {
    let TuiRenderUnit::TuiAssistantBubble(bubble) = vm else {
        return false;
    };
    let text = bubble.text.as_str();
    if !text.contains("mermaid") && !text.contains("Mermaid") && !text.contains("MERMAID") {
        return false;
    }
    text.lines().any(|line| {
        let mut trimmed = line.trim_start();
        while let Some(rest) = trimmed.strip_prefix('>') {
            trimmed = rest.trim_start();
        }
        let info = trimmed
            .strip_prefix("```")
            .or_else(|| trimmed.strip_prefix("~~~"));
        info.and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|tag| tag.eq_ignore_ascii_case("mermaid"))
    })
}

fn frame_lines(
    lines: &[String],
    foreground: Color,
    viewport: HorizontalViewport,
    offset: usize,
) -> Vec<Line<'static>> {
    lines
        .iter()
        .map(|line| {
            let text = if viewport.overflows() {
                slice_by_width(line, offset, viewport.viewport())
            } else {
                line.clone()
            };
            if text.is_empty() {
                Line::default()
            } else {
                Line::from(Span::styled(text, Style::default().fg(foreground)))
            }
        })
        .collect()
}

/// 帧底部的横向滚动条行；轨道与滑块由组件 `HorizontalBar` 决定，绘制与命中同源。
fn horizontal_bar_row(bar: HorizontalBar, width: usize) -> Line<'static> {
    let semantic = THEME_ATOM.state().read().semantic;
    let thumb = Style::default().fg(semantic.text.dim).bg(semantic.text.dim);
    let arrow = Style::default()
        .fg(semantic.text.muted)
        .add_modifier(Modifier::BOLD);
    horizontal_scrollbar_line(u16::try_from(width).unwrap_or(u16::MAX), &bar, thumb, arrow)
}

fn open_action_line(foreground: Color, selected: bool) -> Line<'static> {
    let text = if selected {
        format!("▸ [{}]", i18n::tr("mermaid-open-diagram"))
    } else {
        format!("▸ {}", i18n::tr("mermaid-open-diagram"))
    };
    let style = if selected {
        Style::default()
            .fg(foreground)
            .add_modifier(Modifier::REVERSED | Modifier::BOLD)
    } else {
        Style::default()
            .fg(foreground)
            .add_modifier(Modifier::DIM | Modifier::UNDERLINED)
    };
    Line::from(Span::styled(text, style))
}

fn notice_line(notice: PreviewNotice, foreground: Color) -> Line<'static> {
    let text = match notice {
        PreviewNotice::Unclosed => i18n::tr("mermaid-unclosed"),
        PreviewNotice::Interrupted(reason) => i18n::tr_args(
            "mermaid-interrupted",
            &[("reason".to_string(), reason.into())],
        ),
        PreviewNotice::Failed(reason) => i18n::tr_args(
            "mermaid-render-failed",
            &[("reason".to_string(), reason.into())],
        ),
        PreviewNotice::UnknownStatement => i18n::tr("mermaid-unknown-statement"),
        PreviewNotice::Unsupported(reason) => i18n::tr_args(
            "mermaid-unsupported",
            &[("reason".to_string(), reason.into())],
        ),
        PreviewNotice::TooLarge { bytes } => i18n::tr_args(
            "mermaid-too-large",
            &[("bytes".to_string(), bytes.to_string().into())],
        ),
        PreviewNotice::Clipped { total, .. } => i18n::tr_args(
            "mermaid-clipped",
            &[("total".to_string(), total.to_string().into())],
        ),
        PreviewNotice::OpenScope { label, statements } => i18n::tr_args(
            "mermaid-open-scope",
            &[
                ("label".to_string(), label.into()),
                ("count".to_string(), statements.to_string().into()),
            ],
        ),
    };
    Line::from(Span::styled(
        text,
        Style::default().fg(foreground).add_modifier(Modifier::DIM),
    ))
}

#[cfg(test)]
#[path = "display_test.rs"]
mod tests;
