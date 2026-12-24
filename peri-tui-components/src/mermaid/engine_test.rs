//! 单一绘制路径的图型、概览、预算与错误边界。

use super::{detect_mode, render_final, render_full, render_inline};
use crate::mermaid::frame::FailureKind;
use crate::mermaid::layout::{MAX_LAYOUT_OUTPUT_BYTES, MAX_LAYOUT_SOURCE_BYTES};
use crate::mermaid::overview::{self, OVERVIEW_ROW_BUDGET};
use crate::mermaid::stream::DiagramMode;

const BLOCK: &str = include_str!("testdata/block_nested_anonymous.mmd");
const DENSE: &str = include_str!("testdata/dense.mmd");
const PIE: &str = include_str!("testdata/pie.mmd");

fn frame_text(output: &crate::mermaid::frame::RenderOutput) -> String {
    output.lines().join("\n")
}

#[test]
fn only_recognized_diagrams_are_drawn() {
    let mut supported = 0;
    for mode in DiagramMode::ALL {
        if matches!(mode, DiagramMode::Unknown | DiagramMode::SourceOnly) {
            let error = render_inline("graph LR\nA-->B\n", mode, 80).expect_err("source only");
            assert_eq!(error.kind(), FailureKind::Unsupported);
        } else {
            assert!(super::limu_backend::supported(mode));
            supported += 1;
        }
    }
    assert_eq!(supported, 33);
    assert_eq!(detect_mode(BLOCK, true), DiagramMode::Block);
    assert_eq!(detect_mode("KANBAN\n", true), DiagramMode::SourceOnly);
}

#[test]
fn recognized_header_case_is_normalized_without_changing_labels() {
    for (canonical, variant, mode) in [
        (
            "%% graph\n  flowchart LR\nA[FLOWCHART]-->B\n",
            "%% graph\n  FLOWCHART LR\nA[FLOWCHART]-->B\n",
            DiagramMode::Flowchart,
        ),
        (
            "sequenceDiagram\nA->>B: Hi\n",
            "SEQUENCEDIAGRAM\nA->>B: Hi\n",
            DiagramMode::Sequence,
        ),
    ] {
        assert_eq!(detect_mode(variant, true), mode);
        let expected = render_inline(canonical, mode, 80).expect("canonical header");
        let rendered = render_inline(variant, mode, 80).expect("case variant");
        assert_eq!(rendered, expected);
    }
}

#[test]
fn full_surface_rejects_oversized_sources_before_rendering() {
    let source = format!("flowchart LR\nA-->B\n%% {}\n", "注".repeat(45_000));
    assert!(source.len() > MAX_LAYOUT_SOURCE_BYTES);
    let error = render_full(&source, DiagramMode::Flowchart, 80).expect_err("超出源码上限");
    assert_eq!(error.kind(), FailureKind::Budget);
    assert!(!error.reason().contains('\n'));
}

#[test]
fn full_surface_output_gate_maps_to_a_short_budget_reason() {
    assert!(super::enforce_full_source_budget(MAX_LAYOUT_SOURCE_BYTES).is_ok());
    let error =
        super::enforce_full_source_budget(MAX_LAYOUT_SOURCE_BYTES + 1).expect_err("超出源码上限");
    assert_eq!(error.kind(), FailureKind::Budget);
    assert!(!error.reason().contains('\n'));

    // 2 MiB 输出在 limu 的 1M 格绘制门内实际不可达；直接核对输出门本身，
    // 保证失败仍是短 `Budget` 原因。
    assert!(super::enforce_full_output_budget(MAX_LAYOUT_OUTPUT_BYTES).is_ok());
    let error =
        super::enforce_full_output_budget(MAX_LAYOUT_OUTPUT_BYTES + 1).expect_err("超出输出上限");
    assert_eq!(error.kind(), FailureKind::Budget);
    assert!(!error.reason().contains('\n'));
}

#[test]
fn dense_inline_uses_the_semantic_overview_and_full_keeps_the_graph() {
    let inline = render_inline(DENSE, DiagramMode::Flowchart, 80).expect("dense inline renders");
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

    let full = render_full(DENSE, DiagramMode::Flowchart, 80).expect("dense full renders");
    assert!(
        full.lines().len() > inline.lines().len(),
        "详情全图不能被概览裁剪：{} vs {}",
        full.lines().len(),
        inline.lines().len()
    );
    assert!(frame_text(&full).contains("接收记录"), "全图需包含节点标签");
}

#[test]
fn pie_labels_are_preserved() {
    let pie = render_inline(PIE, DiagramMode::Pie, 80).expect("pie renders with limu");
    let text = frame_text(&pie);
    for label in ["Dogs", "Cats", "Rats"] {
        assert!(text.contains(label), "{label} 丢失:\n{text}");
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
fn block_preserves_groups_and_edges() {
    let frame = render_inline(BLOCK, DiagramMode::Block, 80).expect("limu renders block");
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
}

#[test]
fn block_final_failure_is_a_short_syntax_reason() {
    let broken = "block-beta\n  A -->\n";
    let error = render_final(broken, DiagramMode::Block, 80)
        .expect_err("limu rejects the columns");
    assert_eq!(error.kind(), FailureKind::Syntax);
    assert!(!error.reason().contains('\n'));
    assert!(error.reason().chars().count() <= 161);
}

#[test]
fn frontmatter_is_stripped_before_render_and_overview() {
    let source = "---\ntitle: Orders\n---\nflowchart TD\n  A[\"下单\"] --> B[\"发货\"]\n";
    let output = render_final(source, DiagramMode::Flowchart, 80).expect("frontmatter");
    let text = frame_text(&output);
    assert!(text.contains("下单") && text.contains("发货"), "{text}");

    let source = format!("---\ntitle: Orders\n---\n{DENSE}");
    let inline = render_inline(&source, DiagramMode::Flowchart, 80).expect("inline renders");
    let full = render_full(&source, DiagramMode::Flowchart, 80).expect("full renders");
    assert!(full.lines().len() > inline.lines().len());
    let overview = overview::build(&source).expect("frontmatter 不影响概览构建");
    assert!(overview.prefers_overview());
    assert_eq!(inline.lines(), overview.lines(80, OVERVIEW_ROW_BUDGET));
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
