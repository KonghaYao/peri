use super::*;
use crate::kit::acp_events::{acp_events_test::make_fold_test_state, dispatch_and_notify};
use crate::kit::acp_types::AcpEventData;
use crate::kit::message_area::grid::GridSpec;
use crate::kit::stream_data::TuiTextChunk;
use serial_test::serial;

#[test]
fn chat_round_trip_preserves_reader_and_list_scroll_and_exposes_both_tabs() {
    let mut state = StateData::default();
    state.scroll.jump(11, 50, true);
    state.action(Action::Read("Q2".into()));
    state.scroll.jump(20, 40, true);
    let theme = peri_theme::builtin::dark_theme();
    for width in [8, 20, 54, 96] {
        for chat in [true, false] {
            let bar = view::toolbar(&state, width, &theme);
            assert!(bar.line.width() <= width);
            let (start, end, _) = bar
                .hits
                .iter()
                .find(|(_, _, a)| *a == Action::ShowChat(chat))
                .unwrap();
            assert!(start < end && usize::from(*end) <= bar.line.width());
            state.action(Action::ShowChat(chat));
        }
    }
    assert_eq!(state.reading.as_ref().unwrap().id, "Q2");
    assert_eq!(state.scroll.offset, 20);
    state.action(Action::Back);
    assert_eq!(state.scroll.offset, 11);
}

#[test]
fn draft_and_rejected_earlier_reply_do_not_override_each_other() {
    let mut data = StateData::default();
    let q = Quote::new("Q1", "original", Some("first"));
    data.open(q.clone());
    data.drafts.get_mut("Q1").unwrap().input.insert_str("one");
    data.open(Quote::new("Q2", "other", None));
    data.drafts.get_mut("Q2").unwrap().input.insert_str("two");
    data.open(Quote::new("Q1", "original", Some("newer answer")));
    data.recover(q.clone(), "rejected".to_string());
    assert_eq!(data.drafts["Q1"].quote, q);
    assert_eq!(data.drafts["Q1"].input.text, "one");
    data.drafts.get_mut("Q1").unwrap().input.clear();
    data.close();
    assert_eq!(data.drafts["Q1"].input.text, "rejected");
    assert_eq!(data.drafts["Q2"].input.text, "two");
    assert_eq!(data.editing, None);
}

#[test]
fn late_reply_keeps_browsing_anchor_and_toolbar() {
    fn rows(n: usize) -> Vec<view::Row> {
        let mut rows = vec![view::Row {
            line: Line::from("toolbar").into(),
            ..Default::default()
        }];
        for (quest, count) in [("Q1", n), ("Q2", 8)] {
            rows.extend((0..count).map(|index| view::Row {
                owner: Some(quest.to_owned()),
                line: Line::from(format!("{quest}.{index}")).into(),
                ..Default::default()
            }));
        }
        rows
    }
    let mut position = viewport::Position::top();
    position.jump(5, 10, true);
    for n in [4, 8, 30, 3] {
        let page = position.frame(rows(n), 5);
        assert_eq!(page.lines[0].to_string(), "toolbar");
        assert_eq!(page.lines[1].to_string(), "Q2.1");
        assert_eq!(page.fields.offset, n + 1);
    }
}

#[test]
#[serial]
fn mounted_quest_receives_split_earlier_reply_from_real_acp_bridge() {
    const TEST: &str = "mounted_quest_receives_split_earlier_reply_from_real_acp_bridge";
    if std::env::var_os("PERI_QUEST_MOUNT_TEST").is_none() {
        let home = tempfile::tempdir().unwrap();
        let test = format!("{}::{TEST}", module_path!().split_once("::").unwrap().1);
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("PERI_QUEST_MOUNT_TEST", "1")
            .env("PERI_QUEST_MODE", "1")
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{result:?}"
        );
        return;
    }
    crate::i18n::init(Some("en"));
    atoms::init_atoms();
    let mut bridge = make_fold_test_state();
    for text in ["[Q1] export", "[Q2] startup"] {
        dispatch_and_notify(
            &mut bridge,
            &AcpEventData::LocalUserBubble {
                text: text.into(),
                attachments: Vec::new(),
            },
        );
    }
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::PromptSubmitted {
            request_id: Some("req".into()),
        },
    );
    let grid = GridSpec::grid_for(78);
    let render = || {
        let b = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 4);
        (0..b.area.height)
            .map(|y| {
                (0..b.area.width)
                    .map(|x| b[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    for (chunk, expected) in [
        ("[rep", None),
        ("lay:Q1] ", None),
        ("Mark", Some("Mark")),
        ("down", Some("Markdown")),
    ] {
        dispatch_and_notify(
            &mut bridge,
            &AcpEventData::TextChunk(TuiTextChunk {
                text: chunk.into(),
                message_id: Some("msg".into()),
                agent_id: None,
            }),
        );
        let screen = render();
        assert!(!screen.contains("[rep"), "{screen}");
        assert!(
            screen.contains("export") && screen.contains("startup"),
            "{screen}"
        );
        if let Some(body) = expected {
            let offset = screen.find(body).unwrap_or_else(|| panic!("{screen}"));
            assert!(
                screen.find("export").unwrap() < offset && offset < screen.find("startup").unwrap(),
                "{screen}"
            );
        } else {
            assert!(!screen.contains("Mark"), "{screen}");
        }
    }
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::AgentDone {
            request_id: Some("req".into()),
        },
    );
    let screen = render();
    assert_eq!(screen.matches("Markdown").count(), 1, "{screen}");
    println!("{screen}");
    // Same isolated process, now exercise actual hit intervals over the bridge data.
    #[cfg(unix)]
    {
        atoms::ACTIVE_SESSION_ID.set("quest-mouse".to_owned());
        atoms::ACTIVE_EXECUTION_CWD.set(Some("workspace".to_owned()));
        let _ = ratatui_kit::test_util::render_frame(element!(MouseProbe()), 78, 17);
    }
}

#[cfg(unix)]
#[derive(Default, Props)]
struct MouseProbeProps;

#[cfg(unix)]
struct MouseProbe;

#[cfg(unix)]
impl Component for MouseProbe {
    type Props<'a> = MouseProbeProps;

    fn new(_: &Self::Props<'_>) -> Self {
        Self
    }

    fn update(&mut self, _: &mut Self::Props<'_>, mut hooks: Hooks, _: &mut ComponentUpdater) {
        use crate::kit::steer_state::{STEER_TX, STEERS, SteerCommandKind};
        use ratatui_kit::crossterm::event::{
            Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        use ratatui_kit::ratatui::layout::Rect;
        let epoch = atoms::BRIDGE_RESET_COUNTER.get();
        let local = hooks.use_state(move || StateData::bind("quest-mouse".into(), epoch));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        STEER_TX.set(tx).unwrap();
        STEERS.state().write().enabled = true;
        let frame = || {
            let rows = view::draw(
                &atoms::VIEW_MODELS.state().read(),
                &local.read(),
                77,
                &peri_theme::builtin::dark_theme(),
                &mut view::Cache::default(),
            );
            let frame = local.write_no_update().scroll.frame(rows, 17);
            events::Frame {
                chat: local.read().chat,
                area: Some(Rect::new(5, 2, 78, 17)),
                outer: None,
                width: 77,
                hits: frame.hits,
                fields: frame.fields,
                session: "quest-mouse".to_string(),
                epoch,
            }
        };
        let click = |action: Action| {
            let f = frame();
            let (row, x) = f
                .hits
                .iter()
                .enumerate()
                .find_map(|(i, hits)| {
                    hits.iter()
                        .find(|(_, _, a)| a == &action)
                        .map(|(x, _, _)| (i, *x))
                })
                .unwrap_or_else(|| panic!("missing {action:?}"));
            f.handle(
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 5 + x,
                    row: 2 + row as u16,
                    modifiers: KeyModifiers::NONE,
                }),
                local,
            )
        };
        let star = Action::Star("Q1".into());
        atoms::POPUP_KIND.set(Some(atoms::PopupKind::Confirm));
        assert!(matches!(click(star.clone()), EventResult::Ignored));
        assert!(local.read().marks.is_empty());
        atoms::POPUP_KIND.set(None);
        assert!(matches!(click(star), EventResult::Consumed));
        click(Action::Filter(Filter::Starred));
        click(Action::Archive("Q1".into()));
        assert!(local.read().marks["Q1"].archived);
        click(Action::Filter(Filter::Archived));
        click(Action::Archive("Q1".into()));
        click(Action::Filter(Filter::Starred));
        let restored = marks::load("quest-mouse").unwrap();
        assert!(restored["Q1"].starred && !restored["Q1"].archived);
        let quote = Quote::new("Q1", "export", Some("Markdown"));
        click(Action::Reply(quote.clone()));
        assert!(quest::EDITING.get());
        let msg = "跟进第二个";
        frame().handle(Event::Paste(msg.to_owned()), local);
        click(Action::Cursor(2));
        let stale = frame();
        assert!(matches!(
            click(Action::ShowChat(true)),
            EventResult::Consumed
        ));
        assert!(!quest::EDITING.get());
        assert!(local.read().chat);
        for f in [stale, frame()] {
            assert!(matches!(
                f.handle(Event::Paste("not a reply".to_string()), local),
                EventResult::Ignored
            ));
            assert!(matches!(
                f.handle(
                    Event::Mouse(MouseEvent {
                        kind: MouseEventKind::ScrollDown,
                        column: 10,
                        row: 6,
                        modifiers: KeyModifiers::NONE,
                    }),
                    local
                ),
                EventResult::Ignored
            ));
        }
        assert!(matches!(
            click(Action::ShowChat(false)),
            EventResult::Consumed
        ));
        assert!(quest::EDITING.get());
        assert_eq!(local.read().filter, Filter::Starred);
        assert_eq!(local.read().drafts["Q1"].input.text, msg);
        assert_eq!(local.read().drafts["Q1"].input.cursor, 2);
        click(Action::Send);
        assert!(!quest::EDITING.get());
        let SteerCommandKind::Enqueue(input) = rx.try_recv().unwrap().kind else {
            panic!("expected enqueue");
        };
        assert_eq!(input.content.text_content(), quote.wire(msg));
        assert_eq!(input.original_draft, msg);
        assert!(rx.try_recv().is_err());
        atoms::BRIDGE_RESET_COUNTER.set(epoch.wrapping_add(1));
        assert!(matches!(
            click(Action::Archive("Q1".into())),
            EventResult::Ignored
        ));
        assert_eq!(marks::load("quest-mouse").unwrap(), restored);
    }
}
