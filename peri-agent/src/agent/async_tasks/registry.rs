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

#[derive(Default)]
pub(crate) struct ChildActivity {
    pub running_worker: bool,
    pub delivering_worker: bool,
    pub other: bool,
}

impl BackgroundTaskRegistry {
    /// Distinguish executing workers from terminal delivery and ordinary cleanup
    /// in one snapshot. A registered worker can finish while its lead is busy.
    pub(crate) fn child_activity(&self) -> ChildActivity {
        use peri_acp_types::tasks::BgTaskKind;

        let mut activity = ChildActivity::default();
        for task in self.tasks.lock().values() {
            if !projection::is_active_status(&task.status) {
                continue;
            }
            if task.kind == BgTaskKind::Agent && task.agent_inbox.is_some() {
                if matches!(task.status, BackgroundTaskStatus::Completing) {
                    activity.delivering_worker = true;
                    continue;
                }
                if task
                    .cancel_token
                    .as_ref()
                    .is_some_and(|t| !t.is_cancelled())
                    && !matches!(&task.cancel_handle, BgCancelHandle::Abort(handle) if handle.is_finished())
                {
                    activity.running_worker = true;
                    continue;
                }
            }
            activity.other = true;
        }
        activity
    }
}
