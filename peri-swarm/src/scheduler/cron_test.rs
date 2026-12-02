use chrono::{DateTime, TimeZone};
use chrono_tz::Europe::Paris;

use super::{
    initial_next_run_at, next_occurrence, parse_cron, parse_timezone, resumed_next_run_at,
};
use crate::domain::AutomationSchedule;

fn ts(value: &str) -> i64 {
    DateTime::parse_from_rfc3339(value)
        .expect("timestamp")
        .timestamp()
}

fn paris(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    Paris
        .with_ymd_and_hms(year, month, day, hour, minute, 0)
        // The repeated fall hour has two instants; the first one is the
        // occurrence this contract picks.
        .earliest()
        .expect("earliest Paris wall clock")
        .timestamp()
}

#[test]
fn accepts_the_five_field_dialect_including_names() {
    for expression in [
        "* * * * *",
        "*/5 * * * *",
        "0 0 * * MON-FRI",
        "0 12 1 JAN,JUL *",
        "15 3 * * 1,3,5",
        "0 0 1 */3 *",
    ] {
        assert!(parse_cron(expression).is_ok(), "{expression}");
    }
}

#[test]
fn rejects_other_field_counts_and_quartz_spellings() {
    for expression in [
        "",
        "0 0 * * * *",
        "0 0 0 * * * 2026",
        "@daily",
        "0 0 1 * ?",
        "0 0 L * *",
        "0 0 15W * *",
        "0 0 LW * *",
        "0 0 * * 5#2",
        "0 0 * * 5L",
        "60 * * * *",
        "0 24 * * *",
        "0 0 32 * *",
        "0 0 * 13 *",
    ] {
        assert!(parse_cron(expression).is_err(), "{expression}");
    }
}

#[test]
fn english_names_that_contain_l_or_w_stay_accepted() {
    for expression in ["0 0 * * WED", "0 0 1 JUL *", "0 0 * JUL,WED *"] {
        assert!(parse_cron(expression).is_ok(), "{expression}");
    }
}

#[test]
fn timezone_must_be_a_bounded_iana_name() {
    assert!(parse_timezone("UTC").is_ok());
    assert!(parse_timezone("Europe/Paris").is_ok());
    assert!(parse_timezone("").is_err());
    assert!(parse_timezone("Not/AZone").is_err());
    assert!(parse_timezone(&"A".repeat(65)).is_err());
}

#[test]
fn next_occurrence_is_strictly_after_the_reference_instant() {
    // 2026-01-01T00:00:00Z is itself a match of the hourly expression.
    assert_eq!(
        next_occurrence("0 * * * *", "UTC", ts("2026-01-01T00:00:00Z")).expect("next"),
        ts("2026-01-01T01:00:00Z")
    );
    assert_eq!(
        next_occurrence("30 9 * * *", "Europe/Paris", ts("2026-01-01T00:00:00Z")).expect("next"),
        ts("2026-01-01T08:30:00Z")
    );
}

#[test]
fn a_spring_forward_gap_runs_at_the_first_valid_instant() {
    // Europe/Paris 2026-03-29: 02:00 CET jumps to 03:00 CEST.
    let next =
        next_occurrence("30 2 * * *", "Europe/Paris", ts("2026-03-28T12:00:00Z")).expect("next");
    assert_eq!(next, paris(2026, 3, 29, 3, 0));
}

#[test]
fn a_repeated_fall_hour_fixed_time_runs_once_per_day() {
    // Europe/Paris 2026-10-25: 03:00 CEST falls back to 02:00 CET.
    let first =
        next_occurrence("30 2 * * *", "Europe/Paris", ts("2026-10-24T12:00:00Z")).expect("first");
    assert_eq!(first, paris(2026, 10, 25, 2, 30));
    let second = next_occurrence("30 2 * * *", "Europe/Paris", first).expect("second");
    assert_eq!(second, paris(2026, 10, 26, 2, 30));
    assert_eq!(second - first, 25 * 3_600);
}

#[test]
fn the_initial_schedule_resolves_once() {
    let periodic = AutomationSchedule::Periodic {
        expression: "0 * * * *".to_owned(),
        timezone: "UTC".to_owned(),
    };
    assert_eq!(
        initial_next_run_at(&periodic, ts("2026-01-01T00:00:30Z")).expect("periodic"),
        ts("2026-01-01T01:00:00Z")
    );
    let once = AutomationSchedule::Once {
        run_at: ts("2026-01-02T00:00:00Z"),
    };
    assert_eq!(
        initial_next_run_at(&once, ts("2026-01-01T00:00:00Z")).expect("once"),
        ts("2026-01-02T00:00:00Z")
    );
}

#[test]
fn an_expression_that_can_never_match_is_rejected() {
    let impossible = AutomationSchedule::Periodic {
        expression: "0 0 30 2 *".to_owned(),
        timezone: "UTC".to_owned(),
    };
    assert!(initial_next_run_at(&impossible, ts("2026-01-01T00:00:00Z")).is_err());
}

#[test]
fn a_resumed_once_keeps_a_future_run_at_and_moves_an_expired_one_forward() {
    let run_at = ts("2026-01-02T00:00:00Z");
    assert_eq!(
        resumed_next_run_at(run_at, ts("2026-01-01T00:00:00Z")),
        run_at
    );
    assert_eq!(
        resumed_next_run_at(run_at, ts("2026-01-02T00:00:00Z")),
        run_at + 1
    );
    assert_eq!(
        resumed_next_run_at(run_at, ts("2026-01-03T00:00:00Z")),
        ts("2026-01-03T00:00:00Z")
    );
}
