//! Thin controller façade over herdr-compose loopback forwards.
//!
//! KonghaYao/herdr-compose owns SSH, remote process lifecycle, and port
//! forwards onto the controller. This module only places sandboxes across the
//! resulting loopback inventory and proxies Sandbox v1.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous};
use sqlx::SqlitePool;

use super::{Action, Api, Create, Operation, Operations, Problem, WORKSPACE_HEADER};
use crate::auth::ExpectedToken;
use crate::bindings::is_sandbox_id;

const NODE_HEADER: &str = "x-peri-sandbox-node";
const SEQUENCE_HEADER: &str = "x-peri-sandbox-command";
pub(super) const WORKER_HEADER: &str = "x-peri-sandbox-worker";
pub(super) const COLD_WORKER: &str = "cold";
const REPLY_LIMIT: usize = 64 * 1024;
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS nodes (
    name TEXT PRIMARY KEY, instance TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS placement (
    id TEXT PRIMARY KEY, node TEXT NOT NULL REFERENCES nodes(name), create_body TEXT NOT NULL,
    sequence INTEGER NOT NULL DEFAULT 0, pending TEXT, retired INTEGER NOT NULL DEFAULT 0
);";

/// `node_commands` 上一行的列布局。
type PreviousCommand = (i64, String, Option<i64>, Option<Vec<u8>>, Option<String>);

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct NodeIdentity {
    pub(super) name: String,
    pub(super) instance: String,
    pub(super) mode: String,
}

impl NodeIdentity {
    fn stamp(&self) -> String {
        format!("{}:{}", self.name, self.instance)
    }
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    nodes: Vec<NodeConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeConfig {
    id: String,
    endpoint: Url,
    token_env: String,
}

struct Node {
    config: NodeConfig,
    token: String,
}

struct Controller {
    database: SqlitePool,
    nodes: Vec<Node>,
    client: Client,
    operations: Operations,
    token: ExpectedToken,
    origin: String,
    mode: &'static str,
    _owner: std::fs::File,
}

#[derive(sqlx::FromRow)]
struct Placement {
    node: String,
    create_body: String,
    sequence: i64,
    pending: Option<String>,
    retired: bool,
}

/// Read a static loopback inventory (typically from `peri-sandbox compose-nodes`).
pub async fn app(
    root: PathBuf,
    inventory: &Path,
    token: Option<ExpectedToken>,
    origin: String,
    direct: bool,
) -> Result<Router, Problem> {
    let token = token.ok_or_else(|| Problem::invalid("controller requires a Bearer token"))?;
    let origin = super::public_origin(&origin)?;
    let owner = super::lock_root(&root)?;
    let data = tokio::fs::read(inventory)
        .await
        .map_err(Problem::internal)?;
    let config: Config =
        serde_norway::from_slice(&data).map_err(|e| Problem::invalid(e.to_string()))?;
    let mut nodes = Vec::new();
    for entry in config.nodes {
        let host_is_loopback = entry.endpoint.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        });
        if !valid_name(&entry.id)
            || !host_is_loopback
            || entry.endpoint.scheme() != "http"
            || entry.endpoint.path() != "/"
            || entry.endpoint.query().is_some()
            || !entry.endpoint.username().is_empty()
            || entry.endpoint.password().is_some()
            || entry.endpoint.fragment().is_some()
            || nodes.iter().any(|node: &Node| node.config.id == entry.id)
        {
            return Err(Problem::invalid(
                "node needs a unique ID and an HTTP loopback endpoint",
            ));
        }
        let token = std::env::var(&entry.token_env).map_err(|_| {
            Problem::invalid(format!("missing node token variable {}", entry.token_env))
        })?;
        ExpectedToken::new(&token)?;
        nodes.push(Node {
            config: entry,
            token,
        });
    }
    if nodes.is_empty() {
        return Err(Problem::invalid("node inventory is empty"));
    }
    nodes.sort_by(|a, b| a.config.id.cmp(&b.config.id));
    let database = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(root.join("controller.sqlite"))
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full),
    )
    .await
    .map_err(Problem::internal)?;
    sqlx::raw_sql(SCHEMA)
        .execute(&database)
        .await
        .map_err(Problem::internal)?;
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .build()
        .map_err(Problem::internal)?;
    let state = Arc::new(Controller {
        database,
        nodes,
        client,
        token,
        origin,
        mode: if direct { "direct" } else { "srt" },
        operations: Operations::default(),
        _owner: owner,
    });
    Ok(Router::new()
        .route("/v1/sandboxes/{id}", any(dispatch))
        .route("/v1/sandboxes/{id}/{operation}", any(dispatch))
        .route(
            "/healthz",
            get(|| async { Json(serde_json::json!({"status":"ok"})) }),
        )
        .with_state(state))
}

fn unavailable(reason: impl Into<String>) -> Problem {
    Problem::new(StatusCode::SERVICE_UNAVAILABLE, "node-unavailable", reason)
}

/// Sticky locality is gone: same shape as an already-retired placement.
///
/// Close ≠ migrate — clients must recreate on a new sandbox id.
fn closed_after_sticky_loss(kind: Option<&str>, method: &Method) -> Result<Response, Problem> {
    match kind {
        Some("delete") => Ok(StatusCode::NO_CONTENT.into_response()),
        Some(_) => Err(Problem::retired()),
        None if *method == Method::PUT => Err(Problem::retired()),
        None => Err(Problem::missing()),
    }
}

fn control_kind(method: &Method, op: &str) -> Option<&'static str> {
    match (method, op) {
        (&Method::PUT, "") => Some("create"),
        (&Method::POST, "start") => Some("start"),
        (&Method::POST, "stop") => Some("stop"),
        (&Method::DELETE, "") => Some("delete"),
        _ => None,
    }
}

async fn dispatch(
    State(controller): State<Arc<Controller>>,
    request: Request,
) -> Result<Response, Problem> {
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if !controller.token.matches(authorization) {
        return Err(Problem::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Bearer authentication required",
        ));
    }
    let (id, operation) = request
        .uri()
        .path()
        .strip_prefix("/v1/sandboxes/")
        .and_then(|path| path.split_once('/').or(Some((path, ""))))
        .ok_or_else(Problem::missing)?;
    if !is_sandbox_id(id) {
        return Err(Problem::invalid("invalid sandbox_id"));
    }
    let kind = control_kind(request.method(), operation);
    if kind.is_none()
        && !matches!(
            (request.method(), operation),
            (&Method::GET, "" | "file" | "files") | (&Method::PUT, "file") | (&Method::POST, "mcp")
        )
    {
        return Err(Problem::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method-not-allowed",
            "unsupported sandbox operation",
        ));
    }
    let (id, operation) = (id.to_owned(), operation.to_owned());
    if let Some(kind) = kind {
        let action = match kind {
            "create" => Action::Create,
            "start" => Action::Start,
            "stop" => Action::Stop,
            _ => Action::Delete,
        };
        let guard = match Operation::enter(&controller.operations, &id, action, false) {
            Ok(guard) => guard,
            Err(current) if current == action && matches!(action, Action::Start | Action::Stop) => {
                return super::pending(&id);
            }
            Err(_) => return Err(Problem::busy()),
        };
        return tokio::spawn(async move {
            let _guard = guard;
            controller
                .forward(&id, &operation, Some(kind), request)
                .await
        })
        .await
        .map_err(Problem::internal)?;
    }
    controller.forward(&id, &operation, None, request).await
}

impl Controller {
    async fn identify(&self, node: &Node) -> Result<NodeIdentity, Problem> {
        let url = node
            .config
            .endpoint
            .join("/internal/v1/node")
            .map_err(Problem::internal)?;
        let result = self
            .client
            .get(url)
            .bearer_auth(&node.token)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| unavailable("executor is unreachable"))?;
        let identity: NodeIdentity = result
            .error_for_status()
            .map_err(|_| unavailable("executor rejected identification"))?
            .json()
            .await
            .map_err(|_| unavailable("invalid executor identity"))?;
        if identity.name != node.config.id || identity.mode != self.mode {
            return Err(unavailable(
                "executor identity or execution mode differs from inventory",
            ));
        }
        sqlx::query("INSERT INTO nodes VALUES (?,?) ON CONFLICT(name) DO NOTHING")
            .bind(&identity.name)
            .bind(&identity.instance)
            .execute(&self.database)
            .await
            .map_err(Problem::internal)?;
        let stored: String = sqlx::query_scalar("SELECT instance FROM nodes WHERE name = ?")
            .bind(&identity.name)
            .fetch_one(&self.database)
            .await
            .map_err(Problem::internal)?;
        if stored != identity.instance {
            return Err(unavailable("executor state identity has changed"));
        }
        Ok(identity)
    }

    async fn place(&self, id: &str, create_body: String) -> Result<Placement, Problem> {
        let counts: std::collections::HashMap<String, i64> =
            sqlx::query_as("SELECT node, count(*) FROM placement WHERE retired = 0 GROUP BY node")
                .fetch_all(&self.database)
                .await
                .map_err(Problem::internal)?
                .into_iter()
                .collect();
        let mut candidates: Vec<_> = self.nodes.iter().collect();
        candidates.sort_by_key(|node| counts.get(&node.config.id).copied().unwrap_or_default());
        for node in candidates {
            if self.identify(node).await.is_ok() {
                sqlx::query("INSERT INTO placement (id,node,create_body) VALUES (?,?,?)")
                    .bind(id)
                    .bind(&node.config.id)
                    .bind(create_body)
                    .execute(&self.database)
                    .await
                    .map_err(Problem::internal)?;
                return self.placement(id).await?.ok_or_else(Problem::missing);
            }
        }
        Err(unavailable("no configured executor is reachable"))
    }

    async fn placement(&self, id: &str) -> Result<Option<Placement>, Problem> {
        sqlx::query_as(
            "SELECT node,create_body,sequence,pending,retired FROM placement WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.database)
        .await
        .map_err(Problem::internal)
    }

    /// Mark sticky placement closed. Locality is not moved to another worker.
    async fn retire_sticky(&self, id: &str) -> Result<(), Problem> {
        sqlx::query(
            "UPDATE placement SET pending = NULL, retired = 1 WHERE id = ? AND retired = 0",
        )
        .bind(id)
        .execute(&self.database)
        .await
        .map_err(Problem::internal)?;
        Ok(())
    }

    /// Resolve the sticky executor or fail-close when it is gone / unreachable.
    // Err 侧直接携带已经构造好的 axum 响应（fail-close 语义），boxing 只会给每个调用点加一层解引用。
    #[allow(clippy::result_large_err)]
    async fn sticky_node(
        &self,
        id: &str,
        placement: &Placement,
        kind: Option<&str>,
        method: &Method,
    ) -> Result<(&Node, NodeIdentity), Result<Response, Problem>> {
        let Some(node) = self
            .nodes
            .iter()
            .find(|node| node.config.id == placement.node)
        else {
            tracing::warn!(
                sandbox_id = %id,
                node = %placement.node,
                "sticky executor missing from inventory; retiring placement"
            );
            if let Err(error) = self.retire_sticky(id).await {
                return Err(Err(error));
            }
            return Err(closed_after_sticky_loss(kind, method));
        };
        match self.identify(node).await {
            Ok(identity) => Ok((node, identity)),
            Err(error) if error.is_node_unavailable() => {
                tracing::warn!(
                    sandbox_id = %id,
                    node = %placement.node,
                    detail = %error,
                    "sticky executor unreachable; retiring placement (close ≠ migrate)"
                );
                if let Err(retire) = self.retire_sticky(id).await {
                    return Err(Err(retire));
                }
                Err(closed_after_sticky_loss(kind, method))
            }
            // Controller-local faults (e.g. sqlite) must stay retryable.
            Err(error) => Err(Err(error)),
        }
    }

    async fn forward(
        &self,
        id: &str,
        operation: &str,
        kind: Option<&str>,
        request: Request,
    ) -> Result<Response, Problem> {
        let (parts, body) = request.into_parts();
        let mut placement = self.placement(id).await?;
        let body = if kind == Some("create") {
            let raw = to_bytes(body, 16 * 1024)
                .await
                .map_err(|_| Problem::invalid("invalid create body"))?;
            let input: Create = serde_json::from_slice(&raw)
                .map_err(|_| Problem::invalid("invalid create body"))?;
            if input.profile != "default" {
                return Err(Problem::invalid("unknown sandbox profile"));
            }
            if placement.is_none() {
                placement = Some(
                    self.place(
                        id,
                        serde_json::to_string(&input).map_err(Problem::internal)?,
                    )
                    .await?,
                );
            }
            let original = &placement.as_ref().expect("placed sandbox").create_body;
            reqwest::Body::from(original.clone())
        } else {
            reqwest::Body::wrap_stream(body.into_data_stream())
        };
        let mut placement = placement.ok_or_else(Problem::missing)?;
        if placement.retired {
            return closed_after_sticky_loss(kind, &parts.method);
        }
        if placement.pending.as_deref() == Some("delete") && kind != Some("delete") {
            return Err(Problem::busy());
        }
        if placement.pending.as_deref() == Some("create") && kind.is_none() {
            return Err(Problem::unknown("sandbox reservation has not settled"));
        }
        if placement.pending.as_deref() == Some("stop") && operation == "mcp" {
            return Err(Problem::unknown("executor stop has not settled"));
        }
        if let Some(kind) = kind {
            if let Some(previous) = &placement.pending {
                if previous != kind {
                    return Err(Problem::unknown("prior executor command has not settled"));
                }
            } else {
                placement.sequence = placement
                    .sequence
                    .checked_add(1)
                    .ok_or_else(|| Problem::internal("executor command sequence exhausted"))?;
                sqlx::query("UPDATE placement SET sequence = ?, pending = ? WHERE id = ?")
                    .bind(placement.sequence)
                    .bind(kind)
                    .bind(id)
                    .execute(&self.database)
                    .await
                    .map_err(Problem::internal)?;
            }
        }
        let (node, identity) = match self.sticky_node(id, &placement, kind, &parts.method).await {
            Ok(resolved) => resolved,
            Err(closed) => return closed,
        };
        let mut url = node
            .config
            .endpoint
            .join(parts.uri.path())
            .map_err(Problem::internal)?;
        url.set_query(parts.uri.query());
        let mut outbound = self
            .client
            .request(parts.method.clone(), url)
            .body(body)
            .bearer_auth(&node.token)
            .header(NODE_HEADER, identity.stamp());
        for (name, value) in parts.headers.iter() {
            if matches!(
                *name,
                header::CONTENT_TYPE | header::ACCEPT | header::ORIGIN
            ) || name.as_str().starts_with("mcp-")
            {
                outbound = outbound.header(name, value);
            }
        }
        if kind.is_some() {
            outbound = outbound
                .header(SEQUENCE_HEADER, placement.sequence)
                .timeout(Duration::from_secs(65));
        }
        if operation == "mcp" {
            let status_url = node
                .config
                .endpoint
                .join(&format!("/v1/sandboxes/{id}"))
                .map_err(Problem::internal)?;
            let status = self
                .client
                .get(status_url)
                .bearer_auth(&node.token)
                .header(NODE_HEADER, identity.stamp())
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .map_err(|error| {
                    tracing::warn!(
                        sandbox_id = %id,
                        node = %placement.node,
                        %error,
                        "executor status probe failed"
                    );
                    Problem::unknown("could not confirm executor status before forwarding MCP")
                })?;
            if !status.status().is_success() {
                return relay(status).await;
            }
            // 仅执行节点能确认允许冷启动；停止中或 run 身份不明时不能改投。
            let worker = status
                .headers()
                .get(WORKER_HEADER)
                .ok_or_else(Problem::not_ready)?;
            outbound = outbound.header(WORKER_HEADER, worker);
        }
        let response = match outbound.send().await {
            Ok(response) => response,
            Err(_) => {
                if kind.is_some() || parts.method == Method::PUT || operation == "mcp" {
                    // Side effect may already have started on the executor.
                    return Err(Problem::unknown("executor request outcome is unknown"));
                }
                self.retire_sticky(id).await?;
                return closed_after_sticky_loss(kind, &parts.method);
            }
        };
        let status = response.status();
        if let Some(kind) = kind {
            if status != StatusCode::SERVICE_UNAVAILABLE && status != StatusCode::ACCEPTED {
                // Do not clear a concurrent fail-close retirement (retired=1).
                sqlx::query(
                    "UPDATE placement SET pending=NULL,retired=? WHERE id=? AND sequence=? AND retired=0",
                )
                .bind(kind == "delete" && status == StatusCode::NO_CONTENT)
                .bind(id)
                .bind(placement.sequence)
                .execute(&self.database)
                .await
                .map_err(Problem::internal)?;
            }
        }
        if (operation.is_empty() || operation == "start")
            && (status == StatusCode::OK || status == StatusCode::CREATED)
        {
            let workspace = response
                .headers()
                .get(WORKSPACE_HEADER)
                .cloned()
                .ok_or_else(|| unavailable("executor did not confirm its workspace path"))?;
            let mut value: serde_json::Value = response.json().await.map_err(Problem::internal)?;
            if value["state"] == "ready" {
                value["mcp_url"] = format!("{}/v1/sandboxes/{id}/mcp", self.origin).into();
            }
            return Ok((status, [(WORKSPACE_HEADER, workspace)], Json(value)).into_response());
        }
        relay(response).await
    }
}

async fn relay(upstream: reqwest::Response) -> Result<Response, Problem> {
    let status = upstream.status();
    let mut headers = HeaderMap::new();
    for (name, value) in upstream.headers().iter() {
        if matches!(
            *name,
            header::CONTENT_TYPE | header::CACHE_CONTROL | header::LOCATION
        ) || name.as_str().starts_with("mcp-")
            || name.as_str() == "x-accel-buffering"
        {
            headers.append(name, value.clone());
        }
    }
    Ok((status, headers, Body::from_stream(upstream.bytes_stream())).into_response())
}

pub(super) async fn admit_executor(
    api: Api,
    node: NodeIdentity,
    request: Request,
    next: Next,
) -> Result<Response, Problem> {
    if request.uri().path() == "/internal/v1/node" {
        return Ok(next.run(request).await);
    }
    if request
        .headers()
        .get(NODE_HEADER)
        .and_then(|value| value.to_str().ok())
        != Some(node.stamp().as_str())
    {
        return Err(unavailable("executor identity does not match request"));
    }
    let Some(path) = request.uri().path().strip_prefix("/v1/sandboxes/") else {
        return Err(Problem::missing());
    };
    let (id, op) = path.split_once('/').unwrap_or((path, ""));
    let Some(kind) = control_kind(request.method(), op) else {
        return Ok(next.run(request).await);
    };
    if !is_sandbox_id(id) {
        return Err(Problem::invalid("invalid sandbox_id"));
    }
    let id = id.to_owned();
    let sequence: i64 = request
        .headers()
        .get(SEQUENCE_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| Problem::invalid("missing executor command order"))?;
    tokio::spawn(async move {
        let _guard = api.node_gate.lock().await;
        let database = &api.registry.database;
        let previous: Option<PreviousCommand> = sqlx::query_as(
            "SELECT sequence,kind,status,body,content_type FROM node_commands WHERE id=?",
        ).bind(&id).fetch_optional(database).await.map_err(Problem::internal)?;
        if let Some((last, prior_kind, status, body, content_type)) = previous {
            if sequence < last || (sequence == last && prior_kind != kind) {
                return Err(Problem::conflict("sandbox-busy", "executor command was superseded"));
            }
            if sequence > last && status.is_none() {
                return Err(Problem::unknown("previous executor command is still pending"));
            }
            if sequence == last {
                if let Some(status) = status {
                    let status = u16::try_from(status).map_err(Problem::internal)?;
                    let status = StatusCode::from_u16(status).map_err(Problem::internal)?;
                    let mut response = reply(status, body.unwrap_or_default(), content_type.as_deref())?;
                    if matches!(kind, "create" | "start") && status.is_success() {
                        response.headers_mut().insert(WORKSPACE_HEADER, api.workspace_header(&id)?);
                    }
                    return Ok(response);
                }
            }
        }
        sqlx::query(
            "INSERT INTO node_commands (id,sequence,kind) VALUES (?,?,?)
            ON CONFLICT(id) DO UPDATE SET sequence=excluded.sequence,kind=excluded.kind,status=NULL,body=NULL,content_type=NULL",
        ).bind(&id).bind(sequence).bind(kind).execute(database).await.map_err(Problem::internal)?;
        let response = next.run(request).await;
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, REPLY_LIMIT).await.map_err(Problem::internal)?;
        let content_type = parts.headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok());
        if parts.status != StatusCode::SERVICE_UNAVAILABLE && parts.status != StatusCode::ACCEPTED {
            sqlx::query("UPDATE node_commands SET status=?,body=?,content_type=? WHERE id=? AND sequence=?")
                .bind(i64::from(parts.status.as_u16())).bind(bytes.as_ref()).bind(content_type).bind(&id).bind(sequence)
                .execute(database).await.map_err(Problem::internal)?;
        }
        Ok(Response::from_parts(parts, Body::from(bytes)))
    }).await.map_err(Problem::internal)?
}

fn reply(
    status: StatusCode,
    body: Vec<u8>,
    content_type: Option<&str>,
) -> Result<Response, Problem> {
    let mut response = (status, body).into_response();
    if let Some(kind) = content_type {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(kind).map_err(Problem::internal)?,
        );
    }
    Ok(response)
}
