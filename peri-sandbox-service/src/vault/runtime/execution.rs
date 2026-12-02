//! Serialize worker starts and stops while keeping status and MCP admission live.

use std::sync::atomic::{AtomicUsize, Ordering};

use zeroize::Zeroizing;

use crate::lifecycle::worker::{Worker, WorkerSpec};
use crate::mcp::backend::SandboxMcp;

use super::*;
use crate::vault::frame;

const HOLD_TTL: Duration = Duration::from_secs(60);
const HOLD_RENEW_MS: u64 = 20_000;
const MAX_HOLDS: usize = 256;

pub(in crate::vault) struct Start {
    pub(in crate::vault) permit: Zeroizing<String>,
    pub(in crate::vault) operation: Uuid,
    pub(in crate::vault) generation: i64,
    pub(in crate::vault) frame: Zeroizing<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::vault) struct Hold {
    boot_id: String,
    generation: i64,
    run_id: String,
    input_id: Uuid,
}

pub(super) struct Run {
    pub(super) id: String,
    worker: Arc<dyn Worker>,
    last_use: Mutex<Instant>,
    requests: AtomicUsize,
    holds: Mutex<HashMap<Uuid, Instant>>,
}

impl Run {
    fn new(id: String, worker: Arc<dyn Worker>) -> Arc<Self> {
        Arc::new(Self {
            id,
            worker,
            last_use: Mutex::new(Instant::now()),
            requests: AtomicUsize::new(0),
            holds: Mutex::new(HashMap::new()),
        })
    }

    fn tick(&self) {
        if let Ok(mut last) = self.last_use.lock() {
            *last = Instant::now();
        }
    }

    fn unavailable(&self) -> bool {
        self.worker.mcp().is_some_and(|mcp| !mcp.is_available())
    }

    fn idle(&self, age: Duration) -> bool {
        if age.is_zero()
            || self.requests.load(Ordering::Acquire) != 0
            || self.worker.mcp().is_some_and(|mcp| mcp.tasks_busy())
        {
            return false;
        }
        let Ok(mut holds) = self.holds.lock() else {
            return false;
        };
        holds.retain(|_, expiry| *expiry > Instant::now());
        holds.is_empty() && self.last_use.lock().is_ok_and(|seen| seen.elapsed() >= age)
    }
}

pub(in crate::vault) struct Activity(Arc<Run>);

impl Drop for Activity {
    fn drop(&mut self) {
        self.0.tick();
        self.0.requests.fetch_sub(1, Ordering::Release);
    }
}

impl Runtime {
    async fn gate(&self, env: &str) -> Result<tokio::sync::OwnedMutexGuard<()>, Error> {
        let gate = self.lock()?.entry(env)?.gate.clone();
        Ok(gate.lock_owned().await)
    }

    pub(in crate::vault) async fn start(&self, env: &str, input: Start) -> Result<Value, Error> {
        let _exclusive = self.gate(env).await?;
        let (sandbox, workspace, plan) = {
            let mut state = self.lock()?;
            self.admitting(&state)?;
            state.refresh(env)?;
            let op = state
                .operations
                .get(&input.operation)
                .filter(|op| op.logical_env_id == env)
                .ok_or_else(|| Error::conflict("vault_permit_invalid"))?;
            if op.generation != input.generation || op.fence_epoch != state.epoch {
                return Err(Error::conflict("vault_generation_stale"));
            }
            if op.state != Phase::Prepared {
                return serde_json::to_value(op).map_err(|_| Error::unavailable());
            }
            let entry = state.entry_mut(env)?;
            if entry.row.reservation_state != ReservationState::Live
                || entry.phase != Phase::Prepared
                || entry.row.generation != input.generation
                || entry.permit.as_ref().is_none_or(|permit| {
                    !same_key(&input.permit, &permit.key) || permit.operation != input.operation
                })
            {
                return Err(Error::conflict("vault_permit_invalid"));
            }
            let plan = entry.plan.as_ref().ok_or_else(Error::invalid)?.clone();
            let paths = (entry.sandbox.clone(), PathBuf::from(&entry.workspace), plan);
            entry.permit = None;
            entry.phase = Phase::Starting;
            state.turn_operation(input.operation, Phase::Starting, None)?;
            paths
        };
        let frame = frame::translate(&input.frame, &plan);
        drop(input.frame);
        let run_id = format!("run_{}", &Uuid::new_v4().simple().to_string()[..24]);
        let launch = match frame {
            Ok(frame) => {
                self.executor
                    .start(
                        WorkerSpec {
                            sandbox_id: sandbox.clone(),
                            run_id: run_id.clone(),
                            workspace_path: workspace,
                        },
                        plan,
                        frame,
                    )
                    .await
            }
            Err(error) => Err(error),
        };
        let mut state = self.lock()?;
        let entry = state.entry_mut(env)?;
        match launch {
            Ok(worker) => {
                entry.phase = Phase::Ready;
                entry.run = Some(Run::new(run_id.clone(), worker));
                state.turn_operation(input.operation, Phase::Ready, Some(run_id))
            }
            Err(error) => {
                let phase = if error.code == "vault_stop_unconfirmed" {
                    Phase::StopFailed
                } else {
                    Phase::Failed
                };
                entry.phase = phase;
                state.turn_operation(input.operation, phase, None)?;
                Err(error)
            }
        }
    }

    pub(in crate::vault) async fn stop(
        &self,
        env: &str,
        input: Owner,
        close: bool,
    ) -> Result<Value, Error> {
        let _exclusive = self.gate(env).await?;
        let epoch = {
            let mut state = self.lock()?;
            self.executor.verify()?;
            state.check_boot(&input.boot_id, input.fence_epoch)?;
            let entry = state.entry(env)?;
            entry.owner(&input, true)?;
            if entry.row.generation != input.generation
                || input.plan.is_some()
                || input.run_id.is_some()
            {
                return Err(owner_conflict());
            }
            if !close && entry.row.reservation_state != ReservationState::Live {
                return Err(owner_conflict());
            }
            if close && entry.row.reservation_state == ReservationState::Live {
                let row = Record {
                    reservation_state: ReservationState::Closing,
                    ..entry.row.clone()
                };
                state.persist(&row)?;
                state.entry_mut(env)?.row = row;
            }
            if !close {
                state.epoch = state.epoch.checked_add(1).ok_or_else(Error::unavailable)?;
            }
            state.epoch
        };
        let run = self
            .stop_tracked(env, false, (!close).then_some(epoch))
            .await?;
        Ok(
            json!({"vault_runtime":VAULT_VERSION,"fenceEpoch":epoch,"logicalEnvId":env,
            "closed":run.is_some(),"runId":run}),
        )
    }

    async fn stop_tracked(
        &self,
        env: &str,
        idle: bool,
        fence_epoch: Option<u64>,
    ) -> Result<Option<String>, Error> {
        let (sandbox, run, operation) = {
            let mut state = self.lock()?;
            state.refresh(env)?;
            let entry = state.entry(env)?;
            if idle
                && entry
                    .run
                    .as_ref()
                    .is_none_or(|run| !run.idle(self.idle) && !run.unavailable())
            {
                return Ok(None);
            }
            state.revoke(env)?;
            let entry = state.entry_mut(env)?;
            entry.phase = Phase::Stopping;
            let snapshot = (entry.sandbox.clone(), entry.run.clone(), entry.operation);
            if let Some(operation) = snapshot.2 {
                state.turn_operation(
                    operation,
                    Phase::Stopping,
                    snapshot.1.as_ref().map(|run| run.id.clone()),
                )?;
            }
            snapshot
        };
        let stopped = self
            .executor
            .stop(&sandbox, run.as_ref().map(|run| run.worker.clone()))
            .await;
        let mut state = self.lock()?;
        let entry = state.entry_mut(env)?;
        if stopped.is_err() {
            entry.phase = Phase::StopFailed;
            if let Some(operation) = operation {
                state.turn_operation(
                    operation,
                    Phase::StopFailed,
                    run.as_ref().map(|run| run.id.clone()),
                )?;
            }
            return Err(Error::unconfirmed());
        }
        if entry.row.reservation_state == ReservationState::Closing {
            let row = Record {
                reservation_state: ReservationState::Closed,
                ..entry.row.clone()
            };
            state.persist(&row)?;
            state.entry_mut(env)?.row = row;
        }
        let entry = state.entry_mut(env)?;
        entry.phase = Phase::Closed;
        entry.run = None;
        if let Some(epoch) = fence_epoch {
            entry.fenced_at = Some(entry.fenced_at.unwrap_or_default().max(epoch));
        }
        if let Some(operation) = operation {
            state.turn_operation(operation, Phase::Closed, None)?;
        }
        Ok(run.as_ref().map(|run| run.id.clone()))
    }

    pub(in crate::vault) fn workspace(
        &self,
        sandbox: &str,
        generation: i64,
        run_id: &str,
    ) -> Result<(Arc<SandboxMcp>, Activity), Error> {
        let state = self.lock()?;
        self.admitting(&state)?;
        let entry = state
            .entries
            .values()
            .find(|entry| entry.sandbox == sandbox)
            .ok_or_else(environment_unknown)?;
        let run = entry.running(generation, run_id)?;
        let backend = run
            .worker
            .mcp()
            .filter(|mcp| mcp.is_available())
            .ok_or_else(|| {
                Error::new(axum::http::StatusCode::BAD_GATEWAY, "vault_mcp_unavailable")
            })?;
        run.requests.fetch_add(1, Ordering::AcqRel);
        Ok((backend, Activity(run)))
    }

    pub(in crate::vault) fn hold(
        &self,
        env: &str,
        verb: &str,
        input: Hold,
    ) -> Result<Option<Value>, Error> {
        let state = self.lock()?;
        self.admitting(&state)?;
        if input.boot_id != state.boot || input.input_id.is_nil() {
            return Err(Error::conflict("vault_boot_mismatch"));
        }
        let run = state.entry(env)?.running(input.generation, &input.run_id)?;
        let mut holds = run.holds.lock().map_err(|_| Error::unconfirmed())?;
        let now = Instant::now();
        holds.retain(|_, expires| *expires > now);
        if verb == "release" {
            holds.remove(&input.input_id);
            run.tick();
            return Ok(None);
        }
        let exists = holds.contains_key(&input.input_id);
        if (verb == "renew" && !exists) || (holds.len() >= MAX_HOLDS && !exists) {
            return Err(Error::conflict("vault_hold_invalid"));
        }
        holds.insert(input.input_id, now + HOLD_TTL);
        run.tick();
        Ok(Some(json!({"vault_runtime":VAULT_VERSION,
            "expiresAt":now_ms() + HOLD_TTL.as_millis() as u64,"renewAfterMs":HOLD_RENEW_MS})))
    }

    pub(in crate::vault) async fn sweep(&self) {
        let ids: Vec<_> = match self.lock() {
            Ok(state) if state.accepting => state
                .entries
                .iter()
                .filter(|(_, entry)| {
                    entry
                        .run
                        .as_ref()
                        .is_some_and(|run| run.idle(self.idle) || run.unavailable())
                })
                .map(|(env, _)| env.clone())
                .collect(),
            _ => return,
        };
        for env in ids {
            if let Ok(_exclusive) = self.gate(&env).await {
                let _ = self.stop_tracked(&env, true, None).await;
            }
        }
    }

    pub(in crate::vault) async fn shutdown(&self) -> Result<(), Error> {
        let ids = {
            let mut state = self.lock()?;
            state.accepting = false;
            state.entries.keys().cloned().collect::<Vec<_>>()
        };
        let results = futures::future::join_all(ids.iter().map(|env| async move {
            let _exclusive = self.gate(env).await?;
            self.stop_tracked(env, false, None).await
        }))
        .await;
        if results.into_iter().any(|result| result.is_err()) {
            return Err(Error::unconfirmed());
        }
        self.executor.confirm_all_stopped()?;
        self.lock()?.journal.shutdown_proof()?;
        Ok(())
    }
}

impl State {
    fn turn_operation(
        &mut self,
        id: Uuid,
        phase: Phase,
        run: Option<String>,
    ) -> Result<Value, Error> {
        let operation = self.operations.get_mut(&id).ok_or_else(operation_unknown)?;
        operation.state = phase;
        operation.run_id = run;
        serde_json::to_value(operation).map_err(|_| Error::unavailable())
    }
}

fn same_key(left: &str, right: &str) -> bool {
    use subtle::ConstantTimeEq;
    left.as_bytes().ct_eq(right.as_bytes()).into()
}
