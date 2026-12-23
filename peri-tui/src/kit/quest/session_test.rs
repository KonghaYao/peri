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
    const CASE: &str = "PERI_QUEST_SESSION_CASE";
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

#[test]
fn resolver_prefers_pin_then_mark_then_history_then_beta() {
    let resolved = |pin, mark, history, beta| resolve_session_mode(pin, mark, history, beta);
    assert_eq!(
        resolved(None, None, None, false),
        ResolvedSessionMode {
            mode: false,
            decided: false
        }
    );
    assert_eq!(
        resolved(None, None, None, true),
        ResolvedSessionMode {
            mode: true,
            decided: false
        }
    );
    assert_eq!(
        resolved(None, None, Some(false), true),
        ResolvedSessionMode {
            mode: false,
            decided: true
        }
    );
    assert_eq!(
        resolved(None, None, Some(true), false),
        ResolvedSessionMode {
            mode: true,
            decided: true
        }
    );
    assert!(resolved(None, Some(true), Some(false), false).mode);
    assert!(!resolved(Some(false), Some(true), Some(true), true).mode);
    assert!(resolved(Some(true), Some(false), Some(false), false).mode);
}

#[test]
fn history_mode_reads_the_first_user_bubble_or_an_isolated_replay() {
    assert_eq!(mode_from_units(&[]), None);
    assert_eq!(mode_from_units(&[assistant("plain answer")]), None);
    assert_eq!(mode_from_units(&[user("ordinary")]), Some(false));
    assert_eq!(mode_from_units(&[user("[Qabc] question")]), Some(true));
    assert_eq!(
        mode_from_units(&[user("[Qabc]\n> Quest: q\n\nfollow up")]),
        Some(true)
    );
    assert_eq!(
        mode_from_units(&[user("ordinary"), user("[Qabc] later")]),
        Some(false)
    );
    assert_eq!(
        mode_from_units(&[user("[Qabc] first"), user("ordinary")]),
        Some(true)
    );
    assert_eq!(
        mode_from_units(&[assistant("[replay:Qabc] answer")]),
        Some(true)
    );
    assert_eq!(
        mode_from_units(&[user("ordinary"), assistant("[replay:Qabc] answer")]),
        Some(false)
    );
}

#[test]
fn marker_is_tiny_atomic_and_hashed_by_session() {
    let home = tempfile::tempdir().expect("临时目录");
    let session = "../../not/a/file";
    let path = mark_path(home.path(), session);
    assert_eq!(
        path.parent().unwrap(),
        home.path().join(".peri/quest-sessions")
    );
    let name = path.file_name().unwrap().to_string_lossy();
    assert_eq!(name.len(), 64 + ".json".len());
    assert!(name.ends_with(".json"));
    assert!(!name.contains(session));
    assert_ne!(mark_path(home.path(), "other"), path);

    assert_eq!(read(&path).unwrap(), None);
    write(&path, true).expect("写入标记");
    assert_eq!(read(&path).unwrap(), Some(true));
    assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"quest":true}"#);
    write(&path, false).expect("覆盖标记");
    assert_eq!(read(&path).unwrap(), Some(false));
    assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"quest":false}"#);
}

#[test]
fn damaged_marker_and_write_failures_are_reported() {
    let home = tempfile::tempdir().expect("临时目录");
    let path = mark_path(home.path(), "damaged");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"{").unwrap();
    assert!(read(&path).is_err());

    let blocked = home.path().join("blocked");
    fs::write(&blocked, b"not a directory").unwrap();
    let unwritable = blocked.join("session.json");
    assert!(write(&unwritable, true).is_err());
}

#[test]
fn empty_history_uses_startup_beta() {
    isolated("empty_history_uses_startup_beta", || {
        atoms::ACTIVE_SESSION_ID.set("beta-session".into());
        crate::kit::quest::apply_quest_mode_beta(true);
        assert!(session_active());
        crate::kit::quest::apply_quest_mode_beta(false);
        assert!(!session_active());
    });
}

#[test]
fn first_request_pins_mode_across_history_and_beta() {
    isolated("first_request_pins_mode_across_history_and_beta", || {
        crate::kit::quest::apply_quest_mode_beta(true);
        atoms::ACTIVE_SESSION_ID.set("pinned".into());
        record_request_mode(&request("pinned", false), "pinned");
        assert_eq!(read_mark("pinned"), Some(false));
        assert!(!session_active());

        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qabc] quest bubble")]);
        assert!(
            !session_active(),
            "pinned chat mode ignores later snapshots"
        );

        atoms::ACTIVE_SESSION_ID.set("other-session".into());
        *atoms::VIEW_MODELS.state().write() = snapshot(Vec::new());
        assert!(session_active(), "another session must not inherit the pin");

        atoms::ACTIVE_SESSION_ID.set("pinned".into());
        fs::remove_file(path("pinned").unwrap()).unwrap();
        atoms::BRIDGE_RESET_COUNTER.set(atoms::BRIDGE_RESET_COUNTER.get().wrapping_add(1));
        *atoms::VIEW_MODELS.state().write() = snapshot(Vec::new());
        assert!(session_active(), "new epoch must drop the previous pin");
    });
}

#[test]
fn restored_history_infers_pins_and_backfills_marker() {
    isolated("restored_history_infers_pins_and_backfills_marker", || {
        crate::kit::quest::apply_quest_mode_beta(true);
        atoms::ACTIVE_SESSION_ID.set("restored-chat".into());
        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("ordinary")]);
        sync_session_mode();
        assert!(!session_active());
        assert_eq!(read_mark("restored-chat"), Some(false));
        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qabc] later")]);
        sync_session_mode();
        assert!(!session_active(), "inferred mode must stay pinned");

        crate::kit::quest::apply_quest_mode_beta(false);
        atoms::ACTIVE_SESSION_ID.set("restored-quest".into());
        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qabc] question")]);
        sync_session_mode();
        assert!(session_active());
        assert_eq!(read_mark("restored-quest"), Some(true));
    });
}

#[test]
fn boundary_preloads_marker_and_clears_stale_pin() {
    isolated("boundary_preloads_marker_and_clears_stale_pin", || {
        crate::kit::quest::apply_quest_mode_beta(false);
        write_mark("quest-target", true).unwrap();
        atoms::ACTIVE_SESSION_ID.set("old".into());
        record_request_mode(&request("old", false), "old");
        assert!(!session_active());

        crate::kit::session_boundary::project_session_boundary(Some("quest-target"));
        assert!(session_active());

        write_mark("chat-target", false).unwrap();
        crate::kit::quest::apply_quest_mode_beta(true);
        crate::kit::session_boundary::project_session_boundary(Some("chat-target"));
        assert!(!session_active(), "same-id reload must read the marker");

        crate::kit::session_boundary::project_session_boundary(Some("fresh"));
        assert!(
            session_active(),
            "unmarked session falls back to startup beta"
        );
    });
}

#[test]
fn damaged_marker_falls_back_to_history() {
    isolated("damaged_marker_falls_back_to_history", || {
        crate::kit::quest::apply_quest_mode_beta(true);
        let path = path("damaged").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{").unwrap();
        atoms::ACTIVE_SESSION_ID.set("damaged".into());
        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("ordinary")]);
        session_boundary("damaged");
        assert!(!session_active());
        assert_eq!(
            read(&path).unwrap(),
            Some(false),
            "inference repairs the marker"
        );
    });
}

// 依赖临时 HOME 封住 quest-sessions 目录；Windows 的 dirs::home_dir 走 profile API，无法隔离。
#[cfg(unix)]
#[test]
fn unwritable_marker_does_not_block_and_falls_back_to_history() {
    isolated(
        "unwritable_marker_does_not_block_and_falls_back_to_history",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            let home = dirs::home_dir().expect("HOME");
            fs::create_dir_all(home.join(".peri")).unwrap();
            fs::write(home.join(".peri/quest-sessions"), b"blocked").unwrap();
            atoms::ACTIVE_SESSION_ID.set("no-store".into());
            record_request_mode(&request("no-store", true), "no-store");
            assert!(session_active());

            atoms::SESSION_QUEST_MODE.set(Default::default());
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qabc] question")]);
            session_boundary("no-store");
            assert!(session_active());
        },
    );
}

#[test]
fn slash_session_ids_stay_inside_the_marker_directory() {
    isolated("slash_session_ids_stay_inside_the_marker_directory", || {
        atoms::ACTIVE_SESSION_ID.set("../../remote/session".into());
        record_request_mode(
            &request("../../remote/session", true),
            "../../remote/session",
        );
        let path = path("../../remote/session").unwrap();
        assert!(path.starts_with(dirs::home_dir().unwrap().join(".peri/quest-sessions")));
        assert_eq!(read(&path).unwrap(), Some(true));
    });
}

#[test]
fn reset_clears_composer_while_beta_is_off() {
    isolated("reset_clears_composer_while_beta_is_off", || {
        crate::kit::quest::apply_quest_mode_beta(false);
        crate::kit::quest::REPLY.set(Some(crate::kit::quest::ReplyTarget {
            session: "s".into(),
            epoch: 0,
            quote: crate::kit::quest::Quote::new("Q1", "question", None),
        }));
        crate::kit::quest::DRAFTS.set(["Q1".to_owned()].into_iter().collect());
        crate::kit::quest::REPLY_SENT.set((2, "Q1".into()));
        crate::kit::quest::reset();
        assert!(crate::kit::quest::REPLY.state().read().is_none());
        assert!(crate::kit::quest::DRAFTS.state().read().is_empty());
        assert_eq!(
            *crate::kit::quest::REPLY_SENT.state().read(),
            (0, String::new())
        );
    });
}

fn render_session_column() -> String {
    use ratatui_kit::prelude::*;
    let plan = crate::kit::layout::layout_plan(24);
    let grid = crate::kit::message_area::grid::GridSpec::grid_for(80);
    let buffer = ratatui_kit::test_util::render_frames(
        element!(
            crate::kit::layout::SessionColumn(
                plan: plan,
                bottom_rows: 0u16,
                term_h: 24u16,
                grid: grid
            )
        ),
        80,
        24,
        3,
    );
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

#[test]
fn surface_follows_session_mode_not_beta() {
    isolated("surface_follows_session_mode_not_beta", || {
        crate::i18n::init(Some("en"));
        peri_theme::atoms::init_theme_atoms(std::sync::Arc::new(peri_theme::builtin::dark_theme()));
        atoms::TERMINAL_CAPS.set(crate::kit::terminal_caps::detect_caps());
        atoms::BRIDGE_RESET_COUNTER.set(0);

        crate::kit::quest::apply_quest_mode_beta(true);
        atoms::ACTIVE_SESSION_ID.set("chat-surface".into());
        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("hello chat")]);
        let chat = render_session_column();
        assert!(chat.contains("hello chat"), "{chat}");
        assert!(!chat.contains(&crate::i18n::tr("quest-all")), "{chat}");

        crate::kit::quest::apply_quest_mode_beta(false);
        atoms::BRIDGE_RESET_COUNTER.set(atoms::BRIDGE_RESET_COUNTER.get().wrapping_add(1));
        atoms::ACTIVE_SESSION_ID.set("quest-surface".into());
        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qabc] hello quest")]);
        let quest = render_session_column();
        assert!(quest.contains(&crate::i18n::tr("quest-all")), "{quest}");
        assert!(quest.contains("hello quest"), "{quest}");
        assert!(!quest.contains("[Qabc]"), "{quest}");
    });
}

#[test]
fn session_active_is_read_only_and_sync_persists_history_mode() {
    isolated(
        "session_active_is_read_only_and_sync_persists_history_mode",
        || {
            crate::kit::quest::apply_quest_mode_beta(false);
            atoms::ACTIVE_SESSION_ID.set("read-only".into());
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qabc] quest bubble")]);
            assert!(session_active());
            assert_eq!(
                atoms::SESSION_QUEST_MODE.state().read().mode,
                None,
                "渲染读取不得写 pin"
            );
            assert_eq!(read_mark("read-only"), None, "渲染读取不得落盘");
            sync_session_mode();
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
            assert_eq!(read_mark("read-only"), Some(true));
        },
    );
}

#[test]
fn record_request_mode_ignores_stale_identity() {
    isolated("record_request_mode_ignores_stale_identity", || {
        crate::kit::quest::apply_quest_mode_beta(false);
        crate::kit::session_boundary::project_session_boundary_new(Some("current"));
        let epoch = atoms::BRIDGE_RESET_COUNTER.get();
        record_request_mode(
            &QuestRequestMode {
                session: "current".into(),
                epoch: epoch.wrapping_add(1),
                quest: true,
            },
            "current",
        );
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
        assert_eq!(read_mark("current"), None);
        record_request_mode(
            &QuestRequestMode {
                session: "other".into(),
                epoch,
                quest: true,
            },
            "current",
        );
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
        assert_eq!(read_mark("current"), None);
        record_request_mode(
            &QuestRequestMode {
                session: "current".into(),
                epoch,
                quest: true,
            },
            "other",
        );
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
        assert_eq!(read_mark("current"), None);
    });
}

#[test]
fn remote_command_live_bubble_does_not_pin_mode() {
    isolated("remote_command_live_bubble_does_not_pin_mode", || {
        crate::kit::quest::apply_quest_mode_beta(true);
        crate::kit::session_boundary::project_session_boundary(Some("command-session"));
        note_live_submission("/compact");
        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("/compact")]);
        sync_session_mode();
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
        assert_eq!(read_mark("command-session"), None);
    });
}

#[test]
fn new_session_live_bubble_does_not_pin_before_consumer_accepts() {
    isolated(
        "new_session_live_bubble_does_not_pin_before_consumer_accepts",
        || {
            crate::kit::quest::apply_quest_mode_beta(false);
            crate::kit::session_boundary::project_session_boundary_new(Some("new-live"));
            note_live_submission("hello");
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("hello")]);
            sync_session_mode();
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
            assert_eq!(read_mark("new-live"), None);
        },
    );
}

#[test]
fn live_local_bubble_before_history_does_not_fix_mode() {
    isolated("live_local_bubble_before_history_does_not_fix_mode", || {
        crate::kit::quest::apply_quest_mode_beta(false);
        crate::kit::session_boundary::project_session_boundary(Some("live-quest"));
        note_live_submission("立即追问");
        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("立即追问")]);
        sync_session_mode();
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
        assert_eq!(read_mark("live-quest"), None);
        *atoms::VIEW_MODELS.state().write() =
            snapshot(vec![user("立即追问"), user("[Qold] old quest")]);
        sync_session_mode();
        assert!(session_active());
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
        assert_eq!(read_mark("live-quest"), Some(true));

        crate::kit::quest::apply_quest_mode_beta(true);
        crate::kit::session_boundary::project_session_boundary(Some("live-chat"));
        note_live_submission("[Qnew] 立即聊天");
        *atoms::VIEW_MODELS.state().write() =
            snapshot(vec![user("[Qnew] 立即聊天"), user("old chat")]);
        sync_session_mode();
        assert!(!session_active());
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
        assert_eq!(read_mark("live-chat"), Some(false));
    });
}

#[test]
fn restoring_flag_prevents_beta_pin() {
    isolated("restoring_flag_prevents_beta_pin", || {
        crate::kit::quest::apply_quest_mode_beta(false);
        crate::kit::session_boundary::project_session_boundary(Some("restoring-flag"));
        let epoch = atoms::BRIDGE_RESET_COUNTER.get();
        atoms::SESSION_RESTORING.set(true);
        record_request_mode(
            &QuestRequestMode {
                session: "restoring-flag".into(),
                epoch,
                quest: false,
            },
            "restoring-flag",
        );
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
        assert_eq!(read_mark("restoring-flag"), None);
        atoms::SESSION_RESTORING.set(false);
    });
}

#[test]
fn restored_pending_history_does_not_pin_beta_on_first_request() {
    isolated(
        "restored_pending_history_does_not_pin_beta_on_first_request",
        || {
            crate::kit::quest::apply_quest_mode_beta(false);
            crate::kit::session_boundary::project_session_boundary(Some("pending-quest"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            assert!(!session_active());
            record_request_mode(
                &QuestRequestMode {
                    session: "pending-quest".into(),
                    epoch,
                    quest: false,
                },
                "pending-quest",
            );
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, None);
            assert_eq!(read_mark("pending-quest"), None);

            *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("[Qold] old quest")]);
            sync_session_mode();
            assert!(session_active());
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
            assert_eq!(read_mark("pending-quest"), Some(true));
        },
    );
}

use ratatui_kit::prelude::{AnyElement, Component, ComponentUpdater, Hooks, Props};

type SessionFrameScript = Box<dyn FnMut(usize)>;

thread_local! {
    static SESSION_FRAME_SCRIPT: std::cell::RefCell<Option<SessionFrameScript>> =
        const { std::cell::RefCell::new(None) };
}

#[derive(Default, Props)]
struct SurfaceHarnessProps<'children> {
    children: Vec<AnyElement<'children>>,
}

struct SurfaceHarness {
    frame: usize,
}

impl Component for SurfaceHarness {
    type Props<'children> = SurfaceHarnessProps<'children>;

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
        SESSION_FRAME_SCRIPT.with(|slot| {
            if let Some(script) = slot.borrow_mut().as_mut() {
                script(frame);
            }
        });
        updater.update_children(&mut props.children, None);
    }
}

fn render_session_scripted(script: impl FnMut(usize) + 'static, frames: usize) -> String {
    SESSION_FRAME_SCRIPT.with(|slot| *slot.borrow_mut() = Some(Box::new(script)));
    let plan = crate::kit::layout::layout_plan(24);
    let grid = crate::kit::message_area::grid::GridSpec::grid_for(80);
    let buffer = ratatui_kit::test_util::render_frames(
        ratatui_kit::element!(SurfaceHarness() {
            crate::kit::layout::SessionColumn(
                plan: plan,
                bottom_rows: 0u16,
                term_h: 24u16,
                grid: grid
            )
        }),
        80,
        24,
        frames,
    );
    SESSION_FRAME_SCRIPT.with(|slot| *slot.borrow_mut() = None);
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

#[test]
fn surface_rerenders_when_history_mode_arrives() {
    isolated("surface_rerenders_when_history_mode_arrives", || {
        crate::i18n::init(Some("en"));
        peri_theme::atoms::init_theme_atoms(std::sync::Arc::new(peri_theme::builtin::dark_theme()));
        atoms::TERMINAL_CAPS.set(crate::kit::terminal_caps::detect_caps());
        atoms::BRIDGE_RESET_COUNTER.set(0);
        crate::kit::quest::apply_quest_mode_beta(true);
        crate::kit::session_boundary::project_session_boundary(Some("surface-chat"));
        let chat = render_session_scripted(
            move |frame| {
                if frame == 1 {
                    *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("history chat")]);
                    sync_session_mode();
                }
            },
            4,
        );
        assert!(chat.contains("history chat"), "{chat}");
        assert!(
            !chat.contains(&crate::i18n::tr("quest-all")),
            "历史到达后表面应从 Quest 切回 Chat: {chat}"
        );
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));

        crate::kit::quest::apply_quest_mode_beta(false);
        crate::kit::session_boundary::project_session_boundary(Some("surface-quest"));
        let quest = render_session_scripted(
            move |frame| {
                if frame == 1 {
                    *atoms::VIEW_MODELS.state().write() =
                        snapshot(vec![user("[Qabc] history quest")]);
                    sync_session_mode();
                }
            },
            4,
        );
        assert!(
            quest.contains(&crate::i18n::tr("quest-all")),
            "历史到达后表面应从 Chat 切到 Quest: {quest}"
        );
        assert!(quest.contains("history quest"), "{quest}");
        assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
    });
}

#[test]
fn v1_empty_history_completion_marks_ready_and_first_request_pins() {
    isolated(
        "v1_empty_history_completion_marks_ready_and_first_request_pins",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("v1-empty"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            {
                let state = atoms::SESSION_QUEST_MODE.state();
                let current = state.read();
                assert!(!current.history_ready);
                assert_eq!(current.mode, None);
            }
            complete_history_load("v1-empty", epoch.wrapping_add(1));
            assert!(
                !atoms::SESSION_QUEST_MODE.state().read().history_ready,
                "stale epoch must not complete history"
            );
            complete_history_load("v1-empty", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert_eq!(
                current.mode, None,
                "empty history keeps beta fallback undecided"
            );
            assert!(session_active());
            assert_eq!(read_mark("v1-empty"), None);
            record_request_mode(&request("v1-empty", false), "v1-empty");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
            assert_eq!(read_mark("v1-empty"), Some(false));
            assert!(!session_active());
        },
    );
}

#[test]
fn v1_assistant_only_history_completion_allows_first_request_to_pin() {
    isolated(
        "v1_assistant_only_history_completion_allows_first_request_to_pin",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("v1-assistant"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            *atoms::VIEW_MODELS.state().write() = snapshot(vec![assistant("旧回答")]);
            complete_history_load("v1-assistant", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert_eq!(
                current.mode, None,
                "assistant-only history has no user decision"
            );
            assert_eq!(read_mark("v1-assistant"), None);
            record_request_mode(&request("v1-assistant", true), "v1-assistant");
            assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(true));
            assert_eq!(read_mark("v1-assistant"), Some(true));
        },
    );
}

#[test]
fn timeout_late_history_infers_pins_persists_and_surface_updates() {
    isolated(
        "timeout_late_history_infers_pins_persists_and_surface_updates",
        || {
            crate::i18n::init(Some("en"));
            peri_theme::atoms::init_theme_atoms(std::sync::Arc::new(
                peri_theme::builtin::dark_theme(),
            ));
            atoms::TERMINAL_CAPS.set(crate::kit::terminal_caps::detect_caps());
            atoms::BRIDGE_RESET_COUNTER.set(0);
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("timeout-history"));
            mark_history_timeout("timeout-history", atoms::BRIDGE_RESET_COUNTER.get());
            {
                let state = atoms::SESSION_QUEST_MODE.state();
                let current = state.read();
                assert!(
                    !current.history_ready,
                    "timeout must not mark history authoritative"
                );
                assert!(current.history_timeout);
                assert_eq!(current.mode, None);
            }
            let chat = render_session_scripted(
                move |frame| {
                    if frame == 0 {
                        let state = atoms::SESSION_QUEST_MODE.state();
                        let current = state.read();
                        assert_eq!(current.mode, None, "timeout alone must not pin");
                        assert!(!current.history_ready);
                    }
                    if frame == 1 {
                        *atoms::VIEW_MODELS.state().write() = snapshot(vec![user("old chat")]);
                        sync_session_mode();
                    }
                },
                4,
            );
            assert!(chat.contains("old chat"), "{chat}");
            assert!(
                !chat.contains(&crate::i18n::tr("quest-all")),
                "迟到历史应把表面从临时 Quest 切到 Chat: {chat}"
            );
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.mode, Some(false));
            assert!(!current.mode_provisional);
            assert!(current.history_ready);
            assert!(!current.history_timeout);
            assert_eq!(read_mark("timeout-history"), Some(false));
        },
    );
}

#[test]
fn timeout_provisional_request_is_corrected_by_late_history() {
    isolated(
        "timeout_provisional_request_is_corrected_by_late_history",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("timeout-request"));
            mark_history_timeout("timeout-request", atoms::BRIDGE_RESET_COUNTER.get());
            note_live_submission("[Qnew] 立即聊天");
            record_request_mode(&request("timeout-request", true), "timeout-request");
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(current.mode, Some(true));
            assert!(current.mode_provisional);
            assert!(!current.history_ready);
            assert_eq!(read_mark("timeout-request"), Some(true));
            assert!(session_active());

            *atoms::VIEW_MODELS.state().write() =
                snapshot(vec![user("[Qnew] 立即聊天"), user("旧聊天")]);
            sync_session_mode();
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert_eq!(
                current.mode,
                Some(false),
                "迟到历史必须覆盖超时期间的临时 wire 判定"
            );
            assert!(!current.mode_provisional);
            assert!(current.history_ready);
            assert_eq!(read_mark("timeout-request"), Some(false), "标记必须被重写");
            assert!(!session_active());
        },
    );
}

#[test]
fn timeout_without_late_history_keeps_request_pin() {
    isolated("timeout_without_late_history_keeps_request_pin", || {
        crate::kit::quest::apply_quest_mode_beta(false);
        crate::kit::session_boundary::project_session_boundary(Some("timeout-final"));
        mark_history_timeout("timeout-final", atoms::BRIDGE_RESET_COUNTER.get());
        note_live_submission("立即任务");
        record_request_mode(&request("timeout-final", true), "timeout-final");
        let current = atoms::SESSION_QUEST_MODE.state().read().clone();
        assert_eq!(current.mode, Some(true));
        assert!(session_active());
        assert_eq!(read_mark("timeout-final"), Some(true));
        sync_session_mode();
        assert_eq!(
            atoms::SESSION_QUEST_MODE.state().read().mode,
            Some(true),
            "历史始终不到时保留受理请求的固定"
        );
        assert_eq!(read_mark("timeout-final"), Some(true));
    });
}

#[test]
fn timeout_request_promotes_when_history_completes_empty() {
    isolated(
        "timeout_request_promotes_when_history_completes_empty",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("timeout-empty"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            mark_history_timeout("timeout-empty", epoch);
            record_request_mode(&request("timeout-empty", true), "timeout-empty");
            assert!(atoms::SESSION_QUEST_MODE.state().read().mode_provisional);
            complete_history_load("timeout-empty", epoch);
            let current = atoms::SESSION_QUEST_MODE.state().read().clone();
            assert!(current.history_ready);
            assert!(!current.mode_provisional);
            assert_eq!(current.mode, Some(true));
            assert_eq!(read_mark("timeout-empty"), Some(true));
        },
    );
}

#[test]
fn bridge_history_completion_marks_v1_empty_history_ready() {
    isolated(
        "bridge_history_completion_marks_v1_empty_history_ready",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("bridge-empty"));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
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
                tx.send(crate::kit::acp_types::AcpEventWithEpoch {
                    child_origin: None,
                    view_epoch: epoch,
                    event: crate::kit::acp_types::AcpEventData::HistoryLoadCompleted {
                        session_id: "bridge-empty".into(),
                        epoch: Some(epoch),
                        load_generation: None,
                    },
                    active_session_id: "bridge-empty".into(),
                })
                .await
                .expect("send history completion");
                assert_eq!(observed_rx.recv().await, Some(true));
                let current = atoms::SESSION_QUEST_MODE.state().read().clone();
                assert!(current.history_ready);
                assert_eq!(current.mode, None);
                record_request_mode(&request("bridge-empty", false), "bridge-empty");
                assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
                assert_eq!(read_mark("bridge-empty"), Some(false));
                shutdown.cancel();
                drop(tx);
                handle.await.expect("bridge task");
            });
        },
    );
}

#[test]
fn bridge_late_history_corrects_timeout_provisional_pin_and_rewrites_marker() {
    isolated(
        "bridge_late_history_corrects_timeout_provisional_pin_and_rewrites_marker",
        || {
            crate::kit::quest::apply_quest_mode_beta(true);
            crate::kit::session_boundary::project_session_boundary(Some("bridge-timeout"));
            mark_history_timeout("bridge-timeout", atoms::BRIDGE_RESET_COUNTER.get());
            note_live_submission("[Qnew] 立即聊天");
            record_request_mode(&request("bridge-timeout", true), "bridge-timeout");
            assert_eq!(read_mark("bridge-timeout"), Some(true));
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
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
                tx.send(crate::kit::acp_types::AcpEventWithEpoch {
                    child_origin: None,
                    view_epoch: epoch,
                    event: crate::kit::acp_types::AcpEventData::ReplayedUserBubble {
                        input_id: "old-history".into(),
                        text: "旧聊天".into(),
                    },
                    active_session_id: "bridge-timeout".into(),
                })
                .await
                .expect("send replayed history");
                assert_eq!(observed_rx.recv().await, Some(true));
                let current = atoms::SESSION_QUEST_MODE.state().read().clone();
                assert_eq!(current.mode, Some(false));
                assert!(!current.mode_provisional);
                assert!(current.history_ready);
                assert_eq!(read_mark("bridge-timeout"), Some(false));

                tx.send(crate::kit::acp_types::AcpEventWithEpoch {
                    child_origin: None,
                    view_epoch: epoch,
                    event: crate::kit::acp_types::AcpEventData::HistoryLoadCompleted {
                        session_id: "bridge-timeout".into(),
                        epoch: Some(epoch),
                        load_generation: None,
                    },
                    active_session_id: "bridge-timeout".into(),
                })
                .await
                .expect("send history completion");
                assert_eq!(observed_rx.recv().await, Some(true));
                assert_eq!(atoms::SESSION_QUEST_MODE.state().read().mode, Some(false));
                assert_eq!(read_mark("bridge-timeout"), Some(false));
                shutdown.cancel();
                drop(tx);
                handle.await.expect("bridge task");
            });
        },
    );
}

#[test]
fn window_initial_open_queues_page_event_without_local_completion() {
    isolated(
        "window_initial_open_queues_page_event_without_local_completion",
        || {
            use peri_acp::transport::AcpTransport;

            atoms::HISTORY_WINDOW_V1.set(true);
            atoms::HISTORY_WINDOW_CAPABLE.set(true);
            crate::kit::history_page_consumer::reset_window_paging_state();
            crate::kit::history_page_consumer::note_window_generation(1);
            atoms::ACTIVE_SESSION_ID.set("window-session".into());
            {
                let handle = atoms::HISTORY_WINDOW_PAGING.state();
                handle.write().session_id = "window-session".into();
            }
            let (local_tx, mut local_rx) = tokio::sync::mpsc::unbounded_channel();
            atoms::install_local_event_tx(local_tx);
            let epoch = atoms::BRIDGE_RESET_COUNTER.get();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            runtime.block_on(async {
                let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
                let (client, _notifications_tx, _notifications_rx) =
                    crate::acp_client::AcpTuiClient::new(transport);
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                let shutdown = tokio_util::sync::CancellationToken::new();
                let handle = crate::kit::history_page_consumer::spawn_history_window_consumer(
                    client.clone(),
                    rx,
                    shutdown.clone(),
                );
                tx.send(
                    crate::kit::history_page_consumer::build_window_open_request(
                        crate::kit::history_paging::WindowDirection::Before,
                    ),
                )
                .expect("send window open");
                let message =
                    tokio::time::timeout(std::time::Duration::from_secs(2), server.recv())
                        .await
                        .expect("window open request must arrive")
                        .expect("transport must stay open");
                let peri_acp::transport::types::IncomingMessage::Request { id, method, .. } =
                    message
                else {
                    panic!("expected request");
                };
                assert_eq!(method, "_peri/history/read");
                server
                    .send_response(
                        id,
                        Ok(serde_json::json!({
                            "sessionId": "window-session",
                            "sessionGeneration": "gen-1",
                            "structureVersion": 1,
                            "snapshotToken": "snap-1",
                            "readTicket": "ticket-1",
                            "items": []
                        })),
                    )
                    .await
                    .expect("window open response must be delivered");
                let first =
                    tokio::time::timeout(std::time::Duration::from_secs(2), local_rx.recv())
                        .await
                        .expect("page event must be queued")
                        .expect("local event queue must stay open");
                assert!(
                    matches!(
                        first.event,
                        crate::kit::acp_types::AcpEventData::HistoryWindowPageLoaded { .. }
                    ),
                    "initial page event must be queued: {:?}",
                    first.event
                );
                assert_eq!(first.view_epoch, epoch);
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(100), local_rx.recv())
                        .await
                        .is_err(),
                    "consumer must not synthesize HistoryLoadCompleted before bridge acceptance"
                );
                shutdown.cancel();
                drop(tx);
                handle.await.expect("window consumer task");
                client.close();
            });
        },
    );
}
