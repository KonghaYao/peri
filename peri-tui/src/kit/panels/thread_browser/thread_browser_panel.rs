//! Thread Browser 面板。
//!
//! S6c：thread 列表从 `THREAD_LIST` atom 读取（由 `service_snapshot` 后台任务
//! 周期性经 ACP 查询项目 / 工作区会话）。Enter 切换 thread 操作 S11
//! 解耦后通过 AcpClient 触发。
//!
//! 仿 Login 面板模式：Vec<Line> → Paragraph → ScrollView(Text)。手动键盘
//! 导航 + 选中高亮，不使用 VirtualList。

use super::{history_preview, selection};

use crate::app::panel_types::PanelKind;
use crate::i18n;

use peri_theme::atoms::THEME_ATOM;
use peri_tui_components::panel_mouse::AreaTracker;
use peri_tui_components::panel_mouse::ListLayout;
use ratatui_kit::crossterm::event::Event;
use ratatui_kit::crossterm::event::KeyCode;
use ratatui_kit::crossterm::event::KeyEventKind;
use ratatui_kit::crossterm::event::MouseButton;
use ratatui_kit::crossterm::event::MouseEventKind;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::style::Stylize;
use ratatui_kit::ratatui::text::Line;
use ratatui_kit::ratatui::text::Span;
use ratatui_kit::ratatui::widgets::Paragraph;
use std::time::Duration;

#[component]
pub fn ThreadBrowserPanel(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let theme_def = hooks.use_atom(&THEME_ATOM);
    let cursor = hooks.use_state(|| 0usize);
    let selected_id = hooks.use_state(|| None::<String>);
    let last_viewport = hooks.use_state(|| 0usize);
    // 确认删除模式（仿 Cron 面板）：d/Delete 进入，Enter 确认 / Esc 取消
    let confirm_delete = hooks.use_state(|| None::<String>);
    // 外部滚动状态——面板滚轮仲裁（panel_scroll.rs）驱动，统一 3 行/格
    let sv = hooks.use_state(ScrollViewState::default);
    let preview_sv = hooks.use_state(ScrollViewState::default);
    let preview_id = hooks.use_state(|| None::<String>);
    let language_version = hooks.use_atom(&LANG_VERSION).get();
    let preview_request = preview_id.read().clone();
    let preview = hooks.use_async_state(
        move || async move {
            let Some(id) = preview_request else {
                return Ok::<_, String>(None);
            };
            let client = ACP_CLIENT_HANDLE
                .get()
                .ok_or_else(|| i18n::tr("thread-history-disconnected"))?;
            let payloads = client
                .read_session_history(&id)
                .await
                .map_err(|error| error.to_string())?;
            Ok(Some((id, history_preview::text(&payloads))))
        },
        (preview_id.read().clone(), language_version),
    );
    let machines = hooks.use_async_state(
        || async {
            let client = ACP_CLIENT_HANDLE
                .get()
                .ok_or_else(|| "ACP client is unavailable".to_owned())?;
            let current = client
                .list_machines()
                .await
                .map_err(|error| error.to_string())?
                .into_iter()
                .find(|machine| machine.is_current);
            let Some(current) = current else {
                return Ok::<_, String>(None);
            };
            let workspaces = client
                .list_workspaces(&current.id)
                .await
                .map_err(|error| error.to_string())?;
            Ok(Some((current, workspaces.len())))
        },
        (),
    );

    // S6c: 订阅 THREAD_LIST atom——后台 service_snapshot 2s 派生一次
    let scope_store = hooks.use_atom(&THREAD_BROWSER_SCOPE);
    let list_error = hooks.use_atom(&THREAD_LIST_ERROR).read().clone();
    let has_more = hooks.use_atom(&THREAD_LIST_HAS_MORE).get();
    let scope = scope_store.get();
    let archived_view = hooks.use_atom(&THREAD_BROWSER_ARCHIVED).get();
    let threads_store = hooks.use_atom(&THREAD_LIST);
    let threads: Vec<ThreadSummary> = threads_store.read().clone();
    let _ = threads_store;
    let item_count = threads.len();

    // 面板绘制区域（上一帧）——鼠标点击行号反推
    let area;
    {
        let tracker = hooks.use_hook(AreaTracker::new);
        area = tracker.rect;
    }

    let panel_area = hooks.use_previous_size();

    // Shell borders + header + filter chips + two detail rows + action row are
    // fixed; the remaining rows belong to this single list viewport.
    let viewport_rows = panel_area.height.saturating_sub(7).max(1) as usize;
    let preview_viewport_rows = panel_area.height.saturating_sub(5).max(1) as usize;
    // 选中项是 thread 身份，不是行下标：后台每 2 秒重排一次列表（`updated_at`
    // 变化会把刚聊过的会话提到首行），按下标跟随会把用户已经挪到某行的光标
    // 悄悄换到另一条会话上，Enter 于是加载了不该加载的 thread。
    let selected_index = selection::sync_refreshed_selection(
        &mut sv.write_no_update(),
        selected_id.read().as_deref(),
        &threads,
        *cursor.read(),
        *last_viewport.read(),
        viewport_rows,
    );
    if *cursor.read() != selected_index {
        *cursor.write_no_update() = selected_index;
    }
    // 身份仍在列表里就绝不重写（否则下一次重排又以上一次的行号为准）。
    // 刷新失败会让列表短暂为空，那一帧同样必须保留身份，否则下一帧会拿光标行
    // 当作用户选择——B 刚聊完、`updated_at` 更新时首行就是 B。
    let selected_id_now = adopt_selection(selected_id.read().as_deref(), &threads, selected_index);
    if *selected_id.read() != selected_id_now {
        *selected_id.write_no_update() = selected_id_now;
    }
    if *last_viewport.read() != viewport_rows {
        *last_viewport.write_no_update() = viewport_rows;
    }
    let scroll_start = sv
        .read()
        .offset()
        .y
        .min(item_count.saturating_sub(viewport_rows) as u16) as usize;
    let is_confirming = confirm_delete.read().is_some();
    let event_threads = threads.clone();

    // ── 键盘 + 鼠标处理 ──
    // High：确认删除的 Esc 是面板内取消；根层 Normal 的 Esc（关面板）先注册，
    // 不提升优先级会把取消变成关闭整个面板。仅在确认态消费，其余让根层处理。
    hooks.use_event_handler(EventScope::Current, EventPriority::High, {
        move |event| {
            if crate::kit::focus_router::popup_owns_foreground() {
                return EventResult::Ignored;
            }
            let Event::Key(key) = event else {
                return EventResult::Ignored;
            };
            if key.kind != KeyEventKind::Press || key.code != KeyCode::Esc {
                return EventResult::Ignored;
            }
            if confirm_delete.read().is_some() {
                *confirm_delete.write() = None;
                return EventResult::Consumed;
            }
            EventResult::Ignored
        }
    });

    hooks.use_event_handler_with_options(
        EventScope::Current,
        EventPriority::Normal,
        EventOptions { hit_test: true },
        {
            move |event| {
                // 鼠标：区域内左键点击 = 选中该项并执行 Enter 动作（click as enter）
                // 确认删除模式下不触发 load（防止误删时顺手切会话）
                if let Event::Mouse(mouse) = event {
                    if preview_id.read().is_some() {
                        return if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        };
                    }
                    if !is_confirming
                        && let Some(area) = area
                        && !peri_tui_components::panel_mouse::is_scrollbar_column(&mouse, area)
                        && let Some(idx) = peri_tui_components::panel_mouse::hit_item(
                            &mouse,
                            area,
                            ListLayout {
                                header_rows: 2,
                                item_rows: 1,
                                footer_rows: 1,
                                visible_items: viewport_rows as u16,
                                scroll_start,
                                item_count,
                            },
                        )
                    {
                        if let Some(entry) = event_threads.get(idx) {
                            if let Some(tx) = THREAD_LOAD_TX.get() {
                                let _ = tx.send(entry.id.clone());
                            }
                            crate::kit::panel_registry::close_active_panel();
                        }
                        return EventResult::Consumed;
                    }
                    // 区域内的左键点击（未命中行）也消费，防止穿透到消息区选区
                    return match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => EventResult::Consumed,
                        _ => EventResult::Ignored,
                    };
                }
                let Event::Key(key) = event else {
                    return EventResult::Ignored;
                };
                if key.kind != KeyEventKind::Press {
                    return EventResult::Ignored;
                }
                if preview_id.read().is_some() {
                    match key.code {
                        KeyCode::Char('v') => {
                            *preview_id.write() = None;
                        }
                        KeyCode::Up => preview_sv.write().scroll_up(),
                        KeyCode::Down => preview_sv.write().scroll_down(),
                        KeyCode::PageUp => {
                            for _ in 0..preview_viewport_rows {
                                preview_sv.write().scroll_up();
                            }
                        }
                        KeyCode::PageDown => {
                            for _ in 0..preview_viewport_rows {
                                preview_sv.write().scroll_down();
                            }
                        }
                        _ => {}
                    }
                    return EventResult::Consumed;
                }

                // Confirm-delete mode（标准 session/delete，agentclientprotocol.com）：
                // Enter 确认删除，Esc 取消，其他按键一律退出确认模式
                if confirm_delete.read().is_some() {
                    match key.code {
                        KeyCode::Enter => {
                            if let Some(sid) = confirm_delete.read().clone() {
                                if let Some(client) = ACP_CLIENT_HANDLE.get() {
                                    let client = client.clone();
                                    // 请求带上发起时刻的列表身份，响应回来时据此复验。
                                    let view = ThreadListViewKey::current();
                                    tokio::spawn(async move {
                                        let outcome = client
                                            .delete_session(&sid)
                                            .await
                                            .map_err(|error| error.to_string());
                                        apply_delete_outcome(&view, &sid, outcome);
                                    });
                                } else {
                                    tracing::warn!(
                                        target: "thread-browser",
                                        "ACP_CLIENT_HANDLE not set, delete skipped"
                                    );
                                }
                            }
                            *confirm_delete.write() = None;
                        }
                        _ => {
                            *confirm_delete.write() = None;
                        }
                    }
                    return EventResult::Consumed;
                }

                match key.code {
                    KeyCode::Tab => {
                        THREAD_BROWSER_SCOPE.set(match scope {
                            ThreadBrowserScope::Project => ThreadBrowserScope::Workspace,
                            ThreadBrowserScope::Workspace => ThreadBrowserScope::All,
                            ThreadBrowserScope::All => ThreadBrowserScope::Project,
                        });
                        THREAD_LIST_PAGE_COUNT.set(1);
                        THREAD_LIST_HAS_MORE.set(false);
                        THREAD_LIST.state().write().clear();
                        *cursor.write() = 0;
                        *selected_id.write() = None;
                        *sv.write() = ScrollViewState::default();
                    }
                    KeyCode::Char('r') => {
                        THREAD_BROWSER_ARCHIVED.set(!archived_view);
                        THREAD_LIST_PAGE_COUNT.set(1);
                        THREAD_LIST_HAS_MORE.set(false);
                        THREAD_LIST.state().write().clear();
                        *cursor.write() = 0;
                        *selected_id.write() = None;
                        *sv.write() = ScrollViewState::default();
                    }
                    KeyCode::Char('a') => {
                        // 归档目标必须是当前列表的成员：空刷新帧保留的身份在面板里
                        // 没有对应的行，不能对一条用户看不见的会话发起归档。
                        let target = selection::visible_target(
                            selected_id.read().as_deref(),
                            &event_threads,
                        );
                        if let Some(sid) = target
                            && let Some(client) = ACP_CLIENT_HANDLE.get()
                        {
                            let client = client.clone();
                            // 归档方向与落地判据都取自这次请求捕获的视图身份：目标归档态由
                            // `view.archived` 取反得到（不再用渲染期隐式捕获的 `archived_view`）。
                            let view = ThreadListViewKey::current();
                            tokio::spawn(async move {
                                let outcome = client
                                    .set_session_archived(&sid, !view.archived)
                                    .await
                                    .map_err(|error| error.to_string());
                                apply_archive_outcome(&view, &sid, outcome);
                            });
                        }
                    }
                    KeyCode::Char('n') if has_more => {
                        request_more_threads();
                    }
                    KeyCode::Up => {
                        let selected =
                            peri_tui_components::list_nav::previous_selection(*cursor.read());
                        set_selection(&cursor, &selected_id, selected, &event_threads);
                        crate::kit::panels::shared::scroll::keep_selection_visible(
                            &mut sv.write(),
                            selected,
                            item_count,
                            viewport_rows,
                        );
                    }
                    KeyCode::PageUp => {
                        let selected = cursor.read().saturating_sub(viewport_rows);
                        set_selection(&cursor, &selected_id, selected, &event_threads);
                        crate::kit::panels::shared::scroll::keep_selection_visible(
                            &mut sv.write(),
                            selected,
                            item_count,
                            viewport_rows,
                        );
                    }
                    KeyCode::Home => {
                        set_selection(&cursor, &selected_id, 0, &event_threads);
                        crate::kit::panels::shared::scroll::keep_selection_visible(
                            &mut sv.write(),
                            0,
                            item_count,
                            viewport_rows,
                        );
                    }
                    KeyCode::Down | KeyCode::PageDown | KeyCode::End => {
                        let selected = match key.code {
                            KeyCode::Down => peri_tui_components::list_nav::next_selection(
                                *cursor.read(),
                                item_count,
                            ),
                            KeyCode::PageDown => cursor
                                .read()
                                .saturating_add(viewport_rows)
                                .min(item_count.saturating_sub(1)),
                            _ => item_count.saturating_sub(1),
                        };
                        set_selection(&cursor, &selected_id, selected, &event_threads);
                        crate::kit::panels::shared::scroll::keep_selection_visible(
                            &mut sv.write(),
                            selected,
                            item_count,
                            viewport_rows,
                        );
                        if selected.saturating_add(viewport_rows) >= item_count {
                            request_more_threads();
                        }
                    }
                    KeyCode::Enter => {
                        // 只加载当前列表里真实存在的身份：列表刷新期间的旧身份
                        // 不能变成一次「看不见的目标」的会话切换。
                        if let Some(id) =
                            selection::visible_target(selected_id.read().as_deref(), &event_threads)
                        {
                            if let Some(tx) = THREAD_LOAD_TX.get() {
                                let _ = tx.send(id);
                            }
                            crate::kit::panel_registry::close_active_panel();
                        }
                    }
                    KeyCode::Char('v') => {
                        if let Some(id) = selected_id.read().clone() {
                            *preview_id.write() = Some(id);
                            *preview_sv.write() = ScrollViewState::default();
                        }
                    }
                    // d / Delete：进入确认删除模式（列表中无条目时不进入）
                    KeyCode::Char('d') if item_count > 0 => {
                        *confirm_delete.write() = selected_id.read().clone();
                    }
                    KeyCode::Delete if item_count > 0 => {
                        *confirm_delete.write() = selected_id.read().clone();
                    }
                    _ => {}
                }
                EventResult::Consumed
            }
        },
    );

    // ── 构建行列表（仿 Login 面板）──
    let sel = selected_index;
    let guard = theme_def.read();
    let semantic = &guard.semantic;
    let header_style = Style::new().fg(semantic.text.primary).bold();
    let muted_style = Style::new().fg(semantic.text.muted).italic();
    let item_meta_style = Style::new().fg(semantic.text.muted);
    // 激活 chip 与选中行共用「填充块」样式：底色取 selection 表面，与消息区
    // 「当前项」高亮同源。不用 `component.panel.title` 作填充——dracula 等主题里
    // 它等于 `text.primary`，会渲染成白底白字。
    let selection_fill_style = Style::new()
        .fg(semantic.text.primary)
        .bg(semantic.surface.selection)
        .bold();
    let chip_active_style = selection_fill_style;
    let chip_idle_style = item_meta_style;

    let mut lines: Vec<Line<'_>> = Vec::new();

    // header：标题 + 已加载数量（作用域与归档态改由下一行的 chip 表达）
    let mut header_text = format!(
        "{} · {}",
        i18n::tr("thread-browser-title"),
        i18n::tr_args(
            if has_more {
                "thread-browser-count-more"
            } else {
                "thread-browser-count"
            },
            &[("count".into(), (item_count as i64).into())],
        ),
    );
    if let Some(Some((machine, workspaces))) = machines.data.read().as_ref() {
        header_text = format!(
            "{header_text} · {}",
            i18n::tr_args(
                "thread-browser-machine",
                &[
                    ("name".into(), machine.name.clone().into()),
                    ("id".into(), machine.id.clone().into()),
                    ("count".into(), (*workspaces as i64).into()),
                ],
            )
        );
    }
    lines.push(Line::from(vec![Span::styled(header_text, header_style)]));

    // 过滤器行：筛选（项目 / 工作区 / 全部）+ 状态（活跃 / 已归档）。
    // 键位不变（Tab 切作用域、r 切归档视图），这里只表达当前状态。
    lines.push(Line::from(vec![
        Span::styled(i18n::tr("thread-browser-filter-label"), item_meta_style),
        chip_span(
            i18n::tr("thread-browser-project"),
            scope == ThreadBrowserScope::Project,
            chip_active_style,
            chip_idle_style,
        ),
        chip_span(
            i18n::tr("thread-browser-workspace"),
            scope == ThreadBrowserScope::Workspace,
            chip_active_style,
            chip_idle_style,
        ),
        chip_span(
            i18n::tr("thread-browser-all"),
            scope == ThreadBrowserScope::All,
            chip_active_style,
            chip_idle_style,
        ),
        Span::styled(" ", item_meta_style),
        Span::styled(i18n::tr("thread-browser-status-label"), item_meta_style),
        chip_span(
            i18n::tr("thread-browser-status-active"),
            !archived_view,
            chip_active_style,
            chip_idle_style,
        ),
        chip_span(
            i18n::tr("thread-browser-archived"),
            archived_view,
            chip_active_style,
            chip_idle_style,
        ),
    ]));
    if let Some(error) = &list_error {
        lines.push(Line::styled(
            error.clone(),
            Style::new().fg(semantic.status.warning),
        ));
    } else if threads.is_empty() {
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("thread-browser-empty"),
            item_meta_style,
        )]));
    } else {
        // 相对时间列：列宽取本帧列表里最宽的时间文本（下限 6），语言与时间跨度
        // 变化时列宽稳定，滚动不抖动。
        let time_labels: Vec<String> = threads
            .iter()
            .map(super::relative_time::relative_time_label)
            .collect();
        let time_col_width = time_column_width(&time_labels);
        {
            let iteration_items = threads.iter().enumerate();
            for (i, entry) in iteration_items {
                let is_selected = i == sel;
                let cursor_mark = if is_selected { ">" } else { " " };
                // 选中行的时间列、补白与右侧元信息共用同一底色，形成贯通全宽的选中条。
                let row_style = if is_selected {
                    selection_fill_style
                } else {
                    Style::new().fg(semantic.text.primary)
                };
                let row_meta_style = if is_selected {
                    selection_fill_style
                } else {
                    item_meta_style
                };

                let title = entry
                    .title
                    .clone()
                    .unwrap_or_else(|| i18n::tr("thread-browser-untitled"));
                let width = panel_area.width.saturating_sub(2) as usize;
                let prefix = format!(
                    "{cursor_mark} {}  ",
                    pad_display_width(&time_labels[i], time_col_width)
                );
                let metadata = if width < 70 {
                    String::new()
                } else {
                    i18n::tr_args(
                        "thread-browser-messages",
                        &[("count".into(), (entry.message_count as i64).into())],
                    )
                };
                let metadata_width = metadata.width();
                let available = width.saturating_sub(prefix.width() + metadata_width + 1);
                let title = truncate_text(&title, available);
                use unicode_width::UnicodeWidthStr;
                let title_width = title.width();
                let prefix_width = prefix.width();
                lines.push(Line::from(vec![
                    Span::styled(prefix, row_meta_style),
                    Span::styled(title, row_style),
                    Span::styled(
                        " ".repeat(
                            width.saturating_sub(prefix_width + title_width + metadata_width),
                        ),
                        row_style,
                    ),
                    Span::styled(metadata, row_meta_style),
                ]));

                // 消息数留在行尾；相对时间在行首；路径与 ID 只出现在下方固定详情区。
            }
        }
    }

    // footer：确认删除模式显示确认提示，正常模式显示导航提示
    if is_confirming {
        lines.push(Line::from(vec![Span::styled(
            i18n::tr("panel-threads-confirm-hint"),
            Style::new().fg(theme_def.read().semantic.status.warning),
        )]));
    } else {
        use unicode_width::UnicodeWidthStr;
        let actions = i18n::tr("thread-browser-actions");
        let actions = if actions.width() > panel_area.width.saturating_sub(2) as usize {
            i18n::tr("thread-browser-actions-compact")
        } else {
            actions
        };
        lines.push(Line::from(vec![Span::styled(actions, muted_style)]));
    }

    if let Some(id) = preview_id.read().as_ref() {
        lines = vec![Line::from("")];
        if *preview.loading.read() {
            lines.push(Line::from(i18n::tr("thread-history-loading")));
        } else if let Some(error) = preview.error.read().as_ref() {
            lines.push(Line::from(error.clone()));
        } else if let Some(Some((loaded_id, text))) = preview.data.read().as_ref()
            && loaded_id == id
        {
            lines.extend(text.lines().map(|line| Line::from(line.to_owned())));
        }
    }
    let content = Paragraph::new(ratatui::text::Text::from(lines.clone()));
    let content = if preview_id.read().is_some() {
        content.wrap(ratatui::widgets::Wrap { trim: false })
    } else {
        content
    };
    let content_height = content
        .line_count(panel_area.width.max(1))
        .clamp(1, u16::MAX as usize) as u16;

    // Preview keeps the full transcript as one scrollable document.
    let body_area = ratatui_kit::ratatui::layout::Rect::new(
        panel_area.x,
        panel_area.y.saturating_add(3),
        panel_area.width,
        viewport_rows as u16,
    );
    let preview_area = ratatui_kit::ratatui::layout::Rect::new(
        panel_area.x,
        panel_area.y.saturating_add(3),
        panel_area.width,
        preview_viewport_rows as u16,
    );
    if preview_id.read().is_none() {
        crate::kit::panel_scroll::register_panel_scroll(PanelKind::ThreadBrowser, body_area, sv);
        let footer = lines.pop().unwrap_or_else(|| Line::from(""));
        let header = lines.first().cloned().unwrap_or_else(|| Line::from(""));
        let chips = lines.get(1).cloned().unwrap_or_else(|| Line::from(""));
        let list_lines = lines.into_iter().skip(2).collect::<Vec<_>>();
        let selected = threads.get(sel);
        let details = selected
            .map(|entry| {
                let title = entry
                    .title
                    .clone()
                    .unwrap_or_else(|| i18n::tr("thread-browser-untitled"));
                let id: String = entry.id.chars().take(8).collect();
                use unicode_width::UnicodeWidthStr;
                let detail_width = panel_area.width as usize;
                let title_empty =
                    i18n::tr_args("thread-browser-selected", &[("title".into(), "".into())]);
                let title = truncate_text(&title, detail_width.saturating_sub(title_empty.width()));
                let path_empty = i18n::tr_args(
                    "thread-browser-selected-path",
                    &[("path".into(), "".into()), ("id".into(), "".into())],
                );
                let id_display = format!("{id}…");
                let path = path_tail(
                    &entry.cwd,
                    detail_width.saturating_sub(path_empty.width() + id_display.width()),
                );
                vec![
                    Line::from(i18n::tr_args(
                        "thread-browser-selected",
                        &[("title".into(), title.into())],
                    )),
                    Line::from(i18n::tr_args(
                        "thread-browser-selected-path",
                        &[
                            ("path".into(), path.into()),
                            ("id".into(), id_display.into()),
                        ],
                    )),
                ]
            })
            .unwrap_or_else(|| vec![Line::from(""), Line::from("")]);
        let indexed_list_lines = list_lines.iter().enumerate();
        return panel_shell!(PanelKind::ThreadBrowser, {
            View(height: Constraint::Length(1), width: Constraint::Fill(1)) { Text(text: header) }
            View(height: Constraint::Length(1), width: Constraint::Fill(1)) { Text(text: chips) }
            ScrollView(scrollbars: crate::kit::panel_registry::clean_scrollbars(), state: Some(sv), width: Constraint::Fill(1), height: Constraint::Fill(1)) {
                for (index, line) in indexed_list_lines {
                    View(key: index, height: Constraint::Length(1), width: Constraint::Fill(1)) { Text(text: line.clone()) }
                }
            }
            View(height: Constraint::Length(2), width: Constraint::Fill(1)) {
                Text(text: details[0].clone())
                Text(text: details[1].clone())
            }
            View(height: Constraint::Length(1), width: Constraint::Fill(1)) { Text(text: footer) }
        });
    }

    crate::kit::panel_scroll::register_panel_scroll(
        PanelKind::ThreadBrowser,
        preview_area,
        preview_sv,
    );
    panel_shell!(PanelKind::ThreadBrowser, {
        View(height: Constraint::Length(2), width: Constraint::Fill(1)) {
            Text(text: Line::styled(i18n::tr("thread-history-preview-hint"), header_style))
            Text(text: Line::from(preview_id.read().clone().unwrap_or_default()))
        }
        ScrollView(
            scrollbars: crate::kit::panel_registry::clean_scrollbars(),
            state: Some(preview_sv),
            width: Constraint::Fill(1),
            height: Constraint::Fill(1),
        ) {
            View(height: Constraint::Length(content_height), width: Constraint::Fill(1)) {
                Text(text: content)
            }
        }
        View(height: Constraint::Length(1), width: Constraint::Fill(1)) {
            Text(text: Line::styled(i18n::tr("thread-browser-preview-actions"), muted_style))
        }
    })
}

// ── 会话动作回写的视图身份 ──────────────────────────────────────────────
//
// 归档与删除都是「先发请求、响应稍后返回」：面板状态只能由发起这次请求的那个列表来
// 回写。请求期间会话可能已切换、bridge 可能已重建、scope / 归档视图可能已切走，
// 这些都会换掉列表的归属——不认身份就会把陈旧结果写进新列表。

/// 一次线程列表查询的身份：活动会话、前端重置代次与两个过滤条件。
///
/// 发起请求时捕获，响应返回后逐项复验；不一致即整条丢弃——此刻的列表属于另一个
/// 查询，后续刷新会反映真实状态。
#[derive(PartialEq, Eq, Debug)]
pub(super) struct ThreadListViewKey {
    /// 发起请求时的活动会话（`ACTIVE_SESSION_ID`）。
    pub(super) session_id: String,
    /// 前端重置代次（`BRIDGE_RESET_COUNTER`）——同一会话号下 bridge 重建也换掉列表。
    pub(super) bridge_reset: u64,
    /// 列表过滤条件：项目 / 工作区 / 全部。
    pub(super) scope: ThreadBrowserScope,
    /// 列表过滤条件：当前是否归档视图。
    pub(super) archived: bool,
}

impl ThreadListViewKey {
    /// 现取当前身份——捕获与复验共用这一处，保证两侧判据同源。
    pub(super) fn current() -> Self {
        Self {
            session_id: ACTIVE_SESSION_ID.state().read().clone(),
            bridge_reset: BRIDGE_RESET_COUNTER.get(),
            scope: THREAD_BROWSER_SCOPE.get(),
            archived: THREAD_BROWSER_ARCHIVED.get(),
        }
    }

    /// 回写时刻的身份是否仍是请求发出时的这一个。
    pub(super) fn still_current(&self) -> bool {
        *self == Self::current()
    }
}

/// 归档 / 取消归档响应的落地。
///
/// `target_session_id` 是被操作的会话（列表里的条目），与视图身份里的活动会话不同。
/// 身份不符即整条丢弃（不写 `THREAD_LIST`、不写 `THREAD_LIST_ERROR`）：这次响应描述的
/// 是另一个查询的列表。丢弃只留日志。
pub(super) fn apply_archive_outcome(
    view: &ThreadListViewKey,
    target_session_id: &str,
    outcome: Result<(), String>,
) {
    if !view.still_current() {
        tracing::warn!(
            target_session_id = %target_session_id,
            "thread browser: archive response discarded, list view belongs to another query"
        );
        return;
    }
    match outcome {
        Ok(()) => {
            // 归档与取消归档都让该条离开当前视图（另一侧视图由后续刷新带回）。
            THREAD_LIST
                .state()
                .write()
                .retain(|thread| thread.id != target_session_id);
            THREAD_LIST_ERROR.set(None);
        }
        Err(error) => {
            THREAD_LIST_ERROR.set(Some(format!(
                "{}: {error}",
                i18n::tr("thread-browser-archive-error")
            )));
            tracing::warn!(
                target_session_id = %target_session_id,
                %error,
                "thread browser: archive action failed"
            );
        }
    }
}

/// 删除响应的落地：失败必须让用户看见；成功不改列表——条目由后续刷新收敛
/// （现状语义，不做乐观删除）。身份不符同样整条丢弃：目标已属于另一个列表，
/// 提示没有对照物。删除目标的固定来自确认时的 `confirm_delete`（见事件分支）。
pub(super) fn apply_delete_outcome(
    view: &ThreadListViewKey,
    target_session_id: &str,
    outcome: Result<(), String>,
) {
    if !view.still_current() {
        tracing::warn!(
            target_session_id = %target_session_id,
            "thread browser: delete response discarded, list view belongs to another query"
        );
        return;
    }
    match outcome {
        Ok(()) => tracing::info!(
            target_session_id = %target_session_id,
            "thread browser: session deleted"
        ),
        Err(error) => {
            notify_delete_failed(&error);
            tracing::warn!(
                target_session_id = %target_session_id,
                %error,
                "thread browser: session delete failed"
            );
        }
    }
}

/// 删除失败的可见提示（与归档失败同型：本地化前缀 + 服务端错误）。
pub(super) fn notify_delete_failed(error: &str) {
    *NOTIFICATION.state().write() = Some(Notification {
        message: format!("{}: {error}", i18n::tr("thread-browser-delete-error")),
        until: peri_time::monotonic_now() + Duration::from_secs(2),
    });
}

pub(super) fn request_more_threads() {
    let loaded = THREAD_LIST.state().read().len();
    if !THREAD_LIST_HAS_MORE.get() || loaded == 0 {
        return;
    }
    // Coalesce repeated keys while the same next page is still being fetched.
    let loaded_pages = u32::try_from(loaded)
        .unwrap_or(u32::MAX)
        .div_ceil(THREAD_LIST_PAGE_SIZE);
    let requested = loaded_pages.saturating_add(1);
    if requested > THREAD_LIST_PAGE_COUNT.get() {
        THREAD_LIST_PAGE_COUNT.set(requested);
    }
}

pub(super) fn set_selection(
    cursor: &State<usize>,
    selected_id: &State<Option<String>>,
    index: usize,
    threads: &[ThreadSummary],
) {
    let index = index.min(threads.len().saturating_sub(1));
    *cursor.write() = index;
    *selected_id.write() = threads.get(index).map(|thread| thread.id.clone());
}

/// 由选中身份求行下标；身份不在当前列表里才退回光标行。
///
/// 列表由后台快照周期性重排（`updated_at` 变化会把刚聊过的会话提到前面），
/// 因此「行号」不是用户意图的载体：身份还在就必须跟着身份走，否则重排一次
/// 就会把 Enter 的目标换成另一条会话。
pub(super) fn resolve_selection(
    selected_id: Option<&str>,
    threads: &[ThreadSummary],
    cursor: usize,
) -> usize {
    let by_identity = selected_id.and_then(|id| threads.iter().position(|thread| thread.id == id));
    by_identity.unwrap_or_else(|| cursor.min(threads.len().saturating_sub(1)))
}

/// 身份回填：只有「列表非空且身份确实不在其中」才改用光标行。
///
/// 空列表（首次加载、刷新失败）不得清掉身份——那一刻光标行没有任何会话可指，
/// 清掉后下一帧的「首行」就冒充了用户选择。
pub(super) fn adopt_selection(
    selected_id: Option<&str>,
    threads: &[ThreadSummary],
    index: usize,
) -> Option<String> {
    if threads.is_empty() {
        return selected_id.map(str::to_owned);
    }
    if selected_id.is_some_and(|id| threads.iter().any(|thread| thread.id == id)) {
        return selected_id.map(str::to_owned);
    }
    threads.get(index).map(|thread| thread.id.clone())
}

pub(super) fn path_tail(path: &str, width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if path.width() <= width {
        return path.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut used = 1;
    let suffix: Vec<char> = path
        .chars()
        .rev()
        .take_while(|ch| {
            used += ch.width().unwrap_or(0);
            used <= width
        })
        .collect();
    format!("…{}", suffix.into_iter().rev().collect::<String>())
}

/// 按显示宽度截断（省略号计入预算）；0 列返回空串，1 列只留省略号。
pub(super) fn truncate_text(text: &str, width: usize) -> String {
    crate::truncate::truncate_to_width(text, width)
}

// ── 过滤器 chip 与相对时间列 ─────────────────────────────────────────────

/// 过滤器 chip：两侧各留一个空格，使选中态底色成为一个可见的块。
pub(super) fn chip_span(
    label: String,
    active: bool,
    active_style: Style,
    idle_style: Style,
) -> Span<'static> {
    Span::styled(
        format!(" {label} "),
        if active { active_style } else { idle_style },
    )
}

/// 相对时间列宽——本帧列表中时间文本的最大显示宽度，下限 6。
///
/// 定宽是为了让标题列对齐：逐行自适应宽度会让标题在每行错位。这里只设下限、不设上限——
/// 上限一旦小于某行标签的实际宽度，该行 `pad_display_width` 无从补白，标题就会比同帧
/// 其它行右移（英文 `1000 days ago` 已是 13 列）。
pub(super) fn time_column_width(labels: &[String]) -> usize {
    use unicode_width::UnicodeWidthStr;
    labels
        .iter()
        .map(|label| label.width())
        .max()
        .unwrap_or(0)
        .max(6)
}

/// 按终端显示宽度右侧补空格——`{:<width$}` 按字符数补白，中文时间文本会错位。
///
/// 不截断超宽文本；调用方以 [`time_column_width`] 保证 `width` 不小于本帧任何标签。
pub(super) fn pad_display_width(text: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    let used = text.width();
    if used >= width {
        return text.to_owned();
    }
    format!("{text}{}", " ".repeat(width - used))
}

use crate::kit::atoms::ACP_CLIENT_HANDLE;

use crate::kit::atoms::ACTIVE_SESSION_ID;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

use crate::kit::atoms::LANG_VERSION;

use crate::kit::atoms::NOTIFICATION;

use crate::kit::atoms::Notification;

use crate::kit::atoms::THREAD_BROWSER_ARCHIVED;

use crate::kit::atoms::THREAD_BROWSER_SCOPE;

use crate::kit::atoms::THREAD_LIST;

use crate::kit::atoms::THREAD_LIST_ERROR;

use crate::kit::atoms::THREAD_LIST_HAS_MORE;

use crate::kit::atoms::THREAD_LIST_PAGE_COUNT;

use crate::kit::atoms::THREAD_LIST_PAGE_SIZE;

use crate::kit::atoms::THREAD_LOAD_TX;

use crate::kit::atoms::ThreadBrowserScope;

use crate::kit::atoms::ThreadSummary;
