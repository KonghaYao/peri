//! slash 选择分派。

use super::*;

/// 选中裸名 history（ui 域别名）→ resolve_ui_command 命中 → 清空输入框 +
/// open_panel（ThreadBrowser），不再回退 apply_slash_selection。
#[test]
#[serial]
fn test_slash_on_select_history_alias_opens_thread_browser() {
    crate::kit::atoms::init_atoms();
    super::reset_submit_side_effect_state();
    let mut s = TextAreaState::default();
    s.insert_str("/hist");
    s.cursor = 5;
    let item = slash_item("history", "ui:history");
    popup::handle_slash_selection(&mut s, &item);
    assert!(s.text.is_empty(), "命中 ui 域命令后输入框必须清空");
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::ThreadBrowser));
}

/// 选中 `ui:` 前缀显式形态（ui:model）→ resolve_ui_command 归一化命中 →
/// Model 面板。
#[test]
#[serial]
fn test_slash_on_select_ui_prefix_opens_model_panel() {
    crate::kit::atoms::init_atoms();
    super::reset_submit_side_effect_state();
    let mut s = TextAreaState::default();
    s.insert_str("/ui:mo");
    s.cursor = 6;
    let item = slash_item("model", "ui:model");
    popup::handle_slash_selection(&mut s, &item);
    assert!(s.text.is_empty(), "命中 ui 域命令后输入框必须清空");
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Model));
}

/// 选中 setup（ui 域）→ 本地激活 Setup Wizard（不发 ACP）。
#[test]
#[serial]
fn test_slash_on_select_setup_activates_wizard() {
    crate::kit::atoms::init_atoms();
    super::reset_submit_side_effect_state();
    *WIZARD_ACTIVE.state().write() = false;
    let mut s = TextAreaState::default();
    s.insert_str("/set");
    s.cursor = 4;
    let item = slash_item("setup", "ui:setup");
    popup::handle_slash_selection(&mut s, &item);
    assert!(s.text.is_empty(), "命中 ui 域命令后输入框必须清空");
    assert!(
        *WIZARD_ACTIVE.state().read(),
        "setup 选中后必须激活 Wizard（本地拦截，不发 ACP）"
    );
}

/// 回归（空补全弹窗吞 Enter）：弹窗激活但无候选时 Confirm 必须落到提交分支，
/// 且该分支落点（`submit_text`）把 `/plugin` 解析成本地开面板——两端任一退化
/// 都会复现「/plugin 打不开面板、输入被静默吞掉」。
#[test]
#[serial]
fn test_empty_slash_popup_enter_submits_and_opens_plugin_panel() {
    super::reset_submit_side_effect_state();
    assert_eq!(
        super::confirm_outcome(0, 0),
        ConfirmOutcome::Submit,
        "无候选（列表空/无匹配）时 Enter 必须走提交分支，不得只关弹窗"
    );
    super::submit_text("/plugin".to_string());
    assert_eq!(
        *ACTIVE_PANEL.state().read(),
        Some(PanelKind::Plugin),
        "提交路径须把 /plugin 落到 plugin 面板"
    );
}

/// 未命中 ui 域（core:compact 全名形态，TUI 只拦截 ui 域）→
/// apply_slash_selection 落输入框（display 即 lexical）。
#[test]
#[serial]
fn test_slash_on_select_non_ui_command_applies_selection() {
    crate::kit::atoms::init_atoms();
    super::reset_submit_side_effect_state();
    *WIZARD_ACTIVE.state().write() = false;
    let mut s = TextAreaState::default();
    s.insert_str("/com");
    s.cursor = 4;
    let item = slash_item("compact", "core:compact");
    popup::handle_slash_selection(&mut s, &item);
    assert_eq!(
        s.text, "/compact ",
        "未命中 ui 域应落输入框（display 即 lexical）"
    );
    assert_eq!(*ACTIVE_PANEL.state().read(), None);
    assert!(!*WIZARD_ACTIVE.state().read());
}
