//! 引擎分派测试：默认表、显式选择 limu、概览门控、两个后端的一致性与能力边界。

use super::{
    BLOCK_ENGINE_ENV, ENGINE_ENV, EnginePolicy, FLOWCHART_ENGINE_ENV, RenderEngine,
    SEQUENCE_ENGINE_ENV, Surface, engine_for, render_with,
};
use crate::mermaid::frame::{FailureKind, render_source};
use crate::mermaid::layout::{MAX_LAYOUT_OUTPUT_BYTES, MAX_LAYOUT_SOURCE_BYTES};
use crate::mermaid::overview::{self, OVERVIEW_ROW_BUDGET};
use crate::mermaid::stream::DiagramMode;

const FLOWCHART: &str = include_str!("testdata/flowchart.mmd");
const SEQUENCE: &str = include_str!("testdata/sequence.mmd");
const BLOCK: &str = include_str!("testdata/block_nested_anonymous.mmd");
const DENSE: &str = include_str!("testdata/dense.mmd");
const PIE: &str = include_str!("testdata/pie.mmd");

fn frame_text(output: &crate::mermaid::frame::RenderOutput) -> String {
    output.lines().join("\n")
}

/// 生产默认策略：limu-ascii 可画的 33 类走 limu。
fn limu_policy() -> EnginePolicy {
    EnginePolicy::defaults()
}

fn text_policy() -> EnginePolicy {
    EnginePolicy::mermaid_text_only()
}

const LIMU_MODES: [DiagramMode; 33] = [
    DiagramMode::Flowchart,
    DiagramMode::Sequence,
    DiagramMode::State,
    DiagramMode::Class,
    DiagramMode::Er,
    DiagramMode::Mindmap,
    DiagramMode::Architecture,
    DiagramMode::Journey,
    DiagramMode::Timeline,
    DiagramMode::Quadrant,
    DiagramMode::Requirement,
    DiagramMode::Block,
    DiagramMode::Kanban,
    DiagramMode::C4,
    DiagramMode::AgentFlow,
    DiagramMode::Cynefin,
    DiagramMode::EventModeling,
    DiagramMode::Info,
    DiagramMode::Ishikawa,
    DiagramMode::Railroad,
    DiagramMode::Swimlane,
    DiagramMode::Treemap,
    DiagramMode::UseCase,
    DiagramMode::Venn,
    DiagramMode::Wardley,
    DiagramMode::Pie,
    DiagramMode::Gantt,
    DiagramMode::GitGraph,
    DiagramMode::Sankey,
    DiagramMode::XyChart,
    DiagramMode::Packet,
    DiagramMode::Radar,
    DiagramMode::TreeView,
];

#[test]
fn the_default_table_follows_the_limu_ascii_capability_table() {
    let policy = EnginePolicy::defaults();
    for mode in LIMU_MODES {
        assert_eq!(
            policy.engine_for(mode),
            RenderEngine::Limu,
            "{mode:?} 属于 limu-ascii 可画图型，默认必须走 limu"
        );
    }
    for mode in [DiagramMode::Unknown, DiagramMode::SourceOnly] {
        assert_eq!(
            policy.engine_for(mode),
            RenderEngine::MermaidText,
            "{mode:?} 不被 limu-ascii 绘制，默认必须保持 mermaid-text/源码"
        );
    }
    assert_eq!(
        DiagramMode::ALL.len(),
        DiagramMode::COUNT,
        "默认表覆盖全部变体"
    );
}

#[test]
fn mermaid_text_only_routes_every_diagram_to_mermaid_text() {
    let policy = EnginePolicy::mermaid_text_only();
    for mode in DiagramMode::ALL {
        assert_eq!(
            policy.engine_for(mode),
            RenderEngine::MermaidText,
            "{mode:?} 在显式基线里必须走 mermaid-text"
        );
    }
}

#[test]
fn block_is_only_detected_when_limu_is_selected() {
    let source = "block-beta\n  A B\n";
    assert_eq!(
        EnginePolicy::defaults().detect_mode(source, true),
        DiagramMode::Block,
        "默认走 limu：block 闭合后绘制"
    );
    assert_eq!(
        text_policy().detect_mode(source, true),
        DiagramMode::SourceOnly,
        "回退 mermaid-text 后 block 与 main 一致：按未知图型只展示源码"
    );
    // 其他图型不受 block 降级影响。
    for policy in [text_policy(), EnginePolicy::defaults()] {
        assert_eq!(
            policy.detect_mode("flowchart LR\nA-->B\n", true),
            DiagramMode::Flowchart
        );
        assert_eq!(
            policy.detect_mode("sequencediagram\nA->>B: hi\n", true),
            DiagramMode::Sequence
        );
    }
}

#[test]
fn full_surface_rejects_oversized_sources_before_rendering() {
    // 45,000 个 CJK 字符的注释约 135 KiB：超过 128 KiB 字节门，但仍在 limu
    // 50k UTF-16 解析上限内。旧实现的 Full 路径会继续解析/排版并成功，
    // 新门在解析前拒绝；两个后端同一口径。
    let mut source = String::from("flowchart LR\n  A[\"下单\"] --> B[\"发货\"]\n%% ");
    source.push_str(&"注".repeat(45_000));
    source.push('\n');
    assert!(source.len() > MAX_LAYOUT_SOURCE_BYTES);
    for engine in [RenderEngine::Limu, RenderEngine::MermaidText] {
        let error = render_with(engine, &source, DiagramMode::Flowchart, 80, Surface::Full)
            .expect_err("全图不得渲染超预算源码");
        assert_eq!(error.kind(), FailureKind::Budget, "{engine:?}");
        assert!(!error.reason().contains('\n'), "{engine:?}");
    }
}

#[test]
fn full_surface_output_gate_maps_to_a_short_budget_reason() {
    assert!(super::enforce_full_source_budget(MAX_LAYOUT_SOURCE_BYTES).is_ok());
    let error =
        super::enforce_full_source_budget(MAX_LAYOUT_SOURCE_BYTES + 1).expect_err("超出源码上限");
    assert_eq!(error.kind(), FailureKind::Budget);
    assert!(!error.reason().contains('\n'));

    // 2 MiB 输出在 limu 的 1M 格绘制门内实际不可达；直接核对输出门本身，
    // 保证两个后端共用同一上限、失败仍是短 `Budget` 原因。
    assert!(super::enforce_full_output_budget(MAX_LAYOUT_OUTPUT_BYTES).is_ok());
    let error =
        super::enforce_full_output_budget(MAX_LAYOUT_OUTPUT_BYTES + 1).expect_err("超出输出上限");
    assert_eq!(error.kind(), FailureKind::Budget);
    assert!(!error.reason().contains('\n'));
}

#[test]
fn limu_only_env_rollbacks_fall_back_to_the_source_view() {
    // 13 类 limu-only 图型与 radar/treeView、block 同口径：按图型回退 mermaid-text
    // 时只展示源码，不排队、不报能力错误。key 与首行一起核对，避免变量名与实际图型脱节。
    const CASES: [(DiagramMode, &str, &str); 15] = [
        (
            DiagramMode::Kanban,
            "PERI_MERMAID_ENGINE_KANBAN",
            "kanban\n",
        ),
        (DiagramMode::C4, "PERI_MERMAID_ENGINE_C4", "C4Context\n"),
        (
            DiagramMode::Radar,
            "PERI_MERMAID_ENGINE_RADAR",
            "radar-beta\n",
        ),
        (
            DiagramMode::TreeView,
            "PERI_MERMAID_ENGINE_TREEVIEW",
            "treeView-beta\n",
        ),
        (
            DiagramMode::AgentFlow,
            "PERI_MERMAID_ENGINE_AGENTFLOW",
            "agentflow-beta\n",
        ),
        (
            DiagramMode::Cynefin,
            "PERI_MERMAID_ENGINE_CYNEFIN",
            "cynefin-beta\n",
        ),
        (
            DiagramMode::EventModeling,
            "PERI_MERMAID_ENGINE_EVENTMODELING",
            "eventmodeling\n",
        ),
        (DiagramMode::Info, "PERI_MERMAID_ENGINE_INFO", "info\n"),
        (
            DiagramMode::Ishikawa,
            "PERI_MERMAID_ENGINE_ISHIKAWA",
            "ishikawa\n",
        ),
        (
            DiagramMode::Railroad,
            "PERI_MERMAID_ENGINE_RAILROAD",
            "railroad-ebnf-beta\n",
        ),
        (
            DiagramMode::Swimlane,
            "PERI_MERMAID_ENGINE_SWIMLANE",
            "swimlane-beta\n",
        ),
        (
            DiagramMode::Treemap,
            "PERI_MERMAID_ENGINE_TREEMAP",
            "treemap-beta\n",
        ),
        (
            DiagramMode::UseCase,
            "PERI_MERMAID_ENGINE_USECASE",
            "usecase-beta\n",
        ),
        (DiagramMode::Venn, "PERI_MERMAID_ENGINE_VENN", "venn-beta\n"),
        (
            DiagramMode::Wardley,
            "PERI_MERMAID_ENGINE_WARDLEY",
            "wardley-beta\n",
        ),
    ];
    for (mode, key, header) in CASES {
        assert_eq!(
            super::engine_env(mode),
            Some(key),
            "{mode:?} 的按图型变量名"
        );
        let policy =
            EnginePolicy::from_lookup(|lookup| (lookup == key).then(|| "mermaid-text".to_string()));
        assert_eq!(
            policy.engine_for(mode),
            RenderEngine::MermaidText,
            "{key} 必须回退 {mode:?}"
        );
        assert_eq!(
            policy.detect_mode(header, true),
            DiagramMode::SourceOnly,
            "{key} 让 {mode:?} 回到源码视图"
        );
        // 未被覆盖的另一个 limu-only 图型仍走默认 limu。
        let other = if mode == DiagramMode::Kanban {
            DiagramMode::C4
        } else {
            DiagramMode::Kanban
        };
        assert_eq!(
            policy.engine_for(other),
            RenderEngine::Limu,
            "{key} 只影响自身图型"
        );
    }

    // 全局回退把 13 类一起降级；默认表下它们仍可绘制。
    let global = EnginePolicy::defaults().with_global_override(RenderEngine::MermaidText);
    let defaults = EnginePolicy::defaults();
    for (mode, _, header) in CASES {
        assert_eq!(
            global.detect_mode(header, true),
            DiagramMode::SourceOnly,
            "全局回退：{mode:?} 只展示源码"
        );
        assert_eq!(
            defaults.detect_mode(header, true),
            mode,
            "默认策略：{mode:?} 仍保留自身模式"
        );
    }
}

#[test]
fn global_and_per_type_overrides_can_roll_back_to_mermaid_text() {
    let rollback = EnginePolicy::defaults().with_global_override(RenderEngine::MermaidText);
    for mode in LIMU_MODES {
        assert_eq!(
            rollback.engine_for(mode),
            RenderEngine::MermaidText,
            "全局 mermaid-text 必须回退 {mode:?}"
        );
    }

    let all_limu = EnginePolicy::mermaid_text_only().with_global_override(RenderEngine::Limu);
    assert_eq!(
        all_limu.engine_for(DiagramMode::Flowchart),
        RenderEngine::Limu
    );
    assert_eq!(
        all_limu.engine_for(DiagramMode::Gantt),
        RenderEngine::Limu,
        "8 类新图型已进入 limu 能力表"
    );
    assert_eq!(
        all_limu.engine_for(DiagramMode::SourceOnly),
        RenderEngine::MermaidText
    );

    let per_type =
        EnginePolicy::defaults().with_override(DiagramMode::Flowchart, RenderEngine::MermaidText);
    assert_eq!(
        per_type.engine_for(DiagramMode::Flowchart),
        RenderEngine::MermaidText,
        "按图型覆盖优先于全局/默认"
    );
    assert_eq!(
        per_type.engine_for(DiagramMode::Sequence),
        RenderEngine::Limu
    );
    assert_eq!(
        EnginePolicy::defaults()
            .with_override(DiagramMode::Pie, RenderEngine::Limu)
            .engine_for(DiagramMode::Pie),
        RenderEngine::Limu,
        "8 类新图型可显式按图型选择 limu"
    );
    assert_eq!(
        EnginePolicy::defaults()
            .with_override(DiagramMode::SourceOnly, RenderEngine::Limu)
            .engine_for(DiagramMode::SourceOnly),
        RenderEngine::MermaidText,
        "未支持的占位图型即使显式覆盖也不派给 limu"
    );
}

#[test]
fn env_switches_are_parsed_with_per_type_priority() {
    let policy = EnginePolicy::from_lookup(|key| match key {
        ENGINE_ENV => Some("mermaid-text".to_string()),
        FLOWCHART_ENGINE_ENV => Some("limu".to_string()),
        SEQUENCE_ENGINE_ENV => Some("limu".to_string()),
        BLOCK_ENGINE_ENV => Some("mermaid-text".to_string()),
        _ => None,
    });
    assert_eq!(
        policy.engine_for(DiagramMode::Flowchart),
        RenderEngine::Limu,
        "按图型变量优先于全局变量"
    );
    assert_eq!(
        policy.engine_for(DiagramMode::Sequence),
        RenderEngine::Limu,
        "按图型的 SEQUENCE 变量同样生效"
    );
    assert_eq!(
        policy.engine_for(DiagramMode::Block),
        RenderEngine::MermaidText,
        "按图型的 BLOCK 变量覆盖全局/默认"
    );
    assert_eq!(
        policy.engine_for(DiagramMode::Kanban),
        RenderEngine::MermaidText,
        "未覆盖的图型跟随全局回退"
    );

    let invalid = EnginePolicy::from_lookup(|key| (key == ENGINE_ENV).then(|| "bogus".to_string()));
    assert_eq!(
        invalid.engine_for(DiagramMode::Flowchart),
        RenderEngine::Limu,
        "非法值保持默认表"
    );

    // 空值等价于未设置：不触发告警，也不改变默认表。
    let empty = EnginePolicy::from_lookup(|key| match key {
        ENGINE_ENV => Some(String::new()),
        FLOWCHART_ENGINE_ENV => Some("  ".to_string()),
        _ => None,
    });
    assert_eq!(empty.engine_for(DiagramMode::Flowchart), RenderEngine::Limu);

    // 全局 limu 只影响支持图型；不支持图型仍夹回 mermaid-text。
    let all_limu = EnginePolicy::from_lookup(|key| (key == ENGINE_ENV).then(|| "limu".to_string()));
    assert_eq!(
        all_limu.engine_for(DiagramMode::Flowchart),
        RenderEngine::Limu
    );
    assert_eq!(
        all_limu.engine_for(DiagramMode::Gantt),
        RenderEngine::Limu,
        "8 类新图型已进入 limu 能力表"
    );
    assert_eq!(
        all_limu.engine_for(DiagramMode::SourceOnly),
        RenderEngine::MermaidText
    );
}

#[test]
fn mermaid_text_path_matches_the_frame_renderer_byte_for_byte() {
    for (source, mode) in [
        (FLOWCHART, DiagramMode::Flowchart),
        (SEQUENCE, DiagramMode::Sequence),
        (PIE, DiagramMode::Pie),
    ] {
        for width in [24, 40, 80] {
            let output = render_with(
                RenderEngine::MermaidText,
                source,
                mode,
                width,
                Surface::Inline,
            )
            .expect("mermaid-text renders");
            let expected = render_source(source, width).expect("reference render");
            assert_eq!(
                output.lines(),
                expected.lines(),
                "{mode:?} @ {width} 列的 mermaid-text 路径必须逐行一致"
            );
        }
    }
}

#[test]
fn dense_inline_uses_the_semantic_overview_and_full_keeps_the_graph() {
    let inline = render_with(
        RenderEngine::Limu,
        DENSE,
        DiagramMode::Flowchart,
        80,
        Surface::Inline,
    )
    .expect("dense inline renders");
    assert!(
        inline.lines().len() <= OVERVIEW_ROW_BUDGET,
        "聊天内联必须先走概览: {} 行",
        inline.lines().len()
    );
    let inline_text = frame_text(&inline);
    assert!(
        inline_text.contains("144") && inline_text.contains("175"),
        "概览需保留节点/边计数: {inline_text}"
    );

    let full = render_with(
        RenderEngine::Limu,
        DENSE,
        DiagramMode::Flowchart,
        80,
        Surface::Full,
    )
    .expect("dense full renders");
    assert!(
        full.lines().len() > inline.lines().len(),
        "详情全图不能被概览裁剪：{} vs {}",
        full.lines().len(),
        inline.lines().len()
    );
    assert!(frame_text(&full).contains("接收记录"), "全图需包含节点标签");
}

#[test]
fn limu_unsupported_falls_back_to_mermaid_text_once() {
    // 新契约：0.2.2 起 pie 由 limu 直接绘制，不再在 parse 阶段报 Unsupported。
    let pie = render_with(
        RenderEngine::Limu,
        PIE,
        DiagramMode::Pie,
        80,
        Surface::Inline,
    )
    .expect("pie renders with limu");
    assert_eq!(pie.engine(), RenderEngine::Limu);
    let text = frame_text(&pie);
    assert!(!text.trim().is_empty(), "pie 输出为空");
    for label in ["Dogs", "Cats", "Rats"] {
        assert!(text.contains(label), "{label} 丢失:\n{text}");
    }

    // 回退机制仍在：limu detector 大小写敏感，大写 `FLOWCHART` 触发 Unsupported，
    // 分派层必须透明回退 mermaid-text 一次并报告实际生产者。
    let source = "FLOWCHART LR\nA-->B\n";
    let fallback = render_with(
        RenderEngine::Limu,
        source,
        DiagramMode::Flowchart,
        80,
        Surface::Inline,
    )
    .expect("fallback renders");
    let expected = render_source(source, 80).expect("mermaid-text renders uppercase flowchart");
    assert_eq!(fallback.lines(), expected.lines());
    assert_eq!(fallback.engine(), RenderEngine::MermaidText);
}

#[test]
fn unsupported_source_errors_enable_the_text_fallback() {
    // 原有 20 类仍按 main 的宽松首词匹配（`SEQUENCEDIAGRAM`、`GRAPH`），但
    // limu 0.2.2 detector 大小写敏感。parse 阶段报 Unsupported 时必须回退
    // mermaid-text，而不是变成 Syntax 直接展示给用户。
    for (source, mode) in [
        ("SEQUENCEDIAGRAM\nA->>B: hi\n", DiagramMode::Sequence),
        ("FLOWCHART LR\nA-->B\n", DiagramMode::Flowchart),
    ] {
        let output = render_with(RenderEngine::Limu, source, mode, 80, Surface::Inline)
            .unwrap_or_else(|error| panic!("{mode:?} 大小写变体应回退: {error}"));
        assert_eq!(
            output.engine(),
            RenderEngine::MermaidText,
            "{mode:?} 大小写变体由 mermaid-text 兜底"
        );
        assert!(!output.lines().is_empty());
    }
}

#[test]
fn unsupported_source_errors_map_to_the_unsupported_kind() {
    let failure = super::limu_failure(crate::mermaid::limu_backend::LimuRenderError::Source {
        code: crate::mermaid::limu_backend::LimuErrorCode::Unsupported,
        message: "unknown diagram".to_string(),
        line: 0,
        column: 0,
    });
    assert_eq!(failure.kind(), FailureKind::Unsupported);
}

#[test]
fn block_is_limu_only() {
    let frame = render_with(
        RenderEngine::Limu,
        BLOCK,
        DiagramMode::Block,
        80,
        Surface::Inline,
    )
    .expect("limu renders block");
    assert_eq!(frame.engine(), RenderEngine::Limu);
    let text = frame_text(&frame);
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
    assert!(text.contains('▶'), "缺少有向边:\n{text}");

    let error = render_with(
        RenderEngine::MermaidText,
        BLOCK,
        DiagramMode::Block,
        80,
        Surface::Inline,
    )
    .expect_err("mermaid-text 不承担 block 的内联绘制");
    assert_eq!(error.kind(), FailureKind::Unsupported);
    assert!(
        error.reason().is_ascii(),
        "面向用户的失败文案保持英文/类型化: {}",
        error.reason()
    );
}

#[test]
fn block_final_failure_is_a_short_syntax_reason() {
    let broken = "block-beta\n  A -->\n";
    let error = limu_policy()
        .render_final(broken, DiagramMode::Block, 80)
        .expect_err("limu rejects the columns");
    assert_eq!(error.kind(), FailureKind::Syntax);
    assert!(!error.reason().contains('\n'));
    assert!(error.reason().chars().count() <= 161);
}

#[test]
fn frontmatter_flowchart_renders_on_both_backends() {
    let source = "---\ntitle: Orders\n---\nflowchart TD\n  A[\"下单\"] --> B[\"发货\"]\n";
    for policy in [text_policy(), limu_policy()] {
        let output = policy
            .render_final(source, DiagramMode::Flowchart, 80)
            .expect("frontmatter 被规范化后再解析");
        let text = frame_text(&output);
        assert!(text.contains("下单") && text.contains("发货"), "{text}");
    }
}

#[test]
fn frontmatter_dense_flowchart_uses_the_overview_gate() {
    let source = format!("---\ntitle: Orders\n---\n{DENSE}");
    for policy in [text_policy(), limu_policy()] {
        let inline = policy
            .render_inline(&source, DiagramMode::Flowchart, 80)
            .expect("inline renders");
        assert!(
            inline.lines().len() <= OVERVIEW_ROW_BUDGET,
            "带 frontmatter 的大图必须先走概览: {} 行",
            inline.lines().len()
        );
        let text = frame_text(&inline);
        assert!(
            text.contains("144") && text.contains("175"),
            "概览需保留节点/边计数: {text}"
        );

        let full = policy
            .render_full(&source, DiagramMode::Flowchart, 80)
            .expect("full renders");
        assert!(
            full.lines().len() > inline.lines().len(),
            "详情全图不能被概览裁剪"
        );
    }

    // 详情面板的概览来源与聊天同一口径：能构建，且判定为大图。
    let overview = overview::build(&source).expect("frontmatter 不影响概览构建");
    assert!(overview.prefers_overview());
    assert!(!overview.lines(80, OVERVIEW_ROW_BUDGET).is_empty());
}

#[test]
fn engine_for_agrees_with_the_process_policy_snapshot() {
    // 不假设宿主环境变量：进程级入口必须与它自己的策略快照逐项一致。
    let policy = super::policy();
    for mode in DiagramMode::ALL {
        assert_eq!(engine_for(mode), policy.engine_for(mode), "{mode:?}");
    }
}

#[test]
fn limit_errors_are_budget_failures_without_string_comparison() {
    use crate::mermaid::limu_backend::LimuErrorCode;

    let failure = super::limu_failure(super::LimuRenderError::Source {
        code: LimuErrorCode::Limit,
        message: "too many edges".to_string(),
        line: 0,
        column: 0,
    });
    assert_eq!(failure.kind(), FailureKind::Budget);

    let failure = super::limu_failure(super::LimuRenderError::Source {
        code: LimuErrorCode::Syntax,
        message: "bad".to_string(),
        line: 1,
        column: 2,
    });
    assert_eq!(failure.kind(), FailureKind::Syntax);
}
