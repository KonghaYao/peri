use super::*;
use crate::kit::acp_events::{acp_events_test::make_fold_test_state, dispatch_and_notify};
use crate::kit::acp_types::AcpEventData;
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::message_area::grid::GridSpec;
use crate::kit::quest::Quote;
use crate::kit::stream_data::{TuiTextChunk, TuiToolEnded, TuiToolStarted};
use crate::kit::tui_render_unit::{TuiRenderUnit, TuiUserBubble};
use serial_test::serial;

#[test]
fn chat_round_trip_preserves_expansion_and_list_scroll_and_exposes_both_tabs() {
    let mut state = StateData::default();
    state.action(Action::Expand("Q2".into()));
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
    assert_eq!(state.expansion, Expansion::Selected("Q2".into()));
    assert_eq!(state.scroll.offset, 20);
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
fn mounted_quest_receives_split_reply_from_real_acp_bridge() {
    const TEST: &str = "mounted_quest_receives_split_reply_from_real_acp_bridge";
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
    for text in ["[Q2] startup", "[Q1] export"] {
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
                screen.find("startup").unwrap() < screen.find("export").unwrap()
                    && screen.find("export").unwrap() < offset,
                "{screen}"
            );
        } else {
            assert!(!screen.contains("Mark"), "{screen}");
        }
    }
    for (id, name) in [("tool-1", "Read"), ("tool-2", "Read"), ("tool-3", "Grep")] {
        dispatch_and_notify(
            &mut bridge,
            &AcpEventData::ToolStarted(TuiToolStarted {
                tool_id: id.into(),
                tool_name: name.into(),
                input_summary: "src/main.rs".into(),
                raw_input: serde_json::json!({"path": "src/main.rs"}),
                agent_id: None,
                origin_message_id: None,
                origin_readable: None,
            }),
        );
        dispatch_and_notify(
            &mut bridge,
            &AcpEventData::ToolEnded(TuiToolEnded {
                images: Vec::new(),
                images_omitted: 0,
                tool_id: id.into(),
                output_summary: "output".into(),
                is_error: false,
                agent_id: None,
            }),
        );
    }
    dispatch_and_notify(
        &mut bridge,
        &AcpEventData::AgentDone {
            request_id: Some("req".into()),
        },
    );
    let screen = render();
    assert_eq!(screen.matches("Markdown").count(), 1, "{screen}");
    let tool_cards = atoms::VIEW_MODELS
        .state()
        .read()
        .items
        .iter()
        .any(|unit| match unit {
            TuiRenderUnit::TuiToolCard(_) => true,
            TuiRenderUnit::TuiCollapsedGroup(group) => group
                .view_models
                .iter()
                .any(|member| matches!(member, TuiRenderUnit::TuiToolCard(_))),
            _ => false,
        });
    assert!(
        tool_cards,
        "precondition: tool cards are in the Quest snapshot"
    );
    let rows: Vec<_> = screen.lines().collect();
    assert!(
        rows[0].contains("Quest") && rows[0].contains("Chat"),
        "{screen}"
    );
    assert_eq!(rows[1], "", "{screen}");
    assert!(rows[2].contains("startup"), "{screen}");
    assert!(
        !screen.contains("Tools · last") && !screen.contains("工具 · 最近"),
        "{screen}"
    );
    println!("{screen}");
    // Same isolated process, now exercise actual hit intervals over the bridge data.
    #[cfg(unix)]
    {
        atoms::ACTIVE_SESSION_ID.set("quest-mouse".to_owned());
        atoms::ACTIVE_EXECUTION_CWD.set(Some("workspace".to_owned()));
        let _ = ratatui_kit::test_util::render_frame(element!(MouseProbe()), 78, 17);
    }
}

#[test]
#[serial]
fn browsing_actions_keep_reply_target_while_a_missing_quest_cancels_it() {
    const TEST: &str = "browsing_actions_keep_reply_target_while_a_missing_quest_cancels_it";
    if std::env::var_os("PERI_QUEST_BROWSE_TEST").is_none() {
        let home = tempfile::tempdir().unwrap();
        let test = format!("{}::{TEST}", module_path!().split_once("::").unwrap().1);
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("PERI_QUEST_BROWSE_TEST", "1")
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
    atoms::ACTIVE_SESSION_ID.set("s".to_owned());
    atoms::ACTIVE_EXECUTION_CWD.set(Some("workspace".to_owned()));
    let quote = Quote::new("Q1", "question", Some("answer"));
    let target = quest::ReplyTarget {
        session: "s".to_owned(),
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
        quote: quote.clone(),
    };
    quest::REPLY.set(Some(target.clone()));
    let mut state = StateData {
        session: "s".to_owned(),
        epoch: target.epoch,
        ..StateData::default()
    };
    state.action(Action::Filter(Filter::Starred));
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&target));
    state.action(Action::Expand("Q2".into()));
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&target));
    state.action(Action::Fold("Q2".into()));
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&target));
    state.action(Action::Fold("Q1".into()));
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&target));

    let snapshot = |items: Vec<TuiRenderUnit>| ViewModelsSnapshot {
        items: items.into_iter().collect(),
        generation: 1,
    };
    let grid = GridSpec::grid_for(78);
    *atoms::VIEW_MODELS.state().write() = snapshot(vec![TuiRenderUnit::TuiUserBubble(
        TuiUserBubble::new("[Q1] question".into()),
    )]);
    let _ = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 2);
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&target));

    *atoms::VIEW_MODELS.state().write() = snapshot(Vec::new());
    let _ = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 2);
    assert!(
        quest::REPLY.state().read().is_none(),
        "a reply target removed from the visible list must be cancelled"
    );
    assert!(quest::composer::SWITCHING.get());
    quest::reset();
}

#[test]
#[serial]
fn newly_bound_quest_survives_until_its_row_is_observed_then_still_cancels_when_removed() {
    const TEST: &str =
        "newly_bound_quest_survives_until_its_row_is_observed_then_still_cancels_when_removed";
    if std::env::var_os("PERI_QUEST_NEW_LOST_TEST").is_none() {
        let home = tempfile::tempdir().unwrap();
        let test = format!("{}::{TEST}", module_path!().split_once("::").unwrap().1);
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("PERI_QUEST_NEW_LOST_TEST", "1")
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
    atoms::ACTIVE_SESSION_ID.set("s".to_owned());
    atoms::ACTIVE_EXECUTION_CWD.set(Some("workspace".to_owned()));
    let epoch = atoms::BRIDGE_RESET_COUNTER.get();
    let quote = Quote::new("Q1", "question", None);
    quest::bind_new_quest("s", epoch, quote.clone());
    let target = quest::REPLY
        .state()
        .read()
        .clone()
        .expect("new Quest binding");
    assert!(quest::is_pending_new(&target));

    let snapshot = |items: Vec<TuiRenderUnit>| ViewModelsSnapshot {
        items: items.into_iter().collect(),
        generation: 1,
    };
    let grid = GridSpec::grid_for(78);
    *atoms::VIEW_MODELS.state().write() = snapshot(Vec::new());
    let _ = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 2);
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&target));
    assert!(quest::is_pending_new(&target));

    *atoms::VIEW_MODELS.state().write() = snapshot(vec![TuiRenderUnit::TuiUserBubble(
        TuiUserBubble::new("[Q1] question".into()),
    )]);
    let _ = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 2);
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&target));
    assert!(!quest::is_pending_new(&target));

    *atoms::VIEW_MODELS.state().write() = snapshot(Vec::new());
    let _ = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 2);
    assert!(
        quest::REPLY.state().read().is_none(),
        "a newly created Quest removed after arriving must cancel its reply target"
    );
    assert!(quest::composer::SWITCHING.get());

    marks::save("s", "Q2", marks::Field::Archive, true).unwrap();
    quest::bind_new_quest("s", epoch, Quote::new("Q2", "hidden", None));
    let hidden = quest::REPLY
        .state()
        .read()
        .clone()
        .expect("a new Quest target");
    assert!(quest::is_pending_new(&hidden));
    *atoms::VIEW_MODELS.state().write() = snapshot(vec![TuiRenderUnit::TuiUserBubble(
        TuiUserBubble::new("[Q2] hidden".into()),
    )]);
    let _ = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 2);
    assert!(
        quest::REPLY.state().read().is_none(),
        "a new Quest hidden by the active filter must still cancel its reply target"
    );
    assert!(!quest::is_pending_new(&hidden));
    quest::reset();
}

#[test]
#[serial]
fn new_quest_filter_reset_precedes_lost_detection_for_starred_and_archived() {
    const TEST: &str = "new_quest_filter_reset_precedes_lost_detection_for_starred_and_archived";
    if std::env::var_os("PERI_QUEST_FILTER_RESET_TEST").is_none() {
        let home = tempfile::tempdir().unwrap();
        let test = format!("{}::{TEST}", module_path!().split_once("::").unwrap().1);
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("PERI_QUEST_FILTER_RESET_TEST", "1")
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
    atoms::ACTIVE_SESSION_ID.set("s".to_owned());
    atoms::ACTIVE_EXECUTION_CWD.set(Some("workspace".to_owned()));
    let epoch = atoms::BRIDGE_RESET_COUNTER.get();
    let grid = GridSpec::grid_for(78);
    for (filter, id) in [(Filter::Starred, "Q3"), (Filter::Archived, "Q4")] {
        quest::bind_new_quest("s", epoch, Quote::new(id, "question", None));
        quest::show_new_prompt();
        *atoms::VIEW_MODELS.state().write() = ViewModelsSnapshot {
            items: vec![TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(format!(
                "[{id}] question"
            )))]
            .into_iter()
            .collect(),
            generation: 1,
        };
        let recorded_filter = std::sync::Arc::new(std::sync::Mutex::new(None));
        let sink = recorded_filter.clone();
        super::probe::install(Box::new(move |state, phase| match phase {
            super::probe::Phase::Before => state.write_no_update().filter = filter,
            super::probe::Phase::After => {
                *sink.lock().unwrap() = Some(state.read().filter);
            }
        }));
        let _ = ratatui_kit::test_util::render_frames(element!(QuestArea(grid: grid)), 78, 17, 1);
        super::probe::clear();
        assert_eq!(
            *recorded_filter.lock().unwrap(),
            Some(Filter::All),
            "new Quest must clear {filter:?} before evaluating target loss"
        );
        let retained = quest::REPLY
            .state()
            .read()
            .clone()
            .expect("new Quest binding must survive its first filtered frame");
        assert_eq!(retained.quote.id, id);
        assert!(!quest::is_pending_new(&retained));
        quest::reset();
        quest::composer::SWITCHING.set(false);
        atoms::BRIDGE_RESET_COUNTER.set(epoch);
    }
    quest::reset();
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
        use ratatui_kit::crossterm::event::{
            Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        use ratatui_kit::ratatui::layout::Rect;
        let epoch = atoms::BRIDGE_RESET_COUNTER.get();
        let local = hooks.use_state(move || StateData::bind("quest-mouse".into(), epoch));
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
        assert_eq!(quest::REPLY.state().read().as_ref().unwrap().quote, quote);
        click(Action::Fold("Q1".into()));
        assert_eq!(quest::REPLY.state().read().as_ref().unwrap().quote, quote);
        click(Action::Expand("Q1".into()));
        assert_eq!(quest::REPLY.state().read().as_ref().unwrap().quote, quote);
        click(Action::Filter(Filter::All));
        assert_eq!(quest::REPLY.state().read().as_ref().unwrap().quote, quote);
        click(Action::Filter(Filter::Starred));
        assert_eq!(quest::REPLY.state().read().as_ref().unwrap().quote, quote);
        click(Action::Archive("Q1".into()));
        assert!(quest::REPLY.state().read().is_none());
        assert!(local.read().marks["Q1"].archived);
        click(Action::Filter(Filter::Archived));
        click(Action::Archive("Q1".into()));
        assert_eq!(marks::load("quest-mouse").unwrap(), restored);
        click(Action::Filter(Filter::Starred));
        click(Action::Reply(quote.clone()));
        assert_eq!(quest::REPLY.state().read().as_ref().unwrap().quote, quote);
        // Text, paste and Enter belong exclusively to the bottom InputArea.
        assert!(matches!(
            frame().handle(Event::Paste("draft".into()), local),
            EventResult::Ignored
        ));
        let stale = frame();
        click(Action::ShowChat(true));
        assert!(quest::REPLY.state().read().is_none());
        for f in [stale, frame()] {
            assert!(matches!(
                f.handle(Event::Paste("new task".into()), local),
                EventResult::Ignored
            ));
        }
        click(Action::ShowChat(false));
        assert_eq!(local.read().filter, Filter::Starred);
        atoms::BRIDGE_RESET_COUNTER.set(epoch.wrapping_add(1));
        assert!(matches!(
            click(Action::Archive("Q1".into())),
            EventResult::Ignored
        ));
        assert_eq!(marks::load("quest-mouse").unwrap(), restored);
    }
}
