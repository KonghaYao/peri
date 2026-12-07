//! ratatui-kit PluginPanel v2 component.
//!
//! v2 Phase 2: 4-tab multi-view with dual-mode (list/detail) state machine.
//! ←/→ 切换视图，↑/↓ 导航，Enter 进详情/执行操作，Esc 返回列表。
//! 无 ScrollView——避免其内置 handler 与自定义 ↑/↓ 冲突。

use super::{data, discover, identity, operation, panel_handler, render, search_handler};

use crate::app::panel_types::PanelKind;
use crate::application::operations::OperationScope;
use crate::i18n;
use peri_tui_components::textarea::TextAreaState;

use fluent_bundle::FluentValue;
use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::panel_mouse::AreaTracker;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::style::Style;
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
    let add_marketplace_input = hooks.use_state(TextAreaState::default);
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
    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::Normal,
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

    let guard = theme_def.read();
    let title_style = Style::new().fg(guard.component.panel.title).bold();
    let primary_style = Style::new().fg(guard.semantic.text.primary);
    let bold_style = Style::new().fg(guard.semantic.text.primary).bold();
    let muted_style = Style::new().fg(guard.semantic.text.muted);
    let dim_style = Style::new().fg(guard.semantic.text.dim);
    let error_style = Style::new().fg(guard.semantic.status.error);
    let warning_color = guard.semantic.status.warning;
    let success_color = guard.semantic.status.success;
    let title_color = guard.component.panel.title;
    // 激活 tab 是填充块：底色取 selection 表面，不用前景 token（dark / dracula
    // 下 `panel.title` 等于 `text.primary`，会白底白字）。
    let active_tab_style = Style::new()
        .fg(guard.semantic.text.primary)
        .bg(guard.semantic.surface.selection)
        .bold();
    let inactive_tab_style = muted_style;

    let mut lines: Vec<Line<'_>> = Vec::new();

    // ── tab bar ──
    lines.push(Line::from(vec![
        Span::styled(
            format!("  {}  ", i18n::tr("panel-plugin-tab-installed")),
            if current_tab == PluginViewTab::Installed {
                active_tab_style
            } else {
                inactive_tab_style
            },
        ),
        Span::styled(
            format!("  {}  ", i18n::tr("panel-plugin-tab-discover")),
            if current_tab == PluginViewTab::Discover {
                active_tab_style
            } else {
                inactive_tab_style
            },
        ),
        Span::styled(
            format!("  {}  ", i18n::tr("panel-plugin-tab-marketplaces")),
            if current_tab == PluginViewTab::Marketplaces {
                active_tab_style
            } else {
                inactive_tab_style
            },
        ),
        Span::styled(
            format!("  {}  ", i18n::tr("panel-plugin-tab-errors")),
            if current_tab == PluginViewTab::Errors {
                active_tab_style
            } else {
                inactive_tab_style
            },
        ),
    ]));

    // ── Content ──
    // 检查 discover detail 模式
    let discover_read = discover.read();
    // 光标闪烁只在 Discover 列表页聚焦时可见；detail 页没有搜索光标。
    SEARCH_CURSOR_VISIBLE.store(
        *active_tab.read() == PluginViewTab::Discover
            && discover_read.detail.is_none()
            && discover_read.focused,
        Ordering::Relaxed,
    );
    if let Some(dp) = discover_read.detail.as_ref() {
        self::render::render_discover_detail(
            &mut lines,
            dp,
            discover_read.detail_action,
            bold_style,
            muted_style,
            dim_style,
            primary_style,
            success_color,
            title_color,
            title_style,
        );
    } else if let Some(identity) = marketplace_detail.read().as_ref() {
        if let Some(entry) = identity.resolve(&catalog, &current_scope()) {
            let ma = *marketplace_detail_action.read();
            // Title
            lines.push(Line::from(vec![Span::styled(
                i18n::tr_args(
                    "panel-plugin-detail-title",
                    &[("name".into(), FluentValue::from(entry.name.clone()))],
                ),
                bold_style,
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
                    muted_style,
                ),
                Span::styled(source_display, dim_style),
            ]));
            lines.push(Line::from(""));
            // Actions
            lines.push(Line::from(vec![Span::styled(
                format!("  {}", i18n::tr("panel-plugin-detail-actions")),
                bold_style,
            )]));
            lines.push(Line::from(""));
            let actions: [String; 2] = [
                i18n::tr("panel-plugin-marketplace-action-refresh"),
                i18n::tr("panel-plugin-marketplace-action-delete"),
            ];
            {
                let iteration_items = actions.iter().enumerate();
                for (i, action_label) in iteration_items {
                    let is_selected = i == ma;
                    let cursor = if is_selected { ">" } else { " " };
                    let style = if is_selected {
                        title_style
                    } else {
                        primary_style
                    };
                    lines.push(Line::from(vec![
                        Span::styled(format!("{} ", cursor), Style::new().fg(title_color)),
                        Span::styled(format!("    {}", action_label), style),
                    ]));
                }
            }
        }
    } else if let Some(identity) = detail_identity.as_ref() {
        if let Some(p) = identity.resolve(&plugins, &current_scope()) {
            let confirm_text = confirm_action.read().clone();
            self::render::render_detail(
                &mut lines,
                p,
                ai,
                bold_style,
                muted_style,
                dim_style,
                primary_style,
                error_style,
                success_color,
                title_color,
                title_style,
                confirm_text.as_deref(),
                warning_color,
            );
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
                bold_style,
                muted_style,
                dim_style,
                primary_style,
                title_style,
                error_style,
                success_color,
                title_color,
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
                    &discover_read.editor.text,
                    show_cursor && discover_read.focused,
                    &discover_read.status,
                    &items,
                    discover_read.selected,
                    scroll,
                    VISIBLE_ITEMS,
                    bold_style,
                    muted_style,
                    dim_style,
                    primary_style,
                    error_style,
                    success_color,
                    title_color,
                    title_style,
                )
            }
            PluginViewTab::Marketplaces => self::render::render_marketplaces(
                &mut lines,
                sel,
                bold_style,
                muted_style,
                success_color,
                warning_color,
                error_style,
                operation.read().pending_action() == Some("refresh_marketplace"),
                *add_marketplace_active.read(),
                add_marketplace_input.read().text.as_str(),
                confirm_action.read().clone().as_deref(),
                marketplace_confirmation
                    .read()
                    .as_ref()
                    .map(|key| key.name.as_str()),
            ),
            PluginViewTab::Errors => self::render::render_errors(
                &mut lines,
                &plugins,
                bold_style,
                muted_style,
                dim_style,
                error_style,
            ),
        }
    }

    // ── footer ──
    let footer_text = if *add_marketplace_active.read() {
        i18n::tr("panel-plugin-marketplace-add-input-footer").to_string()
    } else if let Some(error) = projection_error.read().as_ref() {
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
    lines.push(Line::from(vec![Span::styled(footer_text, muted_style)]));

    drop(guard);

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

use std::sync::atomic::{AtomicBool, Ordering};

use crate::kit::atoms::ACTIVE_PANEL;

use crate::kit::atoms::ACTIVE_SESSION_ID;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

use crate::kit::atoms::LANG_VERSION;

use crate::kit::atoms::PLUGIN_LIST;

use crate::kit::atoms::PluginSummary;

use crate::kit::atoms::PluginViewTab;

use crate::kit::atoms::RENDER_HEARTBEAT;

use crate::kit::atoms::SERVICE_PROJECTION_ERROR;

/// Discover 搜索框光标是否在屏并处于聚焦态；动画心跳的 gate 输入。
static SEARCH_CURSOR_VISIBLE: AtomicBool = AtomicBool::new(false);

pub(crate) fn search_cursor_visible() -> bool {
    SEARCH_CURSOR_VISIBLE.load(Ordering::Relaxed) && ACTIVE_PANEL.get() == Some(PanelKind::Plugin)
}
