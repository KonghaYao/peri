//! Shared Agent executor assembly for Workflow and Board. Workflow alone
//! owns its progress stream and script runtime. Board execution inherits
//! the session's approval broker and the same live permission mode.

use std::sync::Arc;

use parking_lot::RwLock;
use peri_acp_types::agents::AgentOverrides;
use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::ports::AgentCatalogPort;
use peri_acp_types::runtime::UnstampedEvent;
use peri_acp_types::workflow::AgentExecutor;
use peri_acp_types::workflow::ProgressEvent;
use peri_agent::agent::profile::ExecutionProfile;
use peri_agent::agent::workflow;
use peri_agent::agent::workflow::WorkflowAgentContext;
use peri_agent::agent::workflow::WorkflowAgentPromptBuilder;
use peri_agent::agent::workflow::WorkflowModel;
use peri_agent::agent::workflow::WorkflowModelFactory;
use peri_agent::agent::workflow::WorkflowPublishHook;
use peri_agent::agent::workflow::WorkflowSystemPromptFallback;
use peri_agent::session::exec::executor_helpers::ForwarderLauncherFn;

use crate::provider::{LlmProvider, PeriConfig};
use crate::session::executor::FrozenSessionData;

/// 模型工厂构造：provider / peri_config 投影。
///
/// provider 经 `Arc<RwLock<>>` 共享——provider/model 切换后自动感知，无需
/// 重建 executor（与迁移前 `WorkflowAgentContext.provider` 语义一致）；
/// retry observer 由执行体按 run 传入（重试观测翻译为 LlmRetrying 交给
/// 本 run handler）。
///
/// 池化分支（迁移前 `ctx.agent_pool`）：未文档化契约——与主 builder 的
/// `ctx.pool` 必须是同一 `Arc<Mutex<AgentPool>>`，池化模型烘焙的 observer
/// 才会与主链路共享同一转发器；迁移前 4 处入口均传 `agent_pool: None`
/// （死路径）。若未来接线，池化烘焙在本工厂内实现。
pub(crate) fn build_model_factory(
    provider: &Arc<RwLock<LlmProvider>>,
    peri_config: &RwLock<PeriConfig>,
    transport_route: Option<peri_acp_types::model::ModelTransportRoute>,
) -> WorkflowModelFactory {
    let provider = Arc::clone(provider);
    let peri_config = Arc::new(peri_config.read().clone());
    Arc::new(
        move |model: Option<&str>, max_tokens: Option<u32>, observer| {
            // 合并 provider 读取为一次（display/model 同源，避免中间切换导致
            // 不一致——与迁移前 execute() 块作用域语义一致）。如 workflow 脚本
            // 指定了 model 参数：
            //   1) 有 PeriConfig → 尝试 alias 解析（haiku/sonnet/opus → 真实模型名）
            //   2) 解析失败或无 PeriConfig → 替换 provider 的 model name 按字面量使用
            // `tier` 仅在 alias 解析成功时有值（请求参数即档位名）。
            let (effective, tier) = {
                let provider_read = provider.read();
                match model {
                    Some(m) => match LlmProvider::from_config_for_alias(&peri_config, m) {
                        Some(p) => (p, Some(m.to_string())),
                        None => (provider_read.with_model_name(m.to_string()), None),
                    },
                    None => (provider_read.clone(), None),
                }
            };
            // `maxTokens` 是单次 workflow agent 调用的输出上限；提供时覆盖 profile，
            // 未提供时保留 profile/provider 的默认值。
            let effective = max_tokens
                .map(|max_tokens| effective.with_max_tokens(max_tokens))
                .unwrap_or(effective);
            let model_name = effective.model_name().to_string();
            WorkflowModel {
                model: Arc::from(
                    effective
                        .with_retry_observer(Some(observer))
                        .into_model_with_transport_route(transport_route.clone()),
                ),
                model_name,
                tier,
            }
        },
    )
}

/// EventBus forwarder 启动器构造（workflow 专用：bridge = None——workflow 的
/// Langfuse 处理在外部事件旁路处理器，与迁移前 `spawn_eventbus_forwarder`
/// 调用点一致；biased select 顺序不变量单点保持在 `crate::event`）。
pub(crate) fn build_workflow_forwarder_launcher() -> ForwarderLauncherFn {
    Arc::new(|handles, _agent_id, on_event| {
        crate::event::spawn_eventbus_forwarder(handles, on_event, None)
    })
}

/// system prompt fallback 渲染闭包构造（`PromptTemplate` 渲染面；skills 经
/// 注入的 [`AgentCatalogPort`] 访问——与宿主装配点注入的端口实现同一类型）。
///
/// 16_workflow 已删除（C2），workflow agent 渲染与主链共用同一段落来源；
/// `meta_harness` 为冻结期 MetaHarnessState（随调用点从 `FrozenSessionData`
/// 注入，段落覆盖与主会话同源——禁止重读配置，设计 §2.4）。
///
/// H2：段落集合来自 **workflow 链能力事实**（`capabilities`）——workflow 链
/// 没有子代理持有者，审批仅在 broker + permission_mode 齐备（有效模式）时
/// 声明；不再按执行类型硬编码过滤 10_hitl。H3：运行环境只消费冻结快照。
pub(crate) fn build_workflow_system_prompt_fallback(
    agent_catalog: Arc<dyn AgentCatalogPort>,
    meta_harness: peri_acp_types::meta_harness::MetaHarnessState,
    capabilities: peri_acp_types::meta_harness::AssemblyPlan,
    frozen_runtime_env: Option<peri_acp_types::frozen::FrozenRuntimeEnv>,
) -> WorkflowSystemPromptFallback {
    Arc::new(
        move |cwd: &str, frozen_date: Option<&str>, frozen_language: Option<&str>, skill_access| {
            // C2：收集结果 = 能力事实驱动（冻结 disabled 集合 + 冻结语言）。
            let template = crate::session::derived_prompt_template(
                &meta_harness,
                None,
                frozen_language,
                &capabilities,
                skill_access,
            );
            let date = frozen_date.map(str::to_string).unwrap_or_else(|| {
                peri_time::calendar_date(
                    peri_time::now_wall(),
                    peri_time::CalendarConvention::deployment_default(),
                )
                .to_string()
            });
            let env = crate::prompt::PromptEnv::frozen(cwd, &date, frozen_runtime_env.as_ref());
            template.render(&env, agent_catalog.as_ref())
        },
    )
}

/// workflow `agentType` 指定时的 subagent prompt 渲染器。
///
/// 与主链注入的 `system_builder` 使用相同的 PromptTemplate 语义；
/// 16_workflow 已删除（C2），无子面向 feature 差异。
///
/// `meta_harness` 为冻结期 MetaHarnessState（同源注入，见
/// `build_workflow_system_prompt_fallback`）；`capabilities` 为 workflow 链
/// 能力事实（H2，含权限有效模式），`frozen_runtime_env` 为冻结运行环境（H3）。
pub(crate) fn build_workflow_agent_prompt_builder(
    agent_catalog: Arc<dyn AgentCatalogPort>,
    meta_harness: peri_acp_types::meta_harness::MetaHarnessState,
    capabilities: peri_acp_types::meta_harness::AssemblyPlan,
    frozen_runtime_env: Option<peri_acp_types::frozen::FrozenRuntimeEnv>,
) -> WorkflowAgentPromptBuilder {
    Arc::new(
        move |overrides: Option<&AgentOverrides>,
              cwd,
              frozen_date,
              frozen_language,
              skill_access| {
            // C2：收集结果 = 能力事实驱动（冻结 disabled 集合 + overrides +
            // 冻结语言驱动；persona 段内容依赖 overrides，调用期计算）。
            // H2：不再按执行类型硬编码排除 10_hitl——审批有效性由能力事实
            // （PermissionMiddleware 有效模式）决定。
            let template = crate::session::derived_prompt_template(
                &meta_harness,
                overrides,
                frozen_language,
                &capabilities,
                skill_access,
            );
            let date = frozen_date.map(str::to_string).unwrap_or_else(|| {
                peri_time::calendar_date(
                    peri_time::now_wall(),
                    peri_time::CalendarConvention::deployment_default(),
                )
                .to_string()
            });
            let env = crate::prompt::PromptEnv::frozen(cwd, &date, frozen_runtime_env.as_ref());
            template.render(&env, agent_catalog.as_ref())
        },
    )
}

/// workflow agent 链能力事实（H2）：与调用点实际注入的 broker / permission_mode
/// 及冻结 disabled 集合同源（`build_workflow_middlewares` 的条件镜像，parity
/// 测试锁定）。审批能力只在对应宿主提供 broker 和 permission mode 时声明。
pub(crate) fn workflow_capabilities(
    disabled: &std::collections::HashSet<String>,
    broker_present: bool,
    permission_mode_present: bool,
) -> peri_acp_types::meta_harness::AssemblyPlan {
    peri_acp_types::meta_harness::AssemblyPlan::new(
        disabled,
        peri_acp_types::meta_harness::ExecutionProfile::Workflow {
            broker: broker_present,
            permission_mode: permission_mode_present,
        },
    )
}

/// 按 workflow 能力事实投影冻结输入后的 system prompt（H2 生产路径共用）。
///
/// 生产不直接复制主会话冻结 prompt（其中包含 workflow 链不具备的审批 / 提问 /
/// 子代理声明），而是用同一份冻结输入（日期 / 语言 / 运行环境 / MetaHarness /
/// 基础段）按 workflow 能力投影重建；运行环境消费冻结快照（H3）。
pub(crate) fn project_workflow_system_prompt(
    frozen_data: &FrozenSessionData,
    capabilities: &peri_acp_types::meta_harness::AssemblyPlan,
    agent_catalog: &dyn AgentCatalogPort,
    cwd: &str,
) -> String {
    let collected = crate::session::build_collected_sections_for_plan(
        None,
        frozen_data.language(),
        capabilities,
    );
    let template = crate::prompt::PromptTemplate::new(frozen_data.meta_harness(), &collected);
    let env = crate::prompt::PromptEnv::frozen(cwd, frozen_data.date(), frozen_data.runtime_env());
    template.render(&env, agent_catalog)
}

/// Workflow/Board 执行器把事件发布到父会话控制面的适配器。
///
/// 只有 Board contractor 需要把隐藏子会话的 Started/Stopped 与流式事件
/// 送回主会话任务面板；普通 Workflow 保持 `None`（零额外事件）。
pub(crate) fn workflow_publish_hook(
    controller: &Arc<peri_controller::Controller>,
    publish_to_parent: bool,
) -> Option<WorkflowPublishHook> {
    publish_to_parent.then(|| {
        let controller = Arc::clone(controller);
        Arc::new(
            move |session_id: &str, source: &UnstampedEvent, event: &ExecutorEvent| {
                controller.publish_event(session_id, source, event.clone());
            },
        ) as WorkflowPublishHook
    })
}

/// Both consumers use the same model and frozen inputs. Passing an approval
/// broker here never enables a disabled Workflow MCP instance.
pub(crate) fn create_session_executor(
    cfg: &super::AcpServerConfig,
    cwd: &str,
    session_id: &str,
    frozen_data: &FrozenSessionData,
    progress_tx: Option<tokio::sync::mpsc::UnboundedSender<ProgressEvent>>,
    broker: Option<Arc<dyn peri_acp_types::interaction::UserInteractionBroker>>,
    profile: ExecutionProfile,
) -> Arc<dyn AgentExecutor> {
    let agent_catalog = Arc::clone(&cfg.agent_catalog);
    let prepared =
        crate::session::prepare_derived_environment(frozen_data, cwd, agent_catalog.as_ref());
    let frozen_data = &prepared;
    let compact_config = super::compact_config::load_compact_config(&cfg.peri_config.read());
    let permission_mode = broker.as_ref().map(|_| Arc::clone(&cfg.permission_mode));
    let workflow_capabilities = workflow_capabilities(
        &frozen_data.meta_harness().disabled_middlewares,
        broker.is_some(),
        permission_mode.is_some(),
    );
    // H2：生产传入的 system prompt 必须是**按 workflow 能力投影**后的冻结输入
    // 重建（不是主会话冻结字节的复制——那会把 workflow 链不具备的审批/提问/
    // 子代理声明带给 workflow 模型）。
    let workflow_system_prompt = project_workflow_system_prompt(
        frozen_data,
        &workflow_capabilities,
        agent_catalog.as_ref(),
        cwd,
    );
    workflow::create_executor(WorkflowAgentContext {
        cwd: cwd.to_string(),
        frozen_claude_md: frozen_data.claude_md().map(|s| s.to_string()),
        frozen_claude_local_md: frozen_data.claude_local_md().map(|s| s.to_string()),
        frozen_skill_summary: frozen_data.skill_summary().map(|s| s.to_string()),
        // W4b（F4/J5）：workflow agent 的技能来源 = 会话级 MCP registry（与主链
        // 同一份）；None = 未装配技能面（如 print/无会话 registry）。
        mcp_skill_registry: cfg.session_manager.mcp_skill_registry_for(session_id),
        session_id: Some(session_id.to_string()),
        session_resources: Some(Arc::clone(&cfg.session_resources)),
        compact_config: Some(compact_config),
        profile,
        // H2：按 workflow 能力投影重建的冻结 prompt（不再复制主冻结 prompt）。
        system_prompt: Some(workflow_system_prompt),
        external_instructions: frozen_data.v2_frozen().external_instructions.clone(),
        environment_prompt: frozen_data.v2_frozen().environment_prompt.clone(),
        legacy_embedded_instructions: frozen_data.v2_frozen().legacy_embedded_instructions,
        broker,
        permission_mode,
        frozen_date: Some(frozen_data.date().to_string()),
        frozen_language: frozen_data.language().map(|s| s.to_string()),
        progress_tx,
        subagent_ctx_builder: None,
        agent_prompt_builder: build_workflow_agent_prompt_builder(
            Arc::clone(&agent_catalog),
            frozen_data.meta_harness().clone(),
            workflow_capabilities,
            frozen_data.runtime_env().cloned(),
        ),
        model_factory: build_model_factory(
            &cfg.provider,
            &cfg.peri_config,
            cfg.model_transport_route.clone(),
        ),
        middleware_factory: Arc::clone(&cfg.workflow_middleware_factory),
        system_prompt_fallback: build_workflow_system_prompt_fallback(
            agent_catalog,
            frozen_data.meta_harness().clone(),
            workflow_capabilities,
            frozen_data.runtime_env().cloned(),
        ),
        forwarder_launcher: build_workflow_forwarder_launcher(),
        // Langfuse 观测：与迁移前一致（调用点均传 None，workflow agent 路径
        // 未启用遥测；注入面预留，未来接线经 LangfuseHooks 构造）。
        langfuse_hooks: None,
        langfuse_event_handler: None,
        // MetaHarness：装配期关闭集合（源自同一冻结数据，与段落覆盖同源——
        // 设计 §2.5，禁止重读配置）。
        meta_harness_disabled: frozen_data.meta_harness().disabled_middlewares.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_model_factory_applies_concrete_model_name() {
        let provider = Arc::new(RwLock::new(LlmProvider::OpenAi {
            api_key: String::new(),
            base_url: "http://localhost".into(),
            model: "parent-model".into(),
            effort: None,
            max_tokens: 1024,
            context_1m: false,
            context_window: 200_000,
            retry_observer: None,
        }));
        let config = RwLock::new(PeriConfig::default());
        let factory = build_model_factory(&provider, &config, None);
        let built = factory(Some("workflow-model"), None, Arc::new(|_| {}));

        assert_eq!(built.model_name, "workflow-model");
        assert_eq!(built.tier, None);
    }

    #[tokio::test]
    async fn workflow_publish_hook_gates_parent_event_publication() {
        let directory = tempfile::tempdir().unwrap();
        let resources = peri_agent::resources::open_session_resources_with(Some(
            directory.path().join("threads.db"),
        ))
        .await
        .unwrap();
        let controller = Arc::new(peri_controller::Controller::new(resources));
        let mut subscription = controller.subscribe();

        assert!(
            workflow_publish_hook(&controller, false).is_none(),
            "workflow 分支不得向父会话发布事件"
        );

        let hook = workflow_publish_hook(&controller, true).expect("board 分支必须启用发布");
        let source = UnstampedEvent::new(
            "turn-1",
            "board-child-7",
            None,
            peri_acp_types::identity::EventDeliveryClass::Critical,
        );
        let origin = peri_acp_types::event::ChildEventStream::new(
            "board-child-7".into(),
            peri_acp_types::session::ExecutionBinding {
                turn_id: peri_acp_types::session::TurnId::new(),
                attempt_id: peri_acp_types::identity::AttemptId::new(),
            },
        );
        let event = ExecutorEvent::SubagentStarted {
            agent_name: "Board #7 · inspector".into(),
            instance_id: "board-child-7".into(),
            is_background: true,
            parent_tool_call_id: None,
        };
        hook("board-parent", &source, &origin.wrap(event));

        let message = subscription
            .try_recv()
            .expect("订阅可读")
            .expect("enabled hook 必须发布事件");
        assert_eq!(message.envelope.session_id, "board-parent");
        let Some(ExecutorEvent::Originated(originated)) = message.event else {
            panic!("发布事件必须保留 child origin 包裹");
        };
        assert_eq!(originated.origin.child_thread_id, "board-child-7");
        assert!(matches!(
            originated.event.as_ref(),
            ExecutorEvent::SubagentStarted {
                agent_name,
                instance_id,
                is_background: true,
                ..
            } if agent_name == "Board #7 · inspector" && instance_id == "board-child-7"
        ));
        assert!(
            subscription.try_recv().expect("订阅可读").is_none(),
            "单次发布不应产生额外事件"
        );
    }

    #[tokio::test]
    async fn board_execution_profile_selects_board_semantics() {
        let directory = tempfile::tempdir().unwrap();
        let resources = peri_agent::resources::open_session_resources_with(Some(
            directory.path().join("threads.db"),
        ))
        .await
        .unwrap();
        let controller = Arc::new(peri_controller::Controller::new(resources));
        let profile = crate::host::board_consumer::execution_profile(&controller);
        assert!(profile.publication.is_some());
        assert_eq!(
            profile.child.admit,
            peri_agent::agent::profile::ChildAdmit::Board
        );
        assert_eq!(profile.output, peri_agent::agent::profile::OutputMode::Raw);
        assert_eq!(
            profile.protocol_tools,
            peri_agent::agent::profile::ProtocolTools::board_submit()
        );
        assert!(profile.cancel.is_none());
        let workflow = ExecutionProfile::default();
        assert!(workflow.publication.is_none());
        assert_eq!(
            workflow.child.admit,
            peri_agent::agent::profile::ChildAdmit::None
        );
        assert_eq!(
            workflow.output,
            peri_agent::agent::profile::OutputMode::Envelope
        );
    }
}
