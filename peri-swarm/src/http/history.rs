//! Scoped history uses public item IDs. Only the session-wide items endpoint
//! accepts Peri's raw sequence cursors.

use axum::extract::State;
use axum::http::Uri;
use axum::response::{IntoResponse, Response};
use axum::Json;

use super::error::Path;
use super::{request, AppState};
use crate::domain::{
    HistoryPage, HistoryQuery, LogicalId, SubagentQuery, SwarmError, MAX_RESOURCE_LIMIT,
};

async fn read(state: &AppState, id: &str, query: HistoryQuery) -> Result<Response, SwarmError> {
    let id = LogicalId::parse(id)?;
    Ok(match state.service().read_history(&id, query).await? {
        HistoryPage::Items(page) => Json(page).into_response(),
        HistoryPage::Turns(page) => Json(page).into_response(),
        HistoryPage::Turn(turn) => Json(turn).into_response(),
    })
}

pub(super) async fn turn_items(
    State(state): State<AppState>,
    Path((id, turn_id)): Path<(String, String)>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let window = request::resource_window(&uri, MAX_RESOURCE_LIMIT)?;
    read(&state, &id, HistoryQuery::RootTurnItems { turn_id, window }).await
}

pub(super) async fn subagent_items(
    State(state): State<AppState>,
    Path((id, subagent_id)): Path<(String, String)>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let window = request::resource_window(&uri, MAX_RESOURCE_LIMIT)?;
    let query = SubagentQuery::Items {
        turn_id: None,
        window,
    };
    read(&state, &id, HistoryQuery::Subagent { subagent_id, query }).await
}

pub(super) async fn subagent_turns(
    State(state): State<AppState>,
    Path((id, subagent_id)): Path<(String, String)>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let query = SubagentQuery::Turns(request::resource_window(&uri, MAX_RESOURCE_LIMIT)?);
    read(&state, &id, HistoryQuery::Subagent { subagent_id, query }).await
}

pub(super) async fn subagent_turn(
    State(state): State<AppState>,
    Path((id, subagent_id, turn_id)): Path<(String, String, String)>,
) -> Result<Response, SwarmError> {
    let query = SubagentQuery::Turn(turn_id);
    read(&state, &id, HistoryQuery::Subagent { subagent_id, query }).await
}

pub(super) async fn subagent_turn_items(
    State(state): State<AppState>,
    Path((id, subagent_id, turn_id)): Path<(String, String, String)>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let window = request::resource_window(&uri, MAX_RESOURCE_LIMIT)?;
    let query = SubagentQuery::Items {
        turn_id: Some(turn_id),
        window,
    };
    read(&state, &id, HistoryQuery::Subagent { subagent_id, query }).await
}
