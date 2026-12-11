//! Tests for input_area

use super::ACTIVE_PANEL;
use super::AT_MENTION_ACTIVE;
use super::AVAILABLE_SLASH_COMMANDS;
use super::Block;
use super::ConfirmOutcome;
use super::FILE_LIST;
use super::FluentValue;
use super::GridSpec;
use super::Line;
use super::MENTION_PREFIX;
use super::SLASH_HINT_ACTIVE;
use super::SLASH_PREFIX;
use super::SlashActionKind;
use super::SlashCompletionItem;
use super::TextAreaState;
use super::WIZARD_ACTIVE;
use super::i18n;
use crate::app::panel_types::PanelKind;
use crate::kit::slash_projection::SlashCommandEntry;

use serial_test::serial;
use unicode_width::UnicodeWidthStr;

use super::{
    apply_slash_selection, build_session_title_line, build_slash_items, clicked_visual_row,
    confirm_outcome, detect_slash_token, effective_max_editor_rows, exit_entry_focus_on_edit,
    readable_fg, reset_submit_side_effect_state, stable_hash, submit_text, truncate_title_to_width,
};

mod chrome_render;
mod composer;
mod files;
mod misc;
mod popup_prefix;
mod slash_items;
mod slash_select;
mod slash_token;

fn reset_popup_atoms() {
    *AT_MENTION_ACTIVE.state().write() = false;
    *SLASH_HINT_ACTIVE.state().write() = false;
    MENTION_PREFIX.state().write().clear();
    SLASH_PREFIX.state().write().clear();
}

/// 渲染 Block 到 TestBackend，返回按行拼接的文本（titles 是私有字段，
/// 经真实渲染验证标题行内容与降级组合）。
fn render_block_text(block: &Block<'static>, w: u16, h: u16) -> Vec<String> {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h))
        .expect("TestBackend 可创建");
    terminal
        .draw(|f| {
            f.render_widget(block.clone(), f.area());
        })
        .expect("渲染成功");
    let buf = terminal.backend().buffer();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

/// 构造测试条目：label 为显示形态，fullname 为唯一键。
fn slash_item(label: &str, fullname: &str) -> SlashCompletionItem {
    SlashCompletionItem {
        label: label.to_string(),
        insert_text: label.to_string(),
        description: String::new(),
        kind: SlashActionKind::Command,
        label_lowercase: label.to_lowercase(),
        fullname: fullname.to_string(),
        search_lowercase: SlashCompletionItem::make_search_lowercase(
            &label.to_lowercase(),
            fullname,
        ),
        args: None,
    }
}

fn png_attachment() -> PendingAttachment {
    PendingAttachment::image("image/png", "AQID")
}

use crate::kit::atoms::PendingAttachment;

use super::{popup, render};

use super::submit;
