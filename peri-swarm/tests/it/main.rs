//! 集成测试合并入口：十三个文件合用一个测试二进制，减少 CI 需要链接的 target 数。
//!
//! Cargo 把含 `main.rs` 的 `tests/<dir>/` 当作一个 target，`tests/*.rs` 才各自成为
//! target；用例名因此带 `<module>::` 前缀，nextest 的进程隔离组按新名字匹配。

mod actor_runtime_test;
mod agent_stores_test;
mod http_agents_test;
mod http_automations_test;
mod http_contract_test;
mod http_route_precedence_test;
mod http_templates_test;
mod http_vaults_test;
mod internal_artifacts_mcp_test;
mod items_pagination_test;
mod mcp_injection_test;
mod openai_compat_test;
mod openai_environments_test;
mod openai_hosted_test;
#[cfg(feature = "rivet")]
mod rivet_actor_test;
mod sandbox_stub;
mod session_agent_projection_test;
mod session_resources_test;
mod session_vaults;
mod state_store_agent_sessions_test;
mod state_store_failure_test;
mod state_store_none_delete_test;
mod state_store_support;
mod state_store_test;
mod state_store_vaults_test;
mod streaming_test;
mod subagents_test;
mod swarm_background_idle_test;
mod swarm_fixture;
mod swarm_p0_recovery_test;
mod swarm_p0_scheduling_test;
mod swarm_p0_subscription_test;
#[cfg(feature = "rivet")]
mod swarm_p2_list_overlay_test;
mod swarm_p2_shared_resources_test;
mod swarm_p3_event_contract_test;
mod swarm_p3_subscription_test;
mod swarm_p5_config_check_test;
#[cfg(feature = "telemetry")]
mod telemetry_test;
