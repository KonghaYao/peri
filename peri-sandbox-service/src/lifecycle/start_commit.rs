//! 启动提交：登记 Ready、持久化绑定与失败回滚在同一个 owned 任务里完成。
//!
//! 请求 future 在 `await` 处被丢弃（取消）时任务仍会跑完：要么绑定落盘并清理
//! 预留，要么回滚 Ready、停 worker 并记录 `failed`。不会留下「内存 Ready 而磁盘
//! 无绑定」的未提交状态供下一次 `reserve` 直接确认。
//!
//! 任务在 spawn **之前**取得该环境的提交锁（[`Manager::commit_lock`]），并持有到
//! 提交结算；`close` 在读取 `running`/绑定与 `forget` 前取同一把锁，因此并发的
//! `DELETE ?deleteData=true` 必然排在这一次提交之后，不会被写回旧绑定。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::*;

/// 把已启动的 worker 提交为 Ready。
///
/// worker 已经启动，提交任务负责登记 `running`。取消只能发生在提交之前（此时
/// 没有 Ready 投影），或提交之后（owned 任务保证已完成）。
pub(super) async fn commit_start(
    manager: &Manager,
    logical_env_id: &str,
    reservation: &Reservation,
    run_id: &str,
    worker: Arc<dyn Worker>,
    started_at: DateTime<Utc>,
) -> Result<SandboxDescription, SwarmError> {
    let running = Running {
        worker: Arc::clone(&worker),
        run_id: run_id.to_owned(),
        sandbox_id: reservation.sandbox_id.clone(),
        workspace_path: reservation.workspace_path.clone(),
        last_used_at: started_at,
        tasks_busy: Arc::new(AtomicBool::new(false)),
    };
    let commit_manager = manager.clone();
    let commit_id = logical_env_id.to_owned();
    let commit_reservation = reservation.clone();
    let commit_run_id = run_id.to_owned();
    // 提交锁必须在 spawn 之前取到：否则「任务已创建但还没被调度」的窗口里，
    // close 会越过这次提交去 forget，随后提交再把旧绑定写回。
    let commit_guard = manager.commit_lock(logical_env_id).lock_owned().await;
    let commit = tokio::spawn(async move {
        let _commit_guard = commit_guard;
        lock(&commit_manager.inner.state)
            .running
            .insert(commit_id.clone(), running);
        match commit_manager
            .persist_binding(
                &commit_id,
                &commit_reservation.sandbox_id,
                &commit_reservation.workspace_path,
                Some(&commit_run_id),
                started_at,
            )
            .await
        {
            Ok(()) => {
                lock(&commit_manager.inner.state)
                    .reservations
                    .remove(&commit_id);
                commit_manager.describe(&commit_id).await.ok_or_else(|| {
                    SwarmError::new(
                        ErrorCode::InternalError,
                        "started sandbox lost its description.",
                    )
                })
            }
            Err(error) => {
                lock(&commit_manager.inner.state).running.remove(&commit_id);
                // 绑定落盘失败：instance 必须清理，失败留在 failed 预留。
                let _ = worker.stop().await;
                commit_manager.mark_failed(
                    &commit_id,
                    &commit_reservation,
                    ErrorCode::BindingsInvalid,
                    error.to_string(),
                    started_at,
                );
                Err(error)
            }
        }
    });
    commit.await.map_err(|error| {
        SwarmError::new(
            ErrorCode::InternalError,
            format!("sandbox start commit task failed: {error}"),
        )
    })?
}
