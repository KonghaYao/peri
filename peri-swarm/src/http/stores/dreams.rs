//! Peri extensions. Never accept raw messages, roles or turn statuses from
//! the caller. The only authority for the source set is the history store.
use axum::body::Bytes;
use axum::extract::{rejection::BytesRejection, State};
use axum::http::{HeaderMap, Uri};
use axum::Json;
use serde_json::{json, Value};

use super::{required_body, take_string, AppState, Path};
use crate::domain::SwarmError;
use crate::http::agent_request::invalid_field;
use crate::http::request::query_fields;
use crate::memory::{self, Binding};
use crate::service::catalog::catalog_error;

const HISTORY: &str = "history_store_id";

fn binding(memory_store_id: String, history_store_id: String) -> Result<Binding, SwarmError> {
    let pair = Binding {
        memory_store_id,
        history_store_id,
    };
    if !pair.valid() {
        return Err(invalid_field(
            HISTORY,
            "expected a memory store and a history store",
        ));
    }
    Ok(pair)
}

pub(super) async fn create(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<memory::DreamReport>, SwarmError> {
    let mut object = required_body(&headers, body, &[HISTORY, "preview"])?;
    let preview = match object.remove("preview") {
        None => false,
        Some(Value::Bool(flag)) => flag,
        Some(_) => return Err(invalid_field("preview", "expected a boolean")),
    };
    let pair = binding(id, take_string(&mut object, HISTORY)?)?;
    let registry = state.registry()?;
    memory::manual(registry.store.as_ref(), &pair, preview)
        .await
        .map(Json)
        .map_err(catalog_error)
}

pub(super) async fn recall(
    State(state): State<AppState>,
    Path(id): Path<String>,
    uri: Uri,
) -> Result<Json<Value>, SwarmError> {
    let mut query = query_fields(&uri)?;
    let history = query
        .remove(HISTORY)
        .filter(|_| query.is_empty())
        .ok_or_else(|| SwarmError::invalid_query("expected only history_store_id"))?;
    let pair = binding(id, history)?;
    let facts = memory::recall(
        state.registry()?.stores()?,
        &pair.memory_store_id,
        &pair.history_store_id,
    )
    .await
    .map_err(catalog_error)?;
    Ok(Json(json!({"object":"peri.memory.recall","data":facts})))
}
