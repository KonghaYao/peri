//! Modal event routing over Peri's shared overlay frame, adapted from vercel-labs/tui (908ff8e).
//!
//! Route events before dispatching to the background. The caller owns the
//! focus order inside the dialog and restores its previous focus on dismissal.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::widgets::{Clear, Widget};

use crate::overlay::{OverlayAction, OverlayFrame, OverlayHit, hit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum DialogRoute {
    /// Only a closed dialog lets events reach the underlying view.
    Background,
    /// Dispatch to a child of the dialog, including for Tab and BackTab.
    Content,
    /// The frame or backdrop owns this event.
    Consumed,
    /// Escape or an outside click closed the dialog and consumed the event.
    Dismissed,
}

#[derive(Debug, Clone)]
pub struct Dialog {
    open: bool,
    dismissible: bool,
    area: Rect,
}

impl Default for Dialog {
    fn default() -> Self {
        Self {
            open: false,
            dismissible: true,
            area: Rect::default(),
        }
    }
}

impl Dialog {
    /// Attach event routing to a dialog already drawn by the host. Without
    /// measured bounds it can receive keys, but cannot act on pointer events.
    #[must_use]
    pub fn for_frame(area: Option<Rect>) -> Self {
        Self {
            open: true,
            area: area.unwrap_or_default(),
            ..Self::default()
        }
    }

    /// Interpret Enter / Escape and click-as-Enter for a confirmation dialog.
    /// The optional back button is relative to the last drawn frame. Clicking
    /// either horizontal border confirms, while backdrop clicks never decide.
    /// The host validates the decision against its snapshot before closing.
    #[must_use]
    pub fn decision(&self, event: &Event, back: Option<Rect>) -> Option<OverlayAction> {
        if !self.open {
            return None;
        }
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                match key.code {
                    KeyCode::Enter => Some(OverlayAction::Confirm),
                    KeyCode::Esc if self.dismissible => Some(OverlayAction::Back),
                    _ => None,
                }
            }
            Event::Mouse(mouse)
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && hit(mouse, self.area) != OverlayHit::Outside =>
            {
                let point = (mouse.column - self.area.x, mouse.row - self.area.y).into();
                if back.is_some_and(|rect| rect.contains(point)) {
                    Some(OverlayAction::Back)
                } else {
                    Some(OverlayAction::Confirm)
                }
            }
            _ => None,
        }
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.area = Rect::default();
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Disable both backdrop and Escape dismissal for explicit decisions.
    pub fn set_dismissible(&mut self, dismissible: bool) {
        self.dismissible = dismissible;
    }

    /// Clear the foreground, draw the frame, then return the child bounds.
    #[must_use]
    pub fn render(
        &mut self,
        frame: &OverlayFrame<'_>,
        area: Rect,
        buf: &mut Buffer,
    ) -> Option<Rect> {
        if !self.open {
            return None;
        }
        self.area = area.intersection(buf.area);
        Clear.render(self.area, buf);
        frame.render(self.area, buf);
        Some(frame.inner(self.area))
    }

    fn dismiss(&mut self) -> DialogRoute {
        if self.dismissible {
            self.close();
            DialogRoute::Dismissed
        } else {
            DialogRoute::Consumed
        }
    }

    pub fn key(&mut self, event: KeyEvent) -> DialogRoute {
        if !self.open {
            DialogRoute::Background
        } else if event.code == KeyCode::Esc && event.kind == KeyEventKind::Press {
            self.dismiss()
        } else {
            DialogRoute::Content
        }
    }

    pub fn mouse(&mut self, event: MouseEvent) -> DialogRoute {
        if !self.open {
            return DialogRoute::Background;
        }
        if self.area.is_empty() {
            // No valid hit map yet, e.g. between opening and the first frame.
            return DialogRoute::Consumed;
        }
        match hit(&event, self.area) {
            OverlayHit::Inside => DialogRoute::Content,
            OverlayHit::Outside if event.kind == MouseEventKind::Down(MouseButton::Left) => {
                self.dismiss()
            }
            _ => DialogRoute::Consumed,
        }
    }
}

#[cfg(test)]
#[path = "dialog_test.rs"]
mod tests;
