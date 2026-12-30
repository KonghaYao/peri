//! Tree adapted from vercel-labs/tui (908ff8e). Nodes have stable, unique values.
//! Selection survives folding, while the keyboard highlight follows the visible ancestor.

use std::collections::HashSet;

use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use crate::choice::Listbox;
use crate::list::ListRowStyles;
use crate::scroll_area::ScrollArea;
use crate::text::truncate_to_width;

#[derive(Debug, Clone, Copy)]
pub struct TreeItem<'a> {
    pub value: &'a str,
    pub label: &'a str,
    pub children: &'a [Self],
    pub disabled: bool,
}

impl<'a> TreeItem<'a> {
    #[must_use]
    pub const fn leaf(value: &'a str, label: &'a str) -> Self {
        Self::branch(value, label, &[])
    }

    #[must_use]
    pub const fn branch(value: &'a str, label: &'a str, children: &'a [Self]) -> Self {
        Self {
            value,
            label,
            children,
            disabled: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TreeRow<'a> {
    pub item: &'a TreeItem<'a>,
    pub depth: usize,
    /// Row index in the same flattened slice.
    pub parent: Option<usize>,
    pub expanded: bool,
}

impl<'a> TreeRow<'a> {
    #[must_use]
    pub fn label(&self) -> &'a str {
        if self.item.label.is_empty() {
            self.item.value
        } else {
            self.item.label
        }
    }

    fn indent(&self, width: u16) -> usize {
        self.depth
            .saturating_mul(2)
            .min(usize::from(width.saturating_sub(3)))
    }
}

/// Depth-first, skipping repeated IDs so cycles cannot hang a frame.
#[must_use]
pub fn flatten_tree<'a>(items: &'a [TreeItem<'a>], expanded: &HashSet<&str>) -> Vec<TreeRow<'a>> {
    let mut stack = vec![(items.iter(), None)];
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    while let Some((items, parent)) = stack.last_mut() {
        let Some(item) = items.next() else {
            stack.pop();
            continue;
        };
        if !seen.insert(item.value) {
            continue;
        }
        let parent = *parent;
        let expanded = !item.children.is_empty() && expanded.contains(item.value);
        rows.push(TreeRow {
            item,
            parent,
            depth: stack.len() - 1,
            expanded,
        });
        if expanded {
            stack.push((item.children.iter(), Some(rows.len() - 1)));
        }
    }
    rows
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeEvent<'a> {
    Ignored,
    Handled,
    Selected(&'a str),
}

/// Borrowed forest with independent expansion, highlight, selection and wheel state.
#[derive(Debug, Clone)]
pub struct Tree<'a> {
    items: &'a [TreeItem<'a>],
    expanded: HashSet<&'a str>,
    rows: Vec<TreeRow<'a>>,
    // Listbox navigates only enabled rows. The scroll area counts every painted row.
    enabled: Vec<usize>,
    labels: Vec<&'a str>,
    nav: Listbox,
    selected: Option<&'a str>,
    scroll: ScrollArea,
    painted: bool,
}

impl<'a> Tree<'a> {
    #[must_use]
    pub fn new(items: &'a [TreeItem<'a>], expanded: &[&'a str]) -> Self {
        let mut tree = Self {
            items,
            expanded: expanded.iter().copied().collect(),
            rows: Vec::new(),
            enabled: Vec::new(),
            labels: Vec::new(),
            nav: Listbox::default(),
            selected: None,
            scroll: ScrollArea::default(),
            painted: false,
        };
        tree.rebuild();
        tree
    }

    fn rebuild(&mut self) {
        self.rows = flatten_tree(self.items, &self.expanded);
        self.enabled.clear();
        self.labels.clear();
        for (index, row) in self.rows.iter().enumerate() {
            if !row.item.disabled {
                self.enabled.push(index);
                self.labels.push(row.label());
            }
        }
        self.painted = false;
        self.scroll.cancel_drag();
    }

    #[must_use]
    pub fn rows(&self) -> &[TreeRow<'a>] {
        &self.rows
    }

    #[must_use]
    pub fn offset(&self) -> usize {
        self.scroll.offset()
    }

    #[must_use]
    pub fn selected(&self) -> Option<&'a str> {
        self.selected
    }

    fn index(&self) -> Option<usize> {
        self.enabled.get(self.nav.highlighted()).copied()
    }

    #[must_use]
    pub fn current(&self) -> Option<TreeRow<'a>> {
        self.index().map(|i| self.rows[i])
    }

    pub fn highlight(&mut self, value: &str) -> bool {
        let Some(pos) = self
            .enabled
            .iter()
            .position(|&i| self.rows[i].item.value == value)
        else {
            return false;
        };
        self.nav.highlight(pos);
        self.scroll.reveal(self.enabled[pos]);
        true
    }

    /// Change one visible branch, preserving the highlight by value across row shifts.
    pub fn set_expanded(&mut self, value: &str, open: bool) -> bool {
        let Some(row) = self.rows.iter().find(|row| row.item.value == value) else {
            return false;
        };
        if row.item.disabled || row.item.children.is_empty() || row.expanded == open {
            return false;
        }
        let branch = row.item.value;
        if open {
            self.expanded.insert(branch);
        } else {
            self.expanded.remove(branch);
        }
        let previous = self.current().map(|row| row.item.value);
        self.rebuild();
        if !previous.is_some_and(|id| self.highlight(id)) {
            self.highlight(branch);
        }
        true
    }

    fn select(&mut self, value: &'a str) -> TreeEvent<'a> {
        self.highlight(value);
        self.selected = Some(value);
        TreeEvent::Selected(value)
    }

    pub fn key(&mut self, key: KeyEvent) -> TreeEvent<'a> {
        let Some(index) = self.index() else {
            return TreeEvent::Ignored;
        };
        if key.kind == KeyEventKind::Release {
            return TreeEvent::Ignored;
        }
        let row = self.rows[index];
        match key.code {
            KeyCode::Left | KeyCode::Right if key.modifiers.is_empty() => {
                if key.code == KeyCode::Left {
                    if row.expanded {
                        self.set_expanded(row.item.value, false);
                    } else if let Some(parent) = row.parent {
                        self.highlight(self.rows[parent].item.value);
                    }
                } else if !row.expanded {
                    self.set_expanded(row.item.value, true);
                } else if let Some(child) = self.rows[index + 1..]
                    .iter()
                    .take_while(|child| child.depth > row.depth)
                    .find(|child| child.parent == Some(index) && !child.item.disabled)
                {
                    self.highlight(child.item.value);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') if key.modifiers.is_empty() => {
                return self.select(row.item.value);
            }
            _ if self.nav.key(&self.labels, key) => {
                if let Some(index) = self.index() {
                    self.scroll.reveal(index);
                }
            }
            _ => return TreeEvent::Ignored,
        }
        TreeEvent::Handled
    }

    pub fn cancel_drag(&mut self) {
        self.scroll.cancel_drag();
    }

    /// The disclosure arrow toggles a branch, while the rest of a row selects it.
    pub fn mouse(&mut self, event: MouseEvent) -> TreeEvent<'a> {
        if !self.painted {
            return TreeEvent::Ignored;
        }
        if self.scroll.mouse(event) {
            return TreeEvent::Handled;
        }
        if event.kind != MouseEventKind::Down(MouseButton::Left) {
            return TreeEvent::Ignored;
        }
        let Some(index) = self.scroll.row_at(event.column, event.row) else {
            return TreeEvent::Ignored;
        };
        let row = self.rows[index];
        if row.item.disabled {
            return TreeEvent::Ignored;
        }
        let view = self.scroll.viewport();
        let column = usize::from(event.column - view.x);
        if !row.item.children.is_empty() && column == row.indent(view.width) {
            self.set_expanded(row.item.value, !row.expanded);
            TreeEvent::Handled
        } else {
            self.select(row.item.value)
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &ThemeDefinition, focused: bool) {
        let area = area.intersection(buf.area);
        let current = self.index();
        if area.height != self.scroll.viewport().height
            && let Some(index) = current
        {
            self.scroll.reveal(index);
        }
        self.nav.viewport(self.labels.len(), area);
        self.painted = true;
        let styles = ListRowStyles::filled(theme);
        self.scroll
            .render_rows(area, buf, self.rows.len(), theme, |index, rect, buf| {
                let row = self.rows[index];
                let indent = row.indent(rect.width);
                let marker = if row.item.children.is_empty() {
                    "  "
                } else if row.expanded {
                    "▾ "
                } else {
                    "▸ "
                };
                let label = truncate_to_width(
                    row.label(),
                    usize::from(rect.width).saturating_sub(indent + 2),
                );
                let active = current == Some(index);
                let mut style = styles.row(active && focused).label;
                if row.item.disabled {
                    style = Style::new().fg(theme.semantic.text.dim);
                } else if active || self.selected == Some(row.item.value) {
                    style = style.add_modifier(Modifier::BOLD);
                    if !active || !focused {
                        style = style.fg(theme.semantic.accent);
                    }
                }
                buf.set_style(rect, style);
                let marker_style = if row.item.disabled {
                    style
                } else {
                    style.fg(theme.semantic.accent)
                };
                Line::from(vec![
                    Span::raw(" ".repeat(indent)),
                    Span::styled(marker, marker_style),
                    Span::styled(label, style),
                ])
                .render(rect, buf);
            });
    }
}

#[cfg(test)]
#[path = "tree_test.rs"]
mod tests;
