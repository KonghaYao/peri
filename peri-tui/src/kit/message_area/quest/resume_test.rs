//! Restored history windows can start with replies whose prompt is older than
//! the initial page. Quest must continue into older history on its own.
use super::*;
use crate::kit::acp_events::{
    BridgeState, acp_events_test::make_fold_test_state, dispatch_and_notify,
};
use crate::kit::acp_types::AcpEventData;
use crate::kit::history_page_consumer::{
    self, WindowConsumerRequest, WindowPagePlacement, WindowRequestContext, WindowSettlement,
};
use crate::kit::history_paging::{
    self, MAX_EMPTY_VIEW_FILL_PAGES, WindowPageCursor, WindowPageItem, WindowPageResponse,
    WindowSubItem,
};
use crate::kit::history_window::{
    HistorySource, HistoryWindow, HistoryWindowConfig, WindowIdentity,
};
use crate::kit::message_area::grid::GridSpec;
use peri_acp_types::history_v2::{DecimalU64, HISTORY_V2_VERSION, HistoryDirection, HistoryLimits};
use serde_json::json;
use serial_test::serial;
use std::time::Instant;

const SESSION: &str = "resume-quest";

fn spawn_isolated(test_name: &str) -> bool {
    if std::env::var_os("PERI_QUEST_RESUME_TEST").is_some() {
        atoms::init_atoms();
        quest::apply_quest_mode_beta(true);
        return false;
    }
    let home = tempfile::tempdir().unwrap();
    let test = format!(
        "{}::{test_name}",
        module_path!().split_once("::").unwrap().1
    );
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("PERI_QUEST_RESUME_TEST", "1")
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{result:?}"
    );
    true
}

fn text_item(session: &str, id: &str, position: u64, role: &str, text: &str) -> WindowPageItem {
    WindowPageItem {
        source: HistorySource::Own,
        entry_id: format!("{session}:{id}"),
        position: Some(position),
        oversize: false,
        sub_items: vec![WindowSubItem {
            position: 0,
            update: json!({
                "sessionUpdate": if role == "user" {
                    "user_message_chunk"
                } else {
                    "agent_message_chunk"
                },
                "content": { "type": "text", "text": text },
                "messageId": id,
            }),
            system_reminder: false,
        }],
        descriptor: None,
        descriptor_only: false,
    }
}

fn response(
    identity: WindowIdentity,
    before_cursor: Option<&str>,
    items: Vec<WindowPageItem>,
) -> WindowPageResponse {
    WindowPageResponse {
        session_id: identity.session_id.clone(),
        identity,
        committed_tail: None,
        checkpoint_id: None,
        read_ticket: "ticket-1".into(),
        before_cursor: before_cursor.map(str::to_owned),
        after_cursor: None,
        items,
        body_descriptors: Vec::new(),
        descriptor_only_items: 0,
        inherited: None,
        inherited_unsupported: false,
        reopen_required: false,
    }
}

fn render_quest_text() -> String {
    let grid = GridSpec::grid_for(78);
    let buffer = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 4);
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_message_area_text() -> String {
    let grid = GridSpec::grid_for(78);
    let chat = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(MessageArea(grid: grid)),
        78,
        60,
        2,
    );
    (0..chat.area.height)
        .map(|y| {
            (0..chat.area.width)
                .map(|x| chat[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct WindowFixture {
    state: BridgeState,
    identity: WindowIdentity,
    rx: tokio::sync::mpsc::UnboundedReceiver<WindowConsumerRequest>,
}

fn configure_v1_history(session: &str) {
    crate::i18n::init(Some("en"));
    atoms::HISTORY_WINDOW_V1.set(true);
    atoms::HISTORY_WINDOW_CAPABLE.set(true);
    atoms::HISTORY_V2_CAPABLE.set(false);
    atoms::ACTIVE_SESSION_ID.set(session.to_owned());
    atoms::ACTIVE_EXECUTION_CWD.set(Some("workspace".to_owned()));
    atoms::SESSION_RESTORING.set(true);
    history_page_consumer::reset_window_paging_state();
}

fn install_paging(identity: &WindowIdentity, window_generation: u64, before_cursor: &str) {
    let handle = atoms::HISTORY_WINDOW_PAGING.state();
    let mut paging = handle.write();
    paging.session_id = identity.session_id.clone();
    paging.identity = Some(identity.clone());
    paging.window_generation = window_generation;
    paging.read_ticket = Some("ticket-1".into());
    paging.before_cursor = Some(before_cursor.into());
    paging.last_request_at = Some(Instant::now());
}

fn open_window_fixture(session: &str, open_items: Vec<WindowPageItem>) -> WindowFixture {
    configure_v1_history(session);
    let mut state = make_fold_test_state();
    state.active_session_id = session.to_owned();
    state.window = HistoryWindow::new(HistoryWindowConfig::enabled());
    let identity = WindowIdentity::new(session, "gen-1", 1, "snap-1");
    let open_context = WindowRequestContext {
        request_id: "resume-open".into(),
        session_id: session.to_owned(),
        identity: WindowIdentity::new(session, "", 0, ""),
        window_generation: 0,
        reserved_bytes: 1024,
        placement: WindowPagePlacement::Tail,
        is_open: true,
        display_generation: state.generation,
        epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        gap: None,
    };
    let open_response = response(identity.clone(), Some("before-1"), open_items);
    dispatch_and_notify(
        &mut state,
        &AcpEventData::HistoryWindowPageLoaded {
            context: Box::new(open_context),
            response: Box::new(open_response),
        },
    );
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    assert!(atoms::HISTORY_WINDOW_TX.set(tx).is_ok());
    install_paging(&identity, state.window.generation(), "before-1");
    WindowFixture {
        state,
        identity,
        rx,
    }
}

/// Settle like the window consumer does, then dispatch the page through the bridge.
/// This commits the response cursor and clears in-flight/pending state after publication.
fn settle_and_dispatch_page(fixture: &mut WindowFixture, page_response: WindowPageResponse) {
    let in_flight = {
        let handle = atoms::HISTORY_WINDOW_PAGING.state();
        let paging = handle.read();
        paging
            .in_flight
            .clone()
            .expect("fill request must be in flight before its response")
    };
    let settlement = history_page_consumer::settle_window_response(&in_flight, &page_response);
    assert!(
        matches!(settlement, WindowSettlement::Accepted(_)),
        "unexpected page settlement: {settlement:?}"
    );
    let previous_generation = atoms::VIEW_MODELS.state().read().generation;
    dispatch_and_notify(
        &mut fixture.state,
        &AcpEventData::HistoryWindowPageLoaded {
            context: Box::new(in_flight.context.clone()),
            response: Box::new(page_response),
        },
    );
    assert!(
        atoms::VIEW_MODELS.state().read().generation != previous_generation,
        "published page advances the snapshot generation so the fill effect reruns"
    );
    let paging = atoms::HISTORY_WINDOW_PAGING.state().read().clone();
    assert!(
        paging.in_flight.is_none(),
        "settled page releases in-flight"
    );
    assert!(
        paging.pending_merge.is_none(),
        "published page finishes merge"
    );
    assert_eq!(
        paging.reserved_bytes, 0,
        "settled page releases reservation"
    );
}

fn expect_before_request(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<WindowConsumerRequest>,
    expected_cursor: &str,
) {
    let request = rx
        .try_recv()
        .unwrap_or_else(|_| panic!("expected fill request for cursor {expected_cursor}"));
    match request {
        WindowConsumerRequest::Page {
            context,
            cursor: WindowPageCursor::Before(cursor),
            ..
        } => {
            assert_eq!(context.session_id, SESSION);
            assert_eq!(cursor, expected_cursor);
        }
        other => panic!("unexpected history request: {other:?}"),
    }
}

#[test]
#[serial]
fn resumed_window_with_only_orphan_replies_loads_older_quest() {
    const TEST: &str = "resumed_window_with_only_orphan_replies_loads_older_quest";
    if spawn_isolated(TEST) {
        return;
    }
    let mut fixture = open_window_fixture(
        SESSION,
        vec![
            text_item(
                SESSION,
                "a1",
                101,
                "assistant",
                "[replay:Qold] orphan reply",
            ),
            text_item(
                SESSION,
                "a2",
                102,
                "assistant",
                "[replay:Qold] latest reply",
            ),
        ],
    );
    assert_eq!(
        fixture.state.committed.len(),
        2,
        "open page must reach the snapshot"
    );

    let screen = render_quest_text();
    assert!(
        !atoms::SESSION_RESTORING.get(),
        "restored window clears restoring"
    );
    assert!(
        screen.contains("Quest") && screen.contains("Chat"),
        "{screen}"
    );
    assert!(
        !screen.contains("orphan reply") && !screen.contains("latest reply"),
        "orphan replies without a visible prompt stay hidden: {screen}"
    );
    expect_before_request(&mut fixture.rx, "before-1");

    let older_response = response(
        fixture.identity.clone(),
        Some("before-2"),
        vec![
            text_item(SESSION, "u1", 99, "user", "[Qold] restored question"),
            text_item(
                SESSION,
                "a3",
                100,
                "assistant",
                "[replay:Qold] restored answer",
            ),
        ],
    );
    settle_and_dispatch_page(&mut fixture, older_response);
    let paging = atoms::HISTORY_WINDOW_PAGING.state().read().clone();
    assert_eq!(
        paging.before_cursor.as_deref(),
        Some("before-2"),
        "older history remains available after full settlement"
    );
    assert!(paging.in_flight.is_none());
    assert!(paging.pending_merge.is_none());
    assert!(
        history_paging::empty_view_fill_pages_used() < MAX_EMPTY_VIEW_FILL_PAGES,
        "fill budget still has room to request again if the stop predicate fails"
    );

    let screen = render_quest_text();
    assert!(screen.contains("restored question"), "{screen}");
    assert!(screen.contains("restored answer"), "{screen}");
    assert!(
        fixture.rx.try_recv().is_err(),
        "a visible quest stops automatic older-history loading even with a cursor available"
    );

    let chat_text = render_message_area_text();
    assert!(
        chat_text.contains("[Qold] restored question"),
        "{chat_text}"
    );
    assert!(
        chat_text.contains("[replay:Qold] restored answer"),
        "Chat keeps the raw persisted markers: {chat_text}"
    );
}

#[test]
#[serial]
fn ordinary_user_message_does_not_stop_older_quest_fill() {
    const TEST: &str = "ordinary_user_message_does_not_stop_older_quest_fill";
    if spawn_isolated(TEST) {
        return;
    }
    let mut fixture = open_window_fixture(
        SESSION,
        vec![
            text_item(SESSION, "u0", 101, "user", "ordinary question"),
            text_item(SESSION, "a0", 102, "assistant", "ordinary answer"),
        ],
    );
    let screen = render_quest_text();
    assert!(
        screen.contains("Quest") && screen.contains("Chat"),
        "{screen}"
    );
    expect_before_request(&mut fixture.rx, "before-1");

    let older_response = response(
        fixture.identity.clone(),
        Some("before-2"),
        vec![
            text_item(SESSION, "u1", 99, "user", "[Qold] restored question"),
            text_item(
                SESSION,
                "a3",
                100,
                "assistant",
                "[replay:Qold] restored answer",
            ),
        ],
    );
    settle_and_dispatch_page(&mut fixture, older_response);
    let paging = atoms::HISTORY_WINDOW_PAGING.state().read().clone();
    assert_eq!(paging.before_cursor.as_deref(), Some("before-2"));

    let screen = render_quest_text();
    assert!(screen.contains("restored question"), "{screen}");
    assert!(screen.contains("restored answer"), "{screen}");
    assert!(
        fixture.rx.try_recv().is_err(),
        "an ordinary user message must not stop fill before a parseable quest root appears"
    );
}

#[test]
#[serial]
fn restoring_placeholder_empty_snapshot_does_not_request() {
    const TEST: &str = "restoring_placeholder_empty_snapshot_does_not_request";
    if spawn_isolated(TEST) {
        return;
    }
    let _ = make_fold_test_state();
    configure_v1_history(SESSION);
    let identity = WindowIdentity::new(SESSION, "gen-1", 1, "snap-1");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    assert!(atoms::HISTORY_WINDOW_TX.set(tx).is_ok());
    install_paging(&identity, 1, "before-1");

    let screen = render_quest_text();
    assert!(
        screen.contains("Quest") && screen.contains("Chat"),
        "{screen}"
    );
    assert!(atoms::SESSION_RESTORING.get());
    assert!(
        rx.try_recv().is_err(),
        "restored placeholder empty snapshot must not request older history"
    );
}

#[test]
#[serial]
fn exhausted_older_cursor_stops_fill() {
    const TEST: &str = "exhausted_older_cursor_stops_fill";
    if spawn_isolated(TEST) {
        return;
    }
    let mut fixture = open_window_fixture(
        SESSION,
        vec![text_item(
            SESSION,
            "a1",
            101,
            "assistant",
            "[replay:Qold] orphan reply",
        )],
    );
    let _ = render_quest_text();
    expect_before_request(&mut fixture.rx, "before-1");

    let older_response = response(
        fixture.identity.clone(),
        None,
        vec![text_item(
            SESSION,
            "a2",
            100,
            "assistant",
            "[replay:Qold] older orphan reply",
        )],
    );
    settle_and_dispatch_page(&mut fixture, older_response);
    let paging = atoms::HISTORY_WINDOW_PAGING.state().read().clone();
    assert!(paging.before_cursor.is_none());
    assert!(paging.in_flight.is_none());
    assert!(paging.pending_merge.is_none());

    let screen = render_quest_text();
    assert!(
        screen.contains("Quest") && screen.contains("Chat"),
        "{screen}"
    );
    assert!(
        fixture.rx.try_recv().is_err(),
        "exhausted older cursor must stop fill and keep the empty view"
    );
    assert_eq!(
        history_paging::empty_view_fill_pages_used(),
        1,
        "a no-op fill request without a cursor must not consume budget"
    );
}

#[test]
#[serial]
fn fill_stops_at_total_page_cap_and_resets_on_window_reset() {
    const TEST: &str = "fill_stops_at_total_page_cap_and_resets_on_window_reset";
    if spawn_isolated(TEST) {
        return;
    }
    let mut fixture = open_window_fixture(
        SESSION,
        vec![text_item(
            SESSION,
            "a0",
            101,
            "assistant",
            "[replay:Qold] orphan reply",
        )],
    );
    for page_index in 0..MAX_EMPTY_VIEW_FILL_PAGES {
        let _ = render_quest_text();
        let expected_cursor = format!("before-{}", page_index + 1);
        expect_before_request(&mut fixture.rx, &expected_cursor);
        let next_cursor = format!("before-{}", page_index + 2);
        let older_response = response(
            fixture.identity.clone(),
            Some(&next_cursor),
            vec![text_item(
                SESSION,
                &format!("orphan-{page_index}"),
                100 - page_index as u64,
                "assistant",
                "[replay:Qold] still orphan",
            )],
        );
        settle_and_dispatch_page(&mut fixture, older_response);
        let paging = atoms::HISTORY_WINDOW_PAGING.state().read().clone();
        assert_eq!(
            paging.before_cursor.as_deref(),
            Some(next_cursor.as_str()),
            "page {page_index} settles with an older cursor still available"
        );
        assert_eq!(history_paging::empty_view_fill_pages_used(), page_index + 1);
    }

    let screen = render_quest_text();
    assert!(
        screen.contains("Quest") && screen.contains("Chat"),
        "empty view remains after fill cap: {screen}"
    );
    assert!(
        fixture.rx.try_recv().is_err(),
        "fill must stop at MAX_EMPTY_VIEW_FILL_PAGES even with a cursor available"
    );
    let paging = atoms::HISTORY_WINDOW_PAGING.state().read().clone();
    assert!(paging.before_cursor.is_some());
    assert!(paging.in_flight.is_none());
    assert!(paging.pending_merge.is_none());
    assert_eq!(
        history_paging::empty_view_fill_pages_used(),
        MAX_EMPTY_VIEW_FILL_PAGES
    );

    // Window reset clears the budget and allows a new lifecycle to fill again.
    history_page_consumer::reset_window_paging_state();
    assert_eq!(history_paging::empty_view_fill_pages_used(), 0);
    install_paging(
        &fixture.identity,
        fixture.state.window.generation(),
        "after-reset",
    );
    assert!(history_paging::request_older_page_for_fill());
    expect_before_request(&mut fixture.rx, "after-reset");
    assert_eq!(history_paging::empty_view_fill_pages_used(), 1);

    // Session-boundary browsing reset clears the shared budget too.
    history_paging::reset_browsing_state();
    assert_eq!(history_paging::empty_view_fill_pages_used(), 0);
}

#[test]
#[serial]
fn fill_routes_to_v2_and_legacy_history_page_requests() {
    const TEST: &str = "fill_routes_to_v2_and_legacy_history_page_requests";
    if spawn_isolated(TEST) {
        return;
    }
    let _ = make_fold_test_state();
    atoms::HISTORY_WINDOW_V1.set(false);
    atoms::HISTORY_WINDOW_CAPABLE.set(false);
    atoms::HISTORY_V2_CAPABLE.set(true);
    atoms::HISTORY_V2_LIMITS.set(HistoryLimits::default());
    atoms::HISTORY_V2_STATE.set(crate::kit::history_v2::HistoryV2State::default());
    let (v2_tx, mut v2_rx) = tokio::sync::mpsc::unbounded_channel();
    *atoms::HISTORY_V2_TX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(v2_tx);
    crate::kit::history_v2::consumer::seed_request_key(DecimalU64::new(3));

    let initial = json!({
        "_meta": {
            "peri.history": {
                "version": HISTORY_V2_VERSION,
                "kind": "initial",
                "requestKey": "1",
                "executionReady": true,
                "runtimeGeneration": "runtime-9",
                "deliveryId": "delivery-51",
                "liveBoundary": {"streamId": "live-7", "afterSeq": "120"},
                "page": {
                    "version": HISTORY_V2_VERSION,
                    "kind": "window",
                    "sessionId": "v2-session",
                    "windowId": "w1",
                    "snapshotToken": "snapshot-1",
                    "historyRevision": "17",
                    "committedTail": "19",
                    "projectionVersion": 1,
                    "readTicket": "ticket-1",
                    "beforeCursor": "v2-before",
                    "afterCursor": "after-1",
                    "items": [{
                        "entryId": "v2-session:e1",
                        "source": {"kind": "own"},
                        "contentVersion": "1",
                        "durability": {"state": "sealed", "origin": "live", "finalItemSeq": "3"},
                        "order": {"region": "own", "ordinal": "5"},
                        "subItems": [{
                            "kind": "text",
                            "subItemId": "v2-session:e1:0",
                            "role": "assistant",
                            "text": "[replay:Qold] v2 orphan"
                        }]
                    }],
                    "coverage": {
                        "kind": "interval",
                        "from": {"kind": "head"},
                        "to": {"kind": "tail"}
                    },
                    "progress": {"reason": "complete", "scannedEntries": 1, "consumedEntries": 1}
                }
            }
        }
    });
    let v2_state = crate::kit::history_v2::initial::admit_load_response(
        &initial,
        "v2-session",
        DecimalU64::new(1),
        &HistoryLimits::default(),
    )
    .expect("V2 initial admitted");
    atoms::HISTORY_V2_STATE.set(v2_state);
    history_paging::reset_browsing_state();

    assert!(history_paging::request_older_page_for_fill());
    let v2_request = v2_rx.try_recv().expect("V2 fill page enqueued");
    let crate::kit::history_v2::outbound::OutboundCommand::Request(
        crate::kit::history_v2::consumer::HistoryV2ConsumerRequest::Page(request),
    ) = v2_request
    else {
        panic!("expected V2 page request");
    };
    assert_eq!(request.context.session_id, "v2-session");
    assert_eq!(request.direction, HistoryDirection::Before);
    assert_eq!(request.cursor, "v2-before");
    assert_eq!(history_paging::empty_view_fill_pages_used(), 1);

    // Session/window V2 reset clears the shared budget.
    crate::kit::history_v2::reset_state();
    assert_eq!(history_paging::empty_view_fill_pages_used(), 0);
    atoms::HISTORY_V2_CAPABLE.set(false);
    *atoms::HISTORY_V2_TX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    crate::kit::history_v2::consumer::reset_consumer_state();
    history_paging::reset_browsing_state();
    history_page_consumer::reset_window_paging_state();

    // No V2/window path: fill uses the legacy history page channel.
    let (page_tx, mut page_rx) = tokio::sync::mpsc::unbounded_channel();
    assert!(atoms::HISTORY_PAGES_TX.set(page_tx).is_ok());
    {
        let handle = atoms::HISTORY_PAGING.state();
        let mut paging = handle.write();
        paging.session_id = "legacy-session".into();
        paging.snapshot_token = Some("legacy-snap".into());
        paging.next_cursor = Some("legacy-before".into());
        paging.last_request_at = Some(Instant::now());
        paging.in_flight = None;
    }
    assert!(history_paging::request_older_page_for_fill());
    let request = page_rx.try_recv().expect("legacy fill page enqueued");
    assert_eq!(request.session_id, "legacy-session");
    assert_eq!(request.snapshot_token, "legacy-snap");
    assert_eq!(request.cursor, "legacy-before");
    assert_eq!(request.limit, history_paging::PAGE_LIMIT);
    assert_eq!(history_paging::empty_view_fill_pages_used(), 1);
}
