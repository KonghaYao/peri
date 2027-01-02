use super::{Fixture, FrozenSnapshotBytes, SessionResourceError, SessionResourceErrorKind};
use peri_acp_types::session_resources::BindingState;
use peri_acp_types::session_resources::SessionResources;
use std::time::Duration;

/// close/delete 成功路径必须回收 mutation gate 的 pending 条目与屏障。
#[tokio::test]
async fn closed_deleted_sessions_release_mutation_gate_entries() {
    let fixture = Fixture::new().await;
    assert!(fixture.facade.gate.pending_write_refs().is_empty());
    let mut witnesses = Vec::new();
    for index in 0..300 {
        let id = format!("retention-{index}");
        fixture.create(&id).await;
        let witness = fixture
            .facade
            .gate
            .pending_write_refs()
            .into_iter()
            .find(|(root, _, _)| root == &id)
            .expect("creating a session must register a pending write scope");
        witnesses.push(witness.1);
        fixture.facade.mark_session_closing(&id).await.unwrap();
        fixture.facade.finish_close(&id).await.unwrap();
        fixture.facade.delete_session_tree(&id).await.unwrap();
        assert_eq!(fixture.count_threads(&id).await, 0);
    }
    let entries = fixture.facade.gate.pending_write_refs();
    assert!(
        entries.is_empty(),
        "closed and deleted roots must not remain pinned by the mutation gate: {} entries",
        entries.len()
    );
    assert!(
        witnesses.iter().all(|weak| weak.upgrade().is_none()),
        "barriers must be released with the pending entry"
    );
    fixture.shutdown().await.unwrap();
}

/// 未知结果不得回收：恢复流程仍需要该条目。
#[tokio::test]
async fn uncertain_pending_entries_are_not_released() {
    let fixture = Fixture::new().await;
    fixture.create("s-uncertain-root").await;
    let root = "s-uncertain-root".to_owned();
    fixture.facade.gate.mark_pending_uncertain(&root);
    fixture.facade.gate.release_pending_for(&root);
    let entries = fixture.facade.gate.pending_write_refs();
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0].2,
        "uncertain state must be preserved for recovery"
    );
    // 未决持久化必须阻止正常收尾，而不是静默丢弃证据。
    assert!(
        fixture.shutdown().await.is_err(),
        "an uncertain pending root must block clean shutdown"
    );
}

/// 仍有在飞写入（持有 Arc）时不得回收；释放后才允许移除。
#[tokio::test]
async fn pending_entries_in_use_are_not_released() {
    let fixture = Fixture::new().await;
    fixture.create("s-in-use-root").await;
    let root = "s-in-use-root".to_owned();
    let scope = fixture.facade.gate.admit(&root).await.unwrap();
    fixture.facade.gate.release_pending_for(&root);
    assert_eq!(
        fixture.facade.gate.pending_write_refs().len(),
        1,
        "an active write scope must keep the entry alive"
    );
    scope.settle(&Ok::<(), SessionResourceError>(()));
    fixture.facade.gate.release_pending_for(&root);
    assert!(
        fixture.facade.gate.pending_write_refs().is_empty(),
        "the entry is reclaimable once the write scope is gone"
    );
    fixture.shutdown().await.unwrap();
}

/// `uncertain=true` 的 root 即使 close/delete 成功也不得被静默清空。
#[tokio::test]
async fn uncertain_pending_entry_survives_delete_path() {
    let fixture = Fixture::new().await;
    fixture.create("s-uncertain-delete").await;
    let root = "s-uncertain-delete".to_owned();
    fixture.facade.gate.mark_pending_uncertain(&root);
    // 不确定状态下 mutation 会在写入前被拒绝，不得借此清掉证据。
    let error = fixture.facade.delete_session_tree(&root).await.unwrap_err();
    assert!(matches!(
        error.kind(),
        SessionResourceErrorKind::PersistenceUncertain { .. }
    ));
    let entries = fixture.facade.gate.pending_write_refs();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].2);
    assert!(
        fixture.shutdown().await.is_err(),
        "an uncertain pending root must block clean shutdown"
    );
}

#[tokio::test]
async fn test_delete_cascades_canonical_data_and_allows_identity_reuse() {
    let fixture = Fixture::new().await;
    fixture.create("s-del-root").await;
    let _child = fixture.child("s-del-child", "s-del-root").await;
    fixture
        .facade
        .delete_session_tree(&"s-del-root".to_owned())
        .await
        .unwrap();
    for id in ["s-del-root", "s-del-child"] {
        assert_eq!(fixture.count_threads(id).await, 0);
        assert_eq!(fixture.count_bindings(id).await, 0);
        assert_eq!(fixture.count_messages(id).await, 0);
    }
    let error = fixture
        .facade
        .recover_session_persistence(&"s-del-root".to_owned())
        .await
        .unwrap_err();
    assert!(matches!(
        super::error_kind(&error),
        SessionResourceErrorKind::NotFound
    ));
    assert!(fixture
        .facade
        .append_history(
            &"s-del-root".to_owned(),
            &[super::payload("deleted session write")]
        )
        .await
        .is_err());
    let workspace = fixture.workspace().await;
    let input = fixture.session("s-del-root", &workspace, r#"{"v":1}"#);
    fixture.facade.create_session(&input).await.unwrap();
    fixture
        .facade
        .append_history(
            &"s-del-root".to_owned(),
            &[super::payload("recreated session write")],
        )
        .await
        .unwrap();
    assert_eq!(fixture.count_messages("s-del-root").await, 1);
    assert_eq!(fixture.count_threads("s-del-child").await, 0);
    fixture.shutdown().await.unwrap();
}

/// 已认领过、绑定记录在迁移中丢失的历史会话：历史按 ID 保持可读；接纳只补绑定，
/// 既有 frozen 字节是唯一事实源（本次候选不写入），元数据与历史不受影响。
#[tokio::test]
async fn test_unbound_frozen_session_backfills_binding_and_keeps_the_canonical_bytes() {
    let fixture = Fixture::new().await;
    let id = "s-unbound-frozen-history".to_owned();
    fixture.create(&id).await;
    fixture
        .facade
        .append_history(&id, &[super::payload("preserved unbound history")])
        .await
        .unwrap();
    let before = fixture.facade.load_session_snapshot(&id).await.unwrap();
    sqlx::query("DELETE FROM session_bindings WHERE thread_id = ?1")
        .bind(&id)
        .execute(fixture.facade.local_pool())
        .await
        .unwrap();
    let reopened = fixture.second_host().await;
    let after = reopened.load_session_snapshot(&id).await.unwrap();
    assert_eq!(after.binding, BindingState::Missing);
    assert_eq!(after.frozen, before.frozen);
    assert_eq!(after.payloads.len(), 1);
    assert_eq!(
        peri_acp_types::store::serialize_persisted_payload(&after.payloads[0]).unwrap(),
        peri_acp_types::store::serialize_persisted_payload(&before.payloads[0]).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&after.meta).unwrap(),
        serde_json::to_value(&before.meta).unwrap()
    );
    let workspace = fixture.workspace().await;
    reopened
        .adopt_legacy_session(
            &id,
            &after.meta.cwd,
            &workspace,
            &FrozenSnapshotBytes::new("replacement".to_owned()),
        )
        .await
        .unwrap();
    let adopted = reopened.load_session_snapshot(&id).await.unwrap();
    assert_eq!(
        adopted.binding,
        BindingState::Bound(Fixture::binding(&workspace)),
        "接纳补上缺失的绑定"
    );
    assert_eq!(
        adopted.frozen, before.frozen,
        "候选字节不覆盖既有 frozen（write-once）"
    );
    assert_eq!(adopted.payloads.len(), 1);
    assert_eq!(
        serde_json::to_value(&adopted.meta).unwrap(),
        serde_json::to_value(&before.meta).unwrap()
    );
}

#[tokio::test]
async fn test_close_stops_new_writes_and_reports_unknown_persistence() {
    let fixture = Fixture::new().await;
    fixture.create("s-close").await;
    let id = "s-close".to_owned();
    fixture.facade.drain_persistence(&id).await.unwrap();
    fixture.shutdown().await.unwrap();
    assert!(fixture
        .facade
        .append_history(&id, &[super::payload("late")])
        .await
        .is_err());
    fixture.shutdown().await.unwrap();
    let uncertain = Fixture::new().await;
    uncertain.create("s-close-uncertain").await;
    drop(
        uncertain
            .facade
            .gate
            .admit(&"s-close-uncertain".to_owned())
            .await
            .unwrap(),
    );
    assert!(uncertain
        .shutdown()
        .await
        .unwrap_err()
        .is_persistence_uncertain());
}

#[tokio::test]
async fn test_cancelled_close_does_not_become_success() {
    let fixture = Fixture::new().await;
    fixture.create("s-close-cancel").await;
    let id = "s-close-cancel".to_owned();
    let scope = fixture.facade.gate.admit(&id).await.unwrap();

    // 第一次关闭在等待中被取消（调用方超时放弃）。
    let cancelled = tokio::time::timeout(Duration::from_millis(50), fixture.shutdown()).await;
    assert!(
        cancelled.is_err(),
        "close must wait for the in-flight write"
    );
    // 取消不构成任何确认：下一次关闭仍要真实等待，不能直接成功。
    let again = tokio::time::timeout(Duration::from_millis(50), fixture.shutdown()).await;
    assert!(
        again.is_err(),
        "a cancelled close must not be recorded as closed"
    );

    // 在途写入结清之后关闭才成立；此时重复关闭才是幂等成功。
    scope.settle(&Ok::<(), SessionResourceError>(()));
    fixture.shutdown().await.unwrap();
    fixture.shutdown().await.unwrap();
}

#[tokio::test]
async fn test_deleted_root_does_not_block_resource_shutdown() {
    let fixture = Fixture::new().await;
    fixture.create("s-delete-close").await;
    fixture
        .facade
        .delete_session_tree(&"s-delete-close".to_owned())
        .await
        .unwrap();
    fixture.shutdown().await.unwrap();
}

#[tokio::test]
async fn test_recovery_after_failed_shutdown_allows_shutdown_to_finish() {
    let fixture = Fixture::new().await;
    let id = "s-close-recovery".to_owned();
    fixture.create(&id).await;
    drop(fixture.facade.gate.admit(&id).await.unwrap());
    assert!(fixture
        .shutdown()
        .await
        .unwrap_err()
        .is_persistence_uncertain());
    fixture
        .facade
        .recover_session_persistence(&id)
        .await
        .unwrap();
    assert!(fixture
        .facade
        .append_history(&id, &[super::payload("closed to new writes")])
        .await
        .is_err());
    fixture.shutdown().await.unwrap();
}

#[tokio::test]
async fn idempotent_mutation_rechecks_only_its_own_lost_acknowledgement() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let fixture = Fixture::new().await;
    let id = "child-result".to_owned();
    fixture.create(&id).await;
    let gate = &fixture.facade.gate;
    let calls = AtomicUsize::new(0);
    let result = gate
        .with_idempotent_mutation(&id, || async {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(SessionResourceError::persistence_uncertain(Some(
                    id.clone(),
                )))
            } else {
                Ok(1)
            }
        })
        .await
        .unwrap();
    assert_eq!(result, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let uncertain = gate
        .with_idempotent_mutation(&id, || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(SessionResourceError::persistence_uncertain(Some(
                id.clone(),
            )))
        })
        .await
        .unwrap_err();
    assert!(uncertain.is_persistence_uncertain());
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    let blocked = gate
        .with_idempotent_mutation(&id, || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(blocked.is_persistence_uncertain());
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}
