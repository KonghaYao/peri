//! `/tasks` 的 Cron 段回归：时间格式、三态与 0 项的区分、过期只读标记。

use serial_test::serial;

use super::*;

/// Cron 行：日期 + 时区（与底部任务区同源）；暂停项不展示残留 next。
#[test]
#[serial]
fn cron_rows_show_date_timezone_and_paused_has_no_next() {
    let _sources = TasksSourcesGuard::empty();
    let next = chrono::DateTime::parse_from_rfc3339("2026-12-10T01:45:00Z")
        .expect("tasks fixture timestamp is valid RFC3339")
        .with_timezone(&chrono::Utc);
    let mut enabled = cron_job("cron-on");
    enabled.enabled = true;
    enabled.next_fire = Some(next);
    let mut paused = cron_job("cron-off");
    paused.enabled = false;
    paused.next_fire = Some(next);
    let _cron = CronJobsGuard::install(vec![enabled, paused]);

    let text = buffer_text(&mount_panel_frames(2, |_, _| {}));
    let stamp = crate::kit::cron_format::format_plan_time(next);
    assert!(
        text.contains(&stamp),
        "下次时间必须带日期与时区（{stamp}）：{text}"
    );
    assert_eq!(
        text.matches(&stamp).count(),
        1,
        "暂停项残留的 next_fire 不得展示：{text}"
    );
    assert!(
        text.contains(&crate::i18n::tr("common-na")),
        "暂停项应显示无下次时间：{text}"
    );
}

/// 只有成功的空快照显示 0 项；加载与读取失败分别呈现，且不写成 0。
#[test]
#[serial]
fn cron_loading_and_failure_are_not_rendered_as_zero_items() {
    let _sources = TasksSourcesGuard::empty();
    let empty_ready = buffer_text(&mount_panel_frames(2, |_, _| {}));
    assert!(
        empty_ready.contains("(0 bg, 0 cron, 0 subagent)"),
        "成功的空快照才报告 0 项：{empty_ready}"
    );
    assert!(
        !empty_ready.contains(crate::i18n::tr("panel-tasks-cron-loading").trim()),
        "成功快照不显示加载状态：{empty_ready}"
    );

    {
        let _loading =
            CronProjectionGuard::install(crate::kit::atoms::CronProjectionPhase::Loading, None);
        let text = buffer_text(&mount_panel_frames(2, |_, _| {}));
        assert!(
            text.contains(crate::i18n::tr("panel-tasks-cron-loading").trim()),
            "加载中必须单独呈现：{text}"
        );
        assert!(
            !text.contains("(0 bg, 0 cron, 0 subagent)"),
            "加载中不得写成零项：{text}"
        );
        assert!(
            text.contains(&crate::i18n::tr("panel-tasks-cron-unknown")),
            "加载中的 Cron 计数未知而不是 0：{text}"
        );
    }

    let _failed = CronProjectionGuard::install(
        crate::kit::atoms::CronProjectionPhase::Failed,
        Some("cron/list: boom"),
    );
    let text = buffer_text(&mount_panel_frames(2, |_, _| {}));
    assert!(
        text.contains("cron/list: boom"),
        "读取失败必须给出本来源原因：{text}"
    );
    assert!(
        !text.contains("(0 bg, 0 cron, 0 subagent)"),
        "读取失败不得写成零项：{text}"
    );
}

/// 读取失败后保留的过期只读值：列表仍展示，但必须带过期标记与原因，计数不写成未知。
#[test]
#[serial]
fn cron_stale_values_keep_a_marker_and_reason() {
    let _sources = TasksSourcesGuard::empty();
    let _cron = CronJobsGuard::install(vec![cron_job("cron-0")]);
    let _stale = CronProjectionGuard::install(
        crate::kit::atoms::CronProjectionPhase::Stale,
        Some("cron/list: timeout"),
    );
    let text = buffer_text(&mount_panel_frames(2, |_, _| {}));
    assert!(text.contains("cron-0"), "过期只读值仍可展示：{text}");
    let expected = crate::i18n::tr_args(
        "panel-tasks-cron-stale",
        &[(
            "detail".to_string(),
            fluent_bundle::FluentValue::from("cron/list: timeout"),
        )],
    );
    let expected_prefix: String = expected.trim().chars().take(24).collect();
    assert!(
        text.contains(&expected_prefix),
        "过期值必须带过期标记与原因（期望包含 {expected_prefix:?}）：{text}"
    );
    assert!(
        text.contains("(0 bg, 1 cron, 0 subagent)"),
        "过期只读值的计数可信，不写成未知：{text}"
    );
}

/// Cron 行的 Enter 沿用 Enter::close：不发出取消请求但关闭面板。
#[test]
#[serial]
fn enter_on_cron_row_closes_without_cancel() {
    let _sources = TasksSourcesGuard::empty();
    let _bg = BgTasksGuard::install(vec![bg_task("bg0")]);
    let _cron = CronJobsGuard::install(vec![cron_job("cron0")]);
    let _panels = PanelStackGuard::install();
    let _cancel = CancelGuard::install();
    let _session = SessionGuard::install(Some("s-1"));

    mount_panel_frames(2, move |frame, panel| {
        if frame == 1 {
            *panel.selected.write() = 1;
            panel.event(key(KeyCode::Enter));
        }
    });

    assert!(
        CancelGuard::requests().is_empty(),
        "Cron 行不得发出取消请求"
    );
    assert!(
        !PanelStackGuard::panel_is_open(),
        "Cron 行的 Enter 语义是关闭面板"
    );
}
