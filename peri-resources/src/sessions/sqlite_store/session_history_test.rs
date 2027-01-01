use super::{
    database, frozen, payloads, session, workspace, AgentStatus, Arc, BaseMessage, ChildSnapshot,
    CompactionChange, FrozenState, MessageFlags, PersistedPayload, PersistenceRecovery,
    RewindBoundary, SessionMetaPatch, SqliteSessionData, SqliteThreadStore,
};
use crate::sessions::data::SessionDataPort;
use peri_acp_types::store::ThreadStore;

#[tokio::test]
async fn history_context_read_yields_to_cancellation_even_when_every_row_is_ready() {
    let payload = super::payloads(1).pop().unwrap();
    let cancel = tokio::sync::Notify::new();
    let mut decoded = 0;
    let read = crate::sessions::sqlite_store::context::collect_decoded_payloads(|_| {
        decoded += 1;
        if decoded == 3 {
            cancel.notify_one();
        }
        std::task::Poll::Ready((decoded <= 64).then(|| Ok(payload.clone())))
    });
    tokio::select! {
        biased;
        _ = read => panic!("a ready transcript must let the caller cancel between batches"),
        _ = cancel.notified() => {}
    }
    assert_eq!(decoded, 16);
}

#[tokio::test]
async fn test_projection_and_compaction_maintain_derived_views_in_the_same_write() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-compact",
        &cwd,
        &workspace,
        super::frozen("compact"),
    ))
    .await
    .unwrap();
    let history = super::payloads(3);
    data.append_history(&"s-compact".to_owned(), &history)
        .await
        .unwrap();
    let updated_before = data
        .load_meta(&"s-compact".to_owned())
        .await
        .unwrap()
        .updated_at;

    // 一次性投影变更集：flags 与派生视图同事务生效。
    data.apply_message_projections(
        &"s-compact".to_owned(),
        &[(
            history[0].id(),
            peri_acp_types::store::MessageFlags {
                truncated: true,
                excluded: false,
                projection: None,
            },
        )],
    )
    .await
    .unwrap();
    let flags = data
        .load_snapshot(&"s-compact".to_owned())
        .await
        .unwrap()
        .flags;
    assert!(flags[&history[0].id()].truncated);
    let updated_after = data
        .load_meta(&"s-compact".to_owned())
        .await
        .unwrap()
        .updated_at;
    assert!(updated_after >= updated_before);

    // 指向别会话/不存在的条目：整体失败，不留部分写入。
    let error = data
        .apply_message_projections(
            &"s-compact".to_owned(),
            &[
                (
                    history[1].id(),
                    peri_acp_types::store::MessageFlags {
                        truncated: true,
                        excluded: true,
                        projection: None,
                    },
                ),
                (
                    peri_acp_types::messages::MessageId::new(),
                    peri_acp_types::store::MessageFlags::default(),
                ),
            ],
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        peri_acp_types::session_resources::SessionResourceErrorKind::InvalidInput { .. }
    ));
    let flags = data
        .load_snapshot(&"s-compact".to_owned())
        .await
        .unwrap()
        .flags;
    assert!(
        !flags
            .get(&history[1].id())
            .is_some_and(|flags| flags.truncated),
        "失败批次不得留下部分 flags"
    );

    // compaction：追加摘要消息与 flags 一次生效。
    let summary = BaseMessage::ai("summary");
    let summary_id = summary.id();
    data.apply_compaction(
        &"s-compact".to_owned(),
        &CompactionChange {
            flag_updates: vec![(
                history[2].id(),
                peri_acp_types::store::MessageFlags {
                    truncated: false,
                    excluded: true,
                    projection: None,
                },
            )],
            appended_messages: vec![summary],
        },
    )
    .await
    .unwrap();
    let snapshot = data.load_snapshot(&"s-compact".to_owned()).await.unwrap();
    assert_eq!(snapshot.payloads.len(), 4);
    assert_eq!(snapshot.payloads[3].id(), summary_id);
    assert!(snapshot.flags[&history[2].id()].excluded);
    assert_eq!(snapshot.meta.message_count, 4);

    // 归属校验：别会话的条目不能在本次 compaction 里被改掉。
    let error = data
        .apply_compaction(
            &"s-compact".to_owned(),
            &CompactionChange {
                flag_updates: vec![(
                    peri_acp_types::messages::MessageId::new(),
                    peri_acp_types::store::MessageFlags::default(),
                )],
                appended_messages: vec![],
            },
        )
        .await
        .unwrap_err();
    assert!(!matches!(
        error.kind(),
        peri_acp_types::session_resources::SessionResourceErrorKind::NotFound
    ));
}

#[tokio::test]
async fn test_rewind_boundaries_are_distinct_and_unknown_cutoffs_change_nothing() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-rewind",
        &cwd,
        &workspace,
        super::frozen("rewind"),
    ))
    .await
    .unwrap();
    let history = super::payloads(4);
    data.append_history(&"s-rewind".to_owned(), &history)
        .await
        .unwrap();

    // 未知截止点：无变更（保留现有 rewind 语义）；本用例只验边界语义，不涉及 flags 重建。
    data.rewind_history(
        &"s-rewind".to_owned(),
        RewindBoundary::RemoveFrom(peri_acp_types::messages::MessageId::new()),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(
        data.load_snapshot(&"s-rewind".to_owned())
            .await
            .unwrap()
            .payloads
            .len(),
        4
    );

    // 保留到目标：目标本身保留。
    data.rewind_history(
        &"s-rewind".to_owned(),
        RewindBoundary::KeepThrough(history[1].id()),
        &[],
    )
    .await
    .unwrap();
    let snapshot = data.load_snapshot(&"s-rewind".to_owned()).await.unwrap();
    assert_eq!(
        snapshot
            .payloads
            .iter()
            .map(PersistedPayload::id)
            .collect::<Vec<_>>(),
        vec![history[0].id(), history[1].id()]
    );
    assert_eq!(snapshot.meta.message_count, 2);

    // 从目标开始移除：目标及之后的条目都不再存在。
    data.rewind_history(
        &"s-rewind".to_owned(),
        RewindBoundary::RemoveFrom(history[1].id()),
        &[],
    )
    .await
    .unwrap();
    let snapshot = data.load_snapshot(&"s-rewind".to_owned()).await.unwrap();
    assert_eq!(
        snapshot
            .payloads
            .iter()
            .map(PersistedPayload::id)
            .collect::<Vec<_>>(),
        vec![history[0].id()]
    );
    assert_eq!(snapshot.meta.message_count, 1);
}

#[tokio::test]
async fn test_remove_history_entries_is_exact_and_idempotent() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-remove",
        &cwd,
        &workspace,
        super::frozen("remove"),
    ))
    .await
    .unwrap();
    data.save_new_session(&super::session(
        "s-other",
        &cwd,
        &workspace,
        super::frozen("other"),
    ))
    .await
    .unwrap();
    let history = super::payloads(2);
    let other = super::payloads(1);
    data.append_history(&"s-remove".to_owned(), &history)
        .await
        .unwrap();
    data.append_history(&"s-other".to_owned(), &other)
        .await
        .unwrap();

    // 别会话的条目不得被本次移除命中。
    let error = data
        .remove_history_entries(&"s-remove".to_owned(), &[other[0].id()])
        .await
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        peri_acp_types::session_resources::SessionResourceErrorKind::InvalidInput { .. }
    ));
    assert_eq!(
        data.load_snapshot(&"s-other".to_owned())
            .await
            .unwrap()
            .payloads
            .len(),
        1
    );

    data.remove_history_entries(&"s-remove".to_owned(), &[history[0].id()])
        .await
        .unwrap();
    assert_eq!(
        data.load_snapshot(&"s-remove".to_owned())
            .await
            .unwrap()
            .payloads
            .len(),
        1
    );
    // 已经不存在的条目：幂等，不报错。
    data.remove_history_entries(&"s-remove".to_owned(), &[history[0].id()])
        .await
        .unwrap();
}

// ─── metadata、resume、登记 ───────────────────────────────────────────────────

#[tokio::test]
async fn test_update_meta_applies_only_requested_fields() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-meta",
        &cwd,
        &workspace,
        super::frozen("meta"),
    ))
    .await
    .unwrap();
    let before = data.load_meta(&"s-meta".to_owned()).await.unwrap();

    // 空 patch：不改任何字段，也不刷新时间戳。
    data.update_meta(&"s-meta".to_owned(), &SessionMetaPatch::default())
        .await
        .unwrap();
    let after = data.load_meta(&"s-meta".to_owned()).await.unwrap();
    assert_eq!(after.updated_at, before.updated_at);

    data.update_meta(
        &"s-meta".to_owned(),
        &SessionMetaPatch {
            title: Some(Some("renamed".to_owned())),
            status: Some(AgentStatus::Done),
            cancel_policy: Some(peri_acp_types::thread::CancelPolicy::Independent),
            config: Some(Some("{\"k\":1}".to_owned())),
        },
    )
    .await
    .unwrap();
    let updated = data.load_meta(&"s-meta".to_owned()).await.unwrap();
    assert_eq!(updated.title.as_deref(), Some("renamed"));
    assert_eq!(updated.agent_status, AgentStatus::Done);
    assert_eq!(
        updated.cancel_policy,
        peri_acp_types::thread::CancelPolicy::Independent
    );
    assert_eq!(updated.config.as_deref(), Some("{\"k\":1}"));
    // cwd/parent/计数不是定向更新能改的字段。
    assert_eq!(updated.cwd, before.cwd);
    assert_eq!(updated.parent_thread_id, before.parent_thread_id);
    assert_eq!(updated.created_at, before.created_at);

    data.update_meta(
        &"s-meta".to_owned(),
        &SessionMetaPatch {
            title: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(data
        .load_meta(&"s-meta".to_owned())
        .await
        .unwrap()
        .title
        .is_none());

    let error = data
        .update_meta(
            &"absent".to_owned(),
            &SessionMetaPatch {
                status: Some(AgentStatus::Done),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        peri_acp_types::session_resources::SessionResourceErrorKind::NotFound
    ));
}

#[tokio::test]
async fn test_child_resume_record_round_trip() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-resume",
        &cwd,
        &workspace,
        super::frozen("resume"),
    ))
    .await
    .unwrap();
    let mut child = super::session("s-resume-child", &cwd, &workspace, super::frozen("resume"));
    child.meta.parent_thread_id = Some("s-resume".to_owned());
    data.save_child(&ChildSnapshot {
        target: child,
        parent_id: "s-resume".to_owned(),
        root_id: "s-resume".to_owned(),
        inherited: Default::default(),
    })
    .await
    .unwrap();

    let record = data
        .load_child_resume_record(&"s-resume-child".to_owned())
        .await
        .unwrap();
    assert_eq!(record.status, AgentStatus::Active);
    assert!(record.claimed, "active 的 child 视为已被认领");

    data.store_child_resume_record(
        &"s-resume-child".to_owned(),
        &crate::sessions::data::ChildResumeRecord {
            status: AgentStatus::Done,
            claimed: false,
        },
    )
    .await
    .unwrap();
    let record = data
        .load_child_resume_record(&"s-resume-child".to_owned())
        .await
        .unwrap();
    assert_eq!(record.status, AgentStatus::Done);
    assert!(!record.claimed);
}

// ─── 只读与关闭 ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn test_read_only_store_serves_reads_and_refuses_every_mutation() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-ro",
        &cwd,
        &workspace,
        super::frozen("ro"),
    ))
    .await
    .unwrap();
    let path = directory.path().join("threads.db");
    store.close().await;
    let reader = SqliteThreadStore::open_existing_read_only(&path)
        .await
        .unwrap();
    let read_only = SqliteSessionData::new(Arc::clone(&reader.database));

    assert!(read_only.load_snapshot(&"s-ro".to_owned()).await.is_ok());
    let error = read_only
        .save_new_session(&super::session(
            "s-ro-2",
            &cwd,
            &workspace,
            super::frozen("ro"),
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        peri_acp_types::session_resources::SessionResourceErrorKind::ReadOnlyStore
    ));
    let error = read_only
        .append_history(&"s-ro".to_owned(), &super::payloads(1))
        .await
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        peri_acp_types::session_resources::SessionResourceErrorKind::ReadOnlyStore
    ));
    let error = read_only.delete_tree(&"s-ro".to_owned()).await.unwrap_err();
    assert!(matches!(
        error.kind(),
        peri_acp_types::session_resources::SessionResourceErrorKind::ReadOnlyStore
    ));
    // 收敛检查在只读下不写库：没有未决锚点时报告可重载。
    assert_eq!(
        read_only
            .recover_persistence(&"s-ro".to_owned())
            .await
            .unwrap(),
        PersistenceRecovery::Recovered
    );
}

#[tokio::test]
async fn test_close_stops_writes_and_keeps_history_readable() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-close",
        &cwd,
        &workspace,
        super::frozen("close"),
    ))
    .await
    .unwrap();

    data.close().await.unwrap();
    let error = data
        .append_history(&"s-close".to_owned(), &super::payloads(1))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.kind(),
            peri_acp_types::session_resources::SessionResourceErrorKind::Unavailable { .. }
        ),
        "{error}"
    );
    assert!(data.load_snapshot(&"s-close".to_owned()).await.is_ok());
}

#[tokio::test]
async fn test_restart_preserves_canonical_snapshot_and_history() {
    let (_store, data, directory) = super::database().await;
    let store = SqliteThreadStore::try_new(directory.path().join("threads.db"))
        .await
        .unwrap();
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-dirty",
        &cwd,
        &workspace,
        super::frozen("dirty"),
    ))
    .await
    .unwrap();
    store
        .append_message(
            &"s-dirty".to_owned(),
            BaseMessage::human("saved before restart"),
        )
        .await
        .unwrap();
    let before = data.load_snapshot(&"s-dirty".to_owned()).await.unwrap();
    drop(store);
    assert!(data.load_snapshot(&"s-dirty".to_owned()).await.is_ok());

    let reopened = SqliteThreadStore::try_new(directory.path().join("threads.db"))
        .await
        .unwrap();
    let after = data.load_snapshot(&"s-dirty".to_owned()).await.unwrap();
    assert_eq!(after.binding, before.binding);
    assert_eq!(after.frozen, before.frozen);
    assert_eq!(
        super::payload_bytes(&after.payloads),
        super::payload_bytes(&before.payloads)
    );
    reopened
        .append_message(
            &"s-dirty".to_owned(),
            BaseMessage::human("continued after restart"),
        )
        .await
        .unwrap();
    assert_eq!(
        reopened
            .load_messages(&"s-dirty".to_owned())
            .await
            .unwrap()
            .len(),
        2
    );
}

// ─── 有效视图与有界 flags ─────────────────────────────────────────────────────

#[tokio::test]
async fn test_active_snapshot_reads_only_unexcluded_entries() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-active",
        &cwd,
        &workspace,
        super::frozen("active"),
    ))
    .await
    .unwrap();
    let history = super::payloads(3);
    data.append_history(&"s-active".to_owned(), &history)
        .await
        .unwrap();

    // 一条被排除、一条被截断：排除条目既不进有效 payload，也不进有效 flags；
    // 截断条目仍然有效（投影视图照常返回标记）。
    let summary = BaseMessage::ai("summary");
    let summary_id = summary.id();
    data.apply_compaction(
        &"s-active".to_owned(),
        &CompactionChange {
            flag_updates: vec![
                (
                    history[1].id(),
                    peri_acp_types::store::MessageFlags {
                        truncated: false,
                        excluded: true,
                        projection: None,
                    },
                ),
                (
                    history[2].id(),
                    peri_acp_types::store::MessageFlags {
                        truncated: true,
                        excluded: false,
                        projection: None,
                    },
                ),
            ],
            appended_messages: vec![summary],
        },
    )
    .await
    .unwrap();

    let active = data
        .load_active_snapshot(&"s-active".to_owned())
        .await
        .unwrap();
    assert_eq!(
        active
            .payloads
            .iter()
            .map(PersistedPayload::id)
            .collect::<Vec<_>>(),
        vec![history[0].id(), history[2].id(), summary_id]
    );
    assert!(
        !active.flags.contains_key(&history[1].id()),
        "已排除条目的标记不出现在有效视图里"
    );
    assert!(active.flags[&history[2].id()].truncated);
    assert_eq!(active.meta.message_count, 4);

    // 完整读取仍然给出归档区：排除只影响有效视图，不改变存储事实。
    let full = data.load_snapshot(&"s-active".to_owned()).await.unwrap();
    assert_eq!(full.payloads.len(), 4);
    assert!(full.flags[&history[1].id()].excluded);
}

#[tokio::test]
async fn test_message_flags_read_is_bounded_to_the_given_ids() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-flags",
        &cwd,
        &workspace,
        super::frozen("flags"),
    ))
    .await
    .unwrap();
    data.save_new_session(&super::session(
        "s-flags-other",
        &cwd,
        &workspace,
        super::frozen("flags-other"),
    ))
    .await
    .unwrap();
    let history = super::payloads(3);
    let other = super::payloads(1);
    data.append_history(&"s-flags".to_owned(), &history)
        .await
        .unwrap();
    data.append_history(&"s-flags-other".to_owned(), &other)
        .await
        .unwrap();
    data.apply_message_projections(
        &"s-flags".to_owned(),
        &[
            (
                history[0].id(),
                peri_acp_types::store::MessageFlags {
                    truncated: true,
                    excluded: false,
                    projection: None,
                },
            ),
            (
                history[1].id(),
                peri_acp_types::store::MessageFlags {
                    truncated: false,
                    excluded: true,
                    projection: None,
                },
            ),
        ],
    )
    .await
    .unwrap();

    // 只问其中一条：别的条目的标记不返回（范围有界，不扫全历史）。
    let flags = data
        .load_message_flags(&"s-flags".to_owned(), &[history[1].id()])
        .await
        .unwrap();
    assert_eq!(flags.len(), 1);
    assert!(flags[&history[1].id()].excluded);

    // 空集合：不查库，直接是空结果。
    assert!(data
        .load_message_flags(&"s-flags".to_owned(), &[])
        .await
        .unwrap()
        .is_empty());
    // 未标记的条目不在派生视图里（默认值不是标记）。
    assert!(data
        .load_message_flags(&"s-flags".to_owned(), &[history[2].id()])
        .await
        .unwrap()
        .is_empty());
    // 别会话的 id 不会命中：范围包含会话归属。
    assert!(data
        .load_message_flags(&"s-flags".to_owned(), &[other[0].id()])
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn frozen_state_is_a_single_fact_read_for_restore_admission() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    let bytes = super::frozen("restore");
    data.save_new_session(&super::session("s-frozen", &cwd, &workspace, bytes.clone()))
        .await
        .unwrap();

    assert_eq!(
        data.load_frozen_state(&"s-frozen".to_owned())
            .await
            .unwrap(),
        FrozenState::Present(bytes),
        "恢复准入读取的是持久 frozen 原文，不依赖有效快照"
    );

    let missing = data
        .load_frozen_state(&"s-missing".to_owned())
        .await
        .unwrap_err();
    assert!(
        matches!(
            missing.kind(),
            peri_acp_types::session_resources::SessionResourceErrorKind::NotFound
        ),
        "不存在的会话是 NotFound，不是 LegacyAbsent：{missing:?}"
    );
}

#[path = "session_history_rewind_test.rs"]
mod rewind_tests;

#[tokio::test]
async fn load_active_snapshot_degrades_invalid_compact_order_to_canonical() {
    let (store, data, directory) = super::database().await;
    let workspace = super::workspace(&store, directory.path()).await;
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    data.save_new_session(&super::session(
        "s-bad-order",
        &cwd,
        &workspace,
        super::frozen("bad-order"),
    ))
    .await
    .unwrap();
    let history = super::payloads(2);
    data.append_history(&"s-bad-order".to_owned(), &history)
        .await
        .unwrap();
    let summary = BaseMessage::human("summary with broken anchor");
    let summary_id = summary.id();
    data.append_history(
        &"s-bad-order".to_owned(),
        &[PersistedPayload::Message(summary)],
    )
    .await
    .unwrap();
    let projection =
        serde_json::to_string(&peri_acp_types::projection::MessageProjectionDirective {
            policy_version: 3,
            compact_range: Some(Box::new(peri_acp_types::projection::CompactRange {
                source: None,
                after: Some(peri_acp_types::messages::MessageId::new()),
                prior_receipts: Vec::new(),
            })),
            ..Default::default()
        })
        .unwrap();
    sqlx::query("UPDATE messages SET projection = ?1 WHERE message_id = ?2")
        .bind(&projection)
        .bind(summary_id.as_uuid().to_string())
        .execute(&store.database.pool)
        .await
        .unwrap();

    let active = data
        .load_active_snapshot(&"s-bad-order".to_owned())
        .await
        .expect("损坏的 compact 顺序元数据不得阻止加载");
    assert_eq!(
        active
            .payloads
            .iter()
            .map(PersistedPayload::id)
            .collect::<Vec<_>>(),
        vec![history[0].id(), history[1].id(), summary_id],
        "读取降级保留 canonical 顺序"
    );
}
