use super::*;
use crate::kit::atoms::{self, ViewModelsSnapshot};
use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiRenderUnit, TuiUserBubble};

fn user(text: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text.to_owned()))
}

fn assistant(text: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(
        TuiAssistantBubble {
            text: text.to_owned(),
            reasoning: None,
            message_id: None,
            started_at: None,
            duration_ms: None,
            content_hash: 0,
        }
        .into(),
    )
}

fn snapshot(items: Vec<TuiRenderUnit>) -> ViewModelsSnapshot {
    ViewModelsSnapshot {
        items: im::Vector::from(items),
        generation: 1,
    }
}

fn request(session: &str, quest: bool) -> QuestRequestMode {
    QuestRequestMode {
        session: session.to_owned(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
        quest,
    }
}

fn isolated(name: &str, scenario: fn()) {
    const CASE: &str = "PERI_QUEST_HISTORY_CASE";
    if std::env::var(CASE).as_deref() == Ok(name) {
        atoms::init_atoms();
        scenario();
        return;
    }
    let home = tempfile::tempdir().expect("临时 HOME");
    let (_, module) = module_path!().split_once("::").expect("测试模块路径");
    let test = format!("{module}::{name}");
    let child = std::process::Command::new(std::env::current_exe().expect("当前测试程序"))
        .args(["--exact", &test, "--nocapture"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env(CASE, name)
        .output()
        .expect("应运行独立子进程");
    assert!(
        child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
        "未成功执行 {test}: {child:?}"
    );
}

fn v2_item(id: &str, ordinal: u64, role: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "entryId": format!("s1:{id}"),
        "source": {"kind": "own"},
        "contentVersion": "1",
        "durability": {"state": "sealed", "origin": "live", "finalItemSeq": "3"},
        "order": {"region": "own", "ordinal": ordinal.to_string()},
        "subItems": [{
            "kind": "text",
            "subItemId": format!("s1:{id}:0"),
            "role": role,
            "text": text,
        }],
    })
}

fn v2_state(
    session: &str,
    before_cursor: Option<&str>,
    after_cursor: Option<&str>,
    items: Vec<serde_json::Value>,
) -> crate::kit::history_v2::HistoryV2State {
    use peri_acp_types::history_v2::{DecimalU64, HISTORY_V2_VERSION, HistoryLimits};
    let value = serde_json::json!({
        "_meta": {
            "peri.history": {
                "version": HISTORY_V2_VERSION,
                "kind": "initial",
                "requestKey": "1",
                "executionReady": true,
                "runtimeGeneration": "runtime-1",
                "deliveryId": "delivery-1",
                "liveBoundary": {"streamId": "live-1", "afterSeq": "1"},
                "page": {
                    "version": HISTORY_V2_VERSION,
                    "kind": "window",
                    "sessionId": session,
                    "windowId": "w1",
                    "snapshotToken": "snap-1",
                    "historyRevision": "2",
                    "committedTail": null,
                    "projectionVersion": 1,
                    "readTicket": "ticket-1",
                    "beforeCursor": before_cursor,
                    "afterCursor": after_cursor,
                    "items": items,
                    "coverage": {
                        "kind": "interval",
                        "from": {"kind": "head"},
                        "to": {"kind": "tail"},
                    },
                    "progress": {
                        "reason": "complete",
                        "scannedEntries": 1,
                        "consumedEntries": 1,
                    },
                }
            }
        }
    });
    crate::kit::history_v2::initial::admit_load_response(
        &value,
        session,
        DecimalU64::new(1),
        &HistoryLimits::default(),
    )
    .expect("V2 initial admits")
}

fn v2_page_response(
    session: &str,
    before_cursor: Option<&str>,
    id: &str,
    ordinal: u64,
) -> serde_json::Value {
    serde_json::json!({
        "version": peri_acp_types::history_v2::HISTORY_V2_VERSION,
        "kind": "window",
        "sessionId": session,
        "windowId": "w1",
        "snapshotToken": "snap-1",
        "historyRevision": "2",
        "committedTail": null,
        "projectionVersion": 1,
        "readTicket": "ticket-1",
        "beforeCursor": before_cursor,
        "afterCursor": null,
        "items": [v2_item(id, ordinal, "assistant", "更早回答")],
        "coverage": {
            "kind": "interval",
            "from": {"kind": "head"},
            "to": {"kind": "tail"},
        },
        "progress": {
            "reason": "complete",
            "scannedEntries": 1,
            "consumedEntries": 1,
        },
    })
}

fn progress_events() -> (
    tokio::sync::mpsc::UnboundedReceiver<crate::kit::acp_types::AcpEventWithEpoch>,
    tokio::sync::mpsc::UnboundedSender<crate::kit::acp_types::AcpEventWithEpoch>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    atoms::install_local_event_tx(tx.clone());
    (rx, tx)
}

#[test]
fn late_history_self_heals_empty_and_provisional_states() {
    isolated(
        "late_history_self_heals_empty_and_provisional_states",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("heal-empty"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            complete_history_load("heal-empty", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert_eq!(current.mode, None);
            assert_eq!(read_mark("heal-empty"), None);

            // 已确认空历史后迟到快照仍可推断并修复 marker。
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("old chat")]);
            sync_session_mode();
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.mode, Some(false));
            assert!(!current.mode_provisional);
            assert_eq!(read_mark("heal-empty"), Some(false));

            // provisional 被迟到历史覆盖并重写 marker。
            crate::kit::session_boundary::project_session_boundary(Some("heal-provisional"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            mark_history_timeout("heal-provisional", epoch);
            note_live_submission("[Qnew] 立即聊天");
            record_request_mode(&request("heal-provisional", true), "heal-provisional");
            assert!(atoms::SESSION_QUEST_MODE.state().read().mode_provisional);
            assert_eq!(read_mark("heal-provisional"), Some(true));
            *atoms::VIEW_MODELS.state().write() =
                snapshot(vec![user("[Qnew] 立即聊天"), user("old chat")]);
            sync_session_mode();
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.mode, Some(false));
            assert!(!current.mode_provisional);
            assert!(current.history_ready);
            assert_eq!(read_mark("heal-provisional"), Some(false));
        },
    );
}

#[test]
fn authoritative_marker_and_request_pins_are_never_overridden() {
    isolated(
        "authoritative_marker_and_request_pins_are_never_overridden",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            write_mark("marker-auth", false).unwrap();
            crate::kit::session_boundary::project_session_boundary(Some("marker-auth"));
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qabc] quest bubble")]);
            sync_session_mode();
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
            assert_eq!(read_mark("marker-auth"), Some(false));

            // 新会话首请求固定为权威，迟到历史不得改写。
            crate::kit::session_boundary::project_session_boundary_new(Some("new-auth"));
            record_request_mode(&request("new-auth", true), "new-auth");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("ordinary")]);
            sync_session_mode();
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
            assert_eq!(read_mark("new-auth"), Some(true));

            // 完整空历史后的首请求同样是权威，后续历史不能覆盖。
            crate::kit::session_boundary::project_session_boundary(Some("ready-auth"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            complete_history_load("ready-auth", epoch);
            record_request_mode(&request("ready-auth", false), "ready-auth");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qabc] quest bubble")]);
            sync_session_mode();
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
            assert_eq!(read_mark("ready-auth"), Some(false));

            // provisional + 完整无用户历史 -> 提升为权威，保留原 mode/marker。
            crate::kit::session_boundary::project_session_boundary(Some("promote-ready"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            mark_history_timeout("promote-ready", epoch);
            record_request_mode(&request("promote-ready", true), "promote-ready");
            assert!(atoms::SESSION_QUEST_MODE.state().read().mode_provisional);
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![assistant("旧回答")]);
            complete_history_load("promote-ready", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert!(!current.mode_provisional);
            assert_eq!(current.mode, Some(true));
            assert_eq!(read_mark("promote-ready"), Some(true));
        },
    );
}

#[test]
fn restore_timeout_task_is_bound_to_its_session_and_epoch() {
    isolated(
        "restore_timeout_task_is_bound_to_its_session_and_epoch",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("timeout-owner"));
            let old_epoch = atoms::BRIDGE_RESET_COUNTER.get();
            atoms::SESSION_RESTORING.set(true);

            // 切到另一会话后旧超时任务不得生效，也不得清新会话的 SESSION_RESTORING。
            crate::kit::session_boundary::project_session_boundary(Some("timeout-other"));
            atoms::SESSION_RESTORING.set(true);
            crate::kit::entry::apply_restore_timeout("timeout-owner", old_epoch);
            assert!(atoms::SESSION_RESTORING.get());
            assert!(!atoms::SESSION_QUEST_MODE.state().read().history_timeout);

            // 同号 reload 后旧 epoch 同样失效，且不污染新 epoch。
            crate::kit::session_boundary::project_session_boundary(Some("timeout-same"));
            let old_same_epoch = atoms::BRIDGE_RESET_COUNTER.get();
            atoms::SESSION_RESTORING.set(true);
            crate::kit::session_boundary::project_session_boundary(Some("timeout-same"));
            let new_same_epoch = atoms::BRIDGE_RESET_COUNTER.get();
            atoms::SESSION_RESTORING.set(true);
            crate::kit::entry::apply_restore_timeout("timeout-same", old_same_epoch);
            assert!(atoms::SESSION_RESTORING.get());
            {
                let current = atoms::SESSION_QUEST_MODE.state().read().clone();
                assert_eq!(current.epoch, new_same_epoch);
                assert!(!current.history_timeout);
            }

            // 当前 (session, epoch) 且视图为空时正常生效。
            *atoms::VIEW_MODELS.state().write() = snapshot(Vec::new());
            crate::kit::entry::apply_restore_timeout("timeout-same", new_same_epoch);
            assert!(!atoms::SESSION_RESTORING.get());
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_timeout);
            assert!(!current.history_ready);
            assert_eq!(current.mode, None);
        },
    );
}

#[test]
fn stale_epoch_marks_and_generation_mismatch_are_ignored() {
    isolated(
        "stale_epoch_marks_and_generation_mismatch_are_ignored",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("reload"));
            let old_epoch = atoms::BRIDGE_RESET_COUNTER.get();
            crate::kit::session_boundary::project_session_boundary(Some("reload"));
            let new_epoch = atoms::BRIDGE_RESET_COUNTER.get();
            assert_ne!(old_epoch, new_epoch);

            mark_history_ready("reload", old_epoch);
            mark_history_timeout("reload", old_epoch);
            mark_history_partial("reload", old_epoch);
            begin_history_load("reload", old_epoch, "gen-old");
            complete_history_load("reload", old_epoch);
            complete_history_load_generation("reload", "gen-old");
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.epoch, new_epoch);
            assert!(!current.history_ready);
            assert!(!current.history_timeout);
            assert!(!current.history_partial);
            assert_eq!(current.pending_load_generation, None);
            assert_eq!(current.mode, None);

            begin_history_load("reload", new_epoch, "gen-new");
            assert_eq!(
                atoms::SESSION_QUEST_MODE
                    .state()
                    .read()
                    .pending_load_generation
                    .as_deref(),
                Some("gen-new")
            );
            complete_history_load_generation("reload", "gen-old");
            assert!(!atoms::SESSION_QUEST_MODE.state().read().history_ready);
            complete_history_load_generation("reload", "gen-new");
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert_eq!(current.pending_load_generation, None);

            // 同 epoch 内 generation 不匹配（同号 reload 旧完成）也必须丢弃。
            crate::kit::session_boundary::project_session_boundary(Some("gen-mismatch"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            begin_history_load("gen-mismatch", epoch, "gen-a");
            complete_history_load_generation("gen-mismatch", "gen-b");
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(!current.history_ready);
            assert_eq!(current.pending_load_generation.as_deref(), Some("gen-a"));
        },
    );
}

#[test]
fn v2_partial_and_completion_semantics() {
    isolated("v2_partial_and_completion_semantics", || {
        crate::kit::quest::apply_quest_mode_beta(true);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        runtime.block_on(async {
            // assistant-only 首屏且已到历史起点：完成 + 首请求权威 pin。
            crate::kit::session_boundary::project_session_boundary(Some("v2-initial"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            let state = v2_state(
                "v2-initial",
                None,
                None,
                vec![v2_item("a1", 1, "assistant", "旧回答")],
            );
            let (mut rx, _tx) = progress_events();
            crate::kit::history_v2::publish_initial(state.clone());
            crate::kit::history_v2::consumer::emit_history_progress(&state, epoch);
            let first = rx.try_recv().expect("view event");
            assert!(matches!(
                first.event,
                crate::kit::acp_types::AcpEventData::HistoryV2ViewChanged { .. }
            ));
            let second = rx.try_recv().expect("completion event");
            match second.event {
                crate::kit::acp_types::AcpEventData::HistoryLoadCompleted {
                    session_id,
                    epoch: emitted_epoch,
                    load_generation,
                } => {
                    assert_eq!(session_id, "v2-initial");
                    assert_eq!(emitted_epoch, Some(epoch));
                    assert_eq!(load_generation, None);
                }
                other => panic!("expected HistoryLoadCompleted, got {other:?}"),
            }
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![assistant("旧回答")]);
            complete_history_load("v2-initial", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert!(!current.history_partial);
            assert_eq!(current.mode, None);
            assert_eq!(read_mark("v2-initial"), None);
            record_request_mode(&request("v2-initial", false), "v2-initial");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
            assert_eq!(read_mark("v2-initial"), Some(false));
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qlate] 迟到")]);
            sync_session_mode();
            assert_eq!(
                atoms::SESSION_QUEST_MODE.state().read().mode,
                Some(false),
                "完整历史后的首请求为权威 pin"
            );

            // before_cursor != None：只 partial、只允许临时 pin；后续页含可见用户消息覆盖并重写 marker。
            crate::kit::session_boundary::project_session_boundary(Some("v2-partial"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            let partial = v2_state(
                "v2-partial",
                Some("before-1"),
                None,
                vec![v2_item("a1", 5, "assistant", "较新回答")],
            );
            let (mut rx, _tx) = progress_events();
            crate::kit::history_v2::consumer::emit_history_progress(&partial, epoch);
            assert!(
                rx.try_recv().is_err(),
                "before_cursor Some must not emit completion"
            );
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_partial);
            assert!(!current.history_ready);
            assert_eq!(current.mode, None);
            record_request_mode(&request("v2-partial", false), "v2-partial");
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.mode, Some(false));
            assert!(current.mode_provisional);
            assert_eq!(read_mark("v2-partial"), Some(false));

            let mut older = partial.clone();
            older.window.as_mut().unwrap().before_cursor = None;
            *atoms::VIEW_MODELS.state().write() =
                snapshot(vec![user("[Qold] 旧问题"), assistant("较新回答")]);
            crate::kit::history_v2::consumer::emit_history_progress(&older, epoch);
            let completion = rx.try_recv().expect("completion event");
            assert!(matches!(
                completion.event,
                crate::kit::acp_types::AcpEventData::HistoryLoadCompleted { .. }
            ));
            complete_history_load("v2-partial", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.mode, Some(true));
            assert!(!current.mode_provisional);
            assert!(current.history_ready);
            assert_eq!(read_mark("v2-partial"), Some(true), "marker 必须被重写");

            // 翻到起点且无用户消息：完成并提升 provisional。
            crate::kit::session_boundary::project_session_boundary(Some("v2-promote"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            let partial = v2_state(
                "v2-promote",
                Some("before-1"),
                None,
                vec![v2_item("a1", 5, "assistant", "回答")],
            );
            let (mut rx, _tx) = progress_events();
            crate::kit::history_v2::consumer::emit_history_progress(&partial, epoch);
            record_request_mode(&request("v2-promote", true), "v2-promote");
            assert!(atoms::SESSION_QUEST_MODE.state().read().mode_provisional);
            let mut older = partial.clone();
            older.window.as_mut().unwrap().before_cursor = None;
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![assistant("回答")]);
            crate::kit::history_v2::consumer::emit_history_progress(&older, epoch);
            assert!(rx.try_recv().is_ok());
            complete_history_load("v2-promote", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert!(!current.mode_provisional);
            assert_eq!(current.mode, Some(true));
            assert_eq!(read_mark("v2-promote"), Some(true));

            // gaps 非空或 seek 局部窗口不得判定为完整。
            crate::kit::session_boundary::project_session_boundary(Some("v2-gaps"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            let mut state = v2_state(
                "v2-gaps",
                None,
                None,
                vec![v2_item("a1", 1, "assistant", "回答")],
            );
            state.window.as_mut().unwrap().gaps.push(
                crate::kit::history_v2::paging::HistoryV2Gap {
                    from: peri_acp_types::history_v2::HistoryBoundary::Head,
                    to: peri_acp_types::history_v2::HistoryBoundary::Tail,
                },
            );
            let (mut rx, _tx) = progress_events();
            crate::kit::history_v2::consumer::emit_history_progress(&state, epoch);
            assert!(rx.try_recv().is_err(), "gaps must not complete");
            assert!(atoms::SESSION_QUEST_MODE.state().read().history_partial);
            assert!(!atoms::SESSION_QUEST_MODE.state().read().history_ready);
            assert!(
                !crate::kit::history_v2::consumer::history_window_reaches_start(
                    state.window.as_ref().unwrap()
                )
            );
            state.window.as_mut().unwrap().gaps.clear();
            assert!(
                crate::kit::history_v2::consumer::history_window_reaches_start(
                    state.window.as_ref().unwrap()
                )
            );

            let seek_local = v2_state(
                "v2-seek-local",
                None,
                Some("after-1"),
                vec![v2_item("a1", 1, "assistant", "回答")],
            );
            assert!(
                !crate::kit::history_v2::consumer::history_window_reaches_start(
                    seek_local.window.as_ref().unwrap()
                )
            );
        });
    });
}

fn naive_state() -> crate::kit::acp_events::BridgeState {
    crate::kit::acp_events::acp_events_test::make_fold_test_state()
}

#[test]
fn bridge_rejection_marks_partial_and_accepted_page_completes_after_publication() {
    isolated(
        "bridge_rejection_marks_partial_and_accepted_page_completes_after_publication",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            atoms::HISTORY_WINDOW_V1.set(true);
            atoms::HISTORY_WINDOW_CAPABLE.set(true);
            let mut state = naive_state();
            crate::kit::session_boundary::project_session_boundary(Some("bridge-win"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            crate::kit::history_page_consumer::reset_window_paging_state();
            crate::kit::history_page_consumer::note_window_generation(1);
            {
                let handle = atoms::HISTORY_WINDOW_PAGING.state();
                let mut paging = handle.write();
                paging.session_id = "bridge-win".into();
                paging.window_generation = 1;
            }
            state.active_session_id = "bridge-win".into();
            state.window = crate::kit::history_window::HistoryWindow::new(
                crate::kit::history_window::HistoryWindowConfig::enabled(),
            );
            state.current_turn.append_text("live", Some("m-live"));

            let identity =
                crate::kit::history_window::WindowIdentity::new("bridge-win", "gen-1", 1, "snap-1");
            let mut page = crate::kit::history_paging::WindowPageResponse {
                session_id: "bridge-win".into(),
                identity: identity.clone(),
                committed_tail: None,
                checkpoint_id: None,
                read_ticket: "ticket-1".into(),
                before_cursor: None,
                after_cursor: None,
                items: vec![crate::kit::history_paging::WindowPageItem {
                    source: crate::kit::history_window::HistorySource::Own,
                    entry_id: "bridge-win:m1".into(),
                    position: Some(1),
                    oversize: false,
                    sub_items: vec![crate::kit::history_paging::WindowSubItem {
                        position: 0,
                        update: serde_json::json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "rejected-page"},
                            "messageId": "m1",
                        }),
                        system_reminder: false,
                    }],
                    descriptor: None,
                    descriptor_only: false,
                }],
                body_descriptors: Vec::new(),
                descriptor_only_items: 0,
                inherited: None,
                inherited_unsupported: false,
                reopen_required: false,
            };
            let context = crate::kit::history_page_consumer::WindowRequestContext {
                request_id: "req-reject".into(),
                session_id: "bridge-win".into(),
                identity: crate::kit::history_window::WindowIdentity::new("bridge-win", "", 0, ""),
                window_generation: 0,
                reserved_bytes: 1024,
                placement: crate::kit::history_page_consumer::WindowPagePlacement::Tail,
                is_open: true,
                display_generation: state.generation,
                epoch,
                gap: None,
            };
            let intent = crate::kit::acp_events::dispatch_for_bridge(
                &mut state,
                &crate::kit::acp_types::AcpEventData::HistoryWindowPageLoaded {
                    context: Box::new(context.clone()),
                    response: Box::new(page.clone()),
                },
            );
            assert_eq!(intent, crate::kit::acp_events::PublicationIntent::Deferred);
            assert!(state.committed.is_empty(), "rejected page must not merge");
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_partial);
            assert!(!current.history_ready);
            assert!(!current.mode_provisional);

            // 清空 live 区域后接受同身份 open；发布前完成尚未执行。
            state.current_turn = crate::kit::acp_types::CurrentTurn::new();
            page.items[0].sub_items[0].update = serde_json::json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "accepted-page"},
                "messageId": "m1",
            });
            let mut accepted_context = context;
            accepted_context.request_id = "req-accept".into();
            let intent = crate::kit::acp_events::dispatch_for_bridge(
                &mut state,
                &crate::kit::acp_types::AcpEventData::HistoryWindowPageLoaded {
                    context: Box::new(accepted_context),
                    response: Box::new(page),
                },
            );
            assert_eq!(intent, crate::kit::acp_events::PublicationIntent::Deferred);
            assert!(
                !atoms::SESSION_QUEST_MODE.state().read().history_ready,
                "completion must wait for publication"
            );
            crate::kit::acp_events::push_view_models(&mut state);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert!(!current.history_partial);
            assert_eq!(current.mode, None);
            assert_eq!(read_mark("bridge-win"), None);
        },
    );
}

async fn wait_until(label: &str, mut check: impl FnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !check() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {label}"));
}

#[test]
fn window_rejected_empty_open_retries_after_rollback_and_completes_on_acceptance() {
    isolated(
        "window_rejected_empty_open_retries_after_rollback_and_completes_on_acceptance",
        || {
            use crate::kit::acp_types::{AcpEventData, AcpEventWithEpoch};
            use crate::kit::history_page_consumer::{
                WindowPagingStatus, build_window_open_request, spawn_history_window_consumer,
            };
            use crate::kit::history_paging::WindowDirection;
            use crate::kit::stream_data::TuiTextChunk;
            use peri_acp::transport::AcpTransport;
            use peri_acp::transport::types::IncomingMessage;

            crate::kit::quest::apply_quest_mode_beta(false);
            atoms::HISTORY_WINDOW_V1.set(true);
            atoms::HISTORY_WINDOW_CAPABLE.set(true);
            crate::kit::session_boundary::project_session_boundary(Some("win-reject"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            crate::kit::history_page_consumer::note_window_generation(1);
            mark_history_timeout("win-reject", epoch);
            record_request_mode(&request("win-reject", false), "win-reject");
            assert!(atoms::SESSION_QUEST_MODE.state().read().mode_provisional);
            {
                let handle = atoms::HISTORY_WINDOW_PAGING.state();
                let mut state = handle.write();
                state.session_id = "win-reject".into();
                state.window_generation = 1;
            }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            runtime.block_on(async {
                let (local_tx, mut local_rx): (
                    tokio::sync::mpsc::UnboundedSender<AcpEventWithEpoch>,
                    _,
                ) = tokio::sync::mpsc::unbounded_channel();
                atoms::install_local_event_tx(local_tx.clone());
                let (bridge_tx, bridge_rx) = tokio::sync::mpsc::channel(
                    crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY,
                );
                let forwarder = tokio::spawn(async move {
                    while let Some(event) = local_rx.recv().await {
                        if bridge_tx.send(event).await.is_err() {
                            break;
                        }
                    }
                });
                let (observed_tx, mut observed_rx) = tokio::sync::mpsc::unbounded_channel();
                let shutdown = tokio_util::sync::CancellationToken::new();
                let bridge = crate::kit::acp_bridge::spawn_acp_bridge_observed(
                    bridge_rx,
                    shutdown.clone(),
                    observed_tx,
                );

                // live 区域非空 -> open 页被桥接拒绝。
                local_tx
                    .send(AcpEventWithEpoch {
                        child_origin: None,
                        view_epoch: epoch,
                        event: AcpEventData::TextChunk(TuiTextChunk {
                            text: "live".into(),
                            message_id: None,
                            agent_id: None,
                        }),
                        active_session_id: "win-reject".into(),
                    })
                    .expect("send live chunk");
                assert_eq!(observed_rx.recv().await, Some(true));

                let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
                let (client, _notifications_tx, _notifications_rx) =
                    crate::acp_client::AcpTuiClient::new(transport);
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                let consumer = spawn_history_window_consumer(client.clone(), rx, shutdown.clone());
                tx.send(build_window_open_request(WindowDirection::Before))
                    .expect("send open");
                let message = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    server.recv(),
                )
                .await
                .expect("open request must arrive")
                .expect("transport open");
                let IncomingMessage::Request { id, method, .. } = message else {
                    panic!("expected request");
                };
                assert_eq!(method, "_peri/history/read");
                server
                    .send_response(
                        id,
                        Ok(serde_json::json!({
                            "sessionId": "win-reject",
                            "sessionGeneration": "gen-1",
                            "structureVersion": 1,
                            "snapshotToken": "snap-1",
                            "readTicket": "ticket-1",
                            "beforeCursor": null,
                            "items": []
                        })),
                    )
                    .await
                    .expect("empty open response");

                wait_until("degraded after rejected empty open", || {
                    atoms::HISTORY_WINDOW_PAGING.state().read().is_degraded()
                })
                .await;
                {
                    let paging = atoms::HISTORY_WINDOW_PAGING.state().read().clone();
                    assert!(paging.identity.is_none(), "rollback identity");
                    assert!(paging.read_ticket.is_none(), "rollback read ticket");
                    assert!(paging.pending_merge.is_none());
                }
                let current = atoms::SESSION_QUEST_MODE.state().read().clone();
                assert!(!current.history_ready);
                assert!(current.history_partial);
                assert_eq!(
                    current.mode,
                    Some(false),
                    "provisional pin must survive a rejected page"
                );
                assert!(current.mode_provisional);
                assert_eq!(read_mark("win-reject"), Some(false));

                // 等桥接处理完页与 Degraded 事件，再清空 live 区域。
                while observed_rx.try_recv().is_ok() {}
                local_tx
                    .send(AcpEventWithEpoch {
                        child_origin: None,
                        view_epoch: epoch,
                        event: AcpEventData::TurnDone,
                        active_session_id: "win-reject".into(),
                    })
                    .expect("send turn done");
                assert_eq!(observed_rx.recv().await, Some(true));

                {
                    let handle = atoms::HISTORY_WINDOW_PAGING.state();
                    let mut paging = handle.write();
                    if let WindowPagingStatus::Degraded { retry_at, .. } = &mut paging.status {
                        *retry_at = Some(std::time::Instant::now() - std::time::Duration::from_millis(1));
                    }
                }
                let retry = crate::kit::history_page_consumer::retry_window_open_if_due(
                    std::time::Instant::now(),
                )
                .expect("retry open due");
                assert!(matches!(
                    retry,
                    crate::kit::history_page_consumer::WindowConsumerRequest::Open { epoch: e, .. } if e == epoch
                ));
                tx.send(retry).expect("send retry open");
                let message = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    server.recv(),
                )
                .await
                .expect("retry request must arrive")
                .expect("transport open");
                let IncomingMessage::Request { id, method, .. } = message else {
                    panic!("expected retry request");
                };
                assert_eq!(method, "_peri/history/read");
                server
                    .send_response(
                        id,
                        Ok(serde_json::json!({
                            "sessionId": "win-reject",
                            "sessionGeneration": "gen-1",
                            "structureVersion": 1,
                            "snapshotToken": "snap-1",
                            "readTicket": "ticket-1",
                            "beforeCursor": null,
                            "afterCursor": null,
                            "items": [{
                                "entryId": "win-reject:m1",
                                "source": "own",
                                "position": 1,
                                "subItems": [{
                                    "position": 0,
                                    "update": {
                                        "sessionUpdate": "user_message_chunk",
                                        "content": {"type": "text", "text": "[Qwin01] 窗口重试"}
                                    }
                                }]
                            }]
                        })),
                    )
                    .await
                    .expect("retry page response");

                wait_until("history ready after accepted retry", || {
                    atoms::SESSION_QUEST_MODE.state().read().history_ready
                })
                .await;
                let current = atoms::SESSION_QUEST_MODE.state().read().clone();
                assert_eq!(current.mode, Some(true));
                assert!(!current.mode_provisional);
                assert!(!current.history_partial);
                assert_eq!(read_mark("win-reject"), Some(true));
                let view = atoms::VIEW_MODELS.state().read().clone();
                assert!(
                    view.items
                        .iter()
                        .any(|unit| matches!(unit, TuiRenderUnit::TuiUserBubble(bubble) if bubble.text == "[Qwin01] 窗口重试")),
                    "accepted retry page must be published: {:?}",
                    view.items
                );
                assert!(
                    !view
                        .items
                        .iter()
                        .any(|unit| matches!(unit, TuiRenderUnit::TuiAssistantBubble(bubble) if bubble.text == "rejected-page")),
                    "rejected page must never enter VIEW_MODELS"
                );

                shutdown.cancel();
                forwarder.abort();
                consumer.abort();
                bridge.abort();
                client.close();
            });
        },
    );
}

#[test]
fn stale_epoch_window_page_is_abandoned_without_acceptance() {
    isolated(
        "stale_epoch_window_page_is_abandoned_without_acceptance",
        || {
            use crate::kit::history_page_consumer::{
                WindowClaim, build_window_open_request, claim_window_request,
            };
            use crate::kit::history_paging::{WindowDirection, WindowPageItem, WindowPageResponse};
            use crate::kit::history_window::{HistorySource, WindowIdentity};

            let mut state = naive_state();
            atoms::HISTORY_WINDOW_V1.set(true);
            atoms::HISTORY_WINDOW_CAPABLE.set(true);
            crate::kit::session_boundary::project_session_boundary(Some("win-stale"));
            let old_epoch = atoms::BRIDGE_RESET_COUNTER.get();
            crate::kit::history_page_consumer::reset_window_paging_state();
            crate::kit::history_page_consumer::note_window_generation(1);
            {
                let handle = atoms::HISTORY_WINDOW_PAGING.state();
                let mut paging = handle.write();
                paging.session_id = "win-stale".into();
                paging.window_generation = 1;
            }
            state.active_session_id = "win-stale".into();
            state.window = crate::kit::history_window::HistoryWindow::new(
                crate::kit::history_window::HistoryWindowConfig::enabled(),
            );
            let request = build_window_open_request(WindowDirection::Before);
            let in_flight = match claim_window_request(&request) {
                WindowClaim::Granted(in_flight) => in_flight,
                other => panic!("expected open grant, got {other:?}"),
            };
            let stale_context = in_flight.context.clone();
            atoms::BRIDGE_RESET_COUNTER.set(old_epoch.wrapping_add(1));
            let response = WindowPageResponse {
                session_id: "win-stale".into(),
                identity: WindowIdentity::new("win-stale", "gen-1", 1, "snap-1"),
                committed_tail: None,
                checkpoint_id: None,
                read_ticket: "ticket-1".into(),
                before_cursor: None,
                after_cursor: None,
                items: vec![WindowPageItem {
                    source: HistorySource::Own,
                    entry_id: "win-stale:m1".into(),
                    position: Some(1),
                    oversize: false,
                    sub_items: Vec::new(),
                    descriptor: None,
                    descriptor_only: false,
                }],
                body_descriptors: Vec::new(),
                descriptor_only_items: 0,
                inherited: None,
                inherited_unsupported: false,
                reopen_required: false,
            };
            crate::kit::acp_events::dispatch_for_bridge(
                &mut state,
                &crate::kit::acp_types::AcpEventData::HistoryWindowPageLoaded {
                    context: Box::new(stale_context),
                    response: Box::new(response),
                },
            );
            assert_eq!(state.window.segment_count(), 0);
            assert!(state.committed.is_empty());
            let paging = atoms::HISTORY_WINDOW_PAGING.state().read().clone();
            assert!(paging.in_flight.is_none());
            assert_eq!(paging.reserved_bytes, 0);
            assert!(paging.identity.is_none());
        },
    );
}

#[test]
fn window_epoch_mismatch_is_stale_and_not_admitted() {
    isolated("window_epoch_mismatch_is_stale_and_not_admitted", || {
        use crate::kit::history_page_consumer::{
            WindowClaim, WindowClaimRejection, WindowSettlement, build_window_open_request,
            claim_window_request, reset_window_paging_state, settle_window_response,
        };
        use crate::kit::history_paging::{WindowDirection, WindowPageResponse};
        use crate::kit::history_window::WindowIdentity;

        atoms::HISTORY_WINDOW_V1.set(true);
        atoms::HISTORY_WINDOW_CAPABLE.set(true);
        crate::kit::session_boundary::project_session_boundary(Some("win-epoch"));
        let old_epoch = atoms::BRIDGE_RESET_COUNTER.get();
        reset_window_paging_state();
        atoms::HISTORY_WINDOW_PAGING.state().write().session_id = "win-epoch".into();
        let stale_request = build_window_open_request(WindowDirection::Before);

        crate::kit::session_boundary::project_session_boundary(Some("win-epoch"));
        let new_epoch = atoms::BRIDGE_RESET_COUNTER.get();
        atoms::HISTORY_WINDOW_PAGING.state().write().session_id = "win-epoch".into();
        assert_eq!(
            claim_window_request(&stale_request),
            WindowClaim::Rejected(WindowClaimRejection::EpochMismatch {
                requested: old_epoch,
                current: new_epoch,
            })
        );

        let fresh = build_window_open_request(WindowDirection::Before);
        let in_flight = match claim_window_request(&fresh) {
            WindowClaim::Granted(in_flight) => in_flight,
            other => panic!("expected grant, got {other:?}"),
        };
        atoms::BRIDGE_RESET_COUNTER.set(new_epoch.wrapping_add(1));
        let response = WindowPageResponse {
            session_id: "win-epoch".into(),
            identity: WindowIdentity::new("win-epoch", "gen-1", 1, "snap-1"),
            committed_tail: None,
            checkpoint_id: None,
            read_ticket: "ticket-1".into(),
            before_cursor: None,
            after_cursor: None,
            items: Vec::new(),
            body_descriptors: Vec::new(),
            descriptor_only_items: 0,
            inherited: None,
            inherited_unsupported: false,
            reopen_required: false,
        };
        assert_eq!(
            settle_window_response(&in_flight, &response),
            WindowSettlement::Stale
        );
        let paging = atoms::HISTORY_WINDOW_PAGING.state().read().clone();
        assert!(paging.in_flight.is_none());
        assert_eq!(paging.reserved_bytes, 0);
        assert!(paging.identity.is_none());
    });
}

#[test]
fn window_initial_open_reopen_required_marks_partial_and_allows_provisional_pin() {
    isolated(
        "window_initial_open_reopen_required_marks_partial_and_allows_provisional_pin",
        || {
            use crate::kit::history_page_consumer::{
                WindowClaim, WindowSettlement, build_window_open_request, claim_window_request,
                reset_window_paging_state, settle_window_response,
            };
            use crate::kit::history_paging::{WindowDirection, WindowPageResponse};
            use crate::kit::history_window::WindowIdentity;

            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("win-reopen"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            atoms::HISTORY_WINDOW_V1.set(true);
            atoms::HISTORY_WINDOW_CAPABLE.set(true);
            reset_window_paging_state();
            crate::kit::history_page_consumer::note_window_generation(1);
            {
                let handle = atoms::HISTORY_WINDOW_PAGING.state();
                let mut paging = handle.write();
                paging.session_id = "win-reopen".into();
                paging.window_generation = 1;
            }
            let open_request = build_window_open_request(WindowDirection::Before);
            let in_flight = match claim_window_request(&open_request) {
                WindowClaim::Granted(in_flight) => in_flight,
                other => panic!("expected open grant, got {other:?}"),
            };
            let response = WindowPageResponse {
                session_id: "win-reopen".into(),
                identity: WindowIdentity::new("win-reopen", "gen-1", 1, "snap-1"),
                committed_tail: None,
                checkpoint_id: None,
                read_ticket: "ticket-1".into(),
                before_cursor: None,
                after_cursor: None,
                items: Vec::new(),
                body_descriptors: Vec::new(),
                descriptor_only_items: 0,
                inherited: None,
                inherited_unsupported: false,
                reopen_required: true,
            };
            assert_eq!(
                settle_window_response(&in_flight, &response),
                WindowSettlement::ReopenRequired
            );
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_partial, "加载已开始但未接纳");
            assert!(!current.history_ready);
            assert_eq!(current.mode, None);
            assert!(!current.mode_provisional);

            record_request_mode(&request("win-reopen", false), "win-reopen");
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.mode, Some(false));
            assert!(
                current.mode_provisional,
                "reopen_required 后的首个受理请求只能临时 pin"
            );
            assert!(current.history_partial);
            assert_eq!(read_mark("win-reopen"), Some(false));
            assert_eq!(epoch, atoms::BRIDGE_RESET_COUNTER.get());
        },
    );
}

#[test]
fn window_accepted_empty_open_completes_and_first_request_pins_authoritatively() {
    isolated(
        "window_accepted_empty_open_completes_and_first_request_pins_authoritatively",
        || {
            use crate::kit::acp_types::AcpEventData;
            use crate::kit::history_page_consumer::{
                WindowPagePlacement, WindowRequestContext, reset_window_paging_state,
            };
            use crate::kit::history_paging::WindowPageResponse;
            use crate::kit::history_window::WindowIdentity;

            crate::kit::quest::apply_quest_mode_beta(true);
            atoms::HISTORY_WINDOW_V1.set(true);
            atoms::HISTORY_WINDOW_CAPABLE.set(true);
            let mut state = naive_state();
            crate::kit::session_boundary::project_session_boundary(Some("win-empty"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            reset_window_paging_state();
            crate::kit::history_page_consumer::note_window_generation(1);
            {
                let handle = atoms::HISTORY_WINDOW_PAGING.state();
                let mut paging = handle.write();
                paging.session_id = "win-empty".into();
                paging.window_generation = 1;
            }
            state.active_session_id = "win-empty".into();
            state.window = crate::kit::history_window::HistoryWindow::new(
                crate::kit::history_window::HistoryWindowConfig::enabled(),
            );
            let context = WindowRequestContext {
                request_id: "req-empty-open".into(),
                session_id: "win-empty".into(),
                identity: WindowIdentity::new("win-empty", "", 0, ""),
                window_generation: 0,
                reserved_bytes: 1024,
                placement: WindowPagePlacement::Tail,
                is_open: true,
                display_generation: state.generation,
                epoch,
                gap: None,
            };
            let response = WindowPageResponse {
                session_id: "win-empty".into(),
                identity: WindowIdentity::new("win-empty", "gen-1", 1, "snap-1"),
                committed_tail: None,
                checkpoint_id: None,
                read_ticket: "ticket-1".into(),
                before_cursor: None,
                after_cursor: None,
                items: Vec::new(),
                body_descriptors: Vec::new(),
                descriptor_only_items: 0,
                inherited: None,
                inherited_unsupported: false,
                reopen_required: false,
            };
            let intent = crate::kit::acp_events::dispatch_for_bridge(
                &mut state,
                &AcpEventData::HistoryWindowPageLoaded {
                    context: Box::new(context),
                    response: Box::new(response),
                },
            );
            assert_eq!(intent, crate::kit::acp_events::PublicationIntent::Immediate);
            assert!(
                !atoms::SESSION_QUEST_MODE.state().read().history_ready,
                "completion must wait for publication"
            );
            crate::kit::acp_events::push_view_models(&mut state);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready, "空页被接纳后历史权威完成");
            assert!(!current.history_partial);
            assert_eq!(current.mode, None);

            record_request_mode(&request("win-empty", true), "win-empty");
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.mode, Some(true));
            assert!(!current.mode_provisional);
            assert_eq!(read_mark("win-empty"), Some(true));
        },
    );
}

#[test]
fn bridge_stale_or_generationless_history_completion_is_ignored() {
    isolated(
        "bridge_stale_or_generationless_history_completion_is_ignored",
        || {
            use crate::kit::acp_types::{AcpEventData, AcpEventWithEpoch};

            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("bridge-stale"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            mark_history_partial("bridge-stale", epoch);
            begin_history_load("bridge-stale", epoch, "gen-current");
            record_request_mode(&request("bridge-stale", true), "bridge-stale");
            assert!(atoms::SESSION_QUEST_MODE.state().read().mode_provisional);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            runtime.block_on(async {
                let (tx, rx) =
                    tokio::sync::mpsc::channel(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
                let (observed_tx, mut observed_rx) = tokio::sync::mpsc::unbounded_channel();
                let shutdown = tokio_util::sync::CancellationToken::new();
                let handle = crate::kit::acp_bridge::spawn_acp_bridge_observed(
                    rx,
                    shutdown.clone(),
                    observed_tx,
                );
                let send_completion =
                    |epoch: Option<u64>, load_generation: Option<&str>| AcpEventWithEpoch {
                        child_origin: None,
                        view_epoch: atoms::BRIDGE_RESET_COUNTER.get(),
                        event: AcpEventData::HistoryLoadCompleted {
                            session_id: "bridge-stale".into(),
                            epoch,
                            load_generation: load_generation.map(str::to_owned),
                        },
                        active_session_id: "bridge-stale".into(),
                    };

                tx.send(send_completion(Some(epoch.wrapping_add(1)), None))
                    .await
                    .expect("send stale epoch completion");
                assert_eq!(observed_rx.recv().await, Some(true));
                let current = atoms::SESSION_QUEST_MODE.state().read().clone();
                assert!(!current.history_ready, "错 epoch 不得置 ready");
                assert!(current.history_partial);
                assert!(current.mode_provisional, "错 epoch 不得清 provisional");
                assert_eq!(current.mode, Some(true));

                tx.send(send_completion(None, None))
                    .await
                    .expect("send generationless completion");
                assert_eq!(observed_rx.recv().await, Some(true));
                assert!(!atoms::SESSION_QUEST_MODE.state().read().history_ready);

                tx.send(send_completion(None, Some("gen-other")))
                    .await
                    .expect("send wrong generation completion");
                assert_eq!(observed_rx.recv().await, Some(true));
                let current = atoms::SESSION_QUEST_MODE.state().read().clone();
                assert!(!current.history_ready, "错 loadGeneration 不得置 ready");
                assert!(current.history_partial);
                assert!(current.mode_provisional);

                tx.send(send_completion(None, Some("gen-current")))
                    .await
                    .expect("send current generation completion");
                assert_eq!(observed_rx.recv().await, Some(true));
                let current = atoms::SESSION_QUEST_MODE.state().read().clone();
                assert!(current.history_ready);
                assert!(!current.history_partial);
                assert!(!current.mode_provisional);
                assert_eq!(read_mark("bridge-stale"), Some(true));

                shutdown.cancel();
                drop(tx);
                handle.await.expect("bridge task");
            });
        },
    );
}

#[test]
fn v2_before_page_consumer_emits_view_then_completion_with_request_epoch() {
    isolated(
        "v2_before_page_consumer_emits_view_then_completion_with_request_epoch",
        || {
            use crate::kit::acp_types::AcpEventData;
            use peri_acp::transport::AcpTransport;
            use peri_acp::transport::types::IncomingMessage;

            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("v2-page"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            atoms::HISTORY_V2_CAPABLE.set(true);
            atoms::HISTORY_V2_LIMITS.set(peri_acp_types::history_v2::HistoryLimits::default());
            crate::kit::history_v2::publish_initial(v2_state(
                "v2-page",
                Some("before-1"),
                None,
                vec![v2_item("a1", 5, "assistant", "较新回答")],
            ));
            let (mut events_rx, _events_tx) = progress_events();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            runtime.block_on(async {
                let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
                let (client, _notifications_tx, _notifications_rx) =
                    crate::acp_client::AcpTuiClient::new(transport);
                client.install_history_v2_for_test(
                    true,
                    true,
                    peri_acp_types::history_v2::HistoryLimits::default(),
                );
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                *atoms::HISTORY_V2_TX
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tx);
                let shutdown = tokio_util::sync::CancellationToken::new();
                let consumer = crate::kit::history_v2::consumer::spawn_history_v2_consumer(
                    client.clone(),
                    rx,
                    shutdown.clone(),
                );

                // 第一页：before_cursor 仍非空，只发 view，不完成。
                assert!(crate::kit::history_v2::consumer::request_older_page_if_due());
                let message =
                    tokio::time::timeout(std::time::Duration::from_secs(2), server.recv())
                        .await
                        .expect("first page request must arrive")
                        .expect("transport must stay open");
                let IncomingMessage::Request { id, method, params } = message else {
                    panic!("expected request");
                };
                assert_eq!(method, peri_acp_types::history_v2::HISTORY_METHOD);
                assert_eq!(params["action"], "page");
                assert_eq!(params["direction"], "before");
                assert_eq!(params["cursor"], "before-1");
                server
                    .send_response(
                        id,
                        Ok(v2_page_response("v2-page", Some("before-0"), "old-1", 1)),
                    )
                    .await
                    .expect("first page response");
                let first =
                    tokio::time::timeout(std::time::Duration::from_secs(2), events_rx.recv())
                        .await
                        .expect("view event after first page")
                        .expect("event channel");
                assert!(matches!(
                    first.event,
                    AcpEventData::HistoryV2ViewChanged { .. }
                ));
                assert_eq!(first.view_epoch, epoch);

                // 第一页结算完成后再发起第二页，确认没有提前完成事件。
                wait_until("before page request available again", || {
                    crate::kit::history_v2::consumer::request_older_page_if_due()
                })
                .await;
                let second = tokio::time::timeout(std::time::Duration::from_secs(2), server.recv())
                    .await
                    .expect("second page request must arrive")
                    .expect("transport must stay open");
                assert!(
                    events_rx.try_recv().is_err(),
                    "before_cursor 非空不得发出完成事件"
                );
                let current = atoms::SESSION_QUEST_MODE.state().read().clone();
                assert!(current.history_partial);
                assert!(!current.history_ready);

                // 第二页到达起点；请求捕获的 epoch 决定完成事件身份。
                let IncomingMessage::Request { id, params, .. } = second else {
                    panic!("expected request");
                };
                assert_eq!(params["action"], "page");
                assert_eq!(params["cursor"], "before-0");
                atoms::BRIDGE_RESET_COUNTER.set(epoch.wrapping_add(1));
                server
                    .send_response(id, Ok(v2_page_response("v2-page", None, "old-0", 0)))
                    .await
                    .expect("second page response");
                let view =
                    tokio::time::timeout(std::time::Duration::from_secs(2), events_rx.recv())
                        .await
                        .expect("view event after final page")
                        .expect("event channel");
                assert!(matches!(
                    view.event,
                    AcpEventData::HistoryV2ViewChanged { .. }
                ));
                assert_eq!(view.view_epoch, epoch);
                let completion =
                    tokio::time::timeout(std::time::Duration::from_secs(2), events_rx.recv())
                        .await
                        .expect("completion event after final page")
                        .expect("event channel");
                match completion.event {
                    AcpEventData::HistoryLoadCompleted {
                        session_id,
                        epoch: emitted_epoch,
                        load_generation,
                    } => {
                        assert_eq!(session_id, "v2-page");
                        assert_eq!(emitted_epoch, Some(epoch), "必须使用请求捕获的 epoch");
                        assert_eq!(load_generation, None);
                    }
                    other => panic!("expected HistoryLoadCompleted, got {other:?}"),
                }
                shutdown.cancel();
                consumer.abort();
                client.close();
            });
        },
    );
}

#[test]
fn pending_request_during_restore_is_applied_when_history_has_no_user_messages() {
    isolated(
        "pending_request_during_restore_is_applied_when_history_has_no_user_messages",
        || {
            crate::kit::quest::apply_quest_mode_beta(false);
            atoms::SESSION_RESTORING.set(true);
            crate::kit::session_boundary::project_session_boundary(Some("pending-empty"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            record_request_mode(&request("pending-empty", true), "pending-empty");
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.mode, None);
            assert_eq!(current.pending_request, Some(true));
            assert_eq!(read_mark("pending-empty"), None);
            assert!(!session_active(), "历史未到达前仍按启动 beta 显示");

            // 后续受理请求不得覆盖首个 pending；历史确认无用户消息后仍以其为准。
            record_request_mode(&request("pending-empty", false), "pending-empty");
            assert_eq!(
                atoms::SESSION_QUEST_MODE.state().read().pending_request,
                Some(true)
            );
            atoms::SESSION_RESTORING.set(false);
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![assistant("旧回答")]);
            complete_history_load("pending-empty", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert_eq!(current.mode, Some(true));
            assert!(!current.mode_provisional);
            assert_eq!(current.pending_request, None);
            assert_eq!(read_mark("pending-empty"), Some(true));
        },
    );
}

#[test]
fn pending_request_does_not_override_history_user_mode() {
    isolated(
        "pending_request_does_not_override_history_user_mode",
        || {
            crate::kit::quest::apply_quest_mode_beta(false);
            atoms::SESSION_RESTORING.set(true);
            crate::kit::session_boundary::project_session_boundary(Some("pending-history"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            record_request_mode(
                &QuestRequestMode {
                    session: "pending-history".into(),
                    epoch: epoch.wrapping_add(1),
                    quest: true,
                },
                "pending-history",
            );
            assert_eq!(
                atoms::SESSION_QUEST_MODE.state().read().pending_request,
                None,
                "陈旧 epoch 不得记录 pending"
            );
            record_request_mode(&request("pending-history", false), "pending-history");
            assert_eq!(
                atoms::SESSION_QUEST_MODE.state().read().pending_request,
                Some(false)
            );
            atoms::SESSION_RESTORING.set(false);
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qold] old quest")]);
            complete_history_load("pending-history", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert_eq!(current.mode, Some(true));
            assert!(!current.mode_provisional);
            assert_eq!(current.pending_request, None);
            assert_eq!(read_mark("pending-history"), Some(true));
        },
    );
}
