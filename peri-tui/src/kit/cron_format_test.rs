use chrono::FixedOffset;
use chrono::Utc;

use super::CronJobSummary;

fn job(id: &str, enabled: bool, next: Option<&str>) -> CronJobSummary {
    CronJobSummary {
        id: id.into(),
        expression: "* * * * *".into(),
        prompt: String::new(),
        enabled,
        next_fire: next.map(|stamp| {
            chrono::DateTime::parse_from_rfc3339(stamp)
                .expect("cron format fixture timestamps are valid RFC3339")
                .with_timezone(&Utc)
        }),
    }
}

#[test]
fn offset_label_names_the_zone_including_fractional_offsets() {
    assert_eq!(
        super::offset_label(&FixedOffset::east_opt(0).unwrap()),
        "UTC"
    );
    assert_eq!(
        super::offset_label(&FixedOffset::east_opt(8 * 3600).unwrap()),
        "UTC+8"
    );
    assert_eq!(
        super::offset_label(&FixedOffset::west_opt(3 * 3600).unwrap()),
        "UTC-3"
    );
    assert_eq!(
        super::offset_label(&FixedOffset::east_opt(5 * 3600 + 30 * 60).unwrap()),
        "UTC+5:30"
    );
}

#[test]
fn plan_time_keeps_date_time_and_zone() {
    let stamp = "2026-12-10T01:45:00Z";
    let at = chrono::DateTime::parse_from_rfc3339(stamp)
        .expect("plan time keeps date time and zone: fixture timestamps are valid RFC3339")
        .with_timezone(&Utc);
    let local = at.with_timezone(&chrono::Local);
    let expected = format!(
        "{} {}",
        local.format("%m-%d %H:%M"),
        super::offset_label(local.offset())
    );
    assert_eq!(super::format_plan_time(at), expected);
    assert!(
        super::format_plan_time(at).contains("UTC"),
        "计划时间必须写明时区: {}",
        super::format_plan_time(at)
    );
    // 固定偏移写法与本地时区无关：UTC+8 下就是 12-10 09:45。
    let shanghai = FixedOffset::east_opt(8 * 3600).expect("UTC+8 is a valid fixed offset");
    let local = at.with_timezone(&shanghai);
    assert_eq!(
        super::format_in_offset(&local.format("%m-%d %H:%M").to_string(), local.offset()),
        "12-10 09:45 UTC+8"
    );
}

#[test]
fn nearest_time_ignores_paused_and_unscheduled_plans() {
    let jobs = vec![
        job("paused", false, Some("2026-12-09T01:00:00Z")),
        job("unscheduled", true, None),
        job("enabled", true, Some("2026-12-10T01:45:00Z")),
        job("later", true, Some("2026-12-11T01:45:00Z")),
    ];
    let nearest = super::nearest_next_fire(&jobs).expect("启用计划必须贡献最近时间");
    assert_eq!(nearest.to_rfc3339(), "2026-12-10T01:45:00+00:00");
    assert!(
        super::nearest_next_fire(&jobs[..2]).is_none(),
        "暂停项与无匹配项都不得贡献最近时间"
    );
}
