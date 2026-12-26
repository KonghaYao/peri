//! Store lists use opaque page tokens. Notes use public note ids instead.
//! Both are exclusive keysets and ask the catalog for one probe row.

use axum::http::Uri;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::Serialize;
use serde_json::json;

use crate::domain::catalog::{NoteMetadata, StoreCursor};
use crate::domain::{LogicalId, SwarmError, DEFAULT_RESOURCE_LIMIT, MAX_RESOURCE_LIMIT};
use crate::http::request::query_fields;

fn invalid(field: &str, message: &str) -> SwarmError {
    SwarmError::invalid_query(message).with_details(json!({ "field": field }))
}

fn list_query(uri: &Uri, key: &str) -> Result<(u32, Option<String>), SwarmError> {
    let mut fields = query_fields(uri)?;
    let cursor = fields.remove(key);
    let limit = match fields.remove("limit") {
        None => DEFAULT_RESOURCE_LIMIT,
        Some(raw) => raw
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=MAX_RESOURCE_LIMIT).contains(n))
            .ok_or_else(|| {
                invalid(
                    "limit",
                    &format!("limit must be within 1..={MAX_RESOURCE_LIMIT}"),
                )
            })?,
    };
    if let Some(field) = fields.keys().next() {
        return Err(invalid(field, "unknown query parameter"));
    }
    Ok((limit, cursor))
}

pub(super) fn note_query(uri: &Uri) -> Result<(u32, Option<String>), SwarmError> {
    let (limit, after) = list_query(uri, "after")?;
    if after
        .as_deref()
        .is_some_and(|id| LogicalId::parse(id).is_err())
    {
        return Err(invalid("after", "invalid note cursor"));
    }
    Ok((limit, after))
}

/// The scope is a store kind or a history store id. It only prevents cursor
/// mix-ups. Catalog queries always get the authoritative scope from the route.
fn decode(scope: &str, token: &str) -> Option<StoreCursor> {
    if token.len() > 512 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
    let mut fields = std::str::from_utf8(&bytes).ok()?.split(':');
    if fields.next()? != "1" || fields.next()? != scope {
        return None;
    }
    let at = fields.next()?.parse::<i64>().ok()?;
    let id = fields.next()?;
    if at < 0 || fields.next().is_some() || LogicalId::parse(id).is_err() {
        return None;
    }
    Some(StoreCursor {
        at,
        id: id.to_owned(),
    })
}

pub(super) struct TokenWindow<'a> {
    scope: &'a str,
    pub after: Option<StoreCursor>,
    pub limit: u32,
}

impl<'a> TokenWindow<'a> {
    pub fn parse(uri: &Uri, scope: &'a str) -> Result<Self, SwarmError> {
        let (limit, token) = list_query(uri, "page")?;
        let after = token
            .as_deref()
            .map(|raw| {
                decode(scope, raw)
                    .ok_or_else(|| invalid("page", "invalid page token for this collection"))
            })
            .transpose()?;
        Ok(Self {
            scope,
            after,
            limit,
        })
    }

    /// Advance over the stored keys before projecting session rows. A session
    /// may disappear mid-read, including the final session of a nonfinal page.
    pub fn truncate<T>(
        &self,
        rows: &mut Vec<T>,
        cursor: impl FnOnce(&T) -> StoreCursor,
    ) -> Option<String> {
        if rows.len() <= self.limit as usize {
            return None;
        }
        rows.truncate(self.limit as usize);
        let key = cursor(rows.last()?);
        Some(URL_SAFE_NO_PAD.encode(format!("1:{}:{}:{}", self.scope, key.at, key.id)))
    }
}

#[derive(Serialize)]
pub(super) struct TokenPage<T> {
    object: &'static str,
    data: Vec<T>,
    has_more: bool,
    next: Option<String>,
}

impl<T> TokenPage<T> {
    pub fn new(data: Vec<T>, next: Option<String>) -> Self {
        Self {
            object: "page",
            data,
            has_more: next.is_some(),
            next,
        }
    }
}

#[derive(Serialize)]
pub(super) struct NotePage {
    object: &'static str,
    data: Vec<NoteMetadata>,
    has_more: bool,
    first_id: Option<String>,
    last_id: Option<String>,
}

impl NotePage {
    pub fn from_rows(mut data: Vec<NoteMetadata>, limit: u32) -> Self {
        let has_more = data.len() > limit as usize;
        data.truncate(limit as usize);
        Self {
            object: "list",
            first_id: data.first().map(|meta| meta.id.clone()),
            last_id: data.last().map(|meta| meta.id.clone()),
            data,
            has_more,
        }
    }
}
