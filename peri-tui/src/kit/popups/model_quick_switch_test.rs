//! Tests

use super::POPUP_HEIGHT;
use super::POPUP_WIDTH_MAX;
use super::POPUP_WIDTH_MIN;
use super::PROFILE_KEYS;
use super::ROW_COUNT;
use super::Rect;

fn make_cfg() -> crate::config::PeriConfig {
    let mut cfg = crate::config::PeriConfig::default();
    cfg.config.providers.push(crate::config::ProviderConfig {
        id: "anthropic".to_string(),
        name: Some("Anthropic".to_string()),
        models: crate::config::ProviderModels {
            opus: "claude-opus".to_string(),
            sonnet: "claude-sonnet".to_string(),
            haiku: "claude-haiku".to_string(),
            fable: String::new(),
        },
        ..Default::default()
    });
    cfg.config.profiles.opus.model = Some("custom-opus".to_string());
    cfg.config.profiles.haiku.effort = "high".to_string();
    cfg
}

#[test]
fn test_quick_switch_rows_default_profile() {
    let rows = super::quick_switch_rows(&make_cfg());
    assert_eq!(rows.len(), 4);
    // fable 档位：模型空 → 回退 provider.models 的 fable → opus 映射
    assert_eq!(rows[0].alias, "fable");
    assert_eq!(rows[0].model, "claude-opus");
}

#[test]
fn test_quick_switch_rows_profile_model_wins() {
    let rows = super::quick_switch_rows(&make_cfg());
    // opus：profile.model 优先于 provider.models 映射
    assert_eq!(rows[1].alias, "opus");
    assert_eq!(rows[1].model, "custom-opus");
}

#[test]
fn test_session_quick_switch_rows_preserves_inactive_models() {
    // 回归：has_session 分支曾只给 active 档位填模型，其他三档渲染为空白。
    let cfg = make_cfg();
    let rows = super::session_quick_switch_rows(Some(&cfg), "opus", "session-opus");
    assert_eq!(rows[0].model, "claude-opus");
    assert_eq!(rows[1].model, "session-opus");
    assert_eq!(rows[2].model, "claude-sonnet");
    assert_eq!(rows[3].model, "claude-haiku");
}

#[test]
fn test_session_quick_switch_rows_without_config_keeps_four_aliases() {
    let rows = super::session_quick_switch_rows(None, "sonnet", "session-sonnet");
    assert_eq!(rows.len(), PROFILE_KEYS.len());
    assert_eq!(rows[0].model, "fable");
    assert_eq!(rows[2].model, "session-sonnet");
    assert_eq!(rows[3].model, "haiku");
}

#[test]
fn test_session_quick_switch_rows_empty_session_model_keeps_configured_model() {
    let cfg = make_cfg();
    let rows = super::session_quick_switch_rows(Some(&cfg), "opus", " ");
    assert_eq!(rows[1].model, "custom-opus");
}

#[test]
fn test_quick_switch_rows_no_provider_fallback_to_alias() {
    // 无 provider 时 model 回退 alias 名
    let cfg = crate::config::PeriConfig::default();
    let rows = super::quick_switch_rows(&cfg);
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert_eq!(row.model, row.alias);
    }
}

/// 行布局契约：四档行数必须与 PROFILE_KEYS 匹配，
/// 鼠标 hover/点击反推行号依赖该不变量。
#[test]
fn test_row_layout_contract() {
    assert_eq!(usize::from(POPUP_HEIGHT), PROFILE_KEYS.len() + 2);
}

#[test]
fn test_truncate_str_short() {
    assert_eq!(super::truncate_to_width("hello", 10), "hello");
}

#[test]
fn test_truncate_str_long() {
    // 总显示宽度 ≤ max_width：内容 4 宽 + 省略号 1 宽 = 5
    assert_eq!(super::truncate_to_width("hello world", 5), "hell…");
}

#[test]
fn test_truncate_str_cjk() {
    // 中文字符 1 char = 2 显示宽度：内容 2 宽 + 省略号 = 3 ≤ 4
    assert_eq!(super::truncate_to_width("你好世界朋友", 4), "你…");
    // 恰好容纳一个完整中文字符 + 省略号
    assert_eq!(super::truncate_to_width("你好世界", 5), "你好…");
}

// ── 定位 ────────────────────────────────────────────────────────────────

#[test]
fn test_popup_width_fits_content() {
    let rows = super::quick_switch_rows(&make_cfg());
    let w = super::popup_width(&rows);
    assert!((POPUP_WIDTH_MIN..=POPUP_WIDTH_MAX).contains(&w));
    // 内容宽度（最宽行 + padding）应不超过弹窗宽度
    let max_content = rows
        .iter()
        .map(|r| format!(" {} {} {}", "❯", r.alias, r.model).as_str().width())
        .max()
        .expect("popup width fits content: fixture must have the expected variant");
    assert!(w as usize >= max_content + 4);
}

#[test]
fn test_position_at_anchor_above() {
    // 锚点在屏幕中部：弹窗显示在锚点上方，gap 1 行
    let (x, y) = super::position_at_anchor(40, 30, 60, POPUP_HEIGHT, 120, 40);
    assert_eq!(x, 42);
    assert_eq!(y, 23); // 30 - 6 - 1
}

#[test]
fn test_position_at_anchor_flip_below_when_no_room() {
    // 锚点太靠上（y=5 < 6+1）：翻转到锚点下方
    let (x, y) = super::position_at_anchor(10, 5, 60, POPUP_HEIGHT, 120, 40);
    assert_eq!(y, 7); // 5 + 2
    assert_eq!(x, 12);
}

#[test]
fn test_position_at_anchor_clamp_right_edge() {
    // 锚点贴近右缘：x clamp 到 term_w - w
    let (x, _) = super::position_at_anchor(110, 30, 60, POPUP_HEIGHT, 120, 40);
    assert_eq!(x, 60); // 120 - 60
}

#[test]
fn test_position_at_anchor_stays_in_screen_at_bottom() {
    // 锚点贴屏幕底（最后一行）：弹窗仍在屏内，不溢出
    let (_, y) = super::position_at_anchor(10, 39, 60, POPUP_HEIGHT, 120, 40);
    assert_eq!(y, 32); // 39 - 6 - 1
    // 锚点贴右缘：x clamp 到 term_w - w
    let (x, _) = super::position_at_anchor(119, 30, 60, POPUP_HEIGHT, 120, 40);
    assert_eq!(x, 60);
}

// ── hover/点击行号反推 ──────────────────────────────────────────────────

#[must_use]
fn area() -> Rect {
    Rect::new(42, 20, 60, POPUP_HEIGHT)
}

fn pointer(column: u16, row: u16, kind: MouseEventKind) -> Option<QuickSwitchPointer> {
    super::pointer_action(
        super::MouseEvent {
            column,
            row,
            kind,
            modifiers: KeyModifiers::NONE,
        },
        area(),
    )
}

#[test]
fn hover_and_click_choose_the_same_model_row() {
    let a = area();
    let down = MouseEventKind::Down(MouseButton::Left);
    for index in 0..ROW_COUNT {
        let y = a.y + 1 + index as u16;
        for x in [a.x, a.x + 5, a.right() - 1] {
            assert_eq!(
                pointer(x, y, MouseEventKind::Moved),
                Some(QuickSwitchPointer::Highlight(index))
            );
            assert_eq!(pointer(x, y, down), Some(QuickSwitchPointer::Select(index)));
            assert_eq!(pointer(x, y, MouseEventKind::Up(MouseButton::Left)), None);
        }
    }
}

#[test]
fn borders_consume_and_only_outside_left_clicks_dismiss() {
    let a = area();
    let down = MouseEventKind::Down(MouseButton::Left);
    for y in [a.y, a.bottom() - 1] {
        assert_eq!(pointer(a.x + 5, y, down), Some(QuickSwitchPointer::Consume));
        assert_eq!(pointer(a.x + 5, y, MouseEventKind::Moved), None);
    }
    for (x, y) in [
        (a.x, a.y - 1),
        (a.x, a.bottom()),
        (a.x - 1, a.y + 1),
        (a.right(), a.y + 1),
    ] {
        assert_eq!(pointer(x, y, down), Some(QuickSwitchPointer::Dismiss));
        assert_eq!(pointer(x, y, MouseEventKind::Moved), None);
        assert_eq!(
            pointer(x, y, MouseEventKind::Down(MouseButton::Right)),
            None
        );
    }
}

use super::QuickSwitchPointer;
use ratatui_kit::crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};
use unicode_width::UnicodeWidthStr;
