//! Interactive Linux PTY fixture. Simulate the host and provider, keeping AppShell,
//! input submission, ACP reduction, rendering and terminal events intact.
use crate::kit::acp_events::{
    BridgeState, SubmitRequest, acp_events_test::make_fold_test_state, dispatch_and_notify,
};
use crate::kit::acp_types::{AcpEventData, AcpEventWithEpoch};
use crate::kit::stream_data::TuiTextChunk;
use crate::kit::{AppShell, atoms, quest};
use ratatui_kit::prelude::*;
use std::sync::Arc;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

async fn publish(state: &mut BridgeState, request: &str, chunks: &[&str]) {
    dispatch_and_notify(
        state,
        &AcpEventData::PromptSubmitted {
            request_id: Some(request.into()),
        },
    );
    for (index, chunk) in chunks.iter().enumerate() {
        dispatch_and_notify(
            state,
            &AcpEventData::TextChunk(TuiTextChunk {
                text: (*chunk).into(),
                message_id: Some(request.into()),
                agent_id: None,
            }),
        );
        if index + 1 < chunks.len() {
            // Hold the exact frame until the terminal emulator has verified it.
            let path = std::env::var_os("PERI_PTY_CONTROL").expect("PTY control path");
            let expected = format!("next-{index}");
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                while !std::fs::read_to_string(&path).is_ok_and(|value| value == expected) {
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                }
            })
            .await
            .expect("PTY did not advance");
        }
    }
    dispatch_and_notify(
        state,
        &AcpEventData::AgentDone {
            request_id: Some(request.into()),
        },
    );
}

/// Fixture PTY cases bypass `entry` startup; the driver selects Chat/Quest via
/// this test-only switch, mirroring the settings beta read by the real entry.
const PTY_FIXTURE_MODE: &str = "PERI_QUEST_PTY_FIXTURE";

fn apply_fixture_quest_mode() {
    let enabled = std::env::var(PTY_FIXTURE_MODE).is_ok_and(|mode| mode == "quest");
    quest::apply_quest_mode_beta(enabled);
}

fn fixture(
    model_name: &str,
) -> (
    BridgeState,
    UnboundedReceiver<SubmitRequest>,
    UnboundedReceiver<AcpEventWithEpoch>,
) {
    crate::i18n::init(Some("zh-CN"));
    let bridge = make_fold_test_state();
    peri_theme::atoms::init_theme_atoms(Arc::new(peri_theme::builtin::dark_theme()));
    atoms::TERMINAL_CAPS.set(crate::kit::terminal_caps::detect_caps());
    atoms::ACTIVE_SESSION_ID.set("quest-pty".into());
    atoms::ACTIVE_EXECUTION_CWD.set(Some("quest-pty".into()));
    atoms::SERVICE_SNAPSHOT.set(atoms::ServiceSnapshot {
        cwd: "quest-pty".into(),
        permission_mode: "auto-mode".into(),
        model_name: model_name.into(),
        ..Default::default()
    });
    let (tx, requests) = unbounded_channel();
    atoms::SUBMIT_TX.set(tx).unwrap();
    let (local, bubbles) = unbounded_channel();
    atoms::install_local_event_tx(local);
    (bridge, requests, bubbles)
}

#[tokio::test]
#[serial_test::serial]
#[ignore = "interactive real terminal; run scripts/test-quest-pty.py"]
async fn quest_app_shell_pty() {
    apply_fixture_quest_mode();
    assert!(quest::enabled());
    let (mut bridge, mut requests, mut bubbles) = fixture("模拟回复");
    let provider = async move {
        let mut first: Option<(String, String)> = None;
        while let Some(SubmitRequest::AgentText { text, .. }) = requests.recv().await {
            let event = bubbles.recv().await.unwrap().event;
            assert!(
                matches!(&event, AcpEventData::LocalUserBubble { text: shown, .. } if shown == &text)
            );
            dispatch_and_notify(&mut bridge, &event);
            let (id, body) = quest::parse_user(&text).expect("missing Quest ID");
            let Some((root, prompt)) = &first else {
                first = Some((id.to_owned(), body.to_owned()));
                continue;
            };
            let answer = "Markdown 适合阅读，JSONL 适合逐条处理。";
            if quest::is_reply(&text) {
                assert_eq!(
                    text,
                    quest::Quote::new(root, prompt, Some(answer)).wire(body)
                );
                let example = r#"{"role":"user","text":"你好"}"#;
                let msg = format!("[replay:{root}] 每行一条消息，例如 `{example}`。");
                publish(&mut bridge, "follow", &[&msg]).await;
            } else {
                assert_ne!(root, id);
                publish(&mut bridge, "noise", &["UNMARKED"]).await;
                publish(
                    &mut bridge,
                    "second",
                    &[&format!(
                        "[replay:{id}] 先测首屏绘制时间，再测首次可输入时间。"
                    )],
                )
                .await;
                // A late response for the first task, split across its router prefix and body.
                publish(
                    &mut bridge,
                    "first",
                    &[
                        "[rep",
                        &format!("lay:{root}] Markdown 适合阅读，"),
                        "JSONL 适合逐条处理。",
                    ],
                )
                .await;
            }
        }
    };
    run_shell(provider).await;
}

async fn run_shell(provider: impl std::future::Future<Output = ()>) {
    let shutdown = tokio_util::sync::CancellationToken::new();
    let heartbeat = crate::kit::entry::spawn_render_heartbeat(shutdown.clone());
    ratatui_kit::crossterm::execute!(
        std::io::stdout(),
        ratatui_kit::crossterm::event::EnableMouseCapture,
        ratatui_kit::crossterm::event::EnableBracketedPaste
    )
    .unwrap();
    let mut shell = element!(AppShell);
    tokio::select! {
        _ = provider => panic!("submission channel closed"),
        result = shell.fullscreen() => result.expect("fullscreen fixture"),
    }
    shutdown.cancel();
    let _ = heartbeat.await;
}

const READING_PROMPT: &str = "我想做个离线阅读清单，周末能做完吗？";

// One assistant message per pair. None continues the previous answer in a separate bubble.
// Keep the opening paragraph unbroken so a resize exercises terminal wrapping.
const READING: &[(Option<&str>, &str)] = &[
    (
        Some(READING_PROMPT),
        r#"## 周末只做这三件事

能。先想想你周五晚上关电脑前的那几分钟。浏览器里开着十几个标签页，你想留下其中三篇，等周六坐上火车再读。第一篇的标题一眼就能认出来，第二篇却只有一个含糊的文件名，第三篇是游记，真正打动你的是藏在文末的一段话。作者从旧车站出来，沿着一条地图上没有标出的小路走到了海边。如果清单只存网址，第二天你还是得把网页挨个打开，才能想起当时为什么留下它们。我会给每篇文章留一行备注，再加一个可选的正文框。保存时多花十秒钟，把想重读的那段话贴进去。等火车开进隧道，哪怕网页打不开，你也能靠这两行字决定先读哪篇。想离线读完整篇，就在出门前把全文也贴进去，清单会把它保存在这台电脑上。

1. 周六上午做好收录，能填标题、网址和备注。
2. 下午加阅读页，断网后还能翻看保存的正文。
3. 周日留给搜索、备份和一次真正的离线试读。"#,
    ),
    (
        Some("我经常在小屏幕上看，首页怎么排？"),
        r#"## 一张卡片放得下什么

把搜索框留在顶部。下面每篇文章只占三行，点标题再展开全文。拿刚才那篇游记试一下。

> **沿着旧铁路线去看海**
> 下次去海边，想试试作者提到的那条小路。
> 待读 · 已存正文

临出门时，扫一眼第三行就知道哪些文章能带上车。长网址收进详情页，给备注多留一点位置。"#,
    ),
    (
        None,
        r#"还有一个容易漏掉的情况。文章读到哪儿，和有没有存好正文，是两件独立的事。

| 阅读进度 | 本地内容 | 点击标题后 |
| --- | --- | --- |
| 待读 | 只有链接 | 展示备注和原文入口 |
| 在读 | 已存正文 | 回到上次读到的段落 |
| 已读 | 已存正文 | 从头重读，保留笔记 |

这样你在车上筛选「已存正文」，就能同时找出没读过和读到一半的文章。"#,
    ),
    (
        Some("能给个文件样例吗？我想用文本编辑器直接改。"),
        r#"## 存成一个 reading.json 文件

把文件放在你自己选的文件夹里。最外层用数组，哪怕现在只有一篇，以后加文章也很方便。

```json
[
  {
    "title": "沿着旧铁路线去看海",
    "url": "https://example.org/coast",
    "note": "记下通往海边的小路",
    "status": "在读",
    "paragraph": 2,
    "body": "列车过了最后一座桥。\n海风从站台吹来。"
  }
]
```

这里的段落从 1 开始数。打开这条记录，光标会停在「海风」前面。手动改文件前先关掉应用，避免它退出时覆盖你的修改。"#,
    ),
    (
        Some("同一篇文章收藏了两次，怎么保住两份笔记？"),
        r#"## 合并重复链接

先把两条记录并排给你看。即使网址完全一样，两次收藏的理由也可能不同。

- **上周记的**　记下通往海边的小路。
- **今天补的**　带上相机，赶在日落前到桥头。

点「合并」后，两段备注按收藏顺序分行保留。阅读进度沿用最近一次打开的位置。如果两个版本的正文有差异，先保留两条，等你选好要留下的版本再合并。

最值得留的一个按钮是「撤销合并」。它能把两条原始记录一起放回列表。"#,
    ),
    (
        Some("出发前只剩十分钟，怎么确认它真的能离线用？"),
        r#"## 周日验收清单

把电脑当成已经上了火车。先退出应用，再关掉网络，让它从本地文件重新启动。

1. 搜索「海边」，找到那篇游记，确认两条备注都在。
2. 打开文章，看看能否直接读到「海风从站台吹来」。
3. 把进度改成「已读」，退出再打开，确认修改还在。

最后试一篇只存了网址的文章。它应该马上显示你的备注，并提醒你联网后才能访问原文。整个过程都不用等加载动画消失。"#,
    ),
];

const MIGRATION: &str = r#"## 换机前先备份

在旧电脑上退出应用，把 `reading.json` 复制到新电脑。保留旧文件，在新电脑上选「打开已有清单」，再断网搜索「海边」。

能看到两条备注、读到第二段，且阅读进度仍是「已读」，这次迁移就完成了。"#;

fn assistant_text(id: &str, body: &str) -> String {
    if quest::enabled() {
        format!("[replay:{id}] {body}")
    } else {
        body.to_owned()
    }
}

fn seed_task(bridge: &mut BridgeState, id: &str, turns: &[(Option<&str>, &str)]) {
    let prompt = turns[0].0.expect("a task starts with a prompt");
    let mut latest = None;
    for (index, &(question, answer)) in turns.iter().enumerate() {
        if let Some(body) = question {
            let text = if !quest::enabled() {
                body.to_owned()
            } else if latest.is_some() {
                quest::Quote::new(id, prompt, latest).wire(body)
            } else {
                format!("[{id}] {body}")
            };
            dispatch_and_notify(
                bridge,
                &AcpEventData::LocalUserBubble {
                    text,
                    attachments: Vec::new(),
                },
            );
        }
        dispatch_and_notify(
            bridge,
            &AcpEventData::CommittedAssistantText {
                text: assistant_text(id, answer),
                reasoning: None,
                message_id: Some(format!("{id}-{index}")),
            },
        );
        latest = Some(answer);
    }
}

const WALK: &str = r#"## 从车站走到河边

出站先别急着过桥。站前广场右手边有条窄巷，沿着旧货栈的砖墙走到尽头，就能看见河。三小时里只安排三个停留点，给走得慢的人也留出拍照的时间。

### 前半小时，找一找老站的痕迹

1. 在大钟下面点齐人数，给晚到的人留十分钟。
2. 从广场回头拍一张车站全景。看看屋顶上新加的钢架，和下面拱门用的材料有什么不同。
3. 顺着货栈外墙走，找一找旧门牌。门已经封了，砖缝里还留着一圈浅色的油漆。

从这里就能看见桥头的水塔。记住它的位置，后面的小路即使走岔了，也可以沿原路回来。

### 第二段，沿河往上游走

先在桥下停一会儿。水面低的时候，石阶最下面几级能看得很清楚。过去船靠岸后，人们就是从这里把货物搬上来的。

过桥以后，沿着对岸的骑楼慢慢走。隔着河再看一眼刚才那排仓库，你会发现几乎每扇大门都对着一个码头。

| 停留点 | 看什么 | 留多久 |
| --- | --- | --- |
| 桥下石阶 | 刻在石壁上的水位线 | 10 分钟 |
| 骑楼转角 | 河对岸的仓库和码头 | 15 分钟 |
| 邮局门前 | 信箱、门牌和旧地图 | 10 分钟 |

## 雨天改走有顶的街

如果出发时就在下雨，从车站东侧的连廊直接去邮局。门厅里挂着一张旧地图，能找到现在已经填平的支流。大家各挑一条小路，在地图上找出它过去的名字。

雨小了再往桥头走。一路都有屋檐，不必下到河边。雨一直没停，就在骑楼里找间面馆坐一会儿，顺便把每个人拍到的门牌拼成一条街。

## 在书店会合

把最后四十五分钟留给旧书店。进门左边是地方志和老画册，可以试着找找刚才经过的那排仓库。

临走前每人挑一张今天的照片，讲讲自己为什么在那个地方停下来。"#;

const PHOTOS: &[(Option<&str>, &str)] = &[
    (
        Some("这批老照片怎么整理？"),
        r#"## 先保留原片

把相机、旧手机和家人发来的压缩包分开放。第一遍只复制，先不要改名。哪怕两张照片看起来一样，也可能有一张保存着拍摄时间，另一张留着手写的说明。

我会先建三个目录。

```text
相册/
  原片/
  整理中/
  给家人/
```

在「整理中」挑一小批照片试做。遇到扫描件，先看看照片背面有没有日期，有的话把背面也扫下来，和正面放在一起。"#,
    ),
    (
        Some("有一半照片没日期，目录要怎么分？"),
        r#"## 按年份归档

先看能确定的日期。生日蛋糕上的数字、门口贴的春联、旅行票根上的印章，往往比文件的修改时间可靠。

| 已知信息 | 放在哪里 |
| --- | --- |
| 能确定年月 | 1998 年 / 10 月 |
| 只知道年份 | 1998 年 / 月份待核对 |
| 完全记不清 | 待辨认 |

把不确定的线索写在备注里。例如「外婆家还没换窗户，应该是搬家以前」。下次有人认出来，就能顺着这条线索找到同一卷胶片里的其他照片。"#,
    ),
    (
        Some("整理完以后，怎么确认备份真的能用？"),
        r#"## 最后做一次恢复演练

先把整理好的相册复制到另一块硬盘，等复制结束后弹出硬盘，再重新接上。

1. 新建一个空目录，从备份里恢复一个完整年份。
2. 分别打开一张手机照片、一张扫描件和一张带备注的照片。
3. 对照原目录检查文件数、拍摄日期和备注，确认正反两张扫描件都能找到。

最后让家人试着找一张熟悉的合影。找得到、看得清、能讲出当时的故事，这个相册就可以交给他们了。"#,
    ),
];

struct SampleTask {
    id: &'static str,
    turns: &'static [(Option<&'static str>, &'static str)],
    follow_up: &'static str,
}

const TASKS: &[SampleTask] = &[
    SampleTask {
        id: "Q1",
        turns: &[(
            Some("给晚上的读书会起个名字。"),
            "叫「灯下十页」吧。每人带来十页最近读过的书，挑一句念给大家听。",
        )],
        follow_up: "还可以叫「夜读一页」。",
    },
    SampleTask {
        id: "Q2",
        turns: READING,
        follow_up: MIGRATION,
    },
    SampleTask {
        id: "Q3",
        turns: &[(
            Some(
                "帮我策划一次旧城散步。我们有三小时，从火车站出发，想沿河看看老建筑，最后找间书店坐下来。下雨的话也要有备选路线。",
            ),
            WALK,
        )],
        follow_up: "把集合点改在站内。大家先到售票厅的大钟下面碰头，再一起从东侧连廊出发。",
    },
    SampleTask {
        id: "Q4",
        turns: &[(
            Some("帮我写一条借书提醒。"),
            r#"还书日是周五。来读书会时，记得带上上次借的书。进门右手边有个蓝色的箱子，把书放进去就好。

如果你正好读到精彩的地方，提前告诉我一声就行。我会帮你问问下一位读者，看看能不能再留一周。

顺便也欢迎你留张小纸条，写下最喜欢的一句话，夹在书里送给下一个人。"#,
        )],
        follow_up: "周五见，记得带上借的书。还想再读一周也可以，提前和我说一声就好。",
    },
    SampleTask {
        id: "Q5",
        turns: PHOTOS,
        follow_up: "先拿十张试试。选几张不同年份的照片，带上两张没日期的扫描件，做完一轮再整理剩下的。",
    },
];

async fn run_seeded(tasks: &[SampleTask]) {
    let (mut bridge, mut requests, mut bubbles) = fixture("模拟数据");
    let mut history = std::collections::HashMap::new();
    for task in tasks {
        seed_task(&mut bridge, task.id, task.turns);
        history.insert(task.id, (task, task.turns.last().unwrap().1));
    }

    run_shell(async move {
        let mut sequence = 0_u64;
        while let Some(SubmitRequest::AgentText { text, .. }) = requests.recv().await {
            let event = bubbles.recv().await.unwrap().event;
            assert!(
                matches!(&event, AcpEventData::LocalUserBubble { text: shown, .. } if shown == &text)
            );
            dispatch_and_notify(&mut bridge, &event);
            let answer = if quest::enabled() {
                let (id, body) = quest::parse_user(&text).expect("missing Quest ID");
                if let Some((task, latest)) = history.get_mut(id) {
                    let quote = quest::Quote::new(id, task.turns[0].0.unwrap(), Some(*latest));
                    assert_eq!(text, quote.wire(body));
                    *latest = task.follow_up;
                    assistant_text(id, task.follow_up)
                } else {
                    assistant_text(id, "收到新问题。")
                }
            } else {
                MIGRATION.to_owned()
            };
            sequence += 1;
            publish(&mut bridge, &format!("follow-{sequence}"), &[&answer]).await;
        }
    })
    .await;
}

#[tokio::test]
#[serial_test::serial]
#[ignore = "interactive real terminal; compare chat and quest fixture modes in separate processes"]
async fn long_thread_pty() {
    apply_fixture_quest_mode();
    run_seeded(&TASKS[..2]).await;
}

#[tokio::test]
#[serial_test::serial]
#[ignore = "interactive real terminal; verify stacked tasks with the quest fixture mode"]
async fn stacked_quests_pty() {
    apply_fixture_quest_mode();
    assert!(quest::enabled());
    run_seeded(TASKS).await;
}

/// Launch the normal interactive ACP host with the isolated test home and
/// loopback model configured by the PTY driver. No injected transcript.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
#[ignore = "interactive Linux terminal with a loopback provider"]
async fn queue_pty() {
    assert_eq!(std::env::var("PERI_QUEST_PTY_LOCAL").as_deref(), Ok("1"));
    let notify = crate::kit::panic::init_panic_notify();
    crate::kit::entry::run_kit_fullscreen(crate::launch::TuiLaunchOptions::default(), notify)
        .await
        .expect("fullscreen ACP session");
}
