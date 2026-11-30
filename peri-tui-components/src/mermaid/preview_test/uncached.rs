//! 不可缓存预览帧预算：单帧 512 KiB 丢弃、合计 4 MiB 独立池、LRU 淘汰与重排。

use super::*;
use crate::mermaid::layout::{MAX_UNCACHED_FRAME_BYTES, UNCACHED_FRAME_BUDGET};

const SOURCE: &str = "flowchart LR\nA[\"一\"] --> B[\"二\"]\n";

fn bulky(bytes: usize) -> RenderOutput {
    // 单行接近目标字节；geometry_bytes 还会计入 Vec/String 的固定开销。
    RenderOutput::from_lines(
        Arc::new(vec!["x".repeat(bytes.saturating_sub(64))]),
        RenderEngine::Limu,
    )
}

#[test]
fn an_oversized_preview_frame_is_dropped_and_the_last_frame_is_kept() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let first = fence("flowchart LR\nA[\"一\"] --> B[\"二\"]\n", false);
    engine.observe(key("m1"), &first, 40, false, now);
    let job = engine.take_due(now).expect("first preview is due");
    let output = render_job(&job).expect("first frame renders");
    assert!(engine.complete(job, Ok(output), now));
    let before = match engine.view(&key("m1")).expect("state").content {
        PreviewContent::Frame { lines, .. } => lines,
        PreviewContent::Source => panic!("expected the first frame"),
    };

    let later = now + Duration::from_millis(100);
    let grown = fence(
        "flowchart LR\nA[\"一\"] --> B[\"二\"]\nB --> C[\"三\"]\n",
        false,
    );
    engine.observe(key("m1"), &grown, 40, false, later);
    let job = engine.take_due(later).expect("grown preview is due");
    assert!(
        !engine.complete(job, Ok(bulky(MAX_UNCACHED_FRAME_BYTES + 4096)), later),
        "超过单帧上限的预览帧必须丢弃"
    );
    match engine.view(&key("m1")).expect("state").content {
        PreviewContent::Frame { lines, .. } => {
            assert_eq!(lines, before, "丢弃新帧后仍展示上一张成功帧");
        }
        PreviewContent::Source => panic!("上一张成功帧不得被清掉"),
    }
    assert!(
        engine.uncached_frame_bytes() <= MAX_UNCACHED_FRAME_BYTES,
        "被丢弃的帧不得留在池里"
    );
    // 同一输入不再重复排队。
    let again = now + Duration::from_millis(200);
    engine.observe(key("m1"), &grown, 40, false, again);
    assert_eq!(engine.wait_duration(again), None);
}

#[test]
fn the_uncached_pool_evicts_the_oldest_frames_to_the_budget() {
    let mut engine = limu_engine();
    let source = fence(SOURCE, false);
    let size = 64 * 1024;
    let states = (UNCACHED_FRAME_BUDGET / size) + 20;
    let now = Instant::now();
    for index in 0..states {
        let fence_key = key(&format!("m{index}"));
        engine.observe(fence_key.clone(), &source, 40, false, now);
        let job = engine.take_due(now).expect("preview is due");
        assert!(
            engine.complete(job, Ok(bulky(size)), now),
            "frame {index} installs"
        );
    }
    assert!(
        engine.uncached_frame_bytes() <= UNCACHED_FRAME_BUDGET,
        "不可缓存帧合计 {} 超过预算 {UNCACHED_FRAME_BUDGET}",
        engine.uncached_frame_bytes()
    );
    assert!(
        matches!(
            engine.peek(&key("m0"), &source, 40).content,
            PreviewContent::Source
        ),
        "最久未访问的帧先被淘汰"
    );
    assert!(
        matches!(
            engine
                .peek(&key(&format!("m{}", states - 1)), &source, 40)
                .content,
            PreviewContent::Frame { .. }
        ),
        "最新帧必须保留"
    );

    // 淘汰只清帧：再次观察时按 `needs_preview_job` 重排。
    let later = now + Duration::from_millis(100);
    engine.observe(key("m0"), &source, 40, false, later);
    let job = engine.take_due(later).expect("evicted frame requeues");
    assert_eq!(job.key, key("m0"));
}

#[test]
fn final_frames_are_not_evicted_by_the_uncached_pool() {
    let mut engine = limu_engine();
    let now = Instant::now();
    let closed = fence("flowchart LR\nA[\"一\"] --> B[\"二\"]\n", true);
    engine.observe(key("final"), &closed, 40, true, now);
    let job = engine.take_due(now).expect("final is due");
    assert_eq!(job.kind, JobKind::Final);
    assert!(
        engine.complete(job, Ok(bulky(256 * 1024)), now),
        "终稿帧进入几何缓存"
    );

    let source = fence(SOURCE, false);
    let size = 64 * 1024;
    for index in 0..((UNCACHED_FRAME_BUDGET / size) + 20) {
        let fence_key = key(&format!("m{index}"));
        engine.observe(fence_key.clone(), &source, 40, false, now);
        let job = engine.take_due(now).expect("preview is due");
        assert!(engine.complete(job, Ok(bulky(size)), now));
    }
    assert!(engine.uncached_frame_bytes() <= UNCACHED_FRAME_BUDGET);
    assert!(
        matches!(
            engine.peek(&key("final"), &closed, 40).content,
            PreviewContent::Frame { .. }
        ),
        "终稿帧由几何缓存管理，不参与不可缓存池淘汰"
    );
}
