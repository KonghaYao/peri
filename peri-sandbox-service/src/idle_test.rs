use std::time::Duration;

use super::*;

#[test]
fn interval_matches_the_bun_formula() {
    assert_eq!(sweep_interval(0), None);
    assert_eq!(sweep_interval(1), Some(Duration::from_millis(250)));
    assert_eq!(sweep_interval(999), Some(Duration::from_millis(250)));
    assert_eq!(sweep_interval(1_000), Some(Duration::from_millis(250)));
    assert_eq!(sweep_interval(10_000), Some(Duration::from_millis(2_500)));
    assert_eq!(sweep_interval(120_000), Some(Duration::from_millis(30_000)));
    assert_eq!(
        sweep_interval(30 * 60_000),
        Some(Duration::from_millis(30_000))
    );
}
