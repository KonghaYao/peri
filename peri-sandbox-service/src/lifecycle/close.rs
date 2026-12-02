//! 关闭路径：删除屏障、提交代际 tombstone 与绑定清理。
//!
//! close 与 reserve/ensure 共用该环境的 start gate：close 开始后不再有新的启动或
//! 预留进入。绑定写入另由提交锁串行化：
//!
//! 1. 先取得提交锁——正在持锁的提交任务必须先完成它的写入；
//! 2. 在锁内递增代际（tombstone），此后才拿到锁的提交一律放弃；
//! 3. 结算已经开始执行、但尚未拿到锁的提交任务（它们在锁内看到新代际后退出）；
//! 4. 重新取得提交锁，完成 stop、目录删除与 `forget`/收尾写盘。
//!
//! 未开始执行的提交任务不等待：它们不持有锁、worker 或任何身份，拿到锁时会发现
//! 代际已变而直接退出。这样 close 不会把一个未调度的 future 当成必须推进的工作，
//! 也不会在持表锁时等待。

use std::path::Path;
use std::sync::Arc;

use super::*;

impl Manager {
    /// 关闭一个环境；`delete_data` 时同时删除目录与绑定。
    pub async fn close(
        &self,
        logical_env_id: &str,
        delete_data: bool,
    ) -> Result<CloseOutcome, SwarmError> {
        self.close_internal(logical_env_id, delete_data, false)
            .await
    }

    pub(super) async fn close_internal(
        &self,
        logical_env_id: &str,
        delete_data: bool,
        require_idle: bool,
    ) -> Result<CloseOutcome, SwarmError> {
        let serial = self.close_serial(logical_env_id);
        let _serial = serial.lock().await;
        // start gate 持到 close 结束：close 开始后不再有新的 reserve/ensure 进入。
        let gate = self.start_gate(logical_env_id);
        let _gate = gate.lock().await;
        self.begin_close(logical_env_id);
        let registration = CloseRegistration {
            manager: self,
            logical_env_id,
        };
        let outcome = if require_idle && !self.idle_reclaimable(logical_env_id).await {
            Ok(CloseOutcome {
                found: true,
                closed: false,
                deleted_data: false,
            })
        } else {
            self.close_locked(logical_env_id, delete_data).await
        };
        // 先清 closing 再放闸门：等到闸门的 `ensure`/`reserve` 不会落在
        // 「闸门已释放、closing 仍在」的窗口里，也不会与本次 close 的尾段交错。
        drop(registration);
        outcome
    }

    async fn close_locked(
        &self,
        logical_env_id: &str,
        delete_data: bool,
    ) -> Result<CloseOutcome, SwarmError> {
        // 1. 与正在持锁的提交串行：拿到锁即代表它已完成写盘与内存提交。
        {
            let _commit = self.commit_lock(logical_env_id).lock_owned().await;
            // 先置删除代际：之后才拿到锁的提交任务会丢弃自己的写入。
            self.inner.commits.advance(logical_env_id);
        }
        // 2. 结算已开始执行、但还没拿到锁的提交任务。提交锁已释放，它们能拿到锁
        //    并看到新代际后退出；未开始的任务不在此等待（它们同样无法写入）。
        self.inner.commits.settle_started(logical_env_id).await;
        // 3. 重新取得提交锁：stop、目录删除与 forget 期间不再有提交能落盘。
        let _commit = self.commit_lock(logical_env_id).lock_owned().await;
        // 删除屏障：写 lease 未结算前不触碰 instance、目录或绑定。
        self.writes_settled(logical_env_id).await;

        // 运行中的 entry 在停止成功前保留：`describe` 不会在进程仍存活时谎报
        // stopped，新的 ensure 也会先在 `when_close_settled` 等待本次 close。
        let running = {
            let state = lock(&self.inner.state);
            state.running.get(logical_env_id).map(|running| {
                (
                    Arc::clone(&running.worker),
                    running.sandbox_id.clone(),
                    running.workspace_path.clone(),
                    running.run_id.clone(),
                )
            })
        };
        let reservation = lock(&self.inner.state).reservations.remove(logical_env_id);
        let binding = self.inner.bindings.get(logical_env_id).await;
        if running.is_none() && self.inner.bindings.runtime_owned(logical_env_id).await? {
            return Err(SwarmError::new(
                ErrorCode::StopIncomplete,
                "previous runtime scope has no confirmed exit",
            ));
        }
        let found = running.is_some() || reservation.is_some() || binding.is_some();
        if !found {
            return Ok(CloseOutcome {
                found: false,
                closed: false,
                deleted_data: false,
            });
        }
        let sandbox_id = running
            .as_ref()
            .map(|(_, sandbox_id, _, _)| sandbox_id.clone())
            .or_else(|| {
                reservation
                    .as_ref()
                    .map(|reservation| reservation.sandbox_id.clone())
            })
            .or_else(|| binding.as_ref().map(|binding| binding.sandbox_id.clone()));

        let mut closed = false;
        if let Some((worker, sandbox_id, workspace_path, run_id)) = running {
            match worker.stop().await {
                Ok(()) => {
                    closed = true;
                    self.inner
                        .bindings
                        .set_runtime_owned(logical_env_id, false)
                        .await?;
                    lock(&self.inner.state).running.remove(logical_env_id);
                }
                Err(error) => {
                    let now = (self.inner.now)();
                    let failed = Reservation {
                        sandbox_id,
                        workspace_path,
                        last_run_id: Some(run_id),
                        state: SandboxState::Failed,
                        last_used_at: now,
                        last_error: Some(SandboxFailure {
                            code: ErrorCode::StopIncomplete.as_str().to_owned(),
                            message: error.message().to_owned(),
                        }),
                    };
                    {
                        let mut state = lock(&self.inner.state);
                        if !self.inner.bindings.is_v1() {
                            state.running.remove(logical_env_id);
                        }
                        state.reservations.insert(logical_env_id.to_owned(), failed);
                        state.blocked.insert(logical_env_id.to_owned());
                    }
                    return Err(SwarmError::new(
                        ErrorCode::StopIncomplete,
                        error.message().to_owned(),
                    ));
                }
            }
        }
        if delete_data {
            if let Some(sandbox_id) = sandbox_id.as_deref() {
                remove_sandbox_dir(&self.inner.root, sandbox_id).await?;
            }
        }
        lock(&self.inner.state).blocked.remove(logical_env_id);
        if delete_data {
            self.forget_binding_locked(logical_env_id).await?;
        } else if let Some(binding) = binding {
            let now = (self.inner.now)();
            self.persist_binding_locked(
                logical_env_id,
                &binding.sandbox_id,
                &binding.workspace_path,
                binding.last_run_id.as_deref(),
                now,
            )
            .await?;
        }
        Ok(CloseOutcome {
            found: true,
            closed,
            deleted_data: delete_data,
        })
    }
}

async fn remove_sandbox_dir(root: &Path, sandbox_id: &str) -> Result<(), SwarmError> {
    let path = root.join(sandbox_id);
    match tokio::fs::remove_dir_all(&path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SwarmError::new(
            ErrorCode::InternalError,
            format!(
                "cannot delete the sandbox directory {}: {error}",
                path.display()
            ),
        )),
    }
}

struct CloseRegistration<'a> {
    manager: &'a Manager,
    logical_env_id: &'a str,
}

impl Drop for CloseRegistration<'_> {
    fn drop(&mut self) {
        self.manager.end_close(self.logical_env_id);
    }
}
