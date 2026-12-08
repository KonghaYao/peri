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

fn png_named(dir: &tempfile::TempDir, name: &str) -> String {
    let file = dir.path().join(name);
    let image = image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 30, 30, 255]));
    image
        .save_with_format(&file, image::ImageFormat::Png)
        .expect("hit fixture png");
    file.to_str().expect("utf8").replace('\\', "/")
}

fn png(dir: &tempfile::TempDir) -> String {
    png_named(dir, "hit.png")
}

fn hit(rect: Rect, image_ordinal: usize, source: ViewerSourceId) -> InlineImageHit {
    InlineImageHit {
        rect,
        slot_index: 0,
        vm_hash: 7,
        image_ordinal,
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
            image_ordinal: 0,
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

/// 按下时只有第二张有放置；按住期间前置图 pending→ready 插入、第二张下移。
/// 松手落在第二张的新位置仍打开它（`InlineTarget.image_ordinal` 稳定）；
/// 落在前置图/旧坐标不打开。
#[test]
#[serial_test::serial]
fn press_survives_pending_to_ready_reorder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = ViewerSourceId::File(png_named(&dir, "first.png"));
    let second = ViewerSourceId::File(png_named(&dir, "second.png"));

    let before = vec![hit(Rect::new(0, 0, 10, 5), 1, second.clone())];
    let press = press_at(&before, 1, 1, 1, area(), 0).expect("按压第二张");

    // 前置图就绪：插入序号 0 的放置，第二张整体下移；序号不变。
    let after = vec![
        hit(Rect::new(0, 0, 10, 5), 0, first.clone()),
        hit(Rect::new(0, 8, 10, 5), 1, second.clone()),
    ];
    assert_eq!(
        release_at(Some(&press), &after, 1, 9, ctx(1, area(), 0, false)),
        Some(InlineTarget {
            slot_index: 0,
            vm_hash: 7,
            image_ordinal: 1,
            source: second.clone(),
        }),
        "松手落在被按图的新位置仍打开它（不是同下标的第一张）"
    );
    assert_eq!(
        release_at(Some(&press), &after, 1, 1, ctx(1, area(), 0, false)),
        None,
        "旧坐标现在命中前置图，不得打开它"
    );
}

#[test]
#[serial_test::serial]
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

// ── 关闭恢复的真实状态效果（apply_restore / register_restore_effect）─────────
//
// `plan_restore` 是纯规划，上面已锁定；这里驱动真实写入：跟随开关、滚动偏移与
// 条目焦点。`State` 只能由 hooks 创建，因此用一个最小挂载组件（`render_frames`
// 驱动 update → effect）持有状态，并把当帧结果抄进 thread-local 供断言。

use crate::kit::atoms::{FOCUSED_ENTRY, VIEW_MODELS, ViewModelsSnapshot};
use crate::kit::message_area::scroll::ScrollPos;
use std::cell::RefCell;

#[derive(Default)]
struct RestoreSnapshot {
    follow: Option<bool>,
    offset: Option<usize>,
    focus: Option<Option<FocusedEntry>>,
}

thread_local! {
    static RESTORE_OBSERVED: RefCell<RestoreSnapshot> = RefCell::new(RestoreSnapshot::default());
    static RESTORE_TARGET: RefCell<Option<RestoreTarget>> = const { RefCell::new(None) };
}

/// 无绘制内容的最小组件：只占位，方便 `element!` 挂载。
struct RestoreProbe;

impl Component for RestoreProbe {
    type Props<'a> = NoProps;

    fn new(_props: &Self::Props<'_>) -> Self {
        Self
    }

    fn update(
        &mut self,
        _props: &mut Self::Props<'_>,
        _hooks: Hooks,
        _updater: &mut ComponentUpdater,
    ) {
    }

    fn draw(&mut self, _drawer: &mut ComponentDrawer<'_, '_>) {}
}

/// 生产恢复路径的挂载探针：注册 `register_restore_effect`（effect 在 update 内
/// 同步执行），随后把 `follow_bottom` / `scroll` / `FOCUSED_ENTRY` 抄进快照。
#[component]
fn RestoreEffectProbe(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let follow = hooks.use_state(|| false);
    let scroll = hooks.use_state(|| {
        let mut pos = ScrollPos::default();
        pos.set_offset(999);
        pos
    });
    let caches = hooks.use_state(|| {
        crate::kit::message_area::TimelineStore::from_fixture_slots(vec![cache(7, 10), cache(9, 4)])
    });
    super::register_restore_effect(&mut hooks, follow, scroll, caches);
    RESTORE_OBSERVED.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.follow = Some(*follow.read());
        slot.offset = Some(scroll.read().offset());
        slot.focus = Some(FOCUSED_ENTRY.state().read().clone());
    });
    element!(RestoreProbe())
}

/// 直接调用 `apply_restore` 的探针：锁定它写入的三处状态，不经过 effect 订阅。
#[component]
fn DirectRestoreProbe(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let follow = hooks.use_state(|| false);
    let scroll = hooks.use_state(ScrollPos::default);
    let caches = hooks.use_state(Vec::<VmCacheSlot>::new);
    *caches.write_no_update() = vec![cache(7, 10), cache(9, 4)];
    let target = RESTORE_TARGET.with(|slot| slot.borrow().clone());
    if let Some(target) = target {
        super::apply_restore(&target, &follow, &scroll, &caches.read());
    }
    RESTORE_OBSERVED.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.follow = Some(*follow.read());
        slot.offset = Some(scroll.read().offset());
        slot.focus = Some(FOCUSED_ENTRY.state().read().clone());
    });
    element!(RestoreProbe())
}

fn observe<T>(f: impl FnOnce(&RestoreSnapshot) -> T) -> T {
    RESTORE_OBSERVED.with(|slot| {
        let slot = slot.borrow();
        f(&slot)
    })
}

fn install_view_models() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot {
        generation: 1,
        items: vec![
            crate::kit::tui_render_unit::TuiRenderUnit::TuiUserBubble(
                crate::kit::tui_render_unit::TuiUserBubble::new("first".to_string()),
            ),
            crate::kit::tui_render_unit::TuiRenderUnit::TuiUserBubble(
                crate::kit::tui_render_unit::TuiUserBubble::new("second".to_string()),
            ),
        ]
        .into(),
    };
    *FOCUSED_ENTRY.state().write() = None;
}

#[test]
#[serial_test::serial]
fn apply_restore_writes_follow_offset_and_entry_focus() {
    install_view_models();
    RESTORE_OBSERVED.with(|slot| *slot.borrow_mut() = RestoreSnapshot::default());
    // 条目重排后按 hash 找回：锚点声明 slot 0 / hash 9 → 实际 slot 1（起点 10）+ 行 3。
    RESTORE_TARGET.with(|slot| {
        *slot.borrow_mut() = Some(RestoreTarget {
            follow: ViewerFollow::BrowseHistory,
            anchor: Some(ReadingAnchorKey {
                entry: "0:9".to_string(),
                row: 3,
            }),
            focused_entry: Some(1),
            input_focus: false,
        });
    });
    let _ = ratatui_kit::test_util::render_frame(element!(DirectRestoreProbe()), 10, 2);

    assert_eq!(observe(|s| s.follow), Some(false), "浏览态关闭后不吸底");
    assert_eq!(
        observe(|s| s.offset),
        Some(13),
        "按 hash 找回条目起点 10 + 锚点行 3"
    );
    assert_eq!(
        observe(|s| s.focus.clone()).flatten(),
        Some(FocusedEntry { slot: 1, key: None }),
        "恢复条目焦点"
    );

    // 跟随态：贴底（usize::MAX 哨兵），焦点回到输入区。
    *FOCUSED_ENTRY.state().write() = Some(FocusedEntry { slot: 0, key: None });
    RESTORE_TARGET.with(|slot| {
        *slot.borrow_mut() = Some(RestoreTarget {
            follow: ViewerFollow::FollowBottom,
            anchor: None,
            focused_entry: None,
            input_focus: true,
        });
    });
    let _ = ratatui_kit::test_util::render_frame(element!(DirectRestoreProbe()), 10, 2);
    assert_eq!(observe(|s| s.follow), Some(true), "跟随态关闭后继续吸底");
    assert_eq!(observe(|s| s.offset), Some(usize::MAX), "贴底哨兵");
    assert_eq!(observe(|s| s.focus.clone()), Some(None), "焦点回到输入区");
}

#[test]
#[serial_test::serial]
fn restore_effect_applies_and_consumes_the_viewer_result() {
    install_view_models();
    RESTORE_OBSERVED.with(|slot| *slot.borrow_mut() = RestoreSnapshot::default());
    *FOCUSED_ENTRY.state().write() = None;
    image_viewer_host::VIEWER_RESTORE_RESULT.set(Some(RestoreTarget {
        follow: ViewerFollow::BrowseHistory,
        anchor: Some(ReadingAnchorKey {
            entry: "1:9".to_string(),
            row: 2,
        }),
        focused_entry: Some(0),
        input_focus: false,
    }));

    let _ = ratatui_kit::test_util::render_frame(element!(RestoreEffectProbe()), 10, 2);

    assert_eq!(observe(|s| s.follow), Some(false));
    assert_eq!(observe(|s| s.offset), Some(12), "条目 1 起点 10 + 行 2");
    assert_eq!(
        observe(|s| s.focus.clone()).flatten(),
        Some(FocusedEntry { slot: 0, key: None })
    );
    assert!(
        image_viewer_host::VIEWER_RESTORE_RESULT
            .state()
            .read()
            .is_none(),
        "effect 消费后必须清空结果槽（否则每帧重复应用）"
    );
}

#[test]
fn indexed_viewer_snapshot_matches_open_across_empty_slots_wraps_and_footer() {
    use crate::kit::message_area::selection::{SlotIndex, SlotLines, WrappedLineInfo};
    use ratatui::text::Line;

    let mut index = SlotIndex::default();
    assert!(indexed_top(&[], &index, 0).is_none());
    let mut caches = Vec::new();
    for (slot, rows) in [0, 4, 0, 2, 0].into_iter().enumerate() {
        caches.push(cache(slot as u64, rows));
        let lines = Arc::new(SlotLines::single(Arc::new(vec![Line::from("row")])));
        let map = WrappedLineInfo {
            logical_idx: 0,
            visual_start: 0,
            visual_end: rows,
            slot_index: slot,
        };
        index.set_slot(slot, lines, &[map], true);
    }
    for top in 0..=index.total_visual() + 2 {
        let indexed = restore_target(indexed_top(&caches, &index, top), top, false, None);
        assert_eq!(
            indexed.anchor,
            capture_restore(&caches, top, false, None).anchor
        );
    }
}

/// 真实 `TimelineStore`：每帧快照按当帧行索引查找，必须与打开路径的线性查找同值，
/// 包括空槽、折行槽、页脚与底部留白。
#[test]
#[serial_test::serial]
fn published_snapshot_matches_linear_capture_on_prepared_layout() {
    use crate::kit::atoms::{
        LANG_VERSION, STRUCTURAL_EPOCH, TranscriptPublication, ViewModelsSnapshot,
    };
    use crate::kit::entry_render_cache::{EntryRenderContext, EntrySurface};
    use crate::kit::message_area::TimelineStore;
    use crate::kit::message_area::grid::GridSpec;
    use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiRenderUnit, TuiUserBubble};
    use peri_theme::atoms::THEME_ATOM;

    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let empty = || {
        TuiRenderUnit::TuiAssistantBubble(
            TuiAssistantBubble {
                text: String::new(),
                reasoning: None,
                message_id: None,
                started_at: None,
                duration_ms: None,
                content_hash: 1,
            }
            .into(),
        )
    };
    let wrapped =
        "Reading anchor wraps at 80 columns 中文🙂 and keeps going for several rows. ".repeat(2);
    let snapshot = ViewModelsSnapshot {
        generation: 1,
        items: vec![
            empty(),
            TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(wrapped)),
            empty(),
            TuiRenderUnit::TuiUserBubble(TuiUserBubble::new("short".to_string())),
            empty(),
        ]
        .into(),
    };
    let publication = TranscriptPublication {
        structural_epoch: STRUCTURAL_EPOCH.get(),
        ..Default::default()
    };
    let context = EntryRenderContext::capture(
        Arc::clone(&THEME_ATOM.state().read()),
        LANG_VERSION.get(),
        EntrySurface::Message,
        0,
        crate::kit::inline_image::DEFAULT_AREA_HEIGHT,
    );
    let grid = GridSpec::grid_for(80);
    let mut store = TimelineStore::default();
    store.prepare(
        &snapshot,
        &publication,
        grid,
        grid.line_width(),
        context,
        1,
        0,
        0,
        6,
        false,
    );

    // 索引与槽位缓存同源：同长、同行数。任一处不等都会让新查找读到错误的槽。
    assert_eq!(store.layout.index().slot_count(), store.len());
    let cached_rows: usize = store.iter().map(|slot| slot.visual_rows).sum();
    assert_eq!(store.layout.index().total_visual(), cached_rows);
    assert!(
        store.iter().any(|slot| slot.visual_rows == 0),
        "夹具必须包含空槽"
    );
    assert!(
        store.iter().any(|slot| slot.visual_rows > 1),
        "夹具必须包含折行槽"
    );

    for scroll_y in 0..=cached_rows + 3 {
        publish_snapshot(&store, scroll_y, false, None);
        let published = image_viewer_host::restore_snapshot().expect("每帧必须发布阅读位置");
        assert_eq!(
            published.anchor,
            capture_restore(&store, scroll_y, false, None).anchor,
            "scroll_y={scroll_y}"
        );
    }
    image_viewer_host::publish_restore_snapshot(None);
}

/// 索引尚未建立（夹具槽位）时退回线性查找：不得因缓存不同源而丢掉阅读位置。
#[test]
#[serial_test::serial]
fn snapshot_falls_back_to_linear_top_when_index_is_missing() {
    let store = crate::kit::message_area::TimelineStore::from_fixture_slots(vec![
        cache(7, 10),
        cache(9, 4),
        cache(11, 0),
    ]);
    assert_eq!(store.layout.index().slot_count(), 0);

    for scroll_y in [0usize, 9, 10, 13, 14, 20] {
        publish_snapshot(&store, scroll_y, false, None);
        let published = image_viewer_host::restore_snapshot().expect("快照必须发布");
        assert_eq!(
            published.anchor,
            capture_restore(&store, scroll_y, false, None).anchor,
            "scroll_y={scroll_y}"
        );
    }
    image_viewer_host::publish_restore_snapshot(None);
}
