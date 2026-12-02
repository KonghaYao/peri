//! Automations runtime switch and scheduler tuning
//! (`PERI_SWARM_AUTOMATION_*`).
//!
//! Automations are enabled by default: a deployment that never mentions the
//! switch still serves the official surface. Every bound is validated while the
//! process configuration is parsed, so a typo fails startup instead of silently
//! changing the delivery cadence or the lease that prevents double delivery.
//!
//! The values are operator knobs, not request fields; they live in
//! [`SwarmConfig`](super::SwarmConfig) so the gateway and the scheduler share
//! exactly one parsed copy.

use std::time::Duration;

use super::{parse_env_switch, ConfigError};

pub const AUTOMATIONS_ENABLED_ENV: &str = "PERI_SWARM_AUTOMATIONS_ENABLED";
pub const AUTOMATION_TICK_MS_ENV: &str = "PERI_SWARM_AUTOMATION_TICK_MS";
pub const AUTOMATION_BATCH_ENV: &str = "PERI_SWARM_AUTOMATION_BATCH";
pub const AUTOMATION_LEASE_SECS_ENV: &str = "PERI_SWARM_AUTOMATION_LEASE_SECS";
pub const AUTOMATION_MAX_ATTEMPTS_ENV: &str = "PERI_SWARM_AUTOMATION_MAX_ATTEMPTS";

pub const DEFAULT_AUTOMATION_TICK_MS: u64 = 1_000;
pub const DEFAULT_AUTOMATION_BATCH: u32 = 16;
pub const DEFAULT_AUTOMATION_LEASE_SECS: u64 = 120;
pub const DEFAULT_AUTOMATION_MAX_ATTEMPTS: u32 = 5;

pub const MIN_AUTOMATION_TICK_MS: u64 = 100;
pub const MAX_AUTOMATION_TICK_MS: u64 = 60_000;
pub const MIN_AUTOMATION_BATCH: u32 = 1;
pub const MAX_AUTOMATION_BATCH: u32 = 64;
pub const MIN_AUTOMATION_LEASE_SECS: u64 = 10;
pub const MAX_AUTOMATION_LEASE_SECS: u64 = 3_600;
pub const MIN_AUTOMATION_MAX_ATTEMPTS: u32 = 1;
pub const MAX_AUTOMATION_MAX_ATTEMPTS: u32 = 20;

/// Parsed automation runtime knobs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AutomationsConfig {
    /// Serve the automation routes and run the scheduler. When off, every
    /// automation route answers `503 automations_disabled` and the process
    /// never spawns the scheduler task; agents and templates stay available.
    pub enabled: bool,
    /// Delay between scheduler ticks.
    pub tick: Duration,
    /// Due schedules and queued invocations claimed per tick.
    pub batch: u32,
    /// How long one replica owns a claimed invocation before another replica
    /// may take it over.
    pub lease: Duration,
    /// Delivery attempts before a retryable failure becomes terminal.
    pub max_attempts: u32,
}

impl Default for AutomationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tick: Duration::from_millis(DEFAULT_AUTOMATION_TICK_MS),
            batch: DEFAULT_AUTOMATION_BATCH,
            lease: Duration::from_secs(DEFAULT_AUTOMATION_LEASE_SECS),
            max_attempts: DEFAULT_AUTOMATION_MAX_ATTEMPTS,
        }
    }
}

impl AutomationsConfig {
    /// Parse from the process environment map. An invalid value is a startup
    /// error; absence keeps the enabled default.
    pub fn from_env_map(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let enabled = match lookup(AUTOMATIONS_ENABLED_ENV) {
            None => true,
            Some(_) => parse_env_switch(lookup, AUTOMATIONS_ENABLED_ENV)?,
        };
        let tick_ms = parse_bounded(
            lookup,
            AUTOMATION_TICK_MS_ENV,
            DEFAULT_AUTOMATION_TICK_MS,
            MIN_AUTOMATION_TICK_MS,
            MAX_AUTOMATION_TICK_MS,
        )?;
        let batch = parse_bounded(
            lookup,
            AUTOMATION_BATCH_ENV,
            u64::from(DEFAULT_AUTOMATION_BATCH),
            u64::from(MIN_AUTOMATION_BATCH),
            u64::from(MAX_AUTOMATION_BATCH),
        )?;
        let lease_secs = parse_bounded(
            lookup,
            AUTOMATION_LEASE_SECS_ENV,
            DEFAULT_AUTOMATION_LEASE_SECS,
            MIN_AUTOMATION_LEASE_SECS,
            MAX_AUTOMATION_LEASE_SECS,
        )?;
        let max_attempts = parse_bounded(
            lookup,
            AUTOMATION_MAX_ATTEMPTS_ENV,
            u64::from(DEFAULT_AUTOMATION_MAX_ATTEMPTS),
            u64::from(MIN_AUTOMATION_MAX_ATTEMPTS),
            u64::from(MAX_AUTOMATION_MAX_ATTEMPTS),
        )?;
        let too_large = || ConfigError::invalid(AUTOMATION_BATCH_ENV, "expected 1..=64");
        Ok(Self {
            enabled,
            tick: Duration::from_millis(tick_ms),
            batch: u32::try_from(batch).map_err(|_| too_large())?,
            lease: Duration::from_secs(lease_secs),
            max_attempts: u32::try_from(max_attempts).map_err(|_| {
                ConfigError::invalid(AUTOMATION_MAX_ATTEMPTS_ENV, "expected 1..=20")
            })?,
        })
    }
}

fn parse_bounded(
    lookup: &impl Fn(&str) -> Option<String>,
    variable: &'static str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ConfigError> {
    let Some(value) = lookup(variable) else {
        return Ok(default);
    };
    let parsed = value.trim().parse::<u64>().map_err(|_| {
        ConfigError::invalid(variable, format!("expected an integer in {min}..={max}"))
    })?;
    if !(min..=max).contains(&parsed) {
        return Err(ConfigError::invalid(
            variable,
            format!("expected an integer in {min}..={max}"),
        ));
    }
    Ok(parsed)
}

#[cfg(test)]
#[path = "config_automations_test.rs"]
mod tests;
