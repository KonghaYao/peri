//! File explorer after vercel-labs/tui examples/disk.ts (908ff8e).
//! The sample is fixed at compile time. No directory scans or runtime file access.

use peri_theme::bridge::ThemeDefinitionExt;
use peri_tui_components::button::{Button, ButtonChrome, ButtonState, ButtonTone};
use peri_tui_components::markdown::{
    MarkdownRenderCache, MarkdownSegment, parse_markdown_terminal_with_colors, wrap_styled_line,
};
use peri_tui_components::scroll_area::ScrollArea;
use peri_tui_components::text::truncate_to_width;
use peri_tui_components::tree::{Tree, TreeEvent, TreeItem};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use super::{StoryState, Variant, accent_style, muted_style, normal_style, theme};

pub(crate) const VARIANTS: &[Variant] = &[
    Variant {
        key: "disk",
        note: "Browse the source tree · click a triangle to fold · Tab changes pane",
        initial: || preview("src"),
    },
    Variant {
        key: "source",
        note: "Select a file · wheel to read · drag across text to select",
        initial: || preview("src/markdown/heading.rs"),
    },
    Variant {
        key: "tail",
        note: "Append sample events with + · scroll up to pause · End resumes",
        initial: || preview(LOG),
    },
];

const LOG: &str = "preview.log";

// One inventory supplies tree paths, exact byte counts and the source preview.
macro_rules! inventory {
    ($($folder:literal => [$($child:literal),+]),+ ; $($file:literal),+) => {
        const ROOTS: &[TreeItem<'_>] = &[
            TreeItem::branch("src", "src", &[
                $(TreeItem::branch(concat!("src/", $folder), $folder, &[
                    $(TreeItem::leaf(concat!("src/", $folder, "/", $child), $child)),+
                ])),+,
                $(TreeItem::leaf(concat!("src/", $file), $file)),+
            ]),
            TreeItem::leaf(LOG, LOG),
        ];
        const FILES: &[(&str, &str)] = &[
            $($((concat!("src/", $folder, "/", $child), include_str!(concat!("../../../", $folder, "/", $child)))),+),+,
            $((concat!("src/", $file), include_str!(concat!("../../../", $file)))),+
        ];
    };
}

inventory!(
    "markdown" => ["boundary.rs", "heading.rs", "list.rs", "metrics.rs", "safety.rs", "types.rs"],
    "textarea" => ["history.rs", "mod.rs", "text_area.rs", "word.rs"];
    "activity.rs", "button.rs", "form.rs", "history.rs", "lib.rs", "list.rs", "shimmer.rs", "spinner.rs", "style.rs", "tabs.rs"
);

pub(crate) struct Preview {
    tree: Tree<'static>,
    reader: ScrollArea,
    reading: bool,
    tree_area: Rect,
    read_area: Rect,
    append: Rect,
    content: Vec<Line<'static>>,
    document: Option<(&'static str, u16)>,
    events: usize,
}

fn preview(id: &'static str) -> StoryState {
    let mut tree = Tree::new(ROOTS, &["src", "src/markdown", "src/textarea"]);
    tree.highlight(id);
    StoryState::Explorer(Box::new(Preview {
        tree,
        reader: ScrollArea::default(),
        reading: id == LOG,
        tree_area: Rect::default(),
        read_area: Rect::default(),
        append: Rect::default(),
        content: Vec::new(),
        document: None,
        events: 96,
    }))
}

impl Preview {
    fn path(&self) -> &'static str {
        self.tree.current().map_or("src", |row| row.item.value)
    }

    pub(crate) fn cancel_drag(&mut self) {
        self.tree.cancel_drag();
        self.reader.cancel_drag();
    }

    fn on_tree(&mut self, event: TreeEvent<'_>) -> bool {
        if let TreeEvent::Selected(id) = event
            && let Some(node) = self.tree.current()
        {
            if node.item.children.is_empty() {
                self.reading = true;
            } else {
                self.tree.set_expanded(id, !node.expanded);
            }
        }
        event != TreeEvent::Ignored
    }

    pub(crate) fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        match key.code {
            KeyCode::Esc => false,
            KeyCode::Tab | KeyCode::BackTab if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                self.reading = !self.reading;
                true
            }
            KeyCode::Char('+') if self.path() == LOG => {
                self.events = self.events.saturating_add(1);
                true
            }
            _ if self.reading => self.reader.key(key),
            _ => {
                let event = self.tree.key(key);
                self.on_tree(event)
            }
        }
    }

    pub(crate) fn mouse(&mut self, event: MouseEvent) -> bool {
        let point = (event.column, event.row).into();
        let pressed = event.kind == MouseEventKind::Down(MouseButton::Left);
        if pressed {
            self.cancel_drag();
            if self.append.contains(point) {
                self.events = self.events.saturating_add(1);
                return true;
            }
            if self.tree_area.contains(point) {
                self.reading = false;
            } else if self.read_area.contains(point) {
                self.reading = true;
            }
        }
        let tree = self.tree.mouse(event);
        let reader = self.reader.mouse(event);
        self.on_tree(tree) || reader || (pressed && self.read_area.contains(point))
    }

    pub(crate) fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let [tree, reader] = if area.width < 48 {
            // Keep both panes reachable by mouse even in a narrow split preview.
            Layout::vertical([Constraint::Percentage(45), Constraint::Min(0)]).areas(area)
        } else {
            Layout::horizontal([
                Constraint::Length((area.width / 3).clamp(18, 32)),
                Constraint::Min(0),
            ])
            .areas(area)
        };
        self.tree_area = tree;
        self.read_area = reader;
        self.append = Rect::default();
        let [head, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(tree);
        heading(" Files", !self.reading, head, buf);
        self.tree.render(body, buf, theme(), !self.reading);

        let path = self.path();
        let [head, body, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(reader);
        buf.set_style(reader, Style::new().bg(theme().semantic.surface.sunken));
        heading(&format!(" {path}"), self.reading, head, buf);
        // Reserve room for the bar before wrapping. Scrolling a document never re-parses it.
        let width = body.width.saturating_sub(1).max(1);
        let doc = (path, width);
        if self.document != Some(doc) {
            if self.document.is_none_or(|last| last.0 != path) {
                self.reader = ScrollArea::default();
            }
            self.reader.clear_selection();
            self.reader.options.selectable = true;
            self.reader.options.stick_to_end = path == LOG;
            self.content = if path == LOG {
                Vec::new()
            } else if let Some((_, source)) = FILES.iter().find(|(file, _)| *file == path) {
                source_lines(source, usize::from(width))
            } else {
                usage(path, usize::from(width))
            };
            self.document = Some(doc);
        }
        let total = if path == LOG {
            self.reader
                .render_rows(body, buf, self.events, theme(), |index, rect, buf| {
                    event_line(index).render(rect, buf);
                });
            self.events
        } else {
            self.reader.render_lines(body, buf, &self.content, theme());
            self.content.len()
        };
        let start = self.reader.offset();
        let end = start.saturating_add(usize::from(body.height)).min(total);
        let status = if path == LOG {
            let add = Button::new(
                "+ append",
                ButtonChrome::Bracketed { padded: false },
                ButtonTone::Primary,
                ButtonState::Normal,
            );
            if !foot.is_empty() && foot.width >= add.width() {
                self.append = Rect::new(foot.right() - add.width(), foot.y, add.width(), 1);
                add.render(buf, self.append, theme());
            }
            if start == self.reader.max_offset() {
                "● Following"
            } else {
                "Ⅱ Paused"
            }
        } else if self.reader.has_selection() {
            "Selected"
        } else if path.ends_with(".rs") {
            "Rust"
        } else {
            "Disk usage"
        };
        let available = Rect {
            width: foot.width.saturating_sub(self.append.width),
            ..foot
        };
        let mut footer = Line::styled(format!(" {status} "), accent_style());
        let range = format!(" {}–{end} / {total}", start.saturating_add(1));
        if footer.width() + range.width() < usize::from(available.width) {
            footer.push_span(Span::styled(range, muted_style()));
        }
        footer.render(available, buf);
    }
}

fn heading(text: &str, active: bool, area: Rect, buf: &mut Buffer) {
    let style = if active {
        accent_style()
    } else {
        normal_style()
    }
    .add_modifier(Modifier::BOLD);
    buf.set_style(area, Style::new().bg(theme().semantic.surface.raised));
    Line::styled(truncate_to_width(text, usize::from(area.width)), style).render(area, buf);
}

fn usage(dir: &str, width: usize) -> Vec<Line<'static>> {
    let prefix = format!("{dir}/");
    let mut files = FILES
        .iter()
        .filter_map(|(path, source)| path.strip_prefix(&prefix).map(|name| (name, source.len())))
        .collect::<Vec<_>>();
    files.sort_by_key(|&(_, size)| std::cmp::Reverse(size));
    let total: usize = files.iter().map(|(_, size)| size).sum();
    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                format!(" {:.1} KiB", total as f64 / 1024.),
                normal_style().add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  ·  {} files", files.len()), muted_style()),
        ]),
        Line::default(),
    ];
    let sem = theme().semantic;
    let name_width = width.saturating_sub(11).min((width / 2).max(14));
    let track = width.saturating_sub(name_width + 11);
    let max = files.first().map_or(1, |f| f.1.max(1));
    for (path, size) in files {
        let name = truncate_to_width(path, name_width);
        let gap = " ".repeat(name_width.saturating_sub(name.width()));
        let color = match path.split_once('/') {
            Some(("markdown", _)) => sem.status.running,
            Some(("textarea", _)) => sem.status.success,
            _ => sem.accent,
        };
        let filled = (size * track).div_ceil(max);
        lines.push(Line::from(vec![
            Span::styled(format!(" {name}{gap} "), normal_style()),
            Span::styled("━".repeat(filled), Style::new().fg(color)),
            Span::styled(
                "─".repeat(track - filled),
                Style::new().fg(sem.border.default),
            ),
            Span::styled(format!(" {:>4.1} KiB", size as f64 / 1024.), muted_style()),
        ]));
    }
    lines
}

fn source_lines(source: &str, width: usize) -> Vec<Line<'static>> {
    let rendered = parse_markdown_terminal_with_colors(
        theme().into(),
        &format!("```rust\n{source}\n```"),
        width,
        theme().to_palette(),
        theme().component.markdown.text,
        &mut MarkdownRenderCache::default(),
    );
    let mut lines = Vec::new();
    for segment in rendered.segments() {
        if let MarkdownSegment::Text(code) = segment {
            for line in code {
                lines.extend(wrap_styled_line(line, width));
            }
        }
    }
    lines
}

fn event_line(index: usize) -> Line<'static> {
    let sem = theme().semantic;
    let path = FILES[index % FILES.len()].0;
    let (verb, style) = match index % 7 {
        0 => ("watch", sem.status.running),
        3 => ("cache", sem.status.warning),
        _ => ("built", sem.status.success),
    };
    Line::from(vec![
        Span::styled(format!(" {:>4}  ", index + 1), muted_style()),
        Span::styled(format!("{verb}  "), Style::new().fg(style)),
        Span::styled(path, normal_style()),
    ])
}

#[cfg(test)]
#[path = "explorer_test.rs"]
mod tests;
