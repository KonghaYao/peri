//! 几何缓存与预算：相同几何只计价一次、淘汰时收回实例帧、超预算保留源码。

use super::*;

#[test]
fn oversized_sources_keep_the_source_without_queueing() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let mut source = String::from("graph TD\n");
    source.push_str(&"A-->B\n".repeat(super::MAX_LAYOUT_SOURCE_BYTES / 6 + 8));
    let large = fence(&source, true);
    let view = engine.observe(key("m1"), &large, 60, true, now);
    assert_eq!(engine.wait_duration(now), None);
    assert!(matches!(view.notice, Some(PreviewNotice::TooLarge { .. })));
    assert!(matches!(view.content, PreviewContent::Source));
}

#[test]
fn evicting_geometry_drops_the_instance_frame_too() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let closed = fence("graph TD\nA-->B\n", true);
    engine.observe(key("m1"), &closed, 60, true, now);
    let job = engine.take_due(now).expect("job is due");
    let result = render_job(&job);
    assert!(engine.complete(job, result, now));
    assert!(matches!(
        engine.peek(&key("m1"), &closed, 60).content,
        PreviewContent::Frame { .. }
    ));
    engine.evict_geometry_to(0);
    assert!(matches!(
        engine.peek(&key("m1"), &closed, 60).content,
        PreviewContent::Source
    ));
}

/// 插入触发的自动淘汰同样要收回实例帧，否则旧行分配继续留在状态里。
#[test]
fn budget_overflow_eviction_drops_the_instance_frames_it_removed() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let bulky = || {
        Arc::new(vec![
            "x".repeat(512 * 1024),
            "x".repeat(512 * 1024),
            "x".repeat(512 * 1024),
        ])
    };
    let mut diagrams = Vec::new();
    for index in 0..5 {
        let fence_key = key(&format!("m{index}"));
        let closed = fence(&format!("graph TD\nA{index}-->B\n"), true);
        engine.observe(fence_key.clone(), &closed, 60, true, now);
        let job = engine.take_due(now).expect("job is due");
        assert!(engine.complete(job, Ok(RenderOutput::from_lines(bulky())), now));
        if index == 0 {
            assert!(matches!(
                engine.peek(&fence_key, &closed, 60).content,
                PreviewContent::Frame { .. }
            ));
        }
        diagrams.push((fence_key, closed));
    }
    let (first_key, first_fence) = &diagrams[0];
    assert!(
        matches!(
            engine.peek(first_key, first_fence, 60).content,
            PreviewContent::Source
        ),
        "the oldest frame must not keep evicted geometry alive"
    );
    assert!(
        engine.retained_geometry_bytes() <= GEOMETRY_BUDGET,
        "retained geometry stays within the budget"
    );
    let (last_key, last_fence) = diagrams.last().expect("diagrams recorded");
    assert!(matches!(
        engine.peek(last_key, last_fence, 60).content,
        PreviewContent::Frame { .. }
    ));
    assert_eq!(engine.layouts(), 5);
}

#[test]
fn identical_sources_share_one_layout_and_one_geometry_entry() {
    let mut engine = PreviewEngine::new();
    let now = Instant::now();
    let shared = fence("graph TD\nA-->B\n", true);
    engine.observe(key("m1"), &shared, 60, true, now);
    let first = engine.take_due(now).expect("first diagram is due");
    let output = render_job(&first).expect("render succeeds");
    assert!(engine.complete(first, Ok(output), now));
    assert_eq!(engine.layouts(), 1);
    let retained_after_first = engine.retained_geometry_bytes();

    let mut second_key = key("m2");
    second_key.message.message = MermaidMessageRef::Persistent("m2".to_string());
    engine.observe(second_key, &shared, 60, true, now);
    let second = engine.take_due(now).expect("second diagram is due");
    let cached = engine
        .cached_output(&second)
        .expect("identical source hits geometry");
    assert!(engine.complete(second, Ok(cached), now));
    assert_eq!(engine.layouts(), 1, "shared geometry is counted once");
    assert_eq!(
        engine.retained_geometry_bytes(),
        retained_after_first,
        "reusing shared geometry must not retain a second copy"
    );
}

/// 流式前缀使用独立内存，只有闭合后的终稿计入 transcript 的可回收几何。
#[test]
fn closing_the_fence_moves_rendering_to_the_shared_geometry_budget() {
    let now = Instant::now();
    let mut engine = PreviewEngine::new();
    let source = "flowchart LR\nA-->B\n";
    engine.observe(key("m1"), &fence(source, false), 60, false, now);
    assert!(publish(&mut engine, now));
    assert!(matches!(
        engine.view(&key("m1")).expect("preview").content,
        PreviewContent::Frame {
            layout_bytes: 0,
            ..
        }
    ));
    assert!(engine.uncached_frame_bytes() > 0);
    assert_eq!(engine.retained_geometry_bytes(), 0);
    engine.evict_geometry_to(0);
    assert!(matches!(
        engine.view(&key("m1")).expect("preview").content,
        PreviewContent::Frame { .. }
    ));

    let later = now + Duration::from_millis(10);
    engine.observe(key("m1"), &fence(source, true), 60, false, later);
    let job = engine
        .take_due(later)
        .expect("closed fence schedules a final");
    assert_eq!(job.kind, JobKind::Final);
    assert!(engine.cached_output(&job).is_none());
    let output = render_job(&job).expect("final renders");
    assert!(engine.complete(job, Ok(output), later));
    assert!(matches!(
        engine.view(&key("m1")).expect("final").content,
        PreviewContent::Frame { layout_bytes, .. } if layout_bytes > 0
    ));
    assert!(engine.retained_geometry_bytes() > 0);
}
