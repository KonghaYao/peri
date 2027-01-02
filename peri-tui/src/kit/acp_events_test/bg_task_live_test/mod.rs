use super::BridgeState;
use super::CurrentTurn;
use super::SessionPhase;

use crate::kit::acp_types::{AcpEventData, BgTaskSnapshotSource};

use crate::kit::tui_render_unit::TuiRenderUnit;
use serial_test::serial;

use super::make_fold_test_state;
use crate::kit::acp_events::dispatch_and_notify;

mod event_stream;
mod live_activity;
mod occurrence;
mod replay;

struct RestoreSnapshotAtoms {
    tasks: Vec<crate::kit::acp_types::BgTaskEntry>,
    display: Vec<crate::kit::atoms::BgDisplayEntry>,
    live: std::collections::HashMap<String, crate::kit::atoms::BgLiveDetail>,
    identity: std::collections::HashMap<String, crate::kit::atoms::BgTaskIdentity>,
    agent_ids: std::collections::HashSet<String>,
    revision: Option<u64>,
}

impl RestoreSnapshotAtoms {
    fn empty() -> Self {
        crate::kit::atoms::init_atoms();
        let saved = Self {
            tasks: crate::kit::atoms::BG_TASKS.state().read().clone(),
            display: BG_DISPLAY.state().read().clone(),
            live: BG_LIVE_DETAIL.state().read().clone(),
            identity: crate::kit::atoms::BG_TASK_IDENTITY.state().read().clone(),
            agent_ids: crate::kit::atoms::BG_AGENT_IDS.state().read().clone(),
            revision: *BG_TASK_REVISION.state().read(),
        };
        crate::kit::atoms::BG_TASKS.state().write().clear();
        BG_DISPLAY.state().write().clear();
        BG_LIVE_DETAIL.state().write().clear();
        crate::kit::atoms::BG_TASK_IDENTITY.state().write().clear();
        crate::kit::atoms::BG_AGENT_IDS.state().write().clear();
        BG_TASK_REVISION.set(None);
        saved
    }
}

impl Drop for RestoreSnapshotAtoms {
    fn drop(&mut self) {
        crate::kit::atoms::BG_TASKS.set(self.tasks.clone());
        BG_DISPLAY.set(self.display.clone());
        BG_LIVE_DETAIL.set(self.live.clone());
        crate::kit::atoms::BG_TASK_IDENTITY.set(self.identity.clone());
        crate::kit::atoms::BG_AGENT_IDS.set(self.agent_ids.clone());
        BG_TASK_REVISION.set(self.revision);
    }
}

#[must_use]
fn make_state() -> BridgeState {
    BridgeState {
        child_runs: Default::default(),
        variant: 0,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase: SessionPhase::Idle,
        popup_kind: None,
        generation: 0,
        active_session_id: String::new(),
        compact_just_completed: false,
        last_submitted_text: None,
        last_pushed_text_len: 0,
        last_pushed_reasoning_len: 0,
        last_successful_todos: None,
        todo_baseline_sequence: None,
        next_todo_sequence: 0,
        todo_call_inputs: std::collections::HashMap::new(),
        turn_generation: 0,
        last_prompt_generation: 0,
        current_request_id: None,
        pending_cache_usage: None,
        cache_coverage_warned: false,
        publication_intent: Default::default(),
        folded_history: Default::default(),
        window: Default::default(),
    }
}

use crate::kit::atoms::BG_DISPLAY;

use crate::kit::atoms::BG_LIVE_DETAIL;

use crate::kit::atoms::BG_TASK_REVISION;

use crate::kit::atoms::BgLiveStatus;

use crate::kit::stream_data::TuiTextChunk;

use crate::kit::stream_data::TuiToolEnded;

use crate::kit::stream_data::TuiToolStarted;

use crate::kit::atoms::{ACP_STATE, VIEW_MODELS, ViewModelsSnapshot};
