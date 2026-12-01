//! 专用挂载编排：Session owner 持有生命周期；bridge 只执行受信控制操作。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

pub use super::vault_host::VaultHostHandoff;
use super::vault_host::{VaultHostOpening, VaultHostStops};
use super::{AcpChild, ChildConfig, ItemLog};
use crate::domain::{
    EnvironmentKind, EnvironmentRef, ErrorCode, ErrorKind, SessionState, SwarmError,
};
use crate::service::CreateSessionCommand;
use crate::store::{
    InputPut, SwarmBindingRow, SwarmInputRow, SwarmSessionPatch, SwarmSessionRow, SwarmStore,
    VaultStore,
};
use crate::vaults::crypto::VaultKey;
use crate::vaults::model::{Mount, MountIdentity, SealedMount};
use crate::vaults::session::{
    self, dedicated, error, requires_hosted, session_error, VaultIds, ENV_PREFIX,
};
use crate::vaults::snapshot::{
    order, CredentialSpec, MountWrite, NetworkPlan, RunAdmission, Snapshot,
};
use crate::vaults::{validation, VaultError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultBridgeError {
    HostNotAllowed,
    Unavailable,
    StartFailed,
    OutcomeUnknown,
    RegistryFull,
    StopUnconfirmed,
}

impl From<VaultBridgeError> for SwarmError {
    fn from(value: VaultBridgeError) -> Self {
        match value {
            VaultBridgeError::HostNotAllowed => error(ErrorKind::Unprocessable, ErrorCode::VaultHostNotAllowed, "a Vault host is not covered by deployment policy", Some("environment.network")),
            VaultBridgeError::StartFailed => error(ErrorKind::BadGateway, ErrorCode::VaultSandboxStartFailed, "the dedicated Vault run did not become ready", None),
            VaultBridgeError::Unavailable | VaultBridgeError::OutcomeUnknown => runtime_unavailable(),
            VaultBridgeError::RegistryFull => error(ErrorKind::Unavailable, ErrorCode::VaultRuntimeUnavailable, "the dedicated Vault operation registry is full; reconcile the boot before retrying", None),
            VaultBridgeError::StopUnconfirmed => stop_unconfirmed(),
        }
    }
}

pub(super) fn runtime_unavailable() -> SwarmError {
    error(
        ErrorKind::Unavailable,
        ErrorCode::VaultRuntimeUnavailable,
        "the dedicated Vault runtime is unavailable",
        None,
    )
}

pub(super) fn stop_unconfirmed() -> SwarmError {
    error(
        ErrorKind::Unavailable,
        ErrorCode::VaultRuntimeUnavailable,
        "the dedicated sandbox and ACP host stop was not confirmed",
        None,
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultReservation {
    pub sandbox_id: String,
    pub workspace_path: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultPermit {
    pub mount: Mount,
    pub identity: MountIdentity,
    pub operation_id: Uuid,
    pub boot_id: String,
    pub fence_epoch: u64,
    /// 只由受信控制桥持有、使用；`HeaderValue` 必须标记 sensitive。
    pub wire_permit: Option<Arc<WirePermit>>,
}

/// 克隆只是共享同一个消费闸；任何路径都不能重发已交给 HTTP 的材料。
pub struct WirePermit {
    pub(crate) header: reqwest::header::HeaderValue,
    pub(crate) submitted: std::sync::atomic::AtomicBool,
    pub(crate) expires_at: std::time::SystemTime,
}

impl std::fmt::Debug for WirePermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WirePermit(..)")
    }
}

impl PartialEq for WirePermit {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for WirePermit {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultRun {
    pub permit: VaultPermit,
    pub run_id: String,
}

/// 无 Debug/serde；值只交给受信 bridge，绝不进入普通 ACP 声明。
pub struct VaultStart<'a> {
    pub plan: &'a NetworkPlan,
    snapshot: Option<&'a Snapshot>,
}

impl<'a> VaultStart<'a> {
    #[cfg(test)]
    pub(crate) fn empty(plan: &'a NetworkPlan) -> Self {
        Self {
            plan,
            snapshot: None,
        }
    }

    pub fn credentials(&self) -> impl Iterator<Item = (&CredentialSpec, &[u8])> {
        self.snapshot
            .into_iter()
            .flat_map(|s| &s.entries)
            .map(|entry| (&entry.spec, entry.value.as_bytes()))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultHostEntry {
    New,
    Load,
    /// 同一 root：先 load；仅在确认尚未创建时才 new，不自动继续旧工作。
    RecoverCreating,
}

/// 阶段 3 的受信接缝。阶段 4 接入 UDS 和 workspace connector；没有实现时不走普通桥。
#[async_trait]
pub trait VaultBridge: Send + Sync {
    async fn validate(
        &self,
        domains: Option<&[String]>,
        specs: &[CredentialSpec],
    ) -> Result<NetworkPlan, VaultBridgeError>;
    /// 预留 workspace，不启动；同一 operationId 的重放只返回状态。
    async fn reserve(
        &self,
        operation_id: Uuid,
        logical_id: &str,
        logical_env_id: &str,
        root_id: &str,
    ) -> Result<VaultReservation, VaultBridgeError>;
    /// 会话路由键只用于查找；预留和启动各自使用不可复用的操作 ID。
    /// 修复查询可以取得正在关闭的预留，仅用于定向清理。
    async fn reservation(
        &self,
        logical_id: &str,
        repair: bool,
    ) -> Result<Option<(Uuid, MountIdentity)>, VaultBridgeError>;
    /// 按 operationId 及完整身份先废止该预留的许可，然后确认关闭。
    async fn close_reservation(
        &self,
        operation_id: Uuid,
        identity: &MountIdentity,
    ) -> Result<(), VaultBridgeError>;
    /// 基于重新读取的持久代准备一次性许可，不得接受上一个 boot/epoch 的许可。
    async fn prepare(
        &self,
        mount: &Mount,
        identity: &MountIdentity,
        operation_id: Uuid,
        plan: &NetworkPlan,
        specs: &[CredentialSpec],
    ) -> Result<VaultPermit, VaultBridgeError>;
    /// 消费许可时原子复核预留仍活、身份和代匹配、许可未被废止，不能只依赖调用端查询。
    async fn start(
        &self,
        permit: &VaultPermit,
        payload: VaultStart<'_>,
    ) -> Result<VaultRun, VaultBridgeError>;
    /// 只返回仍活且与许可身份、epoch 和代匹配的 run。结果未知时只查询，不重发秘密材料。
    async fn status(&self, permit: &VaultPermit) -> Result<Option<VaultRun>, VaultBridgeError>;
    async fn fence(&self, mount: &Mount, identity: &MountIdentity) -> Result<(), VaultBridgeError>;
    async fn close(&self, mount: &Mount, identity: &MountIdentity) -> Result<(), VaultBridgeError>;
    /// 排空须撤销旧许可并回读停止。默认不把普通 fence 当作维护确认。
    async fn drain(
        &self,
        _mount: &Mount,
        _identity: &MountIdentity,
    ) -> Result<(), VaultBridgeError> {
        Err(VaultBridgeError::StopUnconfirmed)
    }
    /// 只为当前仍活的 run 新增 hold；close/fence 必须废止旧 run 的 hold。
    async fn hold(&self, run: &VaultRun, input_id: &str) -> Result<(), VaultBridgeError>;
    async fn renew(&self, run: &VaultRun, input_id: &str) -> Result<(), VaultBridgeError>;
    async fn release(&self, run: &VaultRun, input_id: &str) -> Result<(), VaultBridgeError>;
    /// Host 只能使用该 run 的受信 connector；没有普通 `SandboxMcpBinding` 回退。
    async fn open_host(
        &self,
        _run: &VaultRun,
        _config: ChildConfig,
        _log: Arc<ItemLog>,
        _entry: VaultHostEntry,
        _handoff: &VaultHostHandoff,
    ) -> Result<AcpChild, VaultBridgeError> {
        Err(VaultBridgeError::Unavailable)
    }
}

#[derive(Clone, Default)]
pub struct VaultRuntimeConfig {
    key: Option<Arc<VaultKey>>,
    bridge: Option<Arc<dyn VaultBridge>>,
    // 每个 AcpSwarmService 构造自己的登记表；配置克隆不共享 actor 的停止证明。
    pub(super) stops: Arc<VaultHostStops>,
}

impl VaultRuntimeConfig {
    pub fn new(key: Option<Arc<VaultKey>>, bridge: Option<Arc<dyn VaultBridge>>) -> Self {
        Self {
            key,
            bridge,
            stops: Arc::default(),
        }
    }

    pub(super) fn check_admission(&self) -> Result<(), SwarmError> {
        if self.stops.is_retired() {
            return Err(stop_unconfirmed());
        }
        Ok(())
    }

    fn bridge(&self) -> Result<&Arc<dyn VaultBridge>, SwarmError> {
        self.bridge.as_ref().ok_or_else(runtime_unavailable)
    }
}

impl std::fmt::Debug for VaultRuntimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultRuntimeConfig")
            .field("enabled", &self.key.is_some())
            .field("bridge", &self.bridge.is_some())
            .finish()
    }
}

pub(crate) struct VaultMounts<'a> {
    store: &'a dyn SwarmStore,
    config: &'a VaultRuntimeConfig,
}

impl<'a> VaultMounts<'a> {
    pub(crate) fn new(store: &'a dyn SwarmStore, config: &'a VaultRuntimeConfig) -> Self {
        Self { store, config }
    }

    pub(super) fn store(&self) -> Result<&dyn VaultStore, SwarmError> {
        self.store.swarm_vaults().map_err(session_error)
    }

    pub(crate) fn create_intent(&self, command: &CreateSessionCommand) -> Result<bool, SwarmError> {
        let ids = command.vault_ids.normalized()?;
        if let Some(domains) = &command.vault_allowed_domains {
            if validation::allowed_domains(domains.clone())
                .map_err(|_| session::network_unsupported())?
                != *domains
            {
                return Err(session::network_unsupported());
            }
        }
        session::wants_dedicated(
            self.config.key.is_some(),
            command.environment,
            command.environment_id.as_deref(),
            !command.mcp_tools.is_empty(),
            ids.as_deref(),
            command.vault_allowed_domains.as_deref(),
        )
    }

    pub(crate) async fn check_create_identity(
        &self,
        row: &SwarmSessionRow,
        command: &CreateSessionCommand,
    ) -> Result<(), SwarmError> {
        require_unquarantined(row)?;
        let ids = command.vault_ids.normalized()?;
        let mount = if is_vault_session(row) {
            let identity = self.identity(row).await?;
            self.require_reservation(&row.logical_id, &identity).await?;
            Some(self.mount(row).await?)
        } else {
            None
        };
        let current = mount.as_ref().map_or(&[][..], |m| m.vault_ids.as_slice());
        if ids.as_deref().is_some_and(|ids| ids != current)
            || command
                .vault_allowed_domains
                .as_ref()
                .is_some_and(|domains| {
                    mount.as_ref().and_then(|m| m.allowed_domains.as_ref()) != Some(domains)
                })
        {
            return Err(identity_conflict());
        }
        Ok(())
    }

    pub(crate) async fn mount(&self, row: &SwarmSessionRow) -> Result<Mount, SwarmError> {
        self.store()?
            .get_mount(&row.logical_id)
            .await
            .map_err(session_error)?
            .ok_or_else(snapshot_unavailable)
    }

    async fn identity(&self, row: &SwarmSessionRow) -> Result<MountIdentity, SwarmError> {
        if row.environment.kind != EnvironmentKind::OpenAiHosted || !row.mcp_tools.is_empty() {
            return Err(snapshot_unavailable());
        }
        let env = row
            .environment
            .id
            .as_deref()
            .filter(|id| dedicated(id))
            .ok_or_else(snapshot_unavailable)?;
        let binding = self
            .store
            .swarm_get_binding(env)
            .await
            .map_err(|_| snapshot_unavailable())?
            .ok_or_else(snapshot_unavailable)?;
        if binding.logical_env_id != env
            || binding.logical_id != row.logical_id
            || !session::is_absolute_workspace(&binding.workspace_path)
            || binding.sandbox_id.is_empty()
        {
            return Err(snapshot_unavailable());
        }
        Ok(MountIdentity {
            root_session_id: row.root_session_id.clone(),
            logical_env_id: env.to_owned(),
            sandbox_id: binding.sandbox_id,
            workspace_path: binding.workspace_path,
        })
    }

    async fn read(
        &self,
        row: &SwarmSessionRow,
    ) -> Result<(SealedMount, MountIdentity), SwarmError> {
        let identity = self.identity(row).await?;
        let sealed = self
            .store()?
            .sealed_mount(&row.logical_id, &identity)
            .await
            .map_err(session_error)?
            .ok_or_else(snapshot_unavailable)?;
        Ok((sealed, identity))
    }

    /// 对所有新建意图查同一操作槽，避免省略 Vault 字段的重试绕过专用预留。
    pub(crate) async fn reconcile_create(
        &self,
        logical_id: &str,
        dedicated: bool,
    ) -> Result<(Option<SwarmSessionRow>, Option<String>), SwarmError> {
        // 关闭态未装配控制桥。启用部署不能把暂时失联当成普通创建。
        let Some(bridge) = &self.config.bridge else {
            return if dedicated {
                Err(runtime_unavailable())
            } else {
                Ok((None, None))
            };
        };
        if dedicated {
            self.config.check_admission()?;
        }
        let store = self.store()?;
        let status = bridge.reservation(logical_id, dedicated).await;
        // 已拿到事务锁的旧 COMMIT 必须先终结；已持久化的行不重新分配 root。
        let row = store
            .reconcile_mount_create(logical_id, None)
            .await
            .map_err(session_error)?;
        if let Some((row, _)) = row {
            return Ok((Some(row), None));
        }
        let Some((operation_id, identity)) = status.map_err(SwarmError::from)? else {
            return Ok((None, None));
        };
        // 省略专用意图的请求不能替未绑定的 Vault 预留发起普通创建，也不能
        // 关闭自己无法接续的预留、丢掉可供显式重试使用的 root。
        if !dedicated
            || !session::dedicated(&identity.logical_env_id)
            || identity.root_session_id.is_empty()
            || identity.sandbox_id.is_empty()
            || !session::is_absolute_workspace(&identity.workspace_path)
        {
            return Err(runtime_unavailable());
        }
        // close_reservation 先废止许可再关闭；不能持数据库锁等待桥。
        self.config.check_admission()?;
        bridge.close_reservation(operation_id, &identity).await?;
        // 重读并隔离匹配已关闭身份的迟到行，任何已出现的行都不在此路径采用。
        if store
            .reconcile_mount_create(logical_id, Some(&identity))
            .await
            .map_err(|_| runtime_unavailable())?
            .is_some()
        {
            return Err(runtime_unavailable());
        }
        // 只重试同一逻辑会话的 root；新环境 ID 与旧预留隔离。
        Ok((None, Some(identity.root_session_id)))
    }

    async fn require_reservation(
        &self,
        logical_id: &str,
        identity: &MountIdentity,
    ) -> Result<(), SwarmError> {
        let current = self.config.bridge()?.reservation(logical_id, false).await?;
        if current
            .as_ref()
            .is_some_and(|(_, current)| current == identity)
        {
            return Ok(());
        }
        // 也覆盖第二次对账之后才提交的旧 owner。只隔离旧身份，绝不重铸或删除 root。
        let isolated = match self.store() {
            Ok(store) => store
                .reconcile_mount_create(logical_id, Some(identity))
                .await
                .is_ok(),
            Err(_) => false,
        };
        if !isolated {
            tracing::warn!(logical_id, "无法持久化已关闭 Vault 预留的会话隔离状态");
        }
        Err(runtime_unavailable())
    }

    pub(crate) async fn create(
        &self,
        mut row: SwarmSessionRow,
        command: &CreateSessionCommand,
    ) -> Result<SwarmSessionRow, SwarmError> {
        let bridge = self.config.bridge()?;
        let store = self.store()?;
        let operation_id = Uuid::now_v7();
        let mount = Mount {
            logical_id: row.logical_id.clone(),
            generation: 1,
            vault_ids: command.vault_ids.normalized()?.unwrap_or_default(),
            allowed_domains: command.vault_allowed_domains.clone(),
        };
        let mut candidate = self.preflight(&mount, None, None).await?;
        self.config.check_admission()?;
        let env = format!("{ENV_PREFIX}{}", Uuid::now_v7());
        let reserved = bridge
            .reserve(operation_id, &row.logical_id, &env, &row.root_session_id)
            .await?;
        let identity = MountIdentity {
            root_session_id: row.root_session_id.clone(),
            logical_env_id: env.clone(),
            sandbox_id: reserved.sandbox_id,
            workspace_path: reserved.workspace_path,
        };
        let path = Path::new(&identity.workspace_path);
        if !session::is_absolute_workspace(&identity.workspace_path)
            || identity.sandbox_id.is_empty()
        {
            bridge.close_reservation(operation_id, &identity).await?;
            return Err(snapshot_unavailable());
        }
        let binding = SwarmBindingRow {
            logical_env_id: env.clone(),
            logical_id: row.logical_id.clone(),
            sandbox_id: identity.sandbox_id.clone(),
            workspace_path: identity.workspace_path.clone(),
            sandbox_root: path.parent().unwrap_or(path).to_string_lossy().into_owned(),
            settings_profile: None,
            token_file: None,
            last_run_id: None,
            last_used_at: row.created_at.clone(),
        };
        row.state = SessionState::VaultCreating;
        row.environment = EnvironmentRef {
            kind: EnvironmentKind::OpenAiHosted,
            id: Some(env),
        };
        for attempt in 0..3 {
            self.require_reservation(&row.logical_id, &identity).await?;
            let write = candidate.finish(
                mount.clone(),
                identity.clone(),
                None,
                self.config.key.clone(),
            );
            let failure = match store
                .create_mounted_session(row.clone(), binding.clone(), write)
                .await
            {
                Ok(()) => {
                    // 写入成功不能证明旧 owner 的预留尚未被对账关闭。
                    self.require_reservation(&row.logical_id, &identity).await?;
                    return Ok(row);
                }
                Err(VaultError::CommitUnknown) => {
                    let persisted = store
                        .reconcile_mount_create(&row.logical_id, None)
                        .await
                        .map_err(session_error)?;
                    if let Some((persisted, Some(persisted_mount))) = persisted {
                        require_unquarantined(&persisted)?;
                        if persisted.root_session_id == row.root_session_id
                            && persisted.environment == row.environment
                            && persisted_mount == mount
                            && self.identity(&persisted).await? == identity
                        {
                            self.require_reservation(&row.logical_id, &identity).await?;
                            return Ok(persisted);
                        }
                    }
                    // 下一次 create 走租约对账；本次不释放可能已绑定的预留。
                    return Err(runtime_unavailable());
                }
                Err(VaultError::PreflightChanged) if attempt < 2 => {
                    match self.preflight(&mount, None, None).await {
                        Ok(next) => {
                            candidate = next;
                            continue;
                        }
                        Err(error) => {
                            bridge.close_reservation(operation_id, &identity).await?;
                            return Err(error);
                        }
                    }
                }
                Err(VaultError::Conflict) => {
                    bridge.close_reservation(operation_id, &identity).await?;
                    // 若旧写入晚于第二次对账，它仍可能赢得唯一行；不能把它作为成功重放。
                    if let Some((persisted, _)) = store
                        .reconcile_mount_create(&row.logical_id, None)
                        .await
                        .map_err(session_error)?
                    {
                        self.check_create_identity(&persisted, command).await?;
                    }
                    return Err(session_error(VaultError::Conflict));
                }
                Err(error) => error,
            };
            bridge.close_reservation(operation_id, &identity).await?;
            return Err(session_error(failure));
        }
        Err(snapshot_unavailable())
    }

    pub(crate) async fn candidate(
        &self,
        row: &SwarmSessionRow,
        ids: &VaultIds,
        has_tools: bool,
    ) -> Result<Option<MountWrite>, SwarmError> {
        require_unquarantined(row)?;
        let ids = ids.normalized()?;
        if !is_vault_session(row) {
            if ids.as_ref().is_some_and(|ids| !ids.is_empty()) {
                if self.config.key.is_none() {
                    return Err(session_error(VaultError::Disabled));
                }
                return Err(requires_hosted());
            }
            return Ok(None);
        }
        if has_tools {
            return Err(requires_hosted());
        }
        let Some(ids) = ids else {
            return Ok(None);
        };
        let current = self.mount(row).await?;
        if ids == current.vault_ids {
            return Ok(None);
        }
        let mount = Mount {
            logical_id: current.logical_id.clone(),
            generation: current
                .generation
                .checked_add(1)
                .ok_or_else(snapshot_unavailable)?,
            vault_ids: ids,
            allowed_domains: current.allowed_domains.clone(),
        };
        let identity = self.identity(row).await?;
        let snapshot = if mount
            .vault_ids
            .iter()
            .any(|id| current.vault_ids.binary_search(id).is_ok())
        {
            let (sealed, verified) = self.read(row).await?;
            if sealed.mount != current || verified != identity {
                return Err(snapshot_unavailable());
            }
            Some(Snapshot::open(self.key()?, &sealed, &identity).map_err(session_error)?)
        } else {
            None
        };
        if !mount.vault_ids.is_empty() {
            self.key()?;
        }
        let candidate = self.preflight(&mount, Some(&current), snapshot).await?;
        Ok(Some(candidate.finish(
            mount,
            identity,
            Some(current.generation),
            self.config.key.clone(),
        )))
    }

    async fn preflight(
        &self,
        mount: &Mount,
        current: Option<&Mount>,
        old: Option<Snapshot>,
    ) -> Result<Candidate, SwarmError> {
        let bridge = self.config.bridge()?;
        let added: Vec<_> = mount
            .vault_ids
            .iter()
            .filter(|id| current.is_none_or(|current| current.vault_ids.binary_search(id).is_err()))
            .cloned()
            .collect();
        let store = self.store()?;
        for id in mount.vault_ids.iter().filter(|id| !added.contains(id)) {
            store.get_vault(id).await.map_err(session_error)?;
        }
        let expected: Vec<_> = store
            .mount_credentials(&added)
            .await
            .map_err(session_error)?
            .iter()
            .map(CredentialSpec::from)
            .collect();
        let mut retained = old.map(|old| old.entries).unwrap_or_default();
        retained.retain(|entry| mount.vault_ids.binary_search(&entry.spec.vault_id).is_ok());
        let mut specs: Vec<_> = retained
            .iter()
            .map(|entry| entry.spec.clone())
            .chain(expected.iter().cloned())
            .collect();
        specs.sort_unstable_by(|left, right| order(left).cmp(&order(right)));
        let mut names = BTreeSet::new();
        for spec in &specs {
            validation::secret_name(&spec.name).map_err(session_error)?;
            validation::validate_mount_network(&spec.networking, mount.allowed_domains.as_deref())
                .map_err(|_| session::network_unsupported())?;
            if !names.insert(&spec.name) {
                return Err(error(
                    ErrorKind::Conflict,
                    ErrorCode::VaultSecretNameConflict,
                    "multiple mounted credentials use the same secret name",
                    Some("vault_ids"),
                ));
            }
        }
        let plan = bridge
            .validate(mount.allowed_domains.as_deref(), &specs)
            .await?;
        plan.validate(&specs, mount.allowed_domains.as_deref())
            .map_err(session_error)?;
        Ok(Candidate {
            added,
            expected,
            retained,
            plan,
        })
    }

    pub(crate) async fn fence(&self, row: &SwarmSessionRow) -> Result<(), SwarmError> {
        self.key()?;
        self.config
            .bridge()?
            .fence(&self.mount(row).await?, &self.identity(row).await?)
            .await
            .map_err(Into::into)
    }

    pub(crate) async fn close(&self, row: &SwarmSessionRow) -> Result<(), SwarmError> {
        self.key()?;
        self.config
            .bridge()?
            .close(&self.mount(row).await?, &self.identity(row).await?)
            .await
            .map_err(Into::into)
    }

    pub(super) async fn drain(&self, row: &SwarmSessionRow) -> Result<(), SwarmError> {
        self.config
            .bridge()?
            .drain(&self.mount(row).await?, &self.identity(row).await?)
            .await
            .map_err(Into::into)
    }

    pub(crate) async fn patch(
        &self,
        patch: SwarmSessionPatch,
        write: MountWrite,
    ) -> Result<(), VaultError> {
        let expected = write.mount.clone();
        let store = self.store.swarm_vaults()?;
        match store.patch_mounted_session(patch, write).await {
            // Never un-fence on an unknown result. A subsequent start reads the persisted generation.
            Err(VaultError::CommitUnknown)
                if store
                    .get_mount(&expected.logical_id)
                    .await
                    .ok()
                    .flatten()
                    .as_ref()
                    == Some(&expected) =>
            {
                Ok(())
            }
            result => result,
        }
    }

    pub(crate) async fn patch_after_fence(
        &self,
        row: &SwarmSessionRow,
        patch: &SwarmSessionPatch,
        ids: &VaultIds,
        mut candidate: MountWrite,
    ) -> Result<(), SwarmError> {
        let expected_generation = candidate.expected_generation;
        for _ in 0..2 {
            match self.patch(patch.clone(), candidate).await {
                Err(VaultError::PreflightChanged) => {
                    candidate = self
                        .candidate(row, ids, false)
                        .await?
                        .ok_or_else(snapshot_unavailable)?;
                    if candidate.expected_generation != expected_generation {
                        return Err(snapshot_unavailable());
                    }
                }
                result => return result.map_err(session_error),
            }
        }
        self.patch(patch.clone(), candidate)
            .await
            .map_err(session_error)
    }

    pub(super) fn require_enabled(&self) -> Result<(), SwarmError> {
        self.key().map(|_| ())
    }

    fn key(&self) -> Result<&VaultKey, SwarmError> {
        self.config
            .key
            .as_deref()
            .ok_or_else(|| session_error(VaultError::Disabled))
    }

    pub(super) async fn start(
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

struct Candidate {
    added: Vec<String>,
    expected: Vec<CredentialSpec>,
    retained: Vec<crate::vaults::snapshot::SnapshotEntry>,
    plan: NetworkPlan,
}

impl Candidate {
    fn finish(
        self,
        mount: Mount,
        identity: MountIdentity,
        expected_generation: Option<i64>,
        key: Option<Arc<VaultKey>>,
    ) -> MountWrite {
        let retained_ids = self
            .retained
            .iter()
            .map(|entry| {
                (
                    entry.spec.vault_id.clone(),
                    entry.spec.credential_id.clone(),
                )
            })
            .collect();
        MountWrite {
            mount,
            identity,
            expected_generation,
            added_vaults: self.added,
            expected_added: self.expected,
            retained_ids,
            retained: self.retained,
            plan: self.plan,
            key,
        }
    }
}

pub(crate) fn is_vault_session(row: &SwarmSessionRow) -> bool {
    row.environment.id.as_deref().is_some_and(dedicated)
}

fn require_unquarantined(row: &SwarmSessionRow) -> Result<(), SwarmError> {
    if is_vault_session(row) && row.state == SessionState::Stopped {
        return Err(runtime_unavailable());
    }
    Ok(())
}

fn snapshot_unavailable() -> SwarmError {
    session_error(VaultError::SnapshotUnavailable)
}

fn identity_conflict() -> SwarmError {
    error(
        ErrorKind::Conflict,
        ErrorCode::IdentityConflict,
        "explicit Vault intent differs from the persisted session",
        Some("vault_ids"),
    )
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
