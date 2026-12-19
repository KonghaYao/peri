//! 准入阶段拒绝的提示与草稿恢复边界回归。
//!
//! 构造器复用父模块 `tests`；单独成文件以控制单文件规模。

use peri_acp::transport::AcpTransport;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session::{SESSION_INPUT_CLOSING_REASON, UserInput, UserInputQueueSnapshot};
use serde_json::json;

use crate::kit::steer_state::SteerState;

use super::*;

/// 准入阶段被服务端明确拒绝：提示必须复述原因，原稿只恢复一次，不自动重发。
#[tokio::test]
#[serial_test::serial]
async fn test_admit_storage_rejection_reports_cause_restores_draft_once_without_retry() {
    let _restore = RestoreProjection {
        steers: STEERS.state().read().clone(),
        session: atoms::ACTIVE_SESSION_ID.state().read().clone(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
    };
    let previous_notice = notice_text();
    atoms::NOTIFICATION.set(None);
    atoms::ACTIVE_SESSION_ID.set("s".into());
    atoms::BRIDGE_RESET_COUNTER.set(7);
    let mut projection = SteerState::default();
    projection.reset_session("s", 7);
    projection.accept_snapshot(
        UserInputQueueSnapshot {
            session_id: "s".into(),
            generation: "g".into(),
            revision: 1,
            active_request_id: None,
            items: vec![],
            terminal_items: vec![],
        },
        7,
        true,
    );
    let input_id = uuid::Uuid::now_v7().to_string();
    let draft = "我可以重启了吗";
    let command = SteerCommand {
        session_id: "s".into(),
        epoch: 7,
        command_id: "rejected-command".into(),
        generation: None,
        auto_dispatch: false,
        kind: SteerCommandKind::Enqueue(UserInput {
            input_id: input_id.clone(),
            original_draft: draft.into(),
            content: MessageContent::text(draft),
            plugin_selections: Vec::new(),
        }),
    };
    projection.begin(command.clone());
    STEERS.set(projection);
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notifications, _) = AcpTuiClient::new(client_transport);
    client.force_stable_for_test("s", false);
    client.spawn_pump(notifications);
    let (tx, shutdown, consumer) = start_consumer(&client);
    tx.send(command)
        .expect("rejected admission fixture channel must deliver");

    let (enqueue_id, _) = expect_rpc(&server_transport, "session/input/enqueue").await;
    let reason =
        "Thread MQ storage failed: persistence outcome is unknown; reload the session (Unknown)";
    server_transport
        .send_response(
            enqueue_id,
            Err(AcpError::new(-32602, reason).with_data(json!({"rejected": true}))),
        )
        .await
        .expect("rejected admission fixture response must be delivered");

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if notice_text().is_some()
                && !STEERS.state().read().pending_recovery_ids("s").is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("rejection must surface a notice and keep the draft");
    let notice = notice_text().expect("rejection notice must exist");
    assert!(
        notice.contains(reason),
        "准入被拒必须复述服务端原因，不能只给通用结论：{notice}"
    );
    assert_ne!(
        notice,
        crate::i18n::tr("steer-input-rejected"),
        "服务端给出原因时不得退回通用提示"
    );
    assert_eq!(
        STEERS.state().read().pending_recovery_ids("s"),
        vec![input_id.clone()],
        "明确拒绝只恢复一份原稿"
    );
    assert!(
        STEERS
            .state()
            .read()
            .pending_command("s", "rejected-command")
            .is_none(),
        "明确拒绝不得留下待重试命令"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), server_transport.recv())
            .await
            .is_err(),
        "明确拒绝不得自动重发入队"
    );
    assert_eq!(
        STEERS
            .state()
            .write()
            .recover("s", 7, true)
            .expect("rejected draft must be recoverable")
            .original_draft,
        draft
    );
    assert!(
        STEERS.state().write().recover("s", 7, true).is_none(),
        "重复读取不得生成第二份草稿"
    );
    shutdown.cancel();
    consumer.await.expect("consumer must stop");
    restore_notice(previous_notice);
    client.close();
}

/// 输入框已有新稿时，被拒原稿不得覆盖当前编辑；清空后再恢复且只恢复一次。
#[test]
fn test_rejected_enqueue_does_not_overwrite_occupied_draft() {
    let mut state = SteerState::default();
    state.reset_session("s", 7);
    let command = SteerCommand {
        session_id: "s".into(),
        epoch: 7,
        command_id: "c".into(),
        generation: None,
        auto_dispatch: false,
        kind: SteerCommandKind::Enqueue(UserInput {
            input_id: "b".into(),
            original_draft: "被拒的原稿".into(),
            content: MessageContent::text("被拒的原稿"),
            plugin_selections: Vec::new(),
        }),
    };
    state.begin(command.clone());
    state.reject(&command, true);
    assert!(
        state.recover("s", 7, false).is_none(),
        "当前编辑非空时不得覆盖用户新稿"
    );
    assert_eq!(
        state
            .recover("s", 7, true)
            .expect("输入框清空后必须取回被拒原稿")
            .original_draft,
        "被拒的原稿"
    );
    assert!(
        state.recover("s", 7, true).is_none(),
        "被拒原稿只能恢复一次"
    );
}

/// 双语 FTL 必须都提供复述原因的准入拒绝文案。
#[test]
fn test_steer_input_rejected_reason_notice_is_translated_in_both_locales() {
    let error = "persistence outcome is unknown; reload the session (Unknown)".to_string();
    for lang in ["en", "zh-CN"] {
        let registry = crate::i18n::LcRegistry::new(Some(lang));
        let args = vec![("error".to_string(), error.clone().into())];
        let notice = registry.tr_args("steer-input-rejected-reason", &args);
        assert!(
            notice.contains(&error) && !notice.contains("steer-input-rejected-reason"),
            "{lang} 缺少 steer-input-rejected-reason 文案：{notice}"
        );
    }
}

/// 服务端原因缺失时退回原通用提示，不显示空占位。
#[test]
fn test_admit_rejection_without_reason_keeps_generic_notice() {
    let error = AcpError::new(-32602, "  ");
    assert_eq!(
        super::super::failure_notice(SteerStage::Admit, true, &error),
        crate::i18n::tr("steer-input-rejected")
    );
}

/// 会话关闭的确定性拒绝：`-32010` 带稳定标记时复述原因、恢复原稿一次并停止自动重试。
#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn test_session_closing_rejection_restores_draft_once_without_retry() {
    let _restore = RestoreProjection {
        steers: STEERS.state().read().clone(),
        session: atoms::ACTIVE_SESSION_ID.state().read().clone(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
    };
    let previous_notice = notice_text();
    atoms::NOTIFICATION.set(None);
    atoms::ACTIVE_SESSION_ID.set("s".into());
    atoms::BRIDGE_RESET_COUNTER.set(7);
    let mut projection = SteerState::default();
    projection.reset_session("s", 7);
    projection.accept_snapshot(
        UserInputQueueSnapshot {
            session_id: "s".into(),
            generation: "g".into(),
            revision: 1,
            active_request_id: None,
            items: vec![],
            terminal_items: vec![],
        },
        7,
        true,
    );
    let input_id = uuid::Uuid::now_v7().to_string();
    let draft = "会话关闭中的原稿";
    let command = SteerCommand {
        session_id: "s".into(),
        epoch: 7,
        command_id: "closing-command".into(),
        generation: None,
        auto_dispatch: false,
        kind: SteerCommandKind::Enqueue(UserInput {
            input_id: input_id.clone(),
            original_draft: draft.into(),
            content: MessageContent::text(draft),
            plugin_selections: Vec::new(),
        }),
    };
    projection.begin(command.clone());
    STEERS.set(projection);
    let (client_transport, server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notifications, _) = AcpTuiClient::new(client_transport);
    client.force_stable_for_test("s", false);
    client.spawn_pump(notifications);
    let (tx, shutdown, consumer) = start_consumer(&client);
    tx.send(command)
        .expect("closing rejection fixture channel must deliver");

    let (enqueue_id, _) = expect_rpc(&server_transport, "session/input/enqueue").await;
    server_transport
        .send_response(
            enqueue_id,
            Err(AcpError::new(-32010, "Session is closing")
                .with_data(json!({"reason": SESSION_INPUT_CLOSING_REASON}))),
        )
        .await
        .expect("closing rejection fixture response must be delivered");

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if notice_text().is_some()
                && !STEERS.state().read().pending_recovery_ids("s").is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("closing rejection must surface a notice and keep the draft");
    let notice = notice_text().expect("closing rejection notice must exist");
    assert!(
        notice.contains("Session is closing"),
        "关闭拒绝必须复述服务端原因：{notice}"
    );
    assert_ne!(
        notice,
        crate::i18n::tr("steer-input-rejected"),
        "服务端给出原因时不得退回通用提示"
    );
    assert_eq!(
        STEERS.state().read().pending_recovery_ids("s"),
        vec![input_id.clone()],
        "关闭拒绝只恢复一份原稿"
    );
    assert!(
        STEERS
            .state()
            .read()
            .pending_command("s", "closing-command")
            .is_none(),
        "关闭拒绝不得留下待重试命令"
    );
    assert_eq!(
        STEERS
            .state()
            .write()
            .recover("s", 7, true)
            .expect("closing draft must be recoverable")
            .original_draft,
        draft
    );
    assert!(
        STEERS.state().write().recover("s", 7, true).is_none(),
        "重复读取不得生成第二份草稿"
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(6), server_transport.recv())
            .await
            .is_err(),
        "关闭拒绝不得在下一重试周期自动重发"
    );
    shutdown.cancel();
    consumer.await.expect("consumer must stop");
    restore_notice(previous_notice);
    client.close();
}

/// 携带关闭标记的 `-32010` 在分类层是确定拒绝：清除待处理并只恢复一份原稿。
#[test]
#[serial_test::serial]
fn test_marked_session_closing_error_is_classified_as_rejected() {
    let _restore = RestoreProjection {
        steers: STEERS.state().read().clone(),
        session: atoms::ACTIVE_SESSION_ID.state().read().clone(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
    };
    let previous_notice = notice_text();
    atoms::NOTIFICATION.set(None);
    atoms::ACTIVE_SESSION_ID.set("s".into());
    atoms::BRIDGE_RESET_COUNTER.set(7);
    let mut state = SteerState::default();
    state.reset_session("s", 7);
    let draft = "关闭分类的原稿";
    let mut command = first_input_command(7, "closing-classify", "closing-input", draft);
    command.session_id = "s".into();
    command.generation = Some("g".into());
    state.begin(command.clone());
    STEERS.set(state);
    let error = AcpError::new(-32010, "Session is closing")
        .with_data(json!({"reason": SESSION_INPUT_CLOSING_REASON}));

    assert!(
        super::super::reject_command(&mut command, &error),
        "带关闭标记的 `-32010` 必须判为确定拒绝"
    );
    assert!(
        STEERS
            .state()
            .read()
            .pending_command("s", "closing-classify")
            .is_none(),
        "确定拒绝不得留下待重试命令"
    );
    assert_eq!(
        STEERS.state().read().pending_recovery_ids("s"),
        vec!["closing-input".to_string()],
        "确定拒绝只恢复一份原稿"
    );
    assert_eq!(
        STEERS
            .state()
            .write()
            .recover("s", 7, true)
            .expect("closing draft must be recoverable")
            .original_draft,
        draft
    );
    assert!(
        STEERS.state().write().recover("s", 7, true).is_none(),
        "重复读取不得生成第二份草稿"
    );
    restore_notice(previous_notice);
}

/// 未携带关闭标记的 `-32010` 仍是未知结果：保留待处理，不恢复草稿也不判确定拒绝。
#[test]
#[serial_test::serial]
fn test_unmarked_conflict_error_keeps_unknown_semantics() {
    let _restore = RestoreProjection {
        steers: STEERS.state().read().clone(),
        session: atoms::ACTIVE_SESSION_ID.state().read().clone(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
    };
    atoms::ACTIVE_SESSION_ID.set("s".into());
    atoms::BRIDGE_RESET_COUNTER.set(7);
    let mut state = SteerState::default();
    state.reset_session("s", 7);
    let mut command = first_input_command(7, "conflict-command", "conflict-input", "保留的原稿");
    command.session_id = "s".into();
    command.generation = Some("g".into());
    state.begin(command.clone());
    STEERS.set(state);

    for error in [
        AcpError::new(-32010, "Session is closing"),
        AcpError::new(-32010, "Session runtime is unavailable"),
        AcpError::new(-32010, "Session is closing")
            .with_data(json!({"reason": "session_cleanup_incomplete"})),
        AcpError::new(-32020, "Session is busy").with_data(json!({"reason": "session_busy"})),
    ] {
        assert!(
            !super::super::reject_command(&mut command, &error),
            "未带输入关闭标记的冲突不能判为确定拒绝：{error:?}"
        );
        assert!(
            STEERS
                .state()
                .read()
                .pending_command("s", "conflict-command")
                .is_some(),
            "未知结果必须保留待处理命令"
        );
        assert!(
            STEERS.state().read().pending_recovery_ids("s").is_empty(),
            "未知结果不得恢复成重复草稿"
        );
        assert_eq!(
            super::super::failure_notice(SteerStage::Admit, false, &error),
            crate::i18n::tr("steer-input-uncertain"),
            "未知回执沿用原结论"
        );
    }
}

/// 已发出过请求的重试命中关闭闸门或会话缺失：只能证明本次未受理，原请求
/// 可能已入队，必须保持未知结果而不是按首次尝试的标记规则恢复草稿。
#[test]
#[serial_test::serial]
fn test_closing_and_session_missing_on_retry_keep_unknown() {
    let _restore = RestoreProjection {
        steers: STEERS.state().read().clone(),
        session: atoms::ACTIVE_SESSION_ID.state().read().clone(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
    };
    atoms::ACTIVE_SESSION_ID.set("s".into());
    atoms::BRIDGE_RESET_COUNTER.set(7);
    let mut state = SteerState::default();
    state.reset_session("s", 7);
    let mut command = first_input_command(7, "retry-command", "retry-input", "可能已受理的原稿");
    command.session_id = "s".into();
    command.generation = Some("g".into());
    state.begin(command.clone());
    STEERS.set(state);

    assert!(
        !super::super::reject_command(&mut command, &AcpError::new(-32603, "receipt unavailable")),
        "首次回执丢失必须保持未知结果"
    );
    assert!(
        STEERS
            .state()
            .read()
            .command_was_attempted("s", "retry-command"),
        "未知结果必须记录该命令曾发出请求"
    );
    for error in [
        AcpError::new(-32010, "Session is closing")
            .with_data(json!({"reason": SESSION_INPUT_CLOSING_REASON})),
        AcpError::new(-32602, "session not found"),
    ] {
        assert!(
            !super::super::reject_command(&mut command, &error),
            "重试命中会话拒绝时必须保持未知：{error:?}"
        );
        assert!(
            STEERS
                .state()
                .read()
                .pending_command("s", "retry-command")
                .is_some(),
            "未知结果必须保留待处理命令：{error:?}"
        );
        assert!(
            STEERS.state().read().pending_recovery_ids("s").is_empty(),
            "未知结果不得恢复成重复草稿：{error:?}"
        );
    }
}

/// 首次请求即返回会话缺失：请求从未被受理，仍按确定拒绝恢复原稿。
#[test]
#[serial_test::serial]
fn test_session_missing_on_first_attempt_is_definitive_rejection() {
    let _restore = RestoreProjection {
        steers: STEERS.state().read().clone(),
        session: atoms::ACTIVE_SESSION_ID.state().read().clone(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
    };
    atoms::ACTIVE_SESSION_ID.set("s".into());
    atoms::BRIDGE_RESET_COUNTER.set(7);
    let mut state = SteerState::default();
    state.reset_session("s", 7);
    let draft = "会话缺失的原稿";
    let mut command = first_input_command(7, "missing-command", "missing-input", draft);
    command.session_id = "s".into();
    command.generation = Some("g".into());
    state.begin(command.clone());
    STEERS.set(state);

    let error = AcpError::new(-32602, "session not found");
    assert!(
        super::super::reject_command(&mut command, &error),
        "首次尝试的会话缺失必须判为确定拒绝"
    );
    assert!(
        STEERS
            .state()
            .read()
            .pending_command("s", "missing-command")
            .is_none(),
        "确定拒绝不得留下待重试命令"
    );
    assert_eq!(
        STEERS.state().read().pending_recovery_ids("s"),
        vec!["missing-input".to_string()],
        "确定拒绝只恢复一份原稿"
    );
    assert_eq!(
        STEERS
            .state()
            .write()
            .recover("s", 7, true)
            .expect("确定拒绝必须恢复原稿")
            .original_draft,
        draft
    );
}
