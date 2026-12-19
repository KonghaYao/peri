//! PR3 验收矩阵（release + `--ignored`）：样图 × 列宽、回退逐字节、关系计数。
//!
//! 运行：
//!
//! ```text
//! cargo test -p peri-tui-components --release --test mermaid_acceptance_test -- --ignored --nocapture
//! ```
//!
//! 每行 TSV 记录 `sample / mode / engine / width / rows / cols / labels / notice`，可复跑。

use peri_tui_components::mermaid::engine::{self, EnginePolicy, RenderEngine};
use peri_tui_components::mermaid::frame::RenderOutput;
use peri_tui_components::mermaid::limu_backend;
use peri_tui_components::mermaid::overview;
use peri_tui_components::mermaid::preview::{PreviewContent, PreviewEngine};
use peri_tui_components::mermaid::stream::DiagramMode;

struct Sample {
    name: &'static str,
    source: &'static str,
    labels: &'static [&'static str],
}

macro_rules! sample {
    ($name:literal, $labels:expr) => {
        Sample {
            name: $name,
            source: include_str!(concat!("../src/mermaid/testdata/", $name)),
            labels: $labels,
        }
    };
}

const SAMPLES: &[Sample] = &[
    sample!("architecture.mmd", &["API", "Database"]),
    sample!(
        "block_nested_anonymous.mmd",
        &[
            "请求入口",
            "鉴权服务",
            "调度服务",
            "执行服务",
            "审计服务",
            "交付出口",
        ]
    ),
    sample!("class.mmd", &["Customer", "Order"]),
    sample!("collaboration.mmd", &["请求接入", "接收工单"]),
    sample!("dense.mmd", &["接收记录"]),
    sample!("er.mmd", &["CUSTOMER", "ORDER"]),
    sample!("flowchart.mmd", &["Write code", "Build", "Deploy"]),
    sample!("gantt.mmd", &["A Gantt Diagram"]),
    sample!("gitgraph.mmd", &["initial"]),
    sample!("journey.mmd", &["Make tea"]),
    sample!("long_workflow.mmd", &["发现问题", "读取日志"]),
    sample!("mindmap.mmd", &["Origins"]),
    sample!("packet.mmd", &["Source Port"]),
    sample!("pie.mmd", &["Dogs"]),
    sample!("quadrant.mmd", &["We should expand"]),
    sample!("requirement.mmd", &["test_req2"]),
    sample!("sankey.mmd", &["Budget"]),
    sample!("sequence.mmd", &["Customer", "Place order", "Payment"]),
    sample!("state.mmd", &["Still", "Moving", "Crash"]),
    sample!("streaming.mmd", &["客户端", "网关"]),
    sample!("timeline.mmd", &["LinkedIn"]),
    sample!("xychart.mmd", &["Sales Revenue"]),
    sample!("flow_frontmatter.mmd", &["下单", "发货"]),
    sample!("flow_edge_label_semicolon.mmd", &["开始", "结束"]),
    sample!("flow_self_loop.mmd", &["重试"]),
    sample!("flow_back_edge.mmd", &["接入", "处理"]),
    sample!(
        "flow_multi_edge.mmd",
        &["请求", "鉴权", "审计", "执行", "完成"]
    ),
    sample!("flow_wide_lr.mmd", &["接收请求", "返回响应"]),
    sample!(
        "sequence_long.mmd",
        &["打开页面", "POST /items", "校验失败"]
    ),
    sample!("kanban.mmd", &["待办", "接入需求", "进行中", "已完成"]),
    sample!("c4.mmd", &["用户", "应用"]),
    sample!("agentflow.mmd", &["开始", "结束"]),
    sample!(
        "cynefin.mmd",
        &["最佳实践", "专家分析", "实验探索", "快速响应"]
    ),
    sample!("eventmodeling.mmd", &["PlaceOrder", "OrderPlaced"]),
    sample!("info.mmd", &["limu"]),
    sample!("ishikawa.mmd", &["人员", "人手不足", "评审过多"]),
    sample!("railroad.mmd", &["expr"]),
    sample!("swimlane.mmd", &["客户", "下单", "系统", "处理订单"]),
    sample!("treemap.mmd", &["项目", "前端", "后端"]),
    sample!("usecase.mmd", &["Customer", "PlaceOrder"]),
    sample!("venn.mmd", &["前端", "后端", "全栈"]),
    sample!("wardley.mmd", &["组件演进", "user", "app", "db"]),
    sample!("radar.mmd", &["能力雷达", "速度", "力量", "技巧", "模型"]),
    sample!("treeview.mmd", &["Root", "Child A", "Child B"]),
];

fn columns(output: &RenderOutput) -> usize {
    output
        .lines()
        .iter()
        .map(|line| unicode_width::UnicodeWidthStr::width(line.as_str()))
        .max()
        .unwrap_or(0)
}

/// 去掉空白与框线/箭头后的文本：窄列会把长标签折行，折行处可能夹着节点边框，
/// 去掉这些绘制字符后标签的字符序列仍必须完整出现。
fn flattened(text: &str) -> String {
    text.chars()
        .filter(|ch| {
            let code = *ch as u32;
            let box_or_arrow =
                (0x2500..=0x257f).contains(&code) || matches!(ch, '▶' | '◀' | '▼' | '▲');
            !ch.is_whitespace() && !box_or_arrow
        })
        .collect()
}

#[test]
#[ignore = "release acceptance matrix; run with --release -- --ignored --nocapture"]
fn all_samples_render_at_all_widths_with_their_labels() {
    let policy = EnginePolicy::defaults();
    println!("sample\tmode\tengine\twidth\trows\tcols\tlabels\tnotice");
    for sample in SAMPLES {
        let mode = policy.detect_mode(sample.source, true);
        assert_ne!(mode, DiagramMode::SourceOnly, "{} 未被识别", sample.name);
        let expected = policy.engine_for(mode);
        assert_eq!(
            expected,
            match limu_backend::supported(mode) {
                true => RenderEngine::Limu,
                false => RenderEngine::MermaidText,
            },
            "{} 的默认后端与能力表不一致",
            sample.name
        );
        for width in [32usize, 40, 80, 120] {
            let inline = policy
                .render_inline(sample.source, mode, width)
                .unwrap_or_else(|error| panic!("{} @{width}: {error}", sample.name));
            assert!(
                !inline.lines().is_empty(),
                "{} @{width} 是空帧",
                sample.name
            );
            // 详情全图不裁剪；内联是否裁剪由「全图高度 + 图型」独立判定，
            // 不依赖 `inline.clipped()` 自身，避免裁剪与元数据一起回归时漏检。
            let full = policy
                .render_full(sample.source, mode, width)
                .unwrap_or_else(|error| panic!("{} full @{width}: {error}", sample.name));
            let expect_clipped = expected == RenderEngine::Limu
                && mode != DiagramMode::Flowchart
                && full.lines().len() > overview::OVERVIEW_ROW_BUDGET;
            match (inline.clipped(), expect_clipped) {
                (Some(total), true) => {
                    assert_eq!(
                        total,
                        full.lines().len(),
                        "{} @{width} 裁剪总数必须等于全图行数",
                        sample.name
                    );
                    assert_eq!(
                        inline.lines().len(),
                        overview::OVERVIEW_ROW_BUDGET - 1,
                        "{} @{width} 裁剪帧必须保留 20 行（总 {total} 行）",
                        sample.name
                    );
                }
                (None, false) => {}
                (clipped, _) => panic!(
                    "{} @{width} 的裁剪状态与全图高度不符: clipped={clipped:?}, full={} 行",
                    sample.name,
                    full.lines().len()
                ),
            }
            // 详情全图不裁剪；标签在窄列可能折行，按去空白后的字符序列核对。
            let text = full.lines().join("\n");
            let flat = flattened(&text);
            for label in sample.labels {
                assert!(
                    flat.contains(&flattened(label)),
                    "{} @{width} 缺少标签 {label:?}:\n{text}",
                    sample.name
                );
            }
            println!(
                "{}\t{:?}\t{}\t{width}\t{}\t{}\tok\t{}",
                sample.name,
                mode,
                expected.label(),
                inline.lines().len(),
                columns(&inline),
                if expected == RenderEngine::Limu && inline.clipped().is_some() {
                    "clipped"
                } else if inline.lines().len() <= overview::OVERVIEW_ROW_BUDGET {
                    "none"
                } else {
                    "full"
                }
            );
        }
    }
}

#[test]
#[ignore = "release acceptance; run with --release -- --ignored --nocapture"]
fn previously_rejected_diagrams_route_to_limu_and_unsupported_sources_fall_back() {
    let policy = EnginePolicy::defaults();
    for (name, source, mode) in [
        (
            "pie",
            include_str!("../src/mermaid/testdata/pie.mmd"),
            DiagramMode::Pie,
        ),
        (
            "gantt",
            include_str!("../src/mermaid/testdata/gantt.mmd"),
            DiagramMode::Gantt,
        ),
        (
            "xychart",
            include_str!("../src/mermaid/testdata/xychart.mmd"),
            DiagramMode::XyChart,
        ),
        (
            "gitgraph",
            include_str!("../src/mermaid/testdata/gitgraph.mmd"),
            DiagramMode::GitGraph,
        ),
        (
            "sankey",
            include_str!("../src/mermaid/testdata/sankey.mmd"),
            DiagramMode::Sankey,
        ),
        (
            "packet",
            include_str!("../src/mermaid/testdata/packet.mmd"),
            DiagramMode::Packet,
        ),
        (
            "radar",
            include_str!("../src/mermaid/testdata/radar.mmd"),
            DiagramMode::Radar,
        ),
        (
            "treeView",
            include_str!("../src/mermaid/testdata/treeview.mmd"),
            DiagramMode::TreeView,
        ),
    ] {
        assert_eq!(
            policy.engine_for(mode),
            RenderEngine::Limu,
            "{name} 默认由 limu 绘制"
        );
        assert_eq!(
            policy.detect_mode(source, true),
            mode,
            "{name} 识图不得退回 SourceOnly"
        );
        let inline = policy
            .render_inline(source, mode, 80)
            .unwrap_or_else(|error| panic!("{name} limu @80 渲染失败: {error}"));
        assert_eq!(inline.engine(), RenderEngine::Limu);
        assert!(!inline.lines().is_empty(), "{name} limu 输出为空");
        let rollback = EnginePolicy::defaults().with_override(mode, RenderEngine::MermaidText);
        assert_eq!(rollback.engine_for(mode), RenderEngine::MermaidText);
        // radar/treeView 是 limu-only 图型，回退到 mermaid-text 时按契约只展示源码；
        // 其余 6 类仍保留原图型并走 mermaid-text 的旧路径。
        let expected_rollback_mode = if matches!(mode, DiagramMode::Radar | DiagramMode::TreeView) {
            DiagramMode::SourceOnly
        } else {
            mode
        };
        assert_eq!(
            rollback.detect_mode(source, true),
            expected_rollback_mode,
            "{name} 显式回退时的识图结果"
        );
    }
    // 真正未支持场景：limu detector 大小写敏感导致 parse 报 Unsupported，分派层
    // 回退一次 mermaid-text；输出必须与全 mermaid-text 基线逐字节相同。
    let text_only = EnginePolicy::mermaid_text_only();
    for (name, source, mode) in [
        (
            "uppercase-flowchart",
            "FLOWCHART LR\nA-->B\n",
            DiagramMode::Flowchart,
        ),
        (
            "uppercase-sequence",
            "SEQUENCEDIAGRAM\nA->>B: hi\n",
            DiagramMode::Sequence,
        ),
    ] {
        assert_eq!(policy.engine_for(mode), RenderEngine::Limu);
        assert_eq!(
            policy
                .render_inline(source, mode, 80)
                .unwrap_or_else(|error| panic!("{name} 回退失败: {error}")),
            text_only
                .render_inline(source, mode, 80)
                .unwrap_or_else(|error| panic!("{name} 基线失败: {error}")),
            "{name} 的回退输出必须与基线逐字节相同"
        );
    }
    assert_eq!(
        policy.engine_for(DiagramMode::SourceOnly),
        RenderEngine::MermaidText,
        "未知图型仍由 mermaid-text 兜底"
    );
}

#[test]
#[ignore = "release acceptance; run with --release -- --ignored --nocapture"]
fn flowchart_relationships_are_fully_preserved() {
    let dense = include_str!("../src/mermaid/testdata/dense.mmd");
    let overview = overview::build(dense).expect("dense overview");
    assert_eq!(overview.node_count, 144);
    assert_eq!(overview.edge_count, 175);
    assert_eq!(overview.groups.len(), 12);
    assert_eq!(overview.cross_edges.len(), 19, "19 条跨组边逐条保留");
    let intra: usize = overview
        .groups
        .iter()
        .map(|group| group.intra_edges.len())
        .sum();
    assert_eq!(intra, 156, "156 条组内边逐条保留");

    let collaboration = include_str!("../src/mermaid/testdata/collaboration.mmd");
    let overview = overview::build(collaboration).expect("collaboration overview");
    assert_eq!(overview.cross_edges.len(), 8);
    assert_eq!(
        overview
            .groups
            .iter()
            .map(|g| g.intra_edges.len())
            .sum::<usize>(),
        30
    );

    let long = include_str!("../src/mermaid/testdata/long_workflow.mmd");
    let overview = overview::build(long).expect("long_workflow overview");
    assert_eq!(overview.node_count, 72);
    assert_eq!(overview.edge_count, 71);
}

#[test]
#[ignore = "release acceptance; run with --release -- --ignored --nocapture"]
fn new_flowchart_samples_keep_every_declared_edge() {
    use peri_tui_components::mermaid::stream::strip_frontmatter;

    // (文件名, 源码, 期望端点序列)。
    type FlowSample = (
        &'static str,
        &'static str,
        &'static [(&'static str, &'static str)],
    );

    // 概览与解析器的边数必须与声明一致。
    let cases: &[FlowSample] = &[
        (
            "flow_frontmatter",
            include_str!("../src/mermaid/testdata/flow_frontmatter.mmd"),
            &[("A", "B")],
        ),
        (
            "flow_edge_label_semicolon",
            include_str!("../src/mermaid/testdata/flow_edge_label_semicolon.mmd"),
            &[("A", "B")],
        ),
        (
            "flow_self_loop",
            include_str!("../src/mermaid/testdata/flow_self_loop.mmd"),
            &[("A", "A")],
        ),
        (
            "flow_back_edge",
            include_str!("../src/mermaid/testdata/flow_back_edge.mmd"),
            &[("A", "B"), ("B", "A")],
        ),
        (
            "flow_multi_edge",
            include_str!("../src/mermaid/testdata/flow_multi_edge.mmd"),
            &[("A", "B"), ("A", "C"), ("B", "D"), ("C", "D"), ("D", "E")],
        ),
        (
            "flow_wide_lr",
            include_str!("../src/mermaid/testdata/flow_wide_lr.mmd"),
            &[
                ("n1", "n2"),
                ("n2", "n3"),
                ("n3", "n4"),
                ("n4", "n5"),
                ("n5", "n6"),
                ("n6", "n7"),
                ("n7", "n8"),
            ],
        ),
    ];
    for (name, source, endpoints) in cases {
        let graph = mermaid_text::parser::parse(strip_frontmatter(source))
            .unwrap_or_else(|error| panic!("{name} 解析失败: {error}"));
        let declared: Vec<(&str, &str)> = graph
            .edges
            .iter()
            .map(|edge| (edge.from.as_str(), edge.to.as_str()))
            .collect();
        assert_eq!(&declared, endpoints, "{name} 的边端点或顺序被改变");
        let overview = overview::build(source).unwrap_or_else(|error| {
            panic!("{name} 概览失败: {}", error.reason());
        });
        assert_eq!(
            overview.edge_count,
            endpoints.len(),
            "{name} 概览边数与源码声明不一致"
        );
        assert_eq!(
            overview.node_count,
            graph.nodes.len(),
            "{name} 概览节点数与解析器不一致"
        );
    }
    // 自环与反向边：端点相同 / 方向相反都由上面的端点序列钉住；这里再核对标签。
    let semicolon = include_str!("../src/mermaid/testdata/flow_edge_label_semicolon.mmd");
    let graph =
        mermaid_text::parser::parse(strip_frontmatter(semicolon)).expect("semicolon sample");
    assert_eq!(
        graph.edges[0].label.as_deref(),
        Some("标签;含分号"),
        "引号内的分号必须留在边标签里"
    );
}

#[test]
#[ignore = "release acceptance; run with --release -- --ignored --nocapture"]
fn block_keeps_its_labels_edges_and_declared_nesting_levels() {
    let source = include_str!("../src/mermaid/testdata/block_nested_anonymous.mmd");
    assert_eq!(
        source.matches("block").count(),
        3,
        "样例声明 3 层 block（外层 + 两层嵌套）"
    );
    let policy = EnginePolicy::defaults();
    let full = policy
        .render_full(source, DiagramMode::Block, 80)
        .expect("block full");
    let text = full.lines().join("\n");
    for label in [
        "请求入口",
        "鉴权服务",
        "调度服务",
        "执行服务",
        "审计服务",
        "交付出口",
    ] {
        assert!(text.contains(label), "{label} 丢失:\n{text}");
    }
    let arrows = text
        .chars()
        .filter(|glyph| matches!(glyph, '▶' | '◀' | '▼' | '▲'))
        .count();
    assert_eq!(arrows, 6, "6 条有向边必须各画一个箭头:\n{text}");
    // 已知限制：limu 用共享边框表达嵌套组，字符帧无法唯一还原归属。
}

#[test]
#[ignore = "release acceptance; run with --release -- --ignored --nocapture"]
fn dense_inline_prefers_the_overview_and_the_detail_full_keeps_the_graph() {
    let dense = include_str!("../src/mermaid/testdata/dense.mmd");
    let policy = EnginePolicy::defaults();
    let inline = policy
        .render_inline(dense, DiagramMode::Flowchart, 40)
        .expect("dense inline");
    assert!(inline.lines().len() <= overview::OVERVIEW_ROW_BUDGET);
    let text = inline.lines().join("\n");
    assert!(text.contains("144") && text.contains("175") && text.contains("12"));
    assert!(text.contains("156"), "组内边总数: {text}");

    let full = policy
        .render_full(dense, DiagramMode::Flowchart, 120)
        .expect("dense full");
    assert!(full.lines().len() > inline.lines().len());
    println!(
        "dense full @120: {} lines, {} columns, clipped={:?}",
        full.lines().len(),
        columns(&full),
        full.clipped()
    );
}

/// 预览状态机与引擎策略一致：默认策略下首批 limu 图型产生 Frame。
#[test]
#[ignore = "release acceptance; run with --release -- --ignored --nocapture"]
fn preview_engine_uses_the_production_defaults() {
    let mut engine = PreviewEngine::with_policy(EnginePolicy::defaults());
    let sequence = peri_tui_components::mermaid::fence::MermaidFence {
        kind: peri_tui_components::mermaid::fence::FenceKind::Backtick,
        marker_len: 3,
        language: "mermaid".to_string(),
        info: "mermaid".to_string(),
        open_start: 0,
        body_start: 10,
        body_end: 10 + include_str!("../src/mermaid/testdata/sequence.mmd").len(),
        end: 10 + include_str!("../src/mermaid/testdata/sequence.mmd").len() + 4,
        close: peri_tui_components::mermaid::fence::FenceClose::Closed,
        opener_confirmed: true,
        opening_line: "```mermaid".to_string(),
        raw: include_str!("../src/mermaid/testdata/sequence.mmd").to_string(),
        source: include_str!("../src/mermaid/testdata/sequence.mmd").to_string(),
    };
    let key = peri_tui_components::mermaid::fence::MermaidFenceKey {
        message: peri_tui_components::mermaid::fence::MermaidMessageIdentity {
            session_id: "acceptance".to_string(),
            message: peri_tui_components::mermaid::fence::MermaidMessageRef::Persistent(
                "sequence".to_string(),
            ),
        },
        open_start: 0,
    };
    engine.observe(key.clone(), &sequence, 80, true, std::time::Instant::now());
    let job = engine
        .take_due(std::time::Instant::now())
        .expect("final job is due");
    assert_eq!(job.engine, RenderEngine::Limu);
    let result = engine::render_final_with(job.engine, job.source.as_str(), job.mode, job.width)
        .expect("sequence renders");
    assert!(engine.complete(job, Ok(result), std::time::Instant::now()));
    match engine.peek(&key, &sequence, 80).content {
        PreviewContent::Frame { lines, engine, .. } => {
            assert_eq!(engine, RenderEngine::Limu);
            assert!(lines.len() <= overview::OVERVIEW_ROW_BUDGET);
        }
        PreviewContent::Source => panic!("expected a limu frame"),
    }
}
