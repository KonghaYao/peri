use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

#[test]
fn prediction_keeps_actual_trigger_execution_and_separate_call_purpose() {
    let execution = peri_acp_types::session::ExecutionBinding {
        turn_id: peri_acp_types::session::TurnId::new(),
        attempt_id: peri_acp_types::identity::AttemptId::new(),
    };
    let context = super::prediction_call_context("session-one", execution.clone());
    assert_eq!(context.owner, "session-one");
    assert_eq!(context.execution, execution.attempt_id.to_string());
    assert_eq!(context.call, "prediction:0");
    assert_eq!(context.purpose, "prediction");
    assert_eq!(context.parent, None);
}

/// [回归测试] 关停方持 sessions 锁等待任务收摊时，预测任务必须立刻放弃等锁。
///
/// 旧行为：任务继续排队等同一把锁；关停方（`session/close` →
/// `SessionEnvironment::shutdown`）在同一段代码里等它结束，双方互等，只能耗完
/// 协作宽限（5s）被强杀——Windows 的 print 用例因此顶穿预算。
#[tokio::test]
async fn test_lock_is_abandoned_once_shutdown_begins() {
    let sessions = Arc::new(Mutex::new(0usize));
    // 关停路径：先持锁，再取消 scope（`HostTaskOwner::begin_shutdown`），然后等任务。
    let _holder = sessions.lock().await;
    let shutdown = CancellationToken::new();
    let waiter = {
        let sessions = Arc::clone(&sessions);
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            super::lock_or_shutdown(&sessions, &shutdown)
                .await
                .is_some()
        })
    };
    tokio::task::yield_now().await;
    shutdown.cancel();

    let acquired = tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("关停开始后预测任务不得继续等 sessions 锁（会与关停方互等到强杀）");
    assert!(!acquired.unwrap(), "关停开始即放弃本轮预测");
}

/// 未关停时锁照常取到：放弃只针对关停，不是把所有预测都丢掉。
#[tokio::test]
async fn test_lock_is_taken_while_scope_is_open() {
    let sessions = Mutex::new(7usize);
    let guard = super::lock_or_shutdown(&sessions, &CancellationToken::new()).await;
    assert_eq!(*guard.expect("未关停时应取到锁"), 7);
}

fn frozen_with_prediction(prediction_enabled: bool) -> peri_agent::session::FrozenContext {
    peri_agent::session::FrozenContext::builder()
        .meta_harness(peri_acp_types::meta_harness::MetaHarnessState {
            prediction_enabled,
            ..Default::default()
        })
        .build()
}

/// 默认（未配置）与显式 true 都准入；只有冻结的 false 在调度前短路。
#[test]
fn prediction_admission_follows_frozen_meta_harness() {
    use peri_agent::session::exec::executor::FrozenSessionData;

    let default_frozen = FrozenSessionData::from_frozen_parts(
        peri_agent::session::FrozenContext::builder()
            .meta_harness(peri_acp_types::meta_harness::MetaHarnessState::default())
            .build(),
        None,
    );
    assert!(
        super::prediction_admitted(Some(&default_frozen)),
        "未配置时预测默认开启"
    );

    let enabled = FrozenSessionData::from_frozen_parts(frozen_with_prediction(true), None);
    assert!(super::prediction_admitted(Some(&enabled)));

    let disabled = FrozenSessionData::from_frozen_parts(frozen_with_prediction(false), None);
    assert!(
        !super::prediction_admitted(Some(&disabled)),
        "冻结值为 false 时不得调度预测"
    );

    assert!(
        super::prediction_admitted(None),
        "缺 frozen 的异常会话按默认开启，不改变既有行为"
    );
}
