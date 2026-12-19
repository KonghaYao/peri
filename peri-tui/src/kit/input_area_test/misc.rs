//! 历史、粘贴、摘要与焦点辅助行为。

use super::*;

/// M5：`exit_history_mode_if_active` 在游标处于浏览态时调用
/// `reset_history_cursor`，清空 index 与草稿。为 None 时为 no-op。
#[test]
#[serial]
fn test_exit_history_mode_helper_resets_index_and_keeps_draft_unused() {
    use crate::kit::atoms::INPUT_HISTORY_CURSOR;
    crate::kit::atoms::init_atoms();
    // 先推入一条历史并进入 history 浏览模式（history_up 会保存草稿）。
    crate::kit::input_history::push_history("a");
    let _ = crate::kit::input_history::history_up(Some("orig"));
    assert!(INPUT_HISTORY_CURSOR.state().read().index().is_some());
    assert!(INPUT_HISTORY_CURSOR.state().read().draft().is_some());

    submit::exit_history_mode_if_active();
    // helper 应清空 index + 草稿，回到"编辑新文本"状态。
    assert!(INPUT_HISTORY_CURSOR.state().read().index().is_none());
    assert!(INPUT_HISTORY_CURSOR.state().read().draft().is_none());

    // 非历史模式调用应为 no-op，不 panic。
    submit::exit_history_mode_if_active();
    assert!(INPUT_HISTORY_CURSOR.state().read().index().is_none());
}

/// L13：粘贴分支应清空 slash/mention 激活态而非重新检测。
///
/// 构造 mention 激活（`see @auth`），随后调用 reset_mention_popup + reset_slash_popup
/// （与粘贴分支等价的清理路径），断言 AT_MENTION_ACTIVE / SLASH_HINT_ACTIVE 均为 false。
#[test]
#[serial]
fn test_paste_does_not_trigger_slash_or_mention_popup() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("see @auth");
    popup::update_popup_prefix(&s);
    // 触发了 mention 弹窗。
    assert!(*AT_MENTION_ACTIVE.state().read());

    // 模拟粘贴分支：先 reset，而不是 update_popup_prefix。
    popup::reset_mention_popup();
    popup::reset_slash_popup();
    assert!(!*AT_MENTION_ACTIVE.state().read());
    assert!(!*SLASH_HINT_ACTIVE.state().read());
}

#[test]
fn test_stable_hash_is_deterministic() {
    // 同一标题跨调用 hash 稳定（跨进程稳定的前提）
    assert_eq!(
        super::stable_hash("修复登录"),
        super::stable_hash("修复登录")
    );
    // 不同标题大概率不同色（hash 不同）
    assert_ne!(
        super::stable_hash("修复登录"),
        super::stable_hash("重构状态机")
    );
    // 与直接实现比对，锁定算法不漂移（FNV-1a 64）
    assert_eq!(super::stable_hash("hello"), 0xa430_d846_80aa_bd0b_u64);
}

#[test]
fn test_truncate_title_to_width_handles_cjk() {
    // 32 个半角字符预算
    let s = "a".repeat(40);
    let t = super::truncate_title_to_width(&s, 32);
    assert!(t.ends_with('…'));
    assert_eq!(t.width(), 32, "省略号计入预算");

    // CJK 双宽字符：16 个汉字 = 32 列，不截断
    let cjk = "字".repeat(16);
    assert_eq!(super::truncate_title_to_width(&cjk, 32), cjk);

    // 17 个汉字 = 34 列 → 截断到 32 列（16 字 + 省略号）
    let t = super::truncate_title_to_width(&"字".repeat(17), 32);
    assert!(t.ends_with('…'));
}

#[test]
fn session_badge_uses_the_theme_for_both_polarities() {
    use peri_tui_components::style::badge_style;
    use ratatui::style::Color;
    for theme in [
        peri_theme::builtin::dark_theme(),
        peri_theme::builtin::light_theme(),
    ] {
        let text = theme.semantic.text.primary;
        let surface = theme.semantic.surface.popup;
        assert_eq!(badge_style(surface, &theme).fg, Some(text));
        assert_eq!(badge_style(text, &theme).fg, Some(surface));
        assert_eq!(badge_style(Color::Reset, &theme).fg, Some(text));
    }
}

/// 点击 chat entry 展开后直接键入：清除 FOCUSED_ENTRY，Enter 才能回到提交语义。
#[test]
#[serial]
fn test_exit_entry_focus_on_edit_clears_focused_entry() {
    crate::kit::atoms::init_atoms();
    *crate::kit::atoms::FOCUSED_ENTRY.state().write() =
        Some(crate::kit::atoms::FocusedEntry { slot: 0, key: None });
    super::exit_entry_focus_on_edit();
    assert!(
        crate::kit::atoms::FOCUSED_ENTRY.state().read().is_none(),
        "输入内容变化后 entry 导航焦点必须清除（焦点回到输入态）"
    );
}

/// 无 entry 焦点时零副作用（保持 None，不产生无谓 wake 写入）。
#[test]
#[serial]
fn test_exit_entry_focus_on_edit_noop_when_no_focus() {
    crate::kit::atoms::init_atoms();
    *crate::kit::atoms::FOCUSED_ENTRY.state().write() = None;
    super::exit_entry_focus_on_edit();
    assert!(crate::kit::atoms::FOCUSED_ENTRY.state().read().is_none());
}
