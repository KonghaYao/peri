use super::*;
use crate::kit::message_area::grid::{TextLineSource, ZoneTransition};
use crate::kit::tui_render_unit::{
    EntryStatus, FoldState, TuiAssistantBubble, TuiDivider, TuiReasoningBlock, TuiUserBubble,
};
use std::sync::Arc;

fn user(text: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(text.to_owned()))
}

fn answer(text: &str) -> TuiRenderUnit {
    TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
        text: text.to_owned(),
        reasoning: None,
        message_id: None,
        started_at: None,
        duration_ms: None,
        content_hash: 0,
    }))
}

fn separator() -> TuiRenderUnit {
    TuiRenderUnit::TuiDivider(TuiDivider {
        label: None,
        content_hash: 0,
    })
}

#[test]
fn chat_reply_divider_does_not_change_reply_zones() {
    let long = "long ".repeat(30);
    for (first, second) in [
        ("short", "short"),
        ("short", long.as_str()),
        (long.as_str(), "short"),
        (long.as_str(), long.as_str()),
    ] {
        let without = im::vector![user("ask"), answer(first), answer(second)];
        let with = im::vector![user("ask"), answer(first), separator(), answer(second)];
        let expected_divider = if first == "short" {
            ZoneTransition::DividerProcessTrack
        } else {
            ZoneTransition::None
        };
        assert_eq!(zone_transition(&with, 2), expected_divider);
        assert_eq!(zone_transition(&without, 1), zone_transition(&with, 1));
        assert_eq!(zone_transition(&without, 2), zone_transition(&with, 3));
    }
}

#[test]
fn turn_divider_before_a_user_prompt_keeps_its_process_step() {
    let items = im::vector![answer("short"), separator(), user("next")];
    assert_eq!(
        zone_transition(&items, 1),
        ZoneTransition::ExitProcess(TextLineSource::Divider)
    );
    assert_eq!(zone_transition(&items, 2), ZoneTransition::None);
}

#[test]
fn reply_divider_transition_joins_process_track_only_after_a_transparent_process_reply() {
    let long = "long ".repeat(30);
    let cases: Vec<(im::Vector<TuiRenderUnit>, usize, Option<ZoneTransition>)> = vec![
        (
            im::vector![answer("short"), separator(), answer("short")],
            1,
            Some(ZoneTransition::DividerProcessTrack),
        ),
        (
            im::vector![answer("short"), separator(), answer(long.as_str())],
            1,
            Some(ZoneTransition::DividerProcessTrack),
        ),
        (
            im::vector![answer(long.as_str()), separator(), answer("short")],
            1,
            Some(ZoneTransition::None),
        ),
        (
            im::vector![answer(long.as_str()), separator(), answer(long.as_str())],
            1,
            Some(ZoneTransition::None),
        ),
        (
            im::vector![answer("short"), separator(), user("next")],
            1,
            None,
        ),
        (
            im::vector![user("ask"), separator(), answer("short")],
            1,
            None,
        ),
        (
            im::vector![
                answer("short"),
                TuiRenderUnit::TuiDivider(TuiDivider {
                    label: Some("round".into()),
                    content_hash: 1,
                }),
                answer("short")
            ],
            1,
            None,
        ),
    ];
    for (items, slot, expected) in cases {
        let transition = zone_transition(&items, slot);
        match expected {
            Some(expected) => assert_eq!(transition, expected, "{items:?}"),
            None => assert_ne!(transition, ZoneTransition::DividerProcessTrack, "{items:?}"),
        }
    }
}

#[test]
fn quest_follow_up_boundary_follows_the_previous_process_track() {
    let long = "long ".repeat(30);
    let short_to_follow_up = im::vector![
        user("ask"),
        answer("short"),
        separator(),
        user("follow"),
        answer(long.as_str())
    ];
    assert_eq!(
        zone_transition_quest(&short_to_follow_up, 2),
        ZoneTransition::DividerProcessTrack,
        "上一帖短回复结束在过程区，Answer → FollowUp 分隔线仍接续过程轨道"
    );
    assert_eq!(
        zone_transition_quest(&short_to_follow_up, 3),
        ZoneTransition::ExitProcess(TextLineSource::User),
        "FollowUp 前的退出台阶移到分隔线之后，由 FollowUp 自身承担"
    );
    let long_to_follow_up = im::vector![
        user("ask"),
        answer(long.as_str()),
        separator(),
        user("follow")
    ];
    assert_eq!(
        zone_transition_quest(&long_to_follow_up, 2),
        ZoneTransition::None,
        "上一帖长回复结束在文本区，分隔线留在文本区基准列"
    );
    let follow_up_to_short = im::vector![user("ask"), user("follow"), separator(), answer("short")];
    assert_eq!(
        zone_transition_quest(&follow_up_to_short, 2),
        ZoneTransition::None,
        "上一帖 FollowUp 结束在文本区，分隔线留在文本区基准列"
    );
    assert_eq!(
        zone_transition_quest(&follow_up_to_short, 3),
        ZoneTransition::EnterProcess(TextLineSource::User),
        "FollowUp → 短回复的进入台阶由短回复承担"
    );
    let labeled = im::vector![
        user("ask"),
        answer("short"),
        TuiRenderUnit::TuiDivider(TuiDivider {
            label: Some("round".into()),
            content_hash: 1,
        }),
        user("follow")
    ];
    assert!(
        !matches!(
            zone_transition_quest(&labeled, 2),
            ZoneTransition::DividerProcessTrack
        ),
        "带标签分隔线不属于透明 post 分隔线"
    );
    let chat_turn = im::vector![user("ask"), answer("short"), separator(), user("next")];
    assert_eq!(
        zone_transition(&chat_turn, 2),
        ZoneTransition::ExitProcess(TextLineSource::Divider),
        "Chat turn 分隔线保持既有布局，不因 Quest 追问边界规则改变"
    );
}

#[test]
fn quest_answer_boundaries_share_transparent_process_track() {
    let items = im::vector![user("ask"), answer("short"), separator(), answer("short")];
    assert_eq!(
        zone_transition_quest(&items, 2),
        ZoneTransition::DividerProcessTrack
    );
    assert_eq!(zone_transition_quest(&items, 3), ZoneTransition::None);
    let long = "long ".repeat(30);
    let items = im::vector![
        user("ask"),
        answer(long.as_str()),
        separator(),
        answer("short")
    ];
    assert_eq!(zone_transition_quest(&items, 2), ZoneTransition::None);
    assert_eq!(
        zone_transition_quest(&items, 3),
        ZoneTransition::EnterProcess(TextLineSource::Assistant)
    );
}

#[test]
fn reasoning_only_neighbor_is_not_a_transparent_reply_separator() {
    let reasoning_only = TuiRenderUnit::TuiAssistantBubble(Arc::new(TuiAssistantBubble {
        text: String::new(),
        reasoning: Some(TuiReasoningBlock {
            text: "thinking".into(),
            fold: FoldState::Collapsed,
            status: EntryStatus::Completed,
            is_running: false,
            started_at: None,
            duration_ms: None,
        }),
        message_id: Some("m1".into()),
        started_at: None,
        duration_ms: None,
        content_hash: 0,
    }));
    let items = im::vector![reasoning_only, separator(), answer("long answer")];
    assert_eq!(
        zone_transition(&items, 1),
        ZoneTransition::ExitProcess(TextLineSource::Divider),
        "纯 reasoning 后的分隔线按普通边界转场，不做透明回复分隔线"
    );
}
