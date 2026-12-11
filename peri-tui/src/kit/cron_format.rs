//! Cron 计划时间的用户可见格式。
//!
//! 计划时间按部署本地日历展示，并显式写明时区：`12-10 09:45 UTC+8`。省略时区会让
//! 「同一天几点」在不同机器上含义不同，也无法与 UTC 表达式对照。

use chrono::DateTime;
use chrono::FixedOffset;
use chrono::Local;
use chrono::Utc;

use crate::kit::atoms::CronJobSummary;

/// 一个计划时间的紧凑写法：`MM-DD HH:MM UTC±H[:MM]`。
#[must_use]
pub(crate) fn format_plan_time(at: DateTime<Utc>) -> String {
    let local = at.with_timezone(&Local);
    format_in_offset(&local.format("%m-%d %H:%M").to_string(), local.offset())
}

/// 固定偏移下的同一格式——测试与跨时区展示共用。
#[must_use]
pub(crate) fn format_in_offset(stamp: &str, offset: &FixedOffset) -> String {
    format!("{stamp} {}", offset_label(offset))
}

/// 偏移标签：`UTC` / `UTC+8` / `UTC-3` / `UTC+5:30`。
#[must_use]
pub(crate) fn offset_label(offset: &FixedOffset) -> String {
    let seconds = offset.local_minus_utc();
    if seconds == 0 {
        return "UTC".to_string();
    }
    let sign = if seconds < 0 { '-' } else { '+' };
    let absolute = seconds.unsigned_abs();
    let hours = absolute / 3600;
    let minutes = (absolute % 3600) / 60;
    if minutes == 0 {
        format!("UTC{sign}{hours}")
    } else {
        format!("UTC{sign}{hours}:{minutes:02}")
    }
}

/// 最近的下次时间：只看已启用且有匹配时刻的计划。
///
/// 暂停项的残留 `next_fire` 与无匹配项都不贡献最近时间。
#[must_use]
pub(crate) fn nearest_next_fire(jobs: &[CronJobSummary]) -> Option<DateTime<Utc>> {
    jobs.iter()
        .filter(|job| job.enabled)
        .filter_map(|job| job.next_fire)
        .min()
}

#[cfg(test)]
#[path = "cron_format_test.rs"]
mod tests;
