//! 受信控制桥契约：许可、run 标识与桥操作；不接触会话存储。

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use crate::actor::{AcpChild, ChildConfig, ItemLog};
use crate::domain::{ErrorCode, ErrorKind, SwarmError};
use crate::vaults::model::{Mount, MountIdentity};
use crate::vaults::session::error;
use crate::vaults::snapshot::{CredentialSpec, NetworkPlan, Snapshot};

use super::{runtime_unavailable, stop_unconfirmed, VaultHostHandoff};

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
    pub(super) snapshot: Option<&'a Snapshot>,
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
