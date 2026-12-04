//! Rich actions use the exact child view, viewport and identity of the completed frame.
use super::tests::group;
use super::{Arc, DetailRenderCache, GridSpec, Line, Rect, ThemeDefinition, TuiSubAgentGroup};
use crate::kit::atoms::{ACTIVE_PANEL, BRIDGE_RESET_COUNTER, INPUT_RESTORE_TEXT};
use crate::kit::mermaid::MERMAID_DETAIL;

// ── 面板副产物命中：GenUI 按钮 / Mermaid「查看图」 ────────────────────────

const ARTIFACT_TEXT: &str = r#"intro

```gen-ui
$count = 1
root = Stack([Text("count=" + $count), Button("add", @Set($count, $count + 1))])
```

```mermaid
graph TD
A-->B
```"#;

/// 动作测试的全局状态隔离：会话 epoch、输入恢复文本、面板栈与图详情。
struct ArtifactGuard {
    restore: Option<String>,
    epoch: u64,
    active_panel: Option<crate::app::panel_types::PanelKind>,
    mermaid: Option<crate::kit::mermaid::MermaidDetail>,
}

impl ArtifactGuard {
    fn new() -> Self {
        crate::kit::atoms::init_atoms();
        let guard = Self {
            restore: INPUT_RESTORE_TEXT
                .get_or_init(Default::default)
                .lock()
                .take(),
            epoch: BRIDGE_RESET_COUNTER.get(),
            active_panel: *ACTIVE_PANEL.state().read(),
            mermaid: MERMAID_DETAIL.state().read().clone(),
        };
        crate::kit::panel_registry::close_panel(crate::app::panel_types::PanelKind::MermaidDiagram);
        *MERMAID_DETAIL.state().write() = None;
        BRIDGE_RESET_COUNTER.set(guard.epoch.wrapping_add(1));
        guard
    }
}

impl Drop for ArtifactGuard {
    fn drop(&mut self) {
        crate::kit::panel_registry::close_panel(crate::app::panel_types::PanelKind::MermaidDiagram);
        *MERMAID_DETAIL.state().write() = self.mermaid.take();
        ACTIVE_PANEL.set(self.active_panel);
        *INPUT_RESTORE_TEXT.get_or_init(Default::default).lock() = self.restore.take();
        BRIDGE_RESET_COUNTER.set(self.epoch);
    }
}

fn artifact_cache(
    transcript: &TuiSubAgentGroup,
    grid: &GridSpec,
) -> (DetailRenderCache, Vec<Line<'static>>, Arc<ThemeDefinition>) {
    let theme = Arc::new(peri_theme::builtin::dark_theme());
    let header = vec![Line::from("header")];
    let mut cache = DetailRenderCache::default();
    cache.prepare(transcript, grid, theme.clone(), 0, header.clone());
    (cache, header, theme)
}

fn mouse_event(
    kind: ratatui_kit::crossterm::event::MouseEventKind,
    column: u16,
    row: u16,
) -> ratatui_kit::crossterm::event::Event {
    use ratatui_kit::crossterm::event::{Event, KeyModifiers, MouseEvent};
    Event::Mouse(MouseEvent {
        kind,
        row,
        column,
        modifiers: KeyModifiers::NONE,
    })
}

fn painted(cache: &mut DetailRenderCache, area: Rect, top: usize) -> super::DetailInteractions {
    let _ = cache.visible_lines(top..top.saturating_add(area.height as usize));
    let mut rich = super::DetailInteractions::default();
    rich.draw(
        cache,
        &mut ratatui_kit::ratatui::buffer::Buffer::empty(area),
        area,
        top,
    );
    rich
}

fn click(
    cache: &DetailRenderCache,
    rich: &mut super::DetailInteractions,
    area: Rect,
    top: usize,
    x: u16,
    y: u16,
) -> crate::kit::message_area::surface_interaction::InputOutcome {
    use ratatui_kit::crossterm::event::{MouseButton, MouseEventKind};
    rich.input(
        &mouse_event(MouseEventKind::Down(MouseButton::Left), x, y),
        cache.body_frame(area, top).unwrap(),
        (area, top),
    )
}

#[test]
#[serial_test::serial]
fn panel_artifact_clicks_share_source_coordinates_and_dispatch() {
    let _guard = ArtifactGuard::new();
    let transcript = group("artifact-run", ARTIFACT_TEXT);
    let grid = GridSpec::grid_for(80);
    let (mut cache, header, theme) = artifact_cache(&transcript, &grid);
    let area = Rect::new(4, 7, grid.line_width(), 40);
    let mut rich = painted(&mut cache, area, 0);
    let button = cache.timeline[0].entry.genui_buttons()[0].clone();
    let (x, y) = (
        area.x + button.x_start,
        area.y
            + cache.header.len() as u16
            + cache.timeline[0].wrap_map[button.line_start].visual_start as u16,
    );
    let block = button.block.unwrap();
    let before = crate::kit::genui::view_state::block_revision(block);
    assert!(matches!(
        click(&cache, &mut rich, area, 0, x, y).dispatch(),
        super::DetailEvent::Consumed
    ));
    assert!(crate::kit::genui::view_state::block_revision(block) > before);
    cache.prepare(&transcript, &grid, theme, 0, header);
    let mut rich = painted(&mut cache, area, 1);
    let span = &cache.timeline[0].entry.mermaid_fences()[0];
    let y = area.y + cache.timeline[0].wrap_map[span.logical.end - 1].visual_start as u16;
    assert!(matches!(
        click(&cache, &mut rich, area, 1, area.right() - 1, y).dispatch(),
        super::DetailEvent::Consumed
    ));
    let detail = MERMAID_DETAIL
        .state()
        .read()
        .clone()
        .expect("diagram opened from panel");
    assert!(detail.source.contains("A-->B"));
    assert_eq!((detail.slot, detail.vm_hash), (None, None));
}

#[test]
#[serial_test::serial]
fn selecting_and_closing_a_child_diagram_preserves_the_main_diagram_selection() {
    use crate::kit::mermaid;
    use ratatui_kit::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    let _guard = ArtifactGuard::new();
    let transcript = group("focus-child", ARTIFACT_TEXT);
    let grid = GridSpec::grid_for(80);
    let (mut cache, _, _) = artifact_cache(&transcript, &grid);
    let area = Rect::new(0, 0, grid.line_width(), 40);
    let mut rich = painted(&mut cache, area, 0);
    let frame = cache.body_frame(area, 0).unwrap();
    let child = frame.slots[0].entry.mermaid_fences()[0].key.clone();
    let mut main = child.clone();
    main.message.session_id = "main-session".into();
    mermaid::select_action(Some(main.clone()));
    let revision =
        || mermaid::message_revision_for_vm(&main.message.session_id, &frame.snapshot.items[0]);
    let before = revision();

    let tab = Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert!(matches!(
        rich.input(&tab, frame, (area, 0)).dispatch(),
        super::DetailEvent::Consumed
    ));
    assert!(mermaid::action_selected(&child));
    assert!(mermaid::action_selected(&main));
    assert_eq!(
        revision(),
        before,
        "child focus should not rebuild a main message"
    );

    drop(rich);
    assert!(!mermaid::action_selected(&child));
    assert!(mermaid::action_selected(&main));
    mermaid::select_action(None);
}

#[test]
#[serial_test::serial]
fn panel_markup_button_and_drag_return_child_semantic_text() {
    use crate::kit::message_area::surface_interaction::InputOutcome;
    use ratatui_kit::crossterm::event::{MouseButton, MouseEventKind};
    let _guard = ArtifactGuard::new();
    let body = "child **markdown** body\n\n".repeat(20);
    let transcript = group("copy-child", &body);
    let grid = GridSpec::grid_for(80);
    let (mut cache, _, _) = artifact_cache(&transcript, &grid);
    let area = Rect::new(3, 4, grid.line_width(), 50);
    let mut rich = painted(&mut cache, area, 0);
    let copy = cache.timeline[0]
        .entry
        .copy_button()
        .expect("both surfaces expose markdown copy");
    let y = area.y + 1 + cache.timeline[0].wrap_map[copy.logical_idx].visual_start as u16;
    match click(&cache, &mut rich, area, 0, area.x + copy.x_start, y) {
        InputOutcome::Copy(text) => assert_eq!(text, body),
        _ => panic!("markdown copy selected wrong target"),
    }
    let (logical, line) = cache.timeline[0]
        .entry
        .lines()
        .iter()
        .enumerate()
        .find(|(_, line)| line.to_string().contains("child"))
        .unwrap();
    let string = line.to_string();
    let x = area.x
        + unicode_width::UnicodeWidthStr::width(&string[..string.find("child").unwrap()]) as u16;
    let y = area.y + 1 + cache.timeline[0].wrap_map[logical].visual_start as u16;
    let _ = click(&cache, &mut rich, area, 0, x, y);
    let frame = cache.body_frame(area, 0).unwrap();
    let _ = rich.input(
        &mouse_event(MouseEventKind::Drag(MouseButton::Left), x + 5, y),
        frame,
        (area, 0),
    );
    match rich.input(
        &mouse_event(MouseEventKind::Up(MouseButton::Left), x + 5, y),
        frame,
        (area, 0),
    ) {
        InputOutcome::Copy(text) => assert_eq!(text, "child"),
        _ => panic!("drag did not extract the child slot"),
    }
}

#[test]
#[serial_test::serial]
fn panel_artifact_click_is_rejected_after_cache_rebuild() {
    let _guard = ArtifactGuard::new();
    let transcript = group("artifact-stale", ARTIFACT_TEXT);
    let grid = GridSpec::grid_for(80);
    let (mut cache, header, theme) = artifact_cache(&transcript, &grid);
    let area = Rect::new(0, 0, grid.line_width(), 40);
    let mut rich = painted(&mut cache, area, 0);
    let button = cache.timeline[0].entry.genui_buttons()[0].clone();
    let row = area.y
        + cache.header.len() as u16
        + cache.timeline[0].wrap_map[button.line_start].visual_start as u16;
    let block = button.block.unwrap();
    let before = crate::kit::genui::view_state::block_revision(block);
    let mut rebuilt = group("artifact-stale", "intro only");
    rebuilt.instance_id = transcript.instance_id.clone();
    cache.prepare(&rebuilt, &grid, theme, 0, header);
    assert!(matches!(
        click(&cache, &mut rich, area, 0, area.x + button.x_start, row).dispatch(),
        super::DetailEvent::Consumed
    ));
    assert_eq!(crate::kit::genui::view_state::block_revision(block), before);
}

#[test]
#[serial_test::serial]
fn detail_image_pixels_and_click_share_the_clipped_body_frame() {
    use crate::kit::image_viewer::ViewerSourceId;
    use crate::kit::message_area::surface_interaction::InputOutcome;
    use ratatui_kit::crossterm::event::{MouseButton, MouseEventKind};
    use ratatui_kit::ratatui::buffer::Buffer;
    let _guard = ArtifactGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("panel.png");
    image::RgbaImage::from_pixel(64, 64, image::Rgba([220, 30, 30, 255]))
        .save(&file)
        .unwrap();
    let source = file.to_str().unwrap().replace('\\', "/");
    let text = format!(
        "![child image]({source})\n\n{}",
        "ordinary text ".repeat(32)
    );
    let grid = GridSpec::grid_for(80);
    let area = Rect::new(4, 7, grid.line_width(), 22);
    assert!(crate::kit::image_view::request_until_ready(
        crate::kit::image_view::ImageSource::File(&source),
        crate::kit::inline_image::single_budget(grid.content_width() as u16, area.height),
        std::time::Duration::from_secs(5)
    ));
    let transcript = group("pixels", &text);
    let mut cache = DetailRenderCache::default();
    cache.set_viewport(0, usize::from(area.height));
    cache.prepare(
        &transcript,
        &grid,
        Arc::new(peri_theme::builtin::dark_theme()),
        0,
        vec![Line::from("header")],
    );
    let _ = cache.visible_lines(0..usize::from(area.height));
    let mut rich = super::DetailInteractions::default();
    let mut buf = Buffer::empty(area);
    rich.draw(&cache, &mut buf, area, 0);
    let pos = (area.y..area.bottom())
        .find_map(|y| {
            (area.x..area.right())
                .find(|&x| buf[(x, y)].symbol().contains('\u{1b}'))
                .map(|x| (x, y))
        })
        .expect("encoded pixels in the child body");
    assert!(pos.1 > area.y, "image must not cover the identity header");
    let frame = cache.body_frame(area, 0).unwrap();
    let _ = click(&cache, &mut rich, area, 0, pos.0, pos.1);
    let release = mouse_event(MouseEventKind::Up(MouseButton::Left), pos.0, pos.1);
    match rich.input(&release, frame, (area, 0)) {
        InputOutcome::Image(ViewerSourceId::File(path)) => assert_eq!(path, source),
        _ => panic!("the painted image did not activate its own viewer"),
    }
    let _ = click(&cache, &mut rich, area, 0, pos.0, pos.1);
    let _ = rich.input(
        &mouse_event(MouseEventKind::Drag(MouseButton::Left), pos.0 + 3, pos.1),
        frame,
        (area, 0),
    );
    assert!(
        !matches!(
            rich.input(&release, frame, (area, 0)),
            InputOutcome::Image(_)
        ),
        "drag cancels the viewer press"
    );
}

#[test]
#[serial_test::serial]
fn panel_release_rejects_replaced_group_and_member_at_same_row() {
    use crate::kit::tui_render_unit::{TuiRenderUnit, TuiSystemReminder};
    use ratatui_kit::crossterm::event::{MouseButton, MouseEventKind};

    let _guard = ArtifactGuard::new();
    let reminder = || TuiRenderUnit::TuiSystemReminder(TuiSystemReminder::legacy("same".into()));
    let mut transcript = group("click-run", "");
    transcript.view_models = im::vector![reminder(), reminder()];
    let grid = GridSpec::grid_for(80);
    let (mut cache, header, theme) = artifact_cache(&transcript, &grid);
    let area = Rect::new(4, 7, grid.line_width(), 20);
    let group_row = cache.focus_next(false).unwrap();
    let mut rich = painted(&mut cache, area, 0);
    let release = |cache: &DetailRenderCache, rich: &mut super::DetailInteractions, y| {
        rich.input(
            &mouse_event(MouseEventKind::Up(MouseButton::Left), area.x, y),
            cache.body_frame(area, 0).unwrap(),
            (area, 0),
        )
        .dispatch()
    };
    for (member, row) in [(0, group_row), (1, group_row + 2)] {
        if member == 1 {
            assert!(cache.click_fold_header(group_row));
            cache.prepare(&transcript, &grid, theme.clone(), 0, header.clone());
            rich = painted(&mut cache, area, 0);
        }
        let y = area.y + row as u16;
        click(&cache, &mut rich, area, 0, area.x, y);
        transcript.view_models.set(member, reminder());
        cache.prepare(&transcript, &grid, theme.clone(), 0, header.clone());
        let _ = cache.visible_lines(0..20);
        rich.draw(
            &cache,
            &mut ratatui_kit::ratatui::buffer::Buffer::empty(area),
            area,
            0,
        );
        assert!(matches!(
            release(&cache, &mut rich, y),
            super::DetailEvent::Consumed
        ));
        click(&cache, &mut rich, area, 0, area.x, y);
        assert!(
            matches!(release(&cache, &mut rich, y), super::DetailEvent::Click(hit) if hit == row)
        );
    }
}

#[test]
#[serial_test::serial]
fn local_expansion_preserves_the_title_and_streaming_still_follows_at_bottom() {
    use crate::kit::tui_render_unit::{TuiRenderUnit, TuiSystemReminder};

    let _guard = ArtifactGuard::new();
    let mut transcript = group("fold-run", "intro");
    transcript.is_running = true;
    transcript
        .view_models
        .push_back(TuiRenderUnit::TuiSystemReminder(TuiSystemReminder::legacy(
            "detail line\n".repeat(90),
        )));
    let grid = GridSpec::grid_for(80);
    let (mut cache, header, theme) = artifact_cache(&transcript, &grid);
    let viewport = 12;
    let prepare = |cache: &mut DetailRenderCache, transcript: &TuiSubAgentGroup| {
        cache.prepare(transcript, &grid, theme.clone(), 0, header.clone());
    };
    let group_row = cache.focus_next(false).unwrap();
    assert!(cache.click_fold_header(group_row));
    prepare(&mut cache, &transcript);
    let before = cache.height();
    assert!(before <= viewport);
    assert_eq!(cache.settle_viewport(0, 0, 0, viewport, true), 0);
    assert!(cache.click_fold_header(group_row + 1));
    prepare(&mut cache, &transcript);
    let expanded = cache.height();
    assert!(expanded > viewport);
    assert_eq!(
        cache.settle_viewport(0, before, viewport, viewport, false),
        0
    );
    prepare(&mut cache, &transcript);
    assert_eq!(
        cache.settle_viewport(0, expanded, viewport, viewport, false),
        0
    );

    transcript
        .view_models
        .push_back(transcript.view_models[0].clone());
    prepare(&mut cache, &transcript);
    assert_eq!(
        cache.settle_viewport(0, expanded, viewport, viewport, false),
        0
    );
    let height = cache.height();
    assert_eq!(
        cache.settle_viewport(0, height, viewport, viewport, false),
        0
    );
    let bottom = height - viewport;
    assert_eq!(
        cache.settle_viewport(usize::MAX, height, viewport, viewport, false),
        bottom
    );
    transcript
        .view_models
        .push_back(transcript.view_models[0].clone());
    prepare(&mut cache, &transcript);
    assert_eq!(
        cache.settle_viewport(bottom, height, viewport, viewport, false),
        cache.height() - viewport
    );
}
