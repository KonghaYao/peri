//! Common text editing bindings. The host owns focus, submission and cancellation.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::TextAreaState;

impl TextAreaState {
    /// Returns whether this editor handled the key. Pass the actual wrap width
    /// for vertical navigation. Tab, Escape and modified Enter stay with the host.
    pub fn edit_key(&mut self, key: KeyEvent, wrap_width: usize) -> bool {
        if key.kind == KeyEventKind::Release
            || key
                .modifiers
                .intersects(KeyModifiers::ALT | KeyModifiers::SUPER | KeyModifiers::META)
        {
            return false;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Char(c) if ctrl => match c.to_ascii_lowercase() {
                'a' => self.select_all(),
                'e' => self.cursor_line_end(),
                'w' => self.delete_word_backward(),
                'z' if !shift => {
                    self.undo();
                }
                'y' | 'z' => {
                    self.redo();
                }
                _ => return false,
            },
            KeyCode::Char(c) if !c.is_control() => self.insert_char(c),
            KeyCode::Enter if !ctrl && !shift => self.insert_char('\n'),
            KeyCode::Backspace if ctrl => self.delete_word_backward(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete if ctrl => self.delete_word_forward(),
            KeyCode::Delete => self.delete_forward(),
            KeyCode::Left if ctrl && shift => self.cursor_word_left_extend(),
            KeyCode::Right if ctrl && shift => self.cursor_word_right_extend(),
            KeyCode::Left if shift => self.cursor_left_extend(),
            KeyCode::Right if shift => self.cursor_right_extend(),
            KeyCode::Left if ctrl => self.cursor_word_left(),
            KeyCode::Right if ctrl => self.cursor_word_right(),
            KeyCode::Left => self.cursor_left(),
            KeyCode::Right => self.cursor_right(),
            KeyCode::Up if shift => {
                self.cursor_line_up_extend();
            }
            KeyCode::Down if shift => {
                self.cursor_line_down_extend();
            }
            KeyCode::Up => {
                self.cursor_visual_up(wrap_width.max(1));
            }
            KeyCode::Down => {
                self.cursor_visual_down(wrap_width.max(1));
            }
            KeyCode::Home if shift => self.cursor_line_home_extend(),
            KeyCode::End if shift => self.cursor_line_end_extend(),
            KeyCode::Home => self.cursor_line_home(),
            KeyCode::End => self.cursor_line_end(),
            _ => return false,
        }
        true
    }
}
