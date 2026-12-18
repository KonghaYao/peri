//! 执行上限事实按 run 回收：多 run / 失败 / 取消后 `forget_run` 必须清空表。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::workflow::{AgentExecutor, AgentRunResult};

use super::settlement_tests::{params, workflow_context, CWD, PARENT};
use crate::agent::workflow::WorkflowAgentExecutor;

struct SwitchModel {
    next: AtomicUsize,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl peri_model::Model for SwitchModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        peri_model::ModelCapabilities::default()
    }

    async fn stream(
        &self,
        _request: peri_model::ModelRequest,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        let call = self.next.fetch_add(1, Ordering::SeqCst);
        match call {
            0 => {
                let response = peri_model::ModelResponse::try_new(
                    peri_model::ModelMessage::assistant_text("done"),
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
            }
            1 => Err(peri_model::ModelError::http_status(
                400,
                "fixture",
                None::<&str>,
            )),
            _ => {
                self.entered.notify_one();
                self.release.notified().await;
                Err(peri_model::ModelError::http_status(
                    500,
                    "released",
                    None::<&str>,
                ))
            }
        }
    }
}

/// 多 run / 多退出路径（成功、失败、被取消 drop）都会记录 limits；`forget_run`
/// 必须逐个回收并在最后清空整张表。
#[tokio::test]
async fn forget_run_clears_limits_from_multiple_runs_and_exit_paths() {
    let resources = crate::session::test_resources::mock::MockSessionResources::new();
    resources.register_bound_session(PARENT, CWD);
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let model: Arc<dyn peri_model::Model> = Arc::new(SwitchModel {
        next: AtomicUsize::new(0),
        entered: Arc::clone(&entered),
        release,
    });
    let ctx = workflow_context(
        CWD.into(),
        resources.clone() as Arc<dyn SessionResources>,
        model,
    );
    let executor = Arc::new(WorkflowAgentExecutor::new(ctx));

    let mut success_params = params();
    success_params.run_id = "run-success".into();
    let success = executor.execute(success_params).await;
    assert!(matches!(success, AgentRunResult::Ok { .. }), "{success:?}");
    assert!(
        executor.execution_limits("run-success", 1).is_some(),
        "successful run must record limits"
    );

    let mut failed_params = params();
    failed_params.run_id = "run-failed".into();
    let failed = executor.execute(failed_params).await;
    assert!(matches!(failed, AgentRunResult::Dead { .. }), "{failed:?}");
    assert!(
        executor.execution_limits("run-failed", 1).is_some(),
        "failed run must keep limits until the task forgets the run"
    );

    let mut dropped_params = params();
    dropped_params.run_id = "run-dropped".into();
    let mut handle = tokio::spawn({
        let executor = Arc::clone(&executor);
        async move { executor.execute(dropped_params).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::select! {
            () = entered.notified() => {}
            finished = &mut handle => {
                panic!("executor finished before reaching the abort gate: {finished:?}");
            }
        }
    })
    .await
    .expect("executor never reached the abort gate");
    handle.abort();
    assert!(
        matches!(handle.await, Err(error) if error.is_cancelled()),
        "aborted run must join as cancelled"
    );
    assert!(
        executor.execution_limits("run-dropped", 1).is_some(),
        "cancelled run must keep limits until the task forgets the run"
    );
    assert_eq!(executor.execution_limits_len(), 3);

    executor.forget_run("run-success");
    assert!(executor.execution_limits("run-success", 1).is_none());
    assert_eq!(executor.execution_limits_len(), 2);

    executor.forget_run("run-failed");
    executor.forget_run("run-dropped");
    assert!(executor.execution_limits("run-failed", 1).is_none());
    assert!(executor.execution_limits("run-dropped", 1).is_none());
    assert_eq!(
        executor.execution_limits_len(),
        0,
        "limits table must be empty after forget_run"
    );
}
