//! H1/H2 子侧最终请求（**Agent factory / bridge 层**）验收。
//!
//! 覆盖范围：`SubagentSpawnConfig` → `build_subagent_session_v2` →
//! `AgentModelBridge`（生产装配函数与真实 bridge 组合），用 mock `Model`
//! 捕获真实 `ModelRequest`，断言最终请求面（system + messages）：
//! 子身份（子能力投影）恰一次、不含父冻结字节；贡献（`before_agent` 后填充）
//! 恰一次并经统一组合权威合并；定义型 / fork / live resume 共用同一装配点。
//!
//! **不覆盖**（不得据此宣称 H2 全完成）：ACP 端到端与真实 middlewares 生产
//! 链（`build_subagent_middlewares` / AgentsMd / Skills / ToolSearch + 能力
//! 投影）、后台路径的注册/收尾与冷恢复。本文件的
//! `LateChildContribution` 是 Agent 层的模拟中间件，只证明请求时读取与组合
//! 语义，不代表真实生产链已验收。

use crate::agent::async_tasks::TaskManager;
use crate::messages::BaseMessage;
use crate::middleware::chain::MiddlewareChain;
use crate::session::subagent::types::SubagentChainAssembler;
use crate::session::subagent::types::SubagentChainContext;
use crate::session::subagent::types::SubagentLlmSource;
use crate::session::subagent::ForkDirectiveKind;
use crate::session::subagent::SessionFactory;
use crate::session::subagent::SubagentCancelPolicy;
use crate::session::subagent::SubagentSpawnConfig;
use crate::session::FrozenContext;
use crate::session::Session;
use std::sync::Arc;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// 捕获请求的 mock Model（生产 bridge 直接消费它）。
struct CaptureModel {
    requests: Mutex<Vec<peri_model::ModelRequest>>,
    answer: String,
}

impl CaptureModel {
    fn new(answer: &str) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            answer: answer.to_string(),
        })
    }

    fn last_system(&self) -> String {
        let requests = self
            .requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test");
        let Some(request) = requests.last() else {
            return String::new();
        };
        request
            .messages
            .iter()
            .filter_map(|message| match message {
                peri_model::ModelMessage::System { content } => Some(
                    content
                        .iter()
                        .filter_map(|block| match block {
                            peri_model::ContentBlock::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<String>(),
                ),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn conversation_text(&self) -> String {
        let requests = self
            .requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test");
        let Some(request) = requests.last() else {
            return String::new();
        };
        request
            .messages
            .iter()
            .filter(|message| !matches!(message, peri_model::ModelMessage::System { .. }))
            .map(|message| match message {
                peri_model::ModelMessage::User { content }
                | peri_model::ModelMessage::Assistant { content, .. } => content
                    .iter()
                    .filter_map(|block| match block {
                        peri_model::ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 后台执行在独立任务内发请求；断言前先等到预期请求数（超时即失败）。
    async fn wait_for_requests(&self, count: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if self
                .requests
                .lock()
                .expect("self requests mutex must remain unpoisoned throughout the test")
                .len()
                >= count
            {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "model did not receive {count} requests before timeout"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}

#[async_trait::async_trait]
impl peri_model::Model for CaptureModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities {
            supports_streaming: true,
            ..peri_model::ModelCapabilities::default()
        }
    }

    /// v2 stages 走 durable prepared 路径（bridge 的 `prepare_reasoning` →
    /// `Model::prepare_stream`）；mock 必须提供该入口，否则是 provider
    /// 能力缺失而不是断言失败。checkpoint 冻结本次请求全体（测试据此与
    /// `stream` 路径共用同一捕获面）。
    fn prepare_stream(
        &self,
        request: peri_model::ModelRequest,
    ) -> peri_model::ModelResult<peri_model::PreparedModelCall> {
        self.requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test")
            .push(request.clone());
        let answer = self.answer.clone();
        let checkpoint = serde_json::json!({
            "provider": "fixture-capture",
            "model": "capture-model",
            "endpoint": "https://fixture.invalid/messages",
            "credentialRef": "fixture:no-credentials",
            "body": request,
        });
        Ok(peri_model::PreparedModelCall::new(
            checkpoint,
            move |cancellation| {
                let response = peri_model::ModelResponse::try_new(
                    peri_model::ModelMessage::assistant_text(answer),
                    peri_model::StopReason::EndTurn,
                    None,
                    None,
                )?;
                Ok(peri_model::ModelStream::with_parent_cancellation(
                    futures::stream::iter(vec![Ok(peri_model::ModelStreamEvent::Completed(
                        response,
                    ))]),
                    cancellation,
                ))
            },
        ))
    }

    async fn stream(
        &self,
        request: peri_model::ModelRequest,
        cancellation: CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        self.requests
            .lock()
            .expect("self requests mutex must remain unpoisoned throughout the test")
            .push(request);
        let response = peri_model::ModelResponse::try_new(
            peri_model::ModelMessage::assistant_text(self.answer.clone()),
            peri_model::StopReason::EndTurn,
            None,
            None,
        )?;
        Ok(peri_model::ModelStream::with_parent_cancellation(
            futures::stream::iter(vec![Ok(peri_model::ModelStreamEvent::Completed(response))]),
            cancellation,
        ))
    }
}

/// 子链贡献夹具：`before_agent` 之后才写入（模拟 Skills / ToolSearch 的真实
/// 时序）——bridge 必须在请求时读取，而不是装配前拍快照。
struct LateChildContribution {
    contribution: Arc<Mutex<Option<String>>>,
}

#[async_trait::async_trait]
impl crate::middleware::r#trait::Middleware for LateChildContribution {
    fn name(&self) -> &str {
        "LateChildContribution"
    }

    fn prompt_contribution(&self) -> Option<String> {
        self.contribution
            .lock()
            .expect("self contribution mutex must remain unpoisoned throughout the test")
            .clone()
    }

    async fn before_agent(
        &self,
        _state: &mut dyn crate::middleware::capabilities::BeforeAgentState,
    ) -> crate::error::AgentResult<()> {
        let mut slot = self
            .contribution
            .lock()
            .expect("self contribution mutex must remain unpoisoned throughout the test");
        if slot.is_none() {
            *slot = Some("CHILD_SKILLS_AND_DEFERRED".to_string());
        }
        Ok(())
    }
}

/// 生产形态子链装配器：一条链同时持有贡献中间件与（可选）工具。
struct ContributionAssembler {
    contribution: Arc<Mutex<Option<String>>>,
}

impl SubagentChainAssembler for ContributionAssembler {
    fn assemble(&self, _ctx: &SubagentChainContext) -> MiddlewareChain {
        let mut chain = MiddlewareChain::new();
        chain.add(Box::new(LateChildContribution {
            contribution: Arc::clone(&self.contribution),
        }));
        chain
    }
}

fn child_config(
    store: Arc<dyn peri_acp_types::session_resources::SessionResources>,
    model: Arc<CaptureModel>,
    assembler: Arc<dyn SubagentChainAssembler>,
    fork: bool,
    cwd: &str,
) -> SubagentSpawnConfig {
    SubagentSpawnConfig {
        agent_name: "wire-child".into(),
        prompt: "child prompt".into(),
        parent_messages: if fork {
            vec![BaseMessage::human("parent turn")]
        } else {
            Vec::new()
        },
        cancel_policy: SubagentCancelPolicy::Independent,
        max_iterations: 3,
        fork_directive_kind: fork.then_some(ForkDirectiveKind::Fork),
        skill_names: vec![],
        // H1：生产模型来源（bridge 在子链装配点构造）。
        llm: SubagentLlmSource::model(
            Arc::clone(&model) as Arc<dyn peri_model::Model>,
            "capture-model",
        ),
        chain_assembler: assembler,
        tools: vec![],
        tool_filter: Arc::new(|_| true),
        system_prompt: Some("CHILD_IDENTITY_SENTINEL".into()),
        tool_invocation_resolver: None,
        compact_config: None,
        context_budget: None,
        compact_llm: None,
        session_resources: Some(store),
        event_handler: None,
        bg_event_sender: None,
        task_manager: Some(Arc::new(TaskManager::new())),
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

async fn bound_parent(
    db_name: &str,
) -> (
    Arc<dyn peri_acp_types::session_resources::SessionResources>,
    Arc<Session>,
    String,
    tempfile::TempDir,
    tempfile::TempDir,
) {
    let repo = crate::session::test_resources::git_repository();
    let db = tempfile::tempdir().expect("the temporary test directory must be available");
    let resources = peri_resources::Resources::open_with(Some(db.path().join(db_name)))
        .await
        .expect("the temporary session store fixture must open successfully");
    let (store, _shutdown) = resources.into_parts();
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
        Some(parent_id),
    );
    (store, parent, cwd, repo, db)
}

/// Identical child prompts bind through their creating tool calls even when both factories run
/// concurrently and share a provider. Resume keeps the owner but starts a new real execution.
#[tokio::test]
async fn concurrent_child_requests_keep_parent_tool_causality_across_resume() {
    use crate::agent::model_call;

    let (store, parent, cwd, _repo, _db) = bound_parent("child-call-context.db").await;
    let model = CaptureModel::new("child done");
    let turn = parent.start_attempt();
    let make_parent = |tool_call: &str| peri_model::ModelCallParent {
        owner: parent
            .store()
            .thread_id
            .clone()
            .expect("the clone fixture result is required for this assertion"),
        execution: turn.execution_binding().attempt_id.to_string(),
        call: "reason:0".into(),
        tool_call: tool_call.into(),
        slot: None,
    };
    let make_config = |tool_call: &str| {
        let mut config = child_config(
            Arc::clone(&store),
            Arc::clone(&model),
            Arc::new(ContributionAssembler {
                contribution: Arc::new(Mutex::new(None)),
            }),
            false,
            &cwd,
        );
        config.parent_tool_call_id = Some(tool_call.into());
        config
    };
    let first_parent = make_parent("spawn-first");
    let second_parent = make_parent("spawn-second");
    let (first, second) = tokio::join!(
        model_call::scope_tool_parent(
            Some(first_parent.clone()),
            SessionFactory::spawn_subagent(Some(&parent), make_config("spawn-first")),
        ),
        model_call::scope_tool_parent(
            Some(second_parent.clone()),
            SessionFactory::spawn_subagent(Some(&parent), make_config("spawn-second")),
        ),
    );
    let first = first.expect("first fixture must contain the expected element");
    let second = second.expect("the second fixture result is required for this assertion");
    model.wait_for_requests(2).await;
    crate::session::subagent::tests::wait_status_settled(&*store, &first.child_thread_id).await;
    crate::session::subagent::tests::wait_status_settled(&*store, &second.child_thread_id).await;
    let contexts: Vec<_> = model
        .requests
        .lock()
        .expect("model requests mutex must remain unpoisoned throughout the test")
        .iter()
        .map(|request| {
            request
                .call_context
                .clone()
                .expect("the clone fixture result is required for this assertion")
        })
        .collect();
    assert_eq!(contexts.len(), 2);
    let first_context = contexts
        .iter()
        .find(|context| context.owner == first.child_thread_id)
        .expect("the find fixture result is required for this assertion");
    let second_context = contexts
        .iter()
        .find(|context| context.owner == second.child_thread_id)
        .expect("the find fixture result is required for this assertion");
    assert_eq!(first_context.parent, Some(first_parent));
    assert_eq!(second_context.parent, Some(second_parent));
    assert_ne!(first_context.execution, second_context.execution);
    assert_eq!(first_context.call, "reason:1");
    assert_eq!(second_context.call, "reason:1");

    let resume_parent = make_parent("resume-first");
    let mut resume = crate::session::subagent::tests::resume_config_with(
        Arc::clone(&store),
        first.child_thread_id.clone(),
        SubagentLlmSource::model(
            Arc::clone(&model) as Arc<dyn peri_model::Model>,
            "capture-model",
        ),
        Some(Arc::new(TaskManager::new())),
        None,
    );
    resume.parent_tool_call_id = Some("resume-first".into());
    model_call::scope_tool_parent(
        Some(resume_parent.clone()),
        SessionFactory::resume_subagent(Some(&parent), resume),
    )
    .await
    .expect("the scope tool parent fixture result is required for this assertion");
    model.wait_for_requests(3).await;
    let requests = model
        .requests
        .lock()
        .expect("model requests mutex must remain unpoisoned throughout the test");
    let resumed = requests
        .last()
        .expect("requests last fixture must contain the expected element")
        .call_context
        .as_ref()
        .expect("the as ref fixture result is required for this assertion");
    assert_eq!(resumed.owner, first_context.owner);
    assert_ne!(resumed.execution, first_context.execution);
    assert_eq!(resumed.parent, Some(resume_parent));
}

/// [回归测试] 外部正文从冻结 owner 传到子请求，子身份历史不保存该正文；
/// 冷/热恢复沿父快照复用，二级派生只从 owner 继承一次。
#[tokio::test]
async fn child_external_instructions_are_wire_only_across_resume_and_nested_fork() {
    let (store, root, cwd, _repo, _db) = bound_parent("child-external-wire.db").await;
    let parent = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder()
            .external_instructions("EXTERNAL_ONLY_SENTINEL")
            .environment_prompt("Working directory: /frozen-child-env")
            .build(),
        root.store().thread_id.clone(),
    );
    let model = CaptureModel::new("first done");
    let first = SessionFactory::spawn_subagent(
        Some(&parent),
        child_config(
            Arc::clone(&store),
            Arc::clone(&model),
            Arc::new(ContributionAssembler {
                contribution: Arc::new(Mutex::new(None)),
            }),
            false,
            &cwd,
        ),
    )
    .await
    .expect("the spawn subagent fixture result is required for this assertion");
    model.wait_for_requests(1).await;
    crate::session::subagent::tests::wait_status_settled(&*store, &first.child_thread_id).await;
    assert!(model.last_system().ends_with(&format!(
        "<env>\nWorking directory: /frozen-child-env\nSession ID: {}\n</env>",
        first.child_thread_id
    )));
    assert_eq!(
        model
            .last_system()
            .matches("EXTERNAL_ONLY_SENTINEL")
            .count(),
        1
    );
    assert!(!first
        .session
        .transcript()
        .read()
        .visible_model_messages()
        .expect("the visible model messages fixture result is required for this assertion")
        .iter()
        .any(|m| m.content().contains("EXTERNAL_ONLY_SENTINEL")));
    let resumed_model = CaptureModel::new("resumed done");
    let resume = crate::session::subagent::tests::resume_config_with(
        Arc::clone(&store),
        first.child_thread_id.clone(),
        SubagentLlmSource::model(
            Arc::clone(&resumed_model) as Arc<dyn peri_model::Model>,
            "capture-model",
        ),
        Some(Arc::new(TaskManager::new())),
        None,
    );
    let resumed = SessionFactory::resume_subagent(Some(&parent), resume)
        .await
        .expect("the resume subagent fixture result is required for this assertion");
    resumed_model.wait_for_requests(1).await;
    assert!(resumed_model.last_system().ends_with(&format!(
        "<env>\nWorking directory: /frozen-child-env\nSession ID: {}\n</env>",
        first.child_thread_id
    )));
    assert_eq!(
        resumed_model
            .last_system()
            .matches("EXTERNAL_ONLY_SENTINEL")
            .count(),
        1
    );
    assert!(!resumed
        .session
        .transcript()
        .read()
        .visible_model_messages()
        .expect("the visible model messages fixture result is required for this assertion")
        .iter()
        .any(|m| m.content().contains("EXTERNAL_ONLY_SENTINEL")));
    let grandchild_model = CaptureModel::new("grandchild done");
    let inherited = resumed
        .session
        .transcript()
        .read()
        .visible_model_messages()
        .expect("the visible model messages fixture result is required for this assertion");
    let mut grandchild = child_config(
        store,
        Arc::clone(&grandchild_model),
        Arc::new(ContributionAssembler {
            contribution: Arc::new(Mutex::new(None)),
        }),
        true,
        &cwd,
    );
    grandchild.parent_messages = inherited;
    grandchild.system_prompt = Some("GRANDCHILD_IDENTITY_SENTINEL".into());
    let second = SessionFactory::spawn_subagent(Some(&resumed.session), grandchild)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    grandchild_model.wait_for_requests(1).await;
    assert!(grandchild_model.last_system().ends_with(&format!(
        "<env>\nWorking directory: /frozen-child-env\nSession ID: {}\n</env>",
        second.child_thread_id
    )));
    assert!(!grandchild_model
        .last_system()
        .contains(&format!("Session ID: {}", first.child_thread_id)));
    assert_eq!(
        grandchild_model
            .last_system()
            .matches("EXTERNAL_ONLY_SENTINEL")
            .count(),
        1
    );
    assert!(!second
        .session
        .transcript()
        .read()
        .visible_model_messages()
        .expect("the visible model messages fixture result is required for this assertion")
        .iter()
        .any(|m| m.content().contains("EXTERNAL_ONLY_SENTINEL")));
}

/// 定义型 spawn：身份恰一次（bridge base），贡献在 `before_agent` 后进入同一
/// 请求；messages 不重复身份。
#[tokio::test]
async fn defined_child_request_carries_identity_and_contributions_exactly_once() {
    let (store, parent, cwd, _repo, _db) = bound_parent("child-wire-defined.db").await;
    let model = CaptureModel::new("child done");
    let contribution = Arc::new(Mutex::new(None));
    let config = child_config(
        store,
        Arc::clone(&model),
        Arc::new(ContributionAssembler {
            contribution: Arc::clone(&contribution),
        }),
        false,
        &cwd,
    );
    let _spawned = SessionFactory::spawn_subagent(Some(&parent), config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    model.wait_for_requests(1).await;

    let system = model.last_system();
    let expected = format!(
        "CHILD_IDENTITY_SENTINEL{}\n\nCHILD_SKILLS_AND_DEFERRED",
        peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY
    );
    assert_eq!(
        system, expected,
        "生产子链最终 system 应为身份 + 统一边界 + 请求时贡献"
    );
    assert_eq!(
        system.matches("CHILD_IDENTITY_SENTINEL").count(),
        1,
        "身份恰一次: {system}"
    );
    assert_eq!(
        system
            .matches(peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY)
            .count(),
        1,
        "boundary marker 恰一个: {system}"
    );
    assert_eq!(
        system.matches("CHILD_SKILLS_AND_DEFERRED").count(),
        1,
        "贡献恰一次: {system}"
    );
    let conversation = model.conversation_text();
    assert!(
        !conversation.contains("CHILD_IDENTITY_SENTINEL"),
        "身份不得再写入 transcript/对话体: {conversation}"
    );
}

/// fork spawn：父消息作为 ancestor 进入请求，身份仍只来自子投影 + 贡献。
#[tokio::test]
async fn fork_child_request_keeps_single_identity_with_parent_ancestors() {
    let (store, parent, cwd, _repo, _db) = bound_parent("child-wire-fork.db").await;
    let model = CaptureModel::new("fork done");
    let contribution = Arc::new(Mutex::new(None));
    let config = child_config(
        store,
        Arc::clone(&model),
        Arc::new(ContributionAssembler {
            contribution: Arc::clone(&contribution),
        }),
        true,
        &cwd,
    );
    let _spawned = SessionFactory::spawn_subagent(Some(&parent), config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    model.wait_for_requests(1).await;

    let system = model.last_system();
    assert_eq!(
        system.matches("CHILD_IDENTITY_SENTINEL").count(),
        1,
        "fork 身份恰一次: {system}"
    );
    assert_eq!(
        system.matches("CHILD_SKILLS_AND_DEFERRED").count(),
        1,
        "fork 贡献恰一次: {system}"
    );
    let conversation = model.conversation_text();
    assert!(
        conversation.contains("parent turn"),
        "fork 必须携带父上下文: {conversation}"
    );
    assert!(
        !conversation.contains("CHILD_IDENTITY_SENTINEL"),
        "身份不得再写入 fork 子 transcript: {conversation}"
    );
}

/// live resume：身份从子会话持久历史恢复为 bridge base，贡献仍由恢复后的
/// 子链在请求时提供。
/// [回归测试] 仅检查计数会漏掉 identity 落在 dynamic boundary 后面的顺序错误。
#[tokio::test]
async fn resumed_child_request_reads_persisted_identity_and_fresh_contributions() {
    let (store, parent, cwd, _repo, _db) = bound_parent("child-wire-resume.db").await;
    let first = CaptureModel::new("first run");
    let contribution = Arc::new(Mutex::new(None));
    let config = child_config(
        Arc::clone(&store),
        Arc::clone(&first),
        Arc::new(ContributionAssembler {
            contribution: Arc::clone(&contribution),
        }),
        false,
        &cwd,
    );
    let spawned = SessionFactory::spawn_subagent(Some(&parent), config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    first.wait_for_requests(1).await;
    crate::session::subagent::tests::wait_status_settled(&*store, &spawned.child_thread_id).await;

    let second = CaptureModel::new("resumed run");
    let resume_contribution = Arc::new(Mutex::new(None));
    // 夹具在 resume 路径内部完成委派登记（与生产“当前可信 invocation”同源）。
    let mut resume = crate::session::subagent::tests::resume_config_with(
        Arc::clone(&store),
        spawned.child_thread_id.clone(),
        SubagentLlmSource::model(
            Arc::clone(&second) as Arc<dyn peri_model::Model>,
            "capture-model",
        ),
        Some(Arc::new(TaskManager::new())),
        None,
    );
    resume.chain_assembler = Arc::new(ContributionAssembler {
        contribution: Arc::clone(&resume_contribution),
    });
    let _resumed = SessionFactory::resume_subagent(Some(&parent), resume)
        .await
        .expect("the resume subagent fixture result is required for this assertion");
    second.wait_for_requests(1).await;

    let system = second.last_system();
    assert_eq!(
        system,
        first.last_system(),
        "恢复前后请求的 system 顺序与字节应一致"
    );
    assert_eq!(
        system.matches("CHILD_IDENTITY_SENTINEL").count(),
        1,
        "恢复身份恰一次（来自持久历史）: {system}"
    );
    assert_eq!(
        system.matches("CHILD_SKILLS_AND_DEFERRED").count(),
        1,
        "恢复贡献恰一次: {system}"
    );
    assert_ne!(
        system.matches("CHILD_IDENTITY_SENTINEL").count(),
        0,
        "身份不得因恢复丢失: {system}"
    );
}

/// [回归测试] 子 Agent 再 fork 时，只继承对话，不继承父子会话自己的身份。
#[tokio::test]
async fn nested_fork_request_excludes_parent_child_identity() {
    let (store, root, cwd, _repo, _db) = bound_parent("child-wire-nested-fork.db").await;
    let first_model = CaptureModel::new("first done");
    let first = SessionFactory::spawn_subagent(
        Some(&root),
        child_config(
            Arc::clone(&store),
            Arc::clone(&first_model),
            Arc::new(ContributionAssembler {
                contribution: Arc::new(Mutex::new(None)),
            }),
            false,
            &cwd,
        ),
    )
    .await
    .expect("the spawn subagent fixture result is required for this assertion");
    first_model.wait_for_requests(1).await;
    let inherited = first
        .session
        .transcript()
        .read()
        .visible_model_messages()
        .expect("the visible model messages fixture result is required for this assertion");
    assert!(inherited.iter().any(|message| {
        matches!(message, BaseMessage::System { .. })
            && message.content() == "CHILD_IDENTITY_SENTINEL"
    }));
    let second_model = CaptureModel::new("second done");
    let mut config = child_config(
        store,
        Arc::clone(&second_model),
        Arc::new(ContributionAssembler {
            contribution: Arc::new(Mutex::new(None)),
        }),
        true,
        &cwd,
    );
    config.parent_messages = inherited;
    config.system_prompt = Some("GRANDCHILD_IDENTITY_SENTINEL".into());
    let _second = SessionFactory::spawn_subagent(Some(&first.session), config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    second_model.wait_for_requests(1).await;
    let system = second_model.last_system();
    assert_eq!(
        system,
        format!(
            "GRANDCHILD_IDENTITY_SENTINEL{}\n\nCHILD_SKILLS_AND_DEFERRED",
            peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY
        )
    );
    let request = second_model
        .requests
        .lock()
        .expect("second model requests mutex must remain unpoisoned throughout the test");
    let systems: Vec<_> = request
        .last()
        .expect("request last fixture must contain the expected element")
        .messages
        .iter()
        .filter(|message| matches!(message, peri_model::ModelMessage::System { .. }))
        .collect();
    assert_eq!(systems.len(), 1, "孙 Agent 请求只能有自己的 System block");
}

/// [回归测试] Root 的同文 System 属于普通历史，不可按文本误判为子身份。
#[tokio::test]
async fn fork_from_root_preserves_own_system_even_when_it_matches_frozen_prompt() {
    let (store, root, cwd, _repo, _db) = bound_parent("child-wire-root-system.db").await;
    let root = Session::new(
        Arc::from(cwd.as_str()),
        FrozenContext::builder()
            .system_prompt("ROOT_SYSTEM_SENTINEL")
            .build(),
        root.store().thread_id.clone(),
    );
    let root_system = BaseMessage::system("ROOT_SYSTEM_SENTINEL");
    root.transcript().write().append(root_system.clone());
    let model = CaptureModel::new("done");
    let mut config = child_config(
        store,
        Arc::clone(&model),
        Arc::new(ContributionAssembler {
            contribution: Arc::new(Mutex::new(None)),
        }),
        true,
        &cwd,
    );
    config.parent_messages = vec![root_system, BaseMessage::human("root task")];
    let _spawned = SessionFactory::spawn_subagent(Some(&root), config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    model.wait_for_requests(1).await;
    let system = model.last_system();
    assert!(system.contains("ROOT_SYSTEM_SENTINEL"));
    assert!(system.contains("CHILD_IDENTITY_SENTINEL"));
    let request = model
        .requests
        .lock()
        .expect("model requests mutex must remain unpoisoned throughout the test");
    assert_eq!(
        request
            .last()
            .expect("request last fixture must contain the expected element")
            .messages
            .iter()
            .filter(|message| matches!(message, peri_model::ModelMessage::System { .. }))
            .count(),
        2,
        "root 的普通 System 必须保留在 fork 历史里"
    );
}

/// 后台 spawn：与前台共用同一装配点；请求在后台任务内发出，等待捕获后断言
/// 身份/贡献仍恰一次（覆盖 run_mode 分支，不覆盖后台注册/收尾的完整性）。
#[tokio::test]
async fn background_child_request_carries_single_identity_and_contributions() {
    let (store, parent, cwd, _repo, _db) = bound_parent("child-wire-bg.db").await;
    let model = CaptureModel::new("bg done");
    let contribution = Arc::new(Mutex::new(None));
    let mut config = child_config(
        store,
        Arc::clone(&model),
        Arc::new(ContributionAssembler {
            contribution: Arc::clone(&contribution),
        }),
        false,
        &cwd,
    );
    let (bg_tx, _bg_rx) = tokio::sync::mpsc::unbounded_channel();
    config.bg_event_sender = Some(bg_tx);
    let spawned = SessionFactory::spawn_subagent(Some(&parent), config)
        .await
        .expect("the spawn subagent fixture result is required for this assertion");
    assert!(spawned.task_id.starts_with("bg-"));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while model
        .requests
        .lock()
        .expect("model requests mutex must remain unpoisoned throughout the test")
        .is_empty()
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        !model
            .requests
            .lock()
            .expect("model requests mutex must remain unpoisoned throughout the test")
            .is_empty(),
        "后台子会话必须发出模型请求"
    );
    let system = model.last_system();
    assert_eq!(
        system.matches("CHILD_IDENTITY_SENTINEL").count(),
        1,
        "后台身份恰一次: {system}"
    );
    assert_eq!(
        system.matches("CHILD_SKILLS_AND_DEFERRED").count(),
        1,
        "后台贡献恰一次: {system}"
    );
}
