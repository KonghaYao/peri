//! Storybook app shell: layout, mouse routing, terminal lifecycle and dumps.

use std::io::{self, stdout};
use std::time::{Duration, Instant};

use peri_tui_components::button::{Button, ButtonChrome, ButtonState, ButtonTone};
use peri_tui_components::scrollbar::{ScrollbarStyles, VerticalBar};
use peri_tui_components::text::truncate_to_width;
use ratatui::Terminal;
use ratatui::backend::{CrosstermBackend, TestBackend};
use ratatui::buffer::Buffer;
use ratatui::crossterm::cursor;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Widget};
use unicode_width::UnicodeWidthStr;

use crate::stories::{
    STORIES, StoryState, handle_story_mouse, muted_style, normal_style, render_story, theme,
};

#[derive(Clone, Copy, Default)]
struct LayoutMetrics {
    /// 可见 story 行（含首行对应的 story 下标偏移）。
    story_rows: Rect,
    story_first: usize,
    /// 可见 variant 行（含首行对应的 variant 下标偏移）。
    variant_rows: Rect,
    variant_first: usize,
    story_area: Rect,
    toggle: Rect,
    /// Stories 面板整体（含边框），滚轮命中范围。
    nav_area: Rect,
    /// 最近一次绘制时 Stories 面板内容区高度与最大滚动行数。
    nav_height: u16,
    nav_max_scroll: usize,
    /// 最近一次绘制时侧栏是否显示溢出滚动条。
    nav_scrollbar: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NavFocus {
    Stories,
    #[default]
    Variants,
}

struct App {
    story: usize,
    variant: usize,
    state: StoryState,
    metrics: LayoutMetrics,
    expanded: bool,
    preview_focus: bool,
    /// Stories 面板内容的滚动行数：面板放不下全部 story + variant 时由滚轮或键盘移动。
    nav_scroll: usize,
    /// 方向键与翻页键作用于 story 列表还是当前 story 的 variant 列表。
    nav_focus: NavFocus,
    /// 首帧揭示选中的组件，切换后揭示变体。之后的滚轮位置由用户决定。
    pending_reveal: Option<usize>,
}

impl App {
    fn new(story: usize) -> Self {
        let story = story.min(STORIES.len().saturating_sub(1));
        Self {
            story,
            variant: 0,
            state: (STORIES[story].variants[0].initial)(),
            metrics: LayoutMetrics::default(),
            expanded: false,
            preview_focus: false,
            nav_scroll: 0,
            nav_focus: NavFocus::Variants,
            pending_reveal: Some(story),
        }
    }

    fn start(story: usize, variant: usize) -> Self {
        let mut app = Self::new(story);
        if variant != 0 {
            app.select_variant(variant);
        }
        app.preview_focus = app.state.interactive();
        app
    }

    fn in_preview(&self) -> bool {
        self.state.interactive() && (self.preview_focus || self.expanded || self.state.modal())
    }

    fn current(&self) -> &'static crate::stories::Story {
        &STORIES[self.story]
    }

    fn current_variant(&self) -> &'static crate::stories::Variant {
        &self.current().variants[self.variant]
    }

    fn reset_state(&mut self) {
        self.preview_focus = false;
        self.state = (self.current().variants[self.variant].initial)();
    }

    fn select_story(&mut self, index: usize) {
        if index >= STORIES.len() {
            return;
        }
        self.story = index;
        self.variant = 0;
        self.nav_focus = NavFocus::Stories;
        self.pending_reveal = Some(nav_layout(self).variant_first + self.variant);
        self.reset_state();
    }

    fn select_variant(&mut self, index: usize) {
        if index >= self.current().variants.len() {
            return;
        }
        self.variant = index;
        self.nav_focus = NavFocus::Variants;
        self.pending_reveal = Some(nav_layout(self).variant_first + self.variant);
        self.reset_state();
    }

    /// 移动当前键盘焦点所在的侧栏列表；story 列表逐项切换时保持选中行可见。
    fn move_focus_selection(&mut self, delta: isize) {
        match self.nav_focus {
            NavFocus::Stories => {
                let next = shifted_index(self.story, delta, STORIES.len());
                if next != self.story {
                    self.select_story(next);
                }
                self.pending_reveal = Some(self.story);
            }
            NavFocus::Variants => {
                let count = self.current().variants.len();
                let next = shifted_index(self.variant, delta, count);
                if next != self.variant {
                    self.select_variant(next);
                }
            }
        }
    }

    fn toggle_nav_focus(&mut self) {
        self.nav_focus = match self.nav_focus {
            NavFocus::Stories => NavFocus::Variants,
            NavFocus::Variants => NavFocus::Stories,
        };
        self.pending_reveal = Some(match self.nav_focus {
            NavFocus::Stories => self.story,
            NavFocus::Variants => nav_layout(self).variant_first + self.variant,
        });
    }
}

fn shifted_index(index: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    (index as isize + delta).clamp(0, len as isize - 1) as usize
}

fn draw(frame: &mut ratatui::Frame, app: &mut App) {
    let area = frame.area();
    let sem = theme().semantic;
    frame
        .buffer_mut()
        .set_style(area, normal_style().bg(sem.surface.default));
    if area.width < 40 || area.height < 10 {
        app.metrics = LayoutMetrics::default();
        Paragraph::new("Terminal too small: need at least 40x10")
            .style(Style::new().fg(sem.accent))
            .render(area, frame.buffer_mut());
        return;
    }
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(area);
    if app.expanded {
        // Never leave hit targets from a previous, wider split layout behind.
        app.metrics = LayoutMetrics::default();
        draw_preview(frame, rows[1], app);
    } else {
        let nav_width = area.width.saturating_sub(20).clamp(20, 30);
        let [sidebar, preview] =
            Layout::horizontal([Constraint::Length(nav_width), Constraint::Min(0)]).areas(rows[1]);
        draw_stories(frame, sidebar, app);
        draw_preview(frame, preview, app);
    }
    draw_header(frame, rows[0], app);
    draw_footer(frame, rows[2], app);
}

fn draw_header(frame: &mut ratatui::Frame, area: Rect, app: &mut App) {
    let buf = frame.buffer_mut();
    let sem = theme().semantic;
    buf.set_style(area, Style::new().bg(sem.surface.sunken));
    let left = Line::from(vec![
        Span::styled(" ✳ ", Style::new().fg(sem.accent)),
        Span::styled(
            "peri-tui storybook",
            normal_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {} / {} ", app.story + 1, STORIES.len()),
            muted_style(),
        ),
    ]);
    let toggle = Button::new(
        if app.expanded { "split" } else { "expand" },
        ButtonChrome::Bracketed { padded: false },
        ButtonTone::Primary,
        ButtonState::Normal,
    );
    let rect = Rect::new(area.right() - toggle.width() - 1, area.y, toggle.width(), 1);
    app.metrics.toggle = rect;
    let label = "peri-tui-components  ";
    if left.width() + label.width() <= usize::from(rect.x - area.x) {
        Paragraph::new(label)
            .alignment(Alignment::Right)
            .style(muted_style())
            .render(Rect::new(area.x, area.y, rect.x - area.x, 1), buf);
    }
    left.render(area, buf);
    toggle.render(buf, rect, theme());
}

/// Stories 面板的虚拟行布局：story 行 → `Variants` 标题 → variant 行。
struct NavLayout {
    story_count: usize,
    variant_title: usize,
    variant_first: usize,
    total: usize,
}

fn nav_layout(app: &App) -> NavLayout {
    let story_count = STORIES.len();
    let variant_title = story_count;
    let variant_first = variant_title + 1;
    NavLayout {
        story_count,
        variant_title,
        variant_first,
        total: variant_first + app.current().variants.len(),
    }
}

fn reveal_row(app: &mut App, target: usize) {
    let height = app.metrics.nav_height as usize;
    if height == 0 {
        return;
    }
    if target < app.nav_scroll {
        app.nav_scroll = target;
    } else if target >= app.nav_scroll + height {
        app.nav_scroll = target + 1 - height;
    }
}

fn draw_stories(frame: &mut ratatui::Frame, area: Rect, app: &mut App) {
    let sem = theme().semantic;
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .style(normal_style().bg(sem.surface.sunken))
        .border_style(Style::new().fg(sem.border.default))
        .title(" Stories ")
        .title_style(normal_style().add_modifier(Modifier::BOLD));
    let inner = block.inner(area);
    block.render(area, frame.buffer_mut());

    let nav = nav_layout(app);
    let height = inner.height as usize;
    let max_scroll = nav.total.saturating_sub(height);
    app.metrics.nav_area = area;
    app.metrics.nav_height = inner.height;
    app.metrics.nav_max_scroll = max_scroll;
    app.metrics.nav_scrollbar = false;
    app.metrics.story_rows = Rect::new(0, 0, 0, 0);
    app.metrics.variant_rows = Rect::new(0, 0, 0, 0);
    if inner.width == 0 || height == 0 {
        return;
    }
    if let Some(target) = app.pending_reveal.take() {
        reveal_row(app, target);
    }
    app.nav_scroll = app.nav_scroll.min(max_scroll);

    // 侧栏放不下全部条目时在右侧内列复用 VerticalBar：▲/▼ 常显，
    // 滚动位置用反色 thumb 标出；文字区让出一列，不越过边框。
    let scrollbar = if max_scroll > 0 && inner.width >= 2 {
        VerticalBar::new(inner.height, height, nav.total, app.nav_scroll)
    } else {
        None
    };
    app.metrics.nav_scrollbar = scrollbar.is_some();
    let content_width = inner
        .width
        .saturating_sub(u16::from(app.metrics.nav_scrollbar));

    let buf = frame.buffer_mut();
    let first = app.nav_scroll;
    let last = (first + height).min(nav.total);

    let story_end = last.min(nav.story_count);
    if first < story_end {
        app.metrics.story_rows =
            Rect::new(inner.x, inner.y, content_width, (story_end - first) as u16);
        app.metrics.story_first = first;
        for (index, story) in STORIES.iter().enumerate().take(story_end).skip(first) {
            let selected = index == app.story;
            let row = Rect::new(inner.x, inner.y + (index - first) as u16, content_width, 1);
            let count = format!(" {:>2} ", story.variants.len());
            nav_row(buf, row, selected, story.title, &count);
        }
    }

    if first <= nav.variant_title && nav.variant_title < last {
        let y = inner.y + (nav.variant_title - first) as u16;
        // 变体在窄屏上可能将当前 story 滚出视口，标题保留来源。
        let width = usize::from(content_width);
        let title = if app.story < first {
            let count = format!(" · {}", app.current().variants.len());
            let budget = width.saturating_sub(1 + count.width());
            format!(" {}{count}", truncate_to_width(app.current().title, budget))
        } else {
            truncate_to_width(" Variants", width)
        };
        let heading = Span::styled(title, normal_style().add_modifier(Modifier::BOLD));
        Line::from(heading).render(Rect::new(inner.x, y, content_width, 1), buf);
    }

    let variant_start = first.max(nav.variant_first);
    if variant_start < last {
        let variants = app.current().variants;
        app.metrics.variant_rows = Rect::new(
            inner.x,
            inner.y + (variant_start - first) as u16,
            content_width,
            (last - variant_start) as u16,
        );
        app.metrics.variant_first = variant_start - nav.variant_first;
        for virtual_row in variant_start..last {
            let index = virtual_row - nav.variant_first;
            let selected = index == app.variant;
            let row = Rect::new(
                inner.x,
                inner.y + (virtual_row - first) as u16,
                content_width,
                1,
            );
            nav_row(buf, row, selected, variants[index].key, "");
        }
    }

    if let Some(bar) = scrollbar {
        let bar_area = Rect::new(inner.right() - 1, inner.y, 1, inner.height);
        let styles = ScrollbarStyles::from_theme(theme());
        bar.paint(bar_area, buf, styles.thumb, styles.arrow);
    }
}

fn nav_row(buf: &mut Buffer, row: Rect, selected: bool, label: &str, count: &str) {
    let entry = peri_tui_components::list::ListRowStyles::filled(theme()).row(selected);
    if selected {
        buf.set_style(row, entry.label);
    }
    let width = usize::from(row.width).saturating_sub(3 + count.width());
    let label = truncate_to_width(label, width);
    let gap = width.saturating_sub(label.width());
    Line::from(vec![
        entry.prefix(),
        Span::styled(label, entry.label),
        Span::raw(" ".repeat(gap)),
        Span::styled(count, entry.detail),
    ])
    .render(row, buf);
}

fn draw_preview(frame: &mut ratatui::Frame, area: Rect, app: &mut App) {
    let story = app.current();
    let variant = app.current_variant();
    let sem = theme().semantic;
    let title = format!("{} · {}", story.title, variant.key);
    let title = truncate_to_width(&title, usize::from(area.width.saturating_sub(4)));
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(sem.border.default))
        .title(format!(" {title} "))
        .title_style(Style::new().fg(sem.accent).add_modifier(Modifier::BOLD));
    let inner = block.inner(area);
    let buf = frame.buffer_mut();
    block.render(area, buf);
    let note = truncate_to_width(variant.note, usize::from(inner.width.saturating_sub(2)));
    Line::styled(format!(" {note}"), muted_style()).render(inner, buf);
    let pad = u16::from(inner.width >= 38);
    let mut story_area = Rect::new(
        inner.x + pad,
        inner.y + 1,
        inner.width - pad * 2,
        inner.height - 1,
    );
    if let StoryState::TextArea {
        editor, focused, ..
    } = &app.state
    {
        story_area = crate::composer::draw(buf, story_area, *focused, &editor.text);
    }
    app.metrics.story_area = story_area;
    let focused = app.in_preview();
    render_story(&mut app.state, story_area, buf, focused);
    if app.state.interactive() && !focused {
        buf.set_style(story_area, Style::new().add_modifier(Modifier::DIM));
    }
}

fn draw_footer(frame: &mut ratatui::Frame, area: Rect, app: &App) {
    let buf = frame.buffer_mut();
    let sem = theme().semantic;
    buf.set_style(area, Style::new().bg(sem.surface.sunken));
    let variant = app.current_variant();
    let position = format!(" {}/{} ", app.variant + 1, app.current().variants.len());
    let hint = match &app.state {
        _ if app.state.modal() => "↑↓ choose · Enter apply · Esc close ",
        _ if app.in_preview() && app.expanded => "Tab focus · Esc split · Ctrl-C quit ",
        _ if app.in_preview() => "Tab focus · Esc sidebar · Ctrl-C quit ",
        _ if app.state.interactive() => "↑↓ Tab · Enter preview · q quit ",
        StoryState::TextArea { focused: true, .. } => "Ctrl-Z undo · Esc quit ",
        StoryState::TextArea { .. } => "↑↓ PgDn Tab · click to edit · q quit ",
        StoryState::Review(_) | StoryState::Activity(_) => "↑↓ PgDn · click title · q quit ",
        StoryState::Spinner(_) | StoryState::Overlay(_) => "q quit ",
        StoryState::Streaming(_) => "↑↓ PgDn · drag to seek · q quit ",
        StoryState::Chart { .. } | StoryState::Image(_) => "↑↓ PgDn · q quit ",
        _ => "↑↓ PgUp/PgDn Tab · wheel · q quit ",
    };
    let hint = if area.width < 60 && app.state.modal() {
        "Esc close "
    } else if area.width < 60 && app.in_preview() {
        if app.expanded {
            "Esc split "
        } else {
            "Esc sidebar "
        }
    } else if area.width < 60 && app.state.interactive() {
        "Enter preview "
    } else if area.width < 60 && hint.ends_with("q quit ") {
        "q quit "
    } else {
        hint
    };
    let budget = usize::from(area.width).saturating_sub(position.width() + hint.width() + 2);
    let path = format!("{}/{}", app.current().key, variant.key);
    let label = if path.width() <= budget {
        path
    } else {
        truncate_to_width(variant.key, budget)
    };
    Line::from(vec![
        Span::styled(
            position,
            Style::new()
                .fg(sem.model_accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {label}"), normal_style()),
    ])
    .render(area, buf);
    Paragraph::new(hint)
        .alignment(Alignment::Right)
        .style(muted_style())
        .render(area, buf);
}

fn row_index(rows: Rect, column: u16, row: u16) -> Option<usize> {
    if rows.width == 0 || rows.height == 0 {
        return None;
    }
    if column < rows.x || column >= rows.right() || row < rows.y || row >= rows.bottom() {
        return None;
    }
    Some((row - rows.y) as usize)
}

const NAV_WHEEL_ROWS: usize = 3;

fn handle_mouse(app: &mut App, mouse: MouseEvent) {
    // Never route through stale child rectangles below the minimum terminal size.
    if app.metrics.story_area.is_empty() {
        return;
    }
    // A dismissal on the sidebar must never also change stories.
    if app.state.modal() {
        handle_story_mouse(&mut app.state, &mouse, app.metrics.story_area);
        return;
    }
    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
        && row_index(app.metrics.toggle, mouse.column, mouse.row).is_some()
    {
        handle_resize(&mut app.state);
        app.expanded = !app.expanded;
        return;
    }
    // Stories 面板放不下全部条目时，滚轮移动面板内容。
    if crate::stories::rect_contains(app.metrics.nav_area, mouse.column, mouse.row) {
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                // 指针在侧栏内，预览只清除按下态、不会滚动；先转发拿到取消语义，
                // 否则被消费的滚轮会让文档按钮停在按下样式。
                handle_story_mouse(&mut app.state, &mouse, app.metrics.story_area);
                app.nav_scroll = if mouse.kind == MouseEventKind::ScrollUp {
                    app.nav_scroll.saturating_sub(NAV_WHEEL_ROWS)
                } else {
                    (app.nav_scroll + NAV_WHEEL_ROWS).min(app.metrics.nav_max_scroll)
                };
                return;
            }
            _ => {}
        }
    }
    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
        if let Some(offset) = row_index(app.metrics.story_rows, mouse.column, mouse.row) {
            app.select_story(app.metrics.story_first + offset);
            app.preview_focus = app.state.interactive();
            return;
        }
        if let Some(offset) = row_index(app.metrics.variant_rows, mouse.column, mouse.row) {
            app.select_variant(app.metrics.variant_first + offset);
            app.preview_focus = app.state.interactive();
            return;
        }
    }
    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
        && app.state.interactive()
        && app
            .metrics
            .story_area
            .contains((mouse.column, mouse.row).into())
    {
        app.preview_focus = true;
    }
    // 文档需要收到预览外的 Up 和点击；各 story 自己判断区域。
    handle_story_mouse(&mut app.state, &mouse, app.metrics.story_area);
}

/// Global quit keys and focused TextArea editing. Kept independent of the App
/// so input ownership is testable without sidebar state.
fn handle_key(state: &mut StoryState, key: KeyEvent) -> bool {
    if key.kind != KeyEventKind::Press {
        return false;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return true;
    }
    if key.code == KeyCode::Esc {
        return true;
    }
    if matches!(state, StoryState::TextArea { focused: true, .. }) {
        forward_textarea_key(state, key);
        return false;
    }
    key.code == KeyCode::Char('q')
}

/// Sidebar keyboard navigation: Up/Down move the selected story or variant,
/// PageUp/PageDown move by one viewport, and Tab switches focus between the
/// two sections. Focused TextArea editing, overlays and the expanded preview
/// keep their own key handling.
fn handle_app_key(app: &mut App, key: KeyEvent) -> bool {
    if key.kind == KeyEventKind::Release {
        return false;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return true;
    }
    if app.in_preview() {
        let modal = app.state.modal();
        if app.state.preview_key(key) || modal {
            return false;
        }
        if key.code == KeyCode::Esc {
            if app.expanded {
                handle_resize(&mut app.state);
            }
            app.expanded = false;
            app.preview_focus = false;
            return false;
        }
        // Keep unhandled preview arrows out of the sidebar.
        return key.code == KeyCode::Char('q') && key.modifiers.is_empty();
    }
    if app.state.interactive() && key.code == KeyCode::Enter {
        app.preview_focus = true;
        return false;
    }
    if handle_key(&mut app.state, key) {
        return true;
    }
    if key.kind != KeyEventKind::Press {
        return false;
    }
    if matches!(app.state, StoryState::TextArea { focused: true, .. })
        || matches!(app.state, StoryState::Overlay(_))
        || app.expanded
    {
        return false;
    }
    let plain = key.modifiers == KeyModifiers::NONE;
    let page = (app.metrics.nav_height as isize).max(1);
    match key.code {
        KeyCode::Up if plain => app.move_focus_selection(-1),
        KeyCode::Down if plain => app.move_focus_selection(1),
        KeyCode::PageUp if plain => app.move_focus_selection(-page),
        KeyCode::PageDown if plain => app.move_focus_selection(page),
        KeyCode::Tab if plain => app.toggle_nav_focus(),
        KeyCode::BackTab if plain || key.modifiers == KeyModifiers::SHIFT => app.toggle_nav_focus(),
        _ => {}
    }
    false
}

/// 终端尺寸变化后布局已重建：清掉按钮按下态，但保留选中 variant 与滚动位置。
fn handle_resize(state: &mut StoryState) {
    match state {
        StoryState::Document {
            pressed_button,
            h_drag,
            ..
        } => {
            *pressed_button = None;
            *h_drag = None;
        }
        StoryState::Scrollbar { grab, .. } => *grab = None,
        StoryState::Streaming(document) => document.cancel_press(),
        StoryState::Controls(view) => view.cancel_drag(),
        StoryState::Explorer(view) => view.cancel_drag(),
        _ => {}
    }
}

fn forward_textarea_key(state: &mut StoryState, key: KeyEvent) {
    let StoryState::TextArea { editor, .. } = state else {
        return;
    };
    // Preserve the standalone composer's shortcuts and logical-line navigation.
    match (key.code, key.modifiers) {
        (KeyCode::Char('a'), KeyModifiers::CONTROL) => editor.cursor_line_home(),
        (KeyCode::Tab, _) => editor.insert_str("    "),
        (KeyCode::Up, KeyModifiers::NONE) => {
            editor.cursor_line_up();
        }
        (KeyCode::Down, KeyModifiers::NONE) => {
            editor.cursor_line_down();
        }
        _ => {
            editor.edit_key(key, usize::MAX);
        }
    }
}

struct RestoreGuard;

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(
            stdout(),
            DisableMouseCapture,
            LeaveAlternateScreen,
            cursor::Show
        );
    }
}

pub(crate) fn run(start_story: usize, start_variant: usize) -> io::Result<()> {
    terminal::enable_raw_mode()?;
    // 守卫必须早于任何可能失败的终端操作：`execute!` 失败时也要恢复
    // raw mode 与备用屏，否则 shell 会停留在异常终端状态。
    let _guard = RestoreGuard;
    let mut out = stdout();
    execute!(out, EnterAlternateScreen, EnableMouseCapture, cursor::Hide)?;
    let backend = CrosstermBackend::new(out);
    let mut terminal = Terminal::new(backend)?;
    let mut app = App::start(start_story, start_variant);

    let no_color = std::env::var_os("NO_COLOR").is_some()
        || std::env::var_os("TERM").is_some_and(|value| value == "dumb");
    loop {
        // 动画进度由 wall clock 决定；每轮都推进，否则连续到达的鼠标事件会让
        // `poll` 一直返回 true，播放表停在原地。
        crate::stories::tick_at(&mut app.state, Instant::now());
        terminal.draw(|frame| {
            draw(frame, &mut app);
            if no_color {
                peri_tui_components::style::strip_buffer_colors(frame.buffer_mut());
            }
        })?;
        // 只有播放表或活动 spinner 才缩短轮询间隔；进度完全由 wall clock 决定。
        let timeout = if crate::stories::is_animating(&app.state) {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(200)
        };
        if !event::poll(timeout)? {
            continue;
        }
        match event::read()? {
            Event::Key(key) => {
                if handle_app_key(&mut app, key) {
                    break;
                }
            }
            Event::Mouse(mouse) => handle_mouse(&mut app, mouse),
            Event::Resize(..) => handle_resize(&mut app.state),
            _ => {}
        }
    }
    Ok(())
}

fn dump_buffer(app: &mut App, width: u16, height: u16) -> Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("in-memory terminal");
    terminal
        .draw(|frame| draw(frame, app))
        .expect("in-memory draw");
    terminal.backend().buffer().clone()
}

fn dump_screen(app: &mut App, width: u16, height: u16) -> String {
    let buffer = dump_buffer(app, width, height);
    let mut lines = Vec::with_capacity(buffer.area.height as usize);
    for y in 0..buffer.area.height {
        let mut line = String::new();
        let mut wide_cells = 0u16;
        for x in 0..buffer.area.width {
            if wide_cells > 0 {
                wide_cells -= 1;
                continue;
            }
            let symbol = buffer[(x, y)].symbol();
            line.push_str(symbol);
            wide_cells = UnicodeWidthStr::width(symbol).saturating_sub(1) as u16;
        }
        lines.push(line.trim_end().to_string());
    }
    lines.join("\n")
}

pub(crate) fn dump_one(story: usize, variant: usize, width: u16, height: u16) {
    let mut app = App::start(story, variant);
    println!("{}", dump_screen(&mut app, width, height));
}

pub(crate) fn dump_all(width: u16, height: u16) {
    for (story_index, story) in STORIES.iter().enumerate() {
        for (variant_index, variant) in story.variants.iter().enumerate() {
            println!(
                "=== {} / {} ({}/{}, {}/{}) ===\n",
                story.key,
                variant.key,
                story_index + 1,
                STORIES.len(),
                variant_index + 1,
                story.variants.len()
            );
            dump_one(story_index, variant_index, width, height);
            if variant_index + 1 < story.variants.len() {
                println!();
            }
        }
    }
}

#[cfg(test)]
#[path = "layout_test.rs"]
mod layout_tests;

#[cfg(test)]
#[path = "app_test.rs"]
mod tests;
