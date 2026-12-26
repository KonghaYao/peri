//! 预览与终稿按围栏状态分派，未知图型只显示源码。

use super::*;

#[test]
fn a_preview_finishing_after_closure_cannot_supersede_the_final() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let source = "flowchart LR\nA[\"请求入口\"] --> B[\"鉴权服务\"]\n";
    engine.observe(key("m1"), &fence(source, false), 40, false, now);
    let preview = engine.take_due(now).expect("preview is due");
    assert_eq!(preview.kind, JobKind::Preview);
    assert_eq!(preview.mode, DiagramMode::Flowchart);
    let output = render_job(&preview).expect("flowchart preview renders");

    let later = now + Duration::from_millis(1);
    engine.observe(key("m1"), &fence(source, true), 40, false, later);
    assert!(!engine.complete(preview, Ok(output), later));
    let final_job = engine.take_due(later).expect("final is due");
    assert_eq!(final_job.kind, JobKind::Final);
    let output = render_job(&final_job).expect("closed flowchart renders");
    assert!(engine.complete(final_job, Ok(output), later));
    let text = frame_text(&engine.view(&key("m1")).expect("final frame"));
    assert!(
        text.contains("请求入口") && text.contains("鉴权服务"),
        "{text}"
    );
}

#[test]
fn a_pie_chart_routes_to_limu_only_after_closure() {
    const PIE: &str = include_str!("../testdata/pie.mmd");
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let open = engine.observe(key("pie"), &fence(PIE, false), 80, false, now);
    assert!(matches!(open.content, PreviewContent::Source));
    assert_eq!(engine.pending_count(), 0);

    engine.observe(key("pie"), &fence(PIE, true), 80, false, now);
    let job = engine.take_due(now).expect("closed pie schedules a final");
    assert_eq!(job.kind, JobKind::Final);
    assert_eq!(job.mode, DiagramMode::Pie);
    let output = render_job(&job).expect("pie renders with limu");
    assert!(engine.complete(job, Ok(output), now));
    let text = frame_text(&engine.view(&key("pie")).expect("pie frame"));
    assert!(text.contains("Dogs"), "{text}");
}

#[test]
fn unknown_diagrams_remain_source_only_without_a_render_job() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let source = "unknownDiagram\nA --> B\n";
    let open = engine.observe(key("m1"), &fence(source, false), 60, true, now);
    assert!(matches!(open.content, PreviewContent::Source));
    assert_eq!(open.notice, Some(PreviewNotice::Unclosed));
    assert_eq!(engine.pending_count(), 0);

    let closed = engine.observe(key("m1"), &fence(source, true), 60, false, now);
    assert!(matches!(closed.content, PreviewContent::Source));
    assert!(matches!(closed.notice, Some(PreviewNotice::Unsupported(_))));
    assert_eq!(engine.wait_duration(now), None);
    assert_eq!(engine.pending_count(), 0);
}

#[test]
fn uppercase_flowchart_still_renders_and_unknown_modes_report_unsupported() {
    use crate::mermaid::frame::FailureKind;

    let source = "FLOWCHART LR\nA-->B\n";
    let mode = engine::detect_mode(source, true);
    assert_eq!(mode, DiagramMode::Flowchart);
    let output = engine::render_inline(source, mode, 80).expect("uppercase header renders");
    let text = output.lines().join("\n");
    assert!(text.contains('A') && text.contains('B'), "{text}");

    let error = engine::render_inline(source, DiagramMode::SourceOnly, 80)
        .expect_err("source-only mode must not be rendered");
    assert_eq!(error.kind(), FailureKind::Unsupported);
}
