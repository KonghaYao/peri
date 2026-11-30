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
