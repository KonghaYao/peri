//! 详情全图任务：代数丢弃、取消、几何缓存命中、预算失败与宽度覆盖。

use std::sync::Arc;

use peri_tui_components::mermaid::engine::RenderEngine;
use peri_tui_components::mermaid::stream::DiagramMode;

use super::super::detail::MermaidDetail;
use super::{FullState, request};
use crate::kit::markdown::{MermaidFenceKey, MermaidMessageIdentity, MermaidMessageRef};
use crate::kit::mermaid::{
    MERMAID_DETAIL, drain_full_jobs_now, full_state, invalidate_full, select_limu_policy_for_test,
};

const FLOWCHART: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../peri-tui-components/src/mermaid/testdata/flowchart.mmd"
));

fn key(name: &str) -> MermaidFenceKey {
    MermaidFenceKey {
        message: MermaidMessageIdentity {
            session_id: "full-test".to_string(),
            message: MermaidMessageRef::Persistent(name.to_string()),
        },
        open_start: 0,
    }
}

fn detail(name: &str, source: &str, mode: DiagramMode) -> MermaidDetail {
    MermaidDetail {
        key: key(name),
        source: source.to_string(),
        width: 80,
        mode,
        overview: None,
        overview_error: None,
        slot: None,
        vm_hash: None,
    }
}

fn activate(detail: &MermaidDetail) {
    *MERMAID_DETAIL.state().write() = Some(detail.clone());
}

fn reset() {
    // 几何缓存跨用例共享；先复位后台状态机，避免上一条用例的终稿命中影响
    // “本条必须重新排版/启动 worker”的断言。
    crate::kit::mermaid::reset_for_test();
    select_limu_policy_for_test();
    invalidate_full();
    *MERMAID_DETAIL.state().write() = None;
}

fn ready_lines(state: FullState) -> Arc<Vec<String>> {
    match state {
        FullState::Ready { lines, .. } => lines,
        other => panic!("expected Ready, got {other:?}"),
    }
}

fn take_job() -> super::FullJob {
    super::take_pending_for_test().expect("a full job is queued")
}

#[test]
#[serial_test::serial]
fn request_renders_in_the_background_and_caches_the_geometry() {
    reset();
    let detail = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    activate(&detail);

    request(&detail, 80);
    assert!(matches!(
        full_state(),
        FullState::Pending {
            width: 80,
            engine: RenderEngine::Limu
        }
    ));
    drain_full_jobs_now();
    let lines = ready_lines(full_state());
    let text = lines.join("\n");
    assert!(text.contains("Write code"), "{text}");
    assert!(
        matches!(full_state(), FullState::Ready { width: 80, .. }),
        "结果按请求列宽发布"
    );

    let layouts = crate::kit::mermaid::store::layout_count();
    request(&detail, 80);
    drain_full_jobs_now();
    assert_eq!(
        crate::kit::mermaid::store::layout_count(),
        layouts,
        "重复 f 命中 Ready 不得重新排版"
    );

    invalidate_full();
    request(&detail, 80);
    assert!(
        matches!(full_state(), FullState::Ready { .. }),
        "几何缓存命中应同步 Ready"
    );
    assert_eq!(
        crate::kit::mermaid::store::layout_count(),
        layouts,
        "详情全图不能增加预览排版次数"
    );
}

#[test]
#[serial_test::serial]
fn latest_request_wins_and_older_results_are_never_published() {
    reset();
    let first = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    let second = detail(
        "m2",
        "flowchart LR\n  A[\"仅此图\"] --> B[\"终点\"]\n",
        DiagramMode::Flowchart,
    );
    activate(&second);

    request(&first, 80);
    request(&second, 80);
    drain_full_jobs_now();
    let text = ready_lines(full_state()).join("\n");
    assert!(text.contains("仅此图"), "{text}");
    assert!(!text.contains("Write code"), "旧请求不得覆盖新结果: {text}");
}

#[test]
#[serial_test::serial]
fn invalidating_a_pending_request_leaves_the_panel_idle() {
    reset();
    let detail = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    activate(&detail);
    request(&detail, 80);
    assert!(matches!(full_state(), FullState::Pending { .. }));

    invalidate_full();
    assert!(matches!(full_state(), FullState::Idle));
    drain_full_jobs_now();
    assert!(
        matches!(full_state(), FullState::Idle),
        "取消后排队任务不得发布"
    );
}

#[test]
#[serial_test::serial]
fn cache_hit_invalidates_the_in_flight_job() {
    reset();
    let detail = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    activate(&detail);

    // 80 列先进入几何缓存。
    request(&detail, 80);
    super::run_job(take_job());
    assert!(matches!(full_state(), FullState::Ready { width: 80, .. }));

    // 40 列入队并视为在跑；随后 80 列缓存命中，必须让 40 列任务失效。
    request(&detail, 40);
    let stale = take_job();
    request(&detail, 80);
    assert!(
        matches!(full_state(), FullState::Ready { width: 80, .. }),
        "缓存命中保持同步 Ready"
    );
    super::run_job(stale);
    match full_state() {
        FullState::Ready { width, .. } => assert_eq!(width, 80, "旧宽度任务不得覆盖缓存命中结果"),
        other => panic!("expected Ready 80, got {other:?}"),
    }
}

#[test]
#[serial_test::serial]
fn pending_is_published_before_the_worker_takes_the_job() {
    reset();
    let detail = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    activate(&detail);

    request(&detail, 80);
    // worker 与 request 共用 hub 锁：取到任务时状态必须已经是 Pending。
    let job = take_job();
    assert!(
        matches!(
            full_state(),
            FullState::Pending {
                width: 80,
                engine: RenderEngine::Limu
            }
        ),
        "worker 取走任务前必须已发布 Pending"
    );
    super::run_job(job);
    assert!(matches!(full_state(), FullState::Ready { width: 80, .. }));
}

#[test]
#[serial_test::serial]
fn worker_start_failure_publishes_failed_and_can_retry() {
    reset();
    let detail = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    activate(&detail);

    super::fail_next_worker_start_for_test();
    request(&detail, 80);
    match full_state() {
        FullState::Failed { reason, width } => {
            assert_eq!(width, 80);
            assert!(!reason.contains('\n'), "失败原因必须是单行: {reason}");
            assert!(reason.chars().count() <= 161, "失败原因过长: {reason}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(
        super::take_pending_for_test().is_none(),
        "启动失败必须清空本次排队"
    );

    // 标志已复位：下一次请求可重试。
    request(&detail, 80);
    assert!(matches!(full_state(), FullState::Pending { .. }));
    super::run_job(take_job());
    assert!(matches!(full_state(), FullState::Ready { width: 80, .. }));
}

#[test]
#[serial_test::serial]
fn invalidate_discards_an_in_flight_job() {
    reset();
    let detail = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    activate(&detail);

    request(&detail, 80);
    let job = take_job();
    invalidate_full();
    assert!(matches!(full_state(), FullState::Idle));
    super::run_job(job);
    assert!(
        matches!(full_state(), FullState::Idle),
        "取消后在跑任务不得发布"
    );
}

#[test]
#[serial_test::serial]
fn an_in_flight_job_with_an_older_width_is_discarded() {
    reset();
    let detail = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    activate(&detail);

    request(&detail, 40);
    let stale = take_job();
    request(&detail, 120);
    super::run_job(stale);
    assert!(
        matches!(full_state(), FullState::Pending { width: 120, .. }),
        "旧宽度结果不得发布"
    );
    drain_full_jobs_now();
    assert!(matches!(full_state(), FullState::Ready { width: 120, .. }));
}

#[test]
#[serial_test::serial]
fn a_newer_width_supersedes_the_older_request() {
    reset();
    let detail = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    activate(&detail);
    request(&detail, 40);
    request(&detail, 120);
    drain_full_jobs_now();
    match full_state() {
        FullState::Ready { width, .. } => assert_eq!(width, 120, "只发布最后一次请求的宽度"),
        other => panic!("expected Ready, got {other:?}"),
    }
}

#[test]
#[serial_test::serial]
fn budget_failures_become_a_short_failed_reason() {
    reset();
    let mut source = String::from("flowchart LR\n");
    for index in 0..2100 {
        source.push_str(&format!("  A --> B{index}\n"));
    }
    let detail = detail("m1", &source, DiagramMode::Flowchart);
    activate(&detail);

    request(&detail, 80);
    drain_full_jobs_now();
    match full_state() {
        FullState::Failed { reason, width } => {
            assert_eq!(width, 80);
            assert!(!reason.contains('\n'));
            assert!(!reason.is_empty());
            assert!(reason.chars().count() <= 161);
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(
        crate::kit::mermaid::store::cached_full(RenderEngine::Limu, &Arc::new(source), 80)
            .is_none(),
        "预算失败不得进入几何缓存"
    );
}

/// 详情全图同样执行 128 KiB 源码门：失败只给短原因，不发布、不入缓存。
#[test]
#[serial_test::serial]
fn oversized_full_sources_fail_without_caching() {
    reset();
    // CJK 注释约 135 KiB：超过字节门但仍低于 limu 50k UTF-16 上限，
    // 旧实现会正常渲染并缓存，确保该用例验证的是新门而不是 limu 的解析上限。
    let source = format!(
        "flowchart LR\n  A[\"下单\"] --> B[\"发货\"]\n%% {}\n",
        "注".repeat(45_000)
    );
    assert!(source.len() > 128 * 1024, "样例必须超过源码门");
    let detail = detail("m1", &source, DiagramMode::Flowchart);
    activate(&detail);

    request(&detail, 80);
    drain_full_jobs_now();
    match full_state() {
        FullState::Failed { reason, width } => {
            assert_eq!(width, 80);
            assert!(!reason.contains('\n'));
            assert!(reason.chars().count() <= 161, "{reason}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(
        crate::kit::mermaid::store::cached_full(RenderEngine::Limu, &Arc::new(source), 80)
            .is_none(),
        "超预算源码不得进入几何缓存"
    );
}

#[test]
#[serial_test::serial]
fn a_closed_detail_discards_the_completed_result() {
    reset();
    let detail = detail("m1", FLOWCHART, DiagramMode::Flowchart);
    activate(&detail);
    request(&detail, 80);
    // 关闭详情：身份清空且代数失效。
    *MERMAID_DETAIL.state().write() = None;
    invalidate_full();
    drain_full_jobs_now();
    assert!(matches!(full_state(), FullState::Idle));
}
