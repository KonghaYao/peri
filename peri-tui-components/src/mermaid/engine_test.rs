//! 引擎分派测试：默认表、回退开关、概览门控、两个后端的一致性与能力边界。

use super::{
    BLOCK_ENGINE_ENV, ENGINE_ENV, EnginePolicy, FLOWCHART_ENGINE_ENV, RenderEngine, Surface,
    engine_for, render_final, render_with,
};
use crate::mermaid::frame::{FailureKind, render_source};
use crate::mermaid::overview::OVERVIEW_ROW_BUDGET;
use crate::mermaid::stream::DiagramMode;

const FLOWCHART: &str = include_str!("testdata/flowchart.mmd");
const SEQUENCE: &str = include_str!("testdata/sequence.mmd");
const BLOCK: &str = include_str!("testdata/block_nested_anonymous.mmd");
const DENSE: &str = include_str!("testdata/dense.mmd");
const PIE: &str = include_str!("testdata/pie.mmd");

fn frame_text(output: &crate::mermaid::frame::RenderOutput) -> String {
    output.lines().join("\n")
}

#[test]
fn defaults_route_the_first_batch_to_limu() {
    let policy = EnginePolicy::defaults();
    for mode in [
        DiagramMode::Flowchart,
        DiagramMode::Sequence,
        DiagramMode::Block,
    ] {
        assert_eq!(
            policy.engine_for(mode),
            RenderEngine::Limu,
            "{mode:?} 应默认走 limu"
        );
    }
    for mode in [
        DiagramMode::Unknown,
        DiagramMode::State,
        DiagramMode::Class,
        DiagramMode::Er,
        DiagramMode::Pie,
        DiagramMode::Journey,
        DiagramMode::Gantt,
        DiagramMode::Timeline,
        DiagramMode::GitGraph,
        DiagramMode::Mindmap,
        DiagramMode::Quadrant,
        DiagramMode::Requirement,
        DiagramMode::Sankey,
        DiagramMode::XyChart,
        DiagramMode::Architecture,
        DiagramMode::Packet,
        DiagramMode::SourceOnly,
    ] {
        assert_eq!(
            policy.engine_for(mode),
            RenderEngine::MermaidText,
            "{mode:?} 必须保持 mermaid-text"
        );
    }
}

#[test]
fn global_and_per_type_overrides_roll_back_the_first_batch() {
    let rollback = EnginePolicy::defaults().with_global_override(RenderEngine::MermaidText);
    for mode in [
        DiagramMode::Flowchart,
        DiagramMode::Sequence,
        DiagramMode::Block,
    ] {
        assert_eq!(
            rollback.engine_for(mode),
            RenderEngine::MermaidText,
            "全局回退必须覆盖 PR2 默认表"
        );
    }

    let all_limu = EnginePolicy::defaults().with_global_override(RenderEngine::Limu);
    assert_eq!(
        all_limu.engine_for(DiagramMode::Flowchart),
        RenderEngine::Limu
    );
    assert_eq!(
        all_limu.engine_for(DiagramMode::State),
        RenderEngine::MermaidText,
        "limu 未编译的图型不能被全局覆盖误派"
    );
    assert_eq!(
        all_limu.engine_for(DiagramMode::SourceOnly),
        RenderEngine::MermaidText
    );

    let per_type = all_limu.with_override(DiagramMode::Flowchart, RenderEngine::MermaidText);
    assert_eq!(
        per_type.engine_for(DiagramMode::Flowchart),
        RenderEngine::MermaidText,
        "按图型覆盖优先于全局覆盖"
    );
    assert_eq!(
        per_type.engine_for(DiagramMode::Sequence),
        RenderEngine::Limu
    );
    assert_eq!(
        per_type
            .with_override(DiagramMode::Class, RenderEngine::Limu)
            .engine_for(DiagramMode::Class),
        RenderEngine::MermaidText,
        "不支持的图型即使显式覆盖也不派给 limu"
    );
}

#[test]
fn env_switches_are_parsed_with_per_type_priority() {
    let policy = EnginePolicy::from_lookup(|key| match key {
        ENGINE_ENV => Some("mermaid-text".to_string()),
        FLOWCHART_ENGINE_ENV => Some("limu".to_string()),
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
        RenderEngine::MermaidText
    );
    assert_eq!(
        policy.engine_for(DiagramMode::Block),
        RenderEngine::MermaidText
    );

    let invalid = EnginePolicy::from_lookup(|key| (key == ENGINE_ENV).then(|| "bogus".to_string()));
    assert_eq!(
        invalid.engine_for(DiagramMode::Flowchart),
        RenderEngine::Limu,
        "非法值保持默认表"
    );

    // 全局 limu 只影响支持图型；未编译图型仍夹回 mermaid-text。
    let all_limu = EnginePolicy::from_lookup(|key| (key == ENGINE_ENV).then(|| "limu".to_string()));
    assert_eq!(
        all_limu.engine_for(DiagramMode::Flowchart),
        RenderEngine::Limu
    );
    assert_eq!(
        all_limu.engine_for(DiagramMode::Gantt),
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
    // 用 pie 源码显式请求 limu：limu 在 parse 阶段报 unsupported-diagram，
    // 分派层应透明回退 mermaid-text，而不是把错误抛给预览。
    let output = render_with(
        RenderEngine::Limu,
        PIE,
        DiagramMode::Flowchart,
        80,
        Surface::Inline,
    )
    .expect("fallback renders");
    let expected = render_source(PIE, 80).expect("mermaid-text renders pie");
    assert_eq!(output.lines(), expected.lines());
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
}

#[test]
fn block_final_failure_is_a_short_syntax_reason() {
    let broken = "block-beta\n  A -->\n";
    let error = render_final(broken, DiagramMode::Block, 80).expect_err("limu rejects the columns");
    assert_eq!(error.kind(), FailureKind::Syntax);
    assert!(!error.reason().contains('\n'));
    assert!(error.reason().chars().count() <= 161);
}

#[test]
fn frontmatter_flowchart_renders_through_limu() {
    let source = "---\ntitle: Orders\n---\nflowchart TD\n  A[\"下单\"] --> B[\"发货\"]\n";
    let output = render_final(source, DiagramMode::Flowchart, 80).expect("limu parses frontmatter");
    let text = frame_text(&output);
    assert!(text.contains("下单") && text.contains("发货"), "{text}");

    // mermaid-text 0.58 把 `---` 当作未知图型；回退开关下这类源码只给短原因，
    // 这是能力边界而不是回归（默认路径走 limu）。
    let error = render_with(
        RenderEngine::MermaidText,
        source,
        DiagramMode::Flowchart,
        80,
        Surface::Inline,
    )
    .expect_err("mermaid-text cannot parse frontmatter");
    assert_eq!(error.kind(), FailureKind::Unsupported);
}

#[test]
fn engine_for_agrees_with_the_dispatch_table() {
    let policy = EnginePolicy::defaults();
    assert_eq!(
        engine_for(DiagramMode::Flowchart),
        policy.engine_for(DiagramMode::Flowchart),
        "进程级入口必须委托同一个策略实现"
    );
    assert_eq!(engine_for(DiagramMode::State), RenderEngine::MermaidText);
}
