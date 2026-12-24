//! 调度、节流与版本校验：首帧立即、后续 80ms 合流、宽度变化绕过等待、旧结果丢弃。

use super::*;

#[test]
fn first_drawable_prefix_is_scheduled_immediately() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let header = fence("graph TD\n", false);
    let first = engine.observe(key("m1"), &header, 60, false, now);
    assert!(matches!(first.content, PreviewContent::Source));
    assert_eq!(engine.wait_duration(now), None);

    let drawable = fence("graph TD\nA-->B\n", false);
    let second = engine.observe(key("m1"), &drawable, 60, false, now);
    assert!(matches!(second.content, PreviewContent::Source));
    assert_eq!(engine.wait_duration(now), Some(Duration::ZERO));

    let job = engine.take_due(now).expect("first frame is due now");
    assert_eq!(job.kind, JobKind::Preview);
    assert_eq!(job.source.as_str(), "graph TD\nA-->B\n");
    let output = render_job(&job).expect("render succeeds");
    assert!(engine.complete(job, Ok(output), now));
    let view = engine.view(&key("m1")).expect("state exists");
    let text = frame_text(&view);
    assert!(text.contains('A') && text.contains('B'), "{text}");
    assert!(
        text.contains('▼') || text.contains('▶'),
        "arrow must be visible before the fence closes: {text}"
    );
    assert_eq!(frame_tail(&view), Some(""));
}

#[test]
fn later_prefixes_wait_80ms_and_publish_the_latest_source() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let first = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &first, 60, false, now);
    assert!(publish(&mut engine, now));

    let second = fence("graph TD\nA-->B\nB-->C\n", false);
    engine.observe(
        key("m1"),
        &second,
        60,
        false,
        now + Duration::from_millis(10),
    );
    assert_eq!(
        engine.wait_duration(now + Duration::from_millis(10)),
        Some(Duration::from_millis(70))
    );

    let third = fence("graph TD\nA-->B\nB-->C\nC-->D\n", false);
    engine.observe(
        key("m1"),
        &third,
        60,
        false,
        now + Duration::from_millis(20),
    );
    assert_eq!(
        engine.wait_duration(now + Duration::from_millis(20)),
        Some(Duration::from_millis(60))
    );
    assert!(engine.take_due(now + Duration::from_millis(79)).is_none());

    let job = engine
        .take_due(now + Duration::from_millis(80))
        .expect("coalesced frame is due at 80ms");
    assert!(job.source.as_str().contains("C-->D"), "{}", job.source);
}

#[test]
fn closure_bypasses_coalescing_and_renders_the_full_source() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let first = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &first, 60, false, now);
    assert!(publish(&mut engine, now));

    let closed = fence("graph TD\nA-->B\nB-->C\n", true);
    engine.observe(
        key("m1"),
        &closed,
        60,
        false,
        now + Duration::from_millis(10),
    );
    assert_eq!(
        engine.wait_duration(now + Duration::from_millis(10)),
        Some(Duration::ZERO)
    );
    let job = engine
        .take_due(now + Duration::from_millis(10))
        .expect("final frame is due immediately");
    assert_eq!(job.kind, JobKind::Final);
    assert_eq!(job.source.as_str(), "graph TD\nA-->B\nB-->C\n");
    let output = render_job(&job).expect("render succeeds");
    assert!(engine.complete(job, Ok(output), now + Duration::from_millis(11)));
    let view = engine.view(&key("m1")).expect("state exists");
    assert_eq!(frame_tail(&view), Some(""));
    assert!(frame_text(&view).contains('C'));
}

#[test]
fn a_running_result_cannot_publish_after_a_newer_prefix() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let first = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &first, 60, false, now);
    assert!(publish(&mut engine, now));

    let second = fence("graph TD\nA-->B\nB-->C\n", false);
    engine.observe(
        key("m1"),
        &second,
        60,
        false,
        now + Duration::from_millis(10),
    );
    let stale = engine
        .take_due(now + Duration::from_millis(80))
        .expect("second frame is due");
    let stale_output = render_job(&stale).expect("render succeeds");

    let third = fence("graph TD\nA-->B\nB-->C\nC-->D\n", false);
    engine.observe(
        key("m1"),
        &third,
        60,
        false,
        now + Duration::from_millis(81),
    );
    assert!(!engine.complete(stale, Ok(stale_output), now + Duration::from_millis(82)));
    assert_eq!(
        frame_tail(&engine.view(&key("m1")).expect("state exists")),
        Some("")
    );

    let fresh = engine
        .take_due(now + Duration::from_millis(90))
        .expect("newer frame is due");
    let fresh_output = render_job(&fresh).expect("render succeeds");
    assert!(engine.complete(fresh, Ok(fresh_output), now + Duration::from_millis(90)));
    assert!(frame_text(&engine.view(&key("m1")).expect("state exists")).contains('D'));
}

#[test]
fn a_result_for_a_stale_width_is_discarded() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let first = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &first, 60, false, now);
    assert!(publish(&mut engine, now));

    let second = fence("graph TD\nA-->B\nB-->C\n", false);
    engine.observe(
        key("m1"),
        &second,
        40,
        false,
        now + Duration::from_millis(10),
    );
    assert_eq!(
        engine.wait_duration(now + Duration::from_millis(10)),
        Some(Duration::ZERO),
        "width changes bypass the 80ms coalescing window"
    );
    let narrow = engine
        .take_due(now + Duration::from_millis(10))
        .expect("width change is scheduled immediately");
    assert_eq!(narrow.width, 40);
    let narrow_output = render_job(&narrow).expect("render");

    engine.observe(
        key("m1"),
        &second,
        80,
        false,
        now + Duration::from_millis(11),
    );
    assert!(!engine.complete(narrow, Ok(narrow_output), now + Duration::from_millis(12)));
    let wide = engine
        .take_due(now + Duration::from_millis(12))
        .expect("new width is scheduled");
    assert_eq!(wide.width, 80);
}

#[test]
fn pending_jobs_are_replaced_per_instance() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let first = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &first, 60, false, now);
    assert!(publish(&mut engine, now));

    engine.observe(
        key("m1"),
        &fence("graph TD\nA-->B\nB-->C\n", false),
        60,
        false,
        now + Duration::from_millis(10),
    );
    engine.observe(
        key("m1"),
        &fence("graph TD\nA-->B\nB-->C\nC-->D\n", false),
        60,
        false,
        now + Duration::from_millis(20),
    );
    assert_eq!(engine.pending_count(), 1);
    let job = engine
        .take_due(now + Duration::from_millis(80))
        .expect("latest job is due");
    assert!(job.source.as_str().contains("C-->D"));
}

#[test]
fn instances_with_the_same_open_offset_stay_independent() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let left = key("left");
    let right = key("right");
    engine.observe(
        left.clone(),
        &fence("graph TD\nA-->B\n", false),
        60,
        false,
        now,
    );
    engine.observe(
        right.clone(),
        &fence("graph TD\nX-->Y\n", false),
        60,
        false,
        now,
    );
    assert_eq!(engine.pending_count(), 2);

    for _ in 0..2 {
        let job = engine.take_due(now).expect("each instance has its own job");
        let output = render_job(&job).expect("render");
        assert!(engine.complete(job, Ok(output), now));
    }
    let left_text = frame_text(&engine.view(&left).expect("left state"));
    let right_text = frame_text(&engine.view(&right).expect("right state"));
    assert!(left_text.contains('A'), "{left_text}");
    assert!(right_text.contains('X'), "{right_text}");
}

#[test]
fn a_new_statement_never_flashes_back_to_an_empty_frame() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let first = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &first, 60, false, now);
    assert!(publish(&mut engine, now));

    for (index, source) in [
        "graph TD\nA-->B\nB-->C\n",
        "graph TD\nA-->B\nB-->C\nC-->D\n",
        "graph TD\nA-->B\nB-->C\nC-->D\nD--",
    ]
    .into_iter()
    .enumerate()
    {
        let view = engine.observe(
            key("m1"),
            &fence(source, false),
            60,
            false,
            now + Duration::from_millis(10 * (index as u64 + 1)),
        );
        let text = frame_text(&view);
        assert!(
            !text.trim().is_empty(),
            "frame flashed empty for {source:?}"
        );
        assert!(
            view.notice.is_none(),
            "unexpected notice for {source:?}: {:?}",
            view.notice
        );
    }
}

#[test]
fn a_retracted_preview_is_rescheduled_when_the_fence_returns() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let key = key("m1");
    let source = fence("graph TD\nA-->B\n", false);
    engine.observe(key.clone(), &source, 60, false, now);
    assert_eq!(engine.pending_count(), 1);

    let known = std::collections::HashSet::from([key.clone()]);
    engine.retract_unseen(&std::collections::HashSet::new(), &known);
    assert_eq!(engine.pending_count(), 0);

    // 源码与列宽都没变，仍必须补排，否则预览永远停在源码。
    engine.observe(key, &source, 60, false, now + Duration::from_millis(10));
    assert_eq!(engine.pending_count(), 1);
    let job = engine
        .take_due(now + Duration::from_millis(10))
        .expect("the recovered preview is due");
    assert_eq!(job.kind, JobKind::Preview);
    assert_eq!(job.source.as_str(), "graph TD\nA-->B\n");
}

#[test]
fn a_queue_rejected_preview_is_retried_after_capacity_frees() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    for index in 0..super::MAX_PENDING_JOBS {
        engine.observe(
            key(&format!("m{index}")),
            &fence(&format!("graph TD\nA{index}-->B{index}\n"), false),
            60,
            false,
            now,
        );
    }
    assert_eq!(engine.pending_count(), super::MAX_PENDING_JOBS);

    let target = key("target");
    let source = fence("graph TD\nX-->Y\n", false);
    engine.observe(target.clone(), &source, 60, false, now);
    assert_eq!(
        engine.pending_count(),
        super::MAX_PENDING_JOBS,
        "队列满时不得挤掉已有任务"
    );

    engine
        .take_due(now)
        .expect("one queued diagram starts and frees a slot");
    assert_eq!(engine.pending_count(), super::MAX_PENDING_JOBS - 1);
    engine.observe(target, &source, 60, false, now + Duration::from_millis(1));
    assert_eq!(
        engine.pending_count(),
        super::MAX_PENDING_JOBS,
        "容量释放后目标图必须重新入队"
    );

    let mut sources = Vec::new();
    while let Some(job) = engine.take_due(now + Duration::from_millis(2)) {
        sources.push(job.source.to_string());
    }
    assert!(
        sources.iter().any(|source| source == "graph TD\nX-->Y\n"),
        "target preview is missing from the queue: {sources:?}"
    );
}

#[test]
fn unknown_statement_keeps_the_last_frame_and_the_source_tail() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let first = fence("graph TD\nA-->B\n", false);
    engine.observe(key("m1"), &first, 60, false, now);
    assert!(publish(&mut engine, now));
    let revision = engine.revision();

    let broken = fence("graph TD\nA-->B\nthis is not valid\n", false);
    let view = engine.observe(
        key("m1"),
        &broken,
        60,
        false,
        now + Duration::from_millis(10),
    );
    assert_eq!(
        frame_tail(&view).expect("the last frame stays visible"),
        "this is not valid\n"
    );
    assert_eq!(view.notice, Some(PreviewNotice::UnknownStatement));
    assert_eq!(engine.revision(), revision);
    assert_eq!(engine.wait_duration(now + Duration::from_millis(10)), None);
}

#[test]
fn open_scope_reports_its_label_and_confirmed_count() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let source = "graph TD\nA-->B\nsubgraph S[Group]\nC-->D\n";
    let view = engine.observe(key("m1"), &fence(source, false), 60, false, now);
    assert_eq!(
        view.notice,
        Some(PreviewNotice::OpenScope {
            label: "Group".to_string(),
            statements: 1
        })
    );
}

#[test]
fn frozen_unclosed_keeps_the_frame_and_marks_it_unclosed() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let open = fence("graph TD\nA-->B\nC--", false);
    engine.observe(key("m1"), &open, 60, true, now);
    assert!(publish(&mut engine, now));
    let view = engine.view(&key("m1")).expect("state exists");
    assert_eq!(view.notice, Some(PreviewNotice::Unclosed));
    assert_eq!(frame_tail(&view), Some("C--"));
}
