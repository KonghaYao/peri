//! Build the standalone factory and the host-bound, session-local capability router.
use std::{
    collections::{BTreeSet, HashMap},
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
};

use peri_acp_types::builtin_mcp::{
    v5::{capability as find_capability, BuiltinCapability},
    BUILTIN_V5_CAPABILITIES, BUILTIN_V5_CAPABILITIES_ENV,
};
use peri_mcp_workspace::WorkspaceMcpServer;

use super::super::context::BuiltinInstanceContext;
use super::super::dispatch::{builtin_server_handler_with_env, BuiltinServerHandler};
use super::super::standalone::StandaloneFactory;
use super::{BuiltinRouter, CapabilityHandler, RouterBuildError, RouterEntry, TaskRoutes};
use crate::mcp::upstream_proxy::UpstreamProxy;

fn capability_dependencies_ready(
    capability: &'static BuiltinCapability,
    enabled: &BTreeSet<&'static str>,
) -> Result<(), RouterBuildError> {
    for dependency in capability.dependencies {
        if !enabled.contains(dependency) {
            return Err(RouterBuildError::DependencyDisabled {
                capability: capability.name,
                dependency,
            });
        }
    }
    Ok(())
}

/// 声明顺序的启用能力集；未知名字是加载期 typed error。
fn selected_capabilities(
    enabled: &[String],
) -> Result<Vec<&'static BuiltinCapability>, RouterBuildError> {
    let mut requested = BTreeSet::new();
    for name in enabled {
        let capability = find_capability(name)
            .ok_or_else(|| RouterBuildError::UnknownCapability { name: name.clone() })?;
        requested.insert(capability.name);
    }
    if requested.is_empty() {
        return Err(RouterBuildError::NoCapabilities { degraded: vec![] });
    }
    for capability in BUILTIN_V5_CAPABILITIES {
        if requested.contains(capability.name) {
            capability_dependencies_ready(capability, &requested)?;
        }
    }
    Ok(BUILTIN_V5_CAPABILITIES
        .iter()
        .filter(|capability| requested.contains(capability.name))
        .collect())
}

/// 能力装配源：in-process handler 工厂或上游代理。
enum SelectionSource {
    Builtin(Box<StandaloneFactory>),
    Upstream(UpstreamProxy),
    Failed(String),
}

struct Selection {
    declared: &'static BuiltinCapability,
    source: SelectionSource,
}

/// 会话级 router 模板：共享 handler 工厂（workspace/monitor 任务表、cron tick），
/// 每个会话通过 [`Self::create`] 建立独立 router 状态。
pub(crate) struct RouterTemplate {
    selections: Vec<Selection>,
    disabled: Vec<&'static str>,
    workspace: Option<WorkspaceMcpServer>,
}

impl RouterTemplate {
    /// 由能力开关构建 in-process 能力集；单能力初始化失败只降级该能力。
    pub(crate) fn new(
        enabled: &[String],
        workspace: PathBuf,
        confined: bool,
    ) -> Result<Self, RouterBuildError> {
        Self::build(enabled, workspace, None, confined)
    }

    /// 宿主路径的能力集：配置标记 ∩ 会话关闭集；缺失标记时退回全部能力。
    pub(crate) fn host_capabilities(
        env: &HashMap<String, String>,
        closed: &BTreeSet<String>,
    ) -> Vec<String> {
        let closed_capabilities =
            peri_acp_types::builtin_mcp::closed_capability_names(closed.iter().map(String::as_str));
        let configured = env
            .get(BUILTIN_V5_CAPABILITIES_ENV)
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(|| {
                super::super::enabled_capabilities(closed)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            });
        configured
            .into_iter()
            .filter(|name| {
                find_capability(name)
                    .is_none_or(|capability| !closed_capabilities.contains(capability.name))
            })
            .collect()
    }

    /// workspace 能力改由上游代理提供（Sandbox MCP descriptor 路径）。
    /// 宿主装配接入前只由 router 测试消费。
    #[allow(dead_code)]
    pub(crate) fn with_workspace_upstream(
        enabled: &[String],
        workspace: PathBuf,
        proxy: UpstreamProxy,
    ) -> Result<Self, RouterBuildError> {
        Self::build(enabled, workspace, Some(proxy), false)
    }

    fn build(
        enabled: &[String],
        workspace: PathBuf,
        workspace_proxy: Option<UpstreamProxy>,
        confined: bool,
    ) -> Result<Self, RouterBuildError> {
        // Standalone transports never receive a session binding or consumer credentials.
        let selected = selected_capabilities(enabled)?;
        let selected: Vec<_> = selected
            .into_iter()
            .filter(|capability| capability.name != "board")
            .collect();
        let requested: BTreeSet<&'static str> =
            selected.iter().map(|capability| capability.name).collect();
        let mut selections = Vec::with_capacity(selected.len());
        let mut workspace_handle = None;
        for declared in selected {
            let source = if declared.name == "workspace" {
                match &workspace_proxy {
                    Some(proxy) => SelectionSource::Upstream(proxy.clone()),
                    None => match build_factory(declared, &workspace, confined) {
                        Ok(factory) => {
                            workspace_handle = factory.workspace_handle();
                            SelectionSource::Builtin(Box::new(factory))
                        }
                        Err(reason) => {
                            degrade(declared, &reason);
                            SelectionSource::Failed(reason)
                        }
                    },
                }
            } else {
                match build_factory(declared, &workspace, confined) {
                    Ok(factory) => SelectionSource::Builtin(Box::new(factory)),
                    Err(reason) => {
                        degrade(declared, &reason);
                        SelectionSource::Failed(reason)
                    }
                }
            };
            selections.push(Selection { declared, source });
        }
        let disabled = BUILTIN_V5_CAPABILITIES
            .iter()
            .filter(|capability| !requested.contains(capability.name))
            .map(|capability| capability.name)
            .collect();
        Ok(Self {
            selections,
            disabled,
            workspace: workspace_handle,
        })
    }

    /// 会话 handler；全部能力不可用时 fail-closed。
    pub(crate) fn create(&self) -> Result<BuiltinRouter, RouterBuildError> {
        self.create_with_workspace().map(|(router, _)| router)
    }

    /// 会话 handler 与 workspace shell 任务句柄。
    ///
    /// 宿主 transport 的监督者需要在关闭时收敛 workspace shell 任务；句柄只在
    /// workspace 能力真的装配成功时存在。
    pub(crate) fn create_with_workspace(
        &self,
    ) -> Result<
        (
            BuiltinRouter,
            Option<peri_mcp_workspace::WorkspaceMcpServer>,
        ),
        RouterBuildError,
    > {
        let mut entries = Vec::new();
        let mut degraded: Vec<(&'static str, String)> = Vec::new();
        let workspace_handle = self.workspace.clone();
        for selection in &self.selections {
            match &selection.source {
                SelectionSource::Builtin(factory) => match create_handler(factory) {
                    Ok(handler) => entries.push(RouterEntry {
                        declared: selection.declared,
                        handler: CapabilityHandler::InProcess(Box::new(handler)),
                    }),
                    Err(reason) => {
                        degrade(selection.declared, &reason);
                        degraded.push((selection.declared.name, reason));
                    }
                },
                SelectionSource::Upstream(proxy) => entries.push(RouterEntry {
                    declared: selection.declared,
                    handler: CapabilityHandler::Upstream(proxy.clone()),
                }),
                SelectionSource::Failed(reason) => {
                    degraded.push((selection.declared.name, reason.clone()));
                }
            }
        }
        let degraded_reasons: Vec<String> = degraded
            .iter()
            .map(|(name, reason)| format!("{name}: {reason}"))
            .collect();
        if entries.len() + degraded.len() != self.selections.len() {
            // 不可达：每个 selection 恰好落入 entries 或 degraded。
            return Err(RouterBuildError::NoCapabilities {
                degraded: degraded_reasons,
            });
        }
        if !entries.iter().any(RouterEntry::is_ready) {
            return Err(RouterBuildError::NoCapabilities {
                degraded: degraded_reasons,
            });
        }
        if !degraded.is_empty() {
            tracing::warn!(
                degraded = %degraded_reasons.join(", "),
                "builtin capability router started with degraded capabilities"
            );
        }
        Ok((
            BuiltinRouter {
                entries,
                disabled: self.disabled.clone(),
                degraded,
                tasks: TaskRoutes::default(),
            },
            workspace_handle,
        ))
    }

    /// workspace shell 任务清理句柄（跨会话共享）。
    pub(crate) fn workspace_handle(&self) -> Option<WorkspaceMcpServer> {
        self.workspace.clone()
    }
}

/// 宿主会话的单出口装配：从已注入的实例上下文构造每个能力的 in-process handler。
///
/// 与 standalone 模板的区别：不需要跨连接复用工厂；每次 transport spawn 构造一套
/// handler（与迁移期逐实例 spawn 的会话语义一致）。单能力构造失败只降级自己，
/// 全部失败返回 [`RouterBuildError::NoCapabilities`]（fail-closed）。
pub(crate) fn build_host_router(
    context: &BuiltinInstanceContext,
    env: &HashMap<String, String>,
) -> Result<
    (
        BuiltinRouter,
        Option<peri_mcp_workspace::WorkspaceMcpServer>,
    ),
    RouterBuildError,
> {
    let mut enabled = RouterTemplate::host_capabilities(env, &context.closed);
    if !context.instance_input_ready("board") {
        enabled.retain(|name| name != "board");
    }
    let selected = selected_capabilities(&enabled)?;
    let requested: BTreeSet<&'static str> =
        selected.iter().map(|capability| capability.name).collect();
    let mut entries = Vec::new();
    let mut degraded: Vec<(&'static str, String)> = Vec::new();
    let mut workspace_handle = None;
    for declared in selected {
        let instance = declared.legacy_instance;
        match catch_build(declared.name, || {
            builtin_server_handler_with_env(instance, context, env)
                .ok_or_else(|| format!("handler not wired for capability {instance}"))
        }) {
            Ok(handler) => {
                if let BuiltinServerHandler::Workspace(server) = &handler {
                    workspace_handle = Some(server.clone());
                }
                entries.push(RouterEntry {
                    declared,
                    handler: CapabilityHandler::InProcess(Box::new(handler)),
                });
            }
            Err(reason) => {
                degrade(declared, &reason);
                degraded.push((declared.name, reason));
            }
        }
    }
    let degraded_reasons: Vec<String> = degraded
        .iter()
        .map(|(name, reason)| format!("{name}: {reason}"))
        .collect();
    if !entries.iter().any(RouterEntry::is_ready) {
        return Err(RouterBuildError::NoCapabilities {
            degraded: degraded_reasons,
        });
    }
    if !degraded.is_empty() {
        tracing::warn!(
            degraded = %degraded_reasons.join(", "),
            "builtin capability router started with degraded capabilities"
        );
    }
    let disabled = BUILTIN_V5_CAPABILITIES
        .iter()
        .filter(|capability| !requested.contains(capability.name))
        .map(|capability| capability.name)
        .collect();
    Ok((
        BuiltinRouter {
            entries,
            disabled,
            degraded,
            tasks: TaskRoutes::default(),
        },
        workspace_handle,
    ))
}

fn build_factory(
    declared: &'static BuiltinCapability,
    workspace: &Path,
    confined: bool,
) -> Result<StandaloneFactory, String> {
    catch_build(declared.name, || {
        StandaloneFactory::try_new(declared.legacy_instance, workspace.to_path_buf(), confined)
            .map_err(|error| error.to_string())
    })
}

fn create_handler(factory: &StandaloneFactory) -> Result<BuiltinServerHandler, String> {
    catch_build("builtin handler", || {
        factory.create().map_err(|error| error.to_string())
    })
}

/// 初始化 panic 在 router 边界收敛为能力降级，不终止进程。
fn catch_build<T>(
    capability: &str,
    build: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    match std::panic::catch_unwind(AssertUnwindSafe(build)) {
        Ok(result) => result,
        Err(_) => {
            tracing::error!(
                capability,
                "builtin capability panicked during initialization"
            );
            Err("panicked during initialization".to_owned())
        }
    }
}

fn degrade(capability: &BuiltinCapability, reason: &str) {
    tracing::warn!(
        capability = capability.name,
        reason,
        "builtin capability degraded"
    );
}
