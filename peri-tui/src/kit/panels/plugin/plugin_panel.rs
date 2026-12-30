//! ratatui-kit PluginPanel v2 component.
//!
//! v2 Phase 2: 4-tab multi-view with dual-mode (list/detail) state machine.
//! ←/→ 切换视图，↑/↓ 导航，Enter 进详情/执行操作，Esc 返回列表。
//! 无 ScrollView——避免其内置 handler 与自定义 ↑/↓ 冲突。

use super::{data, discover, identity, operation, panel_handler, render, search_handler};

use crate::app::panel_types::PanelKind;
use crate::application::operations::OperationScope;
use crate::i18n;
use peri_tui_components::input::TextField;

use fluent_bundle::FluentValue;
use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::panel_mouse::AreaTracker;
use peri_tui_components::tabs::TabStyles;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::style::Stylize;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use ratatui_kit::ratatui::widgets::Paragraph;

use discover::DiscoverState;

use identity::{InstalledIdentity, MarketplaceIdentity};

/// 当前活动会话的操作作用域。
///
/// 面板是会话投影的消费者，取值留在这一侧；`application::operations` 只接受调用方
/// 构造好的作用域，自己不读 atoms。
pub(super) fn current_scope() -> OperationScope {
    OperationScope::new(
        ACTIVE_SESSION_ID.state().read().clone(),
        BRIDGE_RESET_COUNTER.get(),
    )
}

// ── Search state machine ───────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SearchState {
    Idle,
    Loading,
    Error(String),
}

// ── Discover detail actions ────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DiscoverDetailAction {
    InstallUser,
    InstallProject,
    BackToList,
}

impl DiscoverDetailAction {
    pub(super) const ALL: [DiscoverDetailAction; 3] = [
        DiscoverDetailAction::InstallUser,
        DiscoverDetailAction::InstallProject,
        DiscoverDetailAction::BackToList,
    ];

    pub(super) fn label(&self) -> String {
        match self {
            Self::InstallUser => i18n::tr("panel-plugin-discover-install-user"),
            Self::InstallProject => i18n::tr("panel-plugin-discover-install-project"),
            Self::BackToList => i18n::tr("panel-plugin-action-back"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub(super) struct PluginSearchResultItem {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) marketplace: String,
    pub(super) description: String,
    pub(super) author: Option<String>,
}

// ── Marketplace view types ─────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MsStatus {
    Cached,
    Stale,
    Failed,
    NotFound,
}

#[derive(Debug, Clone)]
pub(super) struct MsEntry {
    pub(super) name: String,
    pub(super) source: peri_middlewares::plugin::MarketplaceSource,
    pub(super) source_label: String,
    pub(super) plugin_count: usize,
    pub(super) installed_count: usize,
    pub(super) status: MsStatus,
    pub(super) auto_update: bool,
}

// ── Tab switching ──────────────────────────────────────────────────────

#[must_use]
pub(super) fn cycle_forward(t: PluginViewTab) -> PluginViewTab {
    match t {
        PluginViewTab::Installed => PluginViewTab::Discover,
        PluginViewTab::Discover => PluginViewTab::Marketplaces,
        PluginViewTab::Marketplaces => PluginViewTab::Errors,
        PluginViewTab::Errors => PluginViewTab::Installed,
    }
}

#[must_use]
pub(super) fn cycle_backward(t: PluginViewTab) -> PluginViewTab {
    match t {
        PluginViewTab::Installed => PluginViewTab::Errors,
        PluginViewTab::Errors => PluginViewTab::Marketplaces,
        PluginViewTab::Marketplaces => PluginViewTab::Discover,
        PluginViewTab::Discover => PluginViewTab::Installed,
    }
}

pub(super) const VISIBLE_ITEMS: usize = 5;

// ── Component ──────────────────────────────────────────────────────

#[component]
pub fn PluginPanel(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let theme_def = hooks.use_atom(&THEME_ATOM);
    let selected = hooks.use_state(|| 0usize);
    let highlighted_plugin = hooks.use_state(|| Option::<InstalledIdentity>::None);
    let active_tab = hooks.use_state(|| PluginViewTab::Installed);
    let detail_plugin = hooks.use_state(|| Option::<InstalledIdentity>::None);
    let action_index = hooks.use_state(|| 0usize);
    let confirm_action = hooks.use_state(|| Option::<String>::None);
    let cursor_visible = hooks.use_state(|| true);
    let cursor_last_toggle = hooks.use_state(peri_time::monotonic_now);
    let marketplace_confirmation = hooks.use_state(|| Option::<MarketplaceIdentity>::None);
    let operation = hooks.use_state(operation::OperationState::default);
    let projection_error = hooks.use_atom(&SERVICE_PROJECTION_ERROR);
    let plugin_error = hooks.use_atom(&PLUGIN_PROJECTION_ERROR);
    let add_marketplace_input = hooks.use_state(TextField::default);
    let add_marketplace_active = hooks.use_state(|| false);
    // Marketplace detail state
    let marketplace_detail = hooks.use_state(|| Option::<MarketplaceIdentity>::None);
    let marketplace_detail_action = hooks.use_state(|| 0usize);
    let discover = hooks.use_state(DiscoverState::default);
    let store = hooks.use_atom(&PLUGIN_LIST);
    let plugins: Vec<PluginSummary> = store.read().clone();
    hooks.use_atom(&LANG_VERSION);
    hooks.use_atom(&ACTIVE_SESSION_ID);
    hooks.use_atom(&BRIDGE_RESET_COUNTER);
    discover.write_no_update().reset_session(current_scope());
    let operation_scope = current_scope();
    let scope_for_effect = operation_scope.clone();
    let catalog = self::data::get_marketplace_cache();
    let detail_keys = (
        operation_scope.clone(),
        plugins
            .iter()
            .map(|p| InstalledIdentity::new(p, operation_scope.clone()))
            .collect::<Vec<_>>(),
        catalog
            .iter()
            .map(|entry| MarketplaceIdentity::new(entry, operation_scope.clone()))
            .collect::<Vec<_>>(),
        detail_plugin.read().clone(),
        marketplace_detail.read().clone(),
        marketplace_confirmation.read().clone(),
    );
    hooks.use_effect(
        move || {
            if scope_for_effect != current_scope() {
                return;
            }
            operation.write().reset_session(scope_for_effect);
            identity::reconcile_details(
                detail_plugin,
                marketplace_detail,
                marketplace_confirmation,
                confirm_action,
                operation,
            );
        },
        detail_keys,
    );
    let search_scope = operation_scope.clone();
    let panel_scope = operation_scope;

    let count = plugins.len();

    // RENDER_HEARTBEAT: 驱动 cursor blink（Discover 搜索框）
    {
        let _hb = hooks.use_atom(&RENDER_HEARTBEAT);
    }

    // 面板绘制区域（上一帧）——鼠标点击行号反推
    let area;
    {
        let tracker = hooks.use_hook(AreaTracker::new);
        area = tracker.rect;
    }

    // High priority — 搜索框文本输入（仅 Discover tab 生效，先于 Normal handler）
    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::High,
        EventOptions { hit_test: true },
        move |event| {
            search_handler::handle_search_event(
                event,
                &search_scope,
                area,
                active_tab,
                discover,
                detail_plugin,
                marketplace_detail,
                marketplace_detail_action,
                confirm_action,
                marketplace_confirmation,
                operation,
                add_marketplace_input,
                add_marketplace_active,
            )
        },
    );

    // ── 键盘 ──
    // High：Tab/BackTab 由面板页签消费，不能被根层 Normal 的权限模式循环抢走。
    // 搜索框 handler 同优先级且先注册；弹窗让路由两个 handler 自己判定。
    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::High,
        EventOptions { hit_test: true },
        move |event| {
            panel_handler::handle_panel_event(
                event,
                &panel_scope,
                area,
                selected,
                highlighted_plugin,
                active_tab,
                discover,
                action_index,
                confirm_action,
                marketplace_confirmation,
                operation,
                detail_plugin,
                marketplace_detail,
                marketplace_detail_action,
                add_marketplace_input,
                add_marketplace_active,
            )
        },
    );

    #[cfg(test)]
    operation::tests::visit_mounted_panel(operation::tests::MountedPanel {
        operation,
        selected,
        highlighted_plugin,
        active_tab,
        discover,
        action_index,
        confirm_action,
        marketplace_confirmation,
        detail_plugin,
        marketplace_detail,
        marketplace_detail_action,
        add_marketplace_input,
        add_marketplace_active,
    });

    // ── 构建行 ──
    let sel = *selected.read();
    let current_tab = *active_tab.read();
    let detail_identity = detail_plugin.read().clone();
    // 记录本帧高亮的插件身份：Space 事件按身份解析，列表在两帧之间重排时
    // 不会把旧行号命中到替换项。
    *highlighted_plugin.write_no_update() =
        if current_tab == PluginViewTab::Installed && detail_identity.is_none() {
            plugins
                .get(sel)
                .map(|plugin| InstalledIdentity::new(plugin, current_scope()))
        } else {
            None
        };
    let ai = *action_index.read();
    let scroll_start =
        peri_tui_components::list_nav::scroll_start_for_selected(sel, count, VISIBLE_ITEMS);

    // cursor blink toggle for Discover search box
    let show_cursor = {
        let now = peri_time::monotonic_now();
        let mut last = cursor_last_toggle.write_no_update();
        if now.duration_since(*last).as_millis() >= 500 {
            let mut v = cursor_visible.write_no_update();
            *v = !*v;
            *last = now;
        }
        *cursor_visible.read()
    };

    let (styles, tabs) = {
        let theme = theme_def.read();
        (render::Styles::new(&theme), TabStyles::panel(&theme))
    };
    let width = area.map_or(80, |rect| rect.width);
    let mut lines: Vec<Line<'_>> = Vec::new();

    // ── tab bar ──
    let labels = [
        (PluginViewTab::Installed, "panel-plugin-tab-installed"),
        (PluginViewTab::Discover, "panel-plugin-tab-discover"),
        (PluginViewTab::Marketplaces, "panel-plugin-tab-marketplaces"),
        (PluginViewTab::Errors, "panel-plugin-tab-errors"),
    ];
    lines.push(Line::from_iter(labels.into_iter().map(|(tab, key)| {
        tabs.span(format!("  {}  ", i18n::tr(key)), current_tab == tab)
    })));

    // ── Content ──
    // 检查 discover detail 模式
    let discover_read = discover.read();
    if let Some(dp) = discover_read.detail.as_ref() {
        self::render::render_discover_detail(&mut lines, dp, discover_read.detail_action, &styles);
    } else if let Some(identity) = marketplace_detail.read().as_ref() {
        if let Some(entry) = identity.resolve(&catalog, &current_scope()) {
            let ma = *marketplace_detail_action.read();
            // Title
            lines.push(Line::from(vec![Span::styled(
                i18n::tr_args(
                    "panel-plugin-detail-title",
                    &[("name".into(), FluentValue::from(entry.name.clone()))],
                ),
                styles.heading,
            )]));
            lines.push(Line::from(""));
            // Source
            let source_display: String = entry.source_label.chars().take(60).collect();
            lines.push(Line::from(vec![
                Span::styled(
                    format!(
                        "    {}: ",
                        i18n::tr("panel-plugin-discover-field-marketplace")
                    ),
                    styles.muted,
                ),
                Span::styled(source_display, styles.dim),
            ]));
            lines.push(Line::from(""));
            // Actions
            lines.push(Line::from(vec![Span::styled(
                format!("  {}", i18n::tr("panel-plugin-detail-actions")),
                styles.heading,
            )]));
            lines.push(Line::from(""));
            let actions: [String; 2] = [
                i18n::tr("panel-plugin-marketplace-action-refresh"),
                i18n::tr("panel-plugin-marketplace-action-delete"),
            ];
            {
                let iteration_items = actions.iter().enumerate();
                for (i, action_label) in iteration_items {
                    let row = styles.rows.row(i == ma);
                    lines.push(Line::from(vec![
                        row.compact_prefix(),
                        Span::styled(format!("    {}", action_label), row.label),
                    ]));
                }
            }
        }
    } else if let Some(identity) = detail_identity.as_ref() {
        if let Some(p) = identity.resolve(&plugins, &current_scope()) {
            let confirm_text = confirm_action.read().clone();
            self::render::render_detail(&mut lines, p, ai, &styles, confirm_text.as_deref());
        }
    } else {
        match current_tab {
            PluginViewTab::Installed => self::render::render_installed(
                &mut lines,
                &plugins,
                sel,
                scroll_start,
                VISIBLE_ITEMS,
                count,
                &styles,
            ),
            PluginViewTab::Discover => {
                let local = self::data::get_discover_cache();
                let items = discover_read.visible_items(&local);
                let scroll = peri_tui_components::list_nav::scroll_start_for_selected(
                    discover_read.selected,
                    items.len(),
                    VISIBLE_ITEMS,
                );
                self::render::render_discover_list(
                    &mut lines,
                    &discover_read,
                    show_cursor,
                    &items,
                    width,
                    &theme_def.read(),
                    scroll,
                    VISIBLE_ITEMS,
                    &styles,
                )
            }
            PluginViewTab::Marketplaces => self::render::render_marketplaces(
                &mut lines,
                sel,
                &styles,
                operation.read().pending_action() == Some("refresh_marketplace"),
                (*add_marketplace_active.read()).then_some(&*add_marketplace_input.read()),
                width,
                &theme_def.read(),
                confirm_action.read().clone().as_deref(),
                marketplace_confirmation
                    .read()
                    .as_ref()
                    .map(|key| key.name.as_str()),
            ),
            PluginViewTab::Errors => self::render::render_errors(&mut lines, &plugins, &styles),
        }
    }

    // ── footer ──
    // 本面板只合并「会话不可用」与本来源（plugin/list）的失败；其它服务的错误
    // 不在这里显示，也不据此判定插件投影失败。只复制必要文本，不跨渲染持有读锁。
    let projection_error_text = projection_error.read().clone();
    let plugin_error_text = plugin_error.read().clone();
    let source_error = projection_error_text
        .as_ref()
        .or(plugin_error_text.as_ref());
    let footer_text = if *add_marketplace_active.read() {
        i18n::tr("panel-plugin-marketplace-add-input-footer").to_string()
    } else if let Some(error) = source_error {
        format!("{}: {}", i18n::tr("panel-plugin-operation-failed"), error)
    } else if let Some(error) = operation.read().error.as_ref() {
        format!("{}: {}", i18n::tr("panel-plugin-operation-status"), error)
    } else if let Some(op) = operation.read().pending_action() {
        format!(
            "{}... {}",
            action_label(op),
            i18n::tr("panel-plugin-operation-wait-hint")
        )
    } else if confirm_action.read().is_some() {
        i18n::tr("panel-plugin-confirm-hint")
    } else if discover_read.detail.is_some() {
        i18n::tr("panel-plugin-detail-hint")
    } else if detail_identity.is_some() {
        i18n::tr("panel-plugin-detail-hint")
    } else if marketplace_detail.read().is_some() {
        i18n::tr("panel-plugin-marketplace-detail-hint")
    } else {
        // 列表态 Enter 语义按 tab 不同，提示随之选择。
        match current_tab {
            // 首行 Enter 激活「添加市场」输入，其余行 Enter 进市场详情。
            PluginViewTab::Marketplaces => i18n::tr("panel-plugin-marketplace-hint-keys"),
            // 错误行不可展开，Enter 切回已安装视图。
            PluginViewTab::Errors => i18n::tr("panel-plugin-errors-hint-keys"),
            // Installed / Discover：Enter 进详情。
            PluginViewTab::Installed | PluginViewTab::Discover => {
                i18n::tr("panel-plugin-list-hint")
            }
        }
    };
    lines.push(Line::from(vec![Span::styled(footer_text, styles.muted)]));

    let content = Paragraph::new(ratatui::text::Text::from(lines));

    panel_shell!(PanelKind::Plugin, {
        Text(text: content)
    })
}

// ── Action list ──────────────────────────────────────────────────────

pub(super) fn action_list(enabled: bool) -> Vec<&'static str> {
    let mut actions = Vec::new();
    if enabled {
        actions.push("disable");
    } else {
        actions.push("enable");
    }
    actions.push("uninstall");
    actions.push("update");
    actions.push("back");
    actions
}

pub(super) fn action_label(action: &str) -> String {
    match action {
        "disable" => i18n::tr("panel-plugin-action-disable"),
        "enable" => i18n::tr("panel-plugin-action-enable"),
        "uninstall" => i18n::tr("panel-plugin-action-uninstall"),
        "update" => i18n::tr("panel-plugin-action-update"),
        "install" => i18n::tr("panel-plugin-action-install"),
        "add_marketplace" => i18n::tr("panel-plugin-marketplace-add-label"),
        "delete_marketplace" => i18n::tr("panel-plugin-marketplace-action-delete"),
        "refresh_marketplace" => i18n::tr("panel-plugin-marketplace-action-refresh"),
        "back" => i18n::tr("panel-plugin-action-back"),
        _ => action.to_string(),
    }
}

pub(super) fn close_panel() {
    crate::kit::panel_registry::close_active_panel();
}

use crate::kit::atoms::ACTIVE_SESSION_ID;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

use crate::kit::atoms::LANG_VERSION;

use crate::kit::atoms::PLUGIN_LIST;

use crate::kit::atoms::PluginSummary;

use crate::kit::atoms::PluginViewTab;

use crate::kit::atoms::RENDER_HEARTBEAT;

use crate::kit::atoms::PLUGIN_PROJECTION_ERROR;

use crate::kit::atoms::SERVICE_PROJECTION_ERROR;
