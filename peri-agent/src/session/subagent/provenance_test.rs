//! Real SQLite spawn/compact/reopen/resume regression for read-only inherited history.

use crate::agent::compact_v2::CompactConfig;
use crate::messages::BaseMessage;
use crate::messages::MessageId;
use crate::messages::ToolCallRequest;
use crate::session::subagent::tests::EchoLLM;
use crate::session::subagent::tests::EmptyChainAssembler;
use crate::session::subagent::tests::RecordingLLM;
use crate::session::subagent::ForkDirectiveKind;
use crate::session::subagent::SessionFactory;
use crate::session::subagent::SubagentCancelPolicy;
use crate::session::subagent::SubagentSpawnConfig;
use crate::session::FrozenContext;
use crate::session::Session;

use peri_acp_types::projection::{
    MessageProjectionDirective, ProjectionAction, ProjectionActionEntry, ProjectionTarget,
};
use peri_acp_types::session_resources::{SessionResources, SessionStoreShutdownPort};
use peri_acp_types::store::PersistedPayload;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

// The provenance scenario retains lossy directives and therefore grants recovery
// explicitly, just as the production permission-filtered tool catalog must.
struct RecoveryTool;
#[async_trait::async_trait]
impl crate::tools::BaseTool for RecoveryTool {
    fn name(&self) -> &str {
        "ReadContextArchive"
    }
    fn description(&self) -> &str {
        "fixture archive recovery"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    fn is_direct(&self) -> bool {
        true
    }
    fn context_retention(&self) -> crate::tools::ContextRetention {
        crate::tools::ContextRetention::ArchiveRead
    }
    async fn invoke(
        &self,
        _: serde_json::Value,
        _: crate::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        panic!("provenance fixture must not execute recovery")
    }
}

struct SummaryModel;
#[async_trait::async_trait]
impl peri_model::Model for SummaryModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities {
            supports_tools: false,
            supports_reasoning: false,
            supports_vision: false,
            supports_streaming: false,
        }
    }
    async fn stream(
        &self,
        _: peri_model::ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        Err(peri_model::ModelError::cancelled())
    }
    async fn complete(
        &self,
        _: peri_model::ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelResponse> {
        peri_model::ModelResponse::try_new(
            peri_model::ModelMessage::assistant_text("<summary>child durable summary</summary>"),
            peri_model::StopReason::EndTurn,
            None,
            None,
        )
    }
}

fn directive(id: MessageId) -> MessageProjectionDirective {
    MessageProjectionDirective {
        policy_version: crate::agent::compact_v2::PROJECTION_POLICY_VERSION,
        entries: vec![ProjectionActionEntry {
            message_id: id,
            target: ProjectionTarget::Message,
            action: ProjectionAction::CompactToolResult {
                keep_head: 50,
                keep_tail: 20,
                preserve_recovery_handle: false,
            },
        }],
        superseded_by: None,
        ..Default::default()
    }
}

fn spawn_config(
    store: Arc<dyn SessionResources>,
    messages: Vec<BaseMessage>,
    cwd: &str,
) -> SubagentSpawnConfig {
    SubagentSpawnConfig {
        agent_name: "snapshot-child".into(),
        prompt: "child prompt".into(),
        parent_messages: messages,
        cancel_policy: SubagentCancelPolicy::Independent,
        max_iterations: 10,
        fork_directive_kind: Some(ForkDirectiveKind::Fork),
        skill_names: vec![],
        llm: crate::session::test_resources::mock::model::fixture_source(
            std::sync::Arc::new(EchoLLM),
            "fixture-scripted",
        ),
        chain_assembler: Arc::new(EmptyChainAssembler),
        tools: vec![Arc::new(RecoveryTool)],
        tool_filter: Arc::new(|_| true),
        system_prompt: None,
        tool_invocation_resolver: None,
        compact_config: None,
        context_budget: None,
        compact_llm: None,
        session_resources: Some(store),
        event_handler: None,
        bg_event_sender: None,
        task_manager: Some(Arc::new(crate::agent::async_tasks::TaskManager::new())),
        on_bg_complete: None,
        langfuse_bridge: None,
        on_subagent_start: None,
        on_subagent_stop: None,
        register_runtime: None,
        deregister_runtime: None,
        parent_agent_id: None,
        parent_tool_call_id: None,
        cancel_token: None,
        cwd: Some(cwd.into()),
        parent_thread_id: None,
        frozen_claude_md: None,
        frozen_claude_local_md: None,
        frozen_skill_summary: None,
        frozen_date: None,
    }
}

async fn compact(session: &Arc<Session>, _cwd: &str) {
    // Add a self-contained eligible unit. Inherited and historically projected
    // tool results must stay under their original owners.
    let shared = session.transcript();
    let mut transcript = std::mem::take(&mut *shared.write());
    let old = transcript.append(BaseMessage::ai("old working notes ".repeat(512)));
    let config = CompactConfig::default();
    let tools = Default::default();
    let (segment, messages) = crate::agent::compact_v2::selection::Segment::capture(
        &transcript,
        &config,
        &tools,
        u64::MAX,
        0,
        0,
    )
    .unwrap()
    .unwrap();
    assert!(messages.iter().any(|m| m.id() == old));
    let summary = crate::agent::compact_v2::generation::generate(
        messages,
        &SummaryModel,
        &config,
        crate::agent::compact_v2::generation::SummaryWindow::default(),
    )
    .await
    .unwrap();
    let (change, _) = segment
        .prepare(&transcript, &config, &tools, &summary)
        .unwrap();
    transcript
        .commit_compaction_lifecycle(change)
        .await
        .unwrap();
    assert!(transcript.get(old).is_none());
    *shared.write() = transcript;
}

async fn flush_session(session: &Arc<Session>) {
    let arc = session.transcript();
    let transcript = std::mem::take(&mut *arc.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    *arc.write() = transcript;
}

/// [回归测试] 原 parent ID 不得 append 成 child own；父 Full 之后冷恢复仍使用 spawn 时的父投影。
#[tokio::test]
async fn test_sqlite_subagent_resume_preserves_inherited_projections() {
    let repo = crate::session::test_resources::git_repository();
    let db = tempfile::tempdir().expect("the temporary test directory must be available");
    let db_path = db.path().join("provenance.db");
    // 真门面（真 SQLite）：绑定、frozen 原字节与继承区都来自真实实现，
    // 冷重开是同一库文件的第二个句柄——不是另一个空替身。
    let resources = peri_resources::Resources::open_with(Some(db_path.clone()))
        .await
        .expect("the open with fixture result is required for this assertion");
    let (store, shutdown) = resources.into_parts();
    let workspace = store
        .resolve_workspace(repo.path())
        .await
        .expect("the resolve workspace fixture result is required for this assertion");
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    let parent_id =
        crate::session::subagent::tests::create_bound_root(&store, &workspace, None).await;
    let parent = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder().build(),
        Some(parent_id.clone()),
    );
    let parent_hidden = BaseMessage::human("old parent excluded");
    let parent_tool = BaseMessage::tool_result("parent-bash", "parent-output-".repeat(1_000));
    let parent_messages = vec![
        parent_hidden.clone(),
        BaseMessage::human("parent question"),
        BaseMessage::ai_with_tool_calls(
            "parent tool",
            vec![ToolCallRequest::new(
                "parent-bash",
                "Bash",
                serde_json::json!({"command":"fixture"}),
            )],
        ),
        parent_tool.clone(),
    ];
    {
        let arc = parent.transcript();
        let mut transcript = crate::session::transcript::MessageTranscript::new()
            .with_persistence(store.clone(), parent_id.clone());
        for message in &parent_messages {
            transcript.append(message.clone());
        }
        transcript.set_excluded(parent_hidden.id(), true);
        transcript.set_flags_projection(parent_tool.id(), directive(parent_tool.id()));
        transcript
            .flush_persistence()
            .await
            .expect("the flush persistence fixture result is required for this assertion");
        *arc.write() = transcript;
    }
    let config = spawn_config(store.clone(), parent_messages.clone(), &cwd);
    let spawned = SessionFactory::spawn_subagent(Some(&parent), config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    // 后台执行完成后再接管 transcript：spawn 返回时子会话仍可能持有写者。
    crate::session::subagent::tests::wait_status_settled(&*store, &spawned.child_thread_id).await;
    let child_id = spawned.child_thread_id.clone();
    assert_eq!(
        spawned.session.transcript().read().ancestor_len(),
        parent_messages.len()
    );
    // [M03 回归] snapshot 锚点仍在父消息尾部；inherited 逐条保持原 ID 顺序。
    let snapshot_tail = parent_messages
        .last()
        .expect("parent messages last fixture must contain the expected element")
        .id()
        .as_uuid()
        .to_string();
    let child_meta = store
        .load_session_meta(&child_id)
        .await
        .expect("the load session meta fixture result is required for this assertion");
    assert_eq!(
        child_meta.snapshot_at_message_id.as_deref(),
        Some(snapshot_tail.as_str()),
        "fork child 的 snapshot_at_message_id 必须指向父消息尾"
    );
    let child_snapshot = store
        .load_session_snapshot(&child_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    let inherited_ids = child_snapshot
        .inherited
        .payloads
        .iter()
        .map(PersistedPayload::id)
        .collect::<Vec<_>>();
    let expected_ids = parent_messages
        .iter()
        .map(BaseMessage::id)
        .collect::<Vec<_>>();
    assert_eq!(
        inherited_ids, expected_ids,
        "inherited payload 必须保持父消息的 ID 与顺序"
    );
    compact(&spawned.session, &cwd).await;
    let own_tool = BaseMessage::tool_result("child-bash", "child-output-".repeat(1_000));
    {
        let arc = spawned.session.transcript();
        let mut transcript = std::mem::take(&mut *arc.write());
        transcript.append(BaseMessage::human("child inspection"));
        transcript.append(BaseMessage::ai_with_tool_calls(
            "child tool",
            vec![ToolCallRequest::new(
                "child-bash",
                "Bash",
                serde_json::json!({"command":"fixture"}),
            )],
        ));
        transcript.append(own_tool.clone());
        // Persisted own directives stay independent of the inherited parent's flags.
        // Cold history alone is no longer exposure evidence for new Micro planning.
        transcript.set_flags_projection(own_tool.id(), directive(own_tool.id()));
        assert!(transcript.flags(own_tool.id()).truncated);
        transcript
            .flush_persistence()
            .await
            .expect("the flush persistence fixture result is required for this assertion");
        transcript.shutdown_persistence();
        *arc.write() = transcript;
    }
    let child_flags = store
        .load_session_snapshot(&child_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion")
        .flags;
    // 排除标记属于父消息，持久化在继承区；own flags 只保留子消息自己的指令。
    let child_inherited_flags = store
        .load_session_snapshot(&child_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion")
        .inherited
        .flags;
    assert!(child_inherited_flags.values().any(|flags| flags.excluded));
    assert!(child_flags[&own_tool.id()].truncated);
    assert!(parent_messages
        .iter()
        .all(|message| !child_flags.contains_key(&message.id())));
    let own_ids = store
        .load_session_snapshot(&child_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion")
        .payloads
        .iter()
        .map(PersistedPayload::id)
        .collect::<Vec<_>>();
    assert!(parent_messages
        .iter()
        .all(|message| !own_ids.contains(&message.id())));
    let parent_flags_before = store
        .load_session_snapshot(&parent_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion")
        .flags;
    assert_eq!(
        parent_flags_before[&parent_tool.id()].projection,
        Some(directive(parent_tool.id()))
    );
    compact(&parent, &cwd).await;
    assert!(
        !store
            .load_session_snapshot(&parent_id)
            .await
            .expect("the load session snapshot fixture result is required for this assertion")
            .flags[&parent_tool.id()]
            .excluded
    );
    parent.transcript().read().shutdown_persistence();
    drop(spawned);
    // 关闭走部署关闭权（业务句柄没有全局关闭；这里与部署装配同形）。
    shutdown
        .shutdown()
        .await
        .expect("the shutdown fixture result is required for this assertion");
    let reopened_resources = peri_resources::Resources::open_with(Some(db_path.clone()))
        .await
        .expect("the open with fixture result is required for this assertion");
    let (reopened, reopened_shutdown) = reopened_resources.into_parts();
    let recording = RecordingLLM::new();
    let received = recording.received.clone();
    let mut config = crate::session::subagent::tests::resume_config_with(
        Arc::clone(&reopened),
        child_id.clone(),
        crate::session::test_resources::mock::model::fixture_source(
            std::sync::Arc::new(recording),
            "fixture-scripted",
        ),
        Some(Arc::new(crate::agent::async_tasks::TaskManager::new())),
        None,
    );
    config.tools.push(Arc::new(RecoveryTool));
    let resumed = SessionFactory::resume_subagent(Some(&parent), config)
        .await
        .expect("the resume subagent fixture result is required for this assertion");
    crate::session::subagent::tests::wait_status_settled(&*reopened, &child_id).await;
    let archived_ids = {
        let arc = resumed.session.transcript();
        let transcript = arc.read();
        assert_eq!(transcript.ancestor_len(), parent_messages.len());
        assert!(
            !transcript.flags(parent_tool.id()).excluded,
            "父 Full 不能污染 child 冻结 snapshot"
        );
        assert_eq!(
            transcript.flags(parent_tool.id()).projection,
            Some(directive(parent_tool.id()))
        );
        // 冷恢复只重建有效视图：有效 own 条目的标记必须逐项还原。
        let paired_items = child_flags.iter().filter(|(_, flags)| !flags.excluded);
        for (id, flags) in paired_items {
            assert_eq!(
                transcript.flags(*id),
                *flags,
                "当前 child own flags 必须恢复"
            );
        }
        // 已被 child Full 排除的 own 条目不属于有效视图：恢复不得把正文或标记带回热态
        // （排除标记本身也不在有效集合里）。
        let archived_ids = child_flags
            .iter()
            .filter(|(_, flags)| flags.excluded)
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in &archived_ids {
            assert!(
                transcript.get(*id).is_none(),
                "已排除 own 条目不得回到有效视图"
            );
            assert!(
                !transcript.flags(*id).excluded,
                "有效视图不携带归档条目的排除标记"
            );
        }
        archived_ids
    };
    {
        // 归档原文仍在存储里可读：收缩是「不再由核心热态持有」，不是物理删除。
        let archived = reopened
            .load_session_history(&peri_acp_types::thread::ThreadId::from(child_id.clone()))
            .await
            .expect("the load session history fixture result is required for this assertion");
        let archived = archived
            .iter()
            .map(PersistedPayload::id)
            .collect::<Vec<_>>();
        for id in &archived_ids {
            assert!(archived.contains(id), "已排除 own 原文必须仍可从存储读取");
        }
    }
    {
        let requests = received.read();
        let request = &requests[0];
        assert!(request
            .iter()
            .any(|message| message.content().contains("child durable summary")));
        // Model 请求面不含 transcript message id：按内容锚定同一批消息
        // （parent_tool / own_tool 各自带唯一前缀标记）。
        assert!(request
            .iter()
            .all(|message| !message.content().contains("old parent excluded")));
        let parent_view = request
            .iter()
            .find(|message| message.content().contains("parent-output-"))
            .expect("frozen ancestor projection must be present");
        let own_view = request
            .iter()
            .find(|message| message.content().contains("child-output-"))
            .expect("child own projection must be present");
        assert!(
            parent_view.content().len() < 500,
            "冻结的 ancestor projection 必须仍渲染"
        );
        assert!(own_view.content().len() < own_tool.content().len());
    }
    flush_session(&resumed.session).await;
    resumed.session.transcript().read().shutdown_persistence();
    drop(resumed);
    reopened_shutdown
        .shutdown()
        .await
        .expect("the shutdown fixture result is required for this assertion");
}

#[tokio::test]
async fn nested_fork_keeps_only_flags_for_inherited_messages() {
    use crate::messages::ContentBlock;
    use peri_acp_types::session_resources::ChildSnapshot;
    use peri_acp_types::store::{InheritedContext, MessageFlags};
    use peri_acp_types::thread::AgentStatus;

    let repo = crate::session::test_resources::git_repository();
    let db = tempfile::tempdir().expect("temporary session directory");
    let resources = peri_resources::Resources::open_with(Some(db.path().join("nested.db")))
        .await
        .expect("temporary session store");
    let (store, shutdown) = resources.into_parts();
    let workspace = store
        .resolve_workspace(repo.path())
        .await
        .expect("workspace");
    let root = super::create_bound_root(&store, &workspace, None).await;
    let mut target = super::bound_session(&store, &workspace, None, Some(root.clone()));
    target.meta.hidden = true;
    let parent_id = target.thread_id.clone();
    let hidden = BaseMessage::human(vec![ContentBlock::image_base64("image/png", "AAAA")]);
    let call = BaseMessage::ai_with_tool_calls(
        "tool",
        vec![ToolCallRequest::new(
            "nested-bash",
            "Bash",
            serde_json::json!({"command":"fixture"}),
        )],
    );
    let visible = BaseMessage::tool_result("nested-bash", "parent-output-".repeat(1_000));
    let mut inherited = InheritedContext::default();
    inherited.flags.insert(
        hidden.id(),
        MessageFlags {
            excluded: true,
            ..Default::default()
        },
    );
    inherited.flags.insert(
        visible.id(),
        MessageFlags {
            truncated: true,
            projection: Some(directive(visible.id())),
            ..Default::default()
        },
    );
    inherited.payloads = vec![
        PersistedPayload::Message(hidden),
        PersistedPayload::Message(call.clone()),
        PersistedPayload::Message(visible.clone()),
    ];
    store
        .save_child(&ChildSnapshot {
            target,
            parent_id: root.clone(),
            root_id: root,
            inherited,
        })
        .await
        .expect("parent with an excluded ancestor");
    let cwd = workspace.cwd.to_string_lossy().into_owned();
    let parent = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder().build(),
        Some(parent_id),
    );
    let config = spawn_config(store.clone(), vec![call, visible.clone()], &cwd);
    let child = SessionFactory::spawn_subagent(Some(&parent), config)
        .await
        .expect("the omitted image must not leave a dangling flag");
    super::wait_status_settled(&*store, &child.child_thread_id).await;
    let saved = store
        .load_session_snapshot(&child.child_thread_id)
        .await
        .expect("the nested fork must round-trip");
    assert_eq!(
        saved.meta.agent_status,
        AgentStatus::Done,
        "{:?}",
        saved.meta
    );
    assert_eq!(saved.inherited.payloads.len(), 2);
    assert_eq!(saved.inherited.payloads[1].id(), visible.id());
    assert_eq!(saved.inherited.flags.len(), 1);
    let flags = &saved.inherited.flags[&visible.id()];
    assert!(flags.truncated);
    assert_eq!(flags.projection, Some(directive(visible.id())));
    child.session.transcript().read().shutdown_persistence();
    drop(child);
    drop(store);
    shutdown.shutdown().await.expect("close temporary store");
}
