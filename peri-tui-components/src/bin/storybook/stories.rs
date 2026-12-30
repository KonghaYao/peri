//! Story fixtures, rendering and mouse semantics for the TUI storybook.
//!
//! Interaction mirrors the host TUI:
//! - TextArea: left-click places the caret using wrapped visual row/display column.
//! - List: left-click is "click as enter" (selection); header/footer rows are inert and
//!   the scrollbar column is excluded; the wheel scrolls the viewport by `WHEEL_ROWS`
//!   (the host's `SCROLL_LINES`) without moving the selection.
//! - Scrollbar: the wheel moves the offset; press/drag uses the same `VerticalBar`
//!   geometry as painting, so grabbing the thumb middle does not jump.
//! - 文档：Markdown 与 OpenUI 围栏走真实渲染链路；滚轮滚动 `WHEEL_ROWS` 行。
//!   正文按列宽折行；Mermaid 字符图不折行，超出宽度时底部出现可拖动的横向
//!   滚动条，横向滚轮与拖动都能移动视图。GenUI 按钮只展示鼠标按下态，不执行动作。

use std::time::Instant;

mod activity;
mod catalog;
mod controls;
mod deploy;
mod document;
mod explorer;
mod form;
mod image;
mod list_items;
mod markdown;
mod mermaid_matrix;
mod openui;
pub(crate) mod overlay;
mod profile;
mod review;
pub(crate) mod spinner;
pub(crate) mod streaming;

pub(crate) use self::catalog::STORIES;
pub(crate) use self::document::DocumentContent;
use self::document::DocumentLayout;
#[cfg(test)]
pub(crate) use self::document::{document_h_scroll_max, document_lines, document_max_scroll};
use self::list_items::LIST_ITEMS;
use self::markdown::MARKDOWN_VARIANTS;
use self::streaming::StreamingDocument;

use peri_tui_components::completion::{CompletionPopup, CompletionRow};
use peri_tui_components::list::{ListMetrics, ListRowStyles};
use peri_tui_components::list_nav::scroll_start_for_selected;
use peri_tui_components::panel_mouse::is_scrollbar_column;
use peri_tui_components::scrollbar::{ScrollbarStyles, VerticalBar, VerticalPress, bounded_offset};
use peri_tui_components::textarea::{TextArea, TextAreaState, TextAreaStyles};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, StatefulWidgetRef, Widget};

/// A single immutable palette per storybook run. The library itself never
/// reads global state. All renderers take explicit styles or a theme reference.
static THEME: std::sync::OnceLock<peri_theme::theme::ThemeDefinition> = std::sync::OnceLock::new();

pub(crate) fn theme() -> &'static peri_theme::theme::ThemeDefinition {
    THEME.get_or_init(peri_theme::builtin::dark_theme)
}

pub(crate) fn init_light_theme() {
    THEME.get_or_init(peri_theme::builtin::light_theme);
}

/// Rows a single wheel notch scrolls; the host uses `SCROLL_LINES` (3 rows).
pub(crate) const WHEEL_ROWS: usize = 3;
/// Columns a horizontal wheel notch scrolls; shared with inline chat so both
/// hosts pan by the same step.
pub(crate) use peri_tui_components::h_viewport::WHEEL_COLS;

/// Viewport height assumed when seeding a scrolled variant; rendering clamps the
/// offset against the real preview height.
const LIST_INITIAL_VIEWPORT: usize = 12;

pub(crate) fn normal_style() -> Style {
    Style::new().fg(theme().semantic.text.primary)
}

pub(crate) fn accent_style() -> Style {
    Style::new().fg(theme().semantic.accent)
}

pub(crate) fn muted_style() -> Style {
    Style::new().fg(theme().semantic.text.muted)
}

pub(crate) fn rect_contains(area: Rect, column: u16, row: u16) -> bool {
    area.width > 0
        && area.height > 0
        && column >= area.x
        && column < area.right()
        && row >= area.y
        && row < area.bottom()
}

pub(crate) enum StoryState {
    TextArea {
        editor: TextAreaState,
        focused: bool,
        width: Option<u16>,
    },
    List {
        selected: usize,
        /// Viewport offset in items, driven only by the wheel — the host keeps
        /// selection and `ScrollView` offset separate.
        scroll: usize,
        header: bool,
        footer: bool,
        /// 首帧按真实视口把选中项滚到底部，只应用一次，之后滚轮自由移动。
        reveal_last: bool,
    },
    Scrollbar {
        /// First visible content row (raw offset, not ratatui's item position).
        position: usize,
        total: usize,
        /// Thumb drag in progress (grab offset inside the thumb).
        grab: Option<u16>,
    },
    /// 内联补全列表：固定输入，点击命中与绘制共用同一个 `CompletionPopup` 窗口。
    Completion {
        fixture: &'static CompletionFixture,
        selected: usize,
    },
    Document {
        content: DocumentContent<'static>,
        /// First rendered row; wheel-driven and clamped to the rendered height.
        scroll: usize,
        /// First rendered column for unwrapped diagrams; bar/wheel driven.
        h_scroll: usize,
        pressed_button: Option<usize>,
        /// Horizontal thumb drag in progress (grab offset inside the thumb).
        h_drag: Option<usize>,
        layout: Option<DocumentLayout>,
    },
    /// 流式文档：只渲染已到达的前缀；进度由拖拽条或 `[ auto ]` 的 3 秒播放决定。
    Streaming(StreamingDocument),
    /// A non-animated tui-chart gallery frame; `demo` indexes `charts::DEMOS`.
    Chart {
        demo: usize,
    },
    /// 确认 / 下载弹窗：共享外框，确认与滚轮路由留在宿主。
    Overlay(overlay::OverlayState),
    /// 无状态活动指示器：帧序号与帧集由宿主提供。
    Spinner(spinner::SpinnerState),
    /// 纯值图片组件：RGBA 渐变按半块采样，无文件、无终端探测。
    Image(image::ImageState),
    Activity(activity::ActivityState),
    Review(review::ReviewState),
    Form(form::Preview),
    Controls(Box<controls::Preview>),
    Deploy(Box<deploy::Preview>),
    Explorer(Box<explorer::Preview>),
    Profile(Box<profile::Preview>),
}

impl StoryState {
    pub(crate) fn interactive(&self) -> bool {
        matches!(
            self,
            Self::Deploy(_) | Self::Controls(_) | Self::Explorer(_) | Self::Profile(_)
        )
    }

    pub(crate) fn modal(&self) -> bool {
        match self {
            Self::Deploy(view) => view.modal(),
            Self::Controls(view) => view.modal(),
            _ => false,
        }
    }

    pub(crate) fn preview_key(&mut self, key: KeyEvent) -> bool {
        match self {
            Self::Deploy(view) => view.key(key),
            Self::Controls(view) => view.key(key),
            Self::Explorer(view) => view.key(key),
            Self::Profile(view) => view.key(key),
            _ => false,
        }
    }
}

pub(crate) struct Variant {
    pub(crate) key: &'static str,
    pub(crate) note: &'static str,
    pub(crate) initial: fn() -> StoryState,
}

pub(crate) struct Story {
    pub(crate) key: &'static str,
    pub(crate) title: &'static str,
    pub(crate) variants: &'static [Variant],
}

// ---------------------------------------------------------------------------
// Initial states
// ---------------------------------------------------------------------------

fn text_area_state(text: &str, placeholder: &str) -> TextAreaState {
    let mut state = TextAreaState::default();
    if !text.is_empty() {
        state.insert_str(text);
    }
    state.set_placeholder(placeholder);
    state
}

fn textarea_state(text: &str, placeholder: &str, focused: bool, width: Option<u16>) -> StoryState {
    StoryState::TextArea {
        editor: text_area_state(text, placeholder),
        focused,
        width,
    }
}

fn list_state(
    selected: usize,
    scroll: usize,
    header: bool,
    footer: bool,
    reveal_last: bool,
) -> StoryState {
    StoryState::List {
        selected,
        scroll,
        header,
        footer,
        reveal_last,
    }
}

fn scrollbar_state(position: usize, total: usize) -> StoryState {
    StoryState::Scrollbar {
        position,
        total,
        grab: None,
    }
}

fn textarea_placeholder_initial() -> StoryState {
    textarea_state("", "Ask Peri…", false, None)
}

fn textarea_focused_initial() -> StoryState {
    textarea_state("", "Write a follow-up…", true, None)
}

fn textarea_cjk_initial() -> StoryState {
    textarea_state(
        "你好，世界\n第二行：多语言输入\nThird line: mixed 中英文 widths",
        "Placeholder",
        true,
        None,
    )
}

fn textarea_wrapped_initial() -> StoryState {
    textarea_state(
        "Peri is a terminal AI coding assistant. This deliberately long line wraps across the preview width, showing soft wrapping, viewport clipping and cursor placement near the end.",
        "Placeholder",
        true,
        None,
    )
}

fn textarea_narrow_initial() -> StoryState {
    textarea_state("narrow\nviewport\n中英文", "Placeholder", true, Some(14))
}

fn list_first_initial() -> StoryState {
    list_state(0, 0, true, true, false)
}

fn list_middle_initial() -> StoryState {
    list_state(
        14,
        scroll_start_for_selected(14, LIST_ITEMS.len(), LIST_INITIAL_VIEWPORT),
        true,
        true,
        false,
    )
}

fn list_last_initial() -> StoryState {
    let last = LIST_ITEMS.len() - 1;
    // 视口高度只在绘制时才知道：首帧把选中项贴到底部。
    list_state(last, 0, true, true, true)
}

fn list_plain_initial() -> StoryState {
    list_state(2, 0, false, false, false)
}

fn scrollbar_top_initial() -> StoryState {
    scrollbar_state(0, 100)
}

fn scrollbar_middle_initial() -> StoryState {
    scrollbar_state(50, 100)
}

fn scrollbar_bottom_initial() -> StoryState {
    scrollbar_state(99, 100)
}

#[derive(Clone, Copy)]
pub(crate) enum Ink {
    Text,
    Muted,
    Accent,
    Success,
    Warning,
}

impl Ink {
    fn style(self) -> Style {
        match self {
            Self::Text => normal_style(),
            Self::Muted => muted_style(),
            Self::Accent => accent_style(),
            Self::Success => Style::new().fg(theme().semantic.status.success),
            Self::Warning => Style::new().fg(theme().semantic.status.warning),
        }
    }
}

pub(crate) struct CompletionFixture {
    pub(crate) title: &'static str,
    pub(crate) empty_text: &'static str,
    pub(crate) rows: &'static [(&'static str, &'static str, Ink)],
}

const COMPLETION_MENTION: CompletionFixture = CompletionFixture {
    title: " @ src/ ",
    empty_text: "No matches",
    rows: &[
        ("src/main.rs", "", Ink::Text),
        ("src/lib.rs", "", Ink::Text),
        ("src/kit/mod.rs", "", Ink::Text),
        ("src/kit/input_area.rs", "", Ink::Text),
        ("src/kit/slash_completion.rs", "", Ink::Text),
        ("src/kit/mention_popup.rs", "", Ink::Text),
        ("Cargo.toml", "", Ink::Text),
        ("README.md", "", Ink::Text),
    ],
};

const COMPLETION_SLASH: CompletionFixture = CompletionFixture {
    title: " / ",
    empty_text: "No matches",
    rows: &[
        ("/help", "Show help and shortcuts", Ink::Accent),
        ("/clear", "Clear the transcript", Ink::Text),
        ("/compact", "Compact the conversation", Ink::Text),
        ("/model", "Switch model profile", Ink::Text),
        ("/plugin", "Open the plugin panel", Ink::Accent),
        ("/skill:review", "Run a packaged skill", Ink::Warning),
    ],
};

const COMPLETION_SCROLLED: CompletionFixture = CompletionFixture {
    title: " /model ",
    empty_text: "No matches",
    rows: &[
        ("/model:default", "Active profile", Ink::Accent),
        ("/model:review", "Review profile", Ink::Text),
        ("/model:fast", "Low latency profile", Ink::Text),
        ("/model:deep", "Reasoning profile", Ink::Text),
        ("/model:local", "Local provider", Ink::Text),
        ("/model:vision", "Image input profile", Ink::Text),
        ("/model:plan", "Planning profile", Ink::Text),
        ("/model:long", "Large context profile", Ink::Text),
        ("/model:cheap", "Budget profile", Ink::Text),
        ("/model:staging", "Staging profile", Ink::Text),
        ("/model:prod", "Production profile", Ink::Text),
        ("/model:experimental", "Opt-in profile", Ink::Warning),
    ],
};

const COMPLETION_EMPTY: CompletionFixture = CompletionFixture {
    title: " /missing ",
    empty_text: "No matches",
    rows: &[],
};

fn completion_state(fixture: &'static CompletionFixture, selected: usize) -> StoryState {
    StoryState::Completion { fixture, selected }
}

fn completion_mention_initial() -> StoryState {
    completion_state(&COMPLETION_MENTION, 1)
}

fn completion_slash_initial() -> StoryState {
    completion_state(&COMPLETION_SLASH, 2)
}

fn completion_scrolled_initial() -> StoryState {
    // 8 行窗口放不下 12 行：max_scroll = 4，选中项 10 仍在窗口内。
    completion_state(&COMPLETION_SCROLLED, 10)
}

fn completion_empty_initial() -> StoryState {
    completion_state(&COMPLETION_EMPTY, 0)
}

fn document_state(source: &'static str, scroll: usize) -> StoryState {
    StoryState::Document {
        content: DocumentContent::Markdown(source),
        scroll,
        h_scroll: 0,
        pressed_button: None,
        h_drag: None,
        layout: None,
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

pub(crate) fn render_story(state: &mut StoryState, area: Rect, buf: &mut Buffer, focused: bool) {
    match state {
        StoryState::TextArea {
            editor,
            focused,
            width,
        } => render_textarea(editor, *focused, *width, area, buf),
        StoryState::List {
            selected,
            scroll,
            header,
            footer,
            reveal_last,
        } => render_list(area, buf, *selected, scroll, *header, *footer, reveal_last),
        StoryState::Scrollbar {
            position, total, ..
        } => {
            render_scrollbar(area, buf, *position, *total, area.height);
        }
        StoryState::Completion { fixture, selected } => {
            render_completion(fixture, *selected, area, buf);
        }
        StoryState::Document {
            content,
            scroll,
            h_scroll,
            pressed_button,
            h_drag,
            layout,
        } => document::DocumentView {
            scroll,
            h_scroll,
            pressed_button,
            h_drag,
            layout,
        }
        .render(area, buf, *content),
        StoryState::Streaming(document) => streaming::render(document, area, buf),
        StoryState::Chart { demo } => crate::charts::render_demo(*demo, area, buf),
        StoryState::Overlay(overlay) => overlay::render(overlay, area, buf),
        StoryState::Spinner(spinner) => spinner::render(spinner, area, buf),
        StoryState::Image(image) => image::render(image, area, buf),
        StoryState::Activity(state) => activity::render(state, area, buf),
        StoryState::Review(state) => review::render(state, area, buf),
        StoryState::Form(state) => state.render(area, buf),
        StoryState::Deploy(state) => state.render(area, buf),
        StoryState::Controls(state) => state.render(area, buf),
        StoryState::Explorer(state) => state.render(area, buf),
        StoryState::Profile(state) => state.render(area, buf, focused),
    }
}

fn textarea_target_area(area: Rect, width: Option<u16>) -> Rect {
    match width {
        Some(width) => Rect::new(area.x, area.y, width.min(area.width), area.height),
        None => area,
    }
}

fn render_textarea(
    editor: &mut TextAreaState,
    focused: bool,
    width: Option<u16>,
    area: Rect,
    buf: &mut Buffer,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let target = textarea_target_area(area, width);
    let widget = TextArea::with_styles(TextAreaStyles::from_theme(theme()))
        .show_cursor(focused)
        .base_style(normal_style().bg(theme().semantic.surface.raised));
    widget.render_ref(target, buf, editor);

    if width.is_some() {
        let note_x = target.right().saturating_add(2);
        if note_x < area.right() {
            Paragraph::new(vec![
                Line::from(Span::styled(
                    format!("{} cols", target.width),
                    accent_style(),
                )),
                Line::from(Span::styled("narrow viewport", muted_style())),
            ])
            .render(
                Rect::new(
                    note_x,
                    area.y,
                    area.right().saturating_sub(note_x),
                    area.height,
                ),
                buf,
            );
        }
    }
}

/// Resolve a wheel offset against the preview height. Rendering and hit testing
/// both call this, so painted rows and clickable rows cannot diverge.
fn list_viewport(
    content_rows: u16,
    metrics: ListMetrics,
    count: usize,
    scroll: usize,
) -> (usize, usize) {
    let usable = content_rows
        .saturating_sub(metrics.header_rows)
        .saturating_sub(metrics.footer_rows);
    let visible = (usable / metrics.item_rows.max(1)) as usize;
    let max_scroll = count.saturating_sub(visible);
    (visible, scroll.min(max_scroll))
}

fn render_list(
    area: Rect,
    buf: &mut Buffer,
    selected: usize,
    scroll: &mut usize,
    header: bool,
    footer: bool,
    reveal_last: &mut bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let metrics = ListMetrics::new(u16::from(header), 1, u16::from(footer));
    let count = LIST_ITEMS.len();
    let (visible, _) = list_viewport(area.height, metrics, count, *scroll);
    let max_scroll = count.saturating_sub(visible);
    // 初始底部偏移按真实视口算一次；之后滚轮移动不再被拉回。
    if *reveal_last {
        *reveal_last = false;
        *scroll = max_scroll;
    }
    *scroll = (*scroll).min(max_scroll);
    let scroll = *scroll;
    let content_width = area.width.saturating_sub(1);

    if header && area.height > 0 {
        Line::from(vec![
            Span::styled(
                " Workspace files",
                accent_style().add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {count} items"), muted_style()),
        ])
        .render(Rect::new(area.x, area.y, area.width, 1), buf);
    }

    let content_top = area.y + metrics.header_rows;
    let row_styles = ListRowStyles::filled(theme());
    let window = LIST_ITEMS.iter().enumerate().skip(scroll).take(visible);
    for (row, (index, item)) in window.enumerate() {
        let y = content_top + row as u16;
        if y >= area.bottom() {
            break;
        }
        let item_row = row_styles.row(index == selected);
        if index == selected {
            buf.set_style(Rect::new(area.x, y, content_width, 1), item_row.label);
        }
        Line::from(vec![
            Span::styled(
                format!("{}{:>3} ", item_row.marker(), index + 1),
                item_row.detail,
            ),
            Span::styled(*item, item_row.label),
        ])
        .render(Rect::new(area.x, y, content_width, 1), buf);
    }

    if footer {
        let y = area.bottom().saturating_sub(1);
        Line::from(Span::styled(
            format!(" File {} of {count}", selected + 1),
            muted_style(),
        ))
        .render(Rect::new(area.x, y, content_width, 1), buf);
    }

    if count > visible && area.height >= 3 {
        let bar_area = Rect::new(area.right().saturating_sub(1), area.y, 1, area.height);
        // Raw offset and viewport; the same bar paints and hit-tests in the host.
        if let Some(bar) = VerticalBar::new(area.height, visible, count, scroll) {
            let styles = ScrollbarStyles::from_theme(theme());
            bar.paint(bar_area, buf, styles.thumb, styles.arrow);
        }
    }
}

/// Fixed viewport height for the scrollbar story so variants stay comparable.
const SCROLLBAR_VIEWPORT: usize = 10;

fn render_scrollbar(area: Rect, buf: &mut Buffer, offset: usize, total: usize, height: u16) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let bar_area = Rect::new(area.x, area.y, 1, height);
    if let Some(bar) = VerticalBar::new(height, SCROLLBAR_VIEWPORT, total, offset) {
        let styles = ScrollbarStyles::from_theme(theme());
        bar.paint(bar_area, buf, styles.thumb, styles.arrow);
    }
    let text_x = area.x.saturating_add(3);
    if text_x < area.right() {
        Paragraph::new(vec![
            Line::from(Span::styled(
                format!("offset {offset} / {total} · viewport {SCROLLBAR_VIEWPORT}"),
                accent_style(),
            )),
            Line::from(Span::styled(
                "VerticalBar::new(height, viewport, content, offset)",
                muted_style(),
            )),
            Line::from(Span::styled(
                "paint + press share thumb geometry · drag the thumb",
                muted_style(),
            )),
        ])
        .render(
            Rect::new(
                text_x,
                area.y,
                area.right().saturating_sub(text_x),
                area.height,
            ),
            buf,
        );
    }
}

// ---------------------------------------------------------------------------
// Completion
// ---------------------------------------------------------------------------

fn completion_popup(
    fixture: &'static CompletionFixture,
    selected: usize,
    height: u16,
) -> CompletionPopup<'static> {
    let rows = fixture
        .rows
        .iter()
        .map(|(label, detail, color)| {
            let label = CompletionRow::new(Line::from(Span::styled(
                (*label).to_string(),
                color.style(),
            )));
            if detail.is_empty() {
                label
            } else {
                label.with_detail(Line::from(Span::styled(
                    (*detail).to_string(),
                    muted_style(),
                )))
            }
        })
        .collect();
    let mut popup =
        CompletionPopup::themed(theme(), fixture.title, fixture.empty_text, rows, selected);
    popup.height = height;
    popup
}

/// 绘制和命中使用同一内联高度。
fn completion_target(area: Rect) -> Rect {
    Rect::new(
        area.x,
        area.y,
        area.width,
        theme().component.popup.inline_height.min(area.height),
    )
}

fn render_completion(
    fixture: &'static CompletionFixture,
    selected: usize,
    area: Rect,
    buf: &mut Buffer,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let target = completion_target(area);
    completion_popup(fixture, selected, target.height)
        .widget()
        .render(target, buf);
    let note_y = target.bottom().saturating_add(1);
    if note_y < area.bottom() {
        Line::from(Span::styled(
            format!(
                "inline height {} · {} rows · selected #{selected}",
                target.height,
                fixture.rows.len()
            ),
            muted_style(),
        ))
        .render(Rect::new(area.x, note_y, area.width, 1), buf);
    }
}

// ---------------------------------------------------------------------------
// Host clock
// ---------------------------------------------------------------------------

/// 需要 wall clock 重绘的故事：播放中的文档与活动的 spinner。
pub(crate) fn is_animating(state: &StoryState) -> bool {
    match state {
        StoryState::Streaming(_) => streaming::is_animating(state),
        StoryState::Spinner(spinner) => spinner::is_animating(spinner),
        StoryState::Activity(state) => activity::is_animating(state),
        _ => false,
    }
}

/// 按 wall clock 推进当前故事的动画；无动画的故事无副作用。
pub(crate) fn tick_at(state: &mut StoryState, now: Instant) {
    match state {
        StoryState::Streaming(_) => streaming::tick_at(state, now),
        StoryState::Spinner(spinner) => spinner::tick_at(spinner, now),
        StoryState::Activity(state) => activity::tick_at(state, now),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Mouse semantics
// ---------------------------------------------------------------------------

pub(crate) fn handle_story_mouse(state: &mut StoryState, mouse: &MouseEvent, area: Rect) -> bool {
    let scrollbar_grab = matches!(state, StoryState::Scrollbar { grab: Some(_), .. });
    let outside = !rect_contains(area, mouse.column, mouse.row);
    // 滚动条拖拽可能在预览外释放：抓取态下仍要收 Up 事件清 grab，
    // 普通的外部点击继续忽略。
    let release_drag =
        scrollbar_grab && matches!(mouse.kind, MouseEventKind::Up(MouseButton::Left));
    if !matches!(
        state,
        StoryState::Document { .. }
            | StoryState::Streaming(_)
            | StoryState::Deploy(_)
            | StoryState::Controls(_)
            | StoryState::Explorer(_)
    ) && outside
        && !release_drag
    {
        return false;
    }
    match state {
        StoryState::TextArea {
            editor,
            focused,
            width,
        } => {
            if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
                return false;
            }
            let target = textarea_target_area(area, *width);
            if !rect_contains(target, mouse.column, mouse.row) {
                return false;
            }
            *focused = true;
            place_caret(editor, mouse, target);
            true
        }
        StoryState::List {
            selected,
            scroll,
            header,
            footer,
            ..
        } => match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                click_list(area, mouse, selected, *scroll, *header, *footer);
                true
            }
            MouseEventKind::ScrollUp => {
                scroll_list(area, *header, *footer, scroll, -(WHEEL_ROWS as isize));
                true
            }
            MouseEventKind::ScrollDown => {
                scroll_list(area, *header, *footer, scroll, WHEEL_ROWS as isize);
                true
            }
            _ => false,
        },
        StoryState::Scrollbar {
            position,
            total,
            grab,
        } => {
            let max_offset = total.saturating_sub(SCROLLBAR_VIEWPORT);
            let bar_area = Rect::new(area.x, area.y, 1, area.height);
            let bar = VerticalBar::new(area.height, SCROLLBAR_VIEWPORT, *total, *position);
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    *position = bounded_offset(*position, -(WHEEL_ROWS as i32), max_offset);
                    true
                }
                MouseEventKind::ScrollDown => {
                    *position = bounded_offset(*position, WHEEL_ROWS as i32, max_offset);
                    true
                }
                MouseEventKind::Down(MouseButton::Left) if mouse.column == bar_area.x => {
                    *grab = None;
                    if let Some(bar) = bar {
                        match bar.press(bar_area, mouse.row) {
                            VerticalPress::Top => *position = 0,
                            VerticalPress::Bottom => *position = max_offset,
                            VerticalPress::Thumb { grab: held } => *grab = Some(held),
                            VerticalPress::Track { offset } => {
                                *position = offset;
                                *grab = Some((bar.thumb_len / 2) as u16);
                            }
                        }
                    }
                    true
                }
                MouseEventKind::Drag(MouseButton::Left) if grab.is_some() => {
                    if let Some(bar) = bar {
                        *position =
                            bar.drag_offset(bar_area, mouse.row, grab.expect("checked by guard"));
                    }
                    true
                }
                MouseEventKind::Up(MouseButton::Left) => grab.take().is_some(),
                _ => false,
            }
        }
        StoryState::Completion { fixture, selected } => {
            let target = completion_target(area);
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if !rect_contains(target, mouse.column, mouse.row) {
                        return false;
                    }
                    // 与绘制同一个 popup 实例：命中下标就是被画出的那一行。
                    let popup = completion_popup(fixture, *selected, target.height);
                    if let Some(index) = popup.hit(mouse, target) {
                        *selected = index;
                    }
                    true
                }
                MouseEventKind::ScrollUp => {
                    *selected = selected.saturating_sub(WHEEL_ROWS);
                    true
                }
                MouseEventKind::ScrollDown => {
                    *selected = (*selected + WHEEL_ROWS).min(fixture.rows.len().saturating_sub(1));
                    true
                }
                _ => rect_contains(target, mouse.column, mouse.row),
            }
        }
        StoryState::Document {
            content,
            scroll,
            h_scroll,
            pressed_button,
            h_drag,
            layout,
        } => document::DocumentView {
            scroll,
            h_scroll,
            pressed_button,
            h_drag,
            layout,
        }
        .handle_mouse(area, mouse, *content),
        StoryState::Streaming(document) => streaming::handle_mouse(document, mouse, area),
        // Chart frames are static; clicks are consumed like document clicks.
        StoryState::Chart { .. } => matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)),
        StoryState::Overlay(overlay) => overlay::handle_mouse(overlay, mouse, area),
        StoryState::Spinner(spinner) => spinner::handle_mouse(spinner, mouse, area),
        StoryState::Activity(state) => activity::mouse(state, mouse, area),
        StoryState::Review(state) => review::mouse(state, mouse, area),
        StoryState::Form(state) => state.click(mouse, area),
        StoryState::Deploy(state) => state.mouse(*mouse),
        StoryState::Controls(state) => state.mouse(*mouse),
        StoryState::Explorer(state) => state.mouse(*mouse),
        StoryState::Profile(state) => state.mouse(*mouse),
        // Static image frames consume clicks like chart frames.
        StoryState::Image(_) => matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)),
    }
}

pub(crate) fn place_caret(editor: &mut TextAreaState, mouse: &MouseEvent, area: Rect) {
    if editor.text.is_empty() || area.width == 0 || area.height == 0 {
        return;
    }
    editor.place_caret(
        usize::from(mouse.row.saturating_sub(area.y)),
        usize::from(mouse.column.saturating_sub(area.x)),
        usize::from(area.width.saturating_sub(2).max(1)),
        usize::from(area.height),
    );
}

/// Wheel scroll: move the viewport and leave the selection alone. The host drives a
/// `ScrollView` offset from the wheel while `selected` stays untouched.
fn scroll_list(area: Rect, header: bool, footer: bool, scroll: &mut usize, delta: isize) {
    let metrics = ListMetrics::new(u16::from(header), 1, u16::from(footer));
    let (visible, current) = list_viewport(area.height, metrics, LIST_ITEMS.len(), *scroll);
    let max_scroll = LIST_ITEMS.len().saturating_sub(visible);
    *scroll = (current as isize + delta).clamp(0, max_scroll as isize) as usize;
}

fn click_list(
    area: Rect,
    mouse: &MouseEvent,
    selected: &mut usize,
    scroll: usize,
    header: bool,
    footer: bool,
) {
    if is_scrollbar_column(mouse, area) {
        return;
    }
    let count = LIST_ITEMS.len();
    if count == 0 {
        return;
    }
    let metrics = ListMetrics::new(u16::from(header), 1, u16::from(footer));
    let (visible, scroll) = list_viewport(area.height, metrics, count, scroll);
    let row = mouse.row.saturating_sub(area.y);
    if row < metrics.header_rows {
        return;
    }
    let rendered = count.saturating_sub(scroll).min(visible) as u16;
    let footer_start = metrics
        .header_rows
        .saturating_add(rendered.saturating_mul(metrics.item_rows));
    if row >= footer_start {
        return;
    }
    let in_view = (row - metrics.header_rows) / metrics.item_rows.max(1);
    let index = scroll + in_view as usize;
    if index < count {
        *selected = index;
    }
}
