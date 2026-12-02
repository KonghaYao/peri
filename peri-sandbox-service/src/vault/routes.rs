//! The private wire surface and admission before secret-body consumption.

use std::sync::Arc;
use std::time::Duration;

use axum::body::to_bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use peri_sandbox_protocol::{VAULT_MAX_BODY, VAULT_VERSION_HEADER};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::auth::ExpectedToken;

use super::runtime::{execution::Start, Runtime};
use super::{frame, registry::env_id, Error};

type Api = State<Arc<Runtime>>;

pub(super) fn app(runtime: Arc<Runtime>, token: ExpectedToken) -> Router {
    Router::new()
        .route("/internal/v1/vault-runtime", get(handshake))
        .route("/internal/v1/vault-runtime/reconcile", post(boot))
        .route("/internal/v1/vault-sandboxes/status", get(global_status))
        .route("/internal/v1/vault-sandboxes/{env}/status", get(status))
        .route(
            "/internal/v1/vault-sandboxes/{env}/{operation}",
            post(control),
        )
        .route(
            "/internal/v1/vault-workspaces/{sandbox}/{generation}/{run}/mcp",
            post(workspace).get(workspace).delete(workspace),
        )
        .layer(middleware::from_fn_with_state(token, authorize))
        .with_state(runtime)
}

async fn authorize(
    State(expected): State<ExpectedToken>,
    request: Request,
    next: Next,
) -> Response {
    let auth = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if !expected.matches(auth) {
        return Error::new(StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    if request
        .headers()
        .get(VAULT_VERSION_HEADER)
        .is_none_or(|value| value != "1")
    {
        return Error::conflict("vault_runtime_mismatch").into_response();
    }
    let mut result = next.run(request).await;
    result.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("constant header"),
    );
    result
}

async fn handshake(State(runtime): Api) -> Result<Json<Value>, Error> {
    runtime.handshake().map(Json)
}

async fn boot(State(runtime): Api, request: Request) -> Result<Json<Value>, Error> {
    runtime.reconcile_boot(json(request).await?).map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    operation: Option<Uuid>,
    session: Option<String>,
}

async fn global_status(
    State(runtime): Api,
    Query(query): Query<Lookup>,
) -> Result<Json<Value>, Error> {
    runtime
        .status(None, query.operation, query.session.as_deref())
        .map(Json)
}

async fn status(
    State(runtime): Api,
    Path(env): Path<String>,
    Query(query): Query<Lookup>,
) -> Result<Json<Value>, Error> {
    if !env_id(&env) || query.session.is_some() {
        return Err(Error::invalid());
    }
    runtime.status(Some(&env), query.operation, None).map(Json)
}

async fn control(
    State(runtime): Api,
    Path((env, verb)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Error> {
    if !env_id(&env) {
        return Err(Error::invalid());
    }
    let value = match verb.as_str() {
        "validate" => runtime.validate(json(request).await?)?,
        "reserve" => runtime.reserve(&env, json(request).await?)?,
        "reconcile" => runtime.reconcile(&env, json(request).await?)?,
        "prepare" => runtime.prepare(&env, json(request).await?)?,
        "start" => {
            let input = start_input(request).await?;
            // A dropped HTTP request must not cancel settlement of a scope.
            tokio::spawn(async move { runtime.start(&env, input).await })
                .await
                .map_err(|_| Error::unconfirmed())??
        }
        "fence" | "close" => {
            let input = json(request).await?;
            tokio::spawn(async move { runtime.stop(&env, input, verb == "close").await })
                .await
                .map_err(|_| Error::unconfirmed())??
        }
        "hold" | "renew" | "release" => match runtime.hold(&env, &verb, json(request).await?)? {
            Some(value) => value,
            None => return Ok(StatusCode::NO_CONTENT.into_response()),
        },
        _ => return Err(Error::not_found("not_found")),
    };
    Ok(Json(value).into_response())
}

async fn workspace(
    State(runtime): Api,
    Path((sandbox, generation, run)): Path<(String, i64, String)>,
    request: Request,
) -> Result<Response, Error> {
    let (backend, activity) = runtime.workspace(&sandbox, generation, &run)?;
    Ok(crate::mcp::proxy::handle_vault(backend, request, activity).await)
}

async fn json<T: DeserializeOwned>(request: Request) -> Result<T, Error> {
    let content = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    if !content.is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
    }) {
        return Err(Error::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_request",
        ));
    }
    let body = tokio::time::timeout(
        Duration::from_secs(8),
        to_bytes(request.into_body(), VAULT_MAX_BODY),
    )
    .await
    .map_err(|_| Error::invalid())?
    .map_err(|_| Error::too_large())?;
    serde_json::from_slice(&body).map_err(|_| Error::invalid())
}

async fn start_input(request: Request) -> Result<Start, Error> {
    let headers = request.headers();
    if field(headers, "content-type")? != "application/octet-stream" {
        return Err(Error::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_request",
        ));
    }
    let permit = field(headers, "x-peri-vault-permit")?;
    if permit
        .strip_prefix("permit_")
        .is_none_or(|value| value.len() != 32 || Uuid::parse_str(value).is_err())
    {
        return Err(Error::invalid());
    }
    let permit = Zeroizing::new(permit.to_owned());
    let operation =
        Uuid::parse_str(field(headers, "x-peri-vault-operation")?).map_err(|_| Error::invalid())?;
    let generation = field(headers, "x-peri-vault-generation")?
        .parse::<i64>()
        .map_err(|_| Error::invalid())?;
    let frame = frame::read(request.into_body()).await?;
    Ok(Start {
        permit,
        operation,
        generation,
        frame,
    })
}

fn field<'a>(headers: &'a HeaderMap, key: &str) -> Result<&'a str, Error> {
    headers
        .get(key)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(Error::invalid)
}
