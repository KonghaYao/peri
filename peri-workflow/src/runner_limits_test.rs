//! Runner 退出时回收执行上限状态的回归。

use std::sync::{Arc, Mutex};

use crate::journal::WorkflowJournalStore;
use crate::progress::WorkflowProgressStore;
use crate::protocol::{AgentRunParams, AgentRunResult, WorkflowLimits};
use crate::runner::{AgentExecutor, WorkflowInput, WorkflowRunner};

#[tokio::test]
async fn runner_forgets_execution_limits_when_run_exits_with_error() {
    struct ForgetRecordingExecutor(Arc<Mutex<Vec<String>>>);

    #[async_trait::async_trait]
    impl AgentExecutor for ForgetRecordingExecutor {
        async fn execute(&self, _params: AgentRunParams) -> AgentRunResult {
            unreachable!("resume failure must not execute agents")
        }

        fn forget_run(&self, run_id: &str) {
            self.0.lock().unwrap().push(run_id.to_string());
        }
    }

    let tmp = tempfile::TempDir::new().expect("temp dir");
    let cwd = tmp.path().to_str().expect("utf8 temp path");
    let forgotten = Arc::new(Mutex::new(Vec::new()));
    let executor: Arc<dyn AgentExecutor> =
        Arc::new(ForgetRecordingExecutor(Arc::clone(&forgotten)));
    let runner = WorkflowRunner::new(executor, cwd, None);
    let journal = Arc::new(WorkflowJournalStore::new(cwd));
    let progress = Arc::new(WorkflowProgressStore::new());
    let (done_tx, _done_rx) = tokio::sync::watch::channel(None);
    let (_kill_tx, kill_rx) = tokio::sync::oneshot::channel();
    let input = WorkflowInput {
        script: "export const meta = { name: 'missing', description: 'missing' }".into(),
        args: None,
        max_concurrency: 3,
        budget_total: None,
        limits: WorkflowLimits::default(),
        workflow_name: "missing".into(),
        resume_from: Some("source".into()),
        write_intent: None,
        git_observation: Default::default(),
    };
    let result = runner
        .run(
            "run-forget".into(),
            input,
            progress,
            journal,
            done_tx,
            kill_rx,
        )
        .await;
    assert!(result.is_err());
    assert_eq!(
        *forgotten.lock().unwrap(),
        vec!["run-forget".to_string()],
        "runner exit must clear the run's execution limits"
    );
}
