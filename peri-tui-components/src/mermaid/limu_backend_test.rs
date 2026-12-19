//! limu 后端的行为测试：首批三类图型的帧内容、图型限制、窄列与空输入。

use super::{
    LimuBudget, LimuErrorCode, LimuRenderError, MAX_LIMU_EDGES, render_limu, render_limu_with,
};

const FLOWCHART: &str = include_str!("testdata/flowchart.mmd");
const SEQUENCE: &str = include_str!("testdata/sequence.mmd");
const BLOCK: &str = include_str!("testdata/block_nested_anonymous.mmd");
const DENSE: &str = include_str!("testdata/dense.mmd");
const LONG_WORKFLOW: &str = include_str!("testdata/long_workflow.mmd");
const SEQUENCE_LONG: &str = include_str!("testdata/sequence_long.mmd");
const PIE: &str = include_str!("testdata/pie.mmd");

const SAMPLES: [(&str, &str); 3] = [
    ("flowchart", FLOWCHART),
    ("sequence", SEQUENCE),
    ("block", BLOCK),
];

fn frame(source: &str, width: u16) -> String {
    render_limu(source, width).unwrap_or_else(|error| panic!("{error}\n{source}"))
}

fn row_of(frame: &str, needle: &str) -> usize {
    frame
        .lines()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle} 没有出现在帧里:\n{frame}"))
}

#[test]
fn flowchart_frame_keeps_nodes_groups_and_edge_labels() {
    let frame = frame(FLOWCHART, 80);
    for needle in [
        "Development",
        "Continuous Integration",
        "Deployment",
        "Write code",
        "Open pull request",
        "Build",
        "Run tests",
        "Tests pass?",
        "Deploy to staging",
        "Manual approval",
        "Deploy to production",
        "Yes",
        "No",
    ] {
        assert!(frame.contains(needle), "{needle} 丢失:\n{frame}");
    }
    // 分组边框、节点边框与横向箭头都要真正画出来。
    for glyph in ['╭', '╰', '│', '▶', '◀'] {
        assert!(frame.contains(glyph), "缺少 {glyph}:\n{frame}");
    }
}

/// flowchart 保持作者写的 LR 方向：任何列宽都不自动转纵向，超宽交给调用方横滚。
#[test]
fn flowchart_keeps_the_authored_lr_direction_at_every_width() {
    // 以 80 列为基准：limu 会在超宽时使用紧凑间距，所有列宽都应得到同一张横向图。
    let base = frame(FLOWCHART, 80);
    let base_lines = base.trim_end().lines().count();
    let base_width = base
        .lines()
        .map(unicode_width::UnicodeWidthStr::width)
        .max()
        .expect("frame has lines");
    for width in [80u16, 30, 24] {
        let frame = frame(FLOWCHART, width);
        assert!(
            frame.contains('▶') && frame.contains('◀'),
            "{width} 列下必须仍是横向布局:\n{frame}"
        );
        assert!(
            !frame.contains('▼'),
            "{width} 列下不得改成纵向重排:\n{frame}"
        );
        let lines = frame.trim_end().lines().count();
        let widest = frame
            .lines()
            .map(unicode_width::UnicodeWidthStr::width)
            .max()
            .expect("frame has lines");
        assert_eq!(lines, base_lines, "{width} 列不应改变行数");
        assert_eq!(widest, base_width, "{width} 列不应缩窄布局");
        assert!(
            widest > usize::from(width),
            "{width} 列下仍应超宽（由调用方横滚），实际 {widest}"
        );
    }
}

#[test]
fn sequence_frame_keeps_participants_and_message_order() {
    let frame = frame(SEQUENCE, 80);
    // 80 列下 "Payment Service" 会折成两行，只核对两个词都在。
    for participant in ["Customer", "Web Shop", "Payment", "Service", "Bank"] {
        assert!(frame.contains(participant), "{participant} 丢失:\n{frame}");
    }
    // 80 列下部分标签会折行（"Create payment / request"），按首段定位顺序。
    let order = [
        "Place order",
        "Create payment",
        "Authorize card",
        "Authorization",
        "Payment confirmed",
        "Show receipt",
        "Payment failed",
        "Ask for another",
    ];
    let rows: Vec<usize> = order.iter().map(|needle| row_of(&frame, needle)).collect();
    assert!(
        rows.windows(2).all(|pair| pair[0] <= pair[1]),
        "消息顺序错乱 {rows:?}:\n{frame}"
    );
    for branch in ["Payment approved", "Payment declined"] {
        assert!(frame.contains(branch), "{branch} 丢失:\n{frame}");
    }
    // 返回消息用虚线，不能画成实线；同步消息使用实心右箭头。
    assert!(frame.contains('╌'), "缺少虚线消息:\n{frame}");
    assert!(frame.contains('▶'), "缺少实心箭头消息:\n{frame}");
}

/// sequence 帧在窄列下允许超宽（limu 不截断），由视口横滚。
#[test]
fn narrow_sequence_frame_overflows_instead_of_truncating() {
    for width in [24u16, 32] {
        let frame = frame(SEQUENCE, width);
        let widest = frame
            .lines()
            .map(unicode_width::UnicodeWidthStr::width)
            .max()
            .expect("frame has lines");
        assert!(
            widest > usize::from(width),
            "{width} 列下 sequence 应超宽交给横滚，实际 {widest}"
        );
        assert!(frame.contains("Customer"), "超宽不得截断参与者:\n{frame}");
    }
}

#[test]
fn block_frame_keeps_labels_and_directed_edges() {
    let frame = frame(BLOCK, 80);
    // 夹具恰好 6 个中文标签 + 6 条有向边；边数按箭头总数核对，防止漏画。
    for label in [
        "请求入口",
        "鉴权服务",
        "调度服务",
        "执行服务",
        "审计服务",
        "交付出口",
    ] {
        assert!(frame.contains(label), "{label} 丢失:\n{frame}");
    }
    let arrows = frame
        .chars()
        .filter(|glyph| matches!(glyph, '▶' | '◀' | '▼' | '▲'))
        .count();
    assert_eq!(arrows, 6, "6 条边必须各画一个箭头:\n{frame}");
    for glyph in ['╭', '╰', '▶', '◀', '▼'] {
        assert!(frame.contains(glyph), "缺少 {glyph}:\n{frame}");
    }
}

#[test]
fn block_beta_source_renders() {
    let source =
        "block-beta\n  columns 3\n  a[\"前端\"] b[\"网关\"] c[\"服务\"]\n  a --> b\n  b --> c\n";
    let frame = frame(source, 80);
    for label in ["前端", "网关", "服务"] {
        assert!(frame.contains(label), "{label} 丢失:\n{frame}");
    }
    assert!(frame.contains('▶'), "缺少箭头:\n{frame}");
}

#[test]
fn unsupported_diagram_reports_its_kind() {
    // 新契约：0.2.2 的 limu-ascii 支持全部 33 类。旧版本拒绝的 8 类都应产出
    // 可读字符帧，不再在 parse/draw 阶段返回 Unsupported。
    for (name, source, labels) in [
        ("pie", PIE, &["Dogs", "Cats", "Rats"][..]),
        (
            "gantt",
            include_str!("testdata/gantt.mmd"),
            &["A Gantt Diagram", "Section A"],
        ),
        (
            "xychart",
            include_str!("testdata/xychart.mmd"),
            &["Sales Revenue"],
        ),
        (
            "gitgraph",
            include_str!("testdata/gitgraph.mmd"),
            &["initial"],
        ),
        ("sankey", include_str!("testdata/sankey.mmd"), &["Budget"]),
        (
            "packet",
            include_str!("testdata/packet.mmd"),
            &["Source Port"],
        ),
        (
            "radar",
            include_str!("testdata/radar.mmd"),
            &["能力雷达", "速度", "力量", "技巧", "模型"],
        ),
        (
            "treeview",
            include_str!("testdata/treeview.mmd"),
            &["Root", "Child A", "Child B"],
        ),
    ] {
        let frame = render_limu(source, 80)
            .unwrap_or_else(|error| panic!("{name} 现在应由 limu 绘制: {error}"));
        assert!(!frame.trim().is_empty(), "{name} 输出为空");
        for label in labels {
            assert!(frame.contains(label), "{name} 缺少标签 {label}:\n{frame}");
        }
    }
    // `Unsupported` 的展示仍保留图型名（外部/未来未支持图型使用同一类型化边界）。
    let error = LimuRenderError::Unsupported {
        diagram: "pie".to_owned(),
    };
    assert!(error.to_string().contains("pie"), "{error}");
}

#[test]
fn ascii_unsupported_maps_to_the_same_variant() {
    let error = LimuRenderError::from(limu_ascii::Unsupported {
        diagram: "gantt".to_owned(),
    });
    assert_eq!(
        error,
        LimuRenderError::Unsupported {
            diagram: "gantt".to_owned()
        }
    );
}

#[test]
fn narrow_widths_render_without_panicking() {
    for width in [80u16, 40, 32, 30, 24] {
        for (name, source) in SAMPLES {
            let frame = render_limu(source, width)
                .unwrap_or_else(|error| panic!("{name} @ {width} 列失败: {error}"));
            assert!(!frame.trim().is_empty(), "{name} @ {width} 列是空帧");
        }
    }
}

#[test]
fn zero_width_means_no_limit() {
    let frame = render_limu(FLOWCHART, 0).expect("width 0 不设上限");
    assert!(!frame.trim().is_empty());
}

#[test]
fn empty_source_has_a_deterministic_error() {
    for source in ["", "   \n"] {
        match render_limu(source, 80) {
            Err(LimuRenderError::Source {
                code,
                message,
                line,
                column,
            }) => {
                assert_eq!(code, LimuErrorCode::Unsupported, "输入 {source:?}");
                assert!(!message.is_empty(), "输入 {source:?}");
                assert_eq!((line, column), (0, 0), "输入 {source:?}");
            }
            other => panic!("输入 {source:?} 返回 {other:?}"),
        }
    }
}

#[test]
fn frontmatter_is_parsed_before_the_diagram_header() {
    let source = "---\ntitle: Orders\n---\nflowchart TD\n  A[\"下单\"] --> B[\"发货\"]\n";
    let frame = frame(source, 80);
    assert!(frame.contains("下单") && frame.contains("发货"), "{frame}");
}

#[test]
fn comment_only_input_is_not_drawn() {
    match render_limu("%% just a comment\n", 80) {
        Err(LimuRenderError::Source { code, .. }) => {
            assert_eq!(code, LimuErrorCode::Unsupported);
        }
        other => panic!("仅注释的输入应有确定错误: {other:?}"),
    }
}

#[test]
fn default_budget_matches_the_documented_limits() {
    let budget = LimuBudget::default();
    assert_eq!(budget.max_source_utf16, 50_000);
    assert_eq!(budget.max_edges, 2_000);
    assert_eq!(budget.max_scene_items, 20_000);
    assert_eq!(budget.max_draw_cells, 1_000_000);
    // 预算路径是收紧了边数（5000 → 2000），文本上限沿用 limu 默认。
    let parse_defaults = limu::ParseOptions::default();
    assert_eq!(parse_defaults.limit, Some(budget.max_source_utf16));
    assert_eq!(parse_defaults.max_edges, Some(5_000));
}

/// 独立参照渲染：limu `ParseOptions::default()`（limit 50k / max_edges 5000）
/// 加同一组 layout/draw 选项，不复用预算路径的函数。
fn reference_render(source: &str, width: u16) -> String {
    let cells = limu_ascii::Cells::default();
    let options = limu::layout::Options {
        measurer: &cells,
        font_size: cells.font_size(),
        snap: Some(cells.grid()),
        max_width: if width == 0 {
            f64::INFINITY
        } else {
            f64::from(width) * cells.width
        },
        keep_direction: true,
        ..limu::layout::Options::default()
    };
    let diagram = limu::parse(source, &limu::ParseOptions::default()).expect("default parse");
    let scene = diagram.layout(&options).expect("default layout");
    limu_ascii::render(&scene, &limu_ascii::Options::default()).expect("default draw")
}

/// 预算路径只收紧 ParseOptions；对预算内样图，输出必须与默认解析路径逐字节一致。
#[test]
fn budget_path_matches_the_default_parse_oracle_byte_for_byte() {
    for (name, source) in SAMPLES.iter().copied().chain([
        ("dense", DENSE),
        ("long_workflow", LONG_WORKFLOW),
        ("sequence_long", SEQUENCE_LONG),
    ]) {
        for width in [32u16, 80] {
            let budgeted = render_limu(source, width).expect("budgeted render");
            let reference = reference_render(source, width);
            assert_eq!(
                budgeted, reference,
                "{name} @ {width} 的预算路径不得改变默认解析/布局/绘制输出"
            );
        }
    }
}

/// 边数超限必须在 parse 阶段变成短原因，不能进入 layout/draw。
#[test]
fn edge_limit_rejects_before_layout() {
    let mut source = String::from("flowchart LR\n");
    for index in 0..(MAX_LIMU_EDGES + 10) {
        source.push_str(&format!("  A --> B{index}\n"));
    }
    let error = render_limu(&source, 80).expect_err("边数超限应失败");
    assert!(
        matches!(
            error,
            LimuRenderError::Source {
                code: LimuErrorCode::Limit,
                ..
            }
        ),
        "{error:?}"
    );
}

/// 场景条目上限在 layout 后检查；注入极小预算即可稳定命中。
#[test]
fn scene_item_limit_rejects_before_draw() {
    let budget = LimuBudget {
        max_scene_items: 1,
        ..LimuBudget::default()
    };
    let error = render_limu_with(FLOWCHART, 80, budget).expect_err("条目超限应失败");
    match error {
        LimuRenderError::Budget { reason } => {
            assert!(reason.contains("scene items"), "{reason}");
            assert!(reason.contains('1'), "{reason}");
        }
        other => panic!("期望 Budget，实际 {other:?}"),
    }
}

/// 网格格数是布局后的下界估计；极小上限必须返回短原因而不是 panic。
#[test]
fn draw_cell_limit_rejects_before_allocating_the_grid() {
    let budget = LimuBudget {
        max_draw_cells: 8,
        ..LimuBudget::default()
    };
    let error = render_limu_with(FLOWCHART, 80, budget).expect_err("格数超限应失败");
    match error {
        LimuRenderError::Budget { reason } => {
            assert!(reason.contains("draw grid"), "{reason}");
            assert!(reason.contains("cells"), "{reason}");
        }
        other => panic!("期望 Budget，实际 {other:?}"),
    }
}

/// 预算失败映射到 `FailureKind::Budget`，与文本/边数上限同一口径。
#[test]
fn budget_failures_map_to_the_budget_kind() {
    let failure = crate::mermaid::engine::limu_failure(LimuRenderError::Budget {
        reason: "test".to_string(),
    });
    assert_eq!(failure.kind(), crate::mermaid::frame::FailureKind::Budget);
}
