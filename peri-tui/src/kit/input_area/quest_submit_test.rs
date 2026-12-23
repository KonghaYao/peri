//! Quest 的开关和提交通道都按进程初始化，在临时 HOME 中执行真实提交入口。
use super::{SubmitRequest, atoms, quest, steer_state, submit_text, tests::probe_commit_input};
use crate::kit::acp_types::AcpEventData;
use crate::kit::slash_projection::SlashCommandEntry;
use peri_acp_types::session::PluginSelection;
use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui_kit::prelude::{AnyElement, Component, ComponentUpdater, Hooks, Props};
use steer_state::{STEER_TX, STEERS, SteerCommandKind};
use tokio::sync::mpsc::unbounded_channel;

fn isolated(name: &str, scenario: fn()) {
    const CASE: &str = "PERI_QUEST_SUBMIT_CASE";
    if std::env::var(CASE).as_deref() == Ok(name) {
        atoms::init_atoms();
        quest::apply_quest_mode_beta(true);
        assert!(quest::enabled());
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
        .env(CASE, name)
        .output()
        .expect("应运行独立子进程");
    assert!(
        child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
        "未成功执行 {test}: {child:?}"
    );
}

fn target(quote: &quest::Quote) {
    quest::REPLY.set(Some(quest::ReplyTarget {
        session: "s".to_owned(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
        quote: quote.clone(),
    }));
}

fn marker_quest(session: &str) -> Option<bool> {
    let path = crate::kit::quest::session::mark_path(&dirs::home_dir()?, session);
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.contains("\"quest\":true"))
}

fn user_history(text: &str) -> crate::kit::atoms::ViewModelsSnapshot {
    crate::kit::atoms::ViewModelsSnapshot {
        items: im::Vector::from(vec![
            crate::kit::tui_render_unit::TuiRenderUnit::TuiUserBubble(
                crate::kit::tui_render_unit::TuiUserBubble::new(text.to_owned()),
            ),
        ]),
        generation: 1,
    }
}

fn buffer_text(buffer: &ratatui_kit::ratatui::buffer::Buffer) -> String {
    use unicode_width::UnicodeWidthStr;
    (0..buffer.area.height)
        .map(|y| {
            let mut x = 0;
            let mut line = String::new();
            while x < buffer.area.width {
                let symbol = buffer[(x, y)].symbol();
                line.push_str(symbol);
                x = x.saturating_add(symbol.width().max(1) as u16);
            }
            line.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_input_text() -> String {
    let grid = crate::kit::message_area::grid::GridSpec::grid_for(80);
    let buffer = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(crate::kit::input_area::InputArea(grid: grid)),
        80,
        20,
        3,
    );
    buffer_text(&buffer)
}

type InputAreaFrameScript = Box<dyn FnMut(usize)>;

thread_local! {
    static INPUT_AREA_FRAME_SCRIPT: std::cell::RefCell<Option<InputAreaFrameScript>> =
        const { std::cell::RefCell::new(None) };
}

#[derive(Default, Props)]
struct InputAreaHarnessProps<'children> {
    children: Vec<AnyElement<'children>>,
}

struct InputAreaHarness {
    frame: usize,
}

impl Component for InputAreaHarness {
    type Props<'children> = InputAreaHarnessProps<'children>;

    fn new(_props: &Self::Props<'_>) -> Self {
        Self { frame: 0 }
    }

    fn update(
        &mut self,
        props: &mut Self::Props<'_>,
        _hooks: Hooks,
        updater: &mut ComponentUpdater,
    ) {
        let frame = self.frame;
        self.frame += 1;
        INPUT_AREA_FRAME_SCRIPT.with(|slot| {
            if let Some(script) = slot.borrow_mut().as_mut() {
                script(frame);
            }
        });
        updater.update_children(&mut props.children, None);
    }
}

fn render_scripted_input(script: impl FnMut(usize) + 'static, frames: usize) -> String {
    INPUT_AREA_FRAME_SCRIPT.with(|slot| *slot.borrow_mut() = Some(Box::new(script)));
    let grid = crate::kit::message_area::grid::GridSpec::grid_for(80);
    let buffer = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(InputAreaHarness() {
            crate::kit::input_area::InputArea(grid: grid)
        }),
        80,
        20,
        frames,
    );
    INPUT_AREA_FRAME_SCRIPT.with(|slot| *slot.borrow_mut() = None);
    buffer_text(&buffer)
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
        let expected = quest::ReplyTarget {
            session: "s".to_owned(),
            epoch: atoms::BRIDGE_RESET_COUNTER.get(),
            quote: quest::Quote::new(id, &quest::user_text(original, 1), None),
        };
        assert_eq!(
            quest::REPLY.state().read().as_ref(),
            Some(&expected),
            "新 Quest 成功后输入框应绑定到同一个新 Quest"
        );
        assert!(quest::is_pending_new(&expected));
        assert!(quest::composer::SWITCHING.get());
        assert_eq!(quest::NEW_PROMPT.get(), 1);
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
fn quest_reply_uses_composer_history_attachments_and_recovery() {
    isolated(
        "quest_reply_uses_composer_history_attachments_and_recovery",
        || {
            let (tx, mut rx) = unbounded_channel();
            STEER_TX.set(tx).expect("安装入队通道");
            STEERS.state().write().enabled = true;
            STEERS.state().write().plugin_selections = true;
            let image = atoms::PendingAttachment::image("image/png", "AQID");
            atoms::PENDING_ATTACHMENTS.set(vec![image.clone()]);
            atoms::PENDING_PLUGIN_SELECTIONS.set(vec![PluginSelection::new("alpha")]);
            let draft = "  继续，附图是什么意思？\n";
            let quote = quest::Quote::new("Q1", "问题", Some("先给一个例子"));
            target(&quote);
            assert_eq!(probe_commit_input(draft), "");
            let command = rx.try_recv().expect("应收到追问");
            let SteerCommandKind::Enqueue(first_input) = &command.kind else {
                panic!("追问应进入原队列");
            };
            assert_eq!(first_input.original_draft, draft);
            assert_eq!(first_input.content.text_content(), quote.wire(draft));
            assert_eq!(
                first_input.plugin_selections,
                [PluginSelection::new("alpha")]
            );
            assert_eq!(
                steer_state::attachments_from_content(&first_input.content),
                [image]
            );
            assert!(atoms::PENDING_ATTACHMENTS.state().read().is_empty());
            assert!(atoms::PENDING_PLUGIN_SELECTIONS.state().read().is_empty());
            assert_eq!(
                atoms::INPUT_HISTORY.state().read().back().unwrap(),
                draft.trim()
            );
            let retained = quest::ReplyTarget {
                session: "s".to_owned(),
                epoch: atoms::BRIDGE_RESET_COUNTER.get(),
                quote: quote.clone(),
            };
            assert_eq!(quest::REPLY.state().read().as_ref(), Some(&retained));
            assert_eq!(quest::REPLY_SENT.state().read().1, quote.id);
            assert_eq!(quest::REPLY_SENT.state().read().0, 1);
            assert_eq!(quest::NEW_PROMPT.get(), 0);
            assert!(rx.try_recv().is_err());

            let second = "再追问一次\n";
            assert_eq!(probe_commit_input(second), "");
            let next = rx.try_recv().expect("再次提交仍应路由到同一 Quest");
            let SteerCommandKind::Enqueue(second_input) = &next.kind else {
                panic!("追问应继续进入原队列");
            };
            assert_eq!(second_input.original_draft, second);
            assert_eq!(second_input.content.text_content(), quote.wire(second));
            assert_eq!(quest::REPLY.state().read().as_ref(), Some(&retained));
            assert_eq!(quest::REPLY_SENT.state().read().1, quote.id);
            assert_eq!(quest::REPLY_SENT.state().read().0, 2);
            assert_eq!(quest::NEW_PROMPT.get(), 0);
            assert!(rx.try_recv().is_err());

            STEERS.state().write().reject(&command, true);
            let recovered = STEERS
                .state()
                .write()
                .recover("s", command.epoch, false)
                .expect("已有草稿时仍可取回追问");
            assert_eq!(recovered.content, first_input.content);
            assert_eq!(recovered.original_draft, first_input.original_draft);
            assert_eq!(recovered.plugin_selections, first_input.plugin_selections);

            quest::cancel_reply();
            assert!(quest::REPLY.state().read().is_none());
            submit_text("新任务".into());
            let fresh = rx.try_recv().expect("取消后应提交新任务");
            let SteerCommandKind::Enqueue(fresh_input) = &fresh.kind else {
                panic!("新任务应入队");
            };
            let fresh_wire = fresh_input.content.text_content();
            let (fresh_id, fresh_body) = quest::parse_user(&fresh_wire).expect("新任务应带标记");
            assert_ne!(fresh_id, quote.id);
            assert_eq!(fresh_body, "新任务");
            let rebound = quest::REPLY
                .state()
                .read()
                .clone()
                .expect("新任务应重新绑定");
            assert_eq!(rebound.quote.id, fresh_id);
            assert_eq!(rebound.quote.original, "新任务");
            assert!(rebound.quote.answer.is_none());
            assert_eq!(quest::NEW_PROMPT.get(), 1);
        },
    );
}

#[test]
fn quest_disconnected_reply_preserves_composer_and_target() {
    isolated(
        "quest_disconnected_reply_preserves_composer_and_target",
        || {
            STEERS.state().write().enabled = true;
            STEERS.state().write().plugin_selections = true;
            let image = atoms::PendingAttachment::image("image/png", "AQID");
            atoms::PENDING_ATTACHMENTS.set(vec![image.clone()]);
            atoms::PENDING_PLUGIN_SELECTIONS.set(vec![PluginSelection::new("alpha")]);
            let quote = quest::Quote::new("Q1", "问题", None);
            target(&quote);
            assert_eq!(probe_commit_input("继续"), "继续");
            assert_eq!(quest::REPLY.state().read().as_ref().unwrap().quote, quote);
            assert_eq!(*atoms::PENDING_ATTACHMENTS.state().read(), vec![image]);
            assert_eq!(
                *atoms::PENDING_PLUGIN_SELECTIONS.state().read(),
                vec![PluginSelection::new("alpha")]
            );
            assert!(atoms::INPUT_HISTORY.state().read().is_empty());
        },
    );
}

#[test]
fn quest_takeback_recovers_reply_with_occupied_composer() {
    use crate::kit::steer_queue::SteerQueueAction;
    use peri_acp_types::messages::MessageContent;
    use peri_acp_types::session::{UserInputQueueItem, UserInputQueueSnapshot, UserInputState};
    isolated(
        "quest_takeback_recovers_reply_with_occupied_composer",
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
        let quote = quest::Quote::new("Q1", "问题", None);
        target(&quote);
        assert_eq!(probe_commit_input("追问"), "追问");
        assert_eq!(
            quest::REPLY.state().read().as_ref().map(|r| &r.quote),
            Some(&quote)
        );
        assert_eq!(quest::REPLY_SENT.state().read().0, 0);
        assert_eq!(
            atoms::NOTIFICATION.state().read().as_ref().unwrap().message,
            crate::i18n::tr("quest-read-only")
        );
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
        let bound = quest::REPLY
            .state()
            .read()
            .clone()
            .expect("旧提交也应绑定新 Quest");
        assert_eq!(bound.quote.id, id);
        assert_eq!(bound.quote.answer, None);
        let quote = quest::Quote::new(id, "第一个任务", None);
        let wire = quote.wire("继续");
        // 等价于提交后的首帧挂载：切换草稿并清除 SWITCHING。
        quest::composer::SWITCHING.set(false);
        atoms::ACP_STATE.state().write().is_loading = true;
        target(&quote);
        assert_eq!(probe_commit_input("继续"), "");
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
            assert!(quest::REPLY.state().read().is_none());
            assert!(!quest::composer::SWITCHING.get());
            assert_eq!(quest::NEW_PROMPT.get(), 0);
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
            target(&quote);
            assert_eq!(probe_commit_input("再问"), "再问");
            assert_eq!(atoms::PENDING_ATTACHMENTS.state().read().len(), 1);
            assert!(quest::REPLY.state().read().is_some());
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
        let quote = quest::Quote::new("Q1", "问题", None);
        target(&quote);
        assert_eq!(probe_commit_input("/clear"), "");
        assert_eq!(
            quest::REPLY.state().read().as_ref().map(|r| &r.quote),
            Some(&quote),
            "本地命令不清除回复目标"
        );
        assert_eq!(probe_commit_input("/compact"), "");
        assert_eq!(
            quest::REPLY.state().read().as_ref().map(|r| &r.quote),
            Some(&quote),
            "本地命令不清除回复目标"
        );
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
fn quest_session_boundary_clears_reply_and_drafts() {
    isolated("quest_session_boundary_clears_reply_and_drafts", || {
        let quote = quest::Quote::new("Q1", "问题", None);
        let epoch = atoms::BRIDGE_RESET_COUNTER.get();
        quest::bind_new_quest("s", epoch, quote);
        let pending = quest::REPLY.state().read().clone().expect("应绑定新 Quest");
        assert!(quest::is_pending_new(&pending));
        quest::DRAFTS.set(["Q2".to_owned()].into_iter().collect());
        quest::REPLY_SENT.set((3, "Q1".into()));
        crate::kit::session_boundary::project_session_boundary(Some("next"));
        assert!(quest::REPLY.state().read().is_none());
        assert!(!quest::is_pending_new(&pending));
        assert!(quest::DRAFTS.state().read().is_empty());
        assert_eq!(quest::REPLY_SENT.state().read().0, 0);
        assert_eq!(quest::REPLY_SENT.state().read().1, "");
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
        for (session, epoch) in [("before", epoch), ("s", epoch.wrapping_add(1))] {
            quest::REPLY.set(Some(quest::ReplyTarget {
                session: session.into(),
                epoch,
                quote: quote.clone(),
            }));
            assert_eq!(probe_commit_input("hello"), "hello");
        }
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn quest_new_image_only_quote_and_wire_include_attachment_label() {
    isolated(
        "quest_new_image_only_quote_and_wire_include_attachment_label",
        || {
            crate::i18n::init(Some("zh-CN"));
            let (tx, mut rx) = unbounded_channel();
            STEER_TX.set(tx).expect("安装入队通道");
            STEERS.state().write().enabled = true;
            let attachment = atoms::PendingAttachment::image("image/png", "AQID");
            atoms::PENDING_ATTACHMENTS.set(vec![attachment.clone()]);

            submit_text(String::new());
            let command = rx.try_recv().expect("图片-only 应创建新 Quest");
            let SteerCommandKind::Enqueue(input) = &command.kind else {
                panic!("新任务应入队");
            };
            assert_eq!(input.original_draft, "");
            assert_eq!(
                steer_state::attachments_from_content(&input.content),
                [attachment]
            );
            let wire = input.content.text_content();
            let (id, body) = quest::parse_user(&wire).expect("新任务应带标记");
            assert_eq!(body, "");
            let bound = quest::REPLY
                .state()
                .read()
                .clone()
                .expect("新 Quest 应绑定输入框");
            assert_eq!(bound.quote.id, id);
            let expected_original = quest::user_text("", 1);
            assert_eq!(bound.quote.original, expected_original);
            assert!(
                bound.quote.original.contains("1 张图片"),
                "{}",
                bound.quote.original
            );

            submit_text("继续".into());
            let follow = rx.try_recv().expect("追问应入队");
            let SteerCommandKind::Enqueue(follow_input) = &follow.kind else {
                panic!("追问应入队");
            };
            let follow_wire = follow_input.content.text_content();
            assert_eq!(follow_wire, bound.quote.wire("继续"));
            assert!(
                follow_wire.contains("> Quest: ") && follow_wire.contains("1 张图片"),
                "{follow_wire}"
            );
        },
    );
}

#[test]
fn quest_new_binds_reply_and_escape_returns_to_new_task() {
    isolated(
        "quest_new_binds_reply_and_escape_returns_to_new_task",
        || {
            crate::i18n::init(Some("zh-CN"));
            let (tx, mut rx) = unbounded_channel();
            STEER_TX.set(tx).expect("安装入队通道");
            STEERS.state().write().enabled = true;

            let initial = render_input_text();
            assert!(initial.contains("新建 Quest"), "{initial}");
            assert!(!initial.contains("回复 · "), "{initial}");

            assert_eq!(probe_commit_input("第一个问题"), "");
            let command = rx.try_recv().expect("应创建新 Quest");
            let SteerCommandKind::Enqueue(first_input) = &command.kind else {
                panic!("新任务应入队");
            };
            let first_wire = first_input.content.text_content();
            let (first_id, first_body) = quest::parse_user(&first_wire).expect("新任务应带标记");
            assert_eq!(first_body, "第一个问题");
            let first_id = first_id.to_owned();
            assert_eq!(quest::NEW_PROMPT.get(), 1);
            let bound = quest::REPLY
                .state()
                .read()
                .clone()
                .expect("新 Quest 应绑定输入框");
            assert_eq!(bound.session, "s");
            assert_eq!(bound.epoch, atoms::BRIDGE_RESET_COUNTER.get());
            assert_eq!(bound.quote.id, first_id);
            assert_eq!(bound.quote.original, "第一个问题");
            assert!(bound.quote.answer.is_none());
            assert!(quest::is_pending_new(&bound));
            assert!(quest::composer::SWITCHING.get());

            let replied = render_input_text();
            assert!(replied.contains("回复 · 第一个问题"), "{replied}");
            assert!(replied.contains("× 取消"), "{replied}");
            assert!(replied.contains("输入回复…"), "{replied}");
            assert!(!replied.contains("新建 Quest"), "{replied}");
            assert!(!quest::composer::SWITCHING.get());

            assert_eq!(probe_commit_input("继续追问"), "");
            let follow = rx.try_recv().expect("第二次 Enter 应作为追问");
            let SteerCommandKind::Enqueue(follow_input) = &follow.kind else {
                panic!("追问应入队");
            };
            let expected_wire = quest::Quote::new(&first_id, "第一个问题", None).wire("继续追问");
            assert_eq!(follow_input.content.text_content(), expected_wire);
            assert_eq!(follow_input.original_draft, "继续追问");
            assert_eq!(quest::REPLY.state().read().as_ref(), Some(&bound));
            assert_eq!(*quest::REPLY_SENT.state().read(), (1, first_id.clone()));
            assert_eq!(quest::NEW_PROMPT.get(), 1);

            let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert!(super::super::quest_composer::handle_cancel_event(
                &esc,
                None,
                Some(&bound),
            ));
            assert!(quest::REPLY.state().read().is_none());
            assert!(!quest::is_pending_new(&bound));
            assert!(quest::composer::SWITCHING.get());
            assert_eq!(quest::NEW_PROMPT.get(), 1);

            let normal = render_input_text();
            assert!(normal.contains("新建 Quest"), "{normal}");
            assert!(!normal.contains("回复 · "), "{normal}");
            assert!(!normal.contains("× 取消"), "{normal}");
            assert!(!quest::composer::SWITCHING.get());

            assert_eq!(probe_commit_input("第二个问题"), "");
            let next = rx.try_recv().expect("取消后应创建新 Quest");
            let SteerCommandKind::Enqueue(second_input) = &next.kind else {
                panic!("新任务应入队");
            };
            let second_wire = second_input.content.text_content();
            let (second_id, second_body) = quest::parse_user(&second_wire).expect("新任务应带标记");
            assert_eq!(second_body, "第二个问题");
            assert_ne!(second_id, first_id);
            assert!(quest::reply_quote(&second_wire).is_none());
            let rebound = quest::REPLY
                .state()
                .read()
                .clone()
                .expect("第二次新建也应绑定");
            assert_eq!(rebound.quote.id, second_id);
            assert_eq!(rebound.quote.original, "第二个问题");
            assert_eq!(quest::NEW_PROMPT.get(), 2);
            assert!(rx.try_recv().is_err());
        },
    );
}

#[test]
fn quest_unavailable_new_steer_restores_normal_composer_without_binding() {
    isolated(
        "quest_unavailable_new_steer_restores_normal_composer_without_binding",
        || {
            crate::i18n::init(Some("zh-CN"));
            STEERS.state().write().enabled = true;
            assert_eq!(probe_commit_input("未连接的新任务"), "");
            assert!(quest::REPLY.state().read().is_none());
            assert!(!quest::composer::SWITCHING.get());
            assert_eq!(quest::NEW_PROMPT.get(), 0);

            let screen = render_input_text();
            assert!(screen.contains("未连接的新任务"), "{screen}");
            assert!(!screen.contains("回复 · "), "{screen}");
            assert!(!screen.contains("× 取消"), "{screen}");
            assert!(quest::REPLY.state().read().is_none());
            assert!(!quest::composer::SWITCHING.get());
            assert_eq!(quest::NEW_PROMPT.get(), 0);
            assert!(
                STEERS
                    .state()
                    .write()
                    .recover("s", atoms::BRIDGE_RESET_COUNTER.get(), true)
                    .is_none()
            );
        },
    );
}

#[test]
fn quest_disconnected_legacy_new_submit_does_not_bind() {
    isolated("quest_disconnected_legacy_new_submit_does_not_bind", || {
        crate::i18n::init(Some("zh-CN"));
        let (tx, rx) = unbounded_channel::<SubmitRequest>();
        drop(rx);
        atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
        assert_eq!(probe_commit_input("断开的旧通道"), "");
        assert!(quest::REPLY.state().read().is_none());
        assert!(!quest::composer::SWITCHING.get());
        assert_eq!(quest::NEW_PROMPT.get(), 0);

        let screen = render_input_text();
        assert!(screen.contains("新建 Quest"), "{screen}");
        assert!(!screen.contains("回复 · "), "{screen}");
    });
}

#[test]
fn quest_commands_without_reply_do_not_bind_new_quest() {
    isolated("quest_commands_without_reply_do_not_bind_new_quest", || {
        let (tx, mut rx) = unbounded_channel();
        atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
        STEERS.state().write().enabled = true;
        atoms::AVAILABLE_SLASH_COMMANDS.set(vec![SlashCommandEntry {
            fullname: "compact".into(),
            level: 1,
            ..Default::default()
        }]);
        assert_eq!(probe_commit_input("/clear"), "");
        assert_eq!(probe_commit_input("/compact"), "");
        assert!(quest::REPLY.state().read().is_none());
        assert!(!quest::composer::SWITCHING.get());
        assert_eq!(quest::NEW_PROMPT.get(), 0);
        assert_eq!(*quest::REPLY_SENT.state().read(), (0, String::new()));
        assert!(quest::DRAFTS.state().read().is_empty());
        assert!(matches!(
            rx.try_recv(),
            Ok(SubmitRequest::SessionControl(
                super::SessionControlRequest::Clear
            ))
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(SubmitRequest::AgentText { text, .. }) if text == "/compact"
        ));
        assert!(rx.try_recv().is_err());
    });
}

#[test]
fn quest_turn_rollback_releases_new_quest_binding() {
    isolated("quest_turn_rollback_releases_new_quest_binding", || {
        crate::i18n::init(Some("zh-CN"));
        let (tx, mut rx) = unbounded_channel();
        STEER_TX.set(tx).expect("安装入队通道");
        STEERS.state().write().enabled = true;
        assert_eq!(probe_commit_input("回滚问题"), "");
        let command = rx.try_recv().expect("应入队");
        let SteerCommandKind::Enqueue(input) = &command.kind else {
            panic!("新任务应入队");
        };
        let wire = input.content.text_content();
        let (id, _) = quest::parse_user(&wire).expect("新任务标记");
        let bound = quest::REPLY.state().read().clone().expect("应绑定新 Quest");
        assert_eq!(bound.quote.id, id);
        assert!(quest::is_pending_new(&bound));

        let restore = crate::kit::atoms::INPUT_RESTORE_TEXT.get_or_init(Default::default);
        *restore.lock() = Some(wire);
        crate::kit::atoms::RENDER_HEARTBEAT
            .set(crate::kit::atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
        let screen = render_input_text();
        assert!(screen.contains("回滚问题"), "{screen}");
        assert!(!screen.contains("回复 · "), "{screen}");
        assert!(quest::REPLY.state().read().is_none());
        assert!(!quest::is_pending_new(&bound));
        assert!(restore.lock().is_none(), "回滚文本应被消费");
    });
}

#[test]
fn quest_rejected_new_submit_releases_binding_and_restores_draft() {
    isolated(
        "quest_rejected_new_submit_releases_binding_and_restores_draft",
        || {
            crate::i18n::init(Some("zh-CN"));
            let (tx, mut rx) = unbounded_channel();
            STEER_TX.set(tx).expect("安装入队通道");
            STEERS.state().write().enabled = true;
            assert_eq!(probe_commit_input("稍后被拒绝"), "");
            let command = rx.try_recv().expect("应入队");
            let SteerCommandKind::Enqueue(input) = &command.kind else {
                panic!("新任务应入队");
            };
            let wire = input.content.text_content();
            let (id, _) = quest::parse_user(&wire).expect("新任务标记");
            let bound = quest::REPLY.state().read().clone().expect("应绑定新 Quest");
            assert_eq!(bound.quote.id, id);
            assert!(quest::is_pending_new(&bound));

            STEERS.state().write().reject(&command, true);
            let screen = render_input_text();
            assert!(screen.contains("稍后被拒绝"), "{screen}");
            assert!(!screen.contains("回复 · "), "{screen}");
            assert!(quest::REPLY.state().read().is_none());
            assert!(!quest::is_pending_new(&bound));
            assert!(!quest::composer::SWITCHING.get());
            assert_eq!(quest::NEW_PROMPT.get(), 1);
            assert!(
                STEERS
                    .state()
                    .write()
                    .recover("s", atoms::BRIDGE_RESET_COUNTER.get(), true)
                    .is_none()
            );
            assert!(rx.try_recv().is_err());
        },
    );
}

#[test]
fn same_input_area_escape_restores_normal_new_quest_draft() {
    isolated(
        "same_input_area_escape_restores_normal_new_quest_draft",
        || {
            crate::i18n::init(Some("zh-CN"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            let quote = quest::Quote::new("Q1", "第一个问题", None);
            let wire = quote.wire("未发送的追问");
            let screen = render_scripted_input(
                move |frame| match frame {
                    0 => {
                        let restore = atoms::INPUT_RESTORE_TEXT.get_or_init(Default::default);
                        *restore.lock() = Some("普通草稿".to_owned());
                        atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                    }
                    1 => quest::bind_new_quest("s", epoch, quote.clone()),
                    2 => {
                        assert_eq!(
                            quest::REPLY
                                .state()
                                .read()
                                .as_ref()
                                .map(|target| target.quote.id.as_str()),
                            Some("Q1")
                        );
                        assert!(!quest::composer::SWITCHING.get());
                        let restore = atoms::INPUT_RESTORE_TEXT.get_or_init(Default::default);
                        *restore.lock() = Some(wire.clone());
                        atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                    }
                    3 => {
                        let active = quest::REPLY
                            .state()
                            .read()
                            .clone()
                            .expect("回复目标应仍然有效");
                        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                        assert!(super::super::quest_composer::handle_cancel_event(
                            &esc,
                            None,
                            Some(&active),
                        ));
                        assert!(quest::REPLY.state().read().is_none());
                        assert!(quest::composer::SWITCHING.get());
                    }
                    _ => {}
                },
                4,
            );
            assert!(screen.contains("普通草稿"), "{screen}");
            assert!(!screen.contains("回复 · "), "{screen}");
            assert!(!screen.contains("× 取消"), "{screen}");
            assert!(!quest::composer::SWITCHING.get());
            assert!(quest::REPLY.state().read().is_none());
            assert!(quest::DRAFTS.state().read().contains("Q1"));
        },
    );
}

#[test]
fn same_input_area_escape_restores_new_quest_placeholder() {
    isolated(
        "same_input_area_escape_restores_new_quest_placeholder",
        || {
            crate::i18n::init(Some("zh-CN"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            let quote = quest::Quote::new("Q1", "第一个问题", None);
            let wire = quote.wire("未发送的追问");
            let screen = render_scripted_input(
                move |frame| match frame {
                    1 => quest::bind_new_quest("s", epoch, quote.clone()),
                    2 => {
                        let restore = atoms::INPUT_RESTORE_TEXT.get_or_init(Default::default);
                        *restore.lock() = Some(wire.clone());
                        atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                    }
                    3 => {
                        let active = quest::REPLY
                            .state()
                            .read()
                            .clone()
                            .expect("回复目标应仍然有效");
                        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                        assert!(super::super::quest_composer::handle_cancel_event(
                            &esc,
                            None,
                            Some(&active),
                        ));
                    }
                    _ => {}
                },
                4,
            );
            assert!(screen.contains("新建 Quest"), "{screen}");
            assert!(!screen.contains("回复 · "), "{screen}");
            assert!(!screen.contains("× 取消"), "{screen}");
            assert!(!quest::composer::SWITCHING.get());
            assert!(quest::REPLY.state().read().is_none());
            assert!(quest::DRAFTS.state().read().contains("Q1"));
        },
    );
}

#[test]
fn same_input_area_switch_back_restores_unsent_reply_draft() {
    isolated(
        "same_input_area_switch_back_restores_unsent_reply_draft",
        || {
            crate::i18n::init(Some("zh-CN"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            let quote = quest::Quote::new("Q1", "第一个问题", None);
            let wire = quote.wire("未发送的追问");
            let screen = render_scripted_input(
                move |frame| match frame {
                    1 => quest::bind_new_quest("s", epoch, quote.clone()),
                    2 => {
                        let restore = atoms::INPUT_RESTORE_TEXT.get_or_init(Default::default);
                        *restore.lock() = Some(wire.clone());
                        atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                    }
                    3 => {
                        let active = quest::REPLY
                            .state()
                            .read()
                            .clone()
                            .expect("回复目标应仍然有效");
                        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                        assert!(super::super::quest_composer::handle_cancel_event(
                            &esc,
                            None,
                            Some(&active),
                        ));
                    }
                    4 => {
                        assert!(quest::REPLY.state().read().is_none());
                        assert!(quest::DRAFTS.state().read().contains("Q1"));
                        quest::select_reply("s", epoch, quote.clone());
                    }
                    _ => {}
                },
                5,
            );
            assert!(screen.contains("回复 · 第一个问题"), "{screen}");
            assert!(screen.contains("未发送的追问"), "{screen}");
            assert!(!screen.contains("新建 Quest"), "{screen}");
            let rebound = quest::REPLY
                .state()
                .read()
                .clone()
                .expect("应恢复 Q1 回复目标");
            assert_eq!(rebound.quote.id, "Q1");
            assert_eq!(rebound.quote.original, "第一个问题");
        },
    );
}

#[test]
fn chat_session_skips_wire_even_when_beta_is_on() {
    isolated("chat_session_skips_wire_even_when_beta_is_on", || {
        let (tx, mut rx) = unbounded_channel();
        atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
        let (local, mut bubbles) = unbounded_channel();
        atoms::install_local_event_tx(local);
        *atoms::VIEW_MODELS.state().write() = crate::kit::atoms::ViewModelsSnapshot {
            items: im::Vector::from(vec![
                crate::kit::tui_render_unit::TuiRenderUnit::TuiUserBubble(
                    crate::kit::tui_render_unit::TuiUserBubble::new("旧聊天".into()),
                ),
            ]),
            generation: 1,
        };
        assert!(quest::enabled());
        assert!(!quest::session_active());
        submit_text("你好".into());
        let SubmitRequest::AgentText {
            text, quest: mode, ..
        } = rx.try_recv().expect("普通提交")
        else {
            panic!("应下发文本");
        };
        assert_eq!(text, "你好");
        assert!(quest::parse_user(&text).is_none());
        assert_eq!(
            mode,
            Some(quest::QuestRequestMode {
                session: "s".to_owned(),
                epoch: atoms::BRIDGE_RESET_COUNTER.get(),
                quest: false,
            }),
            "提交携带实际 wire 判定，等待 consumer 接受"
        );
        let AcpEventData::LocalUserBubble { text: visible, .. } =
            bubbles.try_recv().expect("本地气泡").event
        else {
            panic!("不是本地气泡");
        };
        assert_eq!(visible, "你好");
        assert_eq!(quest::NEW_PROMPT.get(), 0);
        assert!(quest::REPLY.state().read().is_none());
        assert_eq!(
            atoms::SESSION_QUEST_MODE.state().read().mode,
            None,
            "提交本身不固定模式"
        );
        quest::record_request_mode(mode.as_ref().expect("模式判定"), "s");
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
    });
}

#[test]
fn quest_session_keeps_wire_even_when_beta_is_off() {
    isolated("quest_session_keeps_wire_even_when_beta_is_off", || {
        quest::apply_quest_mode_beta(false);
        assert!(!quest::enabled());
        let (tx, mut rx) = unbounded_channel();
        atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
        *atoms::VIEW_MODELS.state().write() = crate::kit::atoms::ViewModelsSnapshot {
            items: im::Vector::from(vec![
                crate::kit::tui_render_unit::TuiRenderUnit::TuiUserBubble(
                    crate::kit::tui_render_unit::TuiUserBubble::new("[Q1] 旧任务".into()),
                ),
            ]),
            generation: 1,
        };
        assert!(quest::session_active());
        submit_text("新任务".into());
        let SubmitRequest::AgentText {
            text, quest: mode, ..
        } = rx.try_recv().expect("应下发文本")
        else {
            panic!("应下发文本");
        };
        let (id, body) = quest::parse_user(&text).expect("Quest 会话仍带信封");
        assert_ne!(id, "Q1");
        assert_eq!(body, "新任务");
        assert_eq!(quest::NEW_PROMPT.get(), 1);
        assert_eq!(
            atoms::SESSION_QUEST_MODE.state().read().mode,
            None,
            "提交本身不固定模式"
        );
        assert_eq!(mode.as_ref().map(|mode| mode.quest), Some(true));
        quest::record_request_mode(mode.as_ref().expect("模式判定"), "s");
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
    });
}

#[test]
fn remote_command_does_not_decide_session_mode() {
    isolated("remote_command_does_not_decide_session_mode", || {
        let (tx, mut rx) = unbounded_channel();
        atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
        atoms::AVAILABLE_SLASH_COMMANDS.set(vec![SlashCommandEntry {
            fullname: "compact".into(),
            level: 1,
            ..Default::default()
        }]);
        assert!(quest::session_active(), "新会话默认沿用启动 beta");
        submit_text("/compact".into());
        let SubmitRequest::AgentText {
            text, quest: mode, ..
        } = rx.try_recv().expect("命令下发")
        else {
            panic!("应下发文本");
        };
        assert_eq!(text, "/compact");
        assert_eq!(mode, None, "远程命令不携带模式判定");
        assert_eq!(
            atoms::SESSION_QUEST_MODE.state().read().mode,
            None,
            "远程命令不决定会话模式"
        );
        quest::apply_quest_mode_beta(false);
        assert!(!quest::session_active());
    });
}

#[test]
fn restoring_old_quest_session_waits_for_history_before_pinning() {
    isolated(
        "restoring_old_quest_session_waits_for_history_before_pinning",
        || {
            let (tx, mut rx) = unbounded_channel();
            atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
            quest::apply_quest_mode_beta(false);
            crate::kit::session_boundary::project_session_boundary(Some("restored-quest"));
            assert!(
                !quest::session_active(),
                "历史未到、无标记时仅按 beta 临时显示"
            );
            submit_text("立即追问".into());
            let SubmitRequest::AgentText { quest: mode, .. } = rx.try_recv().expect("提交")
            else {
                panic!("应下发文本");
            };
            let mode = mode.expect("提交携带模式判定");
            assert!(!mode.quest);
            assert_eq!(mode.session, "restored-quest");
            quest::record_request_mode(&mode, "restored-quest");
            assert_eq!(
                atoms::SESSION_QUEST_MODE.state().read().mode,
                None,
                "历史到达前不得固定 beta 回退"
            );
            assert_eq!(marker_quest("restored-quest"), None);

            *atoms::VIEW_MODELS.state().write() = user_history("[Qold] 旧任务");
            quest::sync_session_mode();
            assert!(quest::session_active(), "旧 Quest 会话应随历史纠正为 Quest");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
            assert_eq!(marker_quest("restored-quest"), Some(true));
        },
    );
}

#[test]
fn restoring_old_chat_session_beta_on_does_not_pin_provisional_quest() {
    isolated(
        "restoring_old_chat_session_beta_on_does_not_pin_provisional_quest",
        || {
            let (tx, mut rx) = unbounded_channel();
            atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
            assert!(quest::enabled());
            crate::kit::session_boundary::project_session_boundary(Some("restored-chat"));
            assert!(
                quest::session_active(),
                "历史未到、无标记时临时沿用启动 beta"
            );
            submit_text("立即聊天".into());
            let SubmitRequest::AgentText { quest: mode, .. } = rx.try_recv().expect("提交")
            else {
                panic!("应下发文本");
            };
            let mode = mode.expect("提交携带模式判定");
            assert!(mode.quest, "实际 wire 仍是临时 Quest 信封");
            quest::record_request_mode(&mode, "restored-chat");
            assert_eq!(
                atoms::SESSION_QUEST_MODE.state().read().mode,
                None,
                "历史到达前不得把 beta 回退固定"
            );
            assert_eq!(marker_quest("restored-chat"), None);

            *atoms::VIEW_MODELS.state().write() = user_history("旧聊天");
            quest::sync_session_mode();
            assert!(!quest::session_active(), "旧 Chat 会话应随历史纠正为 Chat");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
            assert_eq!(marker_quest("restored-chat"), Some(false));
        },
    );
}

#[test]
fn new_session_first_accepted_request_pins_immediately() {
    isolated(
        "new_session_first_accepted_request_pins_immediately",
        || {
            let (tx, mut rx) = unbounded_channel();
            atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
            crate::kit::session_boundary::project_session_boundary_new(Some("fresh-session"));
            quest::apply_quest_mode_beta(false);
            submit_text("新会话第一句".into());
            let SubmitRequest::AgentText { quest: mode, .. } = rx.try_recv().expect("提交")
            else {
                panic!("应下发文本");
            };
            let mode = mode.expect("提交携带模式判定");
            assert!(!mode.quest);
            quest::record_request_mode(&mode, "fresh-session");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
            assert_eq!(marker_quest("fresh-session"), Some(false));
        },
    );
}

#[test]
fn chat_first_text_starting_with_quest_marker_is_not_forced_to_quest() {
    isolated(
        "chat_first_text_starting_with_quest_marker_is_not_forced_to_quest",
        || {
            let (tx, mut rx) = unbounded_channel();
            atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
            *atoms::VIEW_MODELS.state().write() = user_history("旧聊天");
            assert!(!quest::session_active());
            let literal = "[Q1] 这是用户自己的开头";
            submit_text(literal.into());
            let SubmitRequest::AgentText {
                text, quest: mode, ..
            } = rx.try_recv().expect("提交")
            else {
                panic!("应下发文本");
            };
            assert_eq!(text, literal, "Chat 不得替用户生成 Quest 信封");
            assert!(quest::parse_user(&text).is_some(), "文本恰好可被旧判定误认");
            let mode = mode.expect("提交携带模式判定");
            assert!(!mode.quest, "模式按实际 wire 是否生成判定");
            quest::record_request_mode(&mode, "s");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
            assert_eq!(marker_quest("s"), Some(false));
            assert!(!quest::session_active());
        },
    );
}

#[test]
fn rejected_submission_does_not_pin_or_write_marker() {
    isolated("rejected_submission_does_not_pin_or_write_marker", || {
        let (tx, rx) = unbounded_channel::<SubmitRequest>();
        drop(rx);
        atoms::SUBMIT_TX.set(tx).expect("安装普通提交通道");
        submit_text("被本地拒绝".into());
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
        assert_eq!(marker_quest("s"), None);

        STEERS.state().write().enabled = true;
        submit_text("没有入队通道".into());
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
        assert_eq!(marker_quest("s"), None);
        STEERS.state().write().enabled = false;
    });
}

#[test]
fn mode_change_to_chat_clears_quest_composer_state() {
    isolated("mode_change_to_chat_clears_quest_composer_state", || {
        crate::i18n::init(Some("zh-CN"));
        crate::kit::session_boundary::project_session_boundary_new(Some("s"));
        let epoch = atoms::BRIDGE_RESET_COUNTER.get();
        let quote = quest::Quote::new("Q1", "旧问题", None);
        let screen = render_scripted_input(
            move |frame| match frame {
                0 => quest::bind_new_quest("s", epoch, quote.clone()),
                1 => {
                    assert!(quest::REPLY.state().read().is_some());
                    quest::DRAFTS.set(["Q2".to_owned()].into_iter().collect());
                    *atoms::VIEW_MODELS.state().write() = user_history("旧聊天");
                    quest::sync_session_mode();
                    atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                }
                _ => {}
            },
            5,
        );
        assert!(!quest::session_active());
        assert!(quest::REPLY.state().read().is_none());
        assert!(quest::DRAFTS.state().read().is_empty());
        assert!(!screen.contains("回复 · "), "{screen}");
    });
}

#[test]
fn mode_change_to_quest_clears_stale_chat_state_and_preserves_draft() {
    isolated(
        "mode_change_to_quest_clears_stale_chat_state_and_preserves_draft",
        || {
            crate::i18n::init(Some("zh-CN"));
            quest::apply_quest_mode_beta(false);
            crate::kit::session_boundary::project_session_boundary(Some("s"));
            quest::REPLY.set(Some(quest::ReplyTarget {
                session: "s".to_owned(),
                epoch: atoms::BRIDGE_RESET_COUNTER.get(),
                quote: quest::Quote::new("Q1", "旧问题", None),
            }));
            quest::DRAFTS.set(["Q1".to_owned()].into_iter().collect());
            let screen = render_scripted_input(
                move |frame| match frame {
                    0 => {
                        let restore = atoms::INPUT_RESTORE_TEXT.get_or_init(Default::default);
                        *restore.lock() = Some("普通草稿".to_owned());
                        atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                    }
                    2 => {
                        *atoms::VIEW_MODELS.state().write() = user_history("[Qold] 旧任务");
                        quest::sync_session_mode();
                        atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                    }
                    _ => {}
                },
                6,
            );
            assert!(quest::session_active());
            assert!(quest::REPLY.state().read().is_none());
            assert!(quest::DRAFTS.state().read().is_empty());
            assert!(screen.contains("普通草稿"), "{screen}");
        },
    );
}
