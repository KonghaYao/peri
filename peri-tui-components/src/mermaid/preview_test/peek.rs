//! 只读路径与会话边界：`peek` 不排队、复用旧帧；跨会话与消息级版本。

use super::*;

/// 消息区每帧先渲染后观察：追加 chunk 时 `peek` 必须复用上一张可信帧，
/// 而不是退回整段源码。
#[test]
fn peek_keeps_the_last_frame_when_source_is_appended() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let published = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &published, 60, false, now);
    assert!(publish(&mut engine, now));
    let before = frame_text(&engine.view(&key("m1")).expect("state exists"));

    let appended = fence("graph TD\nA-->B\nB--", false);
    let view = engine.peek(&key("m1"), &appended, 60);
    assert_eq!(
        frame_text(&view),
        before,
        "peek must reuse the current frame while the tail is still unconfirmed"
    );
    assert_eq!(
        frame_tail(&view),
        Some(""),
        "peek must not inline the unconfirmed tail"
    );
    assert_eq!(view.notice, None);
}

/// resize 后第一帧同样先渲染后观察：旧列宽的帧继续显示，横向裁剪交给视口。
#[test]
fn peek_keeps_the_last_frame_across_width_change() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let source = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &source, 60, false, now);
    assert!(publish(&mut engine, now));
    let before = frame_text(&engine.view(&key("m1")).expect("state exists"));

    let narrow = engine.peek(&key("m1"), &source, 40);
    assert_eq!(
        frame_text(&narrow),
        before,
        "a width change must reuse the previous frame until the new one arrives"
    );
    assert_eq!(frame_tail(&narrow), Some(""));
}

/// 围栏已闭合但终稿任务尚未完成：不能回到源码，继续显示上一张预览帧。
#[test]
fn closed_final_in_flight_peek_keeps_the_preview_frame() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let open = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &open, 60, false, now);
    assert!(publish(&mut engine, now));

    let closed = fence("graph TD\nA-->B\nB-->C\n", true);
    let before_final = engine.peek(&key("m1"), &closed, 60);
    let text = frame_text(&before_final);
    assert!(
        text.contains('A') && text.contains('B'),
        "preview frame must survive until the final frame publishes: {text}"
    );
    assert_eq!(frame_tail(&before_final), Some(""));

    let later = now + Duration::from_millis(10);
    engine.observe(key("m1"), &closed, 60, false, later);
    let job = engine
        .take_due(later)
        .expect("closed fence schedules a final");
    assert_eq!(job.kind, JobKind::Final);
    let during = engine.peek(&key("m1"), &closed, 60);
    assert!(
        frame_text(&during).contains('A'),
        "peek while the final job runs must keep a frame"
    );
}

/// 切换会话会释放上一会话的实例状态，`peek` 不得再借旧帧。
#[test]
fn peek_after_session_switch_returns_no_frame() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let source = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &source, 60, false, now);
    assert!(publish(&mut engine, now));

    let mut other = key("m2");
    other.message.session_id = "other-session".to_string();
    engine.observe(other, &source, 60, true, now);
    assert!(
        matches!(
            engine.peek(&key("m1"), &source, 60).content,
            PreviewContent::Source
        ),
        "a released session must not serve its old frame"
    );
}

#[test]
fn switching_sessions_discards_in_flight_results() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let old = fence("graph TD\nA-->B\n", true);
    engine.observe(key("m1"), &old, 60, true, now);
    let job = engine.take_due(now).expect("job is due");

    let mut other = key("m2");
    other.message.session_id = "other-session".to_string();
    engine.observe(other, &old, 60, true, now);
    let result = render_job(&job);
    assert!(!engine.complete(job, result, now));
    assert_eq!(engine.layouts(), 0);
}

#[test]
fn layout_publication_bumps_only_the_owning_message_revision() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let first = fence("graph TD\nA-->B\n", true);
    let second = fence("graph TD\nC-->D\n", true);
    engine.observe(key("m1"), &first, 60, true, now);
    engine.observe(key("m2"), &second, 60, true, now);
    let identity = |name: &str| MermaidMessageIdentity {
        session_id: "session".to_string(),
        message: MermaidMessageRef::Persistent(name.to_string()),
    };
    let first_before = engine.message_revision(&identity("m1"));
    let second_before = engine.message_revision(&identity("m2"));
    let job = engine.take_due(now).expect("first job is due");
    let completed = job.key.message.message.clone();
    let result = render_job(&job);
    assert!(engine.complete(job, result, now));
    let (own, other) = if completed == MermaidMessageRef::Persistent("m1".to_string()) {
        ("m1", "m2")
    } else {
        ("m2", "m1")
    };
    let own_before = if own == "m1" {
        first_before
    } else {
        second_before
    };
    let other_before = if other == "m1" {
        first_before
    } else {
        second_before
    };
    assert!(engine.message_revision(&identity(own)) > own_before);
    assert_eq!(engine.message_revision(&identity(other)), other_before);
}
