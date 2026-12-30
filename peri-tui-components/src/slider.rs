//! A horizontal slider adapted from vercel-labs/tui @ 908ff8e (Apache-2.0).
//! The caller lays out the track and formats the current value beside it.

use peri_theme::theme::ThemeDefinition;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Style;

#[derive(Debug, Clone)]
pub struct Slider {
    min: f64,
    max: f64,
    step: f64,
    value: f64,
    track: Rect,
    dragging: bool,
    disabled: bool,
}

impl Slider {
    /// A non-finite or reversed range uses 0..100. Non-positive steps use 1.
    #[must_use]
    pub fn new(min: f64, max: f64, step: f64, value: f64) -> Self {
        let (min, max) = if max > min && (max - min).is_finite() {
            (min, max)
        } else {
            (0.0, 100.0)
        };
        let mut slider = Self {
            min,
            max,
            step: if step.is_finite() && step > 0.0 {
                step
            } else {
                1.0
            },
            value: min,
            track: Rect::default(),
            dragging: false,
            disabled: false,
        };
        slider.set_value(value);
        slider
    }

    #[must_use]
    pub fn value(&self) -> f64 {
        self.value
    }

    /// Both ends remain reachable even if the step does not divide the range.
    pub fn set_value(&mut self, value: f64) {
        if !value.is_finite() {
            return;
        }
        let steps = ((value - self.min) / self.step).round();
        self.value = if steps.is_finite() && self.min < value && value < self.max {
            self.step.mul_add(steps, self.min).clamp(self.min, self.max)
        } else {
            value.clamp(self.min, self.max)
        };
    }

    pub fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
        if disabled {
            self.cancel_drag();
        }
    }

    pub fn cancel_drag(&mut self) {
        self.dragging = false;
    }

    pub fn key(&mut self, key: KeyEvent) -> bool {
        if self.disabled || key.kind == KeyEventKind::Release || !key.modifiers.is_empty() {
            return false;
        }
        let value = match key.code {
            KeyCode::Left | KeyCode::Down => self.value - self.step,
            KeyCode::Right | KeyCode::Up => self.value + self.step,
            KeyCode::Home => self.min,
            KeyCode::End => self.max,
            KeyCode::PageUp => self.value + self.step * 10.0,
            KeyCode::PageDown => self.value - self.step * 10.0,
            _ => return false,
        };
        self.set_value(value.clamp(self.min, self.max));
        true
    }

    /// Capture continues beyond the track until release, resize or disable.
    pub fn mouse(&mut self, event: MouseEvent) -> bool {
        if self.disabled || self.track.is_empty() {
            return false;
        }
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.dragging = self.track.contains((event.column, event.row).into());
                if !self.dragging {
                    return false;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {}
            MouseEventKind::Up(MouseButton::Left) if self.dragging => {
                self.cancel_drag();
                return true;
            }
            _ => return false,
        }
        let cells = self.track.width.saturating_sub(1).max(1);
        let x = event.column.saturating_sub(self.track.x).min(cells);
        let value = if x == cells {
            self.max
        } else {
            self.min + (self.max - self.min) * (f64::from(x) / f64::from(cells))
        };
        self.set_value(value);
        true
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &ThemeDefinition, focused: bool) {
        let track = area
            .intersection(buf.area)
            .rows()
            .next()
            .unwrap_or_default();
        if self.track != track {
            self.cancel_drag();
            self.track = track;
        }
        if track.is_empty() {
            return;
        }
        let sem = &theme.semantic;
        let dim = Style::new().fg(sem.text.dim);
        let active = if self.disabled {
            dim
        } else {
            Style::new().fg(sem.accent)
        };
        let knob = if focused && !self.disabled {
            active.bg(sem.surface.selection)
        } else {
            active
        };
        let fraction = (self.value - self.min) / (self.max - self.min);
        let index = (fraction * f64::from(track.width - 1)).round() as u16;
        for (i, cell) in track.columns().enumerate() {
            let (glyph, style) = match i.cmp(&usize::from(index)) {
                std::cmp::Ordering::Less => ("━", active),
                std::cmp::Ordering::Equal => ("●", knob),
                std::cmp::Ordering::Greater => ("─", dim),
            };
            buf.set_string(cell.x, cell.y, glyph, style);
        }
    }
}
