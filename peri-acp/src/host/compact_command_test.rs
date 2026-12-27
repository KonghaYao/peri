//! 手动 compact 经 executor、Host 收尾及真实 ACP 通知的跨轮回归。
use crate::host::executor_flow_tests::compact_history_tests::SummaryModel;
use crate::host::executor_flow_tests::compact_history_tests::OLD;
use crate::host::executor_flow_tests::compact_history_tests::SUMMARY;
#[cfg(not(windows))]
use crate::host::executor_flow_tests::CancelGateModel;
use crate::host::executor_flow_tests::HomeGuard;
use crate::host::SharedSessions;
use crate::session::event_sink::TransportEventSink;
use crate::session::executor::PromptStopReason;
use crate::session::executor::SessionContext;
use crate::transport::mpsc;
use crate::transport::types::IncomingMessage;
use crate::transport::AcpTransport;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::PeriCaps;
#[cfg(not(windows))]
use peri_model::Model;
use serial_test::serial;
#[cfg(not(windows))]
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;

fn enable_compact_command(ctx: &mut SessionContext, model: Arc<dyn Model>) {
    let registry = Arc::new(crate::session::command::CommandRegistry::new());
    crate::session::command::register_builtins(&registry);
    ctx.command_lookup = Arc::new(move |text| registry.resolve(text));
    ctx.fresh_auxiliary_model = Some(Arc::new(move || model.clone()));
}

async fn run_manual_compact(ctx: SessionContext, sessions: SharedSessions) -> serde_json::Value {
    let (client, server) = mpsc::mpsc_transport_pair();
    let caps = Arc::new(dashmap::DashMap::new());
    caps.insert(ctx.session_id.clone(), PeriCaps::default());
    let mut turn = crate::host::executor_flow_tests::compact_history_tests::make_compact_turn(
        &ctx, &sessions, false,
    )
    .await;
    turn.content = MessageContent::text("/compact");
    turn.event_sink = Arc::new(TransportEventSink::new(Arc::new(server), caps));
    let result =
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx.clone(), turn)
            .await;
    assert!(!result.persistence_inconsistent);
    assert!(result.failure.is_none());
    if result.stop_reason == PromptStopReason::EndTurn {
        assert!(
            result.history_replaced_by_compaction,
            "成功命令必须确认摘要提交: ok={} stop={:?} failure={:?} messages={:?}",
            result.ok,
            result.stop_reason,
            result.failure,
            result
                .messages
                .iter()
                .map(|message| message.content())
                .collect::<Vec<_>>()
        );
    }
    let response = crate::host::prompt::finish_prompt_turn(
        &sessions,
        &ctx.session_id,
        false,
        result,
        ctx.session_resources.clone(),
    )
    .await
    .unwrap();
    // 使用真实 EventSink + MPSC wire，避免只在记录型 sink 上验证映射。
    loop {
        let notification = tokio::time::timeout(std::time::Duration::from_secs(5), client.recv())
            .await
            .unwrap()
            .unwrap();
        if let IncomingMessage::Notification { method, params } = notification {
            if method == "session/update"
                && params["update"]["sessionUpdate"] == "state_update"
                && params["update"]["state"] == "idle"
            {
                assert_eq!(params["sessionId"], ctx.session_id);
                assert_eq!(
                    params["update"]["stopReason"], response["stopReason"],
                    "done 通知与 AttemptResult 必须表达同一终态"
                );
                break;
            }
        }
    }
    response
}

/// [回归测试] Host 保存完整历史后，第二次命令不得拿它与 visible IDs 错配。
#[tokio::test]
#[serial]
async fn test_manual_compact_twice_through_host_preserves_canonical_history() {
    let dir = tempfile::tempdir().unwrap();
    let _home = HomeGuard::set(dir.path());
    let (mut ctx, store, sessions) =
        crate::host::executor_flow_tests::compact_history_tests::make_compact_context(
            &dir,
            Arc::new(SummaryModel),
        )
        .await;
    enable_compact_command(&mut ctx, Arc::new(SummaryModel));
    let original = store
        .load_payloads(ctx.thread_id.as_ref().unwrap())
        .await
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            run_manual_compact(ctx.clone(), sessions.clone()).await["stopReason"],
            "end_turn"
        );
    }
    assert_eq!(store.compact_commits.load(Ordering::SeqCst), 2);
    let snapshot = store
        .inner
        .load_session_snapshot(ctx.thread_id.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(snapshot.payloads.len(), original.len() + 2);
    for payload in original {
        assert!(snapshot.flags[&payload.id()].excluded);
        assert_eq!(
            snapshot
                .payloads
                .iter()
                .filter(|item| item.id() == payload.id())
                .count(),
            1
        );
    }
    crate::host::executor_flow_tests::compact_history_tests::assert_next_turn_sees_summary(
        ctx, &sessions,
    )
    .await;
}

/// [回归测试] 自动 Full 与手动 Full 共用 canonical 历史，下一轮 Reason 不复活旧原文。
#[tokio::test]
#[serial]
async fn test_auto_full_then_manual_compact_through_host() {
    let dir = tempfile::tempdir().unwrap();
    let _home = HomeGuard::set(dir.path());
    let (mut ctx, store, sessions) =
        crate::host::executor_flow_tests::compact_history_tests::make_compact_context(
            &dir,
            Arc::new(SummaryModel),
        )
        .await;
    enable_compact_command(&mut ctx, Arc::new(SummaryModel));
    let turn = crate::host::executor_flow_tests::compact_history_tests::make_compact_turn(
        &ctx, &sessions, true,
    )
    .await;
    let result =
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx.clone(), turn)
            .await;
    assert!(result.history_replaced_by_compaction);
    crate::host::prompt::finish_prompt_turn(
        &sessions,
        &ctx.session_id,
        false,
        result,
        ctx.session_resources.clone(),
    )
    .await
    .unwrap();
    run_manual_compact(ctx.clone(), sessions.clone()).await;
    assert_eq!(store.compact_commits.load(Ordering::SeqCst), 2);
    crate::host::executor_flow_tests::compact_history_tests::assert_next_turn_sees_summary(
        ctx, &sessions,
    )
    .await;
}

/// [回归测试] 新连接冷读 canonical payload 和 flags 后，手动 compact 仍然可用。
#[tokio::test]
#[serial]
async fn test_cold_snapshot_then_manual_compact_through_host() {
    let dir = tempfile::tempdir().unwrap();
    let _home = HomeGuard::set(dir.path());
    let (mut ctx, store, sessions) =
        crate::host::executor_flow_tests::compact_history_tests::make_compact_context(
            &dir,
            Arc::new(SummaryModel),
        )
        .await;
    enable_compact_command(&mut ctx, Arc::new(SummaryModel));
    run_manual_compact(ctx.clone(), sessions.clone()).await;
    drop(sessions);
    let reader = peri_resources::sessions::SessionResourcesImpl::open_existing_read_only(
        dir.path().join("compact-history.db"),
    )
    .await
    .unwrap();
    let snapshot = reader
        .load_session_snapshot(ctx.thread_id.as_ref().unwrap())
        .await
        .unwrap();
    assert!(snapshot.flags.values().any(|flags| flags.excluded));
    // 热态只持有有效集合（excluded 原文留在 canonical 存储）：用 active 快照
    // 重建 Host，和 session/resume 的冷恢复一致。
    let active = reader
        .load_active_snapshot(ctx.thread_id.as_ref().unwrap())
        .await
        .unwrap();
    let restored = crate::host::executor_flow_tests::compact_history_tests::make_host_sessions(
        &ctx,
        active.payloads,
    );
    run_manual_compact(ctx.clone(), restored.clone()).await;
    assert_eq!(store.compact_commits.load(Ordering::SeqCst), 2);
    crate::host::executor_flow_tests::compact_history_tests::assert_next_turn_sees_summary(
        ctx, &restored,
    )
    .await;
}

/// [回归测试] 手动摘要模型正在生成时取消，wire 必须 cancelled，且未提交原文保留。
#[tokio::test]
#[serial]
async fn test_manual_compact_model_cancel_has_consistent_wire_and_preserves_history() {
    let dir = tempfile::tempdir().unwrap();
    let _home = HomeGuard::set(dir.path());
    let (mut ctx, store, sessions) =
        crate::host::executor_flow_tests::compact_history_tests::make_compact_context(
            &dir,
            Arc::new(SummaryModel),
        )
        .await;
    let (entered, ready) = tokio::sync::oneshot::channel();
    enable_compact_command(
        &mut ctx,
        Arc::new(CancelGateModel {
            entered: Mutex::new(Some(entered)),
        }),
    );
    let before = store
        .load_payloads(ctx.thread_id.as_ref().unwrap())
        .await
        .unwrap();
    let task = tokio::spawn(run_manual_compact(ctx.clone(), sessions.clone()));
    tokio::time::timeout(std::time::Duration::from_secs(5), ready)
        .await
        .unwrap()
        .unwrap();
    ctx.cancel.cancel();
    let response = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response["stopReason"], "cancelled");
    assert_eq!(store.compact_commits.load(Ordering::SeqCst), 0);
    let after = store
        .load_payloads(ctx.thread_id.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(
        after.iter().map(PersistedPayload::id).collect::<Vec<_>>(),
        before.iter().map(PersistedPayload::id).collect::<Vec<_>>()
    );
    assert!(sessions.lock().await[&ctx.session_id]
        .cancel_token
        .is_none());
}

/// [S1 原生复现] Full 提交后 Host 只采纳有效集合，对象级快照下降。
///
/// 真实临时 SQLite + 受控摘要模型；断言不依赖 RSS，也不承诺固定降幅。
#[tokio::test]
#[serial]
async fn test_finish_prompt_turn_adopts_only_active_set_and_reports_memory_shrink() {
    let dir = tempfile::tempdir().unwrap();
    let _home = HomeGuard::set(dir.path());
    let (mut ctx, store, sessions) =
        crate::host::executor_flow_tests::compact_history_tests::make_compact_context(
            &dir,
            Arc::new(SummaryModel),
        )
        .await;
    enable_compact_command(&mut ctx, Arc::new(SummaryModel));
    let thread_id = ctx.thread_id.clone().unwrap();

    // 扩大归档正文，使“摘要取代旧正文”的字节变化可观测；不改变 compact 语义。
    let extra: Vec<PersistedPayload> = (0..32)
        .map(|index| {
            PersistedPayload::Message(BaseMessage::human(format!(
                "OLD-EXTRA-{index:02}-{}",
                "z".repeat(512)
            )))
        })
        .collect();
    store.append_history(&thread_id, &extra).await.unwrap();
    {
        let mut sessions = sessions.lock().await;
        sessions
            .get_mut(&ctx.session_id)
            .unwrap()
            .history_payloads
            .extend(extra);
    }

    let before = {
        let sessions = sessions.lock().await;
        sessions[&ctx.session_id].history_memory_snapshot()
    };
    let response = run_manual_compact(ctx.clone(), sessions.clone()).await;
    assert_eq!(response["stopReason"], "end_turn");
    let after = {
        let sessions = sessions.lock().await;
        sessions[&ctx.session_id].history_memory_snapshot()
    };
    println!("Host adopt T1=[{before:?}] T2=[{after:?}]");

    // Host 旧正文副本被有效集合替换：条目、正文与容器槽位都下降。
    assert!(after.entries < before.entries);
    assert!(after.bytes.body < before.bytes.body);
    assert!(after.container_bytes < before.container_bytes);

    // Host 热态与存储的 active 快照逐 id 一致。
    let active = store.inner.load_active_snapshot(&thread_id).await.unwrap();
    assert_eq!(after.entries, active.payloads.len());
    let sessions = sessions.lock().await;
    let host = &sessions[&ctx.session_id];
    assert_eq!(
        host.context_ownership,
        crate::host::ContextOwnership::Resident
    );
    assert_eq!(
        host.history_payloads
            .iter()
            .map(PersistedPayload::id)
            .collect::<Vec<_>>(),
        active
            .payloads
            .iter()
            .map(PersistedPayload::id)
            .collect::<Vec<_>>()
    );
    let host_text = host
        .effective_messages()
        .iter()
        .map(|message| message.content())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(host_text.contains(SUMMARY), "Host 必须持有已提交摘要");
    assert!(!host_text.contains(OLD), "Host 不得继续持有被排除正文");
    drop(sessions);

    // 权威存储仍保留归档正文：释放的是热态副本。
    let stored = store.load_payloads(&thread_id).await.unwrap();
    assert!(stored
        .iter()
        .filter_map(PersistedPayload::as_message)
        .any(|message| message.content() == OLD));
}

/// Full compact 的 checkpoint/tail 只能来自 durable commit 之后的存储事实。
#[tokio::test]
#[serial]
async fn test_manual_compact_publishes_history_window_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let _home = HomeGuard::set(dir.path());
    let (mut ctx, store, sessions) =
        crate::host::executor_flow_tests::compact_history_tests::make_compact_context(
            &dir,
            Arc::new(SummaryModel),
        )
        .await;
    enable_compact_command(&mut ctx, Arc::new(SummaryModel));

    run_manual_compact(ctx.clone(), sessions.clone()).await;

    let thread_id = ctx
        .thread_id
        .clone()
        .expect("compact fixture binds a thread");
    let snapshot = store.inner.load_session_snapshot(&thread_id).await.unwrap();
    let summary = snapshot
        .payloads
        .iter()
        .find(|payload| {
            payload
                .as_message()
                .is_some_and(|message| message.content().contains(SUMMARY))
        })
        .expect("durable compact must append the summary payload");
    let expected =
        peri_acp_types::history_window::HistoryEntryId::new(&thread_id, summary.id()).encode();

    let states = sessions.lock().await;
    let state = states.get(&ctx.session_id).expect("session remains live");
    assert_eq!(
        state.history_window.checkpoint_id.as_deref(),
        Some(expected.as_str()),
        "checkpointId must be the durable summary entry identity"
    );
    assert_eq!(
        state.history_window.summary_entry_id.as_deref(),
        Some(expected.as_str())
    );
    assert!(
        state.history_window.committed_tail.is_some(),
        "compact must publish a committed tail"
    );
}

#[derive(Default)]
struct InstructionPoolFixture {
    input: Mutex<Option<peri_acp_types::workspace_resources::ProjectInstructionSnapshot>>,
    persisted: Mutex<Option<String>>,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl peri_acp_types::ports::McpPoolPort for InstructionPoolFixture {
    async fn read_compact_inputs(
        &self,
        _session_id: &str,
        _sections: &std::collections::HashSet<String>,
    ) -> Result<
        (
            peri_acp_types::workspace_resources::ProjectInstructionSnapshot,
            std::collections::HashMap<String, String>,
        ),
        String,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok((
            self.input
                .lock()
                .unwrap()
                .clone()
                .ok_or("fixture read error")?,
            Default::default(),
        ))
    }

    async fn shutdown(&self) -> peri_acp_types::ports::McpPoolShutdownReport {
        peri_acp_types::ports::McpPoolShutdownReport::Complete {
            settled_services: 0,
            failed_services: 0,
        }
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({})
    }
}

#[tokio::test]
#[serial]
async fn full_compact_replaces_what_the_first_reason_actually_reads() {
    use crate::host::executor_flow_tests::CapturePromptModel;
    use peri_acp_types::workspace_resources::ProjectInstructionSnapshot;
    use peri_model::ModelMessage;

    let dir = tempfile::tempdir().unwrap();
    let _home = HomeGuard::set(dir.path());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(CapturePromptModel {
        requests: requests.clone(),
    });
    let (mut ctx, store, sessions) = super::make_compact_context(&dir, model).await;
    enable_compact_command(&mut ctx, Arc::new(SummaryModel));
    let pool = Arc::new(InstructionPoolFixture::default());
    ctx.mcp_pool = Some(pool.clone());
    {
        use peri_acp_types::meta_harness::ChainSlot;
        let mut by_id = sessions.lock().await;
        let state = by_id.get_mut(&ctx.session_id).unwrap();
        let frozen = state.frozen.as_ref().unwrap();
        let mut projected = frozen.v2_frozen().clone();
        // These unrelated slots need a concrete McpClientPool. This fixture
        // mocks only the instruction port; the real builtin provider is tested
        // separately. AgentsMd and the production model bridge stay enabled.
        projected.meta_harness.disabled_middlewares.extend(
            [
                ChainSlot::Mcp,
                ChainSlot::SubAgent,
                ChainSlot::AtMention,
                ChainSlot::Image,
                ChainSlot::GitAttribution,
            ]
            .into_iter()
            .map(ChainSlot::name)
            .map(str::to_owned),
        );
        let mut old = crate::session::executor::FrozenSessionData::from_frozen_parts(
            projected,
            frozen.claude_local_md().map(Arc::from),
        );
        let sessions = sessions.clone();
        let id = ctx.session_id.clone();
        let pool = pool.clone();
        old.refresh = Some(peri_agent::session::exec::executor::FrozenRefresh(
            Arc::new(move || {
                let (sessions, id, pool) = (sessions.clone(), id.clone(), pool.clone());
                Box::pin(async move {
                    use peri_acp_types::ports::McpPoolPort;
                    let (docs, _) = pool.read_compact_inputs(&id, &Default::default()).await?;
                    let mut states = sessions.lock().await;
                    let state = states.get_mut(&id).unwrap();
                    let mut updated = state.frozen.clone().unwrap();
                    let mut context = updated.v2_frozen().clone();
                    context.claude_md = docs.main.map(Arc::from).unwrap_or_default();
                    context.system_prompt = Arc::from("BASE_REFRESHED_SYSTEM_SENTINEL");
                    context.environment_prompt = Some(Arc::from("NEW_ENV_SENTINEL"));
                    context.skill_summary = Arc::from("NEW_SKILL_SENTINEL");
                    let mut next = crate::session::executor::FrozenSessionData::from_frozen_parts(
                        context,
                        docs.local.map(Arc::from),
                    );
                    *pool.persisted.lock().unwrap() = Some(
                        crate::session::frozen_snapshot::encode_frozen_snapshot(&next).unwrap(),
                    );
                    next.refresh = updated.refresh.take();
                    state.frozen = Some(next.clone());
                    next.refresh = None;
                    Ok(next)
                })
            }),
        ));
        state.frozen = Some(old);
    }

    async fn run_reason(ctx: SessionContext, sessions: &SharedSessions, force_full: bool) {
        let turn = super::make_compact_turn(&ctx, sessions, force_full).await;
        let result = crate::host::executor_flow_tests::execution_fixture::run_session_loop(
            ctx.clone(),
            turn,
        )
        .await;
        assert!(result.ok, "{:?}", result.failure);
        assert_eq!(result.history_replaced_by_compaction, force_full);
        crate::host::prompt::finish_prompt_turn(
            sessions,
            &ctx.session_id,
            false,
            result,
            ctx.session_resources.clone(),
        )
        .await
        .unwrap();
    }

    let system = || {
        requests
            .lock()
            .unwrap()
            .last()
            .expect("a real Reason model request")
            .messages
            .iter()
            .filter_map(ModelMessage::text_content)
            .collect::<Vec<_>>()
            .join("\n")
    };

    *pool.input.lock().unwrap() = Some(ProjectInstructionSnapshot {
        main: Some("PROJECT_AFTER_MANUAL_100".into()),
        local: None,
    });
    run_reason(ctx.clone(), &sessions, false).await;
    assert_eq!(pool.calls.load(Ordering::SeqCst), 0);
    assert!(system().contains("FROZEN_CLAUDE_SENTINEL"));
    run_manual_compact(ctx.clone(), sessions.clone()).await;
    assert_eq!(store.compact_commits.load(Ordering::SeqCst), 1);
    assert_eq!(pool.calls.load(Ordering::SeqCst), 1);
    run_reason(ctx.clone(), &sessions, false).await;
    assert!(system().contains("PROJECT_AFTER_MANUAL_100"));
    assert!(!system().contains("FROZEN_CLAUDE_SENTINEL"));

    // A transport/provider error keeps the previous project contribution.
    *pool.input.lock().unwrap() = None;
    run_reason(ctx.clone(), &sessions, true).await;
    assert_eq!(pool.calls.load(Ordering::SeqCst), 2);
    assert!(system().contains("PROJECT_AFTER_MANUAL_100"));

    // An explicitly empty successful snapshot is deletion. The very first
    // model request of the compacting turn must see it, with the base intact.
    *pool.input.lock().unwrap() = Some(ProjectInstructionSnapshot {
        main: None,
        local: None,
    });
    run_reason(ctx.clone(), &sessions, true).await;
    assert_eq!(pool.calls.load(Ordering::SeqCst), 3);
    assert!(!system().contains("PROJECT_AFTER_MANUAL_100"));
    assert!(!system().contains("FROZEN_CLAUDE_SENTINEL"));
    assert!(system().contains("BASE_REFRESHED_SYSTEM_SENTINEL"));
    assert!(system().contains("NEW_ENV_SENTINEL"));
    // 夹具关闭 MCP，不能因刷新而重新开放技能工具面。
    assert!(!system().contains("NEW_SKILL_SENTINEL"));
    assert_eq!(
        sessions.lock().await[&ctx.session_id]
            .frozen
            .as_ref()
            .unwrap()
            .skill_summary(),
        Some("NEW_SKILL_SENTINEL")
    );
    let cold = crate::session::frozen_snapshot::decode_frozen_snapshot(
        pool.persisted.lock().unwrap().as_deref().unwrap(),
    )
    .unwrap();
    assert!(cold.claude_md().is_none());
    sessions
        .lock()
        .await
        .get_mut(&ctx.session_id)
        .unwrap()
        .frozen = Some(cold);
    let cold_pool = Arc::new(InstructionPoolFixture::default());
    ctx.mcp_pool = Some(cold_pool.clone());
    run_reason(ctx.clone(), &sessions, false).await;
    assert!(!system().contains("FROZEN_CLAUDE_SENTINEL"));
    assert!(system().contains("BASE_REFRESHED_SYSTEM_SENTINEL"));

    // ACP-restored hidden children enter through the main assembler. Exercise
    // the production projection that restrict_restored_child applies after it
    // verifies hidden + parent metadata, not an arbitrary title or role name.
    {
        let mut by_id = sessions.lock().await;
        let state = by_id.get_mut(&ctx.session_id).unwrap();
        let projected = crate::session::restored_child_context(state.frozen.as_ref().unwrap());
        state.frozen = Some(projected);
    }
    *cold_pool.input.lock().unwrap() = Some(ProjectInstructionSnapshot {
        main: Some("MUST_NOT_REFRESH_HIDDEN_CHILD".into()),
        local: None,
    });
    assert_eq!(
        run_manual_compact(ctx.clone(), sessions.clone()).await["stopReason"],
        "end_turn"
    );
    run_reason(ctx, &sessions, true).await;
    assert_eq!(cold_pool.calls.load(Ordering::SeqCst), 0);
    assert!(!system().contains("FROZEN_CLAUDE_SENTINEL"));
    assert!(system().contains("BASE_REFRESHED_SYSTEM_SENTINEL"));
    assert!(!system().contains("MUST_NOT_REFRESH_HIDDEN_CHILD"));
}
