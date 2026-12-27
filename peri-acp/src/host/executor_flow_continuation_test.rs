use crate::host::executor_flow_tests::execution_fixture;
#[cfg(not(windows))]
use crate::host::executor_flow_tests::CancelGateModel;
#[cfg(not(windows))]
use crate::host::executor_flow_tests::CapturePromptModel;
#[cfg(not(windows))]
use crate::host::executor_flow_tests::FatalModel;
use crate::host::executor_flow_tests::MockEventSink;
#[cfg(not(windows))]
use crate::host::executor_flow_tests::UsageModel;
use crate::session::event_sink::EventSink;
use crate::session::executor::PromptStopReason;
use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::messages::MessageContent;
#[cfg(not(windows))]
use peri_model::Model;
use std::sync::Arc;
use std::sync::Mutex;

// ── run_session_loop: AsyncContinuation 内部续跑（非 keepgoing）─────────────

/// [AsyncContinuation] 内部续跑（continuation=true）不把空 user prompt 当
/// keepgoing：空历史 + 空 prompt 仍进入 agent 管线（绕过 keepgoing 空历史
/// short-circuit——后者会直接返回 ok=true/EndTurn）。
#[tokio::test]
async fn test_continuation_bypasses_keepgoing_short_circuit() {
    // Arrange：预取消 token，保证进入管线后快速中断（不触发真实 LLM 调用）
    let ctx = crate::host::executor_flow_tests::make_session_context("test-continuation").await;
    ctx.cancel.cancel();
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let mock_sink = Arc::new(MockEventSink::new());
    let turn = crate::host::executor_flow_tests::make_turn_input(
        Arc::clone(&mock_sink) as Arc<dyn EventSink>,
        MessageContent::text(""),
        true,
        vec![],
        stage_build,
    );

    // Act
    let result =
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx, turn).await;

    // Assert：未走 keepgoing 短路（短路会返回 ok=true/EndTurn 且不构建 agent），
    // 而是进入管线后被预取消 token 中断（ok=false/Cancelled）。
    assert!(!result.ok, "continuation 不得走 keepgoing 空历史短路");
    assert_eq!(
        result.stop_reason,
        PromptStopReason::Cancelled,
        "进入管线后被预取消 token 中断"
    );
}

/// [Seam 2 / 验收⑤] turn 终态唯一 + terminal 事件位于 turn 全部输出之后。
///
/// §9 事件契约（docs/top-level.md）：terminal 事件必须位于该 turn 全部输出
/// 事件之后；turn 终态唯一（Completed 或 Interrupted）。本测试走预取消中断
/// 路径（Interrupted 终态）：断言 AttemptStarted/AttemptEnded 各恰好一次、
/// AttemptEnded 是事件流最后一条且 status=Interrupted、协议出口 push_done
/// 恰好一次且 stop_reason=cancelled（与 AttemptEnded 语义一致）。
#[tokio::test]
async fn test_turn_terminal_state_unique_and_last() {
    // Arrange：预取消 token，进入管线后立即中断（不触发真实 LLM 调用）
    let mock_sink = Arc::new(MockEventSink::new());
    let ctx = crate::host::executor_flow_tests::make_session_context("test-turn-terminal").await;
    ctx.cancel.cancel();
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let turn = crate::host::executor_flow_tests::make_turn_input(
        Arc::clone(&mock_sink) as Arc<dyn EventSink>,
        MessageContent::text(""),
        true,
        vec![],
        stage_build,
    );

    // Act
    let result =
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx, turn).await;

    // Assert：终态唯一（Interrupted）
    assert!(!result.ok);
    assert_eq!(result.stop_reason, PromptStopReason::Cancelled);

    // terminal 事件唯一且位于全部输出之后
    let events = mock_sink.pushed_events.lock().unwrap();
    assert!(
        !events.is_empty(),
        "进入管线后应产生事件流（至少 AttemptStarted + AttemptEnded）"
    );
    let started = events
        .iter()
        .filter(|e| e.contains("\"attempt_started\""))
        .count();
    let ended = events
        .iter()
        .filter(|e| e.contains("\"attempt_ended\""))
        .count();
    assert_eq!(started, 1, "每个 turn 恰好一个 AttemptStarted");
    assert_eq!(ended, 1, "每个 turn 恰好一个 terminal 事件（终态唯一）");
    let last = events.last().expect("事件流非空");
    assert!(
        last.contains("\"attempt_ended\"") && last.contains("interrupted"),
        "terminal 事件必须位于该 turn 全部输出之后且 status=Interrupted: {last}"
    );
    drop(events);

    // 协议出口终态唯一，且与 AttemptEnded 语义一致
    assert_eq!(
        mock_sink.push_done_count(),
        1,
        "终态信号（push_done）必须恰好一次"
    );
    assert_eq!(
        mock_sink
            .push_done_stop_reasons
            .lock()
            .unwrap()
            .last()
            .cloned(),
        Some("cancelled".to_string()),
        "push_done 终态与 AttemptEnded(Interrupted) 语义一致"
    );
}

/// Root LlmCallEnd must cross the real forwarder before the session exposes
/// AgentDone/push_done. The gate holds the final usage event inside the
/// forwarder and proves the session cannot complete early.
#[cfg(not(windows))]
#[tokio::test]
async fn test_forwarder_barrier_orders_final_usage_before_done() {
    let model: Arc<dyn Model> = Arc::new(UsageModel);
    let mut ctx =
        crate::host::executor_flow_tests::make_session_context("test-forwarder-usage-barrier")
            .await;
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model)));
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let sink = Arc::new(MockEventSink::new());
    let mut turn = crate::host::executor_flow_tests::make_turn_input(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        MessageContent::text("finish with usage"),
        false,
        vec![],
        stage_build,
    );
    let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    turn.forwarder_launcher =
        crate::host::executor_flow_tests::make_gated_forwarder_launcher(reached_tx, release_rx);

    let task = tokio::spawn(async move {
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx, turn).await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), reached_rx)
        .await
        .expect("forwarder must observe final LlmCallEnd")
        .expect("barrier signal must remain connected");
    assert!(
        !task.is_finished(),
        "session must not publish terminal completion while final usage is gated"
    );
    release_tx.send(()).expect("release barrier");
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .expect("session completes after usage release")
        .expect("session task must not panic");
    assert!(result.ok);

    let operations = sink.operations.lock().unwrap();
    let usage_index = operations
        .iter()
        .position(|operation| operation.contains("llm_call_end"))
        .expect("final LlmCallEnd must reach the event sink");
    let done_index = operations
        .iter()
        .position(|operation| operation == "done:end_turn")
        .expect("session must publish done");
    assert!(
        usage_index < done_index,
        "UsageUpdate source must precede done"
    );
}

#[cfg(not(windows))]
#[tokio::test]
async fn test_forwarder_join_error_fails_turn_before_done_without_late_usage() {
    let model: Arc<dyn Model> = Arc::new(UsageModel);
    let mut ctx =
        crate::host::executor_flow_tests::make_session_context("test-forwarder-join-error").await;
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model)));
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let sink = Arc::new(MockEventSink::new());
    let mut turn = crate::host::executor_flow_tests::make_turn_input(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        MessageContent::text("finish with failed forwarder"),
        false,
        vec![],
        stage_build,
    );
    turn.forwarder_launcher = crate::host::executor_flow_tests::make_aborting_forwarder_launcher();

    let result =
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx, turn).await;
    assert!(!result.ok);
    assert!(result.failure.is_some());
    assert!(
        result.messages.iter().any(|message| {
            matches!(message, BaseMessage::Human { .. })
                && message.content().contains("finish with failed forwarder")
        }),
        "forwarder failure must preserve the current user message in PromptResult history"
    );
    assert!(
        result.messages.iter().any(|message| {
            matches!(message, BaseMessage::Ai { .. }) && message.content().contains("done")
        }),
        "forwarder failure must preserve the completed assistant message in PromptResult history"
    );

    let events: Vec<ExecutorEvent> = sink
        .pushed_events
        .lock()
        .unwrap()
        .iter()
        .map(|json| serde_json::from_str(json).unwrap())
        .collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ExecutorEvent::AttemptStarted { .. }))
            .count(),
        1,
        "forwarder failure must retain the unique AttemptStarted"
    );
    let ended: Vec<_> = events
        .iter()
        .filter(|event| matches!(event, ExecutorEvent::AttemptEnded { .. }))
        .collect();
    assert_eq!(ended.len(), 1, "forwarder failure needs one AttemptEnded");
    let ExecutorEvent::AttemptEnded {
        status, error_kind, ..
    } = ended[0]
    else {
        unreachable!("filtered to AttemptEnded")
    };
    assert_eq!(*status, peri_acp_types::event::AttemptStatus::Error);
    assert_eq!(
        *error_kind,
        Some(peri_acp_types::event::AttemptErrorKind::Internal)
    );

    let operations = sink.operations.lock().unwrap();
    let failure_index = operations
        .iter()
        .position(|operation| operation.contains("agent_execution_failed"))
        .expect("join error must publish AgentExecutionFailed");
    let terminal_index = operations
        .iter()
        .position(|operation| operation.contains("attempt_ended"))
        .expect("join error must publish AttemptEnded(Error/Internal)");
    let done_index = operations
        .iter()
        .position(|operation| operation == "done:end_turn")
        .expect("failed session must still terminate");
    assert!(failure_index < terminal_index && terminal_index < done_index);
    assert!(
        operations[done_index + 1..]
            .iter()
            .all(|operation| !operation.contains("llm_call_end")),
        "no UsageUpdate source may arrive after AgentDone"
    );
}

/// [回归测试] 取消发生在真实 ModelStream 已返回之后，ACP 仍必须
/// 对 PromptResult、AttemptEnded 和 push_done 给出唯一且一致的 cancelled 终态。
#[cfg(not(windows))]
#[tokio::test]
async fn test_cancel_during_reason_has_one_interrupted_terminal() {
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let model: Arc<dyn Model> = Arc::new(CancelGateModel {
        entered: Mutex::new(Some(entered_tx)),
    });
    let mut ctx =
        crate::host::executor_flow_tests::make_session_context("test-cancel-during-reason").await;
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model)));
    let cancel = ctx.cancel.clone();
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let sink = Arc::new(MockEventSink::new());
    let turn = crate::host::executor_flow_tests::make_turn_input(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        MessageContent::text("cancel while reasoning"),
        false,
        vec![],
        stage_build,
    );
    let task = tokio::spawn(async move {
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx, turn).await
    });
    entered_rx.await.expect("primary model stream 必须已返回");

    cancel.cancel();
    let result = task.await.expect("session loop task 不得 panic");

    assert!(!result.ok);
    assert_eq!(result.stop_reason, PromptStopReason::Cancelled);
    assert!(result.failure.is_none(), "用户取消不得产生 fatal failure");
    let events: Vec<ExecutorEvent> = sink
        .pushed_events
        .lock()
        .unwrap()
        .iter()
        .map(|json| serde_json::from_str(json).unwrap())
        .collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ExecutorEvent::AttemptStarted { .. }))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ExecutorEvent::AttemptEnded { .. }))
            .count(),
        1
    );
    assert!(events.iter().any(|event| matches!(
        event,
        ExecutorEvent::AttemptEnded {
            status: peri_acp_types::event::AttemptStatus::Interrupted,
            error_kind: Some(peri_acp_types::event::AttemptErrorKind::Interrupted),
            ..
        }
    )));
    assert!(!events
        .iter()
        .any(|event| matches!(event, ExecutorEvent::AgentExecutionFailed { .. })));
    assert_eq!(sink.push_done_count(), 1);
    assert_eq!(
        sink.push_done_stop_reasons.lock().unwrap().as_slice(),
        ["cancelled"]
    );
}

/// fatal 终态的兼容 failure 事件必须在唯一 AttemptEnded 之前，
/// 且与 PromptResult 共用同一份脱敏文案；done 仅在事件泵排空后发送。
#[cfg(not(windows))]
#[tokio::test]
async fn test_fatal_failure_precedes_turn_end_and_done() {
    let model: Arc<dyn Model> = Arc::new(FatalModel);
    let (mut ctx, controller) =
        crate::host::executor_flow_tests::make_session_context_with_controller(
            "test-fatal-terminal-order",
        )
        .await;
    let mut envelopes = controller.subscribe();
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model)));
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let sink = Arc::new(MockEventSink::new());
    let turn = crate::host::executor_flow_tests::make_turn_input(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        MessageContent::text("trigger fatal model error"),
        false,
        vec![],
        stage_build,
    );

    let result =
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx, turn).await;

    let failure = result.failure.expect("fatal model error 必须产生 failure");
    assert_eq!(
        failure.kind,
        peri_acp_types::session::ExecutionFailureKind::LlmHttp
    );
    assert_eq!(failure.http_status, Some(500));
    assert!(failure.public_message.contains("safe-request-id"));
    let operations = sink.operations.lock().unwrap();
    let failure_index = operations
        .iter()
        .position(|operation| operation.contains("agent_execution_failed"))
        .expect("必须发射 AgentExecutionFailed");
    let turn_end_index = operations
        .iter()
        .position(|operation| operation.contains("attempt_ended"))
        .expect("必须发射 AttemptEnded");
    let done_index = operations
        .iter()
        .position(|operation| operation == "done:end_turn")
        .expect("必须在 pump drain 后 push_done");
    assert!(failure_index < turn_end_index && turn_end_index < done_index);
    assert_eq!(
        operations
            .iter()
            .filter(|operation| operation.contains("attempt_ended"))
            .count(),
        1
    );
    let failure_event: ExecutorEvent = serde_json::from_str(&operations[failure_index]).unwrap();
    match failure_event {
        ExecutorEvent::AgentExecutionFailed { message } => {
            assert_eq!(message, failure.public_message)
        }
        other => panic!("预期 AgentExecutionFailed，got: {other:?}"),
    }
    let turn_end: ExecutorEvent = serde_json::from_str(&operations[turn_end_index]).unwrap();
    assert!(matches!(
        turn_end,
        ExecutorEvent::AttemptEnded {
            status: peri_acp_types::event::AttemptStatus::Error,
            error_kind: Some(peri_acp_types::event::AttemptErrorKind::LlmFailure),
            ..
        }
    ));

    let mut started = None;
    let mut failed = None;
    let mut ended = None;
    while let Ok(Some(message)) = envelopes.try_recv() {
        if message.envelope.session_id != "test-fatal-terminal-order" {
            continue;
        }
        match message.event {
            Some(ExecutorEvent::AttemptStarted { attempt_id, .. }) => {
                assert_eq!(message.envelope.attempt_id, attempt_id);
                started = Some(attempt_id);
            }
            Some(ExecutorEvent::AgentExecutionFailed { .. }) => {
                failed = Some(message.envelope.attempt_id.clone());
            }
            Some(ExecutorEvent::AttemptEnded { attempt_id, .. }) => {
                assert_eq!(message.envelope.attempt_id, attempt_id);
                ended = Some(attempt_id);
            }
            _ => {}
        }
    }
    let started = started.expect("fatal 执行路径必须发布 AttemptStarted");
    let failed = failed.expect("fatal 执行路径必须发布 AgentExecutionFailed");
    assert!(
        !failed.is_empty(),
        "失败 envelope 必须携带本次执行的真实 attempt_id"
    );
    assert!(
        !started.is_empty(),
        "AttemptStarted 必须携带本次执行的真实 attempt_id"
    );
    assert_eq!(
        failed, started,
        "失败 envelope 的 attempt_id 必须等于 AttemptStarted 的真实 ID"
    );
    assert_eq!(
        ended.as_deref(),
        Some(started.as_str()),
        "AttemptEnded 与 AttemptStarted 的真实 ID 必须相等"
    );
    assert!(
        uuid::Uuid::parse_str(&started).is_ok(),
        "真实 AttemptId 必须是合法 UUID"
    );
}

/// [AsyncContinuation] 内部续跑不写入空 human prompt：Phase 6 跳过 Prompt push，
/// v2 MessageQueue 不出现消息；对比 keepgoing（非空历史）会 push 一条空 Prompt。
#[tokio::test]
async fn test_continuation_skips_empty_prompt_push() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "test-continuation-queue";
    let (ctx, sm) =
        crate::host::executor_flow_tests::make_session_context_with_manager(session_id, &tmp).await;
    ctx.cancel.cancel();
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let history = vec![BaseMessage::human("prior turn")];

    // Act 1：continuation=true（空 content + 非空历史）
    let turn = crate::host::executor_flow_tests::make_turn_input(
        Arc::new(MockEventSink::new()) as Arc<dyn EventSink>,
        MessageContent::text(""),
        true,
        history.clone(),
        stage_build.clone(),
    );
    let _ = crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx, turn).await;

    // Assert 1：队列无任何消息（未写空 human）
    let queue = sm
        .get_session(session_id)
        .expect("session 应存在")
        .v2_message_queue
        .clone();
    assert!(
        queue.drain_all_async().await.is_empty(),
        "continuation 不得向 v2 queue 写入空 human prompt"
    );

    // Act 2：keepgoing（continuation=false，同为空 content）——对比组
    let mut ctx2 = crate::host::executor_flow_tests::make_session_context(session_id).await;
    // `make_session_context` 的默认占用者（MockSessionAccess）持有本上下文 store 所在
    // 的临时目录：接管 session_access 时保留它，否则临时目录随 mock 析构被删除，
    // 让 v2 执行前的 snapshot 读取落在已删除的库文件上（读取报错即在 Phase 6 之前
    // 早退，空 Prompt 不入队）。
    let _fixture_access = ctx2.session_access.take();
    ctx2.session_access =
        Some(Arc::new(sm.clone()) as Arc<dyn peri_acp_types::session::SessionAccessPort>);
    // 与 `make_session_context_with_manager` 同一接管步：mailbox 挂到会话自己的
    // inbox（生产装配下两者恒为同一 queue），而不是 mock 的 inbox。
    execution_fixture::initialize_runtime(&mut ctx2, None);
    ctx2.cancel.cancel();
    let stage_build2 = crate::host::executor_flow_tests::make_stage_build(&ctx2);
    let turn2 = crate::host::executor_flow_tests::make_turn_input(
        Arc::new(MockEventSink::new()) as Arc<dyn EventSink>,
        MessageContent::text(""),
        false,
        history,
        stage_build2,
    );
    let result2 =
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx2, turn2).await;

    // 前置不变量：空 Prompt 入队在 v2 执行的 Phase 6，早于它的 snapshot 读取或
    // stage 装配一旦失败就带着 failure 直接返回（不入队）。先把这条报出来，避免
    // 夹具环境故障被读成「唤醒信号丢失」。
    assert!(
        result2.failure.is_none(),
        "keepgoing 前置步骤失败，空 Prompt 不可能入队：{:?}",
        result2
            .failure
            .as_ref()
            .map(|failure| failure.public_message.clone())
    );

    // Assert 2：keepgoing 必须 push 一条空 Prompt——这是唯一的唤醒信号
    // （Receive 消费计数 >0 才推进 Compact/Reason，ARC-KEEPGOING-001）。
    // 空 human 由 stages 跳过转录（append_messages_to_transcript 跳过空
    // Prompt），不产生空用户气泡、不写入空 human 历史。
    let drained = sm
        .get_session(session_id)
        .expect("session 应存在")
        .v2_message_queue
        .clone()
        .drain_all_async()
        .await;
    assert_eq!(drained.len(), 1, "keepgoing 应 push 一条空 Prompt 唤醒信号");
    assert_eq!(
        drained[0].kind,
        peri_acp_types::session::MessageKind::Prompt,
        "keepgoing 唤醒信号应为 Prompt kind"
    );
    assert_eq!(
        drained[0].source,
        peri_acp_types::session::MessageSource::UserInput,
        "keepgoing 唤醒信号应归属 UserInput"
    );
    assert!(
        drained[0]
            .message()
            .expect("keepgoing 唤醒信号应为 BaseMessage payload")
            .content()
            .is_empty(),
        "keepgoing 唤醒信号内容为空（用户未输入新文本）"
    );
    assert!(
        !result2.messages.iter().any(|message| matches!(
            message,
            BaseMessage::Human { content, .. } if content.is_empty()
        )),
        "keepgoing 不得把空 human 写入历史"
    );
}

/// [回归测试] keepgoing（空 content 的非 continuation prompt + 非空历史）必须
/// 驱动 ReAct loop 继续：空 Prompt 入 v2 queue 是唯一的唤醒信号（Receive 消费
/// 计数 >0 才推进到 Reason，ARC-KEEPGOING-001）。缺失该信号时循环在 Receive
/// 退出判断处直接 Completed——用户点「继续」表现为「一点就停」，无任何模型调用。
#[cfg(not(windows))]
#[tokio::test]
async fn test_keepgoing_empty_prompt_reaches_reason() {
    let session_id = "test-keepgoing-drives-loop";
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model: Arc<dyn Model> = Arc::new(CapturePromptModel {
        requests: Arc::clone(&requests),
    });
    let mut ctx = crate::host::executor_flow_tests::make_session_context(session_id).await;
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model)));
    let stage_build = crate::host::executor_flow_tests::make_stage_build(&ctx);
    let sink = Arc::new(MockEventSink::new());
    // 非空历史：不落入「空历史 + 空 prompt」短路，必须真实驱动一轮。
    let history = vec![BaseMessage::human("prior turn")];
    let turn = crate::host::executor_flow_tests::make_turn_input(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        MessageContent::text(""),
        false,
        history,
        stage_build,
    );

    let result =
        crate::host::executor_flow_tests::execution_fixture::run_session_loop(ctx, turn).await;

    assert!(
        result.ok,
        "keepgoing turn 应正常结束（EndTurn）；实际 stop_reason={:?} failure={:?}",
        result.stop_reason, result.failure
    );
    assert_eq!(
        requests.lock().unwrap().len(),
        1,
        "keepgoing 必须驱动一次模型调用（空 Prompt 入队 → Receive 消费 → Reason）"
    );
    // 空 Prompt 不进入 transcript，也不得产生空 human 历史。
    assert!(
        !result.messages.iter().any(|message| matches!(
            message,
            BaseMessage::Human { content, .. } if content.is_empty()
        )),
        "keepgoing 不得把空 human 写入历史"
    );
}
