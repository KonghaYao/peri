//! Scope tests for [`SessionFactory`](super::SessionFactory).

use super::*;
use crate::actor::deployment::{ActorDeployment, StaticDeployment};
use crate::actor::vault_host::VaultHostStops;

fn store() -> Arc<dyn SwarmStore> {
    Arc::new(crate::store::MemorySwarmStore::new())
}

fn config() -> ActorServiceConfig {
    ActorServiceConfig {
        channel_capacity: 8,
        ..ActorServiceConfig::cluster_closed()
    }
}

fn id(value: &str) -> LogicalId {
    LogicalId::parse(value).expect("valid logical id")
}

#[test]
fn executors_of_one_activation_share_config_stops_and_reader() {
    let factory = SessionFactory::per_activation(store(), config(), None);
    let first = factory.executor(id("agent-first"));
    let second = factory.executor(id("agent-second"));

    assert!(Arc::ptr_eq(&factory.config, &first.config));
    assert!(Arc::ptr_eq(&first.config, &second.config));
    assert!(Arc::ptr_eq(
        &first.config.vaults.stops,
        &second.config.vaults.stops
    ));
    assert!(Arc::ptr_eq(&first.subagent_reader, &second.subagent_reader));
}

#[test]
fn activations_do_not_share_stops() {
    let first = SessionFactory::per_activation(store(), config(), None).executor(id("agent-a"));
    let second = SessionFactory::per_activation(store(), config(), None).executor(id("agent-b"));

    assert!(!Arc::ptr_eq(
        &first.config.vaults.stops,
        &second.config.vaults.stops
    ));
    assert!(!Arc::ptr_eq(&first.config, &second.config));
}

#[test]
fn the_deployment_default_builds_one_factory_per_activation() {
    let deployment = StaticDeployment::new(store(), config());
    let first = deployment.session_factory().executor(id("agent-first"));
    let second = deployment.session_factory().executor(id("agent-second"));

    assert!(!Arc::ptr_eq(
        &first.config.vaults.stops,
        &second.config.vaults.stops
    ));
}

#[test]
fn shared_process_keeps_the_callers_stops_and_stop_token() {
    let stops: Arc<VaultHostStops> = Arc::default();
    let stop = CancellationToken::new();
    let factory =
        SessionFactory::shared_process(store(), config(), None, Arc::clone(&stops), stop.clone());
    let first = factory.executor(id("agent-a"));
    let second = factory.executor(id("agent-b"));

    assert!(Arc::ptr_eq(&first.config.vaults.stops, &stops));
    assert!(Arc::ptr_eq(
        &first.config.vaults.stops,
        &second.config.vaults.stops
    ));
    assert!(Arc::ptr_eq(&first.subagent_reader, &second.subagent_reader));

    stop.cancel();
    assert!(first.actor_stop.is_cancelled());
    assert!(second.actor_stop.is_cancelled());
}

#[test]
fn standalone_constructors_keep_fresh_stops_and_open_tokens() {
    let preset: Arc<VaultHostStops> = Arc::default();
    let mut config = config();
    config.vaults.stops = Arc::clone(&preset);

    let first = AcpSwarmService::new(store(), config);
    let second = AcpSwarmService::new_with_session_resources(store(), self::config(), None);

    assert!(!Arc::ptr_eq(&first.config.vaults.stops, &preset));
    assert!(!Arc::ptr_eq(
        &first.config.vaults.stops,
        &second.config.vaults.stops
    ));
    assert!(!first.actor_stop.is_cancelled());
    assert!(!second.actor_stop.is_cancelled());
}
