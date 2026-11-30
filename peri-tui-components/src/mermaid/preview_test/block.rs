//! block 图型：仅在 limu 策略下闭合后绘制，默认策略按未知图型只展示源码。

use super::*;

#[test]
fn block_is_scheduled_only_after_closure_and_draws_the_grid() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let open = fence("block-beta\n A B\n", false);
    let view = engine.observe(key("m1"), &open, 60, false, now);
    assert!(matches!(view.content, PreviewContent::Source));
    assert_eq!(engine.wait_duration(now), None);
    assert!(
        !matches!(view.notice, Some(PreviewNotice::Unsupported(_))),
        "未闭合的 block 不应提前报不支持"
    );

    let closed = fence("block-beta\n A B\n", true);
    engine.observe(
        key("m1"),
        &closed,
        60,
        false,
        now + Duration::from_millis(1),
    );
    let job = engine
        .take_due(now + Duration::from_millis(1))
        .expect("closed block is scheduled");
    assert_eq!(job.kind, JobKind::Final);
    let output = render_job(&job).expect("limu renders block");
    assert!(engine.complete(job, Ok(output), now + Duration::from_millis(2)));
    let view = engine.view(&key("m1")).expect("state exists");
    let text = frame_text(&view);
    assert!(text.contains('A') && text.contains('B'), "{text}");
    assert!(text.contains('╭') && text.contains('╰'), "{text}");
    assert_eq!(view.notice, None);
}

#[test]
fn unclosed_block_stays_source_and_frozen_reports_unclosed() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let open = fence("block\n  A B\n", false);
    let view = engine.observe(key("m1"), &open, 60, true, now);
    assert!(matches!(view.content, PreviewContent::Source));
    assert_eq!(view.notice, Some(PreviewNotice::Unclosed));
    assert_eq!(engine.wait_duration(now), None, "block 不流式排队");
    assert_eq!(engine.pending_count(), 0);
}

#[test]
fn closed_block_draws_the_nested_grid() {
    const BLOCK: &str = include_str!("../testdata/block_nested_anonymous.mmd");
    let mut engine = limu_engine();
    let now = Instant::now();
    let closed = fence(BLOCK, true);
    engine.observe(key("m1"), &closed, 80, false, now);
    let job = engine
        .take_due(now)
        .expect("closed block schedules a final");
    assert_eq!(job.kind, JobKind::Final);
    let output = render_job(&job).expect("limu renders nested block");
    assert!(engine.complete(job, Ok(output), now));
    let view = engine.view(&key("m1")).expect("state exists");
    let text = frame_text(&view);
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
    for glyph in ['▶', '◀', '▼'] {
        assert!(text.contains(glyph), "缺少边 {glyph}:\n{text}");
    }
    assert_eq!(view.notice, None);
}

#[test]
fn block_final_failure_shows_the_source_and_a_short_reason() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let broken = fence("block-beta\n  A -->\n", true);
    engine.observe(key("m1"), &broken, 60, false, now);
    let job = engine.take_due(now).expect("closed block schedules");
    let failure = render_job(&job).expect_err("limu rejects the dangling edge");
    assert!(engine.complete(job, Err(failure), now + Duration::from_millis(1)));
    let view = engine.view(&key("m1")).expect("state exists");
    assert!(matches!(view.content, PreviewContent::Source));
    match view.notice {
        Some(PreviewNotice::Failed(reason)) => {
            assert!(!reason.contains('\n'));
            assert!(reason.chars().count() <= 161);
        }
        other => panic!("unexpected notice: {other:?}"),
    }
}

#[test]
fn limu_final_is_layouted_once_per_source_and_width() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let shared = fence("block-beta\n  A B\n  A --> B\n", true);
    engine.observe(key("m1"), &shared, 60, true, now);
    let first = engine.take_due(now).expect("first block is due");
    let output = render_job(&first).expect("limu renders block");
    assert!(engine.complete(first, Ok(output), now));
    assert_eq!(engine.layouts(), 1);

    let mut second_key = key("m2");
    second_key.message.message = MermaidMessageRef::Persistent("m2".to_string());
    engine.observe(second_key, &shared, 60, true, now);
    let second = engine.take_due(now).expect("second block is due");
    let cached = engine
        .cached_output(&second)
        .expect("identical limu final hits geometry");
    assert!(engine.complete(second, Ok(cached), now));
    assert_eq!(engine.layouts(), 1, "limu 终稿共享同一份几何");
}

#[test]
fn first_batch_frames_are_non_empty_at_all_viewport_widths() {
    const BLOCK: &str = include_str!("../testdata/block_nested_anonymous.mmd");
    const FLOW: &str = include_str!("../testdata/flowchart.mmd");
    const SEQ: &str = include_str!("../testdata/sequence.mmd");
    for width in [24, 32, 40, 80, 120] {
        for (name, source, mode) in [
            ("flowchart", FLOW, DiagramMode::Flowchart),
            ("sequence", SEQ, DiagramMode::Sequence),
            ("block", BLOCK, DiagramMode::Block),
        ] {
            let output = limu_policy()
                .render_inline(source, mode, width)
                .unwrap_or_else(|error| panic!("{name} @ {width}: {error}"));
            assert!(!output.lines().is_empty(), "{name} @ {width} 列产生空帧");
        }
    }
    let narrow = limu_policy()
        .render_inline(BLOCK, DiagramMode::Block, 32)
        .expect("block @ 32");
    let narrow_width = frame_width(&narrow);
    assert!(
        narrow_width > 32,
        "32 列放不下 block 网格，应交给横向滚动: {narrow_width}"
    );
    let mid = limu_policy()
        .render_inline(BLOCK, DiagramMode::Block, 40)
        .expect("block @ 40");
    assert!(frame_width(&mid) > 40, "40 列仍应触发横向滚动");
}

/// 默认策略（全 mermaid-text）下 block 与 main 一致：只展示源码，不排队、不报新错误。
#[test]
fn default_policy_keeps_block_as_source_without_a_capability_error() {
    let now = Instant::now();
    let mut engine = text_engine();
    let closed = fence("block-beta\n  A --> B\n", true);
    let view = engine.observe(key("m1"), &closed, 60, false, now);
    assert!(matches!(view.content, PreviewContent::Source));
    assert_eq!(
        view.notice,
        Some(PreviewNotice::Unsupported(
            "diagram type is not drawn inline".to_string()
        )),
        "提示与 main 一致，不能出现 limu 专属的能力错误"
    );
    assert_eq!(engine.wait_duration(now), None);
    assert_eq!(engine.pending_count(), 0);

    let open = fence("block-beta\n  A --> B\n", false);
    let view = engine.observe(key("m1"), &open, 60, true, now);
    assert_eq!(view.notice, Some(PreviewNotice::Unclosed));
    assert_eq!(engine.pending_count(), 0);
}

fn frame_width(output: &RenderOutput) -> usize {
    crate::h_viewport::content_width(output.lines())
}
