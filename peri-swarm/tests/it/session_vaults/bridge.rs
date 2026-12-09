use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use peri_swarm::actor::vault_mount::{
    VaultBridge, VaultBridgeError as BridgeError, VaultHostEntry, VaultHostHandoff, VaultPermit,
    VaultReservation, VaultRun, VaultStart,
};
use peri_swarm::actor::{AcpChild, ChildConfig, ItemLog};
use peri_swarm::vaults::model::{Mount, MountIdentity, Networking};
use peri_swarm::vaults::snapshot::{CredentialSpec, NetworkPlan};
use tokio::sync::Notify;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Pause {
    ReservationRead,
    ReservationMissing,
    Closed,
    Prepared,
    Start,
    Started,
    HostOpened,
    Hold,
}

#[derive(Default)]
pub(super) struct Gate {
    entered: Notify,
    resume: Notify,
}

impl Gate {
    pub(super) async fn entered(&self) {
        tokio::time::timeout(Duration::from_secs(10), self.entered.notified())
            .await
            .expect("未到达竞态屏障");
    }

    pub(super) fn resume(&self) {
        self.resume.notify_one();
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Event {
    Reserved(MountIdentity),
    Revoked(MountIdentity),
    Closed(MountIdentity),
    Started(i64, Vec<i64>),
    StartDenied,
    Held,
}

#[derive(Default)]
struct State {
    reservations: BTreeMap<String, Reservation>,
    closed: BTreeMap<Uuid, MountIdentity>,
    used: BTreeSet<Uuid>,
    events: Vec<Event>,
    // 只验证布尔结果；不保存、复制或输出 start 收到的值。
    payload_check: Option<PayloadCheck>,
}

struct PayloadCheck {
    expected: zeroize::Zeroizing<String>,
    accepted: bool,
}

struct Reservation {
    operation: Uuid,
    identity: MountIdentity,
    epoch: u64,
    generation: i64,
    permit: Option<VaultPermit>,
    run: Option<VaultRun>,
    holds: BTreeSet<String>,
}

impl Reservation {
    fn invalidate(&mut self) {
        self.epoch += 1;
        self.permit = None;
        self.run = None;
        self.holds.clear();
    }

    fn owns(&self, run: &VaultRun) -> bool {
        self.run.as_ref() == Some(run) && self.generation == run.permit.mount.generation
    }
}

#[derive(Default)]
pub(crate) struct StrictBridge {
    state: Mutex<State>,
    gates: Mutex<BTreeMap<Pause, Arc<Gate>>>,
    refuse_drain: AtomicBool,
}

impl StrictBridge {
    pub(crate) fn fence_count(&self) -> usize {
        self.state
            .lock()
            .events
            .iter()
            .filter(|event| matches!(event, Event::Revoked(_)))
            .count()
    }

    pub(super) fn refuse_drain(&self, refuse: bool) {
        self.refuse_drain.store(refuse, Ordering::Relaxed);
    }

    pub(super) fn pause(&self, point: Pause) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        assert!(self.gates.lock().insert(point, gate.clone()).is_none());
        gate
    }

    async fn wait(&self, point: Pause) {
        let gate = self.gates.lock().remove(&point);
        if let Some(gate) = gate {
            gate.entered.notify_one();
            gate.resume.notified().await;
        }
    }

    pub(super) fn events(&self) -> Vec<Event> {
        self.state.lock().events.clone()
    }

    pub(super) fn check_next_payload(&self, expected: zeroize::Zeroizing<String>) {
        self.state.lock().payload_check = Some(PayloadCheck {
            expected,
            accepted: false,
        });
    }

    pub(super) fn payload_accepted(&self) -> bool {
        self.state
            .lock()
            .payload_check
            .as_ref()
            .is_some_and(|check| check.accepted)
    }
}

#[async_trait]
impl VaultBridge for StrictBridge {
    async fn validate(
        &self,
        domains: Option<&[String]>,
        specs: &[CredentialSpec],
    ) -> Result<NetworkPlan, BridgeError> {
        let inject_hosts = specs
            .iter()
            .map(|spec| match &spec.networking {
                Networking::Limited { allowed_hosts } => Ok(allowed_hosts.clone()),
                Networking::Unrestricted => domains
                    .map(<[String]>::to_vec)
                    .ok_or(BridgeError::HostNotAllowed),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let requested: BTreeSet<_> = match domains {
            Some(domains) => domains.iter().collect(),
            None => inject_hosts.iter().flatten().collect(),
        };
        if inject_hosts
            .iter()
            .flatten()
            .any(|host| !requested.contains(host))
        {
            return Err(BridgeError::HostNotAllowed);
        }
        Ok(NetworkPlan {
            endpoints: requested
                .into_iter()
                .map(|host| format!("{host}:443"))
                .collect(),
            inject_hosts,
        })
    }

    async fn reserve(
        &self,
        operation: Uuid,
        logical_id: &str,
        env: &str,
        root: &str,
    ) -> Result<VaultReservation, BridgeError> {
        let mut state = self.state.lock();
        if operation.is_nil()
            || !env.starts_with("env_vlt_")
            || Uuid::parse_str(root).is_err()
            || state.used.contains(&operation)
            || state.reservations.contains_key(logical_id)
            || state.closed.values().any(|old| old.logical_env_id == env)
        {
            return Err(BridgeError::Unavailable);
        }
        let identity = MountIdentity {
            root_session_id: root.to_owned(),
            logical_env_id: env.to_owned(),
            sandbox_id: format!("sandbox_{env}"),
            workspace_path: format!("/workspace/{env}"),
        };
        state.events.push(Event::Reserved(identity.clone()));
        state.used.insert(operation);
        state.reservations.insert(
            logical_id.to_owned(),
            Reservation {
                operation,
                identity: identity.clone(),
                epoch: 0,
                generation: 1,
                permit: None,
                run: None,
                holds: BTreeSet::new(),
            },
        );
        Ok(VaultReservation {
            sandbox_id: identity.sandbox_id,
            workspace_path: identity.workspace_path,
        })
    }

    async fn reservation(
        &self,
        logical_id: &str,
        _repair: bool,
    ) -> Result<Option<(Uuid, MountIdentity)>, BridgeError> {
        let found = self
            .state
            .lock()
            .reservations
            .get(logical_id)
            .map(|lease| (lease.operation, lease.identity.clone()));
        self.wait(if found.is_some() {
            Pause::ReservationRead
        } else {
            Pause::ReservationMissing
        })
        .await;
        Ok(found)
    }

    async fn close_reservation(
        &self,
        operation: Uuid,
        identity: &MountIdentity,
    ) -> Result<(), BridgeError> {
        {
            let mut state = self.state.lock();
            if state.closed.get(&operation) == Some(identity) {
                return Ok(());
            }
            let id = state
                .reservations
                .iter()
                .find(|(_, lease)| lease.operation == operation && &lease.identity == identity)
                .map(|(id, _)| id.clone())
                .ok_or(BridgeError::Unavailable)?;
            state.reservations.remove(&id);
            state.events.push(Event::Revoked(identity.clone()));
            state.closed.insert(operation, identity.clone());
            state.events.push(Event::Closed(identity.clone()));
        }
        self.wait(Pause::Closed).await;
        Ok(())
    }

    async fn prepare(
        &self,
        mount: &Mount,
        identity: &MountIdentity,
        operation: Uuid,
        _plan: &NetworkPlan,
        _specs: &[CredentialSpec],
    ) -> Result<VaultPermit, BridgeError> {
        let permit = {
            let mut state = self.state.lock();
            if operation.is_nil() || state.used.contains(&operation) {
                return Err(BridgeError::Unavailable);
            }
            let lease = state
                .reservations
                .get_mut(&mount.logical_id)
                .filter(|lease| {
                    &lease.identity == identity && lease.run.is_none() && lease.permit.is_none()
                })
                .ok_or(BridgeError::Unavailable)?;
            // fence 保留 workspace；提交失败时仍可装配同代，提交成功只接受下一代。
            if mount.generation != lease.generation
                && !(lease.epoch > 0 && mount.generation == lease.generation + 1)
            {
                return Err(BridgeError::Unavailable);
            }
            lease.generation = mount.generation;
            let permit = VaultPermit {
                mount: mount.clone(),
                identity: identity.clone(),
                operation_id: operation,
                boot_id: "fake-boot".to_owned(),
                fence_epoch: lease.epoch,
                wire_permit: None,
            };
            lease.permit = Some(permit.clone());
            state.used.insert(operation);
            permit
        };
        self.wait(Pause::Prepared).await;
        Ok(permit)
    }

    async fn start(
        &self,
        permit: &VaultPermit,
        payload: VaultStart<'_>,
    ) -> Result<VaultRun, BridgeError> {
        self.wait(Pause::Start).await;
        let run = {
            let mut state = self.state.lock();
            let id = &permit.mount.logical_id;
            let valid = state.reservations.get(id).is_some_and(|lease| {
                lease.permit.as_ref() == Some(permit)
                    && lease.epoch == permit.fence_epoch
                    && lease.generation == permit.mount.generation
                    && lease.identity == permit.identity
            });
            if !valid {
                state.events.push(Event::StartDenied);
                return Err(BridgeError::Unavailable);
            }
            let revisions: Vec<_> = payload
                .credentials()
                .map(|(spec, _)| spec.revision)
                .collect();
            if let Some(check) = state.payload_check.as_mut() {
                let mut payload = payload.credentials();
                if !payload
                    .next()
                    .is_some_and(|(_, value)| value == check.expected.as_bytes())
                    || payload.next().is_some()
                {
                    return Err(BridgeError::StartFailed);
                }
                check.accepted = true;
            } else if !revisions.is_empty() {
                return Err(BridgeError::StartFailed);
            }
            let run = VaultRun {
                permit: permit.clone(),
                run_id: Uuid::now_v7().to_string(),
            };
            let lease = state
                .reservations
                .get_mut(id)
                .ok_or(BridgeError::Unavailable)?;
            lease.permit = None;
            lease.run = Some(run.clone());
            state
                .events
                .push(Event::Started(permit.mount.generation, revisions));
            run
        };
        self.wait(Pause::Started).await;
        Ok(run)
    }

    async fn status(&self, permit: &VaultPermit) -> Result<Option<VaultRun>, BridgeError> {
        Ok(self
            .state
            .lock()
            .reservations
            .get(&permit.mount.logical_id)
            .and_then(|lease| lease.run.as_ref())
            .filter(|run| &run.permit == permit)
            .cloned())
    }

    async fn fence(&self, mount: &Mount, identity: &MountIdentity) -> Result<(), BridgeError> {
        let mut state = self.state.lock();
        let lease = state
            .reservations
            .get_mut(&mount.logical_id)
            .filter(|lease| &lease.identity == identity && lease.generation <= mount.generation)
            .ok_or(BridgeError::Unavailable)?;
        lease.generation = mount.generation;
        lease.invalidate();
        state.events.push(Event::Revoked(identity.clone()));
        Ok(())
    }

    async fn close(&self, mount: &Mount, identity: &MountIdentity) -> Result<(), BridgeError> {
        let operation = {
            let state = self.state.lock();
            match state.reservations.get(&mount.logical_id) {
                Some(lease) if &lease.identity == identity => lease.operation,
                _ if state.closed.values().any(|closed| closed == identity) => return Ok(()),
                _ => return Err(BridgeError::Unavailable),
            }
        };
        self.close_reservation(operation, identity).await
    }

    async fn drain(&self, mount: &Mount, identity: &MountIdentity) -> Result<(), BridgeError> {
        if self.refuse_drain.load(Ordering::Relaxed) {
            return Err(BridgeError::StopUnconfirmed);
        }
        self.fence(mount, identity).await?;
        let state = self.state.lock();
        let lease = state
            .reservations
            .get(&mount.logical_id)
            .ok_or(BridgeError::StopUnconfirmed)?;
        if lease.run.is_some() || lease.permit.is_some() {
            return Err(BridgeError::StopUnconfirmed);
        }
        Ok(())
    }

    async fn hold(&self, run: &VaultRun, input_id: &str) -> Result<(), BridgeError> {
        {
            let mut state = self.state.lock();
            let lease = state
                .reservations
                .get_mut(&run.permit.mount.logical_id)
                .filter(|lease| lease.owns(run))
                .ok_or(BridgeError::Unavailable)?;
            lease.holds.insert(input_id.to_owned());
            state.events.push(Event::Held);
        }
        self.wait(Pause::Hold).await;
        Ok(())
    }

    async fn renew(&self, run: &VaultRun, input_id: &str) -> Result<(), BridgeError> {
        let state = self.state.lock();
        if state
            .reservations
            .get(&run.permit.mount.logical_id)
            .is_some_and(|lease| lease.owns(run) && lease.holds.contains(input_id))
        {
            Ok(())
        } else {
            Err(BridgeError::Unavailable)
        }
    }

    async fn release(&self, run: &VaultRun, input_id: &str) -> Result<(), BridgeError> {
        if let Some(lease) = self
            .state
            .lock()
            .reservations
            .get_mut(&run.permit.mount.logical_id)
            .filter(|lease| lease.owns(run))
        {
            lease.holds.remove(input_id);
        }
        Ok(())
    }

    async fn open_host(
        &self,
        run: &VaultRun,
        config: ChildConfig,
        log: Arc<ItemLog>,
        entry: VaultHostEntry,
        _handoff: &VaultHostHandoff,
    ) -> Result<AcpChild, BridgeError> {
        if self.status(&run.permit).await?.as_ref() != Some(run)
            || config.root_session_id != run.permit.identity.root_session_id
            || !config.mcp_tools.is_empty()
            || config.workspace.is_some()
            || !Path::new(&config.cwd).is_absolute()
        {
            return Err(BridgeError::Unavailable);
        }
        // 测试宿主不装配 connector 或值，也不发起真实模型请求。
        let opened = match entry {
            VaultHostEntry::New => AcpChild::spawn(config, log).await,
            VaultHostEntry::Load => AcpChild::attach(config, log).await,
            VaultHostEntry::RecoverCreating => {
                match AcpChild::attach(config.clone(), log.clone()).await {
                    Ok(child) => Ok(child),
                    Err(_) => AcpChild::spawn(config, log).await,
                }
            }
        };
        let child = opened.map_err(|error| {
            match error {
                peri_swarm::actor::runtime::ChildError::ProviderUnavailable(_) => {
                    eprintln!("Vault 测试 ACP 未打开：provider")
                }
                peri_swarm::actor::runtime::ChildError::Rpc { code, .. } => {
                    eprintln!("Vault 测试 ACP 未打开：rpc({code})")
                }
                peri_swarm::actor::runtime::ChildError::Local(_) => {
                    eprintln!("Vault 测试 ACP 未打开：local")
                }
                peri_swarm::actor::runtime::ChildError::Closed => {
                    eprintln!("Vault 测试 ACP 未打开：closed")
                }
            }
            BridgeError::StartFailed
        })?;
        self.wait(Pause::HostOpened).await;
        Ok(child)
    }
}
