//! Memory note updates carry the expected revision in JSON. Deletes use
//! the query string, as sent by the official SDKs.

use axum::body::Bytes;
use axum::extract::{rejection::BytesRejection, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::Json;
use serde_json::json;

use super::pages::{note_query, NotePage};
use super::{required_body, take_string, AppState, Deleted, Path};
use crate::domain::catalog::{validation::validate_content, MemoryNote};
use crate::domain::{official::unix_now, SwarmError};
use crate::http::agent_request::invalid_field;
use crate::http::request::query_fields;
use crate::service::catalog::catalog_error;

const REVISION: &str = "expected_revision";
const REVISION_ERROR: &str = "expected_revision must be a nonnegative integer";

pub(super) async fn create(
    State(state): State<AppState>,
    Path(store): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<MemoryNote>), SwarmError> {
    let mut object = required_body(&headers, body, &["path", "content"])?;
    let note = MemoryNote::new(
        take_string(&mut object, "path")?,
        take_string(&mut object, "content")?,
    )?;
    let saved = state
        .registry()?
        .stores()?
        .create_note(&store, note)
        .await
        .map_err(catalog_error)?;
    Ok((StatusCode::CREATED, Json(saved)))
}

pub(super) async fn list(
    State(state): State<AppState>,
    Path(store): Path<String>,
    uri: Uri,
) -> Result<Json<NotePage>, SwarmError> {
    let (limit, after) = note_query(&uri)?;
    let rows = state
        .registry()?
        .stores()?
        .list_notes(&store, after.as_deref(), limit)
        .await
        .map_err(catalog_error)?;
    Ok(Json(NotePage::from_rows(rows, limit)))
}

pub(super) async fn retrieve(
    State(state): State<AppState>,
    Path((store, id)): Path<(String, String)>,
) -> Result<Json<MemoryNote>, SwarmError> {
    let note = state
        .registry()?
        .stores()?
        .get_note(&store, &id)
        .await
        .map_err(catalog_error)?;
    Ok(Json(note))
}

pub(super) async fn update(
    State(state): State<AppState>,
    Path((store, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<MemoryNote>, SwarmError> {
    let mut object = required_body(&headers, body, &["content", REVISION])?;
    let expected = object
        .get(REVISION)
        .and_then(|value| value.as_i64())
        .filter(|rev| *rev >= 0)
        .ok_or_else(|| invalid_field(REVISION, REVISION_ERROR))?;
    let content = take_string(&mut object, "content")?;
    validate_content(&content)?;
    let note = state
        .registry()?
        .stores()?
        .update_note(&store, &id, expected, &content, unix_now())
        .await
        .map_err(catalog_error)?;
    Ok(Json(note))
}

pub(super) async fn delete(
    State(state): State<AppState>,
    Path((store, id)): Path<(String, String)>,
    uri: Uri,
) -> Result<Json<Deleted>, SwarmError> {
    let mut query = query_fields(&uri)?;
    let expected = query
        .remove(REVISION)
        .and_then(|raw| raw.parse::<i64>().ok())
        .filter(|rev| *rev >= 0)
        .ok_or_else(|| {
            SwarmError::invalid_query(REVISION_ERROR).with_details(json!({ "field": REVISION }))
        })?;
    if let Some(key) = query.keys().next() {
        return Err(SwarmError::invalid_query("unknown query parameter")
            .with_details(json!({ "field": key })));
    }
    state
        .registry()?
        .stores()?
        .delete_note(&store, &id, expected)
        .await
        .map_err(catalog_error)?;
    Ok(Json(Deleted { id, deleted: true }))
}
