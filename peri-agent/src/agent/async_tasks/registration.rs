use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use peri_acp_types::tasks::{
    BgTaskKind, ExternalTaskOwner, PendingAgentWork, TaskOwnerHandle, TaskRegistrationReceipt,
    TaskRegistrationTicket,
};

use super::background_task_registry::TaskRegistration;
use super::BackgroundTask;
use crate::agent::async_tasks::registry::BackgroundRegistryError;
use crate::agent::async_tasks::registry::BackgroundTaskRegistry;

pub(super) struct RegistrationReceipt {
    task_id: String,
    owner_id: uuid::Uuid,
    source_identity: Option<String>,
    pub(super) initiator_session_id: parking_lot::RwLock<Option<String>>,
    settled: AtomicBool,
    started: AtomicBool,
    inbox: Option<std::sync::Weak<crate::agent::async_tasks::BackgroundAgentInbox>>,
    /// Monitor 一旦观察到终态，重试期间仍需投递，不能凭面板的 running/lost 推断。
    pub(super) expects_delivery: AtomicBool,
    host_lease: parking_lot::Mutex<Option<Arc<dyn Send + Sync>>>,
    pub(super) kind: BgTaskKind,
    pub(super) owner_session_id: Option<String>,
    pub(super) owner_identity: Option<String>,
}

impl RegistrationReceipt {
    pub(super) fn new(
        task_id: String,
        owner_id: uuid::Uuid,
        source_identity: Option<String>,
        task: &BackgroundTask,
        registration: &TaskRegistration,
        owner: Option<&ExternalTaskOwner>,
    ) -> Arc<Self> {
        let monitor = matches!(
            owner.map(|owner| &owner.handle),
            Some(TaskOwnerHandle::Monitor { .. })
        );
        Arc::new(Self {
            task_id,
            owner_id,
            source_identity,
            initiator_session_id: parking_lot::RwLock::new(task.initiator_session_id.clone()),
            settled: AtomicBool::new(false),
            started: AtomicBool::new(!matches!(registration, TaskRegistration::PendingStart)),
            inbox: task.agent_inbox.as_ref().map(Arc::downgrade),
            expects_delivery: AtomicBool::new(
                !monitor || matches!(registration, TaskRegistration::TerminalRecovery),
            ),
            host_lease: parking_lot::Mutex::new(None),
            kind: task.kind,
            owner_session_id: task.owner_session_id.clone(),
            owner_identity: task.owner_identity.clone(),
        })
    }

    pub(super) fn ticket(self: &Arc<Self>) -> TaskRegistrationTicket {
        TaskRegistrationTicket::from_receipt(self.clone())
    }
}

impl TaskRegistrationReceipt for RegistrationReceipt {
    fn task_id(&self) -> &str {
        &self.task_id
    }
    fn owner_id(&self) -> uuid::Uuid {
        self.owner_id
    }
    fn is_settled(&self) -> bool {
        self.settled.load(Ordering::Acquire)
    }
    fn source_identity(&self) -> Option<&str> {
        self.source_identity.as_deref()
    }
    fn initiator_session_id(&self) -> Option<String> {
        self.initiator_session_id.read().clone()
    }
    fn retain_agent_inbox<'a>(&'a self, pending: PendingAgentWork<'a>) -> PendingAgentWork<'a> {
        let Some(inbox) = self.inbox.as_ref().and_then(std::sync::Weak::upgrade) else {
            return pending;
        };
        Box::pin(async move { inbox.retain_if_pending(pending).await })
    }
}

impl BackgroundTaskRegistry {
    /// 按类型注册新任务（Shell / Workflow 有独立上限；Agent 不限额）
    pub fn register_with_kind(
        &self,
        task: BackgroundTask,
    ) -> Result<TaskRegistrationTicket, BackgroundRegistryError> {
        let _admission = self
            .scope
            .admit()
            .map_err(|_| BackgroundRegistryError::Closing)?;
        let limit = Self::kind_limit(task.kind);
        self.register_task(task, limit, TaskRegistration::Created, None, None)
    }

    pub(in crate::agent::async_tasks) fn register_pending_start(
        &self,
        task: BackgroundTask,
    ) -> Result<TaskRegistrationTicket, BackgroundRegistryError> {
        let _admission = self
            .scope
            .admit()
            .map_err(|_| BackgroundRegistryError::Closing)?;
        let limit = Self::kind_limit(task.kind);
        self.register_task(task, limit, TaskRegistration::PendingStart, None, None)
    }

    /// Caller holds scope admission across external process creation and registration.
    pub fn register_external_admitted(
        &self,
        task: BackgroundTask,
    ) -> Result<TaskRegistrationTicket, BackgroundRegistryError> {
        let limit = Self::kind_limit(task.kind);
        self.register_task(task, limit, TaskRegistration::Created, None, None)
    }

    pub(in crate::agent::async_tasks) fn register_external_task(
        &self,
        task: BackgroundTask,
        external_owner: Option<ExternalTaskOwner>,
        source_identity: String,
        terminal: bool,
    ) -> Result<TaskRegistrationTicket, BackgroundRegistryError> {
        // Existing source terminals may still need delivery while execution is
        // closing; this admission creates no new execution or external resource.
        let _admission = if terminal {
            None
        } else {
            Some(
                self.scope
                    .admit()
                    .map_err(|_| BackgroundRegistryError::Closing)?,
            )
        };
        let (limit, registration) = if terminal {
            (None, TaskRegistration::TerminalRecovery)
        } else {
            (Self::kind_limit(task.kind), TaskRegistration::Created)
        };
        self.register_task(
            task,
            limit,
            registration,
            Some(source_identity),
            external_owner,
        )
    }

    pub(in crate::agent::async_tasks) fn mark_execution_started(
        &self,
        ticket: &TaskRegistrationTicket,
    ) -> Result<(), BackgroundRegistryError> {
        let tasks = self.tasks.lock();
        self.validate_ticket(ticket)?;
        if ticket.is_settled()
            || !tasks.get(ticket.task_id()).is_some_and(|task| {
                matches!(
                    task.status,
                    crate::agent::async_tasks::registry::BackgroundTaskStatus::Running
                )
            })
        {
            return Err(BackgroundRegistryError::TaskNotFound(
                ticket.task_id().into(),
            ));
        }
        let registrations = self.registrations.lock();
        let receipt = registrations
            .get(ticket.task_id())
            .expect("validated registration");
        receipt
            .started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| BackgroundRegistryError::TaskAlreadyStarted(ticket.task_id().into()))?;
        Ok(())
    }

    pub(in crate::agent::async_tasks) fn withdraw_unstarted_registration(
        &self,
        ticket: &TaskRegistrationTicket,
    ) -> Result<bool, BackgroundRegistryError> {
        let mut tasks = self.tasks.lock();
        self.validate_ticket(ticket)?;
        if ticket.is_settled() {
            return Ok(false);
        }
        let receipt = self
            .registrations
            .lock()
            .get(ticket.task_id())
            .cloned()
            .expect("validated registration");
        if receipt.started.load(Ordering::Acquire) {
            return Err(BackgroundRegistryError::TaskAlreadyStarted(
                ticket.task_id().into(),
            ));
        }
        // The closed start gate is the proof that no execution/result exists.
        // Do not abort here: the producer still owns its startup/permit cleanup.
        if let Some(task) = tasks.remove(ticket.task_id()) {
            if let Some(inbox) = task.agent_inbox {
                inbox.close();
            }
            if let Some(cancel) = task.cancel_token {
                cancel.cancel();
            }
        }
        self.cancelled_tasks_waiting_cleanup
            .lock()
            .remove(ticket.task_id());
        self.unsettled_external.lock().remove(ticket.task_id());
        self.mark_registration_settled(ticket);
        let mut projection = self.projection.lock();
        let changed = projection
            .records
            .get_mut(ticket.task_id())
            .is_some_and(|record| {
                let changed = record.status != "cancelled";
                record.status = "cancelled".into();
                changed
            });
        let pruned = self.release_settled_registration(ticket.task_id())
            && projection.retire(ticket.task_id());
        if changed {
            self.push_event(
                &mut projection,
                peri_acp_types::tasks::BgRegistryEvent::Cancelled {
                    task_id: ticket.task_id().into(),
                    reason: "background preparation failed before execution".into(),
                },
            );
        } else if pruned {
            self.push_event(
                &mut projection,
                peri_acp_types::tasks::BgRegistryEvent::Updated {
                    task_id: ticket.task_id().into(),
                    status: "cancelled".into(),
                },
            );
        }
        drop(projection);
        drop(tasks);
        self.notify_activity_change();
        Ok(true)
    }

    pub(in crate::agent::async_tasks) fn retire_settled_projection(
        &self,
        ticket: &TaskRegistrationTicket,
    ) {
        let _tasks = self.tasks.lock();
        let task_id = ticket.task_id();
        let matches = self
            .registrations
            .lock()
            .get(task_id)
            .is_some_and(|receipt| ticket.same_registration(&receipt.ticket()));
        if matches && self.release_settled_registration(task_id) {
            let mut projection = self.projection.lock();
            let status = projection
                .records
                .get(task_id)
                .map(|record| record.status.clone());
            if projection.retire(task_id) {
                if let Some(status) = status {
                    self.push_event(
                        &mut projection,
                        peri_acp_types::tasks::BgRegistryEvent::Updated {
                            task_id: task_id.into(),
                            status,
                        },
                    );
                }
            }
        }
    }

    pub(in crate::agent::async_tasks) fn validate_ticket(
        &self,
        ticket: &TaskRegistrationTicket,
    ) -> Result<(), BackgroundRegistryError> {
        if ticket.owner_id() != self.registration_owner {
            return Err(BackgroundRegistryError::InvalidRegistration(
                ticket.task_id().into(),
            ));
        }
        if ticket.is_settled()
            || self
                .registrations
                .lock()
                .get(ticket.task_id())
                .is_some_and(|receipt| ticket.same_registration(&receipt.ticket()))
        {
            Ok(())
        } else {
            Err(BackgroundRegistryError::InvalidRegistration(
                ticket.task_id().into(),
            ))
        }
    }

    pub(in crate::agent::async_tasks) fn mark_registration_settled(
        &self,
        ticket: &TaskRegistrationTicket,
    ) {
        if let Some(receipt) = self.registrations.lock().get(ticket.task_id()) {
            if ticket.same_registration(&receipt.ticket()) {
                receipt.settled.store(true, Ordering::Release);
            }
        }
    }

    pub(in crate::agent::async_tasks) fn current_host_lease(&self) -> Option<Arc<dyn Send + Sync>> {
        self.host_lease
            .lock()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
    }

    pub(super) fn insert_registration(&self, receipt: Arc<RegistrationReceipt>) {
        let mut registrations = self.registrations.lock();
        // A continuation can start work after the initial Turn handed off
        // its slot. Serialize inheritance with the handoff and retirement.
        *receipt.host_lease.lock() = self.current_host_lease();
        registrations.insert(receipt.task_id.clone(), receipt);
    }

    pub(in crate::agent::async_tasks) fn retain_task_host(&self, lease: &Arc<dyn Send + Sync>) {
        let registrations = self.registrations.lock();
        // Only the open Turn and its unsettled registrations keep a host alive.
        *self.host_lease.lock() = Some(Arc::downgrade(lease));
        for receipt in registrations.values() {
            *receipt.host_lease.lock() = Some(Arc::clone(lease));
        }
    }

    // The producer ticket retains acceptance evidence after removal. There is
    // deliberately no terminal-ID set: pending work is the only registry owner.
    pub(super) fn release_settled_registration(&self, task_id: &str) -> bool {
        let mut registrations = self.registrations.lock();
        if !registrations
            .get(task_id)
            .is_some_and(|receipt| receipt.is_settled())
            || self.unsettled_external.lock().contains(task_id)
            || self
                .cancelled_tasks_waiting_cleanup
                .lock()
                .contains_key(task_id)
            || self.pending_deliveries.lock().contains_key(task_id)
        {
            return false;
        }
        if let Some(receipt) = registrations.remove(task_id) {
            // Producers may retain their tickets well beyond settlement.
            receipt.host_lease.lock().take();
        }
        let target = registrations.len().max(64);
        if registrations.capacity() > target.saturating_mul(2) {
            registrations.shrink_to(target);
        }
        true
    }
}
