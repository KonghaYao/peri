use super::*;
use crate::kit::panels::mcp;

/// Doctor 诊断树必须是真正的 Table：有外框、列分隔和 emoji 状态，
/// 且实例/类型/传输/结论各自成列，而不是一条拼接文本。
#[test]
#[serial]
fn doctor_renders_a_bordered_table_with_emoji_status() {
    use peri_middlewares::mcp::{
        DiagnosticMode, DiagnosticNode, DiagnosticReport, DiagnosticScope, DiagnosticStatus,
    };

    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![];

    let buf = mount_panel_frames(2, |frame, panel| {
        if frame == 0 {
            *panel.active_tab.write() = crate::kit::atoms::McpViewTab::Doctor;
            let mut doctor = panel.doctor.write();
            doctor.checked_once = true;
            doctor.set_report(DiagnosticReport {
                mode: DiagnosticMode::Static,
                observed_at: "now".into(),
                roots: vec![
                    DiagnosticNode::group(
                        "server:alpha",
                        Some("alpha"),
                        Some(DiagnosticScope::Project),
                        "dependencies ok (static)",
                        "now",
                        DiagnosticMode::Static,
                        vec![DiagnosticNode::leaf(
                            "env",
                            Some("alpha"),
                            Some(DiagnosticScope::Project),
                            DiagnosticStatus::Pass,
                            false,
                            "env.TOKEN is set",
                            None,
                            "now",
                            DiagnosticMode::Static,
                        )],
                    )
                    .with_transport("stdio"),
                ],
            });
        }
    });

    let text = buffer_text(&buf);
    for glyph in ['┌', '┬', '┐', '├', '┼', '┤', '└', '┴', '┘', '│'] {
        assert!(
            text.contains(glyph),
            "诊断页必须用 Table 画出表格（缺 {glyph}）：\n{text}"
        );
    }
    assert!(text.contains("alpha"), "表格须渲染实例列：\n{text}");
    assert!(text.contains("stdio"), "表格须渲染传输列：\n{text}");
    assert!(
        text.contains("dependencies ok (static)"),
        "表格须渲染结论列：\n{text}"
    );
    assert!(text.contains('✅'), "表格须渲染 emoji 状态：\n{text}");
}

/// Market 目录必须是真正的 Table：五列（序号/名称/版本/描述/状态）各成列，
/// title 缺失回退 name，描述折成单行，已安装条目的名称前带 ✅。
#[test]
#[serial]
fn market_renders_a_bordered_table_with_five_columns() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![];

    let items: Vec<mcp::market::MarketListItem> = vec![
        mcp::market::MarketListItem {
            name: "alpha".into(),
            title: Some("Alpha".into()),
            description: Some("alpha description".into()),
            version: "1.2.3".into(),
            status: Some("active".into()),
            installed_local: Some("alpha-local".into()),
        },
        mcp::market::MarketListItem {
            name: "beta-cli".into(),
            title: None,
            description: Some("beta\ndescription".into()),
            version: "0.9.0".into(),
            status: None,
            installed_local: None,
        },
    ];

    let buf = mount_panel_frames(2, move |frame, panel| {
        if frame == 0 {
            *panel.active_tab.write() = crate::kit::atoms::McpViewTab::Market;
            let mut market = panel.market.write();
            market.status = mcp::market::MarketFetchStatus::Idle;
            market.fetched_once = true;
            market.selected = 0;
            market.items = items.clone();
        }
    });

    let text = buffer_text(&buf);
    for glyph in ['┌', '┬', '│'] {
        assert!(
            text.contains(glyph),
            "市场页必须用 Table 画出表格（缺 {glyph}）：\n{text}"
        );
    }
    for header in ["#", "name", "version", "description", "status"] {
        assert!(text.contains(header), "表格须渲染 {header} 列头：\n{text}");
    }
    for cell in ["Alpha", "v1.2.3", "active", "alpha description"] {
        assert!(text.contains(cell), "表格须渲染条目字段 {cell}：\n{text}");
    }
    let alpha_line = text
        .lines()
        .find(|line| line.contains("Alpha"))
        .expect("表格须渲染 Alpha 行");
    assert!(
        alpha_line.contains('✅'),
        "已安装条目须在名称前带 ✅：\n{text}"
    );
    assert!(
        !text.contains("alpha-local"),
        "已安装列已移除，不得再渲染本地实例名：\n{text}"
    );
    // title 缺失回退 name；description 里的换行折成空格，仍在一行内。
    assert!(text.contains("beta-cli"), "title 缺失须回退 name：\n{text}");
    assert!(text.contains("v0.9.0"), "第二行版本须渲染：\n{text}");
    assert!(
        text.contains("beta description"),
        "描述必须单行渲染：\n{text}"
    );
    // 选中行不再用文本光标，改为表格行高亮（单元格 Span 样式会被 Table 压平）。
    let alpha_cell = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
        .find(|&(x, y)| buf[(x, y)].symbol() == "A")
        .expect("表格须渲染 Alpha");
    assert_ne!(
        buf[alpha_cell].bg,
        ratatui::style::Color::Reset,
        "选中行须有行高亮：\n{text}"
    );
}

/// Market 默认来源：Peri 市场（netlify），不再默认注入官方 Registry。
#[test]
fn market_defaults_to_peri_market_source() {
    let state = mcp::market::MarketState::default();
    assert_eq!(state.source_alias, peri_config::PERI_MARKET_REGISTRY_ALIAS);
    assert_eq!(state.source_url, peri_config::PERI_MARKET_REGISTRY_URL);
    assert_eq!(state.source_url, "https://mcp-market.netlify.app");
}

fn seed_market_sources(panel: &MountedPanel) {
    let mut market = panel.market.write();
    market.sources = vec![(
        peri_config::PERI_MARKET_REGISTRY_ALIAS.to_string(),
        peri_config::PERI_MARKET_REGISTRY_URL.to_string(),
        false,
    )];
    market.source_alias = peri_config::PERI_MARKET_REGISTRY_ALIAS.to_string();
    market.source_url = peri_config::PERI_MARKET_REGISTRY_URL.to_string();
    market.status = mcp::market::MarketFetchStatus::Idle;
    market.fetched_once = true;
}

/// a 打开草稿；Tab 从别名切到 URL；Esc 取消（不保存）。
#[test]
#[serial]
fn market_add_source_draft_opens_edits_and_cancels() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![];

    mount_panel_frames(2, |frame, panel| {
        if frame != 0 {
            return;
        }
        *panel.active_tab.write() = crate::kit::atoms::McpViewTab::Market;
        seed_market_sources(&panel);

        assert_eq!(panel.event(key(KeyCode::Char('a'))), EventResult::Consumed);
        assert!(
            panel.market.read().add_source.is_some(),
            "a 必须打开新增来源草稿"
        );

        for ch in "team".chars() {
            panel.event(key(KeyCode::Char(ch)));
        }
        assert_eq!(
            panel
                .market
                .read()
                .add_source
                .as_ref()
                .unwrap()
                .alias
                .value(),
            "team"
        );

        panel.event(key(KeyCode::Tab));
        for ch in "https://registry.example.org".chars() {
            panel.event(key(KeyCode::Char(ch)));
        }
        let draft = panel.market.read().add_source.clone().expect("draft");
        assert_eq!(draft.alias.value(), "team", "Tab 后输入不得再写入别名");
        assert_eq!(draft.url.value(), "https://registry.example.org");

        panel.event(key(KeyCode::Esc));
        assert!(panel.market.read().add_source.is_none(), "Esc 必须取消草稿");
    });
}

/// 非法 URL：Enter 不保存、草稿停留并给出可见反馈。
#[test]
#[serial]
fn market_add_source_rejects_invalid_url_with_feedback() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![];

    mount_panel_frames(2, |frame, panel| {
        if frame != 0 {
            return;
        }
        *panel.active_tab.write() = crate::kit::atoms::McpViewTab::Market;
        seed_market_sources(&panel);

        panel.event(key(KeyCode::Char('a')));
        for ch in "team".chars() {
            panel.event(key(KeyCode::Char(ch)));
        }
        panel.event(key(KeyCode::Tab));
        for ch in "ftp://registry.example.org".chars() {
            panel.event(key(KeyCode::Char(ch)));
        }
        panel.event(key(KeyCode::Enter));

        let state = panel.market.read();
        assert!(state.add_source.is_some(), "非法 URL 必须停留草稿");
        let feedback = state.feedback.clone().expect("非法 URL 必须给出反馈");
        assert!(feedback.contains("URL"), "反馈须指出 URL 无效：{feedback}");
    });
}

/// 草稿态 header 三行：标题、别名、URL（含活动字段光标与底部提示）。
#[test]
#[serial]
fn market_add_source_draft_renders_prompts() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![];

    let buf = mount_panel_frames(2, |frame, panel| {
        if frame != 0 {
            return;
        }
        *panel.active_tab.write() = crate::kit::atoms::McpViewTab::Market;
        seed_market_sources(&panel);

        panel.event(key(KeyCode::Char('a')));
        for ch in "team".chars() {
            panel.event(key(KeyCode::Char(ch)));
        }
        panel.event(key(KeyCode::Tab));
        for ch in "https://registry.example.org".chars() {
            panel.event(key(KeyCode::Char(ch)));
        }
    });

    let text = buffer_text(&buf);
    assert!(text.contains("Add source"), "草稿须渲染标题：\n{text}");
    assert!(text.contains("Alias:"), "草稿须渲染别名字段：\n{text}");
    assert!(text.contains("team"), "草稿须回显别名输入：\n{text}");
    assert!(text.contains("URL:"), "草稿须渲染 URL 字段：\n{text}");
    assert!(
        text.contains("https://registry.example.org"),
        "草稿须回显 URL 输入：\n{text}"
    );
    assert!(
        text.contains("Tab: next field"),
        "草稿底部须显示 Tab/Enter/Esc 提示：\n{text}"
    );
}

#[test]
#[serial]
fn market_header_click_edits_wide_text_without_opening_the_grid() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![];

    mount_panel(|panel| {
        *panel.active_tab.write() = crate::kit::atoms::McpViewTab::Market;
        seed_market_sources(&panel);
        panel.market.write().editor.set_value("组件");
        panel
            .market
            .write()
            .items
            .push(mcp::market::MarketListItem {
                name: "alpha".into(),
                title: None,
                description: None,
                version: "1".into(),
                status: None,
                installed_local: None,
            });
        let search = i18n::tr("panel-mcp-market-search").width() as u16;
        assert_eq!(panel.event(left_down(3, search + 2)), EventResult::Consumed);
        assert!(panel.market.read().search_focused);
        assert!(panel.market.read().fetched_once);
        panel.event(key(KeyCode::Char('中')));
        assert_eq!(panel.market.read().editor.value(), "组中件");
        assert!(!panel.market.read().fetched_once);
        assert!(panel.market.read().detail.is_none());

        panel.event(key(KeyCode::Esc));
        panel.event(key(KeyCode::Char('a')));
        panel.event(left_down(4, 20));
        panel.event(key(KeyCode::Char('z')));
        panel.event(left_down(3, 20));
        panel.event(key(KeyCode::Char('a')));
        let market = panel.market.read();
        let draft = market.add_source.as_ref().expect("draft remains open");
        assert_eq!(draft.url.value(), "z");
        assert_eq!(draft.alias.value(), "a");
    });
}
