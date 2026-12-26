//! A bounded history request crosses the scheduling boundary once. Only the
//! requested public page leaves the executor, never a whole child transcript.

use serde::{Deserialize, Serialize};

use super::{official_item::OfficialItemPage, OfficialTurn, ResourceWindow, TurnPage};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum HistoryQuery {
    RootTurnItems {
        turn_id: String,
        window: ResourceWindow,
    },
    Subagent {
        subagent_id: String,
        query: SubagentQuery,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SubagentQuery {
    Items {
        turn_id: Option<String>,
        window: ResourceWindow,
    },
    Turns(ResourceWindow),
    Turn(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum HistoryPage {
    Items(OfficialItemPage),
    Turns(TurnPage),
    Turn(Box<OfficialTurn>),
}

impl HistoryQuery {
    pub(crate) fn resource(&self) -> &'static str {
        match self {
            Self::RootTurnItems { .. } => "sessions.turns.items",
            Self::Subagent { query, .. } => match query {
                SubagentQuery::Items { turn_id: None, .. } => "sessions.subagents.items",
                SubagentQuery::Items {
                    turn_id: Some(_), ..
                } => "sessions.subagents.turns.items",
                SubagentQuery::Turns(_) | SubagentQuery::Turn(_) => "sessions.subagents.turns",
            },
        }
    }
}
