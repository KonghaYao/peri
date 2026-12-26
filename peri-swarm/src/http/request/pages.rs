//! List windows, cursors and idempotency keys.

use std::collections::{BTreeMap, HashMap};

use axum::http::{HeaderMap, Uri};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::domain::input_id::input_id_for_key;
use crate::domain::{
    ArtifactsWindow, Cursor, ItemOrder, ItemsWindow, LogicalId, MetricsWindow, SessionsWindow,
    SubagentsWindow, SwarmError, TurnsWindow, MAX_METADATA_KEY_CHARS, MAX_METADATA_PAIRS,
    MAX_METADATA_VALUE_CHARS,
};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsQuery {
    #[serde(rename = "afterSeq", default)]
    pub after_seq: Option<u64>,
    #[serde(default)]
    pub after: Option<u64>,
    /// Connection-local padding for official SSE frames, enabled by default.
    #[serde(default)]
    pub include_obfuscation: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemsQuery {
    #[serde(rename = "afterSeq", default)]
    pub after_seq: Option<u64>,
    /// Decimal `seq` (our spelling) or `itim_...` item id (official
    /// `CursorPage` spelling). Parsed by [`resolve_items_window`].
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub order: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnsQuery {
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub order: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubagentsQuery {
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub order: Option<String>,
}

/// `GET /v1/agents/metrics` query. Both times are Unix microseconds; the
/// bounded window keeps one report from scanning the whole history.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsQuery {
    #[serde(default)]
    pub start_time: Option<i64>,
    #[serde(default)]
    pub end_time: Option<i64>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Raw `sessions.list` query. `metadata[key]=value` has dynamic keys, so the
/// map is validated by [`resolve_sessions_window`] instead of serde.
pub type SessionsQuery = HashMap<String, String>;

/// Raw `environments.list` query.
pub type EnvironmentsQuery = HashMap<String, String>;

/// Raw `GET .../artifacts` query.
pub type ArtifactsQuery = HashMap<String, String>;

/// Form decoding a HashMap would silently accept the last repeated key, even
/// for an id cursor or metadata filter. Check the decoded keys before merging.
pub(crate) fn query_fields(uri: &Uri) -> Result<HashMap<String, String>, SwarmError> {
    let mut fields = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if key.contains('\0') || value.contains('\0') {
            return Err(
                SwarmError::invalid_query("query parameters must not contain NUL")
                    .with_details(json!({ "field": key })),
            );
        }
        if fields.insert(key.to_string(), value.into_owned()).is_some() {
            return Err(SwarmError::invalid_query("duplicate query parameter")
                .with_details(json!({ "field": key })));
        }
    }
    Ok(fields)
}

fn validate_after(after: Option<&str>) -> Result<(), SwarmError> {
    if after.is_some_and(|id| id.chars().any(char::is_control)) {
        return Err(SwarmError::invalid_query("invalid resource cursor")
            .with_details(json!({ "field": "after" })));
    }
    Ok(())
}

/// Shared public-id cursor for registry resources and scoped history.
pub(crate) fn resource_window(
    uri: &Uri,
    max_limit: u32,
) -> Result<crate::domain::ResourceWindow, SwarmError> {
    use crate::domain::ResourceWindow;
    let mut fields = query_fields(uri)?;
    let after = fields.remove("after").filter(|value| !value.is_empty());
    validate_after(after.as_deref())?;
    let order = fields
        .get("order")
        .map(|value| ItemOrder::parse(value))
        .transpose()?
        .unwrap_or(ItemOrder::Desc);
    let limit = match fields.get("limit") {
        None => ResourceWindow::DEFAULT_LIMIT,
        Some(value) => value
            .parse::<u32>()
            .ok()
            .filter(|limit| (1..=max_limit).contains(limit))
            .ok_or_else(|| {
                SwarmError::invalid_query(format!("limit must be within 1..={max_limit}"))
                    .with_details(json!({ "field": "limit" }))
            })?,
    };
    if let Some(other) = fields
        .keys()
        .find(|key| !matches!(key.as_str(), "limit" | "order"))
    {
        return Err(
            SwarmError::invalid_query(format!("unknown query parameter `{other}`"))
                .with_details(json!({ "field": other })),
        );
    }
    Ok(ResourceWindow {
        order,
        after,
        limit,
    })
}

pub fn resolve_items_window(query: &ItemsQuery) -> Result<ItemsWindow, SwarmError> {
    validate_after(query.after.as_deref())?;
    let after_text = query.after.as_deref();
    let numeric_after = match after_text {
        // The official `CursorPage` sends the last item's `id`, never a seq.
        Some(value) if value.starts_with("itim_") => None,
        Some(value) => Some(value.parse::<u64>().map_err(|_| {
            SwarmError::invalid_query("after must be a decimal seq or an `itim_` item id")
                .with_details(json!({ "field": "after", "received": value }))
        })?),
        None => None,
    };
    let after = Cursor::reconcile_optional(query.after_seq, numeric_after)?;
    let after_id = after_text
        .filter(|value| value.starts_with("itim_"))
        .map(str::to_owned);
    let limit = query.limit.unwrap_or(ItemsWindow::DEFAULT_LIMIT);
    if limit == 0 || limit > ItemsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query("limit must be within 1..=500")
            .with_details(json!({ "field": "limit", "received": limit })));
    }
    let order = match query.order.as_deref() {
        Some(value) => ItemOrder::parse(value)?,
        // `ItemListParams.order` defaults to `desc`; ascending pages must ask
        // for `order=asc` explicitly.
        None => ItemOrder::Desc,
    };
    Ok(ItemsWindow {
        order,
        after,
        after_id,
        limit,
    })
}

pub fn resolve_sessions_window(query: &SessionsQuery) -> Result<SessionsWindow, SwarmError> {
    let mut after = None;
    let mut limit = None;
    let mut order = None;
    let mut agent_id = None;
    let mut metadata = BTreeMap::new();
    for (name, value) in query {
        match name.as_str() {
            "after" => after = Some(value.clone()),
            "limit" => {
                limit = Some(value.parse::<u32>().map_err(|_| {
                    SwarmError::invalid_query("limit must be a positive integer")
                        .with_details(json!({ "field": "limit", "received": value }))
                })?);
            }
            "order" => order = Some(value.clone()),
            "agent_id" => agent_id = Some(value.clone()),
            "fleet_id" => {
                return Err(SwarmError::unsupported_contract_field(
                    "fleet_id",
                    "fleets_unavailable",
                ))
            }
            other => {
                let Some(key) = other
                    .strip_prefix("metadata[")
                    .and_then(|rest| rest.strip_suffix(']'))
                else {
                    return Err(SwarmError::invalid_query(format!(
                        "unknown query parameter `{other}`"
                    ))
                    .with_details(json!({ "field": other })));
                };
                metadata.insert(key.to_owned(), value.clone());
            }
        }
    }
    if metadata.len() > MAX_METADATA_PAIRS {
        return Err(SwarmError::invalid_query(format!(
            "metadata must have at most {MAX_METADATA_PAIRS} pairs"
        ))
        .with_details(json!({ "field": "metadata" })));
    }
    // The filter is an exact, case-sensitive snapshot identity: no trimming,
    // prefix or case folding. Control characters (including NUL) can never be
    // part of a persisted id and are not bindable text, so they fail before the
    // query reaches a store.
    if let Some(value) = agent_id.as_deref() {
        if value.chars().any(char::is_control) {
            return Err(
                SwarmError::invalid_query("agent_id must not contain control characters")
                    .with_details(json!({ "field": "agent_id" })),
            );
        }
    }
    for (key, value) in &metadata {
        if key.is_empty() || key.chars().count() > MAX_METADATA_KEY_CHARS {
            return Err(SwarmError::invalid_query(format!(
                "metadata keys must be 1..={MAX_METADATA_KEY_CHARS} characters"
            ))
            .with_details(json!({ "field": format!("metadata[{key}]") })));
        }
        if value.chars().count() > MAX_METADATA_VALUE_CHARS {
            return Err(SwarmError::invalid_query(format!(
                "metadata values must be at most {MAX_METADATA_VALUE_CHARS} characters"
            ))
            .with_details(json!({ "field": format!("metadata[{key}]") })));
        }
    }
    let limit = limit.unwrap_or(SessionsWindow::DEFAULT_LIMIT);
    if limit == 0 || limit > SessionsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            SessionsWindow::MAX_LIMIT
        ))
        .with_details(json!({ "field": "limit", "received": limit })));
    }
    let order = match order.as_deref() {
        Some(value) => ItemOrder::parse(value)?,
        None => ItemOrder::Desc,
    };
    Ok(SessionsWindow {
        order,
        after,
        limit,
        agent_id,
        metadata,
    })
}

/// `GET /v1/agents/sessions/{id}/turns` query. The official default is `desc`.
pub fn resolve_turns_window(query: &TurnsQuery) -> Result<TurnsWindow, SwarmError> {
    validate_after(query.after.as_deref())?;
    let limit = query.limit.unwrap_or(TurnsWindow::DEFAULT_LIMIT);
    if limit == 0 || limit > TurnsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            TurnsWindow::MAX_LIMIT
        ))
        .with_details(json!({ "field": "limit", "received": limit })));
    }
    let order = match query.order.as_deref() {
        Some(value) => ItemOrder::parse(value)?,
        None => ItemOrder::Desc,
    };
    Ok(TurnsWindow {
        order,
        after: query.after.clone(),
        limit,
    })
}

/// `GET /v1/agents/sessions/{id}/subagents` query. The official default is
/// `desc`; `after` is a subagent id validated against the session's tree by the
/// service.
pub fn resolve_subagents_window(query: &SubagentsQuery) -> Result<SubagentsWindow, SwarmError> {
    validate_after(query.after.as_deref())?;
    let limit = query.limit.unwrap_or(SubagentsWindow::DEFAULT_LIMIT);
    if limit == 0 || limit > SubagentsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            SubagentsWindow::MAX_LIMIT
        ))
        .with_details(json!({ "field": "limit", "received": limit })));
    }
    let order = match query.order.as_deref() {
        Some(value) => ItemOrder::parse(value)?,
        None => ItemOrder::Desc,
    };
    Ok(SubagentsWindow {
        order,
        after: query.after.clone(),
        limit,
    })
}

/// `GET /v1/agents/sessions/{id}/artifacts` query. The official default order is
/// `desc`; `environment_id` filters against the owning session's environment and
/// an empty value selects sessions without a hosted environment id.
pub fn resolve_artifacts_window(query: &ArtifactsQuery) -> Result<ArtifactsWindow, SwarmError> {
    let mut after = None;
    let mut limit = None;
    let mut order = None;
    let mut environment_id = None;
    for (name, value) in query {
        match name.as_str() {
            "after" => after = Some(value.clone()),
            "limit" => {
                limit = Some(value.parse::<u32>().map_err(|_| {
                    SwarmError::invalid_query("limit must be a positive integer")
                        .with_details(json!({ "field": "limit", "received": value }))
                })?);
            }
            "order" => order = Some(value.clone()),
            "environment_id" => environment_id = Some(value.clone()),
            other => {
                return Err(SwarmError::invalid_query(format!(
                    "unknown query parameter `{other}`"
                ))
                .with_details(json!({ "field": other })));
            }
        }
    }
    validate_after(after.as_deref())?;
    if let Some(value) = environment_id.as_deref() {
        if value.chars().any(char::is_control) {
            return Err(SwarmError::invalid_query(
                "environment_id must not contain control characters",
            )
            .with_details(json!({ "field": "environment_id" })));
        }
    }
    let limit = limit.unwrap_or(ArtifactsWindow::DEFAULT_LIMIT);
    if limit == 0 || limit > ArtifactsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            ArtifactsWindow::MAX_LIMIT
        ))
        .with_details(json!({ "field": "limit", "received": limit })));
    }
    let order = match order.as_deref() {
        Some(value) => ItemOrder::parse(value)?,
        None => ItemOrder::Desc,
    };
    Ok(ArtifactsWindow {
        order,
        after,
        limit,
        environment_id,
    })
}

/// `GET /v1/agents/metrics` query.
///
/// `now_us` supplies the default window end so the rule is testable without a
/// clock. Defaults: the last 24 hours, at most 50 sessions.
pub fn resolve_metrics_window(
    query: &MetricsQuery,
    now_us: i64,
) -> Result<MetricsWindow, SwarmError> {
    let end_time = query.end_time.unwrap_or(now_us);
    let start_time = query
        .start_time
        .unwrap_or_else(|| end_time.saturating_sub(MetricsWindow::DEFAULT_WINDOW_US));
    if start_time > end_time {
        return Err(
            SwarmError::invalid_query("start_time must not be after end_time").with_details(
                json!({
                    "field": "start_time",
                    "start_time": start_time,
                    "end_time": end_time,
                }),
            ),
        );
    }
    let span = end_time.saturating_sub(start_time);
    if span > MetricsWindow::MAX_WINDOW_US {
        return Err(SwarmError::invalid_query(format!(
            "window must be at most {} days",
            MetricsWindow::MAX_WINDOW_US / 86_400_000_000
        ))
        .with_details(json!({
            "field": "start_time",
            "max_window_us": MetricsWindow::MAX_WINDOW_US,
            "received_us": span,
        })));
    }
    let limit = query.limit.unwrap_or(MetricsWindow::DEFAULT_LIMIT);
    if limit == 0 || limit > MetricsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            MetricsWindow::MAX_LIMIT
        ))
        .with_details(json!({ "field": "limit", "received": limit })));
    }
    Ok(MetricsWindow {
        start_time,
        end_time,
        limit,
    })
}

pub fn last_event_id(headers: &HeaderMap) -> Result<Option<u64>, SwarmError> {
    let invalid = || {
        SwarmError::invalid_query("Last-Event-ID must be a decimal sequence number")
            .with_details(json!({ "field": "Last-Event-ID" }))
    };
    let mut resolved = None;
    for value in headers.get_all("last-event-id").iter() {
        let text = value.to_str().map_err(|_| invalid())?.trim();
        if text.is_empty() {
            continue;
        }
        let seq = text.parse::<u64>().map_err(|_| invalid())?;
        resolved = Cursor::reconcile_optional(resolved, Some(seq))?;
    }
    Ok(resolved)
}

pub fn idempotency_key(headers: &HeaderMap) -> Result<Option<String>, SwarmError> {
    let mut keys = headers.get_all("idempotency-key").iter();
    let Some(value) = keys.next() else {
        return Ok(None);
    };
    if keys.next().is_some() {
        return Err(
            SwarmError::invalid_input("Idempotency-Key must occur only once")
                .with_details(json!({ "field": "Idempotency-Key" })),
        );
    }
    let text = value
        .to_str()
        .map_err(|_| SwarmError::invalid_input("Idempotency-Key must be ASCII"))?;
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(text.to_owned()))
}

pub(super) fn resolve_input_id(
    logical_id: &LogicalId,
    headers: &HeaderMap,
) -> Result<Option<String>, SwarmError> {
    Ok(idempotency_key(headers)?.map(|key| {
        if Uuid::parse_str(&key).is_ok() {
            key
        } else {
            input_id_for_key(logical_id, &key)
        }
    }))
}
