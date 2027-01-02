//! 子代理自动压缩回归：生产装配链路继承主会话 compact 策略。
//!
//! 覆盖 spawn / resume / fork / 嵌套配置传播与子事件经 forwarder 到达 bridge。

use super::super::SubAgentTool;
use super::subagent_compact_fixture::{
    active_messages, assert_compact_events, assert_requests_compacted, compact_host, compact_tool,
    wait_for_compact_events, write_agent_def, ScriptedCompactModel, SummaryModel, WORK_WINDOW,
};
use super::RecordingBridge;
use peri_acp_types::compact::CompactConfig;
use peri_acp_types::event_v2::ObserveEvent;
use peri_agent::messages::BaseMessage;
use peri_agent::session::subagent::SubagentLlmSource;
use peri_agent::tools::BaseTool;
use peri_model::Model;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn spawn_subagent_inherits_compact_policy_and_compacts_own_history() {
    let dir = tempfile::tempdir().unwrap();
    write_agent_def(dir.path(), "compact-agent");
    let bridge = Arc::new(RecordingBridge {
        observes: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let summary = SummaryModel::new();
    let host = compact_host(
        dir.path(),
        "fixture-subagent-compact-spawn",
        WORK_WINDOW,
        Arc::clone(&summary) as Arc<dyn Model>,
        Arc::clone(&bridge),
    )
    .await;
    let results = Arc::new(AtomicUsize::new(0));
    let model = ScriptedCompactModel::new(None, 8);
    let tool = host.bind(
        super::with_agent_face(
            compact_tool(&host.cwd, &model, Arc::clone(&results)),
            dir.path(),
        )
        .await,
    );
    let receipt = tool
        .invoke(
            serde_json::json!({
                "subagent_type": "compact-agent",
                "prompt": "big work",
            }),
            host.context(&[]),
        )
        .await
        .expect("后台启动应成功");
    assert!(receipt.contains("Background task"), "{receipt}");
    let completed = host.wait_background_completion().await;
    assert!(completed.success, "子代理应成功完成：{}", completed.output);
    let child_id = completed
        .child_thread_id
        .clone()
        .expect("后台结果应携带 child_thread_id");

    let events = wait_for_compact_events(&bridge, Duration::from_secs(10)).await;
    assert_compact_events(&events, &child_id);
    assert!(summary.call_count() >= 1, "compact_llm 必须实际生成摘要");

    let config = CompactConfig::default();
    let requests = model.requests();
    assert_requests_compacted(&requests, &config, WORK_WINDOW, "RESULT-7 ");

    let persisted: Vec<String> = active_messages(&host, &child_id, false)
        .await
        .iter()
        .map(BaseMessage::content)
        .collect();
    assert!(
        persisted
            .iter()
            .any(|content| content.contains("COMPACT_SUMMARY")),
        "持久化历史必须包含压缩摘要: {persisted:?}"
    );
    assert!(
        !persisted
            .iter()
            .any(|content| content.contains("RESULT-0 ")),
        "活跃前缀必须已被摘要替换: {persisted:?}"
    );
    assert!(
        persisted
            .iter()
            .any(|content| content.contains("RESULT-7 ")),
        "保留尾部必须保留最新工具结果: {persisted:?}"
    );
}

#[tokio::test]
async fn resumed_subagent_still_compacts_with_inherited_policy() {
    let dir = tempfile::tempdir().unwrap();
    write_agent_def(dir.path(), "compact-agent");
    let bridge = Arc::new(RecordingBridge {
        observes: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let summary = SummaryModel::new();
    let host = compact_host(
        dir.path(),
        "fixture-subagent-compact-resume",
        WORK_WINDOW,
        Arc::clone(&summary) as Arc<dyn Model>,
        Arc::clone(&bridge),
    )
    .await;

    // 第一次 spawn：快速完成，不产生压缩。
    let first_tool = host.bind(
        super::with_agent_face(
            SubAgentTool::new(
                Arc::new(vec![]),
                None,
                Arc::new(|_: Option<&str>| {
                    crate::subagent::test_support::fixture_source(
                        Arc::new(super::EchoLLM),
                        "fixture-scripted",
                    )
                }),
                host.cwd.clone(),
            )
            .with_system_builder(Arc::new(|_, _, _, _| "compact-child-identity".into())),
            dir.path(),
        )
        .await,
    );
    let receipt = first_tool
        .invoke(
            serde_json::json!({
                "subagent_type": "compact-agent",
                "prompt": "quick task",
            }),
            host.context(&[]),
        )
        .await
        .expect("首次后台启动应成功");
    assert!(receipt.contains("Background task"), "{receipt}");
    let completed = host.wait_background_completion().await;
    assert!(completed.success, "首次执行应成功：{}", completed.output);
    let child_id = completed
        .child_thread_id
        .clone()
        .expect("后台结果应携带 child_thread_id");

    // 第二次 resume：恢复后的子线程仍须启用自动压缩。
    let results = Arc::new(AtomicUsize::new(0));
    let model = ScriptedCompactModel::new(None, 8);
    let resume_tool = host.bind(
        super::with_agent_face(
            compact_tool(&host.cwd, &model, Arc::clone(&results)),
            dir.path(),
        )
        .await,
    );
    let receipt = resume_tool
        .invoke(
            serde_json::json!({
                "resume_thread_id": child_id.clone(),
                "prompt": "resume big work",
            }),
            host.context(&[]),
        )
        .await
        .expect("非 active 恢复应启动后台执行");
    assert!(receipt.contains("action: resume"), "{receipt}");
    let completed = host.wait_background_completion().await;
    assert!(completed.success, "恢复执行应成功：{}", completed.output);

    let events = wait_for_compact_events(&bridge, Duration::from_secs(10)).await;
    assert_compact_events(&events, &child_id);
    let config = CompactConfig::default();
    let requests = model.requests();
    assert_requests_compacted(&requests, &config, WORK_WINDOW, "RESULT-7 ");

    let persisted: Vec<String> = active_messages(&host, &child_id, false)
        .await
        .iter()
        .map(BaseMessage::content)
        .collect();
    assert!(
        persisted
            .iter()
            .any(|content| content.contains("COMPACT_SUMMARY")),
        "恢复后的持久化历史必须包含压缩摘要: {persisted:?}"
    );
    assert!(
        !persisted
            .iter()
            .any(|content| content.contains("RESULT-0 ")),
        "恢复后的活跃前缀必须被摘要替换: {persisted:?}"
    );
}

#[tokio::test]
async fn forked_subagent_compacts_own_tail_without_touching_ancestor() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = Arc::new(RecordingBridge {
        observes: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let summary = SummaryModel::new();
    let host = compact_host(
        dir.path(),
        "fixture-subagent-compact-fork",
        WORK_WINDOW,
        Arc::clone(&summary) as Arc<dyn Model>,
        Arc::clone(&bridge),
    )
    .await;
    let ancestor = vec![
        BaseMessage::human("ancestor question"),
        BaseMessage::ai("ancestor answer"),
    ];
    let ancestor_ids: Vec<_> = ancestor.iter().map(BaseMessage::id).collect();

    let results = Arc::new(AtomicUsize::new(0));
    let model = ScriptedCompactModel::new(Some(WORK_WINDOW), 8);
    let tool = host.bind(compact_tool(&host.cwd, &model, Arc::clone(&results)));
    let receipt = tool
        .invoke(
            serde_json::json!({
                "fork": true,
                "prompt": "fork work",
            }),
            host.context(&ancestor),
        )
        .await
        .expect("fork 后台启动应成功");
    assert!(receipt.contains("Background task"), "{receipt}");
    let completed = host.wait_background_completion().await;
    assert!(
        completed.success,
        "fork 子代理应成功完成：{}",
        completed.output
    );
    let child_id = completed
        .child_thread_id
        .clone()
        .expect("后台结果应携带 child_thread_id");

    let events = wait_for_compact_events(&bridge, Duration::from_secs(10)).await;
    assert_compact_events(&events, &child_id);

    let config = CompactConfig::default();
    let requests = model.requests();
    assert_requests_compacted(&requests, &config, WORK_WINDOW, "RESULT-7 ");

    let snapshot = host
        .fixture
        .facade()
        .load_session_snapshot(&child_id)
        .await
        .unwrap();
    let inherited: Vec<_> = snapshot
        .inherited
        .payloads
        .iter()
        .filter_map(|payload| payload.as_message())
        .collect();
    assert_eq!(
        inherited.len(),
        ancestor.len(),
        "ancestor 区条目数必须保持不变"
    );
    for (actual, expected) in inherited.iter().zip(ancestor.iter()) {
        assert_eq!(actual.id(), expected.id(), "ancestor 消息身份必须保持不变");
        assert_eq!(
            actual.content(),
            expected.content(),
            "ancestor 正文必须保持不变"
        );
    }
    assert_eq!(ancestor_ids.len(), inherited.len());

    let own: Vec<String> = active_messages(&host, &child_id, false)
        .await
        .iter()
        .map(BaseMessage::content)
        .collect();
    assert!(
        own.iter()
            .any(|content| content.contains("COMPACT_SUMMARY")),
        "fork 自有区必须写入压缩摘要: {own:?}"
    );
    assert!(
        !own.iter().any(|content| content.contains("RESULT-0 ")),
        "fork 自有区早期前缀必须被压缩: {own:?}"
    );
    assert!(
        own.iter().any(|content| content.contains("RESULT-7 ")),
        "fork 自有区必须保留最新工具结果: {own:?}"
    );
}

#[tokio::test]
async fn spawn_and_resume_config_inherit_host_compact_policy() {
    let dir = tempfile::tempdir().unwrap();
    let bridge = Arc::new(RecordingBridge {
        observes: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let summary = SummaryModel::new();
    let host = compact_host(
        dir.path(),
        "fixture-subagent-compact-config",
        WORK_WINDOW,
        Arc::clone(&summary) as Arc<dyn Model>,
        Arc::clone(&bridge),
    )
    .await;
    let results = Arc::new(AtomicUsize::new(0));
    let tool = host.bind(compact_tool(
        &host.cwd,
        &ScriptedCompactModel::new(None, 0),
        results,
    ));
    let surface_config = host
        .parent_session_host()
        .expect("父会话应有 host")
        .compact_config
        .clone()
        .expect("父 host 应携带 compact_config");

    let windowed_llm = || {
        SubagentLlmSource::model(
            Arc::new(ScriptedCompactModel::new(Some(1_234), 0)) as Arc<dyn Model>,
            "windowed-child",
        )
    };
    let spawn_config = tool.spawn_config_base(
        "compact-agent".into(),
        "task".into(),
        vec![],
        peri_agent::session::subagent::SubagentCancelPolicy::Cascade,
        4,
        None,
        windowed_llm(),
        vec![],
        Arc::new(|_| true),
        Some("identity".into()),
        vec![],
        host.cwd.clone(),
        None,
    );
    assert_eq!(
        spawn_config.compact_config.as_ref(),
        Some(&surface_config),
        "spawn 必须继承宿主 compact_config"
    );
    let budget = spawn_config
        .context_budget
        .as_ref()
        .expect("spawn 必须构造 context_budget");
    assert_eq!(budget.context_window, 1_234, "子模型窗口必须优先于父窗口");
    assert_eq!(
        budget.async_compact_threshold, surface_config.async_compact_threshold,
        "预算阈值必须与配置同源"
    );
    assert!(
        spawn_config.compact_llm.is_some(),
        "spawn 必须提供摘要模型 compact_llm"
    );

    let fallback_llm = || {
        SubagentLlmSource::model(
            Arc::new(ScriptedCompactModel::new(None, 0)) as Arc<dyn Model>,
            "windowless-child",
        )
    };
    let fallback_spawn = tool.spawn_config_base(
        "compact-agent".into(),
        "task".into(),
        vec![],
        peri_agent::session::subagent::SubagentCancelPolicy::Cascade,
        4,
        None,
        fallback_llm(),
        vec![],
        Arc::new(|_| true),
        Some("identity".into()),
        vec![],
        host.cwd.clone(),
        None,
    );
    assert_eq!(
        fallback_spawn
            .context_budget
            .as_ref()
            .map(|budget| budget.context_window),
        Some(WORK_WINDOW),
        "子模型窗口未知时必须回退父 effective_context_window"
    );
    assert!(fallback_spawn.compact_llm.is_some());

    let resume_config = tool.resume_config_base(
        uuid::Uuid::now_v7().to_string(),
        Some("continue".into()),
        4,
        windowed_llm(),
        vec![],
        Arc::new(|_| true),
        host.fixture.facade(),
        host.cwd.clone(),
        None,
    );
    assert_eq!(
        resume_config.compact_config.as_ref(),
        Some(&surface_config),
        "resume 必须继承宿主 compact_config"
    );
    let resume_budget = resume_config
        .context_budget
        .as_ref()
        .expect("resume 必须构造 context_budget");
    assert_eq!(resume_budget.context_window, 1_234);
    assert_eq!(
        resume_budget.async_compact_threshold,
        surface_config.async_compact_threshold
    );
    assert!(
        resume_config.compact_llm.is_some(),
        "resume 必须提供摘要模型 compact_llm"
    );
}

#[tokio::test]
async fn nested_subagent_inherits_child_session_compact_policy() {
    let dir = tempfile::tempdir().unwrap();
    write_agent_def(dir.path(), "compact-agent");
    let bridge = Arc::new(RecordingBridge {
        observes: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let summary = SummaryModel::new();
    let host = compact_host(
        dir.path(),
        "fixture-subagent-compact-nested",
        WORK_WINDOW,
        Arc::clone(&summary) as Arc<dyn Model>,
        Arc::clone(&bridge),
    )
    .await;

    // 父会话 spawn 一个子代理（模型窗口未知 → 子 session 记录父窗口回退值）。
    let child_tool = host.bind(
        SubAgentTool::new(
            Arc::new(vec![]),
            None,
            Arc::new(|_: Option<&str>| {
                crate::subagent::test_support::fixture_source(
                    Arc::new(super::EchoLLM),
                    "fixture-scripted",
                )
            }),
            host.cwd.clone(),
        )
        .with_system_builder(Arc::new(|_, _, _, _| "compact-child-identity".into())),
    );
    let llm = (child_tool.llm_factory)(None);
    let config = child_tool.spawn_config_base(
        "child".into(),
        "hello".into(),
        vec![],
        peri_agent::session::subagent::SubagentCancelPolicy::Cascade,
        4,
        None,
        llm,
        vec![],
        Arc::new(|_| true),
        Some("child-identity".into()),
        vec![],
        host.cwd.clone(),
        None,
    );
    let spawned = child_tool.spawn(config).await.expect("子代理 spawn 应成功");
    let child_host = spawned
        .session
        .subagent_host()
        .expect("子 session 应挂载 host");
    assert!(
        child_host.compact_config.is_some(),
        "子 session host 必须携带 compact_config（嵌套传播）"
    );
    assert_eq!(
        child_host.context_window,
        Some(WORK_WINDOW),
        "子 session host 携带自己的有效窗口"
    );
    assert!(
        child_host.compact_llm.is_some(),
        "子 session host 必须携带摘要模型"
    );
    let completed = host.wait_background_completion().await;
    assert!(completed.success, "子代理应成功完成：{}", completed.output);

    // 孙代理：从子 session host 继承配置；模型窗口优先，未知回退子会话窗口。
    let grandchild_model = ScriptedCompactModel::new(Some(2_500), 0);
    let grandchild_llm = SubagentLlmSource::model(
        Arc::new(grandchild_model) as Arc<dyn Model>,
        "grandchild-windowed",
    );
    let grandchild_tool = SubAgentTool::new(
        Arc::new(vec![]),
        None,
        Arc::new(|_: Option<&str>| {
            crate::subagent::test_support::fixture_source(
                Arc::new(super::EchoLLM),
                "fixture-scripted",
            )
        }),
        host.cwd.clone(),
    )
    .with_parent_session(spawned.session.clone());
    let grandchild_config = grandchild_tool.spawn_config_base(
        "grandchild".into(),
        "nested".into(),
        vec![],
        peri_agent::session::subagent::SubagentCancelPolicy::Cascade,
        4,
        None,
        grandchild_llm,
        vec![],
        Arc::new(|_| true),
        Some("grandchild-identity".into()),
        vec![],
        host.cwd.clone(),
        None,
    );
    assert!(
        grandchild_config.compact_config.is_some(),
        "孙代理必须继承 compact_config"
    );
    assert_eq!(
        grandchild_config
            .context_budget
            .as_ref()
            .map(|budget| budget.context_window),
        Some(2_500),
        "孙代理模型窗口优先"
    );
    assert!(grandchild_config.compact_llm.is_some());

    let fallback_llm = SubagentLlmSource::model(
        Arc::new(ScriptedCompactModel::new(None, 0)) as Arc<dyn Model>,
        "grandchild-windowless",
    );
    let fallback_config = grandchild_tool.spawn_config_base(
        "grandchild".into(),
        "nested".into(),
        vec![],
        peri_agent::session::subagent::SubagentCancelPolicy::Cascade,
        4,
        None,
        fallback_llm,
        vec![],
        Arc::new(|_| true),
        Some("grandchild-identity".into()),
        vec![],
        host.cwd.clone(),
        None,
    );
    assert_eq!(
        fallback_config
            .context_budget
            .as_ref()
            .map(|budget| budget.context_window),
        Some(WORK_WINDOW),
        "孙代理模型窗口未知时回退子会话窗口"
    );
}

#[tokio::test]
async fn child_model_default_window_overrides_parent_small_window() {
    const PARENT_WINDOW: u32 = 64_000;
    const CHILD_DEFAULT_WINDOW: u32 = 200_000;
    let dir = tempfile::tempdir().unwrap();
    write_agent_def(dir.path(), "compact-agent");
    let bridge = Arc::new(RecordingBridge {
        observes: Arc::new(std::sync::Mutex::new(Vec::new())),
    });
    let summary = SummaryModel::new();
    let host = compact_host(
        dir.path(),
        "fixture-subagent-child-window",
        PARENT_WINDOW,
        Arc::clone(&summary) as Arc<dyn Model>,
        Arc::clone(&bridge),
    )
    .await;
    let results = Arc::new(AtomicUsize::new(0));
    // 子模型 profile 未配置 contextWindow 时解析为 200k；父会话配置 64k。
    let model = ScriptedCompactModel::new(Some(CHILD_DEFAULT_WINDOW), 0);
    let tool = host.bind(
        super::with_agent_face(
            compact_tool(&host.cwd, &model, Arc::clone(&results)),
            dir.path(),
        )
        .await,
    );
    let prompt = "x".repeat(412_000); // ≈103k tokens：超过父 64k 阈值，但低于子 200k 阈值
    let receipt = tool
        .invoke(
            serde_json::json!({
                "subagent_type": "compact-agent",
                "prompt": prompt,
            }),
            host.context(&[]),
        )
        .await
        .expect("后台启动应成功");
    assert!(receipt.contains("Background task"), "{receipt}");
    let completed = host.wait_background_completion().await;
    assert!(completed.success, "子代理应成功完成：{}", completed.output);
    assert_eq!(
        summary.call_count(),
        0,
        "103k tokens under the child model's 200k window must not trigger compaction"
    );
    let events = bridge.observes.lock().unwrap().clone();
    assert!(
        !events.iter().any(|event| matches!(
            event,
            ObserveEvent::CompactScheduled { .. }
                | ObserveEvent::CompactStarted { .. }
                | ObserveEvent::MessagesCompacted { .. }
        )),
        "父 64k 窗口不得误用于子代理压缩触发: {events:?}"
    );
    assert_eq!(model.requests().len(), 1);
    let request = serde_json::to_string(&model.requests()[0]).unwrap();
    assert!(
        request.len() > 400_000,
        "request must carry the ~103k-token prompt so the check is meaningful"
    );
}
