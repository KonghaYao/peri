//! Boot-local permits and runs over durable workspace reservations.

pub(super) mod execution;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use peri_sandbox_protocol::{SRT_FINGERPRINT, SRT_VERSION, VAULT_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::bindings::{derive_sandbox_id, workspace_path};

use super::launch::Executor;
use super::policy::{Deployment, Plan, RequestPlan};
use super::registry::{env_id, session_id, Journal, Record, ReservationState};
use super::Error;

const CAPACITY: usize = 512;
const PERMIT_TTL: Duration = Duration::from_secs(30);

pub(super) struct Runtime {
    state: Mutex<State>,
    deployment: Deployment,
    executor: Arc<dyn Executor>,
    idle: Duration,
}

struct State {
    journal: Journal,
    boot: String,
    epoch: u64,
    accepting: bool,
    entries: HashMap<String, Entry>,
    operations: HashMap<Uuid, Operation>,
    new_reservations: usize,
}

struct Entry {
    row: Record,
    sandbox: String,
    workspace: String,
    phase: Phase,
    fenced_at: Option<u64>,
    gate: Arc<tokio::sync::Mutex<()>>,
    plan: Option<Plan>,
    permit: Option<Permit>,
    operation: Option<Uuid>,
    run: Option<Arc<execution::Run>>,
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Reserved,
    Prepared,
    Starting,
    Ready,
    Stopping,
    StopFailed,
    Closed,
    Expired,
    Failed,
}

impl Phase {
    fn unsettled(self) -> bool {
        matches!(self, Self::Starting | Self::Stopping | Self::StopFailed)
    }
}

struct Permit {
    key: zeroize::Zeroizing<String>,
    deadline: Instant,
    epoch: u64,
    operation: Uuid,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    #[serde(rename = "vault_runtime")]
    version: u8,
    boot_id: String,
    fence_epoch: u64,
    operation_id: Uuid,
    logical_env_id: String,
    sandbox_id: String,
    generation: i64,
    state: Phase,
    run_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Reserve {
    pub(super) boot_id: String,
    pub(super) generation: i64,
    pub(super) operation_id: Uuid,
    pub(super) session_id: String,
    pub(super) root_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Owner {
    pub(super) boot_id: String,
    pub(super) fence_epoch: u64,
    pub(super) generation: i64,
    pub(super) operation_id: Uuid,
    pub(super) session_id: String,
    pub(super) root_id: String,
    pub(super) sandbox_id: String,
    pub(super) workspace_path: String,
    pub(super) plan: Option<Plan>,
    pub(super) run_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Boot {
    pub(super) boot_id: String,
    pub(super) fence_epoch: u64,
}

impl Runtime {
    pub(super) fn new(
        journal: Journal,
        executor: Arc<dyn Executor>,
        deployment: Deployment,
        mut rows: Vec<Record>,
        idle_ms: u64,
    ) -> Result<Arc<Self>, Error> {
        let mut recovered = false;
        for row in &mut rows {
            if row.reservation_state == ReservationState::Closing {
                // Bootstrap already proved the previous whole scope empty.
                row.reservation_state = ReservationState::Closed;
                recovered = true;
            }
        }
        if recovered {
            journal.save(rows.iter())?;
        }
        let mut entries = HashMap::with_capacity(rows.len());
        for row in rows {
            entries.insert(row.logical_env_id.clone(), Entry::new(&journal.root, row)?);
        }
        Ok(Arc::new(Self {
            state: Mutex::new(State {
                journal,
                boot: boot_id(),
                epoch: 0,
                accepting: true,
                entries,
                operations: HashMap::new(),
                new_reservations: 0,
            }),
            deployment,
            executor,
            idle: Duration::from_millis(idle_ms),
        }))
    }

    fn lock(&self) -> Result<MutexGuard<'_, State>, Error> {
        self.state.lock().map_err(|_| Error::unconfirmed())
    }

    fn admitting(&self, state: &State) -> Result<(), Error> {
        self.executor.verify()?;
        if state.accepting {
            Ok(())
        } else {
            Err(Error::unconfirmed())
        }
    }

    pub(super) fn handshake(&self) -> Result<Value, Error> {
        let state = self.lock()?;
        self.admitting(&state)?;
        Ok(json!({
            "vault_runtime": VAULT_VERSION, "bootId": state.boot, "fenceEpoch": state.epoch,
            "provider":"linux-process-group", "providerSupported":true, "bootConfirmed":true, "available":true,
            "srt":{"available":true,"version":SRT_VERSION,"fingerprint":SRT_FINGERPRINT},
        }))
    }

    pub(super) fn validate(&self, request: RequestPlan) -> Result<Value, Error> {
        let state = self.lock()?;
        self.admitting(&state)?;
        Ok(json!({"vault_runtime":VAULT_VERSION,"plan":self.deployment.compile(request)?}))
    }

    pub(super) fn reserve(&self, env: &str, input: Reserve) -> Result<Value, Error> {
        let mut state = self.lock()?;
        self.admitting(&state)?;
        state.check_boot(&input.boot_id, state.epoch)?;
        if input.generation != 1
            || input.operation_id.is_nil()
            || !env_id(env)
            || !session_id(&input.session_id)
            || !Uuid::parse_str(&input.root_id).is_ok_and(|id| !id.is_nil())
        {
            return Err(Error::invalid());
        }
        if let Some(entry) = state.entries.get(env) {
            if entry.row.operation_id == input.operation_id
                && entry.row.session_id == input.session_id
                && entry.row.root_id == input.root_id
            {
                return Ok(state.view(entry));
            }
            return Err(owner_conflict());
        }
        if state.used(input.operation_id)
            || state.entries.values().any(|entry| {
                entry.row.session_id == input.session_id
                    && entry.row.reservation_state != ReservationState::Closed
            })
        {
            return Err(owner_conflict());
        }
        state.check_capacity()?;
        let row = Record {
            logical_env_id: env.to_owned(),
            operation_id: input.operation_id,
            session_id: input.session_id,
            root_id: input.root_id,
            generation: input.generation,
            reservation_state: ReservationState::Live,
        };
        let entry = Entry::new(&state.journal.root, row)?;
        self.executor.confirm_stopped(&entry.sandbox)?;
        match std::fs::symlink_metadata(state.journal.root.join(&entry.sandbox)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(owner_conflict()),
        }
        state.persist(&entry.row)?;
        let view = state.view(&entry);
        state.entries.insert(env.to_owned(), entry);
        state.new_reservations += 1;
        Ok(view)
    }

    pub(super) fn reconcile(&self, env: &str, input: Owner) -> Result<Value, Error> {
        let mut state = self.lock()?;
        self.admitting(&state)?;
        state.check_boot(&input.boot_id, input.fence_epoch)?;
        state.refresh(env)?;
        let entry = state.entry(env)?;
        entry.owner(&input, true)?;
        if input.generation < entry.row.generation || input.generation <= 0 {
            return Err(Error::conflict("vault_generation_stale"));
        }
        if entry.row.reservation_state != ReservationState::Live || entry.phase.unsettled() {
            return Err(Error::unconfirmed());
        }
        if let Some(run_id) = &input.run_id {
            entry.running(input.generation, run_id)?;
        }
        if let Some(plan) = &input.plan {
            self.deployment.check(plan)?;
            if input.generation == entry.row.generation
                && entry.plan.as_ref().is_some_and(|prior| prior != plan)
            {
                return Err(Error::conflict("vault_plan_mismatch"));
            }
        }
        if input.generation > entry.row.generation {
            if entry.run.is_some() || entry.phase.unsettled() {
                return Err(Error::unconfirmed());
            }
            self.executor.confirm_stopped(&entry.sandbox)?;
            let row = Record {
                generation: input.generation,
                ..entry.row.clone()
            };
            state.persist(&row)?;
            state.revoke(env)?;
            let entry = state.entry_mut(env)?;
            entry.row = row;
            entry.plan = None;
            entry.phase = Phase::Reserved;
            entry.fenced_at = None;
        }
        if let Some(plan) = input.plan {
            state.entry_mut(env)?.plan = Some(plan);
        }
        Ok(state.view(state.entry(env)?))
    }

    pub(super) fn prepare(&self, env: &str, input: Owner) -> Result<Value, Error> {
        let mut state = self.lock()?;
        self.admitting(&state)?;
        state.check_boot(&input.boot_id, input.fence_epoch)?;
        state.refresh(env)?;
        let entry = state.entry(env)?;
        entry.owner(&input, false)?;
        let plan = input.plan.ok_or_else(Error::invalid)?;
        self.deployment.check(&plan)?;
        if entry.row.generation != input.generation {
            return Err(Error::conflict("vault_generation_stale"));
        }
        if entry.row.reservation_state != ReservationState::Live
            || entry.phase.unsettled()
            || entry.run.is_some()
            || entry.plan.as_ref() != Some(&plan)
            || input.run_id.is_some()
        {
            return Err(owner_conflict());
        }
        if let Some(operation) = state.operations.get(&input.operation_id) {
            if operation.logical_env_id != env
                || operation.generation != input.generation
                || operation.fence_epoch != input.fence_epoch
            {
                return Err(owner_conflict());
            }
            return serde_json::to_value(operation).map_err(|_| Error::unavailable());
        }
        if input.operation_id.is_nil() || state.used(input.operation_id) {
            return Err(owner_conflict());
        }
        state.check_capacity()?;
        self.executor.confirm_stopped(&entry.sandbox)?;
        let issued = now_ms();
        let key = zeroize::Zeroizing::new(format!("permit_{}", Uuid::new_v4().simple()));
        let permit = Permit {
            key,
            deadline: Instant::now() + PERMIT_TTL,
            epoch: state.epoch,
            operation: input.operation_id,
        };
        let value = json!({
            "vault_runtime":VAULT_VERSION, "bootId":state.boot, "fenceEpoch":state.epoch,
            "permitId":permit.key.as_str(), "operationId":input.operation_id,
            "logicalEnvId":env, "sandboxId":entry.sandbox, "sessionId":entry.row.session_id,
            "rootId":entry.row.root_id, "generation":entry.row.generation,
            "plan":plan, "issuedAt":issued, "expiresAt":issued + PERMIT_TTL.as_millis() as u64,
        });
        let operation = Operation {
            version: VAULT_VERSION,
            boot_id: state.boot.clone(),
            fence_epoch: state.epoch,
            operation_id: input.operation_id,
            logical_env_id: env.to_owned(),
            sandbox_id: entry.sandbox.clone(),
            generation: entry.row.generation,
            state: Phase::Prepared,
            run_id: None,
        };
        state.revoke(env)?;
        let entry = state.entry_mut(env)?;
        entry.phase = Phase::Prepared;
        entry.operation = Some(input.operation_id);
        entry.permit = Some(permit);
        state.operations.insert(input.operation_id, operation);
        Ok(value)
    }

    pub(super) fn status(
        &self,
        env: Option<&str>,
        operation: Option<Uuid>,
        session: Option<&str>,
    ) -> Result<Value, Error> {
        let mut state = self.lock()?;
        let selected = match (env, operation, session) {
            (Some(env), _, None) => env.to_owned(),
            (None, Some(id), None) => state
                .entries
                .values()
                .find(|entry| entry.row.operation_id == id)
                .map(|entry| entry.row.logical_env_id.clone())
                .or_else(|| {
                    state
                        .operations
                        .get(&id)
                        .map(|op| op.logical_env_id.clone())
                })
                .ok_or_else(operation_unknown)?,
            (None, None, Some(session)) if session_id(session) => state
                .entries
                .values()
                .find(|entry| {
                    entry.row.session_id == session
                        && entry.row.reservation_state != ReservationState::Closed
                })
                .map(|entry| entry.row.logical_env_id.clone())
                .ok_or_else(environment_unknown)?,
            _ => return Err(Error::invalid()),
        };
        self.executor.verify()?;
        state.refresh(&selected)?;
        let entry = state.entry(&selected)?;
        if let Some(id) = operation.filter(|id| *id != entry.row.operation_id) {
            let op = state
                .operations
                .get(&id)
                .filter(|op| op.logical_env_id == selected)
                .ok_or_else(operation_unknown)?;
            return serde_json::to_value(op).map_err(|_| Error::unavailable());
        }
        Ok(state.view(entry))
    }

    pub(super) fn reconcile_boot(&self, input: Boot) -> Result<Value, Error> {
        let mut state = self.lock()?;
        self.admitting(&state)?;
        state.check_boot(&input.boot_id, input.fence_epoch)?;
        for entry in state.entries.values() {
            if entry.run.is_some()
                || entry.phase.unsettled()
                || entry.row.reservation_state == ReservationState::Closing
            {
                return Err(Error::unconfirmed());
            }
            self.executor.confirm_stopped(&entry.sandbox)?;
        }
        self.executor.confirm_all_stopped()?;
        for entry in state.entries.values_mut() {
            entry.permit = None;
            entry.plan = None;
            entry.operation = None;
            entry.fenced_at = None;
            entry.phase = if entry.row.reservation_state == ReservationState::Closed {
                Phase::Closed
            } else {
                Phase::Reserved
            };
        }
        state.operations.clear();
        state.new_reservations = 0;
        state.boot = boot_id();
        state.epoch = 0;
        Ok(json!({"vault_runtime":VAULT_VERSION,"bootId":state.boot,"fenceEpoch":0}))
    }
}

impl State {
    fn entry(&self, env: &str) -> Result<&Entry, Error> {
        self.entries.get(env).ok_or_else(environment_unknown)
    }

    fn entry_mut(&mut self, env: &str) -> Result<&mut Entry, Error> {
        self.entries.get_mut(env).ok_or_else(environment_unknown)
    }

    fn used(&self, id: Uuid) -> bool {
        self.operations.contains_key(&id)
            || self
                .entries
                .values()
                .any(|entry| entry.row.operation_id == id)
    }

    fn check_capacity(&self) -> Result<(), Error> {
        if self.operations.len() + self.new_reservations >= CAPACITY {
            Err(Error::registry_full())
        } else {
            Ok(())
        }
    }

    fn check_boot(&self, boot: &str, epoch: u64) -> Result<(), Error> {
        if boot != self.boot {
            return Err(Error::conflict("vault_boot_mismatch"));
        }
        if epoch != self.epoch {
            return Err(Error::conflict("vault_fence_mismatch"));
        }
        Ok(())
    }

    fn persist(&mut self, row: &Record) -> Result<(), Error> {
        let rows = self
            .entries
            .values()
            .filter(|entry| entry.row.logical_env_id != row.logical_env_id)
            .map(|entry| &entry.row)
            .chain(std::iter::once(row));
        let result = self.journal.save(rows);
        if matches!(result, Err(error) if error.code == "vault_stop_unconfirmed") {
            self.accepting = false;
        }
        result
    }

    fn view(&self, entry: &Entry) -> Value {
        let operation = entry.operation.and_then(|id| self.operations.get(&id));
        json!({
            "vault_runtime":VAULT_VERSION,"bootId":self.boot,"fenceEpoch":self.epoch,
            "lastFencedEpoch":entry.fenced_at,"operationId":entry.row.operation_id,
            "logicalEnvId":entry.row.logical_env_id,"sessionId":entry.row.session_id,"rootId":entry.row.root_id,
            "generation":entry.row.generation,"reservationState":entry.row.reservation_state,
            "sandboxId":entry.sandbox,"workspacePath":entry.workspace,"state":entry.phase,
            "runId":entry.run.as_ref().map(|run| &run.id),
            "operation":operation.map(|op| json!({"operationId":op.operation_id,"state":op.state})),
            "quiescent":entry.run.is_none() && !entry.phase.unsettled() && entry.permit.is_none(),
        })
    }

    fn revoke(&mut self, env: &str) -> Result<(), Error> {
        let entry = self.entry_mut(env)?;
        if let Some(permit) = entry.permit.take() {
            entry.phase = Phase::Expired;
            if let Some(op) = self.operations.get_mut(&permit.operation) {
                op.state = Phase::Expired;
            }
        }
        Ok(())
    }

    fn refresh(&mut self, env: &str) -> Result<(), Error> {
        let entry = self.entry(env)?;
        if entry
            .permit
            .as_ref()
            .is_some_and(|p| p.deadline <= Instant::now() || p.epoch != self.epoch)
        {
            self.revoke(env)?;
        }
        Ok(())
    }
}

impl Entry {
    fn new(root: &std::path::Path, row: Record) -> Result<Self, Error> {
        let sandbox = derive_sandbox_id(&row.logical_env_id);
        let workspace = workspace_path(root, &sandbox).map_err(|_| Error::unavailable())?;
        let phase = if row.reservation_state == ReservationState::Closed {
            Phase::Closed
        } else {
            Phase::Reserved
        };
        Ok(Self {
            row,
            sandbox,
            workspace,
            phase,
            fenced_at: None,
            gate: Arc::new(tokio::sync::Mutex::new(())),
            plan: None,
            permit: None,
            operation: None,
            run: None,
        })
    }

    fn owner(&self, input: &Owner, reservation: bool) -> Result<(), Error> {
        if self.row.session_id != input.session_id
            || self.row.root_id != input.root_id
            || self.sandbox != input.sandbox_id
            || self.workspace != input.workspace_path
            || reservation && self.row.operation_id != input.operation_id
        {
            return Err(owner_conflict());
        }
        Ok(())
    }

    fn running(&self, generation: i64, run_id: &str) -> Result<Arc<execution::Run>, Error> {
        self.run
            .as_ref()
            .filter(|run| {
                self.phase == Phase::Ready
                    && self.row.generation == generation
                    && run.id == run_id
                    && self.row.reservation_state == ReservationState::Live
            })
            .cloned()
            .ok_or_else(|| Error::conflict("vault_run_stale"))
    }
}

fn boot_id() -> String {
    format!("boot_{}", Uuid::new_v4().simple())
}
fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}
fn operation_unknown() -> Error {
    Error::not_found("vault_operation_unknown")
}
fn environment_unknown() -> Error {
    Error::not_found("vault_environment_unknown")
}
fn owner_conflict() -> Error {
    Error::conflict("vault_operation_conflict")
}
