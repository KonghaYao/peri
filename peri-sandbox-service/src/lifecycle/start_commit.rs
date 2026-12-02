//! 启动提交：登记 Ready、启动 worker、持久化绑定与失败回滚。
//!
//! 提交体由 [`Manager::run_commit`] 在 owned 任务里调用：任务先取得该环境的提交锁、
//! 校验代际，然后才进入这里。因此：
//!
//! - 请求 future 被取消不会丢下已启动的 worker：worker 在任务内、且在代际校验
//!   之后才启动，任务要么完成登记，要么在 close 的 tombstone 前根本不启动；
//! - 并发（例如被取消的 ensure 任务与一次新的 ensure）由提交锁串行化，先提交者
//!   登记 Ready，后来者看到已有运行实例后只补写绑定，不会覆盖所有者；
//! - 提交锁一直持有到写盘与内存登记完成，close 的 `forget` 必然排在其后。

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::*;

/// 把 `reservation` 启动为 Ready；全程持有提交锁。
pub(super) async fn commit_start(
    manager: &Manager,
    logical_env_id: &str,
    reservation: Reservation,
) -> Result<SandboxDescription, SwarmError> {
    // 先提交者已经登记了运行实例：后来者只刷新绑定，不重启 worker。
    if let Some((sandbox_id, workspace_path, run_id)) = manager.running_snapshot(logical_env_id) {
        let now = (manager.inner.now)();
        manager
            .persist_binding_locked(
                logical_env_id,
                &sandbox_id,
                &workspace_path,
                Some(&run_id),
                now,
            )
            .await?;
        return manager.describe(logical_env_id).await.ok_or_else(|| {
            SwarmError::new(
                ErrorCode::InternalError,
                "running sandbox lost its description.",
            )
        });
    }

    let workspace = PathBuf::from(&reservation.workspace_path);
    let sandbox_root = manager.inner.root.join(&reservation.sandbox_id);
    if let Err(error) = fs_guard::prepare_workspace(&manager.inner.root, &sandbox_root, &workspace)
    {
        let message = error.message().to_owned();
        let code = error.code();
        manager.mark_failed(
            logical_env_id,
            &reservation,
            code,
            message.clone(),
            (manager.inner.now)(),
        );
        return Err(SwarmError::new(code, message));
    }
    let run_id = new_run_id();
    let spec = WorkerSpec {
        sandbox_id: reservation.sandbox_id.clone(),
        run_id: run_id.clone(),
        workspace_path: workspace,
    };
    manager
        .inner
        .bindings
        .set_runtime_owned(logical_env_id, true)
        .await?;
    let worker = match manager.inner.launcher.start(spec).await {
        Ok(worker) => worker,
        Err(error) => {
            let code = error.code().as_error_code();
            if code != ErrorCode::StopIncomplete {
                manager
                    .inner
                    .bindings
                    .set_runtime_owned(logical_env_id, false)
                    .await?;
            }
            manager.mark_failed(
                logical_env_id,
                &reservation,
                code,
                error.message().to_owned(),
                (manager.inner.now)(),
            );
            return Err(SwarmError::new(code, error.message().to_owned()));
        }
    };
    let started_at = (manager.inner.now)();
    let running = Running {
        worker: Arc::clone(&worker),
        run_id: run_id.clone(),
        sandbox_id: reservation.sandbox_id.clone(),
        workspace_path: reservation.workspace_path.clone(),
        last_used_at: started_at,
        tasks_busy: Arc::new(AtomicBool::new(false)),
    };
    lock(&manager.inner.state)
        .running
        .insert(logical_env_id.to_owned(), running);
    match manager
        .persist_binding_locked(
            logical_env_id,
            &reservation.sandbox_id,
            &reservation.workspace_path,
            Some(&run_id),
            started_at,
        )
        .await
    {
        Ok(()) => {
            lock(&manager.inner.state)
                .reservations
                .remove(logical_env_id);
            manager.describe(logical_env_id).await.ok_or_else(|| {
                SwarmError::new(
                    ErrorCode::InternalError,
                    "started sandbox lost its description.",
                )
            })
        }
        Err(error) => {
            lock(&manager.inner.state).running.remove(logical_env_id);
            // 绑定落盘失败：instance 必须清理，失败留在 failed 预留。
            if worker.stop().await.is_ok() {
                manager
                    .inner
                    .bindings
                    .set_runtime_owned(logical_env_id, false)
                    .await?;
            } else if manager.inner.bindings.is_v1() {
                lock(&manager.inner.state)
                    .blocked
                    .insert(logical_env_id.to_owned());
            }
            manager.mark_failed(
                logical_env_id,
                &reservation,
                ErrorCode::BindingsInvalid,
                error.to_string(),
                started_at,
            );
            Err(error)
        }
    }
}
