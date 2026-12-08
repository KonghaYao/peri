//! Unit tests for the shared bootstrap task lifecycle primitives.

use tokio::task::JoinHandle;

use super::task_end;

#[tokio::test]
async fn task_end_keeps_error_and_join_failure() {
    assert_eq!(
        task_end("test", Ok(Ok(()))),
        "test stopped without an error"
    );

    let error: JoinHandle<Result<(), String>> = tokio::spawn(async { Err("boom".to_owned()) });
    assert_eq!(task_end("test", error.await), "boom");

    let cancelled: JoinHandle<Result<(), String>> =
        tokio::spawn(std::future::pending::<Result<(), String>>());
    cancelled.abort();
    let join_error = cancelled
        .await
        .expect_err("an aborted task must not join successfully");
    assert!(
        task_end("test", Err(join_error)).starts_with("test task failed: "),
        "a join failure must keep the component and the join error"
    );
}
