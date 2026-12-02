use std::collections::HashMap;
use std::time::Duration;

use super::{
    AutomationsConfig, AUTOMATIONS_ENABLED_ENV, AUTOMATION_BATCH_ENV, AUTOMATION_LEASE_SECS_ENV,
    AUTOMATION_MAX_ATTEMPTS_ENV, AUTOMATION_TICK_MS_ENV, DEFAULT_AUTOMATION_BATCH,
    DEFAULT_AUTOMATION_LEASE_SECS, DEFAULT_AUTOMATION_MAX_ATTEMPTS, DEFAULT_AUTOMATION_TICK_MS,
};

fn parse(env: &HashMap<String, String>) -> Result<AutomationsConfig, crate::config::ConfigError> {
    AutomationsConfig::from_env_map(&|name| env.get(name).cloned())
}

#[test]
fn enabled_and_the_documented_defaults_apply_without_configuration() {
    let config = parse(&HashMap::new()).expect("defaults");
    assert!(config.enabled);
    assert_eq!(
        config.tick,
        Duration::from_millis(DEFAULT_AUTOMATION_TICK_MS)
    );
    assert_eq!(config.batch, DEFAULT_AUTOMATION_BATCH);
    assert_eq!(
        config.lease,
        Duration::from_secs(DEFAULT_AUTOMATION_LEASE_SECS)
    );
    assert_eq!(config.max_attempts, DEFAULT_AUTOMATION_MAX_ATTEMPTS);
}

#[test]
fn explicit_values_replace_each_bound() {
    let env = HashMap::from([
        (AUTOMATIONS_ENABLED_ENV.to_owned(), "off".to_owned()),
        (AUTOMATION_TICK_MS_ENV.to_owned(), "250".to_owned()),
        (AUTOMATION_BATCH_ENV.to_owned(), "4".to_owned()),
        (AUTOMATION_LEASE_SECS_ENV.to_owned(), "30".to_owned()),
        (AUTOMATION_MAX_ATTEMPTS_ENV.to_owned(), "2".to_owned()),
    ]);
    let config = parse(&env).expect("explicit");
    assert!(!config.enabled);
    assert_eq!(config.tick, Duration::from_millis(250));
    assert_eq!(config.batch, 4);
    assert_eq!(config.lease, Duration::from_secs(30));
    assert_eq!(config.max_attempts, 2);
}

#[test]
fn a_typo_fails_startup_instead_of_being_ignored() {
    for (variable, value) in [
        (AUTOMATIONS_ENABLED_ENV, "enabled"),
        (AUTOMATION_TICK_MS_ENV, "0"),
        (AUTOMATION_TICK_MS_ENV, "60001"),
        (AUTOMATION_BATCH_ENV, "0"),
        (AUTOMATION_BATCH_ENV, "65"),
        (AUTOMATION_LEASE_SECS_ENV, "9"),
        (AUTOMATION_LEASE_SECS_ENV, "3601"),
        (AUTOMATION_MAX_ATTEMPTS_ENV, "0"),
        (AUTOMATION_MAX_ATTEMPTS_ENV, "21"),
        (AUTOMATION_TICK_MS_ENV, "soon"),
    ] {
        let env = HashMap::from([(variable.to_owned(), value.to_owned())]);
        let error = parse(&env).expect_err(variable);
        assert!(
            error.to_string().contains(variable),
            "{variable}={value}: {error}"
        );
    }
}

#[test]
fn the_bounds_are_inclusive() {
    let env = HashMap::from([
        (AUTOMATION_TICK_MS_ENV.to_owned(), "100".to_owned()),
        (AUTOMATION_BATCH_ENV.to_owned(), "64".to_owned()),
        (AUTOMATION_LEASE_SECS_ENV.to_owned(), "3600".to_owned()),
        (AUTOMATION_MAX_ATTEMPTS_ENV.to_owned(), "20".to_owned()),
    ]);
    let config = parse(&env).expect("bounds");
    assert_eq!(config.tick, Duration::from_millis(100));
    assert_eq!(config.batch, 64);
    assert_eq!(config.lease, Duration::from_secs(3_600));
    assert_eq!(config.max_attempts, 20);
}
