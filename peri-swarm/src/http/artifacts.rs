//! Session artifact REST surface: the four official routes backed by
//! [`crate::artifacts::ArtifactService`].
//!
//! Content reads are a Peri extension beyond the official YAML: a single byte
//! `Range` returns `206` with `Content-Range`, `ETag` is derived from the
//! stored SHA-256, and `If-None-Match` answers `304`. A missing or
//! unconfigured artifact service fails closed with `503 storage_unavailable`.

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_NONE_MATCH, IF_RANGE,
    RANGE,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::StreamExt;

use super::error::Path;
use super::request;
use super::AppState;
use crate::artifacts::{parse_range, BlobRange, BlobStream};
use crate::domain::{LogicalId, SwarmError};

fn artifact_service(
    state: &AppState,
) -> Result<&std::sync::Arc<crate::artifacts::ArtifactService>, SwarmError> {
    state
        .artifacts()
        .ok_or_else(|| SwarmError::storage_unavailable("artifacts"))
}

/// `GET /v1/agents/sessions/{session_id}/artifacts`.
pub async fn list_artifacts(
    State(state): State<AppState>,
    Path(logical_id): Path<String>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let query = request::query_fields(&uri)?;
    let window = request::resolve_artifacts_window(&query)?;
    let artifacts = artifact_service(&state)?;
    let page = artifacts.list(&logical_id, &window).await?;
    Ok(Json(page).into_response())
}

/// `GET /v1/agents/sessions/{session_id}/artifacts/{artifact_id}`.
pub async fn get_artifact(
    State(state): State<AppState>,
    Path((logical_id, artifact_id)): Path<(String, String)>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let artifacts = artifact_service(&state)?;
    let artifact = artifacts.get(&logical_id, &artifact_id).await?;
    Ok(Json(artifact).into_response())
}

/// `DELETE /v1/agents/sessions/{session_id}/artifacts/{artifact_id}`. Only the
/// metadata row is removed; the content-addressed blob remains for other rows.
pub async fn delete_artifact(
    State(state): State<AppState>,
    Path((logical_id, artifact_id)): Path<(String, String)>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let artifacts = artifact_service(&state)?;
    let deleted = artifacts.delete(&logical_id, &artifact_id).await?;
    Ok(Json(deleted).into_response())
}

/// `GET /v1/agents/sessions/{session_id}/artifacts/{artifact_id}/content`.
pub async fn get_artifact_content(
    State(state): State<AppState>,
    Path((logical_id, artifact_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let artifacts = artifact_service(&state)?;
    let head = artifacts.content_head(&logical_id, &artifact_id).await?;
    let etag = format!("\"{}\"", head.sha256);
    if if_none_match_matches(&headers, &etag) {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        response.headers_mut().insert(ETAG, header_value(&etag)?);
        response
            .headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        return Ok(response);
    }
    // No Last-Modified validator is available. Accept only a single strong
    // matching ETag and ignore even malformed ranges when it does not match.
    let mut validators = headers.get_all(IF_RANGE).iter();
    let range = match validators.next() {
        Some(value) if value.as_bytes() != etag.as_bytes() || validators.next().is_some() => None,
        _ => requested_range(&headers, head.size)?,
    };
    let stream = artifacts
        .open_content(&logical_id, &artifact_id, range)
        .await?;
    content_response(stream, head.size, range, etag)
}

fn content_response(
    stream: BlobStream,
    size: u64,
    range: Option<BlobRange>,
    etag: String,
) -> Result<Response, SwarmError> {
    let (status, content_length, content_range) = match range {
        Some(range) => {
            let end = range.offset + range.length - 1;
            (
                StatusCode::PARTIAL_CONTENT,
                range.length,
                Some(format!("bytes {}-{}/{}", range.offset, end, size)),
            )
        }
        None => (StatusCode::OK, size, None),
    };
    let body = Body::from_stream(stream.map(|chunk| {
        chunk.map_err(|error| {
            tracing::warn!(error = %error, "artifact content stream failed");
            std::io::Error::other("artifact content stream failed")
        })
    }));
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let response_headers = response.headers_mut();
    response_headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response_headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    response_headers.insert(ETAG, header_value(&etag)?);
    response_headers.insert(CONTENT_LENGTH, header_value(&content_length.to_string())?);
    if let Some(value) = content_range {
        response_headers.insert(CONTENT_RANGE, header_value(&value)?);
    }
    Ok(response)
}

fn header_value(value: &str) -> Result<HeaderValue, SwarmError> {
    HeaderValue::from_str(value).map_err(|_| SwarmError::storage_unavailable("artifact_headers"))
}

/// Single-interval `Range` parsing. Duplicate headers count as a multi-range
/// request and are unsatisfiable.
fn requested_range(headers: &HeaderMap, size: u64) -> Result<Option<BlobRange>, SwarmError> {
    let mut values = headers.get_all(RANGE).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(SwarmError::invalid_range());
    }
    let text = value.to_str().map_err(|_| SwarmError::invalid_range())?;
    parse_range(text, size)
        .map(Some)
        .map_err(|_| SwarmError::invalid_range())
}

/// Peri extension: strong ETag comparison for `If-None-Match` (`*` or a list,
/// weak tags accepted per RFC 9110 weak comparison).
fn if_none_match_matches(headers: &HeaderMap, etag: &str) -> bool {
    for value in headers.get_all(IF_NONE_MATCH).iter() {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for candidate in text.split(',') {
            let candidate = candidate.trim();
            if candidate == "*" {
                return true;
            }
            let candidate = candidate.strip_prefix("W/").unwrap_or(candidate);
            if candidate == etag {
                return true;
            }
        }
    }
    false
}
