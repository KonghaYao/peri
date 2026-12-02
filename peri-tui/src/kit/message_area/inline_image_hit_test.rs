//! 消息区内联图片命中与按压结算。
//!
//! 保护点：
//! - 只有按下与松手命中同一目标、同一会话/布局/滚动位置且未被遮挡才打开；
//! - 拖拽（press 被清空）、滚轮/resize（handler 清空）、图源版本变化、查看器代次
//!   变化都会让旧按压失效；
//! - 阅读锚点捕获顶部条目身份 + 槽内行；恢复按 hash 重新定位条目。

use super::*;
use crate::kit::image_viewer::model::ViewerFollow;
use crate::kit::image_viewer_host::ViewerHost;

fn png(dir: &tempfile::TempDir) -> String {
    let file = dir.path().join("hit.png");
    let image = image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 30, 30, 255]));
    image
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("hit fixture png");
    file.to_str().expect("utf8").replace('\\', "/")
}

fn hit(rect: Rect, logical_idx: usize, source: ViewerSourceId) -> InlineImageHit {
    InlineImageHit {
        rect,
        slot_index: 0,
        vm_hash: 7,
        logical_idx,
        source,
        label: false,
    }
}

fn area() -> Rect {
    Rect::new(0, 0, 60, 20)
}

fn ctx(session: u64, area: Rect, scroll_y: usize, occluded: bool) -> ReleaseContext {
    ReleaseContext {
        session,
        area,
        scroll_y,
        occluded,
    }
}

#[test]
fn press_and_release_require_the_same_target_and_layout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = ViewerSourceId::File(png(&dir));
    let other = ViewerSourceId::File("/tmp/never-read.png".to_string());
    let hits = vec![
        hit(Rect::new(0, 0, 10, 5), 0, source.clone()),
        hit(Rect::new(20, 0, 10, 5), 2, other),
    ];
    let press = press_at(&hits, 1, 1, 1, area(), 0).expect("命中图片应登记按压");

    assert_eq!(
        release_at(Some(&press), &hits, 1, 1, ctx(1, area(), 0, false)),
        Some(InlineTarget {
            slot_index: 0,
            vm_hash: 7,
            logical_idx: 0,
            source: source.clone(),
        })
    );
    assert_eq!(
        release_at(Some(&press), &hits, 21, 1, ctx(1, area(), 0, false)),
        None,
        "松手命中另一张图不得打开"
    );
    assert_eq!(
        release_at(Some(&press), &hits, 1, 1, ctx(2, area(), 0, false)),
        None,
        "会话切换使旧按压失效"
    );
    assert_eq!(
        release_at(
            Some(&press),
            &hits,
            1,
            1,
            ctx(1, Rect::new(0, 0, 80, 20), 0, false),
        ),
        None,
        "resize（区域变化）使旧按压失效"
    );
    assert_eq!(
        release_at(Some(&press), &hits, 1, 1, ctx(1, area(), 3, false)),
        None,
        "滚动使旧按压失效"
    );
    assert_eq!(
        release_at(Some(&press), &hits, 1, 1, ctx(1, area(), 0, true)),
        None,
        "前景遮挡时不得打开"
    );
    assert_eq!(
        release_at(None, &hits, 1, 1, ctx(1, area(), 0, false)),
        None,
        "拖拽/滚轮清空按压后松手不打开"
    );
}

#[test]
fn source_version_change_invalidates_press() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = png(&dir);
    let source = ViewerSourceId::File(path.clone());
    let hits = vec![hit(Rect::new(0, 0, 10, 5), 0, source)];
    let press = press_at(&hits, 1, 1, 1, area(), 0).expect("按压");
    std::fs::write(&path, b"different bytes").expect("改写图源");
    assert_eq!(
        release_at(Some(&press), &hits, 1, 1, ctx(1, area(), 0, false)),
        None,
        "图源版本变化使旧按压失效"
    );
}

#[test]
fn unresolvable_source_cannot_start_press() {
    // 远程/危险 scheme 无法解析为本地图源：查看器没有可等待的目标，不登记按压。
    let hits = vec![hit(
        Rect::new(0, 0, 10, 5),
        0,
        ViewerSourceId::File("https://example.com/remote.png".to_string()),
    )];
    assert!(
        press_at(&hits, 1, 1, 1, area(), 0).is_none(),
        "不可解析图源不登记按压（保留原占位）"
    );
}

#[test]
fn viewer_epoch_change_invalidates_press() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hits = vec![hit(
        Rect::new(0, 0, 10, 5),
        0,
        ViewerSourceId::File(png(&dir)),
    )];
    let press = press_at(&hits, 1, 1, 1, area(), 0).expect("按压");
    ViewerHost::bump_epoch_for_test();
    assert_eq!(
        release_at(Some(&press), &hits, 1, 1, ctx(1, area(), 0, false)),
        None,
        "查看器打开/关闭/抢占代次变化使旧按压失效"
    );
}

fn cache(hash: u64, rows: usize) -> VmCacheSlot {
    VmCacheSlot {
        content_hash: hash,
        visual_rows: rows,
        ..VmCacheSlot::default()
    }
}

#[test]
fn capture_restore_encodes_top_entry_and_focus() {
    let caches = vec![cache(7, 10), cache(9, 4)];

    let browsing = capture_restore(&caches, 12, false, None);
    assert_eq!(browsing.follow, ViewerFollow::BrowseHistory);
    assert_eq!(
        browsing.anchor,
        Some(ReadingAnchorKey {
            entry: "1:9".to_string(),
            row: 2,
        }),
        "顶部落在第二个条目内第 2 行"
    );
    assert!(browsing.input_focus, "无条目焦点时输入区持有焦点");
    assert_eq!(browsing.focused_entry, None);

    let focused = FocusedEntry { slot: 0, key: None };
    let with_focus = capture_restore(&caches, 3, true, Some(&focused));
    assert_eq!(with_focus.follow, ViewerFollow::FollowBottom);
    assert_eq!(with_focus.focused_entry, Some(0));
    assert!(!with_focus.input_focus);
    assert_eq!(
        with_focus.anchor,
        Some(ReadingAnchorKey {
            entry: "0:7".to_string(),
            row: 3,
        })
    );
}

#[test]
fn restore_maps_anchor_back_to_slot_start() {
    let caches = vec![cache(7, 10), cache(9, 4)];
    assert_eq!(resolve_slot(&caches, 1, 9), Some(1));
    assert_eq!(
        resolve_slot(&caches, 0, 9),
        Some(1),
        "条目重排后按 hash 找回"
    );
    assert_eq!(resolve_slot(&caches, 0, 99), None);
    assert_eq!(slot_start(&caches, 1), 10);
    assert_eq!(parse_anchor("1:9"), Some((1, 9)), "锚点格式 = slot:hash");
    assert_eq!(parse_anchor("broken"), None);
}

#[test]
fn restore_offset_uses_entry_hash_after_reorder() {
    let caches = vec![cache(7, 10), cache(9, 4)];
    let target = RestoreTarget {
        follow: ViewerFollow::BrowseHistory,
        anchor: Some(ReadingAnchorKey {
            entry: "0:9".to_string(),
            row: 3,
        }),
        focused_entry: None,
        input_focus: true,
    };
    assert_eq!(
        restore_offset(&target, &caches),
        Some(13),
        "条目重排后按 hash 找回：第 2 个条目起点 10 + 行 3"
    );
    let missing = RestoreTarget {
        anchor: Some(ReadingAnchorKey {
            entry: "0:404".to_string(),
            row: 3,
        }),
        ..target
    };
    assert_eq!(
        restore_offset(&missing, &caches),
        None,
        "条目已消失时保持当前位置"
    );
}

#[test]
fn focus_restore_prefers_input_or_original_entry() {
    let mut target = RestoreTarget {
        follow: ViewerFollow::BrowseHistory,
        anchor: None,
        focused_entry: Some(2),
        input_focus: false,
    };
    assert_eq!(restore_focus_slot(&target), Some(2));
    target.input_focus = true;
    assert_eq!(
        restore_focus_slot(&target),
        None,
        "打开前输入区持有焦点时关闭后不恢复条目焦点"
    );
    target.input_focus = false;
    target.focused_entry = None;
    assert_eq!(restore_focus_slot(&target), None);
}

/// 关闭恢复规划：跟随态贴底、浏览态按 hash 回到条目偏移、认不出时不动。
#[test]
fn restore_plan_covers_follow_offset_and_focus() {
    let caches = vec![cache(7, 10), cache(9, 4)];
    let browsing = RestoreTarget {
        follow: ViewerFollow::BrowseHistory,
        anchor: Some(ReadingAnchorKey {
            entry: "0:9".to_string(),
            row: 3,
        }),
        focused_entry: Some(1),
        input_focus: false,
    };
    assert_eq!(
        plan_restore(&browsing, &caches),
        RestorePlan {
            scroll: ScrollRestore::Offset(13),
            focus: FocusRestore::Entry(1),
        },
        "条目重排后按 hash 找回：起点 10 + 行 3，并恢复条目焦点"
    );

    let following = RestoreTarget {
        follow: ViewerFollow::FollowBottom,
        ..browsing.clone()
    };
    assert_eq!(
        plan_restore(&following, &caches),
        RestorePlan {
            scroll: ScrollRestore::FollowBottom,
            focus: FocusRestore::Entry(1),
        },
        "跟随态关闭后贴底（锚点不参与）"
    );

    let input = RestoreTarget {
        follow: ViewerFollow::BrowseHistory,
        anchor: None,
        focused_entry: None,
        input_focus: true,
    };
    assert_eq!(
        plan_restore(&input, &caches),
        RestorePlan {
            scroll: ScrollRestore::Keep,
            focus: FocusRestore::Input,
        },
        "无锚点保持当前位置，焦点回到输入区"
    );

    let lost = RestoreTarget {
        anchor: Some(ReadingAnchorKey {
            entry: "0:404".to_string(),
            row: 3,
        }),
        ..input
    };
    assert_eq!(
        plan_restore(&lost, &caches).scroll,
        ScrollRestore::Keep,
        "条目已消失时不补偿"
    );
}
