//! Tests for panel_registry

use super::ACTIVE_PANEL;
use super::KeyCode;
use super::MutexGroup;
use super::OPEN_PANELS;
use super::PANELS;
use super::PanelKind;
use super::PanelScope;
use super::PanelSize;

#[cfg(test)]
use ratatui_kit::ratatui::layout::Constraint;
#[cfg(test)]
use serial_test::serial;

#[cfg(test)]
fn setup_atoms() {
    crate::kit::atoms::init_atoms();
    // 重置为空
    *OPEN_PANELS.state().write() = Vec::new();
    *ACTIVE_PANEL.state().write() = None;
}

#[test]
fn test_meta_all_panels_present() {
    // 验证 PANELS 穷举所有 PanelKind
    for kind in ALL_PANEL_KINDS {
        assert!(
            super::meta(*kind).is_some(),
            "PanelKind {:?} missing from PANELS",
            kind
        );
    }
    assert_eq!(PANELS.len(), ALL_PANEL_KINDS.len());
}

#[test]
fn test_shortcuts_unique() {
    let mut seen = std::collections::HashSet::new();
    for m in PANELS {
        // '\0' 表示无快捷键，允许多个面板共用
        if m.shortcut_letter == '\0' {
            continue;
        }
        assert!(
            seen.insert(m.shortcut_letter),
            "duplicate shortcut letter {} for {:?}",
            m.shortcut_letter,
            m.kind
        );
    }
}

#[test]
#[serial]
fn test_open_panel_pushes_to_stack() {
    setup_atoms();
    super::open_panel(PanelKind::Model);
    let stack = OPEN_PANELS.state().read().clone();
    assert_eq!(stack, vec![PanelKind::Model]);
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Model));
}

#[test]
#[serial]
fn test_open_two_panels_different_groups() {
    setup_atoms();
    super::open_panel(PanelKind::Model); // Settings 组
    super::open_panel(PanelKind::Cron); // Tools 组
    let stack = OPEN_PANELS.state().read().clone();
    assert_eq!(stack, vec![PanelKind::Model, PanelKind::Cron]);
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Cron));
}

#[test]
#[serial]
fn test_open_same_mutex_group_replaces() {
    setup_atoms();
    // Model 和 Config 都属于 Settings 组
    super::open_panel(PanelKind::Model);
    super::open_panel(PanelKind::Config);
    let stack = OPEN_PANELS.state().read().clone();
    // Model 应被替换为 Config
    assert_eq!(stack, vec![PanelKind::Config]);
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Config));
}

#[test]
#[serial]
fn test_open_already_open_brings_to_top() {
    setup_atoms();
    super::open_panel(PanelKind::Model); // Settings
    super::open_panel(PanelKind::Cron); // Tools（不同组，共存）
    super::open_panel(PanelKind::Model); // 再次打开 Model——应移到栈顶

    let stack = OPEN_PANELS.state().read().clone();
    assert_eq!(stack, vec![PanelKind::Cron, PanelKind::Model]);
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Model));
}

#[test]
#[serial]
fn test_close_active_panel() {
    setup_atoms();
    super::open_panel(PanelKind::Model);
    super::open_panel(PanelKind::Cron); // 栈: [Model, Cron], active=Cron

    let closed = super::close_active_panel();
    assert_eq!(closed, Some(PanelKind::Cron));
    let stack = OPEN_PANELS.state().read().clone();
    assert_eq!(stack, vec![PanelKind::Model]);
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Model));
}

#[test]
#[serial]
fn test_close_active_when_empty_returns_none() {
    setup_atoms();
    let closed = super::close_active_panel();
    assert_eq!(closed, None);
}

#[test]
#[serial]
fn test_close_panel_specific() {
    setup_atoms();
    super::open_panel(PanelKind::Model);
    super::open_panel(PanelKind::Cron); // 栈: [Model, Cron]

    // 关闭非栈顶的 Model
    let removed = super::close_panel(PanelKind::Model);
    assert!(removed);
    let stack = OPEN_PANELS.state().read().clone();
    assert_eq!(stack, vec![PanelKind::Cron]);
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Cron));
}

#[test]
#[serial]
fn test_close_panel_not_present_returns_false() {
    setup_atoms();
    let removed = super::close_panel(PanelKind::Model);
    assert!(!removed);
}

#[test]
#[serial]
fn test_toggle_panel() {
    setup_atoms();
    let opened = super::toggle_panel(PanelKind::Model);
    assert!(opened);
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::Model));

    let closed = super::toggle_panel(PanelKind::Model);
    assert!(!closed);
    assert!(OPEN_PANELS.state().read().is_empty());
    assert_eq!(*ACTIVE_PANEL.state().read(), None);
}

#[test]
#[serial]
fn test_close_all_panels() {
    setup_atoms();
    super::open_panel(PanelKind::Model);
    super::open_panel(PanelKind::Cron);
    super::close_all_panels();
    assert!(OPEN_PANELS.state().read().is_empty());
    assert_eq!(*ACTIVE_PANEL.state().read(), None);
}

// ── §6.7 SubAgentDetail pane（Slice 2）───────────────────────────────────

#[test]
#[serial]
fn test_subagent_detail_panel_registered() {
    // 穷举矩阵：meta 存在、标题/描述 FTL key 存在、无快捷键（Enter 分派打开）
    let m = super::meta(PanelKind::SubAgentDetail).expect("SubAgentDetail 必须注册");
    assert_eq!(m.shortcut_letter, '\0', "详情 pane 无快捷键");
    assert!(
        !super::panel_title(PanelKind::SubAgentDetail)
            .trim()
            .is_empty()
    );
    assert!(!super::panel_description(PanelKind::SubAgentDetail).is_empty());
    assert_eq!(m.mutex_group, MutexGroup::Agent, "与 Agent 面板同互斥组");
}

#[test]
#[serial]
fn test_subagent_detail_opens_and_replaces_agent_group() {
    setup_atoms();
    super::open_panel(PanelKind::Agent);
    // 与 Agent 同 MutexGroup：打开详情关闭 Agent 面板（栈顶唯一）
    super::open_panel(PanelKind::SubAgentDetail);
    let stack = OPEN_PANELS.state().read().clone();
    assert_eq!(stack, vec![PanelKind::SubAgentDetail]);
    assert_eq!(
        *ACTIVE_PANEL.state().read(),
        Some(PanelKind::SubAgentDetail)
    );
    // Esc 单层关闭（close_active_panel 弹栈）
    let closed = super::close_active_panel();
    assert_eq!(closed, Some(PanelKind::SubAgentDetail));
    assert!(OPEN_PANELS.state().read().is_empty());
}

#[test]
#[serial]
fn test_shell_detail_registered_tools_mutex() {
    let m = super::meta(PanelKind::ShellDetail).expect("ShellDetail 必须注册");
    assert_eq!(m.shortcut_letter, '\0', "Shell 详情无快捷键");
    assert_eq!(m.slash_command, "", "Shell 详情无 slash");
    assert_eq!(m.mutex_group, MutexGroup::Tools);
    assert!(!super::panel_title(PanelKind::ShellDetail).trim().is_empty());
    assert!(!super::panel_description(PanelKind::ShellDetail).is_empty());
}

#[test]
#[serial]
fn test_open_shell_detail_closes_tasks() {
    setup_atoms();
    super::open_panel(PanelKind::Tasks);
    super::open_panel(PanelKind::ShellDetail);
    let stack = OPEN_PANELS.state().read().clone();
    assert_eq!(stack, vec![PanelKind::ShellDetail]);
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::ShellDetail));
}

#[test]
#[serial]
fn test_bg_task_click_route_tools_mutex_shell_then_workflow() {
    setup_atoms();
    use crate::kit::bg_task_click::{BgTaskClickRoute, apply_bg_task_click_route};

    apply_bg_task_click_route(BgTaskClickRoute::Shell {
        task_id: "shell-1".into(),
    });
    assert_eq!(*ACTIVE_PANEL.state().read(), Some(PanelKind::ShellDetail));
    apply_bg_task_click_route(BgTaskClickRoute::Workflow {
        run_id: "run-a".into(),
    });
    let stack = OPEN_PANELS.state().read().clone();
    assert_eq!(stack, vec![PanelKind::Workflow]);
    assert_eq!(
        *crate::kit::atoms::SELECTED_WORKFLOW_RUN_ID.state().read(),
        Some("run-a".into())
    );
}

#[test]
#[serial]
fn test_bg_task_click_route_subagent_agent_mutex() {
    setup_atoms();
    use crate::kit::bg_task_click::{BgTaskClickRoute, apply_bg_task_click_route};

    super::open_panel(PanelKind::Agent);
    apply_bg_task_click_route(BgTaskClickRoute::SubAgent {
        subagent_id: "sub-1".into(),
    });
    let stack = OPEN_PANELS.state().read().clone();
    assert_eq!(stack, vec![PanelKind::SubAgentDetail]);
}

#[test]
#[serial]
fn test_shell_detail_esc_closes() {
    setup_atoms();
    super::open_panel(PanelKind::ShellDetail);
    let closed = super::close_active_panel();
    assert_eq!(closed, Some(PanelKind::ShellDetail));
    assert!(OPEN_PANELS.state().read().is_empty());
}

#[test]
fn test_from_key_code_ctrl_m_maps_to_model() {
    assert_eq!(
        super::from_key_code(KeyCode::Char('m')),
        Some(PanelKind::Model)
    );
    assert_eq!(
        super::from_key_code(KeyCode::Char('M')),
        Some(PanelKind::Model)
    );
}

#[test]
fn test_from_key_code_unmapped_letter_returns_none() {
    // 'c' 和 'k' 未注册面板（Ctrl+C/K 保留）
    assert_eq!(super::from_key_code(KeyCode::Char('c')), None);
    assert_eq!(super::from_key_code(KeyCode::Char('k')), None);
    // 数字 / 其他按键也应返回 None
    assert_eq!(super::from_key_code(KeyCode::Enter), None);
}

#[test]
fn test_slash_commands_unique() {
    let mut seen = std::collections::HashSet::new();
    for m in PANELS {
        // 空命令 = 无 slash 入口（AskUser / SubAgentDetail 等 Enter 分派打开的面板）
        if m.slash_command.is_empty() {
            continue;
        }
        assert!(
            seen.insert(m.slash_command),
            "duplicate slash command {} for {:?}",
            m.slash_command,
            m.kind
        );
        // 纯表查找：同一 slash_command 在表中唯一对应一个面板（即自身）
        assert_eq!(
            PANELS
                .iter()
                .find(|x| x.slash_command == m.slash_command)
                .map(|x| x.kind),
            Some(m.kind)
        );
    }
}

#[test]
fn test_panels_slash_command_table_pure() {
    // 别名表（history/resume/his）已迁入 ui_command.rs——反查函数
    // （panel_for_slash_command / slash_command_for_panel）已删除，命中路径
    // 统一走 ui_command::resolve_ui_command；此处直接断言 PANELS 表内容：
    // 表内不含别名、不含未注册命令。
    let threads = PANELS
        .iter()
        .find(|m| m.slash_command == "threads")
        .expect("PANELS 必须含 threads（ThreadBrowser 面板）条目");
    assert_eq!(threads.kind, PanelKind::ThreadBrowser);
    assert!(
        PANELS
            .iter()
            .all(|m| m.slash_command != "history" && m.slash_command != "his"),
        "别名不得以 slash_command 形式存在于 PANELS"
    );
    let cron = PANELS
        .iter()
        .find(|m| m.kind == PanelKind::Cron)
        .expect("PANELS 必须含 Cron 面板条目");
    assert_eq!(cron.slash_command, "cron-list");
    assert!(
        PANELS.iter().all(|m| m.slash_command != "cron"),
        "/cron 保留给 builtin skill，不得注册为面板命令"
    );
    assert!(PANELS.iter().all(|m| m.slash_command != "unknown"));
}

#[test]
fn test_registry_metadata_has_expected_shape() {
    for m in PANELS {
        assert!(m.priority < PANELS.len() as u8);
    }
    assert_eq!(
        super::meta(PanelKind::Model).map(|m| m.mutex_group),
        Some(MutexGroup::Settings)
    );
    assert_eq!(
        super::meta(PanelKind::ThreadBrowser).map(|m| m.scope),
        Some(PanelScope::Session)
    );
    assert_eq!(
        super::meta(PanelKind::Workflow).map(|m| m.scope),
        Some(PanelScope::Global)
    );
}

#[test]
fn test_panel_constraint_maps_panel_size() {
    assert_eq!(
        super::panel_constraint(PanelSize::Fill),
        Constraint::Fill(1)
    );
    assert_eq!(
        super::panel_constraint(PanelSize::Length(42)),
        Constraint::Length(42)
    );
}

#[test]
fn test_render_all_registered_panels_constructs_element() {
    for m in PANELS {
        let _panel = super::render(m.kind).expect("registered panel should render");
    }
}

#[test]
fn test_from_shortcut_round_trip() {
    for m in PANELS {
        // '\0' 表示无快捷键，跳过 round-trip 检查（多个面板共用 '\0'）
        if m.shortcut_letter == '\0' {
            continue;
        }
        assert_eq!(super::from_shortcut(m.shortcut_letter), Some(m.kind));
    }
}

/// 所有 PanelKind 变体的常量数组（测试辅助）。
const ALL_PANEL_KINDS: &[PanelKind] = &[
    PanelKind::Model,
    PanelKind::Login,
    PanelKind::Agent,
    PanelKind::Hooks,
    PanelKind::Config,
    PanelKind::ThreadBrowser,
    PanelKind::Mcp,
    PanelKind::Plugin,
    PanelKind::Cron,
    PanelKind::Status,
    PanelKind::Memory,
    PanelKind::Tasks,
    PanelKind::Workflow,
    PanelKind::AskUser,
    PanelKind::Theme,
    PanelKind::SubAgentDetail,
    PanelKind::ShellDetail,
    PanelKind::Goal,
    PanelKind::HistoryDetail,
    PanelKind::MermaidDiagram,
    PanelKind::Kanban,
];

#[test]
fn test_kanban_panel_registered_session_tools() {
    let meta = super::meta(PanelKind::Kanban).expect("Kanban 必须注册");
    assert_eq!(meta.shortcut_letter, '\0', "Kanban 不再绑定 Ctrl 快捷键");
    assert_eq!(super::from_shortcut('b'), None);
    assert_eq!(meta.slash_command, "kanban");
    assert_eq!(meta.mutex_group, MutexGroup::Tools);
    assert_eq!(meta.scope, PanelScope::Session);
    assert_eq!(meta.layout.width, PanelSize::Length(80));
    assert_eq!(meta.layout.height, PanelSize::Length(20));
    assert!(!super::panel_title(PanelKind::Kanban).trim().is_empty());
    assert!(!super::panel_description(PanelKind::Kanban).is_empty());
}

/// 编译期断言：MutexGroup 实现了 PartialEq（测试需要）。
#[test]
fn test_mutex_group_partial_eq() {
    fn assert_eq<T: PartialEq>() {}
    assert_eq::<MutexGroup>();
}
