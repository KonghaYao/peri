//! OpenAI Agents history and memory stores. The route selects a catalog
//! namespace, never the incoming store id or body.

mod dreams;
mod notes;
mod pages;

use axum::body::Bytes;
use axum::extract::{rejection::BytesRejection, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use futures::{stream, StreamExt, TryStreamExt};
use serde::Serialize;
use serde_json::{Map, Value};

use self::pages::{TokenPage, TokenWindow};
use super::agent_request::{io_error, read_object, unknown_field};
use super::error::{from_bytes_rejection, Path};
use super::request::resolve_metadata;
use super::AppState;
use crate::domain::catalog::{
    validation::validate_name, StoreCursor, StoreInfo, StoreKind, StorePatch,
};
use crate::domain::official::unix_now;
use crate::domain::{ErrorCode, LogicalId, SessionView, SwarmError, UpdateField};
use crate::service::catalog::catalog_error;

pub(super) fn routes() -> Router<AppState> {
    let history = Router::new()
        .route("/v1/agents/history_stores", get(list).post(create))
        .route(
            "/v1/agents/history_stores/{store_id}",
            get(retrieve).post(update).delete(delete_history),
        )
        .route(
            "/v1/agents/history_stores/{store_id}/sessions",
            get(sessions).post(enroll),
        )
        .layer(Extension(StoreKind::History));
    let memory = Router::new()
        .route("/v1/agents/memory_stores", get(list).post(create))
        .route(
            "/v1/agents/memory_stores/{store_id}",
            get(retrieve).post(update),
        )
        .route(
            "/v1/agents/memory_stores/{store_id}/notes",
            get(notes::list).post(notes::create),
        )
        .route(
            "/v1/agents/memory_stores/{store_id}/notes/{note_id}",
            get(notes::retrieve)
                .post(notes::update)
                .delete(notes::delete),
        )
        .route(
            "/v1/agents/memory_stores/{store_id}/dreams",
            post(dreams::create),
        )
        .route(
            "/v1/agents/memory_stores/{store_id}/recall",
            get(dreams::recall),
        )
        .layer(Extension(StoreKind::Memory));
    history.merge(memory)
}

#[derive(Serialize)]
struct Deleted {
    id: String,
    deleted: bool,
}

fn required_body(
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    allowed: &[&str],
) -> Result<Map<String, Value>, SwarmError> {
    let object =
        read_object(body.map_err(from_bytes_rejection)?, headers, false)?.unwrap_or_default();
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(unknown_field(key));
    }
    Ok(object)
}

fn take_string(object: &mut Map<String, Value>, key: &str) -> Result<String, SwarmError> {
    match object.remove(key) {
        Some(Value::String(value)) => Ok(value),
        _ => Err(io_error(key)),
    }
}

/// Both create and update allow omission. The SDK's input fields are
/// non-nullable even though the resulting resource can contain nulls.
fn store_fields(
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<StorePatch, SwarmError> {
    let body = read_object(body.map_err(from_bytes_rejection)?, headers, true)?;
    let mut patch = StorePatch::default();
    for (key, value) in body.unwrap_or_default() {
        match key.as_str() {
            "name" => {
                let Value::String(name) = value else {
                    return Err(io_error("name"));
                };
                validate_name(&name)?;
                patch.name = UpdateField::Set(name);
            }
            "metadata" => patch.metadata = UpdateField::Set(resolve_metadata(&value, "metadata")?),
            _ => return Err(unknown_field(&key)),
        }
    }
    Ok(patch)
}

fn initial<T>(field: UpdateField<T>) -> Option<T> {
    match field {
        UpdateField::Set(value) => Some(value),
        UpdateField::Keep | UpdateField::Clear => None,
    }
}

async fn create(
    State(state): State<AppState>,
    Extension(kind): Extension<StoreKind>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<StoreInfo>), SwarmError> {
    let fields = store_fields(&headers, body)?;
    let info = StoreInfo {
        id: kind.new_id(),
        name: initial(fields.name),
        metadata: initial(fields.metadata),
        created_at: unix_now(),
    };
    let saved = state
        .registry()?
        .stores()?
        .create_store(kind, info)
        .await
        .map_err(catalog_error)?;
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn update(
    State(state): State<AppState>,
    Extension(kind): Extension<StoreKind>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<StoreInfo>, SwarmError> {
    let fields = store_fields(&headers, body)?;
    let info = state
        .registry()?
        .stores()?
        .update_store(kind, &id, fields)
        .await
        .map_err(catalog_error)?;
    Ok(Json(info))
}

async fn retrieve(
    State(state): State<AppState>,
    Extension(kind): Extension<StoreKind>,
    Path(id): Path<String>,
) -> Result<Json<StoreInfo>, SwarmError> {
    let info = state
        .registry()?
        .stores()?
        .get_store(kind, &id)
        .await
        .map_err(catalog_error)?;
    Ok(Json(info))
}

async fn delete_history(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Deleted>, SwarmError> {
    state
        .registry()?
        .stores()?
        .delete_history_store(&id)
        .await
        .map_err(catalog_error)?;
    Ok(Json(Deleted { id, deleted: true }))
}

async fn list(
    State(state): State<AppState>,
    Extension(kind): Extension<StoreKind>,
    uri: Uri,
) -> Result<Json<TokenPage<StoreInfo>>, SwarmError> {
    let window = TokenWindow::parse(&uri, kind.as_str())?;
    let mut rows = state
        .registry()?
        .stores()?
        .list_stores(kind, window.after.as_ref(), window.limit)
        .await
        .map_err(catalog_error)?;
    let next = window.truncate(&mut rows, |info| StoreCursor {
        at: info.created_at,
        id: info.id.clone(),
    });
    Ok(Json(TokenPage::new(rows, next)))
}

/// Peri extension: explicitly enroll an existing session without attaching a
/// tool. The catalog checks its root atomically with membership insertion.
async fn enroll(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<SessionView>, SwarmError> {
    let mut object = required_body(&headers, body, &["session_id"])?;
    let logical_id = LogicalId::parse(&take_string(&mut object, "session_id")?)?;
    let catalog = state.registry()?.stores()?;
    let session = state.service().get_session(&logical_id).await?;
    catalog
        .enroll_session(
            &id,
            logical_id.as_str(),
            &session.root_session_id,
            unix_now(),
        )
        .await
        .map_err(catalog_error)?;
    Ok(Json(session))
}

async fn sessions(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
) -> Result<Json<TokenPage<SessionView>>, SwarmError> {
    let window = TokenWindow::parse(&uri, &id)?;
    let mut members = state
        .registry()?
        .stores()?
        .list_members(&id, window.after.as_ref(), window.limit)
        .await
        .map_err(catalog_error)?;
    let next = window.truncate(&mut members, |member| member.cursor.clone());
    let service = state.service();
    // Keep keyset order and bound concurrent reads. A deleted session may
    // disappear after listing. All other errors must fail the page.
    let rows = stream::iter(members)
        .map(|member| async move {
            let logical_id = LogicalId::parse(&member.cursor.id)?;
            match service.get_session(&logical_id).await {
                // A logical id may have been reused by a new, unrelated root.
                Ok(session) => {
                    Ok((session.root_session_id == member.root_session_id).then_some(session))
                }
                Err(error) if error.code() == ErrorCode::UnknownAgent => Ok(None),
                Err(error) => Err(error),
            }
        })
        .buffered(8)
        .try_collect::<Vec<_>>()
        .await?;
    Ok(Json(TokenPage::new(
        rows.into_iter().flatten().collect(),
        next,
    )))
}
