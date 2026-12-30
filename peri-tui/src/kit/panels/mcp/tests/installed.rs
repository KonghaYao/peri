use super::*;
use crate::kit::panels::mcp;

// ── 动态视口与稳定身份（批次 B）────────────────────────────────────────

/// 视口回归：可见行数由面板高度决定（表格被 ScrollView 裁切），不再固定。
#[test]
#[serial]
fn visible_items_follow_panel_height() {
    let _guard = ForegroundGuard::capture();
    *MCP_SERVERS.state().write() = (0..12).map(|i| server(&format!("mcpsrv{i:02}"))).collect();

    // 80×14：内容区 12 行，body 视口 7 行；表格前缀 3 行后放得下 4 项。
    let short = buffer_text(&ratatui_kit::test_util::render_frames(
        element!(mcp::McpPanel()),
        80,
        14,
        2,
    ));
    assert!(short.contains("mcpsrv00"), "矮面板至少渲染第一项");
    assert!(short.contains("mcpsrv03"), "视口内第四项必须可见");
    assert!(!short.contains("mcpsrv04"), "后续项必须被视口裁掉");

    // 80×40：body 视口 33 行，12 个 server 全部渲染
    let tall = buffer_text(&ratatui_kit::test_util::render_frames(
        element!(mcp::McpPanel()),
        80,
        40,
        2,
    ));
    assert!(
        tall.contains("mcpsrv11"),
        "面板变高后必须渲染更多项，而不是停在写死的 6 项"
    );
}

/// 列表视图左键点击 = 选中 + 进详情（与 Enter 同语义），命中与绘制同源。
#[test]
#[serial]
fn click_on_row_opens_detail_for_that_server() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![server("alpha"), server("beta")];

    // 面板 60×18：body 前缀 3 行（上边框/表头/分隔线）后，屏幕行 8 = 第二项
    let (tx, rx) = std::sync::mpsc::channel();
    mount_panel(move |panel| {
        let result = panel.event(left_down(8, 5));
        assert_eq!(*panel.selected.read(), 1, "点击必须选中被点的那一项");
        assert_eq!(*panel.view.read(), McpView::Detail);
        assert_eq!(panel.detail_key.read().as_deref(), Some("beta"));
        tx.send(result).expect("测试结果通道仍打开");
    });
    assert_eq!(rx.try_recv().ok(), Some(EventResult::Consumed));
}

/// 最右滚动条列不触发列表动作。
#[test]
#[serial]
fn click_on_scrollbar_column_does_not_open_detail() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![server("alpha"), server("beta")];

    mount_panel(|panel| {
        assert_eq!(panel.event(left_down(6, 59)), EventResult::Consumed);
        assert_eq!(*panel.selected.read(), 0);
        assert_eq!(*panel.view.read(), McpView::List);
        assert!(panel.detail_key.read().is_none());
    });
}

/// Installed 页签必须渲染真正的 Table：7 个表头同处一行、边框完整、行内容成列，
/// 选中态走表格行高亮而不是 `>` 光标。
#[test]
#[serial]
fn installed_renders_a_bordered_table_with_seven_columns() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![McpServerSummary {
        name: "alpha".into(),
        transport: "stdio".into(),
        tools_count: 12,
        version: Some("1.2.3".into()),
        status: "connected".into(),
        ..McpServerSummary::default()
    }];

    let buf = mount_panel_frames(2, |_, _| {});
    let text = buffer_text(&buf);
    for glyph in ['┌', '┬', '┐', '├', '┼', '┤', '└', '┴', '┘', '│'] {
        assert!(
            text.contains(glyph),
            "Installed 页必须用 Table（缺 {glyph}）：\n{text}"
        );
    }
    let header_line = text
        .lines()
        .find(|line| {
            [
                "#",
                "name",
                "transport",
                "tools",
                "skills",
                "version",
                "status",
            ]
            .iter()
            .all(|header| line.contains(header))
        })
        .unwrap_or_else(|| panic!("7 个表头必须同处一行：\n{text}"));
    assert!(
        header_line.trim_end().ends_with('│'),
        "表头行必须收在右边框且不溢出：\n{text}"
    );
    for cell in ["alpha", "stdio", "12", "v1.2.3", "✅"] {
        assert!(text.contains(cell), "表格须渲染 {cell}：\n{text}");
    }
    assert!(
        !text.contains('>') && !text.contains('▶'),
        "选中态不得用文本光标：\n{text}"
    );

    let alpha_y = text
        .lines()
        .position(|line| line.contains("alpha"))
        .expect("表格须渲染 alpha 行") as u16;
    let alpha_x = (0..buf.area.width)
        .find(|&x| buf[(x, alpha_y)].symbol() == "a")
        .expect("alpha 单元格");
    assert_ne!(
        buf[(alpha_x, alpha_y)].bg,
        ratatui::style::Color::Reset,
        "选中行必须有背景高亮：\n{text}"
    );
}

/// 空列表仍走文本空态，不画表格。
#[test]
#[serial]
fn installed_empty_list_keeps_text_state() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![];

    let text = buffer_text(&mount_panel_frames(2, |_, _| {}));
    assert!(
        text.contains("No MCP servers configured"),
        "空列表必须保留文本空态：\n{text}"
    );
    assert!(!text.contains('┌'), "空列表不得渲染表格：\n{text}");
}

/// 列表滚动后点击：行号必须加回 ScrollView 偏移，命中当前可见项。
#[test]
#[serial]
fn installed_click_accounts_for_scroll_offset() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = (0..20).map(|i| server(&format!("mcpsrv{i:02}"))).collect();

    mount_panel(|panel| {
        *panel.sv.write() = ScrollViewState::with_offset(Position::new(0, 5));
        // 视口首行（body 行 0）对应表格第 5 行：减去 3 行前缀 = item 2。
        assert_eq!(panel.event(left_down(4, 5)), EventResult::Consumed);
        assert_eq!(*panel.selected.read(), 2);
        assert_eq!(*panel.view.read(), McpView::Detail);
        assert_eq!(panel.detail_key.read().as_deref(), Some("mcpsrv02"));
    });
}

/// 上下键移动选中行后，表格滚动偏移必须把选中行带回视口。
#[test]
#[serial]
fn installed_down_arrow_keeps_selected_row_visible() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = (0..20).map(|i| server(&format!("mcpsrv{i:02}"))).collect();

    mount_panel(|panel| {
        for _ in 0..12 {
            panel.event(key(KeyCode::Down));
        }
        assert_eq!(*panel.selected.read(), 12);
        let offset = panel.sv.read().offset().y as usize;
        let viewport = usize::from(
            peri_tui_components::table::Grid::body(
                TEST_AREA,
                mcp::installed::HEADER_ROWS,
                mcp::installed::FOOTER_ROWS,
            )
            .height,
        );
        let selected_row = 12 + peri_tui_components::table::Grid::HEADER;
        assert!(offset > 0, "选中行超出视口后必须滚动");
        assert!(
            (offset..offset + viewport).contains(&selected_row),
            "选中行必须落在视口内：offset={offset} viewport={viewport}"
        );
    });
}

/// 详情滚动后，鼠标命中必须加上 `ScrollViewState` 偏移：滚到可见区的按钮可点，
/// 未滚动时的旧行号不会误触 header 复制按钮。
#[test]
#[serial]
fn detail_click_accounts_for_scroll_offset() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![server("alpha")];

    mount_panel(|panel| {
        *panel.view.write() = McpView::Detail;
        *panel.detail_key.write() = Some("alpha".into());
        let offset = 8u16;
        *panel.sv.write() = ScrollViewState::with_offset(Position::new(0, offset));

        // 默认详情 24 行、按钮在内容行 21（TEST_AREA 60 宽）；滚动 8 行后按钮
        // 落在屏幕内容行 13。先点内容行 1：加偏移后是内容行 9，不得命中任何按钮。
        assert_eq!(
            panel.event(left_down(TEST_AREA.y + 1 + 1, 2)),
            EventResult::Consumed
        );
        assert_eq!(
            *panel.view.read(),
            McpView::Detail,
            "偏移后的旧行号不得命中按钮"
        );

        let btn_row = mcp::detail::detail_btn_row(&server("alpha"), 0, TEST_AREA.width);
        // 页签占内容区第 0 行，详情按钮行号相对详情正文，屏幕行需 +1。
        let screen_row = TEST_AREA.y + 1 + 1 + btn_row - offset;
        assert_eq!(panel.event(left_down(screen_row, 2)), EventResult::Consumed);
        assert_eq!(
            *panel.view.read(),
            McpView::List,
            "滚动后点击「返回」必须生效"
        );
        assert_eq!(panel.sv.read().offset().y, 0, "退出详情必须重置滚动偏移");
    });
}

/// 进入/退出详情都从顶部开始：列表与详情的滚动偏移不得互相污染。
#[test]
#[serial]
fn entering_and_leaving_detail_resets_scroll_offset() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = (0..20).map(|i| server(&format!("mcpsrv{i:02}"))).collect();

    mount_panel(|panel| {
        *panel.sv.write() = ScrollViewState::with_offset(Position::new(0, 5));
        // 视口首行对应表格第 5 行：减去 3 行前缀 = item 2；进入详情必须重置偏移。
        assert_eq!(panel.event(left_down(4, 5)), EventResult::Consumed);
        assert_eq!(*panel.view.read(), McpView::Detail);
        assert_eq!(panel.sv.read().offset().y, 0, "进入详情必须重置偏移");

        *panel.sv.write() = ScrollViewState::with_offset(Position::new(0, 5));
        assert_eq!(panel.event(key(KeyCode::Esc)), EventResult::Consumed);
        assert_eq!(*panel.view.read(), McpView::List);
        assert_eq!(panel.sv.read().offset().y, 0, "退出详情必须重置偏移");
    });
}

/// 回归：详情内容必须真正撑开 ScrollView 的滚动缓冲区。
///
/// 技能归组只接受 `McpSkill`：其他域（plugin/user 等）即使 fullname 带冒号
/// 也不得混入 server 的技能表。
#[test]
fn skills_grouping_only_accepts_mcp_skill_kind() {
    use crate::kit::slash_completion::SlashActionKind;
    use crate::kit::slash_projection::SlashCommandEntry;

    let entry = |fullname: &str, kind: SlashActionKind| SlashCommandEntry {
        fullname: fullname.into(),
        kind,
        description: format!("{fullname} description"),
        ..SlashCommandEntry::default()
    };
    let entries = vec![
        entry("demo:hello", SlashActionKind::McpSkill),
        entry("demo:other", SlashActionKind::McpSkill),
        // 与 server 域名同名但非 MCP 域：不得混入。
        entry("demo:plugin-command", SlashActionKind::Command),
        entry("demo:user-skill", SlashActionKind::Skill),
        // 无冒号的 MCP skill 不归属任何 server。
        entry("lonely", SlashActionKind::McpSkill),
    ];
    let grouped = mcp::group_mcp_skills(&entries);
    assert_eq!(grouped.len(), 1);
    let names: Vec<&str> = grouped["demo"]
        .iter()
        .map(|skill| skill.name.as_str())
        .collect();
    assert_eq!(names, vec!["demo:hello", "demo:other"]);
}

/// 稳定身份回归：列表刷新改变目标下标后，详情仍指向进入时的同名 server。
#[test]
#[serial]
fn detail_keeps_same_server_after_list_refresh() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![server("alpha"), server("beta")];

    let buf = mount_panel_frames(3, |frame, panel| match frame {
        0 => {
            // 等价于列表 Enter：进入 beta 详情
            *panel.view.write() = McpView::Detail;
            *panel.detail_key.write() = Some("beta".into());
        }
        1 => {
            // 列表刷新：alpha 下线，beta 从下标 1 变成 0（按下标定位会切到 gamma）
            *MCP_SERVERS.state().write() = vec![server("beta"), server("gamma")];
        }
        _ => {}
    });

    let text = buffer_text(&buf);
    assert!(text.contains("beta"), "详情须显示进入时的 server：{text}");
    assert!(
        !text.contains("gamma"),
        "详情不得被列表下标带到 gamma：{text}"
    );
}

/// 详情目标消失（列表刷新）在 effect 边界收敛回列表，不在渲染里写状态。
#[test]
#[serial]
fn detail_target_disappearing_returns_to_list() {
    let _guard = ForegroundGuard::capture();
    *ACTIVE_PANEL.state().write() = Some(PanelKind::Mcp);
    *POPUP_KIND.state().write() = None;
    *MCP_SERVERS.state().write() = vec![server("alpha"), server("beta")];

    mount_panel_frames(3, |frame, panel| match frame {
        0 => {
            *panel.view.write() = McpView::Detail;
            *panel.detail_key.write() = Some("beta".into());
            *panel.detail_btn.write() = 1;
        }
        1 => {
            assert_eq!(
                *panel.view.read(),
                McpView::Detail,
                "刷新发生在帧间，本帧仍是详情"
            );
            *MCP_SERVERS.state().write() = vec![server("alpha")];
        }
        _ => {
            assert_eq!(*panel.view.read(), McpView::List, "目标消失后必须回到列表");
            assert!(panel.detail_key.read().is_none());
            assert_eq!(*panel.detail_btn.read(), 0);
        }
    });
}
