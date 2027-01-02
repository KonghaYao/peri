//! Background compact scheduling event and cancellation reporting.

use crate::agent::events_v2::ObserveEvent;
use crate::messages::BaseMessage;
use std::sync::atomic::Ordering;

fn exchange(ctx: &crate::agent::stages::StageContext) -> crate::messages::MessageId {
    let mut transcript = ctx.session.transcript.write();
    transcript.append(BaseMessage::human("read-only"));
    transcript.append(BaseMessage::ai_with_tool_calls(
        "",
        vec![crate::messages::ToolCallRequest::new(
            "old",
            "Work",
            serde_json::json!({}),
        )],
    ));
    let result = transcript.append(BaseMessage::tool_result(
        "old",
        "historical data ".repeat(500),
    ));
    let receipt = transcript
        .request_receipt(&transcript.visible_model_messages().unwrap())
        .unwrap();
    let mut ai = BaseMessage::ai("inspected");
    receipt.bind(&mut ai);
    transcript.append(ai);
    transcript.append(BaseMessage::ai_with_tool_calls(
        "",
        vec![crate::messages::ToolCallRequest::new(
            "new",
            "Work",
            serde_json::json!({}),
        )],
    ));
    transcript.append(BaseMessage::tool_result("new", "must be read first"));
    transcript.append(BaseMessage::human("new instruction"));
    result
}

async fn step(ctx: &crate::agent::stages::StageContext) -> crate::error::AgentResult<bool> {
    super::run_compact(crate::agent::stages::CompactInput {
        context: ctx.clone(),
        has_tool_calls: false,
    })
    .await
    .map(|out| out.compacted)
}

#[tokio::test]
async fn scheduled_event_emitted_once_per_new_background_job() {
    let (_bound, mut ctx, _main, worker, mut events) = super::tests::make_scenario(0, false).await;
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .async_compact_threshold = 0.1;
    let _ = exchange(&ctx);
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    assert!(
        matches!(
            step(&ctx).await,
            Err(crate::error::AgentError::CompactPending)
        ),
        "复用在途任务时后续请求让出等待发布"
    );

    let scheduled = std::iter::from_fn(|| events.try_observe())
        .filter(|event| {
            matches!(
                event,
                ObserveEvent::CompactScheduled {
                    strategy: crate::agent::events::CompactStrategy::Async,
                    ..
                }
            )
        })
        .count();
    assert_eq!(
        scheduled, 1,
        "新建后台摘要任务发一次 CompactScheduled；复用在途任务不得重发"
    );
    assert!(
        ctx.compact.pending_compact.cancel(),
        "取消应报告丢弃了在途任务（调用方据此通知客户端清除压缩中状态）"
    );
    assert!(
        !ctx.compact.pending_compact.cancel(),
        "无任务时取消不再重复上报"
    );
}

#[tokio::test]
async fn failed_background_summary_publishes_compact_ended() {
    let (_bound, mut ctx, _main, worker, mut events) =
        super::tests::make_scenario(usize::MAX, false).await;
    ctx.compact
        .compact_config
        .as_mut()
        .unwrap()
        .async_compact_threshold = 0.;
    let _ = exchange(&ctx);
    worker.paused.store(true, Ordering::SeqCst);
    assert!(!step(&ctx).await.unwrap());
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.entered.notified())
        .await
        .unwrap();
    worker.paused.store(false, Ordering::SeqCst);
    let mut signal = ctx
        .compact
        .pending_compact
        .completion()
        .expect("pending summary");
    worker.release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(3), signal.changed())
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        !step(&ctx).await.unwrap(),
        "failed summary must not compact"
    );

    let observed: Vec<_> = std::iter::from_fn(|| events.try_observe()).collect();
    assert!(
        observed
            .iter()
            .any(|event| matches!(event, ObserveEvent::CompactScheduled { .. })),
        "调度时已发出 CompactScheduled"
    );
    assert!(
        observed
            .iter()
            .any(|event| matches!(event, ObserveEvent::CompactStarted { .. })),
        "发布阶段仍发 CompactStarted"
    );
    assert!(
        observed.iter().any(|event| matches!(
            event,
            ObserveEvent::CompactEnded {
                outcome: crate::agent::compact_v2::CompactOutcome::Failed,
                ..
            }
        )),
        "失败发布必须发出 CompactEnded 供客户端清除压缩中行"
    );
}
