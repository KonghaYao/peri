//! Official `agents/environments` surface (`design §4.6`).
//!
//! A standalone environment is the same durable fact as a session-attached
//! hosted environment: one `swarm_bindings` row keyed by `logical_env_id`.
//! Create reserves through the Bun bridge (`lazy: true`), which allocates the
//! sandbox identity, the per-sandbox workspace partition and the MCP proxy path
//! without starting SRT. The row is written with the empty `logical_id`
//! sentinel because no session owns it yet; the first session that attaches
//! replaces the sentinel atomically.
//!
//! Retrieve and list observe each known environment through the bridge. That is
//! a bounded N+1 read (`limit <= 100`): the binding row is only identity, while
//! `reserved`/`ready`/`stopped`/`failed` are live facts that must not be
//! invented. If the bridge is unreachable the whole list fails with `503`,
//! never with a fabricated state.

use serde_json::json;
use uuid::Uuid;

use crate::domain::{
    EnvironmentError, EnvironmentFilePage, EnvironmentFileRequest, EnvironmentFilesWindow,
    EnvironmentPage, EnvironmentStatus, EnvironmentsWindow, ErrorCode, ErrorKind,
    OfficialEnvironment, OfficialEnvironmentFile, SandboxState, SessionView, SwarmError,
};
use crate::sandbox::{
    BunSandboxClient, SandboxBridgeState, SandboxClientError, SandboxFileEntry, SandboxObservation,
};
use crate::store::{store_failure, SwarmBindingRow, SwarmStore, MAX_BINDING_PAGE};

/// 预置并发布一个独立环境；空模板也必须通过同一回执与持久化路径。
pub(crate) async fn create_from_template(
    store: &dyn SwarmStore,
    client: Option<&BunSandboxClient>,
    objects: Option<&dyn crate::objects::TemplateObjectStore>,
    template_id: &str,
) -> Result<OfficialEnvironment, SwarmError> {
    let resolved =
        super::environment_application::resolve_template_application(store, objects, template_id)
            .await?;
    let client = require_client(client, "seed_environment")?;
    super::environment_application::publish(store, client, template_id, resolved).await
}

/// Reserve one standalone environment without starting the sandbox.
pub async fn create(
    store: &dyn SwarmStore,
    client: Option<&BunSandboxClient>,
) -> Result<OfficialEnvironment, crate::domain::SwarmError> {
    let client = require_client(client, "create_environment")?;
    let logical_env_id = format!("env_{}", Uuid::now_v7());
    let reservation = client
        .reserve(&logical_env_id)
        .await
        .map_err(|error| bridge_unavailable("create_environment", error))?;
    let sandbox_root = reservation
        .binding
        .workspace_path
        .parent()
        .map_or_else(String::new, |path| path.to_string_lossy().into_owned());
    // `run_id` 先投影状态再移入持久行：创建路径恒为 `None` → `pending`。
    let status = official_status(reservation.state, reservation.run_id.as_deref());
    let binding = SwarmBindingRow {
        logical_env_id: logical_env_id.clone(),
        // Documented sentinel: a standalone environment has no owning session.
        logical_id: String::new(),
        sandbox_id: reservation.binding.sandbox_id,
        workspace_path: reservation
            .binding
            .workspace_path
            .to_string_lossy()
            .into_owned(),
        sandbox_root,
        settings_profile: None,
        token_file: None,
        last_run_id: reservation.run_id,
        last_used_at: reservation
            .last_used_at
            .unwrap_or_else(peri_time::now_utc_rfc3339),
    };
    if let Err(error) = store.swarm_put_binding(binding).await {
        // The error can arrive after the upsert committed (statement timeout,
        // lost acknowledgement). Reconcile before touching the bridge: a
        // committed binding must keep its reservation, and only a confirmed
        // missing row allows releasing it.
        match store.swarm_get_binding(&logical_env_id).await {
            Ok(Some(_)) => {
                tracing::warn!(
                    logical_env_id = %logical_env_id,
                    error = %error,
                    "binding write reported an error but the row is durable"
                );
                return Ok(OfficialEnvironment::new(
                    &logical_env_id,
                    EnvironmentStatus::Pending,
                    None,
                ));
            }
            Ok(None) => {
                // The caller never receives `logical_env_id`, so nothing else
                // could release this reservation later. Nothing has started,
                // only the empty partition exists, hence `deleteData=true`.
                if let Err(cleanup) = client.delete(&logical_env_id, true).await {
                    tracing::warn!(
                        logical_env_id = %logical_env_id,
                        error = %cleanup,
                        "failed to release the bridge reservation after a binding write failure"
                    );
                }
            }
            Err(reconcile) => {
                tracing::warn!(
                    logical_env_id = %logical_env_id,
                    error = %error,
                    reconcile_error = %reconcile,
                    "binding write outcome is unknown; keeping the reservation"
                );
            }
        }
        return Err(store_failure("put_binding", error));
    }
    Ok(OfficialEnvironment::new(&logical_env_id, status, None))
}

/// Read one environment by its public id.
pub async fn get(
    store: &dyn SwarmStore,
    client: Option<&BunSandboxClient>,
    environment_id: &str,
) -> Result<OfficialEnvironment, crate::domain::SwarmError> {
    let known = store
        .swarm_get_binding(environment_id)
        .await
        .map_err(|error| store_failure("get_binding", error))?;
    let binding = known.ok_or_else(|| SwarmError::unknown_environment(environment_id))?;
    let client = require_client(client, "get_environment")?;
    observe_environment(store, client, &binding, "get_environment").await
}

/// One bounded page of environments, in binding-id order.
pub async fn list(
    store: &dyn SwarmStore,
    client: Option<&BunSandboxClient>,
    window: &EnvironmentsWindow,
) -> Result<EnvironmentPage, crate::domain::SwarmError> {
    let limit = window.limit.clamp(1, MAX_BINDING_PAGE);
    let rows = store
        .swarm_list_bindings(window.after.as_deref(), window.order, limit)
        .await
        .map_err(|error| store_failure("list_bindings", error))?;
    let has_more = rows.len() > limit as usize;
    let rows = &rows[..rows.len().min(limit as usize)];
    if rows.is_empty() {
        return Ok(EnvironmentPage::new(Vec::new(), false));
    }
    let client = require_client(client, "list_environments")?;
    let mut data = Vec::with_capacity(rows.len());
    for row in rows {
        data.push(observe_environment(store, client, row, "list_environments").await?);
    }
    Ok(EnvironmentPage::new(data, has_more))
}

async fn observe_environment(
    store: &dyn SwarmStore,
    client: &BunSandboxClient,
    binding: &SwarmBindingRow,
    operation: &str,
) -> Result<OfficialEnvironment, SwarmError> {
    use super::environment_application::{project, snapshot};
    let id = &binding.logical_env_id;
    let snapshot = snapshot(store, id).await?;
    let environment = match client.observe(id).await {
        Ok(observation) if snapshot.is_some() => {
            if observation.sandbox_id != binding.sandbox_id
                || observation.workspace_path.as_os_str()
                    != std::ffi::OsStr::new(&binding.workspace_path)
            {
                return Err(SwarmError::sandbox_bridge_unavailable(operation));
            }
            let status = official_status(observation.state, observation.run_id.as_deref());
            let error = (status == EnvironmentStatus::Failed).then(|| {
                EnvironmentError::new("sandbox_failed", "sandbox provider reported a failure")
            });
            OfficialEnvironment::new(id, status, error)
        }
        Ok(observation) => from_observation(id, &observation),
        Err(SandboxClientError::NotFound) => missing_environment(id),
        Err(error) if snapshot.is_none() => return Err(bridge_unavailable(operation, error)),
        Err(error) => {
            error.warn(operation, Some(id));
            return Err(SwarmError::sandbox_bridge_unavailable(operation));
        }
    };
    Ok(project(environment, snapshot))
}

/// 停止未被 hosted session 引用的环境。桥失败时保留 binding，供稍后重试。
pub async fn delete(
    store: &dyn SwarmStore,
    client: Option<&BunSandboxClient>,
    environment_id: &str,
) -> Result<(), SwarmError> {
    const OPERATION: &str = "delete_environment";
    let binding = store
        .swarm_get_binding(environment_id)
        .await
        .map_err(|error| store_failure("get_binding", error))?;
    if binding.is_none() {
        return Err(SwarmError::unknown_environment(environment_id));
    }
    if environment_in_use(store, environment_id).await?
        || crate::vaults::session::dedicated(environment_id)
    {
        return Err(SwarmError::environment_in_use(environment_id));
    }
    let client = require_client(client, OPERATION)?;
    match client.close(environment_id).await {
        Ok(()) | Err(SandboxClientError::NotFound) => {}
        Err(error) => {
            error.warn(OPERATION, Some(environment_id));
            return Err(SwarmError::sandbox_bridge_unavailable(OPERATION));
        }
    }
    if store
        .swarm_delete_binding_if_unreferenced(environment_id)
        .await
        .map_err(|error| store_failure("delete_binding_if_unreferenced", error))?
    {
        return Ok(());
    }
    // 桥调用期间可能有新引用，或另一个删除请求已经移除了 binding。
    if store
        .swarm_get_binding(environment_id)
        .await
        .map_err(|error| store_failure("get_binding", error))?
        .is_some()
    {
        Err(SwarmError::environment_in_use(environment_id))
    } else {
        Err(SwarmError::unknown_environment(environment_id))
    }
}

async fn environment_in_use(
    store: &dyn SwarmStore,
    environment_id: &str,
) -> Result<bool, SwarmError> {
    store
        .swarm_environment_in_use(environment_id)
        .await
        .map_err(|error| store_failure("environment_in_use", error))
}

/// 官方 `environments.files.create`（仅 `type:"inline"`）。
///
/// 先确认部署里有绑定（未知环境是 `404 unknown_environment`，不会先打桥），
/// 再让桥把字节写进 `<sandbox.workspacePath>` 并回显官方逻辑路径。
pub async fn create_file(
    store: &dyn SwarmStore,
    client: Option<&BunSandboxClient>,
    environment_id: &str,
    request: EnvironmentFileRequest,
) -> Result<OfficialEnvironmentFile, SwarmError> {
    const OPERATION: &str = "create_environment_file";
    require_binding(store, environment_id).await?;
    let client = require_client(client, OPERATION)?;
    let entry = client
        .write_file(environment_id, &request.path, &request.data)
        .await
        .map_err(|error| files_bridge_error(OPERATION, environment_id, "path", error))?;
    Ok(official_file(environment_id, entry))
}

/// 官方 `environments.files.list`：一次有界游标页。
pub async fn list_files(
    store: &dyn SwarmStore,
    client: Option<&BunSandboxClient>,
    environment_id: &str,
    window: &EnvironmentFilesWindow,
) -> Result<EnvironmentFilePage, SwarmError> {
    const OPERATION: &str = "list_environment_files";
    require_binding(store, environment_id).await?;
    let client = require_client(client, OPERATION)?;
    let page = client
        .list_files(environment_id, window)
        .await
        .map_err(|error| files_bridge_error(OPERATION, environment_id, "page", error))?;
    Ok(EnvironmentFilePage {
        data: page
            .data
            .into_iter()
            .map(|entry| official_file(environment_id, entry))
            .collect(),
        has_more: page.has_more,
        next: page.next,
    })
}

/// `environment_id` 必须是已知绑定；否则与 retrieve 同一个 `404`。
async fn require_binding(store: &dyn SwarmStore, environment_id: &str) -> Result<(), SwarmError> {
    let known = store
        .swarm_get_binding(environment_id)
        .await
        .map_err(|error| store_failure("get_binding", error))?;
    if known.is_none() {
        return Err(SwarmError::unknown_environment(environment_id));
    }
    Ok(())
}

fn official_file(environment_id: &str, entry: SandboxFileEntry) -> OfficialEnvironmentFile {
    // 桥只返回逻辑路径；`environment_id` 由 service 填，桥不知道也不会编造。
    OfficialEnvironmentFile::new(environment_id, entry.path, entry.size_bytes)
}

/// 文件面的桥错误映射。
///
/// - 不可达 → `503 sandbox_bridge_unavailable`
/// - 桥丢了沙箱 → `404 unknown_environment`（`reason:"sandbox_not_found"`）
/// - 路径/冲突（400 `invalid_file_path`、409 `file_conflict`，或 400 的窗口
///   错误）→ `400 invalid_request`
/// - 桥预算/大小超限（413）→ `413 request_too_large`：create（`default_field
///   = "path"`）报内联字节上限（`details.maxBytes`），list（`"page"`）报
///   扫描预算（`details.reason="scan_budget_exceeded"`，没有 `maxBytes`）
/// - 其它 → `503`，附上游 status/code，但不回传桥的 message
fn files_bridge_error(
    operation: &str,
    environment_id: &str,
    default_field: &str,
    error: SandboxClientError,
) -> SwarmError {
    if !matches!(error, SandboxClientError::NotFound) {
        error.warn(operation, Some(environment_id));
    }
    match error {
        SandboxClientError::Unavailable(_) => SwarmError::sandbox_bridge_unavailable(operation)
            .with_details(json!({ "operation": operation, "reason": "unreachable" })),
        SandboxClientError::NotFound => SwarmError::environment_files_missing(environment_id),
        SandboxClientError::Rejected {
            status: 400 | 409,
            code,
            message: _,
        } => {
            let field = if matches!(code.as_str(), "invalid_file_path" | "file_conflict") {
                "path"
            } else {
                default_field
            };
            SwarmError::new(
                ErrorKind::BadRequest,
                ErrorCode::InvalidRequest,
                "the sandbox bridge rejected the file request",
            )
            .with_details(json!({ "field": field, "reason": code }))
        }
        SandboxClientError::Rejected { status: 413, .. } => {
            // 两种 413 语义不同：create 是解码后的字节上限（4 MiB），list 是
            // 50,000 条目扫描预算。list 不能复用 maxBytes，否则会把扫描预算
            // 误报成“文件超过 4 MiB”。
            if default_field == "path" {
                SwarmError::environment_file_too_large(
                    "data",
                    crate::domain::MAX_ENVIRONMENT_FILE_BYTES,
                )
            } else {
                SwarmError::environment_list_too_large()
            }
        }
        SandboxClientError::Rejected {
            status,
            code,
            message: _,
        } => SwarmError::sandbox_bridge_unavailable(operation).with_details(json!({
            "operation": operation,
            "reason": "rejected",
            "upstreamStatus": status,
            "upstreamCode": code,
        })),
        SandboxClientError::Invalid(_) => SwarmError::sandbox_bridge_unavailable(operation)
            .with_details(json!({
                "operation": operation,
                "reason": "invalid_response",
            })),
    }
}

/// 仅用于会话 retrieve：保留 binding 身份，尽力补充桥的实时状态。
pub(crate) async fn with_live_sandbox(
    client: Option<&BunSandboxClient>,
    mut session: SessionView,
) -> SessionView {
    let (Some(client), Some(sandbox)) = (client, session.sandbox.as_mut()) else {
        return session;
    };
    if crate::vaults::session::dedicated(&sandbox.logical_env_id) {
        return session;
    }
    let (Some(sandbox_id), Some(workspace_path)) = (
        sandbox.sandbox_id.as_deref(),
        sandbox.workspace_path.as_deref(),
    ) else {
        return session;
    };
    match client
        .observe_detail(&sandbox.logical_env_id, sandbox_id, workspace_path)
        .await
    {
        Ok(observation) => {
            sandbox.run_id = observation.run_id;
            sandbox.state = match observation.state {
                SandboxBridgeState::Reserved => Some(SandboxState::Cold),
                SandboxBridgeState::Starting => Some(SandboxState::Starting),
                SandboxBridgeState::Ready => Some(SandboxState::Ready),
                SandboxBridgeState::Stopping | SandboxBridgeState::Stopped => {
                    Some(SandboxState::Stopped)
                }
                SandboxBridgeState::Failed => Some(SandboxState::Failed),
                SandboxBridgeState::Unknown => None,
            };
        }
        Err(SandboxClientError::NotFound) => sandbox.state = Some(SandboxState::Failed),
        Err(error) => error.warn("retrieve_session", Some(&sandbox.logical_env_id)),
    }
    session
}

fn require_client<'a>(
    client: Option<&'a BunSandboxClient>,
    operation: &str,
) -> Result<&'a BunSandboxClient, crate::domain::SwarmError> {
    client.ok_or_else(|| {
        crate::domain::SwarmError::sandbox_bridge_unavailable(operation).with_details(json!({
            "operation": operation,
            "reason": "unconfigured",
            "variable": "PERI_SWARM_BUN_BASE_URL",
        }))
    })
}

/// Map the bridge state to the one official status vocabulary this gateway
/// uses.
///
/// `run_id` is the only reliable "this environment has been started" signal,
/// because the bridge keeps `lastRunId` across idle reclaim and only resets the
/// reservation state to `reserved`. A reservation that never ran therefore has
/// no `run_id` and is `pending`; one that ran and is now idle is `suspended`.
/// A bridge that does not report `runId` falls back to `pending` (fail safe:
/// never claim a reclaim that was not observed).
fn official_status(state: SandboxBridgeState, run_id: Option<&str>) -> EnvironmentStatus {
    match state {
        SandboxBridgeState::Reserved if run_id.is_none() => EnvironmentStatus::Pending,
        SandboxBridgeState::Reserved => EnvironmentStatus::Suspended,
        SandboxBridgeState::Starting => EnvironmentStatus::Pending,
        SandboxBridgeState::Ready => EnvironmentStatus::Ready,
        SandboxBridgeState::Stopping | SandboxBridgeState::Stopped => EnvironmentStatus::Suspended,
        SandboxBridgeState::Failed => EnvironmentStatus::Failed,
        // The bridge added a state this build does not know. `pending` states
        // exactly what is true: the environment exists but readiness is not
        // confirmed.
        SandboxBridgeState::Unknown => EnvironmentStatus::Pending,
    }
}

fn from_observation(environment_id: &str, observation: &SandboxObservation) -> OfficialEnvironment {
    let status = official_status(observation.state, observation.run_id.as_deref());
    let error = (status == EnvironmentStatus::Failed).then(|| {
        observation.last_error.as_ref().map_or_else(
            || {
                EnvironmentError::new(
                    "sandbox_failed",
                    "sandbox provider reported a failure without an error record",
                )
            },
            |failure| {
                // Provider text can embed sandbox paths and OS error detail.
                // The public projection keeps the bridge code but uses a fixed
                // message; the raw text stays in the operator log only.
                tracing::warn!(
                    environment_id,
                    code = %failure.code,
                    provider_message = %failure.message,
                    "sandbox provider reported a failure"
                );
                EnvironmentError::new(&failure.code, "sandbox provider reported a failure")
            },
        )
    });
    OfficialEnvironment::new(environment_id, status, error)
}

/// A binding exists but the bridge no longer knows the environment. The
/// official item is `failed`; the next session create cannot attach it silently.
fn missing_environment(environment_id: &str) -> OfficialEnvironment {
    OfficialEnvironment::new(
        environment_id,
        EnvironmentStatus::Failed,
        Some(EnvironmentError::new(
            "sandbox_not_found",
            "sandbox is not running",
        )),
    )
}

fn bridge_unavailable(operation: &str, error: SandboxClientError) -> crate::domain::SwarmError {
    error.warn(operation, None);
    let mut details = json!({ "operation": operation });
    match error {
        SandboxClientError::Unavailable(_) => details["reason"] = json!("unreachable"),
        SandboxClientError::NotFound => details["reason"] = json!("not_found"),
        SandboxClientError::Rejected {
            status,
            code,
            message: _,
        } => {
            details["reason"] = json!("rejected");
            details["upstreamStatus"] = json!(status);
            details["upstreamCode"] = json!(code);
        }
        SandboxClientError::Invalid(_) => details["reason"] = json!("invalid_response"),
    }
    crate::domain::SwarmError::sandbox_bridge_unavailable(operation).with_details(details)
}

#[cfg(test)]
#[path = "environments_cleanup_test.rs"]
mod cleanup_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_states_project_to_the_official_statuses() {
        // 预留但从未启动 → 未启动；预留且启动过（空闲回收）→ 已回收。
        assert_eq!(
            official_status(SandboxBridgeState::Reserved, None),
            EnvironmentStatus::Pending
        );
        assert_eq!(
            official_status(SandboxBridgeState::Reserved, Some("run_1")),
            EnvironmentStatus::Suspended
        );
        assert_eq!(
            official_status(SandboxBridgeState::Starting, None),
            EnvironmentStatus::Pending
        );
        assert_eq!(
            official_status(SandboxBridgeState::Starting, Some("run_1")),
            EnvironmentStatus::Pending
        );
        assert_eq!(
            official_status(SandboxBridgeState::Ready, Some("run_1")),
            EnvironmentStatus::Ready
        );
        assert_eq!(
            official_status(SandboxBridgeState::Stopping, Some("run_1")),
            EnvironmentStatus::Suspended
        );
        assert_eq!(
            official_status(SandboxBridgeState::Stopped, Some("run_1")),
            EnvironmentStatus::Suspended
        );
        assert_eq!(
            official_status(SandboxBridgeState::Failed, Some("run_1")),
            EnvironmentStatus::Failed
        );
        assert_eq!(
            official_status(SandboxBridgeState::Unknown, None),
            EnvironmentStatus::Pending
        );
    }

    #[test]
    fn a_reserved_observation_with_a_run_id_is_a_reclaimed_environment() {
        let observation = SandboxObservation {
            logical_env_id: "env_test".to_owned(),
            sandbox_id: "sbx_00000000000000000000000000000000".to_owned(),
            state: SandboxBridgeState::Reserved,
            run_id: Some("run_018f".to_owned()),
            workspace_path: std::path::PathBuf::from("/tmp/sandbox/workspace"),
            last_error: None,
        };
        let environment = from_observation("env_test", &observation);
        assert_eq!(environment.status, EnvironmentStatus::Suspended);
        assert!(
            environment.error.is_none(),
            "回收不是失败，不能伪造 error: {environment:?}"
        );
    }

    #[test]
    fn bridge_413_distinguishes_the_inline_limit_from_the_list_scan_budget() {
        use serde_json::json;

        let rejected = || SandboxClientError::Rejected {
            status: 413,
            code: "file_too_large".to_owned(),
            message: "list visits more than 50000 entries".to_owned(),
        };

        let create =
            files_bridge_error("environments.files.create", "env_test", "path", rejected());
        assert_eq!(create.kind(), crate::domain::ErrorKind::PayloadTooLarge);
        assert_eq!(create.code(), crate::domain::ErrorCode::RequestTooLarge);
        assert_eq!(create.details()["field"], json!("data"));
        assert_eq!(
            create.details()["maxBytes"],
            json!(crate::domain::MAX_ENVIRONMENT_FILE_BYTES)
        );

        let list = files_bridge_error("environments.files.list", "env_test", "page", rejected());
        assert_eq!(list.kind(), crate::domain::ErrorKind::PayloadTooLarge);
        assert_eq!(list.code(), crate::domain::ErrorCode::RequestTooLarge);
        assert_eq!(list.details()["field"], json!("page"));
        assert_eq!(list.details()["reason"], json!("scan_budget_exceeded"));
        assert!(
            list.details().get("maxBytes").is_none(),
            "list 413 不能复用文件大小详情: {list:?}"
        );
    }

    #[test]
    fn a_failed_observation_without_a_record_gets_a_stable_code() {
        let observation = SandboxObservation {
            logical_env_id: "env_test".to_owned(),
            sandbox_id: "sbx_00000000000000000000000000000000".to_owned(),
            state: SandboxBridgeState::Failed,
            run_id: None,
            workspace_path: std::path::PathBuf::from("/tmp/sandbox/workspace"),
            last_error: None,
        };
        let environment = from_observation("env_test", &observation);
        assert_eq!(environment.status, EnvironmentStatus::Failed);
        assert_eq!(
            environment.error.as_ref().map(|error| error.code.as_str()),
            Some("sandbox_failed")
        );
        assert!(environment.files.is_empty());
    }
}
