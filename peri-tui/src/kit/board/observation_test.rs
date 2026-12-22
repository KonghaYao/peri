use super::*;
use peri_acp_types::board::{ActivityEvent, Message, Overview, Worker};

fn worker_task() -> Task {
    Task {
        id: "91".into(),
        text: "Check CLI".into(),
        state: "claimed".into(),
        kind: Some("review".into()),
        actor: Some("local:user:46+tester".into()),
        creator: "lead".into(),
        owner: "manager".into(),
        claimant: Some("tester".into()),
        assignee: Some("tester".into()),
        epoch: 3,
        worker: Some(Worker {
            agent_id: "ac13cafe".into(),
            session_id: "private-91".into(),
            attempt: 3,
            active: true,
            started_at: Some("2026-12-12T00:02:03Z".into()),
            elapsed_ms: 3_665_010,
            activity: Some("bash".into()),
        }),
        ..Default::default()
    }
}

fn rendered(frame: &render::Frame) -> String {
    frame
        .lines
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn hits(frame: &render::Frame) -> Vec<Action> {
    frame
        .lines
        .iter()
        .enumerate()
        .flat_map(|(y, line)| (0..line.width()).filter_map(move |x| frame.targets.click(x, y)))
        .collect()
}

#[test]
#[serial]
fn aggregate_and_off_page_attention_survive_filter_and_jump() {
    crate::i18n::init(Some("en"));
    let mut view = fixture();
    view.filter = 1;
    view.tasks.overview = Some(Overview {
        counts: Counts {
            total: 100,
            completed: 95,
            claimed: 3,
            blocked: 1,
            failed: 1,
            ..Default::default()
        },
        attention: vec![
            worker_task(),
            Task {
                id: "300".into(),
                state: "blocked".into(),
                text: "Review".repeat(80),
                reason: Some("Missing API key".into()),
                ..Default::default()
            },
        ],
    });
    view.summary = Some(Summary::from_page(&view.tasks));
    view.inbox.unread = Some(8);
    let frame = draw(&view, 116, 4);
    let header = frame.lines[0].to_string();
    for field in ["95/100 95%", "✉ 8", "1 Failed", "1 Blocked", "3 Running"] {
        assert!(header.contains(field), "{header}");
    }
    assert!(!header.contains("this page"));
    assert!(frame.lines[1].to_string().contains("Missing API key"));
    let worker = frame.lines[2].to_string();
    for field in ["Check CLI", "ac13cafe", "1:01:05"] {
        assert!(worker.contains(field), "{worker}");
    }
    for hidden in ["Attempt", "Attempt 3", "bash", "Bash", "×3"] {
        assert!(!worker.contains(hidden), "{worker}");
    }
    assert!(!worker.contains("Running"), "{worker}");
    assert!(worker.contains("ac13cafe · 1:01:05"), "{worker}");
    assert!(worker.trim_end().ends_with("1:01:05"), "{worker}");
    let action = frame.targets.click(9, 2).unwrap();
    assert!(view.change(action));
    assert_eq!(view.selected.as_deref(), Some("91"));
    assert_eq!(view.filter, 1);
    let expanded = draw(&view, 120, 26);
    let expanded_text = rendered(&expanded);
    assert!(expanded_text.contains("Check CLI"), "{expanded_text}");
    assert!(expanded_text.contains("ac13cafe"), "{expanded_text}");
    assert!(expanded_text.contains("1:01:05"), "{expanded_text}");
    for hidden in ["Attempt", "Attempt 3", "bash", "Bash", "×3", "尝试"] {
        assert!(!expanded_text.contains(hidden), "{expanded_text}");
    }
    assert!(hits(&expanded).contains(&Action::Tab(Tab::History)));
}

#[test]
#[serial]
fn activity_links_to_off_page_thread_and_full_evidence() {
    crate::i18n::init(Some("zh-CN"));
    let mut view = fixture();
    view.change(Action::Toggle);
    assert!(hits(&draw(&view, 76, 8)).contains(&Action::Tab(Tab::Activity)));
    view.change(Action::Tab(Tab::Activity));
    view.activity.events = vec![
        ActivityEvent {
            kind: "task.revised".into(),
            actor: Some("local:user:a+reviewer".into()),
            task_id: "91".into(),
            text: format!("请补上日志\n{}", "再执行测试".repeat(3000)),
            ..Default::default()
        },
        ActivityEvent {
            kind: "task.completed".into(),
            task_id: "91".into(),
            ..Default::default()
        },
    ];
    let frame = draw(&view, 76, 8);
    let all = rendered(&frame);
    assert!(
        all.find("已打回").unwrap() < all.rfind("已完成").unwrap(),
        "{all}"
    );
    assert!(all.contains("reviewer"), "{all}");
    assert_eq!(
        frame.targets.click(4, 3),
        Some(Action::OpenThread("91".into()))
    );
    view.change(frame.targets.click(4, 3).unwrap());
    assert_eq!(view.tab, Tab::Thread);
    assert_eq!(view.selected.as_deref(), Some("91"));
    let mut task = worker_task();
    task.revision_reason = Some("请补上日志".into());
    task.result = Some(format!("{}\n测试通过", "一二三🚀".repeat(200)));
    view.thread.task = Some(task);
    view.thread.messages.push(Message {
        actor: "tester".into(),
        text: "证据：check.log".into(),
        ..Default::default()
    });
    let frame = draw(&view, 52, 8);
    assert!(rendered(&frame).contains("打回原因"));
    assert!(rendered(&frame).contains("结果"));
    let mut text = String::new();
    for _ in 0..80 {
        let frame = draw(&view, 52, 8);
        text.push_str(&rendered(&frame));
        let before = view.thread_page.offset;
        frame.targets.scroll(&mut view, 2, true);
        if before == view.thread_page.offset {
            break;
        }
    }
    assert!(text.contains("测试通过") && text.contains("证据：check.log"));
    assert!(view.thread_page.offset > 10);
    assert_eq!(view.activity_page.offset, 0);
    view.change(Action::Tab(Tab::Tasks));
    assert_eq!(view.selected.as_deref(), Some("42"));
}

#[test]
#[serial]
fn session_is_read_only_separately_paged_and_hidden_for_other_owners() {
    crate::i18n::init(Some("en"));
    let mut view = fixture();
    view.change(Action::Toggle);
    view.change(Action::OpenThread("91".into()));
    let mut task = worker_task();
    task.worker.as_mut().unwrap().session_id.clear();
    view.thread.task = Some(task);
    assert!(!hits(&draw(&view, 100, 12)).contains(&Action::Tab(Tab::History)));
    view.thread.task = Some(worker_task());
    let frame = draw(&view, 100, 12);
    let link = hits(&frame)
        .into_iter()
        .find(|a| a == &Action::Tab(Tab::History))
        .unwrap();
    view.change(link);
    view.history.messages.push(Message {
        actor: "worker".into(),
        text: "private journal".into(),
        ..Default::default()
    });
    view.history_page.next = "earlier".into();
    let frame = draw(&view, 100, 12);
    let all = rendered(&frame);
    assert!(
        all.contains("Read only") && all.contains("private journal"),
        "{all}"
    );
    assert!(
        hits(&frame)
            .iter()
            .all(|a| !matches!(a, Action::More | Action::Write(..)))
    );
    view.change(Action::Next(true));
    assert_eq!(view.history_page.cursor, "earlier");
    assert!(view.thread_page.cursor.is_empty());
    assert!(view.history.messages.is_empty());
    view.history.messages.push(Message::default());
    view.change(Action::Tab(Tab::Thread));
    assert!(view.history.messages.is_empty());
    assert_eq!(view.history_page, Page::default());
}

#[test]
#[serial]
fn observation_views_fit_tiny_panels_and_do_not_report_stale_tools() {
    crate::i18n::init(Some("zh-CN"));
    let mut task = worker_task();
    task.state = "completed".into();
    let mut view = View {
        expanded: true,
        selected: Some(task.id.clone()),
        ..Default::default()
    };
    view.tasks.tasks.push(task.clone());
    let all = rendered(&draw(&view, 100, 26));
    for label in [
        "创建者 lead",
        "负责人 manager",
        "指派给 tester",
        "领取者 tester",
        "空闲",
        "类型 评审",
        "会话 private-91",
    ] {
        assert!(all.contains(label), "{all}");
    }
    assert!(!all.contains("bash"));
    assert!(!all.contains("Bash"));
    assert!(!all.contains("尝试"));
    assert!(!all.contains("Attempt"));
    task.result = Some("👩‍💻问题\n".repeat(2000));
    view.thread.task = Some(task);
    view.history.messages.push(Message {
        text: "👩‍💻问题\n".repeat(2000),
        ..Default::default()
    });
    view.activity.events.push(ActivityEvent {
        text: "👩‍💻问题\n".repeat(2000),
        ..Default::default()
    });
    for tab in [Tab::Tasks, Tab::Activity, Tab::Thread, Tab::History] {
        view.tab = tab;
        for width in [0, 1, 2, 3, 9, 38, 80] {
            draw(&view, width, 7);
        }
    }
}

#[test]
#[serial]
fn newer_claim_does_not_borrow_the_previous_workers_tool_or_duration() {
    crate::i18n::init(Some("en"));
    let mut task = worker_task();
    task.epoch = 4;
    task.claimant = Some("remote-user".into());
    let mut view = fixture();
    view.summary.as_mut().unwrap().tasks = vec![task];
    let screen = rendered(&draw(&view, 124, 5));
    for expected in ["Check CLI", "remote-user", "Progress unknown"] {
        assert!(screen.contains(expected), "{screen}");
    }
    for stale in [
        "ac13cafe",
        "bash",
        "1:01:05",
        "Idle",
        "Attempt 4",
        "Attempt",
    ] {
        assert!(!screen.contains(stale), "{screen}");
    }
}
