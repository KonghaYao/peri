//! Inline Edit / Write previews using the host's default diff budget.

use peri_tui_components::diff::{DiffBlock, DiffBudget, DiffHunkLineKind, parse_unified_diff};
use peri_tui_components::scrollbar::bounded_offset;
use peri_tui_components::text::truncate_to_width;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use unicode_width::UnicodeWidthStr;

use super::{StoryState, Variant, WHEEL_ROWS, rect_contains, theme};

const EDIT: &str = r#"--- a/src/title.rs
+++ b/src/title.rs
@@ -24,4 +24,5 @@
 fn title(name: &str, width: usize) -> String {
-    let end = name.len().min(width);
-    name[..end].to_string()
+    let name = name.trim();
+    let label = if name.is_empty() { "新会话" } else { name };
+    truncate_to_width(label, width)
 }
"#;

const NEW_FILE: &str = "--- /dev/null
+++ b/locales/zh-CN/session.ftl
@@ -0,0 +1,9 @@
+session-new = 新建会话
+session-open = 打开会话
+session-rename = 重命名
+session-resume = 继续上次对话
+session-close = 关闭会话
+session-restore = 正在恢复会话，请稍候…
+session-export = 导出
+session-empty = 暂无会话
+session-retry = 重试
";

const MULTI_HUNK: &str = "--- a/src/preview.rs
+++ b/src/preview.rs
@@ -18,5 +18,5 @@
 impl Preview {
     fn resize(&mut self, height: usize) {
-        self.offset = 0;
+        self.offset = self.offset.min(self.rows.saturating_sub(height));
     }
 }
@@ -63,2 +63,2 @@
-    preview.resize(12);
-    assert_eq!(preview.offset, 0);
+    preview.resize(18);
+    assert_eq!(preview.offset, 2);
";

pub(super) const VARIANTS: &[Variant] = &[
    Variant {
        key: "edit",
        note: "Click the file to fold the diff · wheel to scroll",
        initial: || review(EDIT),
    },
    Variant {
        key: "new-file",
        note: "Write previews the first six lines · click the file to fold",
        initial: || review(NEW_FILE),
    },
    Variant {
        key: "multi-hunk",
        note: "First hunk only · totals include every change",
        initial: || review(MULTI_HUNK),
    },
];

pub(crate) struct ReviewState {
    diff: DiffBlock,
    folded: bool,
    scroll: usize,
    max_scroll: usize,
}

fn review(source: &str) -> StoryState {
    StoryState::Review(ReviewState {
        diff: parse_unified_diff(source, None, &DiffBudget::default())
            .expect("review fixture must be a unified diff"),
        folded: false,
        scroll: 0,
        max_scroll: 0,
    })
}

pub(super) fn render(state: &mut ReviewState, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let sem = theme().semantic;
    let dim = Style::new().fg(sem.text.muted);
    let diff = &state.diff;
    let counts = match (diff.adds, diff.dels) {
        (adds, 0) => format!(" +{adds}"),
        (0, dels) => format!(" −{dels}"),
        (adds, dels) => format!(" +{adds} −{dels}"),
    };
    let marker = if state.folded { "▸ " } else { "▾ " };
    let width = usize::from(area.width);
    let path = truncate_to_width(
        &diff.path,
        width.saturating_sub(marker.width() + counts.width()),
    );
    Line::from(vec![
        Span::styled(marker, Style::new().fg(sem.status.success)),
        Span::styled(path, Style::new().fg(sem.syntax.path)),
        Span::styled(counts, dim),
    ])
    .render(area, buf);
    if state.folded || area.height == 1 {
        return;
    }

    let hunk = &diff.hunks[0];
    let mut lines = vec![Line::styled(
        format!("  @@ {} {} @@", hunk.old_range, hunk.new_range),
        Style::new().fg(sem.diff.hunk),
    )];
    // The TUI drops line numbers below 60 columns before clipping code.
    for row in &hunk.lines {
        let (number, sign, color, bg) = match row.kind {
            DiffHunkLineKind::Add => (row.new_no, "+ ", sem.diff.add, sem.diff.add_bg),
            DiffHunkLineKind::Del => (row.old_no, "- ", sem.diff.remove, sem.diff.remove_bg),
            DiffHunkLineKind::Context => (row.old_no, "  ", sem.text.muted, sem.surface.sunken),
        };
        let code = Style::new().fg(sem.text.primary).bg(bg);
        let gutter = number
            .filter(|_| width >= 60)
            .map_or_else(String::new, |n| format!("{n:>4} "));
        let budget = width.saturating_sub(2 + gutter.width() + sign.width());
        let text = truncate_to_width(&row.text, budget);
        let padding = budget.saturating_sub(text.width());
        lines.push(Line::from(vec![
            Span::styled("│ ", dim),
            Span::styled(gutter, code.fg(sem.text.muted)),
            Span::styled(sign, code.fg(color)),
            Span::styled(text, code),
            Span::styled(" ".repeat(padding), code),
        ]));
    }
    let remaining = hunk.truncated_lines + diff.more_change_lines;
    if remaining > 0 {
        lines.push(Line::styled(format!("  … +{remaining} more lines"), dim));
    }

    // Pin the clickable header even when a short viewport scrolls to the end.
    let body = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height - 1,
    );
    state.max_scroll = lines.len().saturating_sub(usize::from(body.height));
    state.scroll = state.scroll.min(state.max_scroll);
    Paragraph::new(lines)
        .scroll((state.scroll as u16, 0))
        .render(body, buf);
}

pub(super) fn mouse(state: &mut ReviewState, mouse: &MouseEvent, area: Rect) -> bool {
    if !rect_contains(area, mouse.column, mouse.row) {
        return false;
    }
    if mouse.kind == MouseEventKind::Down(MouseButton::Left) && mouse.row == area.y {
        state.folded = !state.folded;
        return true;
    }
    if state.folded || area.height <= 1 {
        return false;
    }
    let delta = match mouse.kind {
        MouseEventKind::ScrollUp => -(WHEEL_ROWS as i32),
        MouseEventKind::ScrollDown => WHEEL_ROWS as i32,
        _ => return false,
    };
    state.scroll = bounded_offset(state.scroll, delta, state.max_scroll);
    true
}

#[cfg(test)]
#[path = "review_test.rs"]
mod tests;
