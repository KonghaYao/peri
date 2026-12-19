use crate::i18n;

use fluent_bundle::FluentValue;
use peri_theme::theme::ThemeDefinition;
use peri_tui_components::list::ListRowStyles;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;

use super::DiscoverDetailAction;
use super::MsStatus;
use super::PluginSearchResultItem;
use super::SearchState;

/// 各页签共享同一份主题快照，渲染时不再传递可互换的颜色和样式参数。
pub(super) struct Styles {
    pub(super) rows: ListRowStyles,
    pub(super) heading: Style,
    pub(super) muted: Style,
    pub(super) dim: Style,
    success: Style,
    error: Style,
    warning: Style,
}

impl Styles {
    pub(super) fn new(theme: &ThemeDefinition) -> Self {
        let sem = &theme.semantic;
        Self {
            rows: ListRowStyles::panel(theme),
            heading: Style::new().fg(sem.text.primary).bold(),
            muted: Style::new().fg(sem.text.muted),
            dim: Style::new().fg(sem.text.dim),
            success: Style::new().fg(sem.status.success),
            error: Style::new().fg(sem.status.error),
            warning: Style::new().fg(sem.status.warning),
        }
    }
}

// ── Render: Installed list ────────────────────────────────────────────

pub(super) fn render_installed(
    lines: &mut Vec<Line<'_>>,
    plugins: &[PluginSummary],
    sel: usize,
    scroll_start: usize,
    visible: usize,
    count: usize,
    styles: &Styles,
) {
    lines.push(Line::from(vec![Span::styled(
        i18n::tr_args(
            "panel-plugin-stats",
            &[("count".into(), FluentValue::from(count as i64))],
        ),
        styles.heading,
    )]));
    lines.push(Line::from(""));

    if plugins.is_empty() {
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("panel-plugin-empty"),
            styles.muted,
        )]));
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("panel-plugin-empty-hint"),
            styles.muted,
        )]));
    } else {
        {
            let iteration_items = plugins.iter().enumerate().skip(scroll_start).take(visible);
            for (i, p) in iteration_items {
                let row = styles.rows.row(i == sel);

                // Status icon
                let (icon, icon_style) = if p.load_error.is_some() {
                    ("✗", styles.error)
                } else if !p.enabled {
                    ("◯", styles.muted)
                } else {
                    ("✓", styles.success)
                };

                lines.push(Line::from(vec![
                    row.prefix(),
                    Span::styled(format!("{} ", icon), icon_style),
                    Span::styled(p.name.clone(), row.label),
                    Span::styled(
                        format!(
                            " v{}",
                            if p.version.is_empty() {
                                i18n::tr("panel-plugin-version-unknown")
                            } else {
                                p.version.clone()
                            }
                        ),
                        styles.muted,
                    ),
                ]));
                if !p.description.is_empty() {
                    lines.push(Line::from(vec![Span::styled(
                        format!("     {}", p.description),
                        styles.dim,
                    )]));
                } else {
                    lines.push(Line::from(""));
                }
                let root: String = p.root.chars().take(72).collect();
                lines.push(Line::from(vec![Span::styled(
                    format!("     {}", root),
                    styles.dim,
                )]));
                // extras with i18n labels
                let mut extras: Vec<String> = Vec::new();
                if p.skills_count > 0 {
                    extras.push(format!(
                        "{}:{}",
                        i18n::tr("panel-plugin-field-skills"),
                        p.skills_count
                    ));
                }
                if p.commands_count > 0 {
                    extras.push(format!(
                        "{}:{}",
                        i18n::tr("panel-plugin-field-commands"),
                        p.commands_count
                    ));
                }
                if p.agents_count > 0 {
                    extras.push(format!(
                        "{}:{}",
                        i18n::tr("panel-plugin-field-agents"),
                        p.agents_count
                    ));
                }
                if p.mcp_count > 0 {
                    extras.push(format!(
                        "{}:{}",
                        i18n::tr("panel-plugin-field-mcp"),
                        p.mcp_count
                    ));
                }
                let extra = if extras.is_empty() {
                    String::from("—")
                } else {
                    extras.join(" · ")
                };
                lines.push(Line::from(vec![Span::styled(
                    format!("     {}", extra),
                    styles.dim,
                )]));
                lines.push(Line::from(""));
            }
        }
    }
}

// ── Render: Detail + Actions ─────────────────────────────────────────

pub(super) fn render_detail(
    lines: &mut Vec<Line<'_>>,
    p: &PluginSummary,
    action_index: usize,
    styles: &Styles,
    confirm_action_text: Option<&str>,
) {
    // Title
    lines.push(Line::from(vec![Span::styled(
        i18n::tr_args(
            "panel-plugin-detail-title",
            &[("name".into(), FluentValue::from(p.name.clone()))],
        ),
        styles.heading,
    )]));
    lines.push(Line::from(""));

    // Status
    let (status_text, status_style) = if p.load_error.is_some() {
        (
            format!("  ✗ {}", i18n::tr("panel-plugin-detail-error")),
            styles.error,
        )
    } else if !p.enabled {
        (
            format!("  ◯ {}", i18n::tr("panel-plugin-status-disabled")),
            styles.muted,
        )
    } else {
        (
            format!("  ✓ {}", i18n::tr("panel-plugin-status-enabled")),
            styles.success,
        )
    };
    lines.push(Line::from(vec![Span::styled(status_text, status_style)]));
    lines.push(Line::from(""));

    // Fields
    let fields: [(&str, &dyn Fn() -> String); 4] = [
        ("panel-plugin-detail-marketplace", &|| p.marketplace.clone()),
        ("panel-plugin-detail-author", &|| {
            p.author.clone().unwrap_or_else(|| "—".to_string())
        }),
        ("panel-plugin-detail-path", &|| p.root.clone()),
        ("panel-plugin-detail-scope", &|| {
            p.install_scope.clone().unwrap_or_else(|| "—".into())
        }),
    ];
    for (label_key, get_value) in &fields {
        lines.push(Line::from(vec![
            Span::styled(format!("    {}: ", i18n::tr(label_key)), styles.muted),
            Span::styled(get_value(), styles.dim),
        ]));
    }
    lines.push(Line::from(""));

    // Capabilities
    let caps: [(&str, usize); 4] = [
        ("panel-plugin-field-skills", p.skills_count),
        ("panel-plugin-field-commands", p.commands_count),
        ("panel-plugin-field-agents", p.agents_count),
        ("panel-plugin-field-mcp", p.mcp_count),
    ];
    for (label_key, count) in &caps {
        let value = if *count > 0 {
            count.to_string()
        } else {
            "—".to_string()
        };
        lines.push(Line::from(vec![
            Span::styled(format!("    {}: ", i18n::tr(label_key)), styles.muted),
            Span::styled(value, styles.dim),
        ]));
    }

    // Load error
    if let Some(ref err) = p.load_error {
        lines.push(Line::from(""));
        let err_text: String = err.chars().take(72).collect();
        lines.push(Line::from(vec![Span::styled(
            format!("    {}", err_text),
            styles.error,
        )]));
    }

    // Action menu
    lines.push(Line::from(""));
    lines.push(Line::from(vec![Span::styled(
        format!("  {}", i18n::tr("panel-plugin-detail-actions")),
        styles.heading,
    )]));
    lines.push(Line::from(""));

    // Confirm hint (if in confirm mode)
    if let Some(action) = confirm_action_text {
        let confirm_key = match action {
            "uninstall" => "panel-plugin-confirm-uninstall",
            "delete_marketplace" => "panel-plugin-confirm-delete-mp",
            _ => "panel-plugin-confirm-uninstall",
        };
        lines.push(Line::from(vec![Span::styled(
            format!("  {}", i18n::tr(confirm_key)),
            styles.warning,
        )]));
        lines.push(Line::from(""));
    }

    let actions = super::action_list(p.enabled);
    {
        let iteration_items = actions.iter().enumerate();
        for (i, action) in iteration_items {
            let row = styles.rows.row(i == action_index);
            lines.push(Line::from(vec![
                Span::raw(" "),
                row.prefix(),
                Span::styled(format!("    {}", super::action_label(action)), row.label),
            ]));
        }
    }
}

// ── Render: Discover List ─────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(super) fn render_discover_list(
    lines: &mut Vec<Line<'_>>,
    search_text: &str,
    show_cursor: bool,
    search_state: &SearchState,
    items: &[&PluginSearchResultItem],
    sel: usize,
    scroll_start: usize,
    visible: usize,
    styles: &Styles,
) {
    lines.push(Line::from(vec![Span::styled("  Discover", styles.heading)]));
    lines.push(Line::from(""));

    // Search/filter box — simplified single-line input style
    {
        let display: String = search_text.chars().collect();
        let cursor = if show_cursor { "▌" } else { " " };
        let placeholder = if display.is_empty() {
            i18n::tr("panel-plugin-discover-input")
        } else {
            "".to_string()
        };
        lines.push(Line::from(vec![Span::styled(
            format!("  > {}{}{}", display, cursor, placeholder),
            styles.muted,
        )]));
    }
    lines.push(Line::from(""));

    // Early return for search state
    match search_state {
        SearchState::Loading => {
            lines.push(Line::from(vec![Span::styled(
                i18n::tr("panel-plugin-search-loading"),
                styles.muted,
            )]));
            return;
        }
        SearchState::Error(msg) => {
            lines.push(Line::from(vec![Span::styled(
                i18n::tr_args(
                    "panel-plugin-search-error",
                    &[("error".into(), FluentValue::from(msg.clone()))],
                ),
                styles.error,
            )]));
            return;
        }
        SearchState::Idle => {}
    }

    if items.is_empty() {
        if search_text.is_empty() {
            lines.push(Line::from(vec![Span::styled(
                i18n::tr("panel-plugin-discover-empty"),
                styles.muted,
            )]));
        } else {
            lines.push(Line::from(vec![Span::styled(
                i18n::tr("panel-plugin-search-no-results"),
                styles.muted,
            )]));
        }
    } else {
        {
            let iteration_items = items.iter().enumerate().skip(scroll_start).take(visible);
            for (i, item) in iteration_items {
                let row = styles.rows.row(i == sel);

                // 已安装标记
                let installed_mark = {
                    let store = PLUGIN_LIST.state();
                    let installed_guard = store.read();
                    let installed_ids: std::collections::HashSet<&str> =
                        installed_guard.iter().map(|p| p.name.as_str()).collect();
                    if installed_ids.contains(item.name.as_str()) {
                        " \u{2713}"
                    } else {
                        ""
                    }
                };

                // Name + version + marketplace
                lines.push(Line::from(vec![
                    row.compact_prefix(),
                    Span::styled(format!("{} v{}  ", item.name, item.version), row.label),
                    Span::styled(
                        format!("({}){}", item.marketplace, installed_mark),
                        styles.dim,
                    ),
                ]));

                // Description (truncated)
                let desc: String = if item.description.is_empty() {
                    "—".into()
                } else {
                    item.description.chars().take(60).collect()
                };
                lines.push(Line::from(vec![Span::styled(
                    format!("    {}", desc),
                    styles.dim,
                )]));
                lines.push(Line::from(""));
            }
        }
    }
}

// ── Render: Discover Detail ───────────────────────────────────────────

pub(super) fn render_discover_detail(
    lines: &mut Vec<Line<'_>>,
    dp: &PluginSearchResultItem,
    action_cursor: usize,
    styles: &Styles,
) {
    // Title
    lines.push(Line::from(vec![Span::styled(
        i18n::tr_args(
            "panel-plugin-detail-title",
            &[("name".into(), FluentValue::from(dp.name.clone()))],
        ),
        styles.heading,
    )]));
    lines.push(Line::from(""));

    // Fields
    {
        let fields: [(&str, &str); 4] = [
            ("panel-plugin-discover-field-version", &dp.version),
            ("panel-plugin-discover-field-marketplace", &dp.marketplace),
            (
                "panel-plugin-discover-field-author",
                dp.author.as_deref().unwrap_or("—"),
            ),
            (
                "panel-plugin-discover-field-description",
                if dp.description.is_empty() {
                    "—"
                } else {
                    &dp.description
                },
            ),
        ];
        for (label_key, value) in &fields {
            let truncated: String = value.chars().take(60).collect();
            lines.push(Line::from(vec![
                Span::styled(format!("    {}: ", i18n::tr(label_key)), styles.muted),
                Span::styled(truncated, styles.dim),
            ]));
        }
    }
    lines.push(Line::from(""));

    // Action menu
    lines.push(Line::from(vec![Span::styled(
        format!("  {}", i18n::tr("panel-plugin-detail-actions")),
        styles.heading,
    )]));
    lines.push(Line::from(""));

    {
        let iteration_items = DiscoverDetailAction::ALL.iter().enumerate();
        for (i, action) in iteration_items {
            let row = styles.rows.row(i == action_cursor);
            lines.push(Line::from(vec![
                row.compact_prefix(),
                Span::styled(format!("    {}", action.label()), row.label),
            ]));
        }
    }
}

// ── Obsolete: Render Discover (search box only) ────────────────────────

// ── Render: Marketplaces ─────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(super) fn render_marketplaces(
    lines: &mut Vec<Line<'_>>,
    sel: usize,
    styles: &Styles,
    refreshing: bool,
    add_active: bool,
    add_input: &str,
    confirm_action_text: Option<&str>,
    operation_name: Option<&str>,
) {
    // Show confirmation dialog for marketplace delete
    if let Some(action) = confirm_action_text
        && action == "delete_marketplace"
    {
        let name = operation_name.unwrap_or_default();
        lines.push(Line::from(vec![Span::styled(
            format!("  {}: {}", i18n::tr("panel-plugin-confirm-delete-mp"), name),
            styles.warning,
        )]));
        lines.push(Line::from(""));
        return;
    }

    lines.push(Line::from(vec![Span::styled(
        "  Marketplaces",
        styles.heading,
    )]));
    lines.push(Line::from(""));

    let entries = super::data::get_marketplace_cache();

    // Add Marketplace 行 (item 0)
    if add_active {
        let display: String = add_input.chars().take(40).collect();
        lines.push(Line::from(vec![
            Span::styled("  > ", styles.heading),
            Span::styled(
                format!(
                    "{} {}",
                    i18n::tr("panel-plugin-marketplace-add-label"),
                    display
                ),
                styles.heading,
            ),
        ]));
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("panel-plugin-marketplace-add-url-hint"),
            styles.muted,
        )]));
    } else {
        let row = styles.rows.row(sel == 0);
        lines.push(Line::from(vec![
            row.prefix(),
            Span::styled(
                format!("+ {}", i18n::tr("panel-plugin-marketplaces-add")),
                row.label,
            ),
        ]));
    }
    lines.push(Line::from(""));

    // Marketplace 条目
    {
        let iteration_items = entries.iter().enumerate();
        for (i, entry) in iteration_items {
            let row = styles.rows.row(sel == i + 1);

            // 状态图标
            let (icon, icon_style) = match entry.status {
                MsStatus::Cached => ("●", styles.success),
                MsStatus::Stale => ("○", styles.muted),
                MsStatus::Failed => ("✗", styles.error),
                MsStatus::NotFound => ("○", styles.muted),
            };
            let status_text = match entry.status {
                MsStatus::Cached => "cached",
                MsStatus::Stale => "stale",
                MsStatus::Failed => "failed",
                MsStatus::NotFound => "not fetched",
            };

            lines.push(Line::from(vec![
                row.prefix(),
                Span::styled(format!("{} ", icon), icon_style),
                Span::styled(format!("{} ", entry.name), row.label),
                Span::styled(format!("({})", status_text), styles.muted),
            ]));

            // 第二行: source + stats
            let stats = format!(
                "{}: {}  |  plugins: {}  |  installed: {}",
                if entry.auto_update { "auto" } else { "manual" },
                entry.source_label.chars().take(30).collect::<String>(),
                entry.plugin_count,
                entry.installed_count,
            );
            lines.push(Line::from(vec![Span::styled(
                format!("     {}", stats),
                styles.muted,
            )]));
            lines.push(Line::from(""));
        }
    }

    // Footer hints：列表态提示由 PluginPanel 主组件按 tab 统一给出，此处只保留刷新中状态
    if refreshing {
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("panel-plugin-marketplace-refreshing"),
            styles.warning,
        )]));
    }
}

// ── Render: Errors ────────────────────────────────────────────────────

pub(super) fn render_errors(lines: &mut Vec<Line<'_>>, plugins: &[PluginSummary], styles: &Styles) {
    let errors: Vec<&PluginSummary> = plugins.iter().filter(|p| p.load_error.is_some()).collect();
    lines.push(Line::from(vec![Span::styled(
        format!(
            "  {} ({})",
            i18n::tr("panel-plugin-errors-title"),
            errors.len()
        ),
        styles.heading,
    )]));
    lines.push(Line::from(""));

    if errors.is_empty() {
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("panel-plugin-errors-empty"),
            styles.muted,
        )]));
    } else {
        for p in &errors {
            lines.push(Line::from(vec![Span::styled(
                format!("  ✗ {} v{}", p.name, p.version),
                styles.error,
            )]));
            if let Some(ref err) = p.load_error {
                let err_text: String = err.chars().take(72).collect();
                lines.push(Line::from(vec![Span::styled(
                    format!("      {}", err_text),
                    styles.dim,
                )]));
            }
            lines.push(Line::from(""));
        }
    }
}

use crate::kit::atoms::PLUGIN_LIST;

use crate::kit::atoms::PluginSummary;
