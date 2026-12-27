use crate::host::requests::tests::MockTransport;
use crate::host::AcpServerConfig;
use crate::provider::LlmProvider;

use peri_acp_types::store::PersistedPayload;
use peri_acp_types::store::ThreadStore;
use peri_acp_types::thread::ThreadMeta;
use serde_json::json;
use serial_test::serial;
use std::collections::HashMap;
use std::sync::Arc;

/// [回归测试] 外部指令在创建任何 thread 前完成准入，非法输入不得静默丢弃。
#[tokio::test]
async fn test_session_new_external_instructions_admission() {
    let tmp = tempfile::TempDir::new().unwrap();
    let peri_config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config(
            "a",
            "openai",
            "sk-openai-test",
            "gpt-4o",
        ),
    );
    let provider = LlmProvider::from_config(&peri_config).unwrap();
    let cfg = crate::host::requests::tests::make_server_config(peri_config, provider, &tmp).await;
    let mut sessions = HashMap::new();
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    for invalid in [
        json!(null),
        json!(42),
        json!("x".repeat(64 * 1024 + 1)),
        json!(format!(
            "a{}b",
            peri_agent::agent::model_bridge::SYSTEM_PROMPT_DYNAMIC_BOUNDARY
        )),
    ] {
        let error = crate::host::requests::handle_request(
            "session/new",
            &json!({"cwd": tmp.path().to_str().unwrap(), "_meta": {"peri.instructions": invalid}}),
            &cfg,
            &mut sessions,
            &transport,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, -32602);
        assert!(sessions.is_empty());
    }
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": tmp.path().to_str().unwrap(), "_meta": {"peri.instructions": ""}}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let frozen = sessions[created["sessionId"].as_str().unwrap()]
        .frozen
        .as_ref()
        .unwrap();
    assert!(frozen.v2_frozen().external_instructions.is_none());
}

/// 生产形态宿主：bare workspace 装配（W5 后项目指令的唯一来源是 builtin
/// `workspace` 实例的资源面，宿主本地已无扫描点；没有本装配就只剩 X4/J5 的空指令面）。
///
/// `startup_cwd` 取 `tmp` 的**规范化**形态：与准备面的「同目录复用配置」判据同口径
/// （`resolve_configuration` 对 startup_cwd 做 canonicalize 后与会话 cwd 比较），
/// 命中复用路径即不触发第二次只读配置加载。
async fn frozen_case_config(
    peri_config: crate::provider::PeriConfig,
    provider: crate::provider::LlmProvider,
    tmp: &tempfile::TempDir,
) -> AcpServerConfig {
    let mut cfg =
        crate::host::requests::tests::make_server_config(peri_config, provider, tmp).await;
    cfg.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
        startup_cwd: std::fs::canonicalize(tmp.path())
            .expect("测试工作区必须可规范化")
            .to_string_lossy()
            .into_owned(),
        bare: true,
        drive_cron_tick: false,
        mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
        capabilities: Default::default(),
    });
    cfg
}

/// 创建期指令快照经 builtin `workspace` 资源面采集 ⇒ 本用例依赖注入**默认态**
/// （`PERI_MCP_BUILTIN` 非 `off`）。该 env 是进程级全局，由同进程的开关组用例
/// 在 `#[serial]` 临界区内改写（TEST-HERMETIC-001）⇒ 依赖它的读侧必须同键互斥，
/// 否则并行窗口内会读到 `off` 态：池里没有 `workspace` 句柄且 `initPhase` 已收口，
/// 资源面按 X4 整体缺席、快照退化为空（不是被测语义）。
#[tokio::test]
#[serial]
async fn test_session_load_cold_host_restores_original_frozen_prompt() {
    // Arrange
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("CLAUDE.md"), "FROZEN_PROMPT_V1").unwrap();
    let peri_config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config(
            "a",
            "openai",
            "sk-openai-test",
            "gpt-4o",
        ),
    );
    let provider = LlmProvider::from_config(&peri_config).unwrap();
    let cfg = frozen_case_config(peri_config.clone(), provider.clone(), &tmp).await;
    let mut sessions = HashMap::new();
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({
            "cwd": tmp.path().to_str().unwrap(),
            "_meta": { "peri.instructions": "CUSTOM_AGENT_INSTRUCTIONS_V1" },
        }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let session_id = created["sessionId"].as_str().unwrap().to_string();
    let original_prompt = sessions[&session_id]
        .frozen
        .as_ref()
        .unwrap()
        .system_prompt()
        .to_string();
    assert!(!original_prompt.contains("CUSTOM_AGENT_INSTRUCTIONS_V1"));
    let original_environment = sessions[&session_id]
        .frozen
        .as_ref()
        .unwrap()
        .v2_frozen()
        .environment_prompt
        .clone()
        .expect("新会话必须独立冻结环境正文");
    let expected_cwd = format!("Working directory: {}", sessions[&session_id].cwd);
    assert!(original_environment
        .lines()
        .any(|line| line == expected_cwd));
    assert!(
        !original_environment.contains(&session_id),
        "owner 快照不得冻结执行会话 ID"
    );
    assert_eq!(
        sessions[&session_id]
            .frozen
            .as_ref()
            .unwrap()
            .v2_frozen()
            .external_instructions
            .as_deref(),
        Some("CUSTOM_AGENT_INSTRUCTIONS_V1")
    );
    // W5：项目指令经 builtin `workspace` 资源面在创建期（P4）采集——夹具带生产形态
    // workspace 装配，指令快照必须非空且为创建时磁盘上的内容。
    let original_claude_md = sessions[&session_id]
        .frozen
        .as_ref()
        .unwrap()
        .claude_md()
        .expect("创建期必须采集到项目指令（workspace 资源面已装配）")
        .to_string();
    assert!(
        original_claude_md.contains("FROZEN_PROMPT_V1"),
        "创建期指令快照必须为磁盘上的 V1: {original_claude_md:?}"
    );
    crate::host::requests::tests::append_human_message(&cfg, &session_id, "existing history").await;
    crate::host::requests::handle_request(
        "session/close",
        &json!({"sessionId": session_id}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    drop(cfg);
    drop(sessions);
    std::fs::write(tmp.path().join("CLAUDE.md"), "FROZEN_PROMPT_V2").unwrap();
    let restarted = frozen_case_config(peri_config, provider, &tmp).await;
    let mut restored_sessions = HashMap::new();
    // Act
    crate::host::requests::handle_request(
        "session/resume",
        &json!({"replayFrom":{"type":"start"},
            "sessionId": session_id,
            "cwd": tmp.path().to_str().unwrap(),
        }),
        &restarted,
        &mut restored_sessions,
        &transport,
    )
    .await
    .unwrap();
    // Assert
    let restored_prompt = restored_sessions[&session_id]
        .frozen
        .as_ref()
        .unwrap()
        .system_prompt();
    let restored_claude_md = restored_sessions[&session_id]
        .frozen
        .as_ref()
        .unwrap()
        .claude_md()
        .expect("冷恢复必须带出创建期的指令快照（持久化 blob 消费者）")
        .to_string();
    assert_eq!(
        restored_prompt, original_prompt,
        "冷恢复逐字复用 frozen prompt"
    );
    assert_eq!(
        restored_sessions[&session_id]
            .frozen
            .as_ref()
            .unwrap()
            .v2_frozen()
            .environment_prompt
            .as_deref(),
        Some(original_environment.as_ref())
    );
    assert_eq!(
        restored_sessions[&session_id]
            .frozen
            .as_ref()
            .unwrap()
            .v2_frozen()
            .external_instructions
            .as_deref(),
        Some("CUSTOM_AGENT_INSTRUCTIONS_V1")
    );
    assert_eq!(
        restored_claude_md, original_claude_md,
        "ARC-FROZEN-001：冷恢复的指令快照与创建期逐字一致"
    );
    assert!(
        restored_claude_md.contains("FROZEN_PROMPT_V1"),
        "冷恢复必须带出创建期的 V1: {restored_claude_md:?}"
    );
    assert!(
        !restored_claude_md.contains("FROZEN_PROMPT_V2"),
        "冷恢复不得重读磁盘（改写的 V2 不得进入快照）: {restored_claude_md:?}"
    );
    let forked = crate::host::requests::handle_request(
        "session/fork",
        &json!({"sessionId": session_id, "cwd": tmp.path().to_str().unwrap()}),
        &restarted,
        &mut restored_sessions,
        &transport,
    )
    .await
    .unwrap();
    let fork_id = forked["sessionId"].as_str().unwrap();
    assert_eq!(
        restored_sessions[fork_id]
            .frozen
            .as_ref()
            .unwrap()
            .v2_frozen()
            .external_instructions
            .as_deref(),
        Some("CUSTOM_AGENT_INSTRUCTIONS_V1"),
    );
}

/// 驻留空会话恢复后，fork 必须读到同一份 canonical 历史，而非只补展示缓存。
#[tokio::test]
async fn test_session_resume_existing_empty_history_is_available_to_fork() {
    use peri_acp_types::messages::BaseMessage;

    let tmp = tempfile::TempDir::new().unwrap();
    let peri_config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config(
            "a",
            "openai",
            "sk-openai-test",
            "gpt-4o",
        ),
    );
    let provider = LlmProvider::from_config(&peri_config).unwrap();
    let cfg = crate::host::requests::tests::make_server_config(peri_config, provider, &tmp).await;
    let mut sessions = HashMap::new();
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let cwd = tmp.path().to_str().unwrap();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({ "cwd": cwd }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let session_id = created["sessionId"].as_str().unwrap().to_string();
    let original = BaseMessage::human("persisted while the resident session is empty");
    cfg.session_resources
        .append_history(&session_id, &[PersistedPayload::Message(original.clone())])
        .await
        .unwrap();

    crate::host::requests::handle_request(
        "session/resume",
        &json!({ "sessionId": session_id, "cwd": cwd }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let forked = crate::host::requests::handle_request(
        "session/fork",
        &json!({ "sessionId": session_id, "cwd": cwd }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let fork_id = forked["sessionId"].as_str().unwrap().to_string();
    let persisted_fork = crate::host::requests::tests::own_payloads(&cfg, &fork_id).await;
    assert_eq!(
        persisted_fork.len(),
        1,
        "resume 后的真实 fork 不得丢失已持久化历史"
    );
    let copied = persisted_fork[0].as_message().unwrap();
    assert_eq!(copied.content(), original.content());
    assert_ne!(copied.id(), original.id(), "fork 保持独立 payload identity");
    assert_eq!(
        sessions[&session_id].history_payloads[0].id(),
        original.id()
    );
    assert_eq!(
        crate::host::requests::tests::own_payloads(&cfg, &session_id).await[0].id(),
        original.id()
    );
    assert_eq!(
        sessions[&fork_id].frozen.as_ref().unwrap().system_prompt(),
        sessions[&session_id]
            .frozen
            .as_ref()
            .unwrap()
            .system_prompt(),
        "恢复与 fork 不得重建 frozen 前缀"
    );
}

#[tokio::test]
async fn test_session_load_future_frozen_snapshot_fails_without_overwrite() {
    let tmp = tempfile::TempDir::new().unwrap();
    let peri_config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config(
            "a",
            "openai",
            "sk-openai-test",
            "gpt-4o",
        ),
    );
    let provider = LlmProvider::from_config(&peri_config).unwrap();
    // 未来版本快照是「本构建读不懂的既有事实」：夹具用裸句柄按原样落库，
    // 门面不给这种字节提供写入口（生产创建路径不接受写不懂的快照）。
    let (cfg, bridge) = crate::host::requests::tests::make_server_config_with_bridge(
        peri_config.clone(),
        provider.clone(),
        &tmp,
    )
    .await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let workspace = bridge.resolve_workspace(tmp.path()).await.unwrap();
    let session_id = bridge
        .create_bound_thread(
            ThreadMeta::new_at(tmp.path().to_str().unwrap(), peri_time::now_wall()),
            &workspace,
        )
        .await
        .unwrap();
    let future_snapshot = r#"{"version":999,"data":{"must":"remain"}}"#;
    bridge
        .store_frozen_snapshot_if_absent(&session_id, future_snapshot)
        .await
        .unwrap();
    drop(cfg);
    drop(bridge);

    let (restarted, restarted_bridge) =
        crate::host::requests::tests::make_server_config_with_bridge(peri_config, provider, &tmp)
            .await;
    let mut restored_sessions = HashMap::new();
    let error = crate::host::requests::handle_request(
        "session/resume",
        &json!({"replayFrom":{"type":"start"},
            "sessionId": session_id,
            "cwd": tmp.path().to_str().unwrap(),
        }),
        &restarted,
        &mut restored_sessions,
        &transport,
    )
    .await
    .unwrap_err();

    assert!(error
        .message
        .contains("unsupported frozen snapshot version"));
    assert!(restored_sessions.is_empty());
    assert!(restarted.session_manager.get_session(&session_id).is_none());
    assert_eq!(
        restarted_bridge
            .load_frozen_snapshot(&session_id)
            .await
            .unwrap()
            .unwrap(),
        future_snapshot,
        "future snapshot must be preserved for a newer binary"
    );
}

/// [回归测试] 父会话刷新后新建 fork 读取最新已保存快照，旧 fork 保留旧快照。
#[tokio::test]
async fn test_fork_after_source_refresh_uses_latest_and_old_fork_keeps_old() {
    use peri_acp_types::session_resources::{FrozenSnapshotBytes, FrozenState};
    use peri_acp_types::thread::ThreadId;

    let tmp = tempfile::TempDir::new().unwrap();
    let peri_config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config(
            "a",
            "openai",
            "sk-openai-test",
            "gpt-4o",
        ),
    );
    let provider = LlmProvider::from_config(&peri_config).unwrap();
    let cfg = crate::host::requests::tests::make_server_config(peri_config, provider, &tmp).await;
    let mut sessions = HashMap::new();
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let cwd = tmp.path().to_str().unwrap();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": cwd}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let source = created["sessionId"].as_str().unwrap().to_string();
    cfg.session_resources
        .append_history(
            &source,
            &[PersistedPayload::Message(
                peri_acp_types::messages::BaseMessage::human("fork source"),
            )],
        )
        .await
        .unwrap();
    let source_thread = ThreadId::from(source.clone());
    let old_bytes = sessions[&source]
        .frozen_bytes
        .clone()
        .expect("source frozen bytes");
    let old_frozen = sessions[&source].frozen.clone().expect("source frozen");

    let forked = crate::host::requests::handle_request(
        "session/fork",
        &json!({"sessionId": source, "cwd": cwd}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let old_fork = forked["sessionId"].as_str().unwrap().to_string();
    let old_fork_thread = ThreadId::from(old_fork.clone());
    assert_eq!(
        cfg.session_resources
            .load_frozen_state(&old_fork_thread)
            .await
            .unwrap(),
        FrozenState::Present(old_bytes.clone())
    );

    let mut context = old_frozen.v2_frozen().clone();
    context.system_prompt = Arc::from("REFRESHED_FORK_SYSTEM");
    context.claude_md = Arc::from("REFRESHED_FORK_MAIN");
    let refreshed = crate::session::executor::FrozenSessionData::from_frozen_parts(
        context,
        old_frozen.claude_local_md().map(Arc::from),
    );
    let new_bytes = FrozenSnapshotBytes::new(
        crate::session::frozen_snapshot::encode_frozen_snapshot(&refreshed).unwrap(),
    );
    cfg.session_resources
        .replace_frozen_if_equal(&source_thread, &old_bytes, &new_bytes)
        .await
        .unwrap();
    {
        let state = sessions.get_mut(&source).unwrap();
        state.frozen = Some(refreshed);
        state.frozen_bytes = Some(new_bytes.clone());
    }

    let forked_after = crate::host::requests::handle_request(
        "session/fork",
        &json!({"sessionId": source, "cwd": cwd}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .unwrap();
    let new_fork = forked_after["sessionId"].as_str().unwrap().to_string();
    let new_fork_thread = ThreadId::from(new_fork.clone());
    assert_eq!(
        cfg.session_resources
            .load_frozen_state(&new_fork_thread)
            .await
            .unwrap(),
        FrozenState::Present(new_bytes.clone())
    );
    assert_eq!(
        sessions[&new_fork].frozen.as_ref().unwrap().claude_md(),
        Some("REFRESHED_FORK_MAIN")
    );
    assert_eq!(
        sessions[&old_fork].frozen.as_ref().unwrap().claude_md(),
        old_frozen.claude_md()
    );
    assert_eq!(
        cfg.session_resources
            .load_frozen_state(&old_fork_thread)
            .await
            .unwrap(),
        FrozenState::Present(old_bytes)
    );
}

/// [回归测试] 刷新提交后冷 `session/resume` 恢复最新已保存快照；真实模型请求读到
/// 刷新后的 prompt（不回落旧值，也不被磁盘后续改动替换）。
#[cfg(unix)]
#[tokio::test]
#[serial]
async fn refreshed_snapshot_survives_cold_resume_and_reaches_next_request() {
    use crate::host::executor_flow_tests::{
        execution_fixture, make_session_context, make_stage_build, make_stage_request, system_text,
        CapturePromptModel,
    };
    use peri_acp_types::messages::BaseMessage;
    use peri_acp_types::session_resources::FrozenState;
    use peri_acp_types::thread::ThreadId;
    use peri_model::Model;
    use std::sync::Mutex;

    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("CLAUDE.md"), "COLD_ORIGINAL_V1").unwrap();
    let peri_config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config(
            "a",
            "openai",
            "sk-openai-test",
            "gpt-4o",
        ),
    );
    let provider = LlmProvider::from_config(&peri_config).unwrap();
    let cfg = frozen_case_config(peri_config.clone(), provider.clone(), &tmp).await;
    let transport: Arc<dyn crate::transport::AcpTransport> = Arc::new(MockTransport::default());
    let mut states = HashMap::new();
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": tmp.path().to_str().unwrap()}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
    let session_id = created["sessionId"].as_str().unwrap().to_string();
    let thread = ThreadId::from(states[&session_id].thread_id.clone());
    let generation = states[&session_id].session_generation;
    let cwd = states[&session_id].cwd.clone();
    let old = states[&session_id].frozen.clone().unwrap();
    let shared = Arc::new(tokio::sync::Mutex::new(states));
    let attached = crate::host::prompt::frozen_refresh::attach(
        &shared,
        &cfg,
        &session_id,
        thread.clone(),
        generation,
        cwd,
        old,
    )
    .await;
    let hook = attached.refresh.clone().expect("local refresh is attached");
    shared.lock().await.get_mut(&session_id).unwrap().frozen = Some(attached);
    std::fs::write(tmp.path().join("CLAUDE.md"), "COLD_REFRESHED_V2").unwrap();
    let refreshed = hook.run().await.expect("refresh must succeed");
    assert_eq!(refreshed.claude_md(), Some("COLD_REFRESHED_V2"));
    assert_eq!(
        shared.lock().await[&session_id]
            .frozen
            .as_ref()
            .unwrap()
            .claude_md(),
        Some("COLD_REFRESHED_V2")
    );

    let mut states = std::mem::take(&mut *shared.lock().await);
    crate::host::requests::handle_request(
        "session/close",
        &json!({"sessionId": session_id}),
        &cfg,
        &mut states,
        &transport,
    )
    .await
    .unwrap();
    drop(cfg);
    drop(states);

    std::fs::write(tmp.path().join("CLAUDE.md"), "COLD_DISK_V3_MUST_NOT_LOAD").unwrap();
    let restarted = frozen_case_config(peri_config, provider, &tmp).await;
    let mut restored_sessions = HashMap::new();
    crate::host::requests::handle_request(
        "session/resume",
        &json!({
            "replayFrom": {"type": "start"},
            "sessionId": session_id,
            "cwd": tmp.path().to_str().unwrap(),
        }),
        &restarted,
        &mut restored_sessions,
        &transport,
    )
    .await
    .unwrap();
    let restored_frozen = restored_sessions[&session_id]
        .frozen
        .clone()
        .expect("cold resume restores frozen snapshot");
    assert_eq!(restored_frozen.claude_md(), Some("COLD_REFRESHED_V2"));
    let FrozenState::Present(persisted) = restarted
        .session_resources
        .load_frozen_state(&thread)
        .await
        .unwrap()
    else {
        panic!("missing persisted refreshed snapshot");
    };
    let persisted = crate::session::frozen_snapshot::decode_frozen_snapshot(persisted.as_str())
        .expect("persisted refreshed snapshot must decode");
    assert_eq!(persisted.claude_md(), Some("COLD_REFRESHED_V2"));

    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = Arc::new(CapturePromptModel {
        requests: Arc::clone(&requests),
    });
    let mut ctx = make_session_context(&session_id).await;
    ctx.cwd = restored_sessions[&session_id].cwd.clone();
    ctx.thread_id = Some(thread.to_string());
    ctx.session_resources = Some(restarted.session_resources.clone());
    ctx.session_access = None;
    ctx.mcp_pool = restarted.mcp_pool.clone();
    ctx.cancel = tokio_util::sync::CancellationToken::new();
    ctx.primary_llm_factory = Some(Arc::new(move || Arc::clone(&model) as Arc<dyn Model>));
    execution_fixture::initialize_runtime(&mut ctx, None);
    let stage = make_stage_build(&ctx);
    let (out, _) = stage(make_stage_request(restored_frozen, None)).unwrap();
    let messages = [BaseMessage::human("after cold resume")];
    peri_agent::agent::react::ReactLLM::generate_reasoning(
        out.context.runtime.llm.as_ref(),
        &messages,
        &[],
        None,
    )
    .await
    .expect("cold resumed request must build");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let system = system_text(&requests[0]);
    assert!(system.contains("COLD_REFRESHED_V2"), "{system}");
    assert!(!system.contains("COLD_ORIGINAL_V1"), "{system}");
    assert!(!system.contains("COLD_DISK_V3_MUST_NOT_LOAD"), "{system}");
}
