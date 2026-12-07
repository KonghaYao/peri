//! Stable ordinary sandbox API. Lifecycle ownership stays in Manager.

pub mod cluster;
pub mod compose_inventory;
mod registry;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::to_bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine;
use peri_sandbox_protocol::WORKSPACE_HEADER;
use serde::{Deserialize, Serialize};

use crate::auth::ExpectedToken;
use crate::bindings::{is_sandbox_id, BindingsStore};
use crate::errors::{ErrorCode, SwarmError};
use crate::files::{v1 as files, FileBridge};
use crate::lifecycle::worker::WorkerLauncher;
use crate::lifecycle::{Manager, ManagerConfig, SandboxState};
use crate::mcp::proxy::McpProxy;
use registry::{Registration, Registry};

#[derive(Debug, thiserror::Error)]
#[error("{code}: {detail}")]
pub struct Problem {
    status: StatusCode,
    code: &'static str,
    detail: String,
}

impl Problem {
    fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: detail.into(),
        }
    }

    pub(crate) fn internal(error: impl std::fmt::Display) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal-error",
            error.to_string(),
        )
    }

    pub(crate) fn invalid(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid-request", detail)
    }

    fn conflict(code: &'static str, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, detail)
    }

    fn busy() -> Self {
        Self::conflict("sandbox-busy", "sandbox operation in progress")
    }
    fn retired() -> Self {
        Self::conflict("sandbox-id-retired", "sandbox ID is permanently retired")
    }
    fn binding(detail: impl Into<String>) -> Self {
        Self::conflict("sandbox-binding-conflict", detail)
    }
    fn missing() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "sandbox-not-found",
            "sandbox does not exist",
        )
    }

    fn unknown(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "outcome-unknown", detail)
    }

    pub(crate) fn not_ready() -> Self {
        Self::conflict("sandbox-not-ready", "sandbox is not ready")
    }

    pub(crate) fn file_too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file-too-large",
            "file exceeds deployment byte limit",
        )
    }

    /// Sticky fail-close only retires on executor unavailability, not local faults.
    fn is_node_unavailable(&self) -> bool {
        self.code == "node-unavailable"
    }
}

impl From<SwarmError> for Problem {
    fn from(error: SwarmError) -> Self {
        let detail = error.message().to_owned();
        match error.code() {
            ErrorCode::InvalidConfig
            | ErrorCode::InvalidOptions
            | ErrorCode::InvalidFilePath
            | ErrorCode::InvalidRequest => Self::invalid(detail),
            ErrorCode::FileConflict | ErrorCode::Conflict => Self::binding(detail),
            ErrorCode::FileTooLarge => Self::file_too_large(),
            ErrorCode::NotFound => Self::new(StatusCode::NOT_FOUND, "file-not-found", detail),
            ErrorCode::SandboxNotFound => Self::missing(),
            ErrorCode::StopIncomplete | ErrorCode::WriteOutcomeUnknown => Self::unknown(detail),
            ErrorCode::StartFailed | ErrorCode::BackendExited => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "sandbox-start-failed",
                detail,
            ),
            ErrorCode::WriteQueueFull => {
                Self::new(StatusCode::SERVICE_UNAVAILABLE, "sandbox-busy", detail)
            }
            _ => Self::internal(error),
        }
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        (
            self.status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            Json(serde_json::json!({
                "type": format!("urn:peri:sandbox:problem:{}", self.code),
                "title": self.status.canonical_reason().unwrap_or("Error"),
                "status": self.status.as_u16(),
                "detail": self.detail,
            })),
        )
            .into_response()
    }
}

/// Lock a registry root across platforms.
///
/// Windows cannot open a directory as a file, so the exclusive owner lock lives in
/// a dedicated file inside the root; Unix uses the same file for one code path.
pub(crate) fn lock_root(root: &std::path::Path) -> Result<std::fs::File, Problem> {
    let owner = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("sandbox.lock"))
        .map_err(Problem::internal)?;
    owner.try_lock().map_err(Problem::internal)?;
    if root
        .join(".local-locks")
        .try_exists()
        .map_err(Problem::internal)?
    {
        return Err(Problem::invalid(
            "choose a hosted registry root separate from local instances",
        ));
    }
    Ok(owner)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Create,
    Start,
    Stop,
    Delete,
}

type Operations = Arc<Mutex<HashMap<String, (Action, usize)>>>;

struct Operation {
    operations: Operations,
    id: String,
}

impl Operation {
    fn enter(
        operations: &Operations,
        id: &str,
        action: Action,
        join_start: bool,
    ) -> Result<Self, Action> {
        use std::collections::hash_map::Entry;
        match operations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(id.to_owned())
        {
            Entry::Occupied(mut entry) => {
                let (current, count) = entry.get_mut();
                if !join_start || *current != Action::Start || action != Action::Start {
                    return Err(*current);
                }
                *count += 1;
            }
            Entry::Vacant(entry) => {
                entry.insert((action, 1));
            }
        }
        Ok(Self {
            operations: operations.clone(),
            id: id.to_owned(),
        })
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        let mut operations = self.operations.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, count)) = operations.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                operations.remove(&self.id);
            }
        }
    }
}

#[derive(Clone)]
struct Api {
    registry: Arc<Registry>,
    bindings: Arc<BindingsStore>,
    manager: Arc<Manager>,
    mcp: McpProxy,
    files: Arc<FileBridge>,
    operations: Operations,
    token: ExpectedToken,
    node: Option<cluster::NodeIdentity>,
    node_gate: Arc<tokio::sync::Mutex<()>>,
    base_url: String,
}

impl Api {
    fn workspace_header(&self, id: &str) -> Result<HeaderValue, Problem> {
        let path = crate::bindings::workspace_path(&self.registry.root, id)?;
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(path);
        HeaderValue::from_str(&encoded).map_err(Problem::internal)
    }

    fn enter(&self, id: &str, action: Action) -> Result<Operation, Action> {
        Operation::enter(&self.operations, id, action, false)
    }

    async fn registration(&self, id: &str, mutating: bool) -> Result<Registration, Problem> {
        if !is_sandbox_id(id) {
            return Err(Problem::invalid("invalid sandbox_id"));
        }
        let row = self.registry.get(id).await?.ok_or_else(Problem::missing)?;
        match row.phase.as_str() {
            "retired" => {
                return Err(if mutating {
                    Problem::retired()
                } else {
                    Problem::missing()
                });
            }
            "creating" => return Err(Problem::unknown("sandbox reservation has not settled")),
            "deleting" => return Err(Problem::busy()),
            _ => {}
        }
        self.registry.check_workspace(id, &row).await?;
        Ok(row)
    }

    async fn view(&self, id: String, row: Registration) -> Result<View, Problem> {
        let description = self
            .manager
            .describe(&id)
            .await
            .ok_or_else(|| Problem::binding("sandbox binding is missing"))?;
        let action = self
            .operations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&id)
            .map(|(action, _)| *action);
        let live = self.manager.is_running(&id).await;
        let owned = self.bindings.runtime_owned(&id).await?;
        let state = match (action, description.state, live) {
            (Some(Action::Stop), _, true) => "stopping",
            (Some(Action::Start), SandboxState::Reserved | SandboxState::Stopped, _) => "starting",
            (_, SandboxState::Ready, _) if self.manager.mcp_backend(&id).is_some() => "ready",
            (_, SandboxState::Starting, _) => "starting",
            (_, SandboxState::Failed, _) if !owned => "failed",
            _ if owned => return Err(Problem::unknown("runtime scope has no confirmed exit")),
            _ => "stopped",
        };
        let mcp_url =
            (state == "ready").then(|| format!("{}/v1/sandboxes/{id}/mcp", self.base_url));
        Ok(View {
            sandbox_id: id,
            profile: row.profile,
            source: row.source,
            state,
            has_started: description.run_id.is_some(),
            mcp_url,
        })
    }
}

#[derive(Serialize)]
struct View {
    sandbox_id: String,
    profile: String,
    source: Option<String>,
    state: &'static str,
    has_started: bool,
    mcp_url: Option<String>,
}

/// Bind the standard sandbox API to an independently owned local registry.
pub async fn app(
    root: PathBuf,
    idle_ms: u64,
    launcher: Arc<dyn WorkerLauncher>,
    disabled_srt: bool,
    token: Option<ExpectedToken>,
    base_url: String,
) -> Result<(Router, Manager), Problem> {
    let token = token.ok_or_else(|| Problem::invalid("v1 requires PERI_SWARM_BUN_TOKEN"))?;
    let base_url = public_origin(&base_url)?;
    let registry = Arc::new(Registry::open(root.clone(), disabled_srt).await?);
    let node = match std::env::var("PERI_SANDBOX_NODE_ID") {
        Ok(name) if cluster::valid_name(&name) => Some(registry.node_identity(name).await?),
        Ok(_) => return Err(Problem::invalid("executor requires a valid node ID")),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(Problem::invalid(error.to_string())),
    };
    let bindings = registry.bindings().await?;
    let manager = Manager::new(ManagerConfig {
        root,
        bindings: bindings.clone(),
        idle_ms,
        launcher,
    })?;
    let api = Api {
        registry,
        bindings,
        manager: Arc::new(manager.clone()),
        token,
        node,
        node_gate: Arc::new(tokio::sync::Mutex::new(())),
        mcp: McpProxy::new(Arc::new(manager.clone())),
        files: Arc::new(FileBridge::default()),
        operations: Operations::default(),
        base_url,
    };
    let router = Router::new()
        .route(
            "/v1/sandboxes/{id}",
            put(create).get(describe).delete(delete),
        )
        .route("/v1/sandboxes/{id}/start", post(start))
        .route("/v1/sandboxes/{id}/stop", post(stop))
        .route("/v1/sandboxes/{id}/files", get(list))
        .route("/v1/sandboxes/{id}/file", get(download).put(upload))
        .route("/v1/sandboxes/{id}/mcp", post(mcp))
        .route("/internal/v1/node", get(node_identity))
        .route_layer(middleware::from_fn_with_state(api.clone(), authorize))
        .route(
            "/healthz",
            get(|| async { Json(serde_json::json!({"status":"ok"})) }),
        )
        .with_state(api);
    Ok((router, manager))
}

fn public_origin(value: &str) -> Result<String, Problem> {
    let url = reqwest::Url::parse(value).map_err(|error| Problem::invalid(error.to_string()))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Problem::invalid(
            "sandbox public base URL must be an HTTP origin",
        ));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Offline adoption of the legacy manager's existing bindings.
pub async fn import_bindings(root: PathBuf, disabled_srt: bool) -> Result<usize, Problem> {
    Registry::open(root, disabled_srt).await?.import().await
}

async fn authorize(State(api): State<Api>, request: Request, next: Next) -> Response {
    let header = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if !api.token.matches(header) {
        return Problem::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Bearer authentication required",
        )
        .into_response();
    }
    if let Some(node) = api.node.clone() {
        return cluster::admit_executor(api, node, request, next)
            .await
            .unwrap_or_else(IntoResponse::into_response);
    }
    next.run(request).await
}

async fn node_identity(State(api): State<Api>) -> Result<Json<cluster::NodeIdentity>, Problem> {
    api.node.map(Json).ok_or_else(Problem::missing)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Create {
    profile: String,
    source: Option<String>,
}

async fn create(
    State(api): State<Api>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Problem> {
    if !is_sandbox_id(&id) {
        return Err(Problem::invalid("invalid sandbox_id"));
    }
    let data = to_bytes(request.into_body(), 16 * 1024)
        .await
        .map_err(|_| Problem::invalid("invalid create request body"))?;
    let input: Create =
        serde_json::from_slice(&data).map_err(|_| Problem::invalid("invalid create request"))?;
    if input.profile != "default" {
        return Err(Problem::invalid("unknown sandbox profile"));
    }
    // A same-ID concurrent PUT waits for the first registration to settle.
    let operation = loop {
        match api.enter(&id, Action::Create) {
            Ok(operation) => break operation,
            Err(Action::Create) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            Err(_) => return Err(Problem::busy()),
        }
    };
    tokio::spawn(async move {
        let _operation = operation;
        let created = api
            .registry
            .create(&id, &input.profile, input.source.as_deref(), &api.bindings)
            .await?;
        let row = api.registration(&id, false).await?;
        let status = if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        let workspace = api.workspace_header(&id)?;
        Ok((
            status,
            [(WORKSPACE_HEADER, workspace)],
            Json(api.view(id, row).await?),
        )
            .into_response())
    })
    .await
    .map_err(Problem::internal)?
}

async fn describe(State(api): State<Api>, Path(id): Path<String>) -> Result<Response, Problem> {
    let row = api.registration(&id, false).await?;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(WORKSPACE_HEADER, api.workspace_header(&id)?);
    let view = api.view(id.clone(), row).await?;
    if api.node.is_some() {
        match view.state {
            "ready" => {
                if let Some(run) = api
                    .manager
                    .describe(&id)
                    .await
                    .and_then(|value| value.run_id)
                {
                    headers.insert(
                        cluster::WORKER_HEADER,
                        HeaderValue::from_str(&run).map_err(Problem::internal)?,
                    );
                }
            }
            "stopped" | "starting" | "failed" => {
                headers.insert(
                    cluster::WORKER_HEADER,
                    HeaderValue::from_static(cluster::COLD_WORKER),
                );
            }
            _ => {}
        }
    }
    Ok((headers, Json(view)).into_response())
}

fn pending(id: &str) -> Result<Response, Problem> {
    let location =
        HeaderValue::from_str(&format!("/v1/sandboxes/{id}")).map_err(Problem::internal)?;
    Ok((StatusCode::ACCEPTED, [(header::LOCATION, location)]).into_response())
}

async fn start(
    State(api): State<Api>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Problem> {
    empty(request).await?;
    control(api, id, Action::Start).await
}

async fn stop(
    State(api): State<Api>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Problem> {
    empty(request).await?;
    control(api, id, Action::Stop).await
}

async fn empty(request: Request) -> Result<(), Problem> {
    if to_bytes(request.into_body(), 0).await.is_err() {
        return Err(Problem::invalid("expected an empty request body"));
    }
    Ok(())
}

async fn control(api: Api, id: String, action: Action) -> Result<Response, Problem> {
    let row = api.registration(&id, true).await?;
    let operation = match api.enter(&id, action) {
        Ok(operation) => operation,
        Err(current) if current == action => return pending(&id),
        Err(_) => return Err(Problem::busy()),
    };
    tokio::spawn(async move {
        let _operation = operation;
        let _current = api.registration(&id, true).await?;
        if action == Action::Start {
            api.manager.ensure(&id).await?;
            let workspace = api.workspace_header(&id)?;
            Ok((
                [(WORKSPACE_HEADER, workspace)],
                Json(api.view(id, row).await?),
            )
                .into_response())
        } else {
            api.manager.close(&id, false).await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
    })
    .await
    .map_err(Problem::internal)?
}

async fn delete(State(api): State<Api>, Path(id): Path<String>) -> Result<StatusCode, Problem> {
    if !is_sandbox_id(&id) {
        return Err(Problem::invalid("invalid sandbox_id"));
    }
    let operation = api
        .enter(&id, Action::Delete)
        .map_err(|_| Problem::busy())?;
    tokio::spawn(async move {
        let _operation = operation;
        let row = api.registry.get(&id).await?.ok_or_else(Problem::missing)?;
        if row.phase == "retired" {
            return Ok(StatusCode::NO_CONTENT);
        }
        api.registry.check_mode(&row)?;
        if api.manager.is_running(&id).await || row.phase == "creating" {
            return Err(Problem::busy());
        }
        if api.bindings.runtime_owned(&id).await? {
            return Err(Problem::unknown("runtime scope has no confirmed exit"));
        }
        if row.phase == "active" {
            api.registry.check_workspace(&id, &row).await?;
            api.registry.deleting(&id).await?;
        } else if tokio::fs::symlink_metadata(api.registry.root.join(&id))
            .await
            .is_ok()
        {
            api.registry.check_workspace(&id, &row).await?;
        }
        api.manager.close(&id, true).await?;
        api.registry.retire(&id).await?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(Problem::internal)?
}

async fn list(
    State(api): State<Api>,
    Path(id): Path<String>,
    query: Result<Query<files::ListQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<files::Page>, Problem> {
    api.registration(&id, false).await?;
    let Query(query) = query.map_err(|error| Problem::invalid(error.body_text()))?;
    Ok(Json(files::list(&api.manager, &id, query).await?))
}

async fn download(
    State(api): State<Api>,
    Path(id): Path<String>,
    query: Result<Query<files::PathQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Response, Problem> {
    api.registration(&id, false).await?;
    let Query(query) = query.map_err(|error| Problem::invalid(error.body_text()))?;
    files::download(&api.manager, &id, &query.path).await
}

async fn upload(
    State(api): State<Api>,
    Path(id): Path<String>,
    query: Result<Query<files::PathQuery>, axum::extract::rejection::QueryRejection>,
    request: Request,
) -> Result<Json<files::Entry>, Problem> {
    api.registration(&id, true).await?;
    let Query(query) = query.map_err(|error| Problem::invalid(error.body_text()))?;
    Ok(Json(
        files::upload(&api.manager, &api.files, &id, query.path, request).await?,
    ))
}

async fn mcp(
    State(api): State<Api>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Problem> {
    api.registration(&id, false).await?;
    let expected = if api.node.is_some() {
        let worker = request
            .headers()
            .get(cluster::WORKER_HEADER)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(Problem::not_ready)?;
        (worker != cluster::COLD_WORKER).then(|| worker.to_owned())
    } else {
        None
    };
    let activity = api.manager.begin_request(&id);
    let expected =
        if expected.is_none() && (api.node.is_some() || api.manager.mcp_backend(&id).is_none()) {
            // 保留控制操作护栏直到 ensure 结算；请求断开不能让 delete 越过启动。
            let start = Operation::enter(&api.operations, &id, Action::Start, true)
                .map_err(|_| Problem::busy())?;
            let start_api = api.clone();
            let start_id = id.clone();
            Some(
                tokio::spawn(async move {
                    let _start = start;
                    start_api.registration(&start_id, false).await?;
                    start_api
                        .manager
                        .ensure(&start_id)
                        .await?
                        .run_id
                        .ok_or_else(Problem::not_ready)
                })
                .await
                .map_err(Problem::internal)??,
            )
        } else {
            expected
        };
    Ok(api
        .mcp
        .handle_ready(&id, request, expected.as_deref(), activity)
        .await)
}
