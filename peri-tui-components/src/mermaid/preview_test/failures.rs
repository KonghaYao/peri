//! 预览失败口径：limu 保留上一张好帧且静默，同一输入不重复排队。

use super::*;

#[test]
fn a_failed_preview_is_not_retried_until_the_input_changes() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let key = key("m1");
    let source = fence("graph TD\nA-->B\n", false);
    engine.observe(key.clone(), &source, 60, false, now);
    let job = engine.take_due(now).expect("first preview is due");
    assert!(
        !engine.complete(
            job,
            Err(RenderFailure::new("layout failed")),
            now + Duration::from_millis(1)
        ),
        "limu 预览失败不发布可见变化"
    );
    assert!(
        engine.view(&key).expect("state").notice.is_none(),
        "流式前缀失败必须静默，不能闪错误"
    );

    engine.observe(
        key.clone(),
        &source,
        60,
        false,
        now + Duration::from_millis(10),
    );
    assert_eq!(
        engine.pending_count(),
        0,
        "the same failed input must not requeue every frame"
    );

    let changed = fence("graph TD\nA-->B\nB-->C\n", false);
    engine.observe(key, &changed, 60, false, now + Duration::from_millis(20));
    assert_eq!(
        engine.pending_count(),
        1,
        "changed input clears the stale error and schedules again"
    );
}

/// 预览排版失败只记录原因，最后一张好帧必须留下。
#[test]
fn preview_failure_keeps_the_last_good_frame() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let good = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &good, 60, false, now);
    assert!(publish(&mut engine, now));

    let extended = fence("graph TD\nA-->B\nB-->C\n", false);
    let later = now + Duration::from_millis(100);
    engine.observe(key("m1"), &extended, 60, false, later);
    let job = engine
        .take_due(later)
        .expect("appended statement reschedules");
    assert_eq!(job.kind, JobKind::Preview);
    assert!(
        !engine.complete(
            job,
            Err(RenderFailure::new("layout failed")),
            now + Duration::from_millis(11)
        ),
        "limu 预览失败保留上一帧，不触发重绘"
    );

    let view = engine.peek(&key("m1"), &extended, 60);
    assert!(
        frame_text(&view).contains('A'),
        "a failed preview must keep the last good frame"
    );
    assert_eq!(view.notice, None, "流式前缀失败不能把错误展示给用户");
}

#[test]
fn limu_preview_failure_keeps_the_frame_and_the_tail_then_recovers() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let good = fence("flowchart TD\nA-->B\n", false);
    engine.observe(key("m1"), &good, 60, false, now);
    assert!(publish(&mut engine, now));
    let first = frame_text(&engine.view(&key("m1")).expect("state exists"));

    let extended = fence("flowchart TD\nA-->B\nB-->C\nC--", false);
    let later = now + Duration::from_millis(100);
    engine.observe(key("m1"), &extended, 60, false, later);
    let job = engine
        .take_due(later)
        .expect("a new trusted statement reschedules");
    assert!(
        !engine.complete(
            job,
            Err(RenderFailure::new("limu semantic")),
            now + Duration::from_millis(110)
        ),
        "limu 前缀失败不发布"
    );
    let kept = engine.view(&key("m1")).expect("state exists");
    assert_eq!(frame_text(&kept), first, "上一张成功帧必须保留");
    assert_eq!(
        frame_tail(&kept),
        Some("C--"),
        "未确认尾部继续前进，不因失败回退"
    );
    assert!(kept.notice.is_none(), "不能闪错误");

    let recovered = fence("flowchart TD\nA-->B\nB-->C\nC-->D\n", false);
    let next = now + Duration::from_millis(200);
    engine.observe(key("m1"), &recovered, 60, false, next);
    let job = engine.take_due(next).expect("new prefix is scheduled");
    let output = render_job(&job).expect("valid prefix renders");
    assert!(engine.complete(job, Ok(output), next + Duration::from_millis(1)));
    let text = frame_text(&engine.view(&key("m1")).expect("state exists"));
    assert!(text.contains('D'), "新前缀成功后帧应更新:\n{text}");
}
