use super::{
    async_trait, declaration, fmt, hook_state, AgentResult, Arc, BTreeMap, BaseTool, Debug,
    ExecuteExtraTool, Formatter, Middleware, RwLock, SearchExtraTools, StdRwLock, ToolSearchIndex,
    TOOL_INVOKE_NAME, TOOL_SEARCH_NAME,
};

/// ToolSearch 中间件
///
/// 职责：
/// 1. 注册 ToolSearch 和 ToolInvoke 两个元工具
/// 2. 在 before_agent 时注入延迟工具列表到 system prompt
pub struct ToolSearchMiddleware {
    pub(super) tool_search_index: Arc<ToolSearchIndex>,
    pub(super) shared_tools: Arc<RwLock<BTreeMap<String, Arc<dyn BaseTool>>>>,
    /// Cached prompt contribution (populated in before_agent, returned by prompt_contribution).
    pub(super) cached_contribution: Arc<StdRwLock<Option<String>>>,
    /// 当前索引绑定的 deferred snapshot 指纹。
    pub(super) deferred_fingerprint: Arc<StdRwLock<Option<String>>>,
    /// 模式门：true 时 ToolSearch 只投影 `face_allowed` 放行的工具。
    pub(super) face_active: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// 模式激活时生效的工具授权谓词；与 Coordinator 最终视图共用同一实现。
    pub(super) face_allowed: Option<Arc<dyn Fn(&dyn BaseTool) -> bool + Send + Sync>>,
}

impl Debug for ToolSearchMiddleware {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolSearchMiddleware")
            .finish_non_exhaustive()
    }
}

impl ToolSearchMiddleware {
    #[must_use]
    pub fn new(
        tool_search_index: Arc<ToolSearchIndex>,
        shared_tools: Arc<RwLock<BTreeMap<String, Arc<dyn BaseTool>>>>,
    ) -> Self {
        Self {
            tool_search_index,
            shared_tools,
            cached_contribution: Arc::new(StdRwLock::new(None)),
            deferred_fingerprint: Arc::new(StdRwLock::new(None)),
            face_active: None,
            face_allowed: None,
        }
    }

    /// 注入工具面门控：激活时 direct 声明、deferred 索引、ToolInvoke 目标
    /// 都只保留 `allowed` 放行的工具；关闭时恢复完整工具面。
    #[must_use]
    pub fn with_face(
        mut self,
        active: Arc<dyn Fn() -> bool + Send + Sync>,
        allowed: Arc<dyn Fn(&dyn BaseTool) -> bool + Send + Sync>,
    ) -> Self {
        self.face_active = Some(active);
        self.face_allowed = Some(allowed);
        self
    }

    fn face_restricted(&self) -> bool {
        self.face_active.as_ref().is_some_and(|active| active())
    }

    fn face_allows(&self, tool: &dyn BaseTool, restricted: bool) -> bool {
        !restricted
            || self
                .face_allowed
                .as_ref()
                .is_some_and(|allowed| allowed(tool))
    }

    /// 交给 `ExecuteExtraTool` 的最终目标校验；模式关闭时闭包恒真。
    fn target_filter(&self) -> Option<Arc<dyn Fn(&dyn BaseTool) -> bool + Send + Sync>> {
        let active = self.face_active.clone()?;
        Some(match self.face_allowed.clone() {
            Some(allowed) => Arc::new(move |tool| !active() || allowed(tool)),
            // 只有 active 门而缺授权谓词时 fail-closed，不静默放开。
            None => Arc::new(move |_| !active()),
        })
    }

    pub(super) fn deferred_fingerprint(tools: &[Arc<dyn BaseTool>]) -> String {
        serde_json::to_string(
            &tools
                .iter()
                .map(|tool| (tool.name(), tool.description(), tool.parameters()))
                .collect::<Vec<_>>(),
        )
        .expect("tool snapshot fingerprint must serialize")
    }

    pub(super) async fn rebind_catalog(
        &self,
        state: &mut dyn hook_state::CatalogState,
    ) -> AgentResult<()> {
        // 优先读取 v2 每 turn 本地工具视图（stage_builder 构建，含当前链全部
        // 工具）；无本地视图时回退宿主级 shared_tools（v1 / 测试路径）。
        //
        // H5 可见性否决：`visible_to_model()` 是所有模型面投影的统一前置条件，
        // `is_direct()` 只区分 direct/deferred。app-only（`model:false`）工具
        // 保留在底层注册表（App 合法调用路径不变），但不得进入索引、deferred
        // 列表、direct 声明段与元工具描述。
        //
        // 模式门控：激活时 direct 声明、deferred 索引与 resolver map 都只保留
        // 授权谓词放行的工具；不是只过滤某一面。
        let restricted = self.face_restricted();
        let deferred_arcs: Vec<Arc<dyn BaseTool>>;
        let direct_arcs: Vec<Arc<dyn BaseTool>>;
        let request_index = Arc::new(ToolSearchIndex::new());
        {
            let local = state.local_tools();
            let mut guard = match local {
                Some(tools) => tools.write(),
                None => self.shared_tools.write(),
            };
            let direct_names: Vec<String> = guard
                .iter()
                .filter(|(_, tool)| {
                    tool.is_direct()
                        && tool.visible_to_model()
                        && self.face_allows(tool.as_ref(), restricted)
                })
                .map(|(name, _)| name.clone())
                .collect();
            deferred_arcs = guard
                .iter()
                .filter(|(_, tool)| {
                    !tool.is_direct()
                        && tool.visible_to_model()
                        && self.face_allows(tool.as_ref(), restricted)
                })
                .map(|(_, tool)| Arc::clone(tool))
                .collect();
            request_index.build(deferred_arcs.clone());
            if guard.get(TOOL_SEARCH_NAME).is_some_and(|tool| {
                tool.mcp_server_name().is_none() && tool.namespace() == Some("meta")
            }) {
                guard.insert(
                    TOOL_SEARCH_NAME.to_string(),
                    Arc::new(SearchExtraTools::with_direct_tools_face(
                        Arc::clone(&request_index),
                        direct_names.iter().map(String::as_str),
                        restricted,
                    )),
                );
            }
            // ToolInvoke 的内部 map 也只含允许项：即使模型猜到未授权名称，
            // `ExecuteExtraTool::invoke` 也无法解析到目标。
            let request_resolver = Arc::new(RwLock::new(
                guard
                    .iter()
                    .filter(|(_, tool)| self.face_allows(tool.as_ref(), restricted))
                    .map(|(name, tool)| (name.clone(), Arc::clone(tool)))
                    .collect::<BTreeMap<_, _>>(),
            ));
            if guard.get(TOOL_INVOKE_NAME).is_some_and(|tool| {
                tool.mcp_server_name().is_none() && tool.namespace() == Some("meta")
            }) {
                guard.insert(
                    TOOL_INVOKE_NAME.to_string(),
                    Arc::new(
                        ExecuteExtraTool::with_direct_tools_face(
                            request_resolver,
                            direct_names.iter().map(String::as_str),
                            restricted,
                        )
                        .with_target_filter(self.target_filter()),
                    ),
                );
            }
            direct_arcs = guard
                .iter()
                .filter(|(_, tool)| {
                    tool.is_direct()
                        && tool.visible_to_model()
                        && self.face_allows(tool.as_ref(), restricted)
                })
                .map(|(_, tool)| Arc::clone(tool))
                .collect();
        }

        let fingerprint = Self::deferred_fingerprint(&deferred_arcs);
        let should_rebuild = self
            .deferred_fingerprint
            .read()
            .expect("deferred tool catalog fingerprint must remain consistent with its cache")
            .as_ref()
            != Some(&fingerprint);
        if should_rebuild {
            let old_count = self.tool_search_index.total_count();
            self.tool_search_index.build(deferred_arcs);
            *self.deferred_fingerprint.write().expect(
                "deferred tool catalog fingerprint must remain consistent with its cache",
            ) = Some(fingerprint);
            let new_count = self.tool_search_index.total_count();
            if old_count > 0 && new_count != old_count {
                state.push_recall(format!(
                    "[ToolSearch] Deferred tools updated: {} tools available (was {})",
                    new_count, old_count
                ));
            }
        }

        let list = request_index.format_deferred_list();
        let list = (!list.is_empty()).then_some(list);
        let declarations = declaration::collect_declarations(&direct_arcs);
        *self
            .cached_contribution
            .write()
            .expect("frozen prompt contribution must not expose an interrupted cache update") =
            match (list, declarations) {
                (Some(l), Some(d)) => Some(format!("{l}\n\n{d}")),
                (Some(l), None) => Some(l),
                (None, Some(d)) => Some(d),
                (None, None) => None,
            };
        Ok(())
    }
}

#[async_trait]
impl Middleware for ToolSearchMiddleware {
    fn name(&self) -> &str {
        peri_acp_types::meta_harness::ChainSlot::ToolSearch.name()
    }

    fn collect_tools(&self, _cwd: &str) -> Vec<Box<dyn BaseTool>> {
        let restricted = self.face_restricted();
        vec![
            Box::new(SearchExtraTools::with_direct_tools_face(
                Arc::clone(&self.tool_search_index),
                std::iter::empty(),
                restricted,
            )),
            Box::new(
                ExecuteExtraTool::with_direct_tools_face(
                    Arc::clone(&self.shared_tools),
                    std::iter::empty(),
                    restricted,
                )
                .with_target_filter(self.target_filter()),
            ),
        ]
    }

    fn prompt_contribution(&self) -> Option<String> {
        self.cached_contribution
            .read()
            .expect("frozen prompt contribution must not expose an interrupted cache update")
            .clone()
    }

    async fn before_agent(&self, state: &mut dyn hook_state::BeforeAgentState) -> AgentResult<()> {
        self.rebind_catalog(state).await
    }

    async fn before_reason_catalog(
        &self,
        state: &mut dyn hook_state::CatalogState,
    ) -> AgentResult<()> {
        self.rebind_catalog(state).await
    }
}
