//! Adapted from vercel-labs/tui @ 908ff8e (Apache-2.0) for Peri.
//! Keyboard and pointer choices with a single row model for lists, groups and popups.
//! Indices refer to the host's item order. Reset or remap selection when reordering items.

mod ranges;
mod select;
pub use select::Select;

use self::ranges::Ranges;
use std::time::{Duration, Instant};

use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use crate::button::{ButtonChrome, ButtonSpec, ButtonState, ButtonTone, button_visual};
use crate::list::{ListMetrics, ListRowStyles, ListViewport};
use crate::list_nav::{
    clamp_selection, cycle_next, cycle_previous, next_selection, previous_selection,
};
use crate::text::truncate_to_width;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoiceKind {
    /// Enter, Space or a click commits the highlighted row.
    #[default]
    Manual,
    /// Selection follows the highlight.
    Automatic,
    /// Like Manual, but activation toggles membership.
    Multiple,
    CheckboxGroup,
    /// Automatic selection with horizontal as well as vertical arrows.
    RadioGroup,
}

impl ChoiceKind {
    /// Prefix for a custom (e.g. wrapped) option row, including its label gap.
    #[must_use]
    pub fn prefix(self, checked: bool) -> &'static str {
        match (self, checked) {
            (Self::CheckboxGroup, true) => "◼ ",
            (Self::CheckboxGroup, false) => "◻ ",
            (Self::RadioGroup, true) => "◉ ",
            (Self::RadioGroup, false) => "○ ",
            _ => "",
        }
    }

    fn follows(self) -> bool {
        matches!(self, Self::Automatic | Self::RadioGroup)
    }

    fn multiple(self) -> bool {
        matches!(self, Self::Multiple | Self::CheckboxGroup)
    }
}

/// One value of an inline choice row. The host owns navigation and activation.
#[must_use]
pub fn segment(
    label: &str,
    selected: bool,
    tone: ButtonTone,
    state: ButtonState,
    theme: &ThemeDefinition,
) -> Span<'static> {
    if !selected {
        return Span::styled(
            format!(" {label}"),
            Style::new().fg(theme.semantic.text.muted),
        );
    }
    let visual = button_visual(
        ButtonSpec {
            label,
            chrome: ButtonChrome::Filled,
            tone,
            state,
        },
        theme,
    );
    Span::styled(visual.text, visual.style)
}

#[derive(Debug, Default, Clone)]
pub struct Listbox {
    kind: ChoiceKind,
    highlighted: usize,
    selected: Ranges,
    anchor: Option<usize>,
    drawn_count: usize,
    area: Rect,
    start: usize,
    wheel_offset: Option<usize>,
    stop_at_ends: bool,
    prefix: String,
    typed_at: Option<Instant>,
    pub disabled: bool,
}

impl Listbox {
    #[must_use]
    pub fn new(kind: ChoiceKind, selected: impl IntoIterator<Item = usize>) -> Self {
        let mut choices = Ranges::default();
        for index in selected {
            choices.insert(index..index.saturating_add(1));
            if !kind.multiple() {
                break;
            }
        }
        let highlighted = choices.iter().next().unwrap_or_default();
        Self {
            kind,
            highlighted,
            selected: choices,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn automatic(index: usize) -> Self {
        Self::new(ChoiceKind::Automatic, [index])
    }

    #[must_use]
    pub fn with_loop(mut self, enabled: bool) -> Self {
        self.stop_at_ends = !enabled;
        self
    }

    #[must_use]
    pub fn highlighted(&self) -> usize {
        self.highlighted
    }

    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        self.selections().next()
    }

    /// Checked indices in display order.
    pub fn selections(&self) -> impl Iterator<Item = usize> + '_ {
        self.selected.iter()
    }

    #[must_use]
    pub fn is_selected(&self, index: usize) -> bool {
        self.selected.contains(index)
    }

    fn extend_to(&mut self, index: usize) {
        let anchor = *self.anchor.get_or_insert(self.highlighted);
        self.selected.extend_to(anchor, index);
        self.highlight(index);
    }

    pub fn highlight(&mut self, index: usize) {
        self.highlighted = index;
        self.wheel_offset = None;
        if self.kind.follows() && self.selected() != Some(index) {
            self.selected.select_only(index);
        }
    }

    fn activate(&mut self, index: usize) {
        self.highlight(index);
        if self.kind.multiple() {
            self.anchor = Some(index);
            self.selected.toggle(index);
        } else if !self.kind.follows() {
            self.selected.select_only(index);
        }
    }

    fn reconcile(&mut self, count: usize) {
        self.selected.truncate(count);
        self.anchor = self.anchor.filter(|&index| index < count);
        self.highlighted = clamp_selection(self.highlighted, count);
        if self.kind.follows() && count != 0 && self.selected().is_none() {
            self.selected.select_only(self.highlighted);
        }
    }

    /// Save the hit region when drawing custom rows. Pass only the data rows.
    pub fn viewport(&mut self, count: usize, area: Rect) -> ListViewport {
        self.reconcile(count);
        self.area = area;
        self.drawn_count = count;
        let mut view = ListViewport::for_content_rows(
            area.height,
            ListMetrics::new(0, 1, 0),
            count,
            self.highlighted,
        );
        if let Some(offset) = &mut self.wheel_offset {
            *offset = (*offset).min(count.saturating_sub(view.visible_items));
            view.scroll_start = *offset;
        }
        self.start = view.scroll_start;
        view
    }

    /// Draw the default single-line rows, clipping labels by terminal width.
    pub fn render(
        &mut self,
        items: &[&str],
        area: Rect,
        buf: &mut Buffer,
        theme: &ThemeDefinition,
        focused: bool,
    ) {
        let area = area.intersection(buf.area);
        let view = self.viewport(items.len(), area);
        let rows = ListRowStyles::filled(theme);
        let muted = Style::new().fg(theme.semantic.text.dim);
        for ((i, &label), row) in view.window(items).zip(area.rows()) {
            let focus = !self.disabled && focused && i == self.highlighted;
            let checked = self.is_selected(i);
            let style = if self.disabled {
                muted
            } else {
                rows.row(focus).label
            };
            let mark = if checked && !self.disabled {
                style.fg(theme.semantic.accent)
            } else {
                style.fg(theme.semantic.text.muted)
            };
            let prefix = self.kind.prefix(checked);
            let suffix = if prefix.is_empty() && checked {
                " ✓"
            } else {
                ""
            };
            let budget = usize::from(row.width).saturating_sub(prefix.width() + suffix.width());
            let label = truncate_to_width(label, budget);
            buf.set_style(row, style);
            Line::from(vec![Span::styled(prefix, mark), Span::styled(label, style)])
                .render(row, buf);
            if !suffix.is_empty() && usize::from(row.width) >= suffix.width() {
                buf.set_string(row.right() - suffix.width() as u16, row.y, suffix, mark);
            }
        }
    }

    /// Keyboard handling for custom rows without typeahead.
    pub fn navigate(&mut self, count: usize, key: KeyEvent) -> bool {
        let extend = self.kind == ChoiceKind::Multiple && key.modifiers == KeyModifiers::SHIFT;
        if self.disabled
            || count == 0
            || key.kind == KeyEventKind::Release
            || (!extend && !key.modifiers.is_empty())
        {
            return false;
        }
        self.reconcile(count);
        let current = self.highlighted;
        let page = usize::from(self.area.height).max(1);
        let radio = self.kind == ChoiceKind::RadioGroup;
        let target = match key.code {
            KeyCode::Left | KeyCode::Right if !radio => return false,
            KeyCode::Up | KeyCode::Left if self.stop_at_ends => previous_selection(current),
            KeyCode::Down | KeyCode::Right if self.stop_at_ends => next_selection(current, count),
            KeyCode::Up | KeyCode::Left => cycle_previous(current, count),
            KeyCode::Down | KeyCode::Right => cycle_next(current, count),
            KeyCode::Home => 0,
            KeyCode::End => count - 1,
            KeyCode::PageDown => current.saturating_add(page).min(count - 1),
            KeyCode::PageUp => current.saturating_sub(page),
            KeyCode::Enter | KeyCode::Char(' ') if !extend => {
                self.activate(current);
                self.prefix.clear();
                return true;
            }
            _ => return false,
        };
        self.prefix.clear();
        if extend {
            self.extend_to(target);
        } else {
            self.highlight(target);
        }
        true
    }

    /// Arrow navigation plus prefix matching. Repeated letters cycle through matches.
    pub fn key(&mut self, items: &[&str], key: KeyEvent) -> bool {
        if self.navigate(items.len(), key) {
            return true;
        }
        let KeyCode::Char(ch) = key.code else {
            return false;
        };
        if self.disabled
            || items.is_empty()
            || key.kind == KeyEventKind::Release
            || !(key.modifiers - KeyModifiers::SHIFT).is_empty()
            || ch.is_whitespace()
        {
            return false;
        }
        self.reconcile(items.len());
        let now = Instant::now();
        if self
            .typed_at
            .is_none_or(|last| now.duration_since(last) > Duration::from_millis(500))
        {
            self.prefix.clear();
        }
        self.typed_at = Some(now);
        let letter = ch.to_lowercase().to_string();
        if self.prefix != letter {
            self.prefix.push_str(&letter);
        }
        let find = |needle: &str| {
            let first = (self.highlighted + usize::from(needle == letter)) % items.len();
            (first..items.len())
                .chain(0..first)
                .find(|&i| items[i].to_lowercase().starts_with(needle))
        };
        let found = find(&self.prefix).or_else(|| {
            self.prefix.clone_from(&letter);
            find(&letter)
        });
        if let Some(index) = found {
            self.highlight(index);
            true
        } else {
            self.prefix.clear();
            false
        }
    }

    pub fn mouse(&mut self, items: &[&str], event: MouseEvent) -> bool {
        self.pointer(items.len(), event)
    }

    /// Wheel scrolling leaves the highlighted and selected items alone.
    pub fn pointer(&mut self, count: usize, event: MouseEvent) -> bool {
        if self.disabled || count == 0 || !self.area.contains((event.column, event.row).into()) {
            return false;
        }
        self.reconcile(count);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let index = self
                    .start
                    .saturating_add(usize::from(event.row - self.area.y));
                if index >= self.drawn_count.min(count) {
                    return false;
                }
                self.prefix.clear();
                if self.kind == ChoiceKind::Multiple
                    && event.modifiers.contains(KeyModifiers::SHIFT)
                {
                    self.extend_to(index);
                } else {
                    self.activate(index);
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let max = count.saturating_sub(usize::from(self.area.height));
                let offset = self.wheel_offset.unwrap_or(self.start);
                let down = event.kind == MouseEventKind::ScrollDown;
                self.wheel_offset = Some(if down {
                    offset.saturating_add(1).min(max)
                } else {
                    offset.saturating_sub(1)
                });
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
#[path = "choice/choice_test.rs"]
mod tests;
