//! Full Compact 刷新后的 live bridge 与 token 估算回归。

use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::agent::model_bridge::tests::CaptureSystemModel;
use crate::agent::model_bridge::AgentModelBridge;
use crate::agent::react::ReactLLM as _;
use crate::messages::BaseMessage;
use crate::middleware::Middleware;
use crate::middleware::MiddlewareChain;
use crate::session::exec::executor::FrozenRefresh;
use crate::session::exec::executor::FrozenSessionData;
use crate::session::FrozenContext;

struct SnapshotContribution;

#[async_trait]
impl Middleware for SnapshotContribution {
    fn name(&self) -> &str {
        "SnapshotContribution"
    }

    fn prompt_contribution(&self) -> Option<String> {
        Some("OLD_CONTRIBUTION".into())
    }

    fn frozen_contribution(&self, snapshot: &FrozenSessionData) -> Option<String> {
        Some(format!(
            "{}+{}",
            snapshot.claude_md().unwrap_or_default(),
            snapshot.skill_summary().unwrap_or_default()
        ))
    }
}

/// 同一 turn 的 refresh 句柄同时驱动 base、环境、外部指令、贡献与 token 估算。
#[tokio::test]
async fn test_refreshed_frozen_snapshot_updates_live_bridge_and_estimate() {
    let snapshot_doc = |base: &str, ext: &str, env: &str, project: &str, skill: &str| {
        FrozenSessionData::from_frozen_parts(
            FrozenContext::builder()
                .system_prompt(format!("{base}{}", "b".repeat(400)))
                .external_instructions(ext)
                .environment_prompt(env)
                .claude_md(project)
                .skill_summary(skill)
                .build(),
            None,
        )
    };
    let new = snapshot_doc(
        "NEW_BASE_",
        "NEW_EXTERNAL",
        "NEW_ENV",
        "NEW_PROJECT",
        "NEW_SKILL",
    );
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(SnapshotContribution));
    chain.bind_frozen_refresh(Some(FrozenRefresh(Arc::new(move || {
        let new = new.clone();
        Box::pin(async move { Ok(new) })
    }))));
    let chain = Arc::new(chain);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let bridge = AgentModelBridge::from_arc(Arc::new(CaptureSystemModel {
        streamed_requests: Arc::clone(&requests),
    }))
    .with_live_prompt(Arc::clone(&chain))
    .with_system(format!("OLD_BASE{}", "a".repeat(100)))
    .with_external_instructions(Some(Arc::from("OLD_EXTERNAL")))
    .with_environment_prompt(Some(Arc::from("OLD_ENV")))
    .with_session_id("live-session");
    let messages = [BaseMessage::human("hello")];
    let before = bridge.estimate_request_tokens(&messages, &[]);

    chain.run_after_applied_full_compact().await;
    let after = bridge.estimate_request_tokens(&messages, &[]);
    assert!(
        after > before,
        "refreshed contributions and prefix change estimate"
    );

    bridge
        .generate_reasoning(&messages, &[], None)
        .await
        .expect("refreshed bridge must build a request");
    let request = requests
        .lock()
        .expect("requests lock mutex must remain unpoisoned throughout the test")
        .pop()
        .expect("capture model records the request");
    let system = request.messages[0]
        .text_content()
        .expect("request must include system text");
    assert!(system.contains("NEW_BASE_"), "{system}");
    assert!(system.contains("NEW_EXTERNAL"), "{system}");
    assert!(!system.contains("OLD_EXTERNAL"), "{system}");
    assert!(system.contains("NEW_ENV"), "{system}");
    assert!(system.contains("NEW_PROJECT+NEW_SKILL"), "{system}");
    assert!(!system.contains("OLD_CONTRIBUTION"), "{system}");
    assert!(system.contains("Session ID: live-session"), "{system}");
}

/// [回归测试] 刷新后的估算消费新冻结前缀；项目/技能等逐请求贡献不计入，避免未过滤叠加。
#[tokio::test]
async fn test_refreshed_estimate_tracks_prefix_and_ignores_dynamic_contributions() {
    let snapshot = |base: &str, env: &str, project: &str, skill: &str| {
        FrozenSessionData::from_frozen_parts(
            FrozenContext::builder()
                .system_prompt(base)
                .environment_prompt(env)
                .claude_md(project)
                .skill_summary(skill)
                .build(),
            Some(Arc::from("LOCAL")),
        )
    };
    let current = Arc::new(Mutex::new(snapshot(
        "BASE",
        "ENV",
        "OLD_PROJECT",
        "OLD_SKILL",
    )));
    let mut chain = MiddlewareChain::new();
    chain.add(Box::new(SnapshotContribution));
    chain.bind_frozen_refresh(Some(FrozenRefresh(Arc::new({
        let current = Arc::clone(&current);
        move || {
            let current = Arc::clone(&current);
            Box::pin(async move {
                Ok(current
                    .lock()
                    .expect("current snapshot mutex must remain unpoisoned")
                    .clone())
            })
        }
    }))));
    let chain = Arc::new(chain);
    let bridge = AgentModelBridge::from_arc(Arc::new(CaptureSystemModel {
        streamed_requests: Arc::new(Mutex::new(Vec::new())),
    }))
    .with_live_prompt(Arc::clone(&chain))
    .with_system("BASE")
    .with_environment_prompt(Some(Arc::from("ENV")))
    .with_session_id("estimate-session");
    let messages = [BaseMessage::human("hello")];
    chain.run_after_applied_full_compact().await;
    let baseline = bridge.estimate_request_tokens(&messages, &[]);

    *current
        .lock()
        .expect("current snapshot mutex must remain unpoisoned") =
        snapshot("BASE", "ENV", &"p".repeat(4000), &"s".repeat(4000));
    chain.run_after_applied_full_compact().await;
    assert_eq!(
        bridge.estimate_request_tokens(&messages, &[]),
        baseline,
        "项目指令与技能摘要不计入估算（与刷新前一致）"
    );

    *current
        .lock()
        .expect("current snapshot mutex must remain unpoisoned") =
        snapshot(&format!("BASE{}", "x".repeat(400)), "ENV", "P", "S");
    chain.run_after_applied_full_compact().await;
    assert!(
        bridge.estimate_request_tokens(&messages, &[]) > baseline,
        "刷新后的 base 必须进入估算"
    );
}
