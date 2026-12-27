//! 独立对抗审查：Full 失败必须阻止未恢复预算的 Reason，并保全真实持久化历史。

use peri_acp_types::session_resources::{
    FrozenSnapshotBytes, NewSession, NewSessionMeta, SessionResources,
};
use peri_acp_types::workspace::{SessionBinding, SESSION_BINDING_VERSION};
use peri_agent::agent::compact_v2::CompactConfig;
use peri_agent::agent::events_v2::{EventBus, EventHandles, ObserveEvent};
use peri_agent::agent::react::{ReactLLM, Reasoning, StreamingContext};

use peri_agent::agent::stages::LoopResult;
use peri_agent::agent::stages::StageContext;
use peri_agent::agent::token::ContextBudget;
use peri_agent::error::{AgentError, AgentResult};
use peri_agent::messages::{BaseMessage, ToolCallRequest};
use peri_agent::session::{FrozenContext, MessageQueue, MessageSource, QueuedMessage, Session};
use peri_agent::tools::BaseTool;
use peri_model::{
    ModelCapabilities, ModelError, ModelMessage, ModelRequest, ModelResponse, ModelStream,
    StopReason, TokenUsage,
};
use peri_resources::sessions::SessionResourcesImpl;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[path = "compact_failure_adversarial_test/archive_tool.rs"]
mod archive_tool;

struct BoundSession {
    resources: Arc<dyn SessionResources>,
    thread_id: String,
    db: tempfile::TempDir,
    repo: tempfile::TempDir,
}

impl BoundSession {
    async fn open() -> Self {
        let repo = tempfile::tempdir().expect("the temporary test directory must be available");
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
        ] {
            let result = std::process::Command::new("git")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", repo.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .output()
                .expect("the output fixture result is required for this assertion");
            assert!(result.status.success(), "临时工作区创建失败");
        }
        let db = tempfile::tempdir().expect("the temporary test directory must be available");
        let resources: Arc<dyn SessionResources> = Arc::new(
            SessionResourcesImpl::open(db.path().join("threads.db"))
                .await
                .expect("the temporary session store fixture must open successfully"),
        );
        let workspace = resources
            .resolve_workspace(repo.path())
            .await
            .expect("the resolve workspace fixture result is required for this assertion");
        let thread_id = uuid::Uuid::now_v7().to_string();
        resources
            .create_session(&NewSession {
                thread_id: thread_id.clone(),
                created_at: "2026-09-28T00:00:00Z".into(),
                meta: NewSessionMeta {
                    title: Some("compact audit".into()),
                    cwd: workspace.cwd.to_string_lossy().into_owned(),
                    parent_thread_id: None,
                    hidden: false,
                    cancel_policy: Default::default(),
                    snapshot_at_message_id: None,
                },
                binding: SessionBinding {
                    schema_version: SESSION_BINDING_VERSION,
                    revision: 1,
                    project_id: workspace.project_id,
                    workspace_id: workspace.workspace_id,
                    cwd_relative_to_workspace: workspace.relative_cwd,
                },
                frozen: FrozenSnapshotBytes::new("{\"version\":1,\"test\":true}"),
            })
            .await
            .expect("the create session fixture result is required for this assertion");
        Self {
            resources,
            thread_id,
            db,
            repo,
        }
    }

    /// 绑定本会话真实资源与 thread 的 MQ 门面（与生产装配同形）。
    fn queue(&self) -> MessageQueue {
        MessageQueue::bind(self.resources.clone(), self.thread_id.clone())
    }

    /// 生产形态的会话：MQ 与 transcript 共用同一存储和 thread。
    fn session(&self, cwd: &str) -> Arc<Session> {
        Session::new_with_cancel_and_queue(
            Arc::from(cwd),
            FrozenContext::builder().build(),
            Some(self.thread_id.clone()),
            Arc::new(CancellationToken::new()),
            self.queue(),
        )
    }
}

#[derive(Debug, Clone, Copy)]
enum Failure {
    Http,
    Transport,
    ProviderRetryExhausted,
    MaxTokens,
    ToolUse,
    AnalysisOnly,
    Success,
}

struct SummaryModel {
    failure: Failure,
    calls: AtomicUsize,
    successful_after: usize,
    cancel_after_call: Option<(usize, Arc<CancellationToken>)>,
    requests: parking_lot::Mutex<Vec<ModelRequest>>,
}

#[async_trait::async_trait]
impl peri_model::Model for SummaryModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
    async fn stream(
        &self,
        _: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelStream> {
        unreachable!("摘要使用 complete")
    }
    async fn complete(
        &self,
        request: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelResponse> {
        self.requests.lock().push(request);
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some((target, token)) = &self.cancel_after_call {
            if call == *target {
                token.cancel();
            }
        }
        let failure = if call > self.successful_after {
            Failure::Success
        } else {
            self.failure
        };
        let (text, reason) = match failure {
            Failure::Http => return Err(ModelError::http_status(503, "fixture", None::<&str>)),
            Failure::Transport => {
                return Err(ModelError::transport(
                    peri_model::TransportErrorKind::Timeout,
                    Some("fixture"),
                ))
            }
            Failure::ProviderRetryExhausted => {
                return Err(
                    ModelError::retry_exhausted(3, peri_model::RetryErrorKind::HttpStatus).expect(
                        "the retry exhausted fixture result is required for this assertion",
                    ),
                )
            }
            Failure::MaxTokens if call == 1 => ("<summary>incomplete task", StopReason::MaxTokens),
            Failure::MaxTokens => (" still pending", StopReason::MaxTokens),
            Failure::ToolUse => (
                "<summary>untrusted tool pause</summary>",
                StopReason::ToolUse,
            ),
            Failure::AnalysisOnly => (
                "<analysis>no usable summary</analysis>",
                StopReason::EndTurn,
            ),
            Failure::Success if matches!(self.failure, Failure::MaxTokens) => {
                (" RECOVERED task</summary>", StopReason::EndTurn)
            }
            Failure::Success => ("<summary>RECOVERED task</summary>", StopReason::EndTurn),
        };
        ModelResponse::try_new(ModelMessage::assistant_text(text), reason, None, None)
    }
}

#[derive(Default)]
struct ReasonModel {
    requests: parking_lot::Mutex<Vec<Vec<BaseMessage>>>,
}

struct SummaryText(&'static str);

#[async_trait::async_trait]
impl peri_model::Model for SummaryText {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
    async fn stream(
        &self,
        _: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelStream> {
        unreachable!("摘要使用 complete")
    }
    async fn complete(
        &self,
        _: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelResponse> {
        ModelResponse::try_new(
            ModelMessage::assistant_text(self.0),
            StopReason::EndTurn,
            None,
            None,
        )
    }
}

#[async_trait::async_trait]
impl ReactLLM for ReasonModel {
    fn prepare_reasoning(
        &self,
        messages: &[BaseMessage],
        _: &[&dyn BaseTool],
    ) -> AgentResult<peri_model::PreparedModelCall> {
        let checkpoint = serde_json::json!({"messages": messages});
        Ok(peri_model::PreparedModelCall::new(checkpoint, |_| {
            Ok(ModelStream::new(futures::stream::empty()))
        }))
    }

    async fn generate_prepared_reasoning(
        &self,
        prepared: peri_model::PreparedModelCall,
        streaming: Option<StreamingContext>,
    ) -> AgentResult<Reasoning> {
        let messages =
            serde_json::from_value::<Vec<BaseMessage>>(prepared.checkpoint()["messages"].clone())
                .map_err(|error| AgentError::LlmError(error.to_string()))?;
        // This fixture records the start and supplies reasoning without polling the empty stream.
        drop(
            prepared
                .start(
                    streaming
                        .as_ref()
                        .map(|context| context.cancel.clone())
                        .unwrap_or_default(),
                )
                .map_err(AgentError::ModelError)?,
        );
        self.generate_reasoning(&messages, &[], streaming).await
    }

    async fn generate_reasoning(
        &self,
        messages: &[BaseMessage],
        _: &[&dyn BaseTool],
        _: Option<StreamingContext>,
    ) -> AgentResult<Reasoning> {
        self.requests.lock().push(messages.to_vec());
        Ok(Reasoning::with_answer("", "done"))
    }
}

async fn make_case(
    failure: Failure,
    successful_after: usize,
    micro: bool,
    cancel_on: Option<usize>,
) -> (
    BoundSession,
    StageContext,
    Arc<ReasonModel>,
    Arc<SummaryModel>,
    EventHandles,
) {
    let bound = BoundSession::open().await;
    let session = bound.session(bound.repo.path().to_string_lossy().as_ref());
    {
        let transcript = session.transcript();
        let mut guard = transcript.write();
        *guard = std::mem::take(&mut *guard)
            .with_persistence(bound.resources.clone(), bound.thread_id.clone());
        guard.append(BaseMessage::human("original task"));
        if micro {
            for index in 0..8 {
                let call = format!("call-{index}");
                guard.append(BaseMessage::ai_with_tool_calls(
                    "",
                    vec![ToolCallRequest::new(
                        &call,
                        "Bash",
                        serde_json::json!({"command":"fixed command"}),
                    )],
                ));
                guard.append(BaseMessage::tool_result(call, "output ".repeat(400)));
                guard.append(BaseMessage::human(format!("continue {index}")));
            }
        }
    }
    let turn = session.start_attempt();
    let summary = Arc::new(SummaryModel {
        failure,
        calls: AtomicUsize::new(0),
        successful_after,
        cancel_after_call: cancel_on.map(|call| (call, turn.cancel_token.clone())),
        requests: Default::default(),
    });
    let reason = Arc::new(ReasonModel::default());
    let (bus, handles) = EventBus::new(Default::default());
    let ctx = StageContext::builder(turn, session.transcript(), session.queue().clone())
        .with_llm(reason.clone())
        .with_tools(archive_tool::tools())
        .with_compact_llm(summary.clone())
        .with_context_budget(ContextBudget::new(100_000))
        .with_compact_config(CompactConfig::default())
        .with_event_bus(Arc::new(bus))
        .build();
    if micro {
        // Archive eligibility comes from an actual successful Reason/Act persistence barrier.
        archive_tool::expose_history(&ctx).await;
        assert_eq!(reason.requests.lock().len(), 1);
        assert_eq!(summary.calls.load(Ordering::SeqCst), 0);
        reason.requests.lock().clear();
    }
    ctx.compact.token_tracker.write().accumulate(&TokenUsage {
        input_tokens: 109_000,
        output_tokens: 0,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: None,
    });
    ctx.session
        .queue
        .push_async(QueuedMessage::prompt(
            MessageSource::UserInput,
            BaseMessage::human("continue now"),
        ))
        .await;
    (bound, ctx, reason, summary, handles)
}

async fn assert_unusable_summary_blocks_reason(failure: Failure) {
    let (bound, ctx, reason, summary, mut handles) =
        make_case(failure, usize::MAX, false, None).await;
    let result = peri_agent::agent::stages::run_react_loop(ctx.clone(), 4).await;
    let transcript = std::mem::take(&mut *ctx.session.transcript.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    let reopened = SessionResourcesImpl::open(bound.db.path().join("threads.db"))
        .await
        .expect("the temporary session store fixture must open successfully");
    let snapshot = reopened
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    assert!(
        snapshot.payloads.iter().any(|payload| payload
            .as_message()
            .is_some_and(|message| message.content() == "original task")),
        "失败不得丢失 canonical 原文"
    );
    assert!(
        snapshot.flags.values().all(|flags| !flags.excluded),
        "不完整摘要不得提交 excluded"
    );
    assert_eq!(
        std::iter::from_fn(|| handles.try_observe())
            .filter(|event| matches!(event, ObserveEvent::CompactEnded { .. }))
            .count(),
        1,
        "失败应关闭 compact 事件"
    );
    assert!(reason.requests.lock().is_empty(), "{failure:?}: 109% 且摘要不可用时不得 Reason；实际 {result:?}，summary calls={}，reason calls={}", summary.calls.load(Ordering::SeqCst), reason.requests.lock().len());
    let LoopResult::Error(error) = result else {
        panic!("{failure:?} 必须明确失败");
    };
    let public = peri_acp_types::session::ExecutionFailure::from_agent_error(&error);
    match failure {
        Failure::Http => {
            assert!(matches!(error, AgentError::ModelError(_)));
            assert_eq!(public.http_status, Some(503));
            assert_eq!(
                public
                    .diagnostic
                    .expect("the diagnostic fixture result is required for this assertion")
                    .status(),
                Some(503)
            );
        }
        Failure::Transport => {
            assert!(matches!(error, AgentError::ModelError(_)));
            assert_eq!(
                public
                    .diagnostic
                    .expect("the diagnostic fixture result is required for this assertion")
                    .transport(),
                Some(peri_model::TransportErrorKind::Timeout)
            );
        }
        Failure::ProviderRetryExhausted => {
            assert!(matches!(error, AgentError::ModelError(_)));
            assert_eq!(
                public
                    .diagnostic
                    .expect("the diagnostic fixture result is required for this assertion")
                    .retry_attempts(),
                Some(3)
            );
        }
        Failure::ToolUse => assert!(matches!(
            error,
            AgentError::CompactIncompleteResponse {
                stop_reason: StopReason::ToolUse
            }
        )),
        Failure::AnalysisOnly => {
            assert!(
                matches!(
                    error,
                    AgentError::CompactRecoveryExhausted {
                        attempts: 2,
                        last_reason: peri_acp_types::error::SummaryRecoveryReason::EmptyResponse,
                    }
                ),
                "{error:?}"
            );
            // 恢复耗尽的次数与原因必须能经 ACP 错误分类看到，而不是被改写成模型输出耗尽。
            assert_eq!(
                public.error_category.as_deref(),
                Some("compact_recovery_exhausted")
            );
            assert_eq!(public.kind.wire_name(), "llm");
            assert!(
                public.public_message.contains("2"),
                "用户文案必须包含实际次数：{}",
                public.public_message
            );
        }
        Failure::MaxTokens | Failure::Success => unreachable!(),
    }
    assert_eq!(
        summary.calls.load(Ordering::SeqCst),
        if matches!(failure, Failure::AnalysisOnly) {
            // 首轮空 + 一次重新生成后提前结束，不与外层重试相乘。
            2
        } else {
            1
        },
        "空摘要恢复有界；Provider 失败不能在 Compact 层重启"
    );
}

/// [回归测试] Provider HTTP 失败不应丢掉原因并继续高压推理。
#[tokio::test]
async fn test_http_failure_blocks_reason() {
    assert_unusable_summary_blocks_reason(Failure::Http).await;
}

/// [回归测试] Provider transport 失败不应丢掉原因并继续高压推理。
#[tokio::test]
async fn test_transport_failure_blocks_reason() {
    assert_unusable_summary_blocks_reason(Failure::Transport).await;
}

/// [回归测试] Provider 已耗尽自身重试时，Compact 不应重新启动普通推理。
#[tokio::test]
async fn test_provider_retry_exhaustion_blocks_reason() {
    assert_unusable_summary_blocks_reason(Failure::ProviderRetryExhausted).await;
}

/// [回归测试] 始终截断的续写在预算内继续，耗尽后不提交半截摘要、不发第三次以后的请求。
#[tokio::test]
async fn test_max_tokens_summary_exhausts_budget_without_committing() {
    let (bound, ctx, reason, summary, _) =
        make_case(Failure::MaxTokens, usize::MAX, false, None).await;
    let result = peri_agent::agent::stages::run_react_loop(ctx.clone(), 4).await;
    assert!(
        matches!(
            result,
            LoopResult::Error(AgentError::CompactRecoveryExhausted {
                attempts: 3,
                last_reason: peri_acp_types::error::SummaryRecoveryReason::OutputLimitTruncated,
            })
        ),
        "{result:?}"
    );
    assert_eq!(
        summary.calls.load(Ordering::SeqCst),
        3,
        "绝不发起第 4 次生成"
    );
    assert!(reason.requests.lock().is_empty());
    {
        let requests = summary.requests.lock();
        assert_eq!(requests.len(), 3);
        // 已有片段按原顺序各回填一次，不重复、不插入分隔符。
        let latest = serde_json::to_string(&requests[2])
            .expect("to_string must accept this test fixture representation");
        assert_eq!(latest.matches("incomplete task").count(), 1, "{latest}");
        assert_eq!(latest.matches("still pending").count(), 1, "{latest}");
        assert!(
            latest
                .find("incomplete task")
                .expect("the find fixture result is required for this assertion")
                < latest
                    .find("still pending")
                    .expect("the find fixture result is required for this assertion"),
            "{latest}"
        );
    }
    let transcript = std::mem::take(&mut *ctx.session.transcript.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    let stored = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    assert!(stored.flags.values().all(|flags| !flags.excluded));
    assert_eq!(stored.payloads.len(), 2, "半截摘要不得写入 canonical 历史");
}

/// [回归测试] 最后一次续写成功后，下一次 Reason 必须看到所有摘要片段而不是原历史。
#[tokio::test]
async fn test_max_tokens_summary_continuation_resumes_reason_with_complete_summary() {
    let (_bound, ctx, reason, summary, _) = make_case(Failure::MaxTokens, 1, false, None).await;
    let result = peri_agent::agent::stages::run_react_loop(ctx, 4).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(summary.calls.load(Ordering::SeqCst), 2);
    let requests = reason.requests.lock();
    assert_eq!(requests.len(), 1);
    assert!(requests[0]
        .iter()
        .any(|message| message.content().contains("incomplete task RECOVERED task")));
    assert!(!requests[0]
        .iter()
        .any(|message| message.content() == "original task"));
}

/// [回归测试] 摘要截断后的续写必须服从外层取消，不得继续消耗请求或提交半截摘要。
#[tokio::test]
async fn test_cancel_before_summary_continuation_preserves_history() {
    let (bound, ctx, reason, summary, _) =
        make_case(Failure::MaxTokens, usize::MAX, false, Some(1)).await;
    let result = peri_agent::agent::stages::run_react_loop(ctx.clone(), 4).await;
    assert!(matches!(result, LoopResult::Interrupted), "{result:?}");
    assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
    assert!(reason.requests.lock().is_empty());
    let transcript = std::mem::take(&mut *ctx.session.transcript.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    let stored = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    assert!(stored.flags.values().all(|flags| !flags.excluded));
    assert_eq!(stored.payloads.len(), 2, "只有原始 task 和本轮输入");
}

/// [回归测试] 工具调用停止不能伪装成成功摘要。
#[tokio::test]
async fn test_tool_use_summary_blocks_reason() {
    assert_unusable_summary_blocks_reason(Failure::ToolUse).await;
}

#[tokio::test]
async fn test_analysis_only_exhaustion_blocks_reason() {
    assert_unusable_summary_blocks_reason(Failure::AnalysisOnly).await;
}

/// [回归测试] 首轮空响应后重新生成成功，必须保留 canonical 历史替换语义。
#[tokio::test]
async fn test_analysis_only_recovers_after_regeneration_and_preserves_canonical() {
    let (bound, ctx, reason, summary, _) = make_case(Failure::AnalysisOnly, 1, false, None).await;
    let result = peri_agent::agent::stages::run_react_loop(ctx.clone(), 4).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(summary.calls.load(Ordering::SeqCst), 2);
    assert_eq!(reason.requests.lock().len(), 1);
    assert!(reason.requests.lock()[0]
        .iter()
        .any(|message| message.content().contains("RECOVERED")));
    let transcript = std::mem::take(&mut *ctx.session.transcript.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    let reopened = SessionResourcesImpl::open(bound.db.path().join("threads.db"))
        .await
        .expect("the temporary session store fixture must open successfully");
    let snapshot = reopened
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    let original = snapshot
        .payloads
        .iter()
        .find_map(|payload| {
            payload
                .as_message()
                .filter(|message| message.content() == "original task")
        })
        .expect("the find map fixture result is required for this assertion");
    assert!(
        snapshot.flags[&original.id()].excluded,
        "成功摘要应隐藏原文但保留磁盘历史"
    );
}

#[tokio::test]
async fn test_cancel_on_last_empty_attempt_wins_over_exhaustion() {
    // 重新生成是预算内最后一次生成；此时取消必须优先于恢复耗尽。
    let (_bound, ctx, reason, summary, _) =
        make_case(Failure::AnalysisOnly, usize::MAX, false, Some(2)).await;
    let result = peri_agent::agent::stages::run_react_loop(ctx, 4).await;
    assert!(
        matches!(result, LoopResult::Interrupted),
        "取消应优先于摘要耗尽：{result:?}"
    );
    assert_eq!(summary.calls.load(Ordering::SeqCst), 2);
    assert!(reason.requests.lock().is_empty());
}

#[tokio::test]
async fn test_full_failure_leaves_no_hidden_micro_projection() {
    // 新契约：达到 Full 条件而收益不足时直接 Full；Full 失败不得留下本轮 Micro 提交。
    let (bound, ctx, reason, summary, _) =
        make_case(Failure::AnalysisOnly, usize::MAX, true, None).await;
    let result = peri_agent::agent::stages::run_react_loop(ctx.clone(), 4).await;
    assert!(
        matches!(
            result,
            LoopResult::Error(AgentError::CompactRecoveryExhausted { attempts: 2, .. })
        ),
        "{result:?}"
    );
    assert_eq!(summary.calls.load(Ordering::SeqCst), 2);
    assert!(reason.requests.lock().is_empty());
    let transcript = std::mem::take(&mut *ctx.session.transcript.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    let reopened = SessionResourcesImpl::open(bound.db.path().join("threads.db"))
        .await
        .expect("the temporary session store fixture must open successfully");
    let snapshot = reopened
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    assert!(
        snapshot
            .flags
            .values()
            .all(|flags| flags.projection.is_none()),
        "Full 失败前不得先写本轮 Micro projection"
    );
    assert!(
        snapshot.flags.values().all(|flags| !flags.excluded),
        "Full 失败不得隐藏原文"
    );
    assert_eq!(
        snapshot.payloads.len(),
        27,
        "原始 task + 8 步 + 已提交的消费响应 + 新输入必须完整保存"
    );
}

#[tokio::test]
async fn test_cancel_before_full_commit_leaves_no_micro_projection() {
    // 新契约：提交前取消不得留下本轮 Micro，也不得伪造 MessagesCompacted。
    let (bound, ctx, reason, summary, mut handles) =
        make_case(Failure::AnalysisOnly, usize::MAX, true, Some(1)).await;
    let result = peri_agent::agent::stages::run_react_loop(ctx.clone(), 4).await;
    assert!(matches!(result, LoopResult::Interrupted), "{result:?}");
    assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
    assert!(reason.requests.lock().is_empty());
    let transcript = std::mem::take(&mut *ctx.session.transcript.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    let snapshot = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    assert!(
        snapshot
            .flags
            .values()
            .all(|flags| flags.projection.is_none()),
        "取消发生在提交前，不得留下 Micro projection"
    );
    assert!(
        snapshot.flags.values().all(|flags| !flags.excluded),
        "空摘要不得 excluded"
    );
    assert_eq!(snapshot.payloads.len(), 27);
    let events: Vec<_> = std::iter::from_fn(|| handles.try_observe()).collect();
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, ObserveEvent::MessagesCompacted { .. })),
        "未提交变更不得发 MessagesCompacted"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                event,
                ObserveEvent::CompactEnded {
                    outcome: peri_agent::agent::compact_v2::CompactOutcome::Interrupted,
                    ..
                }
            ))
            .count(),
        1,
        "取消必须闭合 CompactStarted"
    );
}

#[tokio::test]
async fn test_missing_summary_model_blocks_high_pressure_reason() {
    let (_bound, mut ctx, reason, summary, _) = make_case(Failure::Success, 0, false, None).await;
    ctx.compact.compact_llm = None;
    let result = peri_agent::agent::stages::run_react_loop(ctx, 4).await;
    assert!(
        matches!(result, LoopResult::Error(AgentError::CompactNoLlm)),
        "{result:?}"
    );
    assert!(reason.requests.lock().is_empty());
    assert_eq!(summary.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_shadow_empty_micro_plan_never_calls_full_at_high_pressure() {
    let (bound, mut ctx, reason, summary, mut handles) =
        make_case(Failure::Success, 0, false, None).await;
    ctx.compact
        .compact_config
        .as_mut()
        .expect("the as mut fixture result is required for this assertion")
        .shadow_mode_enabled = true;
    let result = peri_agent::agent::stages::run_react_loop(ctx.clone(), 4).await;
    assert!(matches!(result, LoopResult::Completed), "{result:?}");
    assert_eq!(
        summary.calls.load(Ordering::SeqCst),
        0,
        "shadow 空 plan 也不得升级真实 Full"
    );
    assert_eq!(reason.requests.lock().len(), 1);
    let transcript = std::mem::take(&mut *ctx.session.transcript.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    let snapshot = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    assert!(snapshot.flags.values().all(|flags| !flags.excluded));
    assert_eq!(
        std::iter::from_fn(|| handles.try_observe())
            .filter(|event| matches!(event, ObserveEvent::MessagesCompacted { .. }))
            .count(),
        0
    );
}

#[tokio::test]
async fn test_manual_force_still_applies_full_when_shadow_enabled() {
    let (bound, mut ctx, _, summary, _) = make_case(Failure::Success, 0, false, None).await;
    ctx.compact
        .compact_config
        .as_mut()
        .expect("the as mut fixture result is required for this assertion")
        .shadow_mode_enabled = true;
    let mut transcript = std::mem::take(&mut *ctx.session.transcript.write());
    let mut failures = 0;
    let result = peri_agent::agent::compact_v2::run_compact(
        &mut transcript,
        Some(summary.as_ref()),
        ctx.compact
            .compact_config
            .as_ref()
            .expect("the as ref fixture result is required for this assertion"),
        false,
        &peri_agent::agent::compact_v2::ContextPressure {
            estimated_tokens: 109_000,
            context_window: 100_000,
            output_reserve: 0,
            predicted_tool_growth: 0,
            safety_buffer: 0,
            cache_hit_rate: 0.0,
        },
        true,
        &mut failures,
        bound
            .repo
            .path()
            .to_str()
            .expect("the fixture text must be valid UTF-8"),
        None,
    )
    .await;
    assert!(result.outcome().is_full_applied());
    assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
    assert!(result.failure.is_none());
}

#[tokio::test]
async fn test_cancel_on_provider_failure_leaves_no_micro_projection() {
    // 新契约：Full provider 调用期间取消，本轮 Micro 从未提交，取消优先。
    let (bound, ctx, reason, summary, _) =
        make_case(Failure::Http, usize::MAX, true, Some(1)).await;
    let result = peri_agent::agent::stages::run_react_loop(ctx.clone(), 4).await;
    assert!(matches!(result, LoopResult::Interrupted), "{result:?}");
    assert!(reason.requests.lock().is_empty());
    assert_eq!(summary.calls.load(Ordering::SeqCst), 1);
    let transcript = std::mem::take(&mut *ctx.session.transcript.write());
    transcript
        .flush_persistence()
        .await
        .expect("the flush persistence fixture result is required for this assertion");
    let snapshot = bound
        .resources
        .load_session_snapshot(&bound.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion");
    assert_eq!(snapshot.payloads.len(), 27);
    assert!(
        snapshot
            .flags
            .values()
            .all(|flags| flags.projection.is_none()),
        "提交前取消不得留下本轮 Micro projection"
    );
    assert!(snapshot.flags.values().all(|flags| !flags.excluded));
}

#[tokio::test]
async fn test_force_with_zero_retry_budget_reports_exhaustion_without_model_call() {
    let (bound, mut ctx, _, summary, _) = make_case(Failure::Success, 0, false, None).await;
    ctx.compact
        .compact_config
        .as_mut()
        .expect("the as mut fixture result is required for this assertion")
        .max_consecutive_failures = 0;
    let mut transcript = std::mem::take(&mut *ctx.session.transcript.write());
    let mut failures = 0;
    let result = peri_agent::agent::compact_v2::run_compact(
        &mut transcript,
        Some(summary.as_ref()),
        ctx.compact
            .compact_config
            .as_ref()
            .expect("the as ref fixture result is required for this assertion"),
        false,
        &peri_agent::agent::compact_v2::ContextPressure {
            estimated_tokens: 0,
            context_window: u32::MAX,
            output_reserve: 0,
            predicted_tool_growth: 0,
            safety_buffer: 0,
            cache_hit_rate: 0.0,
        },
        true,
        &mut failures,
        bound
            .repo
            .path()
            .to_str()
            .expect("the fixture text must be valid UTF-8"),
        None,
    )
    .await;
    assert!(matches!(
        result.failure,
        Some(AgentError::CompactRetriesExhausted { attempts: 0, .. })
    ));
    assert_eq!(summary.calls.load(Ordering::SeqCst), 0);
    assert_eq!(transcript.visible_messages().len(), 1);
}

#[tokio::test]
async fn test_exhausted_full_budget_does_not_fail_low_pressure_disabled_or_shadow() {
    let (bound, ctx, _, summary, _) = make_case(Failure::Success, 0, false, None).await;
    let mut transcript = std::mem::take(&mut *ctx.session.transcript.write());
    for (tokens, disabled, shadow) in [
        (1_000, false, false),
        (109_000, true, false),
        (109_000, false, true),
    ] {
        let config = CompactConfig {
            max_consecutive_failures: 0,
            auto_compact_enabled: !disabled,
            shadow_mode_enabled: shadow,
            ..Default::default()
        };
        let mut failures = 0;
        let result = peri_agent::agent::compact_v2::run_compact(
            &mut transcript,
            Some(summary.as_ref()),
            &config,
            false,
            &peri_agent::agent::compact_v2::ContextPressure {
                estimated_tokens: tokens,
                context_window: 100_000,
                output_reserve: 0,
                predicted_tool_growth: 0,
                safety_buffer: 0,
                cache_hit_rate: 0.0,
            },
            false,
            &mut failures,
            bound
                .repo
                .path()
                .to_str()
                .expect("the fixture text must be valid UTF-8"),
            None,
        )
        .await;
        assert!(
            result.failure.is_none(),
            "无需 Full 的分支不应因预算耗尽失败"
        );
        assert!(!result.outcome().has_applied_change());
    }
    assert_eq!(summary.calls.load(Ordering::SeqCst), 0);
    assert_eq!(transcript.visible_messages().len(), 1);
}
include!("compact_failure_adversarial/summary_text_cases.rs");
