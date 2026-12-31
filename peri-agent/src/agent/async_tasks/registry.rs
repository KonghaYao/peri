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
    /// A live child has a registration here until its result is delivered.
    /// Work left with a parked child can only wake that child's own queue.
    pub(super) fn expects_delivery(&self) -> bool {
        use peri_acp_types::tasks::TaskRegistrationReceipt;
        use std::sync::atomic::Ordering;

        let tasks = self.tasks.lock();
        let registrations = self.registrations.lock();
        {
            // Cancellation removes the UI task before its producer publishes
            // the cleanup result. During a retry the callback owns that result.
            let cleanup = self.cancelled_tasks_waiting_cleanup.lock();
            let pending = self.pending_deliveries.lock();
            if cleanup.keys().any(|id| {
                registrations
                    .get(id)
                    .is_some_and(|receipt| receipt.expects_delivery.load(Ordering::Acquire))
            }) || !pending.is_empty()
                || (self.settlements_in_flight.load(Ordering::SeqCst) != 0
                    && registrations.iter().any(|(id, receipt)| {
                        !receipt.is_settled()
                            && !tasks.contains_key(id)
                            && !cleanup.contains_key(id)
                    }))
            {
                return true;
            }
        }
        tasks.values().any(|task| {
            projection::is_active_status(&task.status)
                && registrations
                    .get(&task.id)
                    .is_none_or(|receipt| receipt.expects_delivery.load(Ordering::Acquire))
        })
    }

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
