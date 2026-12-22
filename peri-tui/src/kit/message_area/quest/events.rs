use super::view::{Action, editor_width};
use super::{ScrollbarFields, StateData, viewport::Hits};
use crate::kit::{
    focus_router, history_page_consumer, history_paging, history_v2, mouse_router, quest,
};
use peri_tui_components::scrollbar::{SCROLL_LINES, VerticalBar, VerticalPress, bounded_offset};
use peri_tui_components::textarea::TextAreaState;
use ratatui_kit::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui_kit::prelude::{EventResult, State};
use ratatui_kit::ratatui::layout::Rect;

pub(super) struct Frame {
    pub chat: bool,
    pub area: Option<Rect>,
    pub outer: Option<Rect>,
    pub width: u16,
    pub hits: Hits,
    pub fields: ScrollbarFields,
    pub session: String,
    pub epoch: u64,
}

impl Frame {
    pub(super) fn handle(&self, event: Event, state: State<StateData>) -> EventResult {
        if !matches!(event, Event::Mouse(_) | Event::Key(_) | Event::Paste(_))
            || mouse_router::is_occluded()
            || !matches!(
                focus_router::active_layer(),
                focus_router::FocusLayer::Input
            )
        {
            return EventResult::Ignored;
        }
        {
            let data = state.read();
            if self.chat != data.chat
                || self.epoch != data.epoch
                || self.session != data.session
                || !data.current()
            {
                return EventResult::Ignored;
            }
        }
        // Chat owns every input except the click on the Quest tab. In
        // particular a hidden inline editor must never receive a key or paste.
        if self.chat
            && !matches!(event, Event::Mouse(mouse)
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && self.area.is_some_and(|area| area.y == mouse.row
                    && area.contains((mouse.column, mouse.row).into())))
        {
            return EventResult::Ignored;
        }
        // Unhandled mouse motion and ordinary composer input must not schedule
        // a redraw. Update the wakeable handle only on an actual interaction.
        let mut data = state.write_no_update();
        let before = data.editor_focused();
        let consumed = match event {
            Event::Mouse(mouse) => self.mouse(mouse, &mut data),
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key, &mut data),
            Event::Paste(text) => {
                if let Some(input) = editing(&mut data) {
                    input.insert_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
                    data.scroll.reveal = true;
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        let after = data.editor_focused();
        drop(data);
        if before != after {
            quest::EDITING.set(after);
        }
        if consumed || before != after {
            drop(state.write());
        }
        if consumed {
            EventResult::Consumed
        } else {
            EventResult::Ignored
        }
    }

    fn key(&self, key: KeyEvent, data: &mut StateData) -> bool {
        if focus_router::classify_global_shortcut(&key).is_some() {
            return false;
        }
        if focus_router::message_accepts_key(&key) {
            match key.code {
                KeyCode::Home => self.jump(data, 0, true),
                KeyCode::End => self.jump(data, usize::MAX, false),
                KeyCode::Up => self.wheel(data, true),
                KeyCode::Down => self.wheel(data, false),
                _ => return false,
            }
            return true;
        }
        if data.editing.is_none() {
            return false;
        }
        match key.code {
            KeyCode::Esc => data.close(),
            KeyCode::Enter
                if !key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                if key.kind == KeyEventKind::Press {
                    data.action(Action::Send);
                }
            }
            _ => {
                if let Some(input) = editing(data) {
                    edit(input, key, editor_width(self.width));
                    data.scroll.reveal = true;
                }
            }
        }
        true
    }

    fn hit(&self, area: Rect, col: u16, row: u16) -> Option<Action> {
        let x = col.checked_sub(area.x)?;
        let y = usize::from(row.checked_sub(area.y)?);
        self.hits
            .get(y)?
            .iter()
            .find(|(start, end, _)| (*start..*end).contains(&x))
            .map(|(_, _, a)| a.clone())
    }

    fn mouse(&self, mouse: MouseEvent, data: &mut StateData) -> bool {
        let Some(area) = self.area else {
            return false;
        };
        let (x, y) = (mouse.column, mouse.row);
        let outer = self.outer.unwrap_or(area);
        let f = self.fields;
        if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
            return data.scroll.grab.take().is_some();
        }
        if let Some(bar) =
            VerticalBar::new(outer.height, f.viewport_length, f.content_length, f.offset)
        {
            if let (MouseEventKind::Drag(MouseButton::Left), Some(grab)) =
                (mouse.kind, data.scroll.grab)
            {
                let n = bar.drag_offset(outer, y, grab);
                self.jump(data, n, n < f.offset);
                return true;
            }
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && outer.contains((x, y).into())
                && super::super::scroll::is_scrollbar_column(x, outer)
            {
                match bar.press(outer, y) {
                    VerticalPress::Top => self.jump(data, 0, true),
                    VerticalPress::Bottom => self.jump(data, usize::MAX, false),
                    VerticalPress::Thumb { grab } => data.scroll.grab = Some(grab),
                    VerticalPress::Track { offset } => self.jump(data, offset, offset < f.offset),
                }
                return true;
            }
        }
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                if outer.contains((x, y).into()) =>
            {
                self.wheel(data, mouse.kind == MouseEventKind::ScrollUp);
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if !area.contains((x, y).into()) {
                    data.close();
                    return false;
                }
                if let Some(action) = self.hit(area, x, y) {
                    data.action(action);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn wheel(&self, data: &mut StateData, earlier: bool) {
        let max = self
            .fields
            .content_length
            .saturating_sub(self.fields.viewport_length);
        let step = self.fields.viewport_length.min(usize::from(SCROLL_LINES));
        let delta = step as i32 * if earlier { -1 } else { 1 };
        self.jump(
            data,
            bounded_offset(data.scroll.offset, delta, max),
            earlier,
        );
    }

    fn jump(&self, data: &mut StateData, offset: usize, earlier: bool) {
        let max = self
            .fields
            .content_length
            .saturating_sub(self.fields.viewport_length);
        data.scroll.jump(offset, max, earlier);
        if earlier && data.scroll.offset == 0 {
            if history_v2::consumer::v2_path_active() {
                history_v2::consumer::request_older_page_if_due();
            } else if history_page_consumer::window_path_enabled() {
                history_page_consumer::request_window_older_page_on_scroll();
            } else {
                history_paging::request_older_page_if_due(true);
            }
        } else if !earlier && data.scroll.offset == max {
            if history_v2::consumer::v2_path_active() {
                history_v2::consumer::request_newer_page_if_due();
            } else {
                history_page_consumer::request_window_newer_page_if_due();
            }
        }
    }
}

fn editing(data: &mut StateData) -> Option<&mut TextAreaState> {
    let draft = data.drafts.get_mut(data.editing.as_ref()?)?;
    Some(&mut draft.input)
}

fn edit(input: &mut TextAreaState, key: KeyEvent, width: usize) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char('v') if ctrl => {
            if crate::kit::clipboard::system_clipboard_is_authority()
                && let Ok(text) = arboard::Clipboard::new().and_then(|mut cb| cb.get_text())
            {
                input.insert_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
            } else {
                quest::notify("paste-terminal-hint", "");
            }
        }
        KeyCode::Char('w') if ctrl => input.delete_word_backward(),
        KeyCode::Char('a') if ctrl => input.select_all(),
        KeyCode::Char('z') if ctrl => {
            input.undo();
        }
        KeyCode::Char('y') if ctrl => {
            input.redo();
        }
        KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
            input.insert_char(c)
        }
        KeyCode::Enter => input.insert_char('\n'),
        KeyCode::Backspace => input.backspace(),
        KeyCode::Delete => input.delete_forward(),
        KeyCode::Left if ctrl => input.cursor_word_left(),
        KeyCode::Right if ctrl => input.cursor_word_right(),
        KeyCode::Left => input.cursor_left(),
        KeyCode::Right => input.cursor_right(),
        KeyCode::Home => input.cursor_line_home(),
        KeyCode::End => input.cursor_line_end(),
        KeyCode::Up => {
            input.cursor_visual_up(width);
        }
        KeyCode::Down => {
            input.cursor_visual_down(width);
        }
        _ => {}
    }
}
