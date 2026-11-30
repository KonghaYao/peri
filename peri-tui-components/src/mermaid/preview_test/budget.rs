//! 几何缓存与预算：相同几何只计价一次、淘汰时收回实例帧、超预算保留源码。

use super::*;

#[test]
fn oversized_sources_keep_the_source_without_queueing() {
    let mut engine = text_engine();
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
    let mut engine = text_engine();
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
    let mut engine = text_engine();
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
        assert!(engine.complete(
            job,
            Ok(RenderOutput::from_lines(bulky(), RenderEngine::MermaidText)),
            now
        ));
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
    let mut engine = text_engine();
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

/// 预算口径：只有进入共享几何缓存、可被 `evict_geometry_to` 释放的帧才计入
/// transcript 的 `mermaid_bytes`；limu 预览帧不进缓存，按 0 计。
#[test]
fn only_cacheable_frames_count_against_the_render_budget() {
    let now = Instant::now();
    let mut text = text_engine();
    text.observe(
        key("m1"),
        &fence("graph TD\nA-->B\n", false),
        60,
        false,
        now,
    );
    assert!(publish(&mut text, now));
    match text.view(&key("m1")).expect("state").content {
        PreviewContent::Frame { layout_bytes, .. } => {
            assert!(
                layout_bytes > 0,
                "mermaid-text 预览帧在共享几何里，可被淘汰释放"
            );
        }
        PreviewContent::Source => panic!("expected a text preview frame"),
    }
    assert!(text.retained_geometry_bytes() > 0);

    let mut limu = limu_engine();
    limu.observe(
        key("m1"),
        &fence("flowchart LR\nA-->B\n", false),
        60,
        false,
        now,
    );
    assert!(publish(&mut limu, now));
    match limu.view(&key("m1")).expect("state").content {
        PreviewContent::Frame { layout_bytes, .. } => {
            assert_eq!(layout_bytes, 0, "不可回收的帧不计入驱动力度");
        }
        PreviewContent::Source => panic!("expected a limu preview frame"),
    }
    assert_eq!(
        limu.retained_geometry_bytes(),
        0,
        "limu 预览帧不占共享几何，预算账面与实际可回收内存一致"
    );
    // 即便把几何预算压到 0，实例帧也不会被误清（它本来就不在缓存里）。
    limu.evict_geometry_to(0);
    assert!(matches!(
        limu.view(&key("m1")).expect("state").content,
        PreviewContent::Frame { .. }
    ));
}
