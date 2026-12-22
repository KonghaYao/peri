//! Quest 的开关和提交通道都按进程初始化，在临时 HOME 中执行真实提交入口。
use super::{SubmitRequest, atoms, quest, steer_state, submit_quest_reply, submit_text};
use crate::kit::acp_types::AcpEventData;
use crate::kit::slash_projection::SlashCommandEntry;
use peri_acp_types::session::PluginSelection;
use steer_state::{STEER_TX, STEERS, SteerCommandKind};
use tokio::sync::mpsc::unbounded_channel;

fn isolated(name: &str, scenario: fn()) {
    const CASE: &str = "PERI_QUEST_SUBMIT_CASE";
    if std::env::var(CASE).as_deref() == Ok(name) {
        assert!(quest::enabled());
        atoms::init_atoms();
        atoms::ACTIVE_SESSION_ID.set("s".to_owned());
        atoms::ACTIVE_EXECUTION_CWD.set(Some("workspace".to_owned()));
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
        .env("PERI_QUEST_MODE", "1")
        .env(CASE, name)
        .output()
        .expect("应运行独立子进程");
    assert!(
        child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
        "未成功执行 {test}: {child:?}"
    );
}

#[test]
fn quest_new_prompt_keeps_the_draft_and_attachments() {
    isolated("quest_new_prompt_keeps_the_draft_and_attachments", || {
        let (tx, mut rx) = unbounded_channel();
        STEER_TX.set(tx).expect("安装入队通道");
        STEERS.state().write().enabled = true;
        let original = "  [Q1] 这是正文，不是回复\n";
        let attachment = atoms::PendingAttachment::image("image/png", "AQID");
        atoms::PENDING_ATTACHMENTS.set(vec![attachment.clone()]);
        atoms::PENDING_PLUGIN_SELECTIONS.set(vec![PluginSelection::new("alpha")]);
        submit_text(original.into());
        let SteerCommandKind::Enqueue(input) = rx.try_recv().expect("应入队").kind else {
            panic!("普通输入只入队一次");
        };
        let wire = input.content.text_content();
        let (id, body) = quest::parse_user(&wire).expect("应带新任务标记");
        assert_ne!(id, "Q1");
        assert_eq!(body, original);
        assert_eq!(input.original_draft, original);
        assert_eq!(input.plugin_selections, [PluginSelection::new("alpha")]);
        assert_eq!(
            steer_state::attachments_from_content(&input.content),
            [attachment]
        );
        assert_eq!(
            atoms::INPUT_HISTORY
                .state()
                .read()
                .back()
                .expect("用户历史不能包含协议标记"),
            original.trim()
        );
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn quest_reply_keeps_target_and_bottom_draft_on_rejection() {
    isolated(
        "quest_reply_keeps_target_and_bottom_draft_on_rejection",
        || {
            let (tx, mut rx) = unbounded_channel();
            STEER_TX.set(tx).expect("安装入队通道");
            STEERS.state().write().enabled = true;
            atoms::PENDING_ATTACHMENTS
                .set(vec![atoms::PendingAttachment::image("image/png", "AQID")]);
            atoms::PENDING_PLUGIN_SELECTIONS.set(vec![PluginSelection::new("alpha")]);
            let draft = "/clear 这条命令的意思是什么？";
            let quote = quest::Quote::new("Q1", "聊聊命令", Some("列出命令"));
            let wire = quote.wire(draft);
            submit_quest_reply(
                ("s", atoms::BRIDGE_RESET_COUNTER.get()),
                wire.clone(),
                draft.into(),
            )
            .expect("行内回复应入队");
            let command = rx.try_recv().expect("应收到追问");
            let SteerCommandKind::Enqueue(input) = &command.kind else {
                panic!("追问中的 /clear 不得变成控制命令");
            };
            assert_eq!(input.original_draft, draft);
            assert_eq!(input.content.text_content(), wire);
            assert!(input.plugin_selections.is_empty());
            assert!(steer_state::attachments_from_content(&input.content).is_empty());
            assert_eq!(atoms::PENDING_ATTACHMENTS.state().read().len(), 1);
            assert_eq!(atoms::PENDING_PLUGIN_SELECTIONS.state().read().len(), 1);
            assert!(atoms::INPUT_HISTORY.state().read().is_empty());
            STEERS.state().write().reject(&command, true);
            let recovered = STEERS
                .state()
                .write()
                .recover("s", command.epoch, false)
                .expect("底部已有草稿，追问仍能取回");
            assert!(quest::restore_reply(
                &recovered.content.text_content(),
                &recovered.original_draft
            ));
            assert_eq!(
                quest::RECOVERED.state().read().drafts.as_slice(),
                &[(quote, draft.into())]
            );
        },
    );
}

#[test]
fn quest_takeback_targets_inline_editor_with_occupied_composer() {
    use crate::kit::steer_queue::SteerQueueAction;
    use peri_acp_types::messages::MessageContent;
    use peri_acp_types::session::{UserInputQueueItem, UserInputQueueSnapshot, UserInputState};
    isolated(
        "quest_takeback_targets_inline_editor_with_occupied_composer",
        || {
            let (tx, mut rx) = unbounded_channel();
            STEER_TX.set(tx).expect("安装入队通道");
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            let quote = quest::Quote::new("Q1", "选择一个方案", Some("A 或 B"));
            let pending = UserInputQueueItem {
                input_id: "follow-up".into(),
                content: MessageContent::text(quote.wire("选 A")),
                original_draft: "选 A".into(),
                plugin_selections: vec![],
                state: UserInputState::Queued,
            };
            let snapshot = UserInputQueueSnapshot {
                session_id: "s".into(),
                generation: "g".into(),
                revision: 1,
                active_request_id: None,
                items: vec![pending],
                terminal_items: vec![],
            };
            STEERS.state().write().reset_session("s", epoch);
            assert!(
                STEERS
                    .state()
                    .write()
                    .accept_snapshot(snapshot, epoch, true)
            );
            steer_state::act(
                SteerQueueAction::TakeBack {
                    id: "follow-up".into(),
                },
                false,
            );
            assert!(matches!(rx.try_recv().expect("可取回").kind,
            SteerCommandKind::TakeBack { id, restore_draft: true } if id == "follow-up"));
        },
    );
}

#[test]
fn quest_reply_rejects_read_only_history() {
    isolated("quest_reply_rejects_read_only_history", || {
        let (tx, mut rx) = unbounded_channel();
        STEER_TX.set(tx).expect("安装入队通道");
        STEERS.state().write().enabled = true;
        atoms::ACTIVE_EXECUTION_CWD.set(None);
        let wire = quest::Quote::new("Q1", "问题", None).wire("追问");
        let error = submit_quest_reply(
            ("s", atoms::BRIDGE_RESET_COUNTER.get()),
            wire,
            "追问".into(),
        )
        .expect_err("只读会话不可执行");
        assert_eq!(error, crate::i18n::tr("quest-read-only"));
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn quest_legacy_bubble_and_submit_share_one_prefix() {
    isolated("quest_legacy_bubble_and_submit_share_one_prefix", || {
        let (tx, mut rx) = unbounded_channel();
        atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
        let (local, mut bubbles) = unbounded_channel();
        atoms::install_local_event_tx(local);
        submit_text("第一个任务".into());
        let SubmitRequest::AgentText { text, .. } = rx.try_recv().expect("普通提交") else {
            panic!("应下发文本");
        };
        let AcpEventData::LocalUserBubble { text: visible, .. } =
            bubbles.try_recv().expect("本地气泡").event
        else {
            panic!("不是本地气泡");
        };
        assert_eq!(text, visible);
        assert_eq!(quest::NEW_PROMPT.get(), 1);
        assert_eq!(super::legacy_draft(&text), "第一个任务");
        let (id, _) = quest::parse_user(&text).expect("新 Quest 标记");
        let wire = quest::Quote::new(id, "第一个任务", None).wire("继续");
        atoms::ACP_STATE.state().write().is_loading = true;
        submit_quest_reply(
            ("s", atoms::BRIDGE_RESET_COUNTER.get()),
            wire.clone(),
            "继续".into(),
        )
        .expect("延迟到下一轮");
        let queued = atoms::INPUT_BUFFER
            .state()
            .write()
            .pop_front()
            .expect("应暂存");
        assert_eq!(queued.text, wire);
        assert_eq!(
            quest::NEW_PROMPT.get(),
            1,
            "追问不能改变当前过滤器或滚动位置"
        );
        assert_eq!(super::legacy_draft(&queued.text), "继续");
        assert!(bubbles.try_recv().is_err());
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn quest_full_legacy_queue_preserves_first_reply_and_both_drafts() {
    isolated(
        "quest_full_legacy_queue_preserves_first_reply_and_both_drafts",
        || {
            let (tx, mut rx) = unbounded_channel();
            atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
            atoms::ACP_STATE.state().write().is_loading = true;
            let quote = quest::Quote::new("Q1", "一个问题", None);
            let queued = (0..super::BUFFER_LIMIT)
                .map(|n| atoms::BufferedInput::text(quote.wire(&format!("追问 {n}"))))
                .collect::<std::collections::VecDeque<_>>();
            atoms::INPUT_BUFFER.set(queued.clone());
            atoms::PENDING_ATTACHMENTS
                .set(vec![atoms::PendingAttachment::image("image/png", "AQID")]);
            let retained = super::tests::probe_commit_input("新任务");
            assert_eq!(retained, "新任务");
            assert_eq!(atoms::PENDING_ATTACHMENTS.state().read().len(), 1);
            let expected = crate::i18n::tr("quest-queue-full");
            assert_eq!(
                atoms::NOTIFICATION
                    .state()
                    .read()
                    .as_ref()
                    .expect("队列满应提示")
                    .message,
                expected
            );
            assert_eq!(
                submit_quest_reply(
                    ("s", atoms::BRIDGE_RESET_COUNTER.get()),
                    quote.wire("再问"),
                    "再问".into()
                ),
                Err(expected)
            );
            assert_eq!(*atoms::INPUT_BUFFER.state().read(), queued);
            assert!(atoms::INPUT_HISTORY.state().read().is_empty());
            assert!(rx.try_recv().is_err());
        },
    );
}

#[test]
fn quest_commands_bypass_markers() {
    isolated("quest_commands_bypass_markers", || {
        let (tx, mut rx) = unbounded_channel();
        atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
        STEERS.state().write().enabled = true;
        atoms::AVAILABLE_SLASH_COMMANDS.set(vec![SlashCommandEntry {
            fullname: "compact".into(),
            level: 1,
            ..Default::default()
        }]);
        submit_text("/clear".into());
        submit_text("/compact".into());
        assert_eq!(quest::NEW_PROMPT.get(), 0, "命令不能跳到最新任务");
        assert!(matches!(
            rx.try_recv(),
            Ok(SubmitRequest::SessionControl(
                super::SessionControlRequest::Clear
            ))
        ));
        assert!(
            matches!(rx.try_recv(), Ok(SubmitRequest::AgentText { text, .. }) if text == "/compact")
        );
    });
}

#[test]
fn quest_reply_refuses_stale_session_or_epoch() {
    isolated("quest_reply_refuses_stale_session_or_epoch", || {
        let (tx, mut rx) = unbounded_channel();
        STEER_TX.set(tx).expect("安装入队通道");
        STEERS.state().write().enabled = true;
        let quote = quest::Quote::new("Q1", "old session", None);
        let epoch = atoms::BRIDGE_RESET_COUNTER.get();
        for target in [("before", epoch), ("s", epoch.wrapping_add(1))] {
            assert!(submit_quest_reply(target, quote.wire("hello"), "hello".into()).is_err());
        }
        assert!(rx.try_recv().is_err());
    });
}
