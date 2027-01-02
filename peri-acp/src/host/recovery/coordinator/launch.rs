//! 响应发出后的执行放行：`Prepared → Launched`、续跑请求与失败回滚。

use std::sync::Arc;

use peri_acp_types::recovery::RecoveryReport;
use peri_acp_types::thread::ThreadId;

use super::{AdmissionPhase, AdmittedRecovery, HostSessionRecovery};
use crate::host::activation;
use crate::session::executor::ContinuationRequest;

impl HostSessionRecovery {
    /// 会话响应发出后放行执行：逐 thread `allow + ensure_listener + continuation`。
    ///
    /// 根与冷 child 各自启动自己的 turn；child 的续跑请求携带父 thread，turn 结束后
    /// 由 continuation scheduler 把结果通知投递回父级持久队列。
    pub(crate) async fn launch(&self, report: &RecoveryReport) {
        if report.entered_thread_id == report.root_thread_id
            && report.skipped.iter().any(|skip| {
                skip.thread_id == report.root_thread_id
                    && skip.reason == peri_acp_types::recovery::RecoverySkipReason::Idle
            })
        {
            if let Some(id) = self.manager.session_id_for_thread(&report.root_thread_id) {
                if let Err(error) =
                    activation::observe_resumed(&id, &self.sessions, &self.cfg, &self.cont_tx)
                {
                    tracing::warn!(session_id = %id, error = %error.message, "could not retain session inbox after resume");
                }
            }
        }
        for thread_id in &report.recovered {
            // Prepared → Launched 原子推进：二次 launch 看到 Launched 就不再发 continuation。
            let prepared = {
                let Some(mut entry) = self.admitted.get_mut(thread_id) else {
                    continue;
                };
                if entry.phase != AdmissionPhase::Prepared {
                    continue;
                }
                entry.phase = AdmissionPhase::Launched;
                AdmittedRecovery {
                    generation: entry.generation,
                    session_id: entry.session_id.clone(),
                    phase: AdmissionPhase::Launched,
                }
            };
            // 只有 continuation 真正进入调度器才保留 Launched；任何跳过都撤销本次
            // 准入，否则下一次显式进入会把它误判成永久 AlreadyRunning。
            if !self.launch_prepared(&prepared).await {
                self.rollback_launch(thread_id, &prepared);
            }
        }
    }

    /// 启动没有真正交出执行：按同代次快照撤销 Launched 占位。
    fn rollback_launch(&self, thread_id: &ThreadId, admission: &AdmittedRecovery) {
        self.admitted.remove_if(thread_id, |_, current| {
            current.generation == admission.generation
                && current.session_id == admission.session_id
                && current.phase == AdmissionPhase::Launched
        });
    }

    /// 返回是否已把执行交给 continuation 调度器。
    async fn launch_prepared(&self, prepared: &AdmittedRecovery) -> bool {
        let Some(state) = self.lifecycle(&prepared.session_id).await else {
            tracing::warn!(
                session_id = %prepared.session_id,
                "recovery launch skipped: session state disappeared"
            );
            return false;
        };
        if state.generation != prepared.generation {
            tracing::warn!(
                session_id = %prepared.session_id,
                "recovery launch skipped: session generation changed"
            );
            return false;
        }
        if state.closing || state.turn_active {
            tracing::warn!(
                session_id = %prepared.session_id,
                closing = state.closing,
                turn_active = state.turn_active,
                "recovery launch skipped: lifecycle moved on"
            );
            return false;
        }
        let Some(runtime) = self.manager.get_session(&prepared.session_id) else {
            return false;
        };
        let activation = Arc::clone(&runtime.activation);
        drop(runtime);
        // 仅显式启动门可以放行准备完成后曾被其他尝试抑制的提醒。
        // 之后到达的重复调度提示必须与普通监听器共用准入判定。
        if !activation.is_allowed() || !activation.try_allow() {
            tracing::debug!(
                session_id = %prepared.session_id,
                "recovery launch skipped: activation is not allowed"
            );
            return false;
        }
        if let Err(error) = activation::ensure_listener(
            &prepared.session_id,
            &self.sessions,
            self.cfg.as_ref(),
            self.cont_tx.as_ref(),
        ) {
            tracing::warn!(
                session_id = %prepared.session_id,
                code = error.code,
                error = %error.message,
                "recovery launch skipped: listener could not start"
            );
            return false;
        }
        if self
            .cont_tx
            .send(ContinuationRequest {
                session_id: prepared.session_id.clone(),
                recovery: true,
            })
            .is_err()
        {
            tracing::warn!(
                session_id = %prepared.session_id,
                "recovery launch skipped: continuation scheduler is gone"
            );
            return false;
        }
        // 早失败（Receive 之前）由 dispatch 写进程内标记；下一次显式进入读取它并重试。
        true
    }

    /// 仅测试：该 thread 是否仍有 Launched 占位（跳过路径不得永久占位）。
    #[cfg(test)]
    pub(crate) fn has_launched_admission(&self, thread_id: &ThreadId) -> bool {
        self.admitted
            .get(thread_id)
            .is_some_and(|entry| entry.phase == AdmissionPhase::Launched)
    }
}
