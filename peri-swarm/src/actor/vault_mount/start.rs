//! 运行启动：在持久代上重做授权、解封快照并启动唯一 run；持有活 run 与输入 hold。

use std::sync::Arc;

use tokio::sync::{oneshot, watch};
use uuid::Uuid;

use crate::actor::vault_host::VaultHostOpening;
use crate::actor::{AcpChild, ChildConfig, ItemLog};
use crate::domain::SwarmError;
use crate::store::{InputPut, SwarmInputRow, SwarmSessionRow, SwarmStore};
use crate::vaults::session::session_error;
use crate::vaults::snapshot::{RunAdmission, Snapshot};

use super::{
    require_unquarantined, runtime_unavailable, snapshot_unavailable, stop_unconfirmed,
    VaultBridge, VaultBridgeError, VaultHostEntry, VaultHostHandoff, VaultMounts, VaultRun,
    VaultStart,
};

impl<'a> VaultMounts<'a> {
    pub(in crate::actor) async fn start(
        &self,
        row: &SwarmSessionRow,
    ) -> Result<(VaultLive, VaultHostOpening), SwarmError> {
        require_unquarantined(row)?;
        self.config.check_admission()?;
        let key = self.key()?;
        let bridge = self.config.bridge()?;
        let identity = self.identity(row).await?;
        self.require_reservation(&row.logical_id, &identity).await?;
        let mount = self.mount(row).await?;
        let store = self.store()?;
        // 先在线性化边界核对 owner 与挂载代，再读取、解封该代快照。精确 pinned
        // credential 集合只有 AEAD 验证后才知道，故 prepare 后仍须作最终授权。
        store
            .authorize_run(&RunAdmission {
                mount: mount.clone(),
                identity: identity.clone(),
                pinned: Vec::new(),
            })
            .await
            .map_err(session_error)?;
        let sealed = store
            .sealed_mount(&row.logical_id, &identity)
            .await
            .map_err(session_error)?
            .filter(|sealed| sealed.mount == mount)
            .ok_or_else(snapshot_unavailable)?;
        let snapshot = if sealed.mount.vault_ids.is_empty() {
            None
        } else {
            Some(Snapshot::open(key, &sealed, &identity).map_err(session_error)?)
        };
        let specs: Vec<_> = snapshot
            .iter()
            .flat_map(|snapshot| &snapshot.entries)
            .map(|entry| entry.spec.clone())
            .collect();
        let plan = bridge
            .validate(sealed.mount.allowed_domains.as_deref(), &specs)
            .await?;
        plan.validate(&specs, sealed.mount.allowed_domains.as_deref())
            .map_err(session_error)?;
        let pinned_plan = snapshot.as_ref().map_or(&plan, |snapshot| &snapshot.plan);
        if !plan.covers(pinned_plan) {
            return Err(snapshot_unavailable());
        }
        let operation_id = Uuid::now_v7();
        let prepared = bridge
            .prepare(&sealed.mount, &identity, operation_id, pinned_plan, &specs)
            .await;
        if prepared.is_err() {
            self.require_reservation(&row.logical_id, &identity).await?;
        }
        let permit = prepared?;
        if permit.mount != sealed.mount
            || permit.identity != identity
            || permit.operation_id != operation_id
            || permit.boot_id.is_empty()
        {
            return Err(snapshot_unavailable());
        }
        let admission = RunAdmission {
            mount: sealed.mount,
            identity,
            pinned: specs
                .into_iter()
                .map(|spec| (spec.vault_id, spec.credential_id))
                .collect(),
        };
        self.require_reservation(&row.logical_id, &admission.identity)
            .await?;
        self.config.check_admission()?;
        self.store()?
            .claim_vault_run(&admission, row.state)
            .await
            .map_err(session_error)?;
        self.config
            .stops
            .claimed(&row.logical_id, &row.root_session_id);
        let opening = self
            .config
            .stops
            .begin(&row.logical_id)
            .ok_or_else(stop_unconfirmed)?;
        self.config.check_admission()?;
        let started = match bridge
            .start(
                &permit,
                VaultStart {
                    plan: pinned_plan,
                    snapshot: snapshot.as_ref(),
                },
            )
            .await
        {
            // 回包成功仍需确认同一 run 存活；回包途中可能已换代或关闭。
            Ok(run) => bridge.status(&permit).await.and_then(|current| {
                (current.as_ref() == Some(&run))
                    .then_some(run)
                    .ok_or(VaultBridgeError::Unavailable)
            }),
            Err(VaultBridgeError::OutcomeUnknown) => bridge
                .status(&permit)
                .await
                .and_then(|run| run.ok_or(VaultBridgeError::Unavailable)),
            Err(error) => Err(error),
        };
        if started.is_err() {
            self.require_reservation(&row.logical_id, &admission.identity)
                .await?;
        }
        let run = started?;
        if run.permit != permit || run.run_id.is_empty() {
            return Err(snapshot_unavailable());
        }
        self.store()?
            .authorize_run(&admission)
            .await
            .map_err(session_error)?;
        let (lost, _) = watch::channel(false);
        Ok((
            VaultLive {
                run,
                admission,
                bridge: Arc::clone(bridge),
                lost,
            },
            opening,
        ))
    }
}

#[derive(Clone)]
pub(crate) struct VaultLive {
    run: VaultRun,
    admission: RunAdmission,
    bridge: Arc<dyn VaultBridge>,
    lost: watch::Sender<bool>,
}

impl VaultLive {
    pub(crate) async fn open_host(
        &self,
        config: ChildConfig,
        log: Arc<ItemLog>,
        entry: VaultHostEntry,
        handoff: &VaultHostHandoff,
    ) -> Result<AcpChild, SwarmError> {
        self.bridge
            .open_host(&self.run, config, log, entry, handoff)
            .await
            .map_err(Into::into)
    }

    pub(crate) fn mark_lost(&self) {
        self.lost.send_replace(true);
    }

    pub(crate) async fn wait_lost(&self) {
        let _ = self.lost.subscribe().wait_for(|lost| *lost).await;
    }

    pub(crate) async fn is_ready(&self) -> Result<bool, SwarmError> {
        if *self.lost.borrow() {
            return Ok(false);
        }
        match self.bridge.status(&self.run.permit).await? {
            Some(run) if run == self.run => Ok(true),
            Some(_) => Err(snapshot_unavailable()),
            None => {
                self.mark_lost();
                Ok(false)
            }
        }
    }

    pub(crate) async fn admit(
        &self,
        store: &dyn SwarmStore,
        receipt: SwarmInputRow,
    ) -> Result<(InputPut, Option<Arc<VaultHold>>), SwarmError> {
        if *self.lost.borrow() {
            return Err(runtime_unavailable());
        }
        let input_id = receipt.input_id.clone();
        let store = store.swarm_vaults().map_err(session_error)?;
        self.bridge.hold(&self.run, &input_id).await?;
        let hold = VaultHold::start(self.clone(), input_id);
        if !self.is_ready().await? {
            return Err(runtime_unavailable());
        }
        let result = store
            .admit_mounted_input(receipt, &self.admission)
            .await
            .map_err(session_error)?;
        let hold = matches!(&result, InputPut::Inserted).then(|| Arc::new(hold));
        Ok((result, hold))
    }
}

pub(crate) struct VaultHold {
    run: VaultRun,
    _stop: oneshot::Sender<()>,
}

impl std::fmt::Debug for VaultHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultHold").finish_non_exhaustive()
    }
}

impl VaultHold {
    pub(crate) fn belongs_to(&self, live: &VaultLive) -> bool {
        self.run == live.run
    }

    fn start(live: VaultLive, input_id: String) -> Self {
        let run = live.run.clone();
        let (stop, mut stopped) = oneshot::channel();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(20)) => {
                        if live.bridge.renew(&live.run, &input_id).await.is_err() {
                            live.mark_lost();
                            break;
                        }
                    }
                }
            }
            let _ = live.bridge.release(&live.run, &input_id).await;
        });
        Self { run, _stop: stop }
    }
}
