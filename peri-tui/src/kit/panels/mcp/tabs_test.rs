//! MCP 页签与 Market 状态保留（无完整 TUI / 不触网）。

use crate::kit::atoms::McpViewTab;

#[test]
fn opening_defaults_to_installed_without_market_fetch() {
    let market = super::market::MarketState::default();
    assert_eq!(McpViewTab::default(), McpViewTab::Installed);
    assert!(!market.fetched_once);
    assert!(matches!(
        market.status,
        super::market::MarketFetchStatus::Idle
    ));
    assert!(market.items.is_empty());
}

#[test]
fn market_preserves_query_and_selection_across_tab_cycles() {
    let mut market = super::market::MarketState::default();
    market.query = "filesystem".into();
    market.editor.set_value("filesystem");
    market.selected = 3;
    market.scroll_offset = 6;
    market.fetched_once = true;
    market.items.push(super::market::MarketListItem {
        name: "org.example/fs".into(),
        title: Some("FS".into()),
        description: None,
        version: "1.0.0".into(),
        status: None,
        installed_local: None,
    });

    // 切到 Doctor 再回来：状态机本身保留（页签切换不 reset MarketState）。
    let _ = super::tabs::cycle_forward(McpViewTab::Market);
    let back = super::tabs::cycle_backward(McpViewTab::Doctor);
    assert_eq!(back, McpViewTab::Market);
    assert_eq!(market.query, "filesystem");
    assert_eq!(market.editor.value(), "filesystem");
    assert_eq!(market.selected, 3);
    assert_eq!(market.scroll_offset, 6);
    assert_eq!(market.items.len(), 1);
}

#[test]
fn source_switch_clears_results_and_requires_refetch() {
    let mut market = super::market::MarketState::default();
    market.ensure_sources();
    market.fetched_once = true;
    market.items.push(super::market::MarketListItem {
        name: "a".into(),
        title: None,
        description: None,
        version: "1".into(),
        status: None,
        installed_local: None,
    });
    market.select_source(0);
    assert!(!market.fetched_once);
    assert!(market.items.is_empty());
}

#[test]
fn market_draft_fields_keep_separate_carets_and_show_the_url_tail() {
    use ratatui_kit::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut market = super::market::MarketState::default();
    market.begin_add_source();
    let draft = market.add_source.as_mut().unwrap();
    draft.alias.set_value("组队");
    draft
        .active_mut()
        .key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    draft.toggle_field();
    draft
        .active_mut()
        .insert_str("https://registry.example.org/very-long-registry-end");
    draft.toggle_field();
    draft
        .active_mut()
        .key(KeyEvent::new(KeyCode::Char('小'), KeyModifiers::NONE));
    assert_eq!(draft.alias.value(), "组小队");
    draft.toggle_field();
    let mut header = Vec::new();
    super::market::render_market(
        &mut header,
        &mut Vec::new(),
        &mut Vec::new(),
        &market,
        &peri_theme::builtin::dark_theme(),
        34,
    );
    let url = &header[2];
    assert!(url.width() <= 34);
    assert!(url.to_string().contains("registry-end"));
}
