use super::*;
use crate::kit::acp_types::PendingInteraction;
use crate::kit::atoms::{POPUP_KIND, PopupKind};
use peri_acp_types::event_data::HitlPending;
use ratatui_kit::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui_kit::ratatui::layout::Rect;
use serial_test::serial;
use tokio::sync::mpsc::{error::TryRecvError, unbounded_channel};

struct Restore {
    pending: Option<PendingInteraction<HitlPending>>,
    popup: Option<PopupKind>,
}

impl Restore {
    fn capture() -> Self {
        Self {
            pending: HITL_PENDING.state().read().clone(),
            popup: *POPUP_KIND.state().read(),
        }
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        *HITL_PENDING.state().write() = self.pending.take();
        *POPUP_KIND.state().write() = self.popup;
    }
}

fn publish(token: u64) -> (InteractionOwner, String) {
    // The transport id can be reused across requests. Only the owner distinguishes them.
    let owner = InteractionOwner {
        token,
        ..Default::default()
    };
    let id = String::from("\"reused\"");
    *HITL_PENDING.state().write() = Some(PendingInteraction {
        owner: owner.clone(),
        request_id_json: id.clone(),
        payload: HitlPending {
            tool_name: "Read".into(),
            tool_input: serde_json::Value::Null,
            batch: None,
        },
    });
    crate::kit::popup_overlay::open_popup(PopupKind::Hitl);
    (owner, id)
}

fn assert_pending(owner: &InteractionOwner) {
    assert_eq!(*POPUP_KIND.state().read(), Some(PopupKind::Hitl));
    assert_eq!(
        HITL_PENDING.state().read().as_ref().map(|p| &p.owner),
        Some(owner)
    );
}

fn click(x: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: 6,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
#[serial]
fn hitl_enter_and_inside_click_approve_escape_rejects_once() {
    let _restore = Restore::capture();
    let dialog = Dialog::for_frame(Some(Rect::new(8, 4, 30, 8)));
    let (tx, mut rx) = unbounded_channel();
    for (event, approve) in [
        (Event::Key(KeyEvent::from(KeyCode::Enter)), true),
        (click(8), true),
        (Event::Key(KeyEvent::from(KeyCode::Esc)), false),
    ] {
        let shown = publish(1);
        let result = handle_hitl_event(&event, &dialog, Some(&shown), Some(&tx));
        assert!(matches!(result, EventResult::Consumed));
        let (owner, id) = match rx.try_recv().expect("the popup must queue one decision") {
            HitlResponseAction::Approve {
                owner,
                request_id_str,
            } if approve => (owner, request_id_str),
            HitlResponseAction::Reject {
                owner,
                request_id_str,
            } if !approve => (owner, request_id_str),
            other => panic!("unexpected decision {other:?}"),
        };
        assert_eq!((owner, id), shown);
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        assert!(HITL_PENDING.state().read().is_none());
        assert!(POPUP_KIND.state().read().is_none());
    }
}

#[test]
#[serial]
fn hitl_decision_uses_displayed_owner_and_preserves_new_popup_with_same_wire_id() {
    let _restore = Restore::capture();
    let dialog = Dialog::for_frame(None);
    let (tx, mut rx) = unbounded_channel();
    let shown = publish(1);
    let current = publish(2);
    let event = Event::Key(KeyEvent::from(KeyCode::Esc));
    let result = handle_hitl_event(&event, &dialog, Some(&shown), Some(&tx));
    assert!(matches!(result, EventResult::Consumed));
    let Ok(HitlResponseAction::Reject {
        owner,
        request_id_str,
    }) = rx.try_recv()
    else {
        panic!("the displayed request should receive the rejection")
    };
    assert_eq!((owner, request_id_str), shown);
    assert_pending(&current.0);
}

#[test]
#[serial]
fn hitl_outside_click_ignores_and_inside_click_dismisses_even_on_a_closed_channel() {
    let _restore = Restore::capture();
    let dialog = Dialog::for_frame(Some(Rect::new(8, 4, 30, 8)));
    let (tx, mut rx) = unbounded_channel();
    let shown = publish(1);
    let result = handle_hitl_event(&click(7), &dialog, Some(&shown), Some(&tx));
    assert!(matches!(result, EventResult::Ignored));
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    assert_pending(&shown.0);
    drop(rx);
    let result = handle_hitl_event(&click(8), &dialog, Some(&shown), Some(&tx));
    assert!(matches!(result, EventResult::Consumed));
    assert!(HITL_PENDING.state().read().is_none());
    assert!(POPUP_KIND.state().read().is_none());
}
