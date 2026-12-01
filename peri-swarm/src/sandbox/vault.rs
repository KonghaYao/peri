//! 私有 Vault 控制桥。请求目的地和 header 不来自会话数据或外部 ACP。

use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::vault_wire::*;
use crate::actor::vault_mount::{
    VaultBridge, VaultBridgeError, VaultHostEntry, VaultHostHandoff, VaultPermit, VaultReservation,
    VaultRun, VaultStart, WirePermit,
};
use crate::actor::{AcpChild, ChildConfig, ItemLog};
use crate::vaults::model::{Mount, MountIdentity};
use crate::vaults::snapshot::{CredentialSpec, NetworkPlan};

#[path = "vault_frame.rs"]
mod frame;

const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
const START_TIMEOUT: Duration = Duration::from_secs(45);
const CONTROL_PATH: &str = "/internal/v1/vault-sandboxes";
// 与 Docker frozen install 交付的 SRT 补丁完全一致。
const SRT_FINGERPRINT: &str =
    include_str!("../../../npm-packages/peri-sandbox/scripts/srt-vault.sha256");

type Result<T> = std::result::Result<T, VaultBridgeError>;

#[derive(Clone)]
pub(crate) struct BunVaultClient {
    socket: PathBuf,
    bearer: HeaderValue,
    http: reqwest::Client,
    writer_directory: Option<Arc<std::fs::File>>,
}

impl BunVaultClient {
    pub(crate) fn writer(mut self) -> Result<Self> {
        let directory = crate::actor::vault_drain::acquire_vault_writer(&self.socket)
            .map_err(|_| VaultBridgeError::StopUnconfirmed)?;
        self.writer_directory = Some(Arc::new(directory));
        Ok(self)
    }
    pub(crate) fn new(socket: PathBuf, bearer: &str) -> Result<Self> {
        let mut bearer = HeaderValue::from_str(&Zeroizing::new(format!("Bearer {bearer}")))
            .map_err(|_| VaultBridgeError::Unavailable)?;
        bearer.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, bearer.clone());
        headers.insert(VERSION_HEADER, HeaderValue::from_static("1"));
        let http = reqwest::Client::builder()
            .unix_socket(socket.clone())
            .default_headers(headers)
            .http1_only()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            // 每次都连接当前 inode，旧 Bun boot 的 pooled 连接不可继续发请求。
            .pool_max_idle_per_host(0)
            .connect_timeout(Duration::from_secs(2))
            .timeout(CONTROL_TIMEOUT)
            .build()
            .map_err(|_| VaultBridgeError::Unavailable)?;
        Ok(Self {
            socket,
            bearer,
            http,
            writer_directory: None,
        })
    }

    fn request(&self, method: Method, env: &str, verb: &str) -> Result<reqwest::RequestBuilder> {
        if !vault_env(env) {
            return Err(VaultBridgeError::Unavailable);
        }
        Ok(self.http.request(
            method,
            format!("{CONTROL_ORIGIN}{CONTROL_PATH}/{env}/{verb}"),
        ))
    }

    async fn check_socket(&self) -> Result<()> {
        let path = self.socket.clone();
        let writer = self.writer_directory.clone();
        tokio::task::spawn_blocking(move || {
            if let Some(dir) = writer {
                crate::actor::vault_drain::verify_vault_directory(&path, &dir)
                    .map_err(|_| VaultBridgeError::StopUnconfirmed)?;
            }
            verify_socket(&path).map_err(|_| VaultBridgeError::Unavailable)
        })
        .await
        .map_err(|_| VaultBridgeError::Unavailable)?
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        self.check_socket().await?;
        request
            .send()
            .await
            .map_err(|_| VaultBridgeError::OutcomeUnknown)
    }

    pub(crate) async fn probe(&self) -> Result<()> {
        self.handshake().await.map(|_| ())
    }

    async fn handshake(&self) -> Result<Handshake> {
        let request = self
            .http
            .get(format!("{CONTROL_ORIGIN}/internal/v1/vault-runtime"));
        let state: Handshake = self
            .get(request)
            .await?
            .ok_or(VaultBridgeError::Unavailable)?;
        if state.vault_runtime != VERSION
            || !identifier(&state.boot_id, "boot_", 32)
            || !state.available
            || !state.provider_supported
            || state.provider != "linux-process-group"
            || state.boot_confirmed != Some(true)
            || !state.srt.available
            || state.srt.version != "0.0.81"
            || state.srt.fingerprint != SRT_FINGERPRINT.trim()
        {
            return Err(VaultBridgeError::Unavailable);
        }
        Ok(state)
    }

    async fn get<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<Option<T>> {
        let response = self.send(request).await?;
        match response.status() {
            StatusCode::OK => decode(response).await.map(Some),
            StatusCode::NOT_FOUND => {
                let failure: ErrorResponse = decode(response).await?;
                match failure.error.code.as_str() {
                    "vault_operation_unknown" | "vault_environment_unknown" => Ok(None),
                    _ => Err(VaultBridgeError::Unavailable),
                }
            }
            _ => Err(VaultBridgeError::Unavailable),
        }
    }

    async fn post<T: DeserializeOwned>(&self, env: &str, verb: &str, payload: Value) -> Result<T> {
        let body = serde_json::to_vec(&payload).map_err(|_| VaultBridgeError::Unavailable)?;
        if body.len() > MAX_BODY {
            return Err(VaultBridgeError::Unavailable);
        }
        let request = self
            .request(Method::POST, env, verb)?
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        let response = self.send(request).await?;
        match response.status() {
            StatusCode::OK => decode(response)
                .await
                .map_err(|_| VaultBridgeError::OutcomeUnknown),
            StatusCode::UNPROCESSABLE_ENTITY if verb == "validate" => {
                Err(VaultBridgeError::HostNotAllowed)
            }
            StatusCode::SERVICE_UNAVAILABLE => Err(control_failure(response).await),
            _ => Err(VaultBridgeError::OutcomeUnknown),
        }
    }

    async fn reservation_by_session(&self, logical_id: &str) -> Result<Option<Environment>> {
        let request = self
            .http
            .get(format!("{CONTROL_ORIGIN}{CONTROL_PATH}/status"))
            .query(&[("session", logical_id)]);
        let state: Option<Environment> = self.get(request).await?;
        if state
            .as_ref()
            .is_some_and(|state| state.session_id != logical_id)
        {
            return Err(VaultBridgeError::Unavailable);
        }
        Ok(state)
    }

    async fn environment(&self, env: &str) -> Result<Option<Environment>> {
        self.get(self.request(Method::GET, env, "status")?).await
    }

    async fn reservation_at(&self, env: &str, operation: Uuid) -> Result<Option<Environment>> {
        self.get(self.operation_request(env, operation)?).await
    }

    // close/fence 的 200 不是凭据失效的唯一证据：回包丢失时仍只认当前代已停止。
    async fn stop(
        &self,
        mount: &Mount,
        identity: &MountIdentity,
        current: Environment,
        close: bool,
    ) -> Result<()> {
        current.check_owner(mount, identity)?;
        let verb = if close { "close" } else { "fence" };
        let mut payload = owner_payload(mount, identity, &current);
        // 挂载已经提交到下一代但尚未 reconcile 时，关停仍针对 Bun 上的原代。
        payload["generation"] = json!(current.generation);
        let _: Result<Value> = self.post(&identity.logical_env_id, verb, payload).await;
        let confirmed = self
            .reservation_at(&identity.logical_env_id, current.operation_id)
            .await?
            .ok_or(VaultBridgeError::StopUnconfirmed)?;
        confirmed.check_owner(mount, identity)?;
        if confirmed.boot_id == current.boot_id
            && confirmed.operation_id == current.operation_id
            && confirmed.generation == current.generation
            && confirmed.quiescent == Some(true)
            && confirmed.run_id.is_none()
            && confirmed.state == State::Closed
            && confirmed
                .operation
                .as_ref()
                .is_none_or(|op| matches!(op.state, State::Closed | State::Expired | State::Failed))
            && if close {
                confirmed.reservation_state == ReservationState::Closed
            } else {
                confirmed.reservation_state == ReservationState::Live
                    && confirmed.last_fenced_epoch.is_some_and(|epoch| {
                        epoch > current.fence_epoch && epoch <= confirmed.fence_epoch
                    })
            }
        {
            return Ok(());
        }
        Err(VaultBridgeError::StopUnconfirmed)
    }

    async fn hold_request(&self, verb: &str, run: &VaultRun, input_id: &str) -> Result<()> {
        let permit = &run.permit;
        // 输入 ID 是公开 API 值，不直接用作协议内部 hold 键。
        let input_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, input_id.as_bytes());
        let request = self
            .request(Method::POST, &permit.identity.logical_env_id, verb)?
            .header(CONTENT_TYPE, "application/json")
            .body(
                json!({ "bootId": permit.boot_id, "generation": permit.mount.generation,
                          "runId": run.run_id, "inputId": input_id })
                .to_string(),
            );
        let response = self.send(request).await?;
        match response.status() {
            StatusCode::OK if verb != "release" => {
                let reply: HoldResponse = decode(response).await?;
                (reply.vault_runtime == VERSION)
                    .then_some(())
                    .ok_or(VaultBridgeError::Unavailable)
            }
            StatusCode::NO_CONTENT if verb == "release" => Ok(()),
            _ => Err(VaultBridgeError::Unavailable),
        }
    }
}

#[derive(serde::Deserialize)]
struct ErrorResponse {
    error: ErrorCode,
}
#[derive(serde::Deserialize)]
struct ErrorCode {
    code: String,
}

async fn control_failure(response: reqwest::Response) -> VaultBridgeError {
    match decode::<ErrorResponse>(response)
        .await
        .as_ref()
        .map(|reply| reply.error.code.as_str())
    {
        Ok("vault_operation_registry_full") => VaultBridgeError::RegistryFull,
        Ok("vault_stop_unconfirmed") => VaultBridgeError::StopUnconfirmed,
        _ => VaultBridgeError::OutcomeUnknown,
    }
}
#[derive(serde::Deserialize)]
struct HoldResponse {
    vault_runtime: u8,
}

async fn decode<T: DeserializeOwned>(mut response: reqwest::Response) -> Result<T> {
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BODY as u64)
    {
        return Err(VaultBridgeError::Unavailable);
    }
    // prepare 回包含一次性许可；在扩容前预留完整上限以免旧分配留下副本。
    let mut body = Zeroizing::new(Vec::with_capacity(MAX_BODY));
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| VaultBridgeError::OutcomeUnknown)?
    {
        if chunk.len() > MAX_BODY - body.len() {
            return Err(VaultBridgeError::Unavailable);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| VaultBridgeError::Unavailable)
}

fn verify_socket(path: &Path) -> io::Result<()> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private Vault socket is not usable",
        )
    };
    let parent = path.parent().ok_or_else(invalid)?;
    let dir = std::fs::symlink_metadata(parent)?;
    let socket = std::fs::symlink_metadata(path)?;
    // SAFETY: geteuid 不接收指针，不修改任何进程状态。
    let uid = unsafe { libc::geteuid() };
    if !dir.is_dir()
        || dir.mode() & 0o777 != 0o700
        || dir.uid() != uid
        || std::fs::canonicalize(parent)? != parent
        || !socket.file_type().is_socket()
        || socket.mode() & 0o777 != 0o600
        || socket.uid() != uid
    {
        return Err(invalid());
    }
    Ok(())
}

fn owner_payload(mount: &Mount, identity: &MountIdentity, state: &Environment) -> Value {
    json!({
        "bootId": state.boot_id, "fenceEpoch": state.fence_epoch,
        "operationId": state.operation_id, "generation": mount.generation,
        "sessionId": mount.logical_id, "rootId": identity.root_session_id,
        "sandboxId": identity.sandbox_id, "workspacePath": identity.workspace_path,
    })
}

fn checked_run(permit: &VaultPermit, reply: Operation) -> Result<Option<VaultRun>> {
    if reply.boot_id != permit.boot_id {
        return Ok(None);
    }
    if reply.vault_runtime != VERSION
        || reply.operation_id != permit.operation_id
        || reply.generation != permit.mount.generation
        || reply.logical_env_id != permit.identity.logical_env_id
        || reply.sandbox_id != permit.identity.sandbox_id
        || reply.fence_epoch != permit.fence_epoch
    {
        return Err(VaultBridgeError::Unavailable);
    }
    if reply.state != State::Ready {
        return Ok(None);
    }
    let run_id = reply
        .run_id
        .filter(|id| identifier(id, "run_", 24))
        .ok_or(VaultBridgeError::Unavailable)?;
    Ok(Some(VaultRun {
        permit: permit.clone(),
        run_id,
    }))
}

#[async_trait]
impl VaultBridge for BunVaultClient {
    async fn validate(
        &self,
        domains: Option<&[String]>,
        specs: &[CredentialSpec],
    ) -> Result<NetworkPlan> {
        self.handshake().await?;
        // validate 本身无状态；Bun 要求 route 段满足专用 namespace。
        let credentials: Vec<_> = specs.iter().map(|spec| {
            let (networking, allowed_hosts) = spec.networking.columns();
            json!({ "name": spec.name, "networking": networking, "allowedHosts": allowed_hosts })
        }).collect();
        let mut body = json!({ "credentials": credentials });
        if let Some(domains) = domains {
            body["allowedDomains"] = json!(domains);
        }
        let reply: Validated = self.post("env_vlt_preflight", "validate", body).await?;
        if reply.vault_runtime != VERSION {
            return Err(VaultBridgeError::Unavailable);
        }
        reply.plan.into_plan(specs, domains)
    }

    async fn reserve(
        &self,
        operation_id: Uuid,
        logical_id: &str,
        env: &str,
        root_id: &str,
    ) -> Result<VaultReservation> {
        if operation_id.is_nil() || Uuid::parse_str(root_id).is_err() {
            return Err(VaultBridgeError::Unavailable);
        }
        let boot = self.handshake().await?.boot_id;
        let checked = |state: Environment| {
            let identity = state.identity(operation_id).ok()?;
            (state.boot_id == boot
                && state.session_id == logical_id
                && identity.logical_env_id == env
                && identity.root_session_id == root_id
                && state.generation == 1
                && state.reservation_state == ReservationState::Live
                && state.state == State::Reserved
                && state.run_id.is_none()
                && state.operation.is_none())
            .then_some(VaultReservation {
                sandbox_id: identity.sandbox_id,
                workspace_path: identity.workspace_path,
            })
        };
        let body = json!({ "bootId": boot, "operationId": operation_id, "sessionId": logical_id, "rootId": root_id, "generation": 1 });
        match self.post(env, "reserve", body).await {
            Ok(state) => {
                if let Some(reservation) = checked(state) {
                    return Ok(reservation);
                }
            }
            Err(VaultBridgeError::OutcomeUnknown) => {}
            Err(error) => return Err(error),
        }
        self.reservation_at(env, operation_id)
            .await?
            .and_then(checked)
            .ok_or(VaultBridgeError::OutcomeUnknown)
    }

    async fn reservation(
        &self,
        logical_id: &str,
        repair: bool,
    ) -> Result<Option<(Uuid, MountIdentity)>> {
        let Some(state) = self.reservation_by_session(logical_id).await? else {
            return Ok(None);
        };
        let id = state.operation_id;
        match state.reservation_state {
            ReservationState::Live => Ok(Some((id, state.identity(id)?))),
            ReservationState::Closing if repair => Ok(Some((id, state.identity(id)?))),
            ReservationState::Closing => Err(VaultBridgeError::StopUnconfirmed),
            ReservationState::Closed => Err(VaultBridgeError::Unavailable),
        }
    }

    async fn close_reservation(&self, id: Uuid, identity: &MountIdentity) -> Result<()> {
        // 按原环境 ID 查证，不能在同 operation 的后继预留上执行 close。
        let current = self
            .environment(&identity.logical_env_id)
            .await?
            .ok_or(VaultBridgeError::Unavailable)?;
        if current.identity(id)? != *identity {
            return Err(VaultBridgeError::Unavailable);
        }
        let mount = Mount {
            logical_id: current.session_id.clone(),
            generation: current.generation,
            vault_ids: vec![],
            allowed_domains: None,
        };
        self.stop(&mount, identity, current, true).await
    }

    async fn prepare(
        &self,
        mount: &Mount,
        identity: &MountIdentity,
        operation_id: Uuid,
        plan: &NetworkPlan,
        specs: &[CredentialSpec],
    ) -> Result<VaultPermit> {
        let env = &identity.logical_env_id;
        let current = self
            .environment(env)
            .await?
            .ok_or(VaultBridgeError::Unavailable)?;
        current.check_owner(mount, identity)?;
        if current.reservation_state != ReservationState::Live {
            return Err(VaultBridgeError::Unavailable);
        }
        let handshake = self.handshake().await?;
        if handshake.boot_id != current.boot_id || handshake.fence_epoch != current.fence_epoch {
            return Err(VaultBridgeError::Unavailable);
        }
        let compiled = CompiledPlan::pinned(plan, specs)?;
        let mut request = owner_payload(mount, identity, &current);
        request["plan"] = json!(&compiled);
        let is_current = |state: &Environment| {
            state.check_owner(mount, identity).is_ok()
                && state.generation == mount.generation
                && state.boot_id == current.boot_id
                && state.fence_epoch == current.fence_epoch
                && state.reservation_state == ReservationState::Live
                && state.run_id.is_none()
                && matches!(
                    state.state,
                    State::Reserved
                        | State::Prepared
                        | State::Closed
                        | State::Failed
                        | State::Expired
                )
        };
        let reconciled: Result<Environment> = self.post(env, "reconcile", request.clone()).await;
        match reconciled {
            Ok(ref state) if is_current(state) => {}
            Ok(_) | Err(VaultBridgeError::OutcomeUnknown) => {
                if !self
                    .reservation_at(env, current.operation_id)
                    .await?
                    .as_ref()
                    .is_some_and(is_current)
                {
                    return Err(VaultBridgeError::OutcomeUnknown);
                }
            }
            Err(error) => return Err(error),
        }
        // 状态只能证明当前 owner 与代；Bun prepare 还要复核 reconcile 绑定的同一计划。
        request["operationId"] = json!(operation_id);
        let prepared = match self.post::<Prepared>(env, "prepare", request).await {
            Ok(reply) => Some(reply),
            Err(VaultBridgeError::OutcomeUnknown) => None,
            Err(error) => return Err(error),
        }
        .and_then(|reply| {
            let expiry = UNIX_EPOCH.checked_add(Duration::from_millis(reply.expires_at))?;
            let ttl = expiry.duration_since(SystemTime::now()).ok()?;
            (reply.vault_runtime == VERSION
                && reply.operation_id == operation_id
                && reply.boot_id == current.boot_id
                && reply.fence_epoch == current.fence_epoch
                && reply.logical_env_id == *env
                && reply.sandbox_id == identity.sandbox_id
                && reply.root_id == identity.root_session_id
                && reply.session_id == mount.logical_id
                && reply.generation == mount.generation
                && reply.plan == compiled
                && matches!(
                    reply.expires_at.checked_sub(reply.issued_at),
                    Some(1..=30_000)
                )
                && !ttl.is_zero()
                && ttl <= Duration::from_secs(30))
            .then_some((reply, expiry))
        });
        let Some((prepared, expiry)) = prepared else {
            // 状态响应永远不携许可；不再尝试获取或使用该 operation 的许可。
            let _ = self
                .get::<Operation>(self.operation_request(env, operation_id)?)
                .await;
            return Err(VaultBridgeError::OutcomeUnknown);
        };
        Ok(VaultPermit {
            mount: mount.clone(),
            identity: identity.clone(),
            operation_id,
            boot_id: current.boot_id,
            fence_epoch: current.fence_epoch,
            wire_permit: Some(Arc::new(WirePermit {
                header: prepared.permit_id.0,
                submitted: AtomicBool::new(false),
                expires_at: expiry,
            })),
        })
    }

    async fn start(&self, permit: &VaultPermit, payload: VaultStart<'_>) -> Result<VaultRun> {
        let wire = permit
            .wire_permit
            .as_ref()
            .ok_or(VaultBridgeError::Unavailable)?;
        if wire.submitted.load(Ordering::Acquire) {
            return self
                .status(permit)
                .await?
                .ok_or(VaultBridgeError::OutcomeUnknown);
        }
        let handshake = self.handshake().await?;
        if handshake.boot_id != permit.boot_id
            || handshake.fence_epoch != permit.fence_epoch
            || wire.expires_at <= SystemTime::now()
        {
            return Err(VaultBridgeError::Unavailable);
        }
        let frame = frame::encode(payload)?;
        let request = self
            .request(Method::POST, &permit.identity.logical_env_id, "start")?
            .timeout(START_TIMEOUT)
            .header(CONTENT_TYPE, "application/octet-stream")
            .header("x-peri-vault-permit", wire.header.clone())
            .header("x-peri-vault-operation", permit.operation_id.to_string())
            .header(
                "x-peri-vault-generation",
                permit.mount.generation.to_string(),
            )
            .header(reqwest::header::CONTENT_LENGTH, frame.len())
            .body(frame);
        if wire.submitted.swap(true, Ordering::AcqRel) {
            return self
                .status(permit)
                .await?
                .ok_or(VaultBridgeError::OutcomeUnknown);
        }
        let response = self.send(request).await;
        let mut failure = VaultBridgeError::OutcomeUnknown;
        if let Ok(response) = response {
            if response.status() == StatusCode::OK {
                if let Ok(reply) = decode(response).await {
                    if let Ok(Some(run)) = checked_run(permit, reply) {
                        return Ok(run);
                    }
                }
            } else if response.status() == StatusCode::BAD_GATEWAY {
                failure = VaultBridgeError::StartFailed;
            } else if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                failure = control_failure(response).await;
                if failure != VaultBridgeError::OutcomeUnknown {
                    return Err(failure);
                }
            }
        }
        self.status(permit).await?.ok_or(failure)
    }

    async fn status(&self, permit: &VaultPermit) -> Result<Option<VaultRun>> {
        let env = &permit.identity.logical_env_id;
        let Some(reply) = self
            .get::<Operation>(self.operation_request(env, permit.operation_id)?)
            .await?
        else {
            return Ok(None);
        };
        let Some(run) = checked_run(permit, reply)? else {
            return Ok(None);
        };
        let current = self
            .environment(env)
            .await?
            .ok_or(VaultBridgeError::Unavailable)?;
        current.check_owner(&permit.mount, &permit.identity)?;
        Ok((current.boot_id == permit.boot_id
            && current.generation == permit.mount.generation
            && current.state == State::Ready
            && current.reservation_state == ReservationState::Live
            && current.run_id.as_deref() == Some(&run.run_id)
            && current.operation.is_some_and(|op| {
                op.operation_id == permit.operation_id && op.state == State::Ready
            }))
        .then_some(run))
    }

    async fn fence(&self, mount: &Mount, identity: &MountIdentity) -> Result<()> {
        let current = self
            .environment(&identity.logical_env_id)
            .await?
            .ok_or(VaultBridgeError::Unavailable)?;
        self.stop(mount, identity, current, false).await
    }

    async fn close(&self, mount: &Mount, identity: &MountIdentity) -> Result<()> {
        let current = self
            .environment(&identity.logical_env_id)
            .await?
            .ok_or(VaultBridgeError::Unavailable)?;
        self.stop(mount, identity, current, true).await
    }

    async fn drain(&self, mount: &Mount, identity: &MountIdentity) -> Result<()> {
        let boot = self.handshake().await?;
        let current = self
            .environment(&identity.logical_env_id)
            .await?
            .ok_or(VaultBridgeError::StopUnconfirmed)?;
        if current.boot_id != boot.boot_id || current.reservation_state != ReservationState::Live {
            return Err(VaultBridgeError::StopUnconfirmed);
        }
        let operation = current.operation_id;
        let epoch = current.fence_epoch;
        let generation = current.generation;
        self.stop(mount, identity, current, false).await?;
        let drained = self
            .reservation_at(&identity.logical_env_id, operation)
            .await?
            .ok_or(VaultBridgeError::StopUnconfirmed)?;
        drained.check_owner(mount, identity)?;
        if drained.boot_id != boot.boot_id
            || drained.operation_id != operation
            || drained.generation != generation
            || drained.quiescent != Some(true)
            || drained.reservation_state != ReservationState::Live
            || drained.run_id.is_some()
            || drained.state != State::Closed
            || !drained
                .last_fenced_epoch
                .is_some_and(|fenced| epoch < fenced && fenced <= drained.fence_epoch)
        {
            return Err(VaultBridgeError::StopUnconfirmed);
        }
        Ok(())
    }

    async fn hold(&self, run: &VaultRun, input_id: &str) -> Result<()> {
        self.hold_request("hold", run, input_id).await
    }
    async fn renew(&self, run: &VaultRun, input_id: &str) -> Result<()> {
        self.hold_request("renew", run, input_id).await
    }
    async fn release(&self, run: &VaultRun, input_id: &str) -> Result<()> {
        self.hold_request("release", run, input_id).await
    }

    async fn open_host(
        &self,
        run: &VaultRun,
        config: ChildConfig,
        log: Arc<ItemLog>,
        entry: VaultHostEntry,
        handoff: &VaultHostHandoff,
    ) -> Result<AcpChild> {
        if config.root_session_id != run.permit.identity.root_session_id {
            return Err(VaultBridgeError::Unavailable);
        }
        self.check_socket().await?;
        AcpChild::open_vault(
            config,
            log,
            entry,
            run,
            self.socket.clone(),
            self.bearer.as_bytes(),
            handoff,
        )
        .await
        .map_err(|_| VaultBridgeError::StartFailed)
    }
}

impl BunVaultClient {
    fn operation_request(&self, env: &str, operation_id: Uuid) -> Result<reqwest::RequestBuilder> {
        let request = self.request(Method::GET, env, "status")?;
        let url = Url::parse(&format!(
            "{CONTROL_ORIGIN}{CONTROL_PATH}/{env}/status?operation={operation_id}"
        ))
        .map_err(|_| VaultBridgeError::Unavailable)?;
        let (client, request) = request.build_split();
        let mut request = request.map_err(|_| VaultBridgeError::Unavailable)?;
        *request.url_mut() = url;
        Ok(reqwest::RequestBuilder::from_parts(client, request))
    }
}

#[cfg(test)]
#[path = "vault_test.rs"]
mod tests;
