use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use super::{path, FileBridge, MAX_FILE_BYTES, MAX_LIST_ENTRIES};
use crate::lifecycle::Manager;
use crate::v1::Problem;

#[derive(Deserialize)]
pub(crate) struct PathQuery {
    pub path: String,
}

#[derive(Deserialize)]
pub(crate) struct ListQuery {
    #[serde(default)]
    pub prefix: String,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
    pub order: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    sandbox: String,
    prefix: String,
    order: String,
    after: String,
}

#[derive(Serialize)]
pub(crate) struct Entry {
    path: String,
    size_bytes: u64,
}

#[derive(Serialize)]
pub(crate) struct Page {
    items: Vec<Entry>,
    next_cursor: Option<String>,
}

pub(crate) async fn list(manager: &Manager, id: &str, q: ListQuery) -> Result<Page, Problem> {
    let limit = q.limit.unwrap_or(50);
    let order = q.order.as_deref().unwrap_or("asc");
    if !(1..=100).contains(&limit) || !matches!(order, "asc" | "desc") {
        return Err(Problem::invalid("invalid list limit or order"));
    }
    let filter = path::validate_workspace_path(&logical(&q.prefix, true)?, true)?;
    let previous = q.cursor.as_deref().map(decode).transpose()?;
    if let Some(cursor) = &previous {
        if cursor.sandbox != id || cursor.prefix != q.prefix || cursor.order != order {
            return Err(Problem::invalid(
                "cursor belongs to a different sandbox or query",
            ));
        }
    }
    let root = manager.root().to_owned();
    let requested = id.to_owned();
    let scan = tokio::task::spawn_blocking(move || {
        super::walk::scan_workspace(&root, &requested, &filter, MAX_LIST_ENTRIES)
    })
    .await
    .map_err(Problem::internal)??;
    let mut items: Vec<_> = scan
        .into_iter()
        .flat_map(|scan| scan.entries)
        .map(|entry| Entry {
            path: entry.segments.join("/"),
            size_bytes: entry.size_bytes,
        })
        .collect();
    items.sort_by(|a, b| a.path.cmp(&b.path));
    if order == "desc" {
        items.reverse();
    }
    if let Some(cursor) = previous {
        items.retain(|entry| {
            if order == "asc" {
                entry.path > cursor.after
            } else {
                entry.path < cursor.after
            }
        });
    }
    let more = items.len() > limit;
    items.truncate(limit);
    let next_cursor = if more {
        let cursor = Cursor {
            sandbox: id.to_owned(),
            prefix: q.prefix,
            order: order.to_owned(),
            after: items.last().expect("nonempty limited page").path.clone(),
        };
        let bytes = serde_json::to_vec(&cursor).map_err(Problem::internal)?;
        Some(
            bytes
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .concat(),
        )
    } else {
        None
    };
    Ok(Page { items, next_cursor })
}

fn decode(value: &str) -> Result<Cursor, Problem> {
    let fail = || Problem::invalid("malformed list cursor");
    if value.len() > 32768 || !value.len().is_multiple_of(2) || !value.is_ascii() {
        return Err(fail());
    }
    let bytes = (0..value.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&value[offset..offset + 2], 16).map_err(|_| fail()))
        .collect::<Result<Vec<_>, _>>()?;
    serde_json::from_slice(&bytes).map_err(|_| fail())
}

fn logical(relative: &str, dir: bool) -> Result<String, Problem> {
    if relative.starts_with('/') || (!dir && relative.is_empty()) {
        return Err(Problem::invalid("expected a workspace-relative path"));
    }
    if relative.is_empty() {
        Ok(path::WORKSPACE_ROOT.to_owned())
    } else {
        Ok(format!("{}/{relative}", path::WORKSPACE_ROOT))
    }
}

pub(crate) async fn upload(
    manager: &Manager,
    bridge: &Arc<FileBridge>,
    id: &str,
    relative: String,
    request: Request,
) -> Result<Entry, Problem> {
    let path = logical(&relative, false)?;
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok());
    if content_type != Some("application/octet-stream") {
        return Err(Problem::invalid("expected application/octet-stream"));
    }
    let size = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if size.is_some_and(|size| size > MAX_FILE_BYTES as u64) {
        return Err(Problem::file_too_large());
    }
    let admission = bridge.admit(size)?;
    let body = tokio::time::timeout(
        Duration::from_secs(30),
        to_bytes(request.into_body(), MAX_FILE_BYTES),
    )
    .await
    .map_err(|_| Problem::invalid("upload body timed out"))?
    .map_err(|_| Problem::file_too_large())?;
    let target = super::write::write_workspace_bytes(
        manager,
        bridge,
        id,
        &path,
        body.to_vec(),
        Default::default(),
        Some(admission),
    )
    .await?;
    Ok(Entry {
        path: relative,
        size_bytes: target.size_bytes,
    })
}

#[cfg(unix)]
pub(crate) async fn download(
    manager: &Manager,
    id: &str,
    relative: &str,
) -> Result<Response, Problem> {
    let mut components = vec![id.to_owned(), "workspace".to_owned()];
    components.extend(path::validate_workspace_path(
        &logical(relative, false)?,
        false,
    )?);
    let root = manager.root().to_owned();
    let file = tokio::task::spawn_blocking(move || super::confined::open_file(&root, &components))
        .await
        .map_err(Problem::internal)??;
    let reader = tokio_util::io::ReaderStream::new(tokio::fs::File::from_std(file));
    Ok((
        [(header::CONTENT_TYPE, "application/octet-stream")],
        Body::from_stream(reader),
    )
        .into_response())
}

#[cfg(not(unix))]
pub(crate) async fn download(_: &Manager, _: &str, _: &str) -> Result<Response, Problem> {
    Err(Problem::internal("workspace files require Unix"))
}
