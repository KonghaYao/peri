mod background_task_registry;

#[path = "task_projection.rs"]
mod task_projection;
use task_projection as projection;
#[path = "registration.rs"]
mod registration;
#[path = "settlement.rs"]
mod settlement;

#[path = "cancel.rs"]
mod cancel;

#[cfg(test)]
#[path = "projection_retention_test.rs"]
mod projection_retention_tests;
pub use background_task_registry::BackgroundRegistryError;

pub use background_task_registry::BgCancelHandle;

pub use background_task_registry::BackgroundTask;

pub use background_task_registry::BackgroundTaskStatus;

pub use background_task_registry::BgTaskInfo;

pub use background_task_registry::BackgroundTaskRegistry;

impl BackgroundTaskRegistry {
    /// A lead awaiting a live worker is still executing its assignment. Orphaned
    /// tickets, cancelled agents and ordinary background jobs need bounded cleanup.
    pub(crate) fn waiting_on_live_workers(&self) -> bool {
        use peri_acp_types::tasks::BgTaskKind;

        self.tasks.lock().values().any(|task| {
            task.kind == BgTaskKind::Agent
                && matches!(task.status, BackgroundTaskStatus::Running)
                && task.agent_inbox.is_some()
                && task.cancel_token.as_ref().is_some_and(|t| !t.is_cancelled())
                && !matches!(&task.cancel_handle, BgCancelHandle::Abort(handle) if handle.is_finished())
        })
    }
}
