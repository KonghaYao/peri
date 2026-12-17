//! 主视口独立显示最后一条输出。
use serial_test::serial;

use super::grid::GridSpec;
use crate::kit::atoms::{
    ACP_STATE, ACTIVE_SESSION_ID, COORDINATOR_ACTIVE, SESSION_RESTORING, VIEW_MODELS,
    ViewModelsSnapshot,
};
use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiRenderUnit};

fn use_english() {
    crate::i18n::init(Some("en"));
}

#[test]
#[serial]
fn mounted_message_area_keeps_latest_output_and_status_in_follow_view() {
    crate::kit::atoms::init_atoms();
    use_english();
    struct SavedAtoms {
        session: String,
        vms: ViewModelsSnapshot,
        acp: crate::kit::atoms::AcpStateSnapshot,
        coordinator: bool,
        restoring: bool,
    }
    let saved = SavedAtoms {
        session: ACTIVE_SESSION_ID.state().read().clone(),
        vms: VIEW_MODELS.state().read().clone(),
        acp: ACP_STATE.state().read().clone(),
        coordinator: COORDINATOR_ACTIVE.get(),
        restoring: SESSION_RESTORING.get(),
    };
    struct RestoreOnDrop(SavedAtoms);
    impl Drop for RestoreOnDrop {
        fn drop(&mut self) {
            *ACTIVE_SESSION_ID.state().write() = self.0.session.clone();
            *VIEW_MODELS.state().write() = self.0.vms.clone();
            *ACP_STATE.state().write() = self.0.acp.clone();
            COORDINATOR_ACTIVE.set(self.0.coordinator);
            SESSION_RESTORING.set(self.0.restoring);
        }
    }
    let _restore = RestoreOnDrop(saved);

    *ACTIVE_SESSION_ID.state().write() = "board-follow-test".to_string();
    let mut acp = ACP_STATE.state().read().clone();
    acp.is_loading = true;
    *ACP_STATE.state().write() = acp;
    COORDINATOR_ACTIVE.set(true);
    SESSION_RESTORING.set(false);

    let mut text = String::from("```text\n");
    for index in 0..30 {
        text.push_str(&format!("line-{index}\n"));
    }
    text.push_str("assistant-latest\n```");
    let bubble = TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            started_at: None,
            duration_ms: None,
            text,
            reasoning: None,
            message_id: Some("board-follow-test".to_string()),
            content_hash: 13,
        }
        .into(),
    );
    *VIEW_MODELS.state().write() = ViewModelsSnapshot {
        generation: 1,
        items: vec![bubble].into(),
    };

    let grid = GridSpec::grid_for(80);
    let buffer = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(super::MessageArea(grid: grid)),
        80,
        20,
        5,
    );
    let rows: Vec<String> = (0..buffer.area.height)
        .map(|row| {
            (0..buffer.area.width)
                .map(|column| buffer[(column, row)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect();
    let joined = rows.join("\n");
    assert!(
        joined.contains("assistant-latest"),
        "跟随视口必须显示最新 assistant 输出: {joined:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("s)") || row.contains("s ·")),
        "跟随视口必须保留 loading 状态行: {joined:?}"
    );
}
