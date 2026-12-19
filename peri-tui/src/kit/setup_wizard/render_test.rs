//! Setup wizard provider 列表渲染回归：模型别名截断必须落在字符边界上。

use crate::app::setup_wizard::SetupWizardState;
use peri_tui_components::form::FormStyles;

fn render_alias_rows(state: &SetupWizardState) -> Vec<String> {
    let styles = FormStyles::from_theme(&peri_theme::builtin::dark_theme());
    let (_, lines) = super::render_form_step(state, &styles, 100);
    lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect()
}

fn state_with_alias(alias: String) -> SetupWizardState {
    let mut state = SetupWizardState::default();
    state.providers[0].aliases = std::array::from_fn(|_| alias.clone());
    state
}

/// 42 字节 CJK（每个 3 字节）：第 37 字节落在字符内部。
#[test]
fn cjk_alias_crossing_byte_boundary_does_not_panic() {
    let alias = "模".repeat(14);
    assert!(alias.len() > 40 && !alias.is_char_boundary(37));

    let rows = render_alias_rows(&state_with_alias(alias));

    assert!(
        rows.iter().any(|row| row.contains('→')),
        "别名行应正常渲染: {rows:?}"
    );
}

/// emoji 为 4 字节：11 个 = 44 字节，第 37 字节同样落在字符内部。
#[test]
fn emoji_alias_crossing_byte_boundary_does_not_panic() {
    let alias = "🚀".repeat(11);
    assert!(alias.len() > 40 && !alias.is_char_boundary(37));

    let rows = render_alias_rows(&state_with_alias(alias));

    assert!(
        rows.iter().any(|row| row.contains('🚀')),
        "emoji 别名不应被切断: {rows:?}"
    );
}

#[test]
fn long_ascii_alias_is_truncated_with_ellipsis() {
    let alias = "a".repeat(50);

    let rows = render_alias_rows(&state_with_alias(alias.clone()));

    let alias_row = rows
        .iter()
        .find(|row| row.contains('→'))
        .expect("应有别名行");
    assert!(
        alias_row.ends_with('…'),
        "超长别名应带省略号: {alias_row:?}"
    );
    assert!(!alias_row.contains(&alias), "超长别名应被截断");
}

#[test]
fn short_alias_is_displayed_verbatim() {
    let alias = "claude-opus-4-6";

    let rows = render_alias_rows(&state_with_alias(alias.to_string()));

    let alias_row = rows
        .iter()
        .find(|row| row.contains('→'))
        .expect("应有别名行");
    assert!(
        alias_row.ends_with(alias),
        "短别名应原样显示: {alias_row:?}"
    );
}

#[test]
fn narrow_edit_keeps_the_caret_and_mouse_target_on_the_same_masked_field() {
    use crate::app::setup_wizard::{FormField, FormMode};
    use peri_tui_components::textarea::TextAreaStyles;
    use ratatui_kit::ratatui::layout::Rect;

    let mut state = SetupWizardState {
        form_mode: FormMode::Edit,
        form_focus: FormField::ApiKey,
        ..Default::default()
    };
    state.providers[0].api_key = "abcd-hidden-text-wxyz".into();
    state.edit_cursor_pos = state.providers[0].api_key.chars().count();

    for theme in [
        peri_theme::builtin::dark_theme(),
        peri_theme::builtin::light_theme(),
    ] {
        let styles = FormStyles::from_theme(&theme);
        let cursor = TextAreaStyles::from_theme(&theme).cursor;
        for width in [10, 24, 80] {
            let area = Rect::new(0, 2, width, 20);
            let (_, lines) = super::render_form_step(&state, &styles, usize::from(width));
            assert!(
                lines
                    .iter()
                    .all(|line| !line.to_string().contains("hidden"))
            );
            let field = &lines[5];
            assert!(field.width() <= usize::from(width));
            assert!(field.spans.iter().any(|span| span.style == cursor));
            assert_eq!(
                super::edit_field_at(area.y + 6, area),
                Some(FormField::ApiKey)
            );
            assert_eq!(super::edit_field_at(area.y + 8, area), None);
            assert_eq!(
                super::edit_field_at(area.y + 13, area),
                Some(FormField::Confirm)
            );
        }
    }
}

#[test]
fn editing_long_key_masks_every_character_and_tracks_cursor_motion() {
    use crate::app::setup_wizard::{FormField, FormMode};
    let mut state = SetupWizardState {
        form_mode: FormMode::Edit,
        form_focus: FormField::ApiKey,
        ..Default::default()
    };
    state.providers[0].api_key = "abcd-hidden-密钥-text-wxyz".into();
    let len = state.providers[0].api_key.chars().count();
    let theme = peri_theme::builtin::light_theme();
    let styles = FormStyles::from_theme(&theme);
    let cursor = peri_tui_components::textarea::TextAreaStyles::from_theme(&theme).cursor;
    let mut caret_column = |pos| {
        state.edit_cursor_pos = pos;
        let (_, lines) = super::render_form_step(&state, &styles, 80);
        let field = &lines[5];
        assert_eq!(
            field
                .to_string()
                .matches(peri_tui_components::input::MASK)
                .count(),
            len
        );
        let index = field.spans.iter().position(|s| s.style == cursor).unwrap();
        field.spans[..index]
            .iter()
            .map(|s| s.width())
            .sum::<usize>()
    };
    assert_eq!(caret_column(len) - caret_column(len - 6), 6);
}

#[test]
fn endpoint_action_and_key_hints_are_distinct_in_both_locales() {
    use crate::app::setup_wizard::{FormField, FormMode};
    use crate::i18n;
    use peri_tui_components::button::ButtonTone;

    let styles = FormStyles::from_theme(&peri_theme::builtin::light_theme());
    let state = SetupWizardState {
        form_mode: FormMode::Edit,
        form_focus: FormField::TestConnectivity,
        ..Default::default()
    };
    for lang in ["en", "zh-CN"] {
        i18n::with_language(lang, || {
            let (_, lines) = super::render_form_step(&state, &styles, 80);
            let action = i18n::tr("setup-test-connectivity");
            assert!(lines.iter().any(|line| line.spans.iter().any(|span| {
                span.content.trim() == action
                    && span.style == styles.button(ButtonTone::Secondary, true)
            })));
            assert!(!lines.iter().any(|line| line.to_string().contains(": :")));
            let (_, choices) = super::render_choose_step(&state, &styles);
            let hints = choices.last().unwrap().to_string();
            assert!(hints.ends_with(&format!("Esc {}", i18n::tr("setup-key-back"))));
            assert!(!hints.contains(" :"));
        })
        .expect("bundled setup locale");
    }
}
