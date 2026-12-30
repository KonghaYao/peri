use crate::agent::async_tasks::handoff::ChildSettlementWindow;
use peri_acp_types::tasks::BgTaskKind;
use peri_acp_types::tasks::ExternalTaskOwner;
use std::time::Duration;
#[tokio::test(start_paused = true)]
async fn test_child_window_starts_once_and_expires_without_activity() {
    let window = ChildSettlementWindow::default();
    assert_eq!(window.deadline(), None, "正常执行尚未进入收尾");
    let deadline = window.start();
    for _ in 0..119 {
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(window.start(), deadline, "唤醒不得续期");
        assert!(!window.expired());
    }
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(window.expired(), "无外部活动也必须到期");
    assert_eq!(window.start(), deadline, "到期后再次启动也不能重置");
    let resumed = ChildSettlementWindow::default();
    assert!(resumed.start() > deadline, "显式新 run 有独立窗口");
}

// 核心路径：有界交接快照携带公开任务身份与 scope owner/owner identity。
#[tokio::test]
async fn test_pending_handoff_snapshot_carries_owner_identity() {
    use peri_acp_types::tasks::ExternalTaskRegistration;
    let manager = crate::agent::async_tasks::TaskManager::new();
    let task_id = manager
        .register_external(ExternalTaskRegistration {
            session_id: "root-session".into(),
            initiator_session_id: Some("child-session".into()),
            owner_identity: "mcp:workspace:Builtin".into(),
            owner: ExternalTaskOwner::mcp("fixture", "raw-1"),
            kind: BgTaskKind::Shell,
            summary: "sleep 300".into(),
            started_at: None,
            cancel: std::sync::Arc::new(|| Box::pin(async { Ok(()) })),
            on_terminal: std::sync::Arc::new(|_, _| Box::pin(async { Ok(()) })),
        })
        .expect("the register external fixture result is required for this assertion");
    let pending = manager.pending_handoff_tasks();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].task_id, task_id.task_id());
    assert_eq!(pending[0].owner_session_id.as_deref(), Some("root-session"));
    assert_eq!(
        pending[0].owner_identity.as_deref(),
        Some("mcp:workspace:Builtin")
    );
    assert_eq!(
        manager.snapshot().tasks[0].initiator_session_id.as_deref(),
        Some("child-session"),
        "聚合条目必须携带投递归属"
    );
}
