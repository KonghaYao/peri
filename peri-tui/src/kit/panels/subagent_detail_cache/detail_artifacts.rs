//! Bind a detail panel's viewport to the shared rich transcript interactions.
use super::detail_render_cache::DetailRenderCache;
use crate::kit::message_area::surface_interaction::{
    DetailEvent, DetailInteractions, InputOutcome,
};
use ratatui_kit::crossterm::event::Event;
use ratatui_kit::prelude::State;
use ratatui_kit::ratatui::{buffer::Buffer, layout::Rect};

impl DetailInteractions {
    pub(in super::super) fn draw(
        &mut self,
        cache: &DetailRenderCache,
        buf: &mut Buffer,
        viewport: Rect,
        top: usize,
    ) {
        if let Some(frame) = cache.body_frame(viewport, top) {
            self.draw_frame(frame, buf);
        } else {
            self.reset();
        }
    }
}

pub(in super::super) fn handle_rich_event(
    rich: State<DetailInteractions>,
    cache: State<DetailRenderCache>,
    event: &Event,
    viewport: Rect,
    top: usize,
) -> DetailEvent {
    let outcome = {
        let cache = cache.read();
        let Some(frame) = cache.body_frame(viewport, top) else {
            return DetailEvent::Ignored;
        };
        rich.write_no_update().input(event, frame, (viewport, top))
    };
    let redraw = !matches!(outcome, InputOutcome::Event(DetailEvent::Ignored));
    let event = outcome.dispatch();
    if redraw {
        // Input is local to this mounted panel; draw-time hit publication never wakes it.
        drop(rich.write());
    }
    event
}
