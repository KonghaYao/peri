//! 重放与待投递事件不增加运行计数。

use super::*;

/// 历史回放与仅待交付输入都不增加状态栏运行数。
#[test]
#[serial]
fn replay_and_pending_delivery_do_not_add_running_counts() {
    let _restore = RestoreSnapshotAtoms::empty();
    // 历史回放：不建立活动事实（running 也不能被回升为运行中）。
    crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[crate::kit::acp_types::BgTaskEntry {
            task_id: "replayed".into(),
            kind: "agent".into(),
            summary: "old work".into(),
            started_at: String::new(),
            pid: None,
            revision: Some(1),
            status: Some("running".into()),
            child_thread_id: None,
        }],
        Some(1),
        BgTaskSnapshotSource::Historical,
    );
    assert!(
        BG_DISPLAY.state().read().iter().all(|row| !row.is_active),
        "历史回放不得产生活动行"
    );
    assert_eq!(
        crate::kit::status_bar::active_execution_counts(&BG_DISPLAY.state().read()).total(),
        0,
        "历史回放不增加运行数"
    );

    // 仅待交付：已提交但未开始执行，同样不是运行中。
    crate::kit::acp_events::system::apply_bg_task_snapshot(
        &[crate::kit::acp_types::BgTaskEntry {
            task_id: "pending-delivery".into(),
            kind: "agent".into(),
            summary: "queued input".into(),
            started_at: String::new(),
            pid: None,
            revision: Some(2),
            status: Some("pending_delivery".into()),
            child_thread_id: None,
        }],
        Some(2),
        BgTaskSnapshotSource::Live,
    );
    assert!(
        BG_DISPLAY.state().read().iter().all(|row| !row.is_active),
        "仅待交付不得产生活动行"
    );
    assert_eq!(
        crate::kit::status_bar::active_execution_counts(&BG_DISPLAY.state().read()).total(),
        0,
        "仅待交付输入不增加运行数"
    );
}
