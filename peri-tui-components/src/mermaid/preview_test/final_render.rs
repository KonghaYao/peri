//! 闭合终稿：与一次性渲染一致、验收失败只给短原因、序列帧箭头字形。

use super::*;

#[test]
fn closed_final_matches_a_one_shot_render() {
    let full = "graph TD\nA-->B\nB-->C\n";
    let mut engine = text_engine();
    let now = Instant::now();
    engine.observe(key("m1"), &fence(full, false), 60, false, now);
    assert!(publish(&mut engine, now));

    let closed = fence(full, true);
    engine.observe(
        key("m1"),
        &closed,
        60,
        false,
        now + Duration::from_millis(10),
    );
    let job = engine
        .take_due(now + Duration::from_millis(10))
        .expect("final job");
    let output = render_job(&job).expect("one-shot render");
    assert!(engine.complete(job, Ok(output), now + Duration::from_millis(11)));
    let view = engine.view(&key("m1")).expect("state exists");
    let expected = text_policy()
        .render_final(full, DiagramMode::Flowchart, 60)
        .expect("one-shot render")
        .lines()
        .join("\n");
    assert_eq!(frame_text(&view), expected);
}

#[test]
fn state_class_and_er_render_only_after_closure() {
    let mut engine = text_engine();
    let now = Instant::now();
    let open = fence("stateDiagram-v2\n[*] --> A\n", false);
    let view = engine.observe(key("m1"), &open, 60, false, now);
    assert!(matches!(view.content, PreviewContent::Source));
    assert_eq!(engine.wait_duration(now), None);

    let closed = fence("stateDiagram-v2\n[*] --> A\nA --> [*]\n", true);
    engine.observe(
        key("m1"),
        &closed,
        60,
        false,
        now + Duration::from_millis(1),
    );
    let job = engine
        .take_due(now + Duration::from_millis(1))
        .expect("closed state diagram is scheduled");
    let output = render_job(&job).expect("render succeeds");
    assert!(engine.complete(job, Ok(output), now + Duration::from_millis(2)));
    assert!(frame_text(&engine.view(&key("m1")).expect("state exists")).contains('A'));
}

#[test]
fn final_validation_failure_keeps_the_source_and_a_short_reason() {
    let mut engine = text_engine();
    let now = Instant::now();
    let broken = fence("graph TD\nA-->B\nthis is not valid\n", true);
    let initial = engine.observe(key("m1"), &broken, 60, false, now);
    assert!(matches!(initial.content, PreviewContent::Source));
    let job = engine
        .take_due(now)
        .expect("validation runs in the background job");
    let failure = render_job(&job).expect_err("unknown statements fail validation");
    assert!(engine.complete(job, Err(failure), now + Duration::from_millis(1)));
    let view = engine.view(&key("m1")).expect("state exists");
    assert!(matches!(view.content, PreviewContent::Source));
    match view.notice {
        Some(PreviewNotice::Failed(reason)) => {
            assert!(reason.contains("unrecognized"), "{reason}");
            assert!(!reason.contains('\n'));
        }
        other => panic!("unexpected notice: {other:?}"),
    }
}

#[test]
fn a_final_render_failure_keeps_the_full_source_visible() {
    let mut engine = text_engine();
    let now = Instant::now();
    let broken = fence("stateDiagram-v2\nbogus line\n", true);
    engine.observe(key("m1"), &broken, 60, false, now);
    let job = engine
        .take_due(now)
        .expect("closed state diagram is scheduled");
    let failure = render_job(&job).expect_err("the state parser rejects this line");
    assert!(engine.complete(job, Err(failure), now + Duration::from_millis(1)));
    let view = engine.view(&key("m1")).expect("state exists");
    assert!(matches!(view.content, PreviewContent::Source));
    assert!(matches!(view.notice, Some(PreviewNotice::Failed(_))));
}

/// 终稿失败保持清帧：既不能把预览帧冒充终稿，也不能继续展示旧图。
#[test]
fn final_failure_drops_the_preview_frame() {
    let mut engine = text_engine();
    let now = Instant::now();
    let open = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &open, 60, false, now);
    assert!(publish(&mut engine, now));

    let broken = fence("graph TD\nA-->B\nthis is not valid\n", true);
    engine.observe(
        key("m1"),
        &broken,
        60,
        false,
        now + Duration::from_millis(10),
    );
    let job = engine
        .take_due(now + Duration::from_millis(10))
        .expect("closed fence schedules a final");
    assert_eq!(job.kind, JobKind::Final);
    let failure = render_job(&job).expect_err("unknown statements fail validation");
    assert!(engine.complete(job, Err(failure), now + Duration::from_millis(11)));

    let view = engine.peek(&key("m1"), &broken, 60);
    assert!(
        matches!(view.content, PreviewContent::Source),
        "a failed final must clear the preview frame"
    );
    assert!(matches!(view.notice, Some(PreviewNotice::Failed(_))));
}

#[test]
fn unsupported_final_failure_keeps_the_capability_notice() {
    use crate::mermaid::frame::FailureKind;

    let notice = failure_notice(&RenderFailure::with_kind(
        FailureKind::Unsupported,
        "block diagrams are drawn by the limu backend only",
    ));
    assert!(
        matches!(notice, PreviewNotice::Unsupported(_)),
        "能力边界必须用 Unsupported，而不是渲染失败: {notice:?}"
    );

    let notice = failure_notice(&RenderFailure::new("parse error"));
    assert!(matches!(notice, PreviewNotice::Failed(_)));
}

#[test]
fn a_sequence_arrow_appears_before_the_fence_closes() {
    let mut engine = text_engine();
    let now = Instant::now();
    let open = fence("sequenceDiagram\n用户->>系统: 发送请求\n", false);
    engine.observe(key("m1"), &open, 60, false, now);
    let job = engine.take_due(now).expect("message frame is due");
    let output = render_job(&job).expect("render succeeds");
    assert!(engine.complete(job, Ok(output), now));
    let text = frame_text(&engine.view(&key("m1")).expect("state exists"));
    assert!(text.contains("用户"), "{text}");
    assert!(text.contains("系统"), "{text}");
    assert!(text.contains("发送请求"), "{text}");
    // 默认后端是 mermaid-text：同步消息箭头只有 `▸` 这一种字形。
    assert!(text.contains('▸'), "{text}");
    assert!(
        !text.contains('▶') && !text.contains('▾'),
        "不能混入 limu 或纵向箭头: {text}"
    );
}
