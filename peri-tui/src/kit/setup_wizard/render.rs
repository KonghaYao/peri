use crate::app::setup_wizard;
use crate::app::setup_wizard::FormField;
use crate::app::setup_wizard::FormMode;
use crate::app::setup_wizard::LANGUAGE_OPTIONS;
use crate::app::setup_wizard::PROVIDER_PRESETS;
use crate::app::setup_wizard::SetupSource;
use crate::app::setup_wizard::SetupWizardState;
use crate::i18n;
use peri_tui_components::button::{ButtonChrome, ButtonTone};
use peri_tui_components::form::FormStyles;
use peri_tui_components::panel_mouse::{ListLayout, hit_row};
use peri_tui_components::text::truncate_to_width;
use ratatui_kit::ratatui::layout::Rect;
use ratatui_kit::ratatui::style::Modifier;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

// ── 辅助渲染函数 ──────────────────────────────────────────────────────────────

fn navigation_hints(styles: &FormStyles, escape: &str) -> Line<'static> {
    styles.hints([
        ("Enter", i18n::tr("setup-key-confirm")),
        ("↑/↓", i18n::tr("setup-key-select")),
        ("Esc", i18n::tr(escape)),
    ])
}

fn render_cursor_items(
    items: impl IntoIterator<Item = (String, String)>,
    cursor: usize,
    styles: &FormStyles,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (index, (label, description)) in items.into_iter().enumerate() {
        let focused = index == cursor;
        let row = styles.rows.row(focused);
        lines.push(Line::from(vec![
            styles.marker(focused),
            Span::styled(label, row.label),
        ]));
        if !description.is_empty() {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(description, row.detail),
            ]));
        }
        lines.push(Line::from(""));
    }
    lines
}

// ── 各步骤渲染 ────────────────────────────────────────────────────────────────

pub(super) fn render_language_step(
    state: &SetupWizardState,
    styles: &FormStyles,
) -> (String, Vec<Line<'static>>) {
    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(i18n::tr("setup-language-prompt"), styles.dim)),
        Line::from(""),
    ];

    let items = LANGUAGE_OPTIONS
        .iter()
        .map(|(_, name)| (name.to_string(), String::new()));
    lines.extend(render_cursor_items(items, state.language_cursor, styles));

    lines.push(Line::from(""));
    lines.push(navigation_hints(styles, "setup-key-quit"));

    ("setup-language-title".to_string(), lines)
}

pub(super) fn render_choose_step(
    state: &SetupWizardState,
    styles: &FormStyles,
) -> (String, Vec<Line<'static>>) {
    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(i18n::tr("setup-choose-provider"), styles.dim)),
        Line::from(""),
    ];

    let items = SetupSource::ALL
        .iter()
        .map(|src| (i18n::tr(src.label()), i18n::tr(src.description())));
    lines.extend(render_cursor_items(items, state.choose_cursor, styles));

    // 迁移失败错误提示
    if let Some(ref err) = state.submit_error {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!("  ⚠ {}", err),
            styles.error,
        )));
    }

    lines.push(Line::from(""));
    lines.push(navigation_hints(styles, "setup-key-back"));

    ("setup-welcome-title".to_string(), lines)
}

pub(super) fn render_chatgpt_step(
    state: &SetupWizardState,
    styles: &FormStyles,
) -> (String, Vec<Line<'static>>) {
    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            i18n::tr("setup-chatgpt-intro"),
            styles.text.add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            i18n::tr("setup-chatgpt-login-step"),
            styles.accent,
        )),
        Line::from(Span::styled(
            i18n::tr("setup-chatgpt-login-detail"),
            styles.dim,
        )),
        Line::from(""),
        Line::from(Span::styled(
            i18n::tr("setup-chatgpt-model-step"),
            styles.accent,
        )),
        Line::from(Span::styled(
            i18n::tr("setup-chatgpt-model-detail"),
            styles.dim,
        )),
        Line::from(""),
        Line::from(Span::styled(i18n::tr("setup-chatgpt-privacy"), styles.dim)),
        Line::from(""),
    ];
    lines.extend(render_cursor_items(
        vec![
            (i18n::tr("setup-chatgpt-continue"), String::new()),
            (i18n::tr("setup-chatgpt-cancel"), String::new()),
        ],
        state.chatgpt_cursor,
        styles,
    ));
    lines.push(navigation_hints(styles, "setup-key-back"));
    ("setup-chatgpt-title".to_string(), lines)
}

pub(super) fn render_preset_step(
    state: &SetupWizardState,
    styles: &FormStyles,
) -> (String, Vec<Line<'static>>) {
    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(i18n::tr("setup-preset-prompt"), styles.dim)),
        Line::from(""),
    ];

    // 一项一行，与 hit_item 的 item_rows 保持一致。
    for (index, preset) in PROVIDER_PRESETS.iter().enumerate() {
        let focused = index == state.preset_cursor;
        let row = styles.rows.row(focused);
        lines.push(Line::from(vec![
            styles.marker(focused),
            Span::styled(format!("{}  ", preset.name), row.label),
            Span::styled(preset.summary, row.detail),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(navigation_hints(styles, "setup-key-back"));

    ("setup-preset-title".to_string(), lines)
}

pub(super) fn render_form_step(
    state: &SetupWizardState,
    styles: &FormStyles,
    width: usize,
) -> (String, Vec<Line<'static>>) {
    match state.form_mode {
        FormMode::Browse => render_browse(state, styles, width),
        FormMode::Edit => render_edit(state, styles, width),
    }
}

fn model_lines(
    aliases: &[String; 4],
    styles: &FormStyles,
    width: usize,
    limit: usize,
) -> [Line<'static>; 4] {
    let labels = [
        FormField::FableModel,
        FormField::OpusModel,
        FormField::SonnetModel,
        FormField::HaikuModel,
    ]
    .map(|field| i18n::tr(field.i18n_key()));
    let column = labels.iter().map(|label| label.width()).max().unwrap_or(0);
    std::array::from_fn(|index| {
        let label = &labels[index];
        let padding = " ".repeat(column.saturating_sub(label.width()));
        let prefix = format!("     {label}{padding} → ");
        let budget = width.saturating_sub(prefix.width()).min(limit);
        Line::from(vec![
            Span::styled(prefix, styles.dim),
            Span::styled(truncate_to_width(&aliases[index], budget), styles.accent),
        ])
    })
}

fn render_browse(
    state: &SetupWizardState,
    styles: &FormStyles,
    width: usize,
) -> (String, Vec<Line<'static>>) {
    let mut lines = vec![Line::from("")];
    let submit_pos = state.providers.len();

    if state.providers.is_empty() {
        lines.push(Line::from(Span::styled(
            i18n::tr("setup-no-providers"),
            styles.dim,
        )));
        lines.push(Line::from(""));
    }

    for (idx, mp) in state.providers.iter().enumerate() {
        let is_cursor = idx == state.browse_cursor;
        let row = styles.rows.row(is_cursor);
        let check = if mp.selected {
            Span::styled("[✓] ", styles.accent)
        } else {
            Span::styled("[ ] ", styles.dim)
        };

        let key_summary = if mp.api_key.is_empty() {
            i18n::tr("setup-no-key")
        } else {
            setup_wizard::mask_api_key(&mp.api_key)
        };

        lines.push(Line::from(vec![
            styles.marker(is_cursor),
            check,
            Span::styled(
                format!("{} ", i18n::tr(mp.provider_type.label())),
                row.label,
            ),
            Span::styled(format!("({}) ", mp.provider_id), styles.dim),
            Span::styled(key_summary, row.detail),
        ]));

        if !mp.base_url.is_empty() {
            lines.push(Line::from(vec![
                Span::raw("     "),
                Span::styled(
                    truncate_to_width(&mp.base_url, width.saturating_sub(5).min(60)),
                    styles.dim,
                ),
            ]));
        }

        // 每个别名固定占一行，预览限制为 40 列。
        lines.push(Line::from(""));
        lines.extend(model_lines(&mp.aliases, styles, width, 40));
        lines.push(Line::from(""));
    }

    // Submit 错误提示
    if let Some(ref err) = state.submit_error {
        lines.push(Line::from(Span::styled(
            format!("  ⚠ {}", err),
            styles.error,
        )));
        lines.push(Line::from(""));
    }

    lines.push(styles.action(
        &i18n::tr("setup-submit"),
        ButtonTone::Primary,
        state.browse_cursor == submit_pos,
    ));
    lines.push(Line::from(""));
    lines.push(styles.hints([
        ("Enter", i18n::tr("setup-key-edit-submit")),
        ("Space", i18n::tr("setup-key-check")),
        ("↑/↓", i18n::tr("setup-key-select")),
        ("Esc", i18n::tr("setup-key-back")),
    ]));

    ("setup-configure-title".to_string(), lines)
}

#[derive(Clone, Copy)]
enum EditRow {
    Gap,
    Models,
    Field(FormField),
}

// The two sections keep their row positions even on narrow terminals. Mouse
// hit testing consumes exactly the same rows as the renderer.
const EDIT_ROWS: [EditRow; 13] = [
    EditRow::Gap,
    EditRow::Field(FormField::ProviderType),
    EditRow::Field(FormField::ProviderId),
    EditRow::Field(FormField::BaseUrl),
    EditRow::Field(FormField::TestConnectivity),
    EditRow::Field(FormField::ApiKey),
    EditRow::Gap,
    EditRow::Models,
    EditRow::Field(FormField::FableModel),
    EditRow::Field(FormField::OpusModel),
    EditRow::Field(FormField::SonnetModel),
    EditRow::Field(FormField::HaikuModel),
    EditRow::Field(FormField::Confirm),
];

pub(super) fn edit_field_at(mouse_row: u16, area: Rect) -> Option<FormField> {
    let index = hit_row(
        mouse_row,
        area,
        ListLayout {
            header_rows: 0,
            item_rows: 1,
            footer_rows: 0,
            visible_items: EDIT_ROWS.len() as u16,
            scroll_start: 0,
            item_count: EDIT_ROWS.len(),
        },
    )?;
    match EDIT_ROWS[index] {
        EditRow::Field(field) => Some(field),
        EditRow::Gap | EditRow::Models => None,
    }
}

fn render_edit(
    state: &SetupWizardState,
    styles: &FormStyles,
    width: usize,
) -> (String, Vec<Line<'static>>) {
    let Some(mp) = state.active_provider_ref() else {
        return (
            "setup-configure-title".to_string(),
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    "Internal error: invalid provider index",
                    styles.error,
                )),
            ],
        );
    };

    let provider_type = i18n::tr(mp.provider_type.label());
    let header = format!("{} ({})", provider_type, mp.provider_id);
    let type_value = format!("[{provider_type}]");
    // While editing, one masked cell per input character keeps the visual caret
    // in sync with insert/delete. The non-editing summary may be shorter.
    let api_display = if state.form_focus == FormField::ApiKey {
        peri_tui_components::input::MASK
            .to_string()
            .repeat(mp.api_key.chars().count())
    } else {
        setup_wizard::mask_api_key(&mp.api_key)
    };
    let (status, status_style) = if state.connectivity_in_progress {
        (i18n::tr("setup-connectivity-checking"), styles.running)
    } else {
        match &state.connectivity_result {
            Some((true, msg)) => (msg.clone(), styles.success),
            Some((false, msg)) => (msg.clone(), styles.error),
            None => (
                ButtonChrome::Filled.text(&i18n::tr("setup-test-connectivity")),
                styles.button(
                    ButtonTone::Secondary,
                    state.form_focus == FormField::TestConnectivity,
                ),
            ),
        }
    };

    let labels = EDIT_ROWS.map(|row| match row {
        EditRow::Field(FormField::ProviderId) if !mp.provider_id_is_editable() => {
            i18n::tr("setup-field-id-readonly")
        }
        EditRow::Field(field) => i18n::tr(field.i18n_key()),
        _ => String::new(),
    });
    // Reserve two cells for the marker and at least half the row for values.
    let column = labels
        .iter()
        .map(|label| label.width())
        .max()
        .unwrap_or(0)
        .min(width.saturating_sub(4) / 2);
    let mut lines = Vec::new();
    for (row, label) in EDIT_ROWS.into_iter().zip(labels) {
        let field = match row {
            EditRow::Gap => {
                lines.push(Line::from(""));
                continue;
            }
            EditRow::Models => {
                lines.push(Line::from(Span::styled(
                    i18n::tr("setup-model-label"),
                    styles.title,
                )));
                continue;
            }
            EditRow::Field(field) => field,
        };
        let focused = state.form_focus == field;
        let (value, style) = match field {
            FormField::ProviderType => (&type_value, styles.text.add_modifier(Modifier::BOLD)),
            FormField::ProviderId => (&mp.provider_id, styles.text),
            FormField::BaseUrl => (&mp.base_url, styles.text),
            FormField::TestConnectivity => (&status, status_style),
            FormField::ApiKey => (&api_display, styles.text),
            FormField::FableModel => (&mp.aliases[0], styles.text),
            FormField::OpusModel => (&mp.aliases[1], styles.text),
            FormField::SonnetModel => (&mp.aliases[2], styles.text),
            FormField::HaikuModel => (&mp.aliases[3], styles.text),
            FormField::Confirm => {
                lines.push(styles.action(&label, ButtonTone::Primary, focused));
                continue;
            }
        };
        let mut spans = if column > 0 {
            let label = truncate_to_width(&label, column);
            let padding = " ".repeat(column.saturating_sub(label.width()));
            Vec::from(styles.field_prefix(format!("{label}{padding}: "), focused))
        } else if width > 2 {
            vec![styles.marker(focused)]
        } else {
            Vec::new()
        };
        let prefix_width: usize = spans.iter().map(Span::width).sum();
        let budget = width.saturating_sub(prefix_width);
        // Persisted provider IDs are identity keys, so they never show a caret.
        if focused && state.active_field_is_editable() {
            spans.extend(styles.editable_value(value, state.edit_cursor_pos, budget));
        } else {
            spans.push(Span::styled(truncate_to_width(value, budget), style));
        }
        lines.push(Line::from(spans));
    }

    lines.push(Line::from(""));
    lines.push(styles.hints([
        ("↑/↓", i18n::tr("setup-key-select")),
        ("←/→/Space", i18n::tr("setup-key-switch-type")),
        ("Esc", i18n::tr("setup-key-back-list")),
    ]));
    (header, lines)
}

pub(super) fn render_done_step(
    state: &SetupWizardState,
    styles: &FormStyles,
    width: usize,
) -> (String, Vec<Line<'static>>) {
    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            i18n::tr("setup-complete-title"),
            styles.accent.add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];

    for mp in &state.providers {
        if !mp.selected {
            continue;
        }
        let api_key_display = setup_wizard::mask_api_key(&mp.api_key);
        let type_label = i18n::tr(mp.provider_type.label());
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled(" ● ", styles.accent),
            Span::styled(format!("{} ", type_label), styles.text),
            Span::styled(format!("({})", mp.provider_id), styles.dim),
        ]));
        lines.push(Line::from(vec![
            Span::styled(format!("   {} ", i18n::tr("setup-label-key")), styles.dim),
            Span::styled(api_key_display, styles.text),
        ]));
        lines.push(Line::from(""));
        lines.extend(model_lines(&mp.aliases, styles, width, width));
    }

    if let Some(error) = &state.submit_error {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!("  ⚠ {}", error),
            styles.error,
        )));
    }

    lines.push(Line::from(""));
    if state.save_in_progress {
        lines.push(Line::from(i18n::tr("setup-saving")));
    } else {
        lines.push(Line::from(vec![
            Span::styled(format!(" {} ", i18n::tr("setup-press-enter")), styles.text),
            Span::styled("Enter", styles.accent.add_modifier(Modifier::BOLD)),
            Span::styled(i18n::tr("setup-to-start"), styles.text),
        ]));
    }
    ("setup-complete-title".to_string(), lines)
}

#[cfg(test)]
#[path = "render_test.rs"]
mod render_test;
