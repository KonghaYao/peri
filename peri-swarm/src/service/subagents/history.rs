//! Project child conversations from their own transcript. The store supplies
//! one current lifecycle status per child. It has no per-run usage ledger.

use serde_json::json;

use crate::domain::official_item::{
    MessagePhase, MessageRole, OfficialItemPage, OfficialSessionItem, OutputItemStatus,
};
use crate::domain::{
    turn_id_for_item, ErrorCode, ErrorKind, ItemOrder, OfficialContent, OfficialTurn,
    ResourceWindow, SwarmError, TurnPage, TurnStatus, MAX_RESOURCE_LIMIT,
};

pub(crate) enum ChildMessage {
    Prompt {
        id: String,
        started_at: Option<i64>,
        text: String,
    },
    Assistant {
        id: String,
        text: String,
        has_tools: bool,
    },
}

struct ChildTurn {
    id: String,
    started_at: Option<i64>,
    completed_at: Option<i64>,
    status: Option<TurnStatus>,
    items: Vec<OfficialSessionItem>,
}

impl ChildTurn {
    fn created_at(&self, opened_at: i64) -> i64 {
        self.started_at.or(self.completed_at).unwrap_or(opened_at)
    }
}

pub(crate) struct SubagentHistory {
    logical_id: String,
    child_id: String,
    opened_at: i64,
    turns: Vec<ChildTurn>,
}

impl SubagentHistory {
    pub(crate) fn project(
        logical_id: &str,
        child_id: &str,
        opened_at: i64,
        status: TurnStatus,
        closed_at: Option<i64>,
        messages: Vec<ChildMessage>,
    ) -> Result<Self, SwarmError> {
        let item_id = |id: &str| format!("itim_sub_{child_id}_{id}");
        let mut turns = Vec::<ChildTurn>::new();
        for message in messages {
            match message {
                ChildMessage::Prompt {
                    id,
                    started_at,
                    text,
                } => {
                    let id = item_id(&id);
                    let turn_id = turn_id_for_item(&id);
                    let prompt = OfficialSessionItem::Message {
                        id: Some(id),
                        role: MessageRole::User,
                        status: OutputItemStatus::Completed,
                        phase: None,
                        content: vec![OfficialContent::InputText { text }],
                        turn_id: turn_id.clone(),
                    };
                    turns.push(ChildTurn {
                        id: turn_id,
                        started_at,
                        completed_at: None,
                        status: None,
                        items: vec![prompt],
                    });
                }
                ChildMessage::Assistant {
                    id,
                    text,
                    has_tools,
                } => {
                    let Some(turn) = turns.last_mut() else {
                        return Err(missing_evidence("subagent output has no recorded prompt"));
                    };
                    // A subsequent prompt proves a boundary. A final text
                    // answer is required to represent a prior turn as answered.
                    turn.status =
                        (!has_tools && !text.trim().is_empty()).then_some(TurnStatus::Completed);
                    if !text.is_empty() {
                        turn.items.push(OfficialSessionItem::Message {
                            id: Some(item_id(&id)),
                            role: MessageRole::Assistant,
                            status: OutputItemStatus::Completed,
                            phase: Some(MessagePhase::Commentary),
                            content: vec![OfficialContent::OutputText { text }],
                            turn_id: turn.id.clone(),
                        });
                    }
                }
            }
        }
        let total = turns.len();
        for (index, turn) in turns.iter_mut().enumerate() {
            let answered = turn.status == Some(TurnStatus::Completed);
            if index + 1 == total {
                turn.status = Some(status);
                turn.completed_at = closed_at;
            }
            if answered && turn.status == Some(TurnStatus::Completed) {
                if let Some(OfficialSessionItem::Message {
                    role: MessageRole::Assistant,
                    phase,
                    ..
                }) = turn.items.last_mut()
                {
                    *phase = Some(MessagePhase::FinalAnswer);
                }
            }
        }
        Ok(Self {
            logical_id: logical_id.to_owned(),
            child_id: child_id.to_owned(),
            opened_at,
            turns,
        })
    }

    fn find(&self, turn_id: &str) -> Result<&ChildTurn, SwarmError> {
        self.turns
            .iter()
            .find(|turn| turn.id == turn_id)
            .ok_or_else(|| {
                SwarmError::new(
                    ErrorKind::NotFound,
                    ErrorCode::UnknownAgent,
                    "unknown turn for this subagent",
                )
                .with_details(json!({
                    "logicalId": self.logical_id, "subagentId": self.child_id, "turnId": turn_id,
                }))
            })
    }

    fn official(&self, turn: &ChildTurn) -> Result<OfficialTurn, SwarmError> {
        let status = turn.status.ok_or_else(|| {
            missing_evidence("prior subagent turn has no recorded final answer or terminal status")
        })?;
        let mut public = OfficialTurn::new(
            &self.logical_id,
            &turn.id,
            status,
            turn.created_at(self.opened_at),
            turn.completed_at,
        );
        public.started_at = turn.started_at;
        public.agent_id = self.child_id.clone();
        public.subagent_id = Some(self.child_id.clone());
        Ok(public)
    }

    pub(crate) fn turn(&self, turn_id: &str) -> Result<OfficialTurn, SwarmError> {
        self.official(self.find(turn_id)?)
    }

    pub(crate) fn turns(&self, window: &ResourceWindow) -> Result<TurnPage, SwarmError> {
        let mut turns = self.turns.iter().collect::<Vec<_>>();
        turns.sort_by_key(|turn| (turn.created_at(self.opened_at), &turn.id));
        let page = select(turns, window, |turn| Some(&turn.id))?;
        let has_more = page.len() > window.limit as usize;
        let data = page
            .into_iter()
            .take(window.limit as usize)
            .map(|turn| self.official(turn))
            .collect::<Result<Vec<_>, _>>()?;
        let next = has_more
            .then(|| data.last().map(|turn| turn.id.clone()))
            .flatten();
        Ok(TurnPage::new(data, has_more, next))
    }

    pub(crate) fn items(
        &self,
        turn_id: Option<&str>,
        window: &ResourceWindow,
    ) -> Result<OfficialItemPage, SwarmError> {
        let turns = match turn_id {
            Some(id) => std::slice::from_ref(self.find(id)?),
            None => self.turns.as_slice(),
        };
        let items = turns.iter().flat_map(|turn| &turn.items).collect();
        let page = select(items, window, OfficialSessionItem::id)?;
        Ok(OfficialItemPage::from_rows(
            page.into_iter().cloned().collect(),
            window.limit as usize,
        ))
    }
}

fn missing_evidence(message: &str) -> SwarmError {
    SwarmError::new(
        ErrorKind::Unprocessable,
        ErrorCode::UnsupportedContract,
        message,
    )
    .with_details(json!({"resource": "sessions.subagents.turns"}))
}

// Resolve an exclusive cursor only within the selected child or turn.
fn select<'a, T>(
    mut rows: Vec<&'a T>,
    window: &ResourceWindow,
    id: impl Fn(&T) -> Option<&str>,
) -> Result<Vec<&'a T>, SwarmError> {
    if !(1..=MAX_RESOURCE_LIMIT).contains(&window.limit) {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={MAX_RESOURCE_LIMIT}"
        ))
        .with_details(json!({"field": "limit"})));
    }
    if window.order == ItemOrder::Desc {
        rows.reverse();
    }
    if let Some(cursor) = window.after.as_deref() {
        let index = rows
            .iter()
            .position(|row| id(row) == Some(cursor))
            .ok_or_else(|| {
                SwarmError::invalid_query("after must identify a member of the requested history")
                    .with_details(json!({"field": "after"}))
            })?;
        rows.drain(..=index);
    }
    rows.truncate(window.fetch_limit() as usize);
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(id: &str, started_at: Option<i64>) -> ChildMessage {
        ChildMessage::Prompt {
            id: id.to_owned(),
            started_at,
            text: format!("task {id}"),
        }
    }

    #[test]
    fn an_unresolved_prior_run_does_not_inherit_the_current_outcome() {
        let history = SubagentHistory::project(
            "owner",
            "child",
            2,
            TurnStatus::Failed,
            Some(9),
            vec![
                prompt("one", Some(3)),
                ChildMessage::Assistant {
                    id: "message".to_owned(),
                    text: "checking".to_owned(),
                    has_tools: true,
                },
                prompt("two", Some(8)),
            ],
        )
        .unwrap();
        let mut query = ResourceWindow {
            order: ItemOrder::Desc,
            after: None,
            limit: 1,
        };
        let latest = history.turns(&query).unwrap();
        assert!(latest.has_more);
        assert_eq!(latest.data[0].status, "failed");
        assert_eq!(latest.data[0].completed_at, Some(9));
        assert!(latest.data[0].error.is_none());
        query.after = latest.next_cursor;
        let error = history.turns(&query).expect_err("previous outcome unknown");
        assert_eq!(error.kind(), ErrorKind::Unprocessable);
        let items = history.items(None, &ResourceWindow::desc(10)).unwrap();
        let prior = items.data[1].turn_id();
        let prior_items = history
            .items(Some(prior), &ResourceWindow::desc(10))
            .unwrap();
        assert_eq!(prior_items.data.len(), 2);
        assert_eq!(
            history.turn(prior).unwrap_err().kind(),
            ErrorKind::Unprocessable
        );
    }

    #[test]
    fn unknown_start_uses_completion_or_open_time_without_inventing_a_start() {
        for (status, closed, created) in [
            (TurnStatus::InProgress, None, 7),
            (TurnStatus::Cancelled, Some(10), 10),
        ] {
            let history = SubagentHistory::project(
                "owner",
                "child",
                7,
                status,
                closed,
                vec![prompt("one", None)],
            )
            .unwrap();
            let page = history
                .turns(&ResourceWindow {
                    order: ItemOrder::Asc,
                    after: None,
                    limit: 1,
                })
                .unwrap();
            assert_eq!(page.data[0].created_at, created);
            assert_eq!(page.data[0].started_at, None);
            assert_eq!(page.data[0].status, status.as_str());
        }
    }
}
