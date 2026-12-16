# 功能验收映射

> 当前静态核对：`e20e4c2`（2026-12-15），仅更新受影响的源码入口、现行 CI 配置和边界。下表已有通过结论属于各自记录的版本与环境；本次未重跑线上 E2E 或生产负载。
> 原始盘点基线：`cee019f34337e420178be0c2671c98f8c23c4083`，2026-11-18。
> “源码存在”只证明入口存在；本表不将测试文件存在、历史 PR 通过或文档检查通过当成本次运行验收。

功能定义与评级只在 [功能目录](../reference/feature-catalog.md)；本表维护当前实现、源码定位和证据缺口。“相关测试”是已定位的候选证据入口，仍须逐断言确认覆盖范围，不能据此声称整行边界已验证。各行“未复验”指本次文档变更未重跑对应运行行为，并非已确认产品缺陷。所有 L1–L4 的场景 ID、关键断言和固定产品/测试 SHA 对账交 [peri-e2e #10](https://github.com/KonghaYao/peri-e2e/issues/10)，不在 Peri 复制测试编排。L5 没有自动新增 E2E 的义务。

已知证据：#443 已由 [#455](https://github.com/KonghaYao/peri/pull/455) 合并，async-only 已由 [#453](https://github.com/KonghaYao/peri/pull/453) 合并；这是维护者历史验收声明，本次未重跑。History V2 的细项证据与缺口只在 [既有矩阵](history-v2-acceptance.md)。试验性 TS 适配层（`peri-rivet`、`agent-builder`）已于 2026-11-22 移除，F-SDK-008 与 F-RIVET-001..008 退役；原 [#448](https://github.com/KonghaYao/peri/issues/448) 的真实 Engine/24h 证据随该层归档，Peri Swarm 主线的未验收项见[本地开发验收记录](peri-swarm-local-dev.md) 的 `unverified` 清单。内存证据归 [#447](https://github.com/KonghaYao/peri/issues/447)，工具命名与懒加载归 [#449](https://github.com/KonghaYao/peri/issues/449)。下表 F-MCP-015/016 已单独按 `b71c5e82` 对齐 #449 合入状态；其余行仍沿用各自注明的证据基线。浏览器网关 `peri-browser-gateway` 已于 2026-11-26 移除，F-EXT-016 退役；其验收记录随组件删除，历史由 Git 保留。`peri-wasm` 与 Emscripten/WASM 构建链已于 2026-11-24 移除，F-PLATFORM-001/002 退役；原验收基线由 Git 历史保留。

### PostgreSQL 会话存储验收

在 `a2c0149` 上应用 PostgreSQL 替换后，在独立 PostgreSQL 17 与 19 实例运行了远程会话契约。
部署入口经过创建、关闭、换进程冷恢复、只读打开及删除会话树；另外验证了并发初始化、
事务回滚、取消、分页、MQ 与 OAuth。常规资源测试通过 623 项；两种 PostgreSQL 版本各通过 107 项显式远程测试。运行命令如下，数据库使用专用测试库。

```sh
./scripts/cargo-rmcp-patched.sh test --locked -p peri-resources --lib
PERI_TEST_POSTGRES_URL=postgresql://postgres@localhost/peri_test \
  ./scripts/cargo-rmcp-patched.sh test --locked -p peri-resources --lib -- --ignored sessions::remote::
```

| ID | 实现状态 | 契约 | 证据或缺口 | 验证状态 |
| --- | --- | --- | --- | --- |
| F-CORE-001 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-agent/src/agent/stages/react_loop.rs)；[相关测试](../../peri-agent/src/agent/stages/loop_lifecycle_test.rs)；缺口：RCRA 循环：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CORE-002 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-agent/src/agent/stages/reason.rs)；[相关测试](../../peri-agent/src/agent/stages/reason_test.rs)；缺口：模型推理：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CORE-003 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-agent/src/agent/stages/tool_dispatch.rs)；[相关测试](../../peri-agent/src/agent/stages/tool_dispatch_test.rs)；缺口：工具分派：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CORE-004 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-agent/src/agent/stages/react_loop.rs)；[相关测试](../../peri-agent/src/agent/stages/stop_intent_test.rs)；缺口：停止执行：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CORE-005 | 源码存在 | [契约](../design/03-meta-harness.md) | [源码](../../peri-acp/src/host/assemble.rs)；[相关测试](../../peri-acp/src/host/executor_flow_frozen_test.rs)；缺口：会话冻结：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CORE-006 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-agent/src/agent/stages/react_loop.rs)；[相关测试](../../peri-agent/src/agent/stages/default_iteration_budget_test.rs)；缺口：执行预算：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CORE-007 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-agent/src/agent/stages/act.rs)；[相关测试](../../peri-agent/src/agent/stages/act_test.rs)；缺口：执行失败：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CORE-008 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-agent/src/agent/stages/receive.rs)；[相关测试](../../peri-agent/src/agent/stages/receive_delivery_test.rs)；缺口：事件顺序：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CORE-009 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-agent/src/agent/stages/middleware_runner.rs)；[相关测试](../../peri-agent/src/agent/stages/middleware_cancel_test.rs)；缺口：资源收尾：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CTRL-001 | 源码存在 | [契约](../design/04-middleware-system.md) | [源码](../../peri-middlewares/src/assembly.rs)；[相关测试](../../peri-middlewares/src/assembly_test.rs)；缺口：能力装配：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CTRL-002 | 源码存在 | [契约](../design/04-middleware-system.md) | [源码](../../peri-middlewares/src/assembly/production_chain_assembler.rs)；[相关测试](../../peri-middlewares/src/assembly_test_meta.rs)；缺口：能力关闭：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CTRL-003 | 源码存在 | [契约](../design/04-middleware-system.md) | [源码](../../peri-middlewares/src/assembly/workflow.rs)；[相关测试](../../peri-middlewares/src/assembly_test_workflow.rs)；缺口：派生控制：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CTRL-004 | 源码存在 | [契约](../design/04-middleware-system.md) | [源码](../../peri-middlewares/src/assembly/hooks.rs)；[相关测试](../../peri-middlewares/src/assembly_once_scope_test.rs)；缺口：中间件生命周期：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CTRL-005 | 源码存在 | [契约](../design/04-middleware-system.md) | [源码](../../peri-middlewares/src/assembly/preparation.rs)；[相关测试](../../peri-middlewares/src/assembly_test_meta.rs)；缺口：声明诊断：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CTRL-006 | 源码存在 | [契约](../design/04-middleware-system.md) | [源码](../../peri-middlewares/src/host_ports.rs)；[相关测试](../../peri-middlewares/src/host_ports_test.rs)；缺口：宿主注入：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-CTRL-007 | 源码存在 | [契约](../design/35-coordinator-kanban.md) | [源码](../../peri-middlewares/src/coordinator)；[相关测试](../../peri-middlewares/src/coordinator/coordinator_test.rs)、[三层委派与文件交接](../../peri-middlewares/src/subagent/shared_references_test.rs)；[冻结与激活测试](../../peri-acp/src/session/mod_meta_harness_test.rs)；[TUI footer 测试](../../peri-tui/src/kit/message_area/footer_kanban_test.rs)；[TUI 状态栏测试](../../peri-tui/src/kit/status_bar_test.rs)；[load attach 测试](../../peri-acp/src/host/requests/session_restore/load_shared_coordinator_test.rs)；缺口：`peri/kanban` 实时事件与跨会话看板 fan-out 未覆盖 | 目标测试通过；外置 E2E 未复验 |
| F-PROMPT-001 | 源码存在 | [契约](../design/07-system-prompt.md) | [源码](../../peri-acp/src/prompt/prompt_template.rs)；[相关测试](../../peri-acp/src/prompt/prompt_sections_test.rs)；缺口：静态段落：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-PROMPT-002 | 源码存在 | [契约](../design/07-system-prompt.md) | [源码](../../peri-acp/src/prompt/prompt_template.rs)；[相关测试](../../peri-acp/src/prompt/prompt_test.rs)；缺口：请求期贡献：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-PROMPT-003 | 源码存在 | [契约](../design/03-meta-harness.md) | [源码](../../peri-acp/src/prompt/section_validation.rs)；[相关测试](../../peri-acp/src/prompt/prompt_overrides_test.rs)；缺口：段落覆盖：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-PROMPT-004 | 源码存在 | [契约](../design/07-system-prompt.md) | [源码](../../peri-acp/src/prompt/prompt_template.rs)；[相关测试](../../peri-acp/src/prompt/prompt_template_test.rs)；缺口：缓存前缀：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-PROMPT-005 | 源码存在 | [契约](../design/07-system-prompt.md) | [源码](../../peri-acp/src/prompt/prompt_template.rs)；[相关测试](../../peri-acp/src/prompt/prompt_template_test.rs)；缺口：Provider 投影：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-PROMPT-006 | 源码存在 | [契约](../design/07-system-prompt.md) | [源码](../../peri-acp/src/prompt/prompt_template.rs)；[相关测试](../../peri-acp/src/prompt/prompt_sections_test.rs)；缺口：Persona 与语言：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-PROMPT-007 | 源码存在 | [契约](../design/07-system-prompt.md) | [源码](../../peri-acp/src/prompt/prompt_template.rs)；[相关测试](../../peri-acp/src/prompt/prompt_test.rs)；缺口：环境上下文：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-PROMPT-008 | 源码存在 | [契约](../design/07-system-prompt.md) | [源码](../../peri-tui/src/acp_client/client/session/transition.rs)；[相关测试](../../peri-tui/src/acp_client/client/session/instructions_test.rs)；缺口：TUI 会话指令只在协议载荷层验证 Interactive/Headless 与 `session/resume` 的 `_meta`，未在真实 TTY 观察注入后的模型行为 | 未复验 |
| F-COMPACT-001 | 源码存在 | [契约](../design/18-context-compaction.md) | [源码](../../peri-agent/src/agent/compact_v2/micro.rs)；[相关测试](../../peri-agent/src/agent/compact_v2/micro_test.rs)；缺口：Micro compact：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-COMPACT-002 | 源码存在 | [契约](../design/18-context-compaction.md) | [Full](../../peri-agent/src/agent/compact_v2/full.rs) · [恢复提示测试](../../peri-agent/src/agent/compact_v2/hard_memory_test.rs) · [完整压缩测试](../../peri-agent/src/agent/compact_v2/full_test.rs) · monitor `after_seq` 由 handled `monitor_read` `nextSeq` 写入 live owner（#509 / 本切片）；回执竞态增补 advanced-without-receipt；外置回放 U06 仍待当前 SHA 复验 | 未复验 |
| F-COMPACT-003 | 源码存在 | [契约](../design/18-context-compaction.md) | [源码](../../peri-agent/src/agent/compact_v2/projection_archive.rs)；[相关测试](../../peri-agent/src/agent/compact_v2/projection_archive_test.rs)；缺口：原文回查：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-COMPACT-004 | 源码存在 | [契约](../design/18-context-compaction.md) | [源码](../../peri-agent/src/agent/compact_v2/compact_engine.rs)；[相关测试](../../peri-agent/src/agent/compact_v2/full_protected_result_test.rs)；缺口：压缩失败：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-COMPACT-005 | 源码存在 | [契约](../design/18-context-compaction.md) | [源码](../../peri-agent/src/messages/tool_pairing.rs)；[相关测试](../../peri-agent/src/messages/tool_pairing_test.rs)；缺口：工具配对修补：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-COMPACT-006 | 源码存在 | [契约](../design/18-context-compaction.md) | [源码](../../peri-agent/src/agent/compact_v2/projection.rs)；[相关测试](../../peri-agent/src/agent/compact_v2/projection_estimate_test.rs)；缺口：Token 预算：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-COMPACT-007 | 源码存在 | [契约](../design/18-context-compaction.md) | [源码](../../peri-agent/src/agent/compact_v2/projection.rs)；[相关测试](../../peri-agent/src/agent/compact_v2/archive_lifecycle_test.rs)；缺口：fork 历史：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-COMPACT-008 | 源码存在 | [契约](../design/18-context-compaction.md) | [源码](../../peri-agent/src/agent/compact_v2/projection.rs)；[相关测试](../../peri-agent/src/agent/compact_v2/projection_restore_test.rs)；缺口：rewind 历史：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-001 | 源码存在 | [契约](../design/11-session-identity.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_workspace_cases_test.rs)；缺口：创建会话：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-002 | 源码存在 | [契约](../design/11-session-identity.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_history_lifecycle_test.rs)；缺口：加载会话：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-003 | 源码存在 | [契约](../design/11-session-identity.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_close_failure_test.rs)；缺口：关闭会话：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-004 | 源码存在 | [契约](../design/11-session-identity.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_lifecycle_cases_test.rs)；缺口：切换会话：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-005 | 源码存在 | [会话](../design/11-session-identity.md)、[远程身份](../design/64-remote-execution-identity.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_workspace_storage_v2_test.rs)、[虚拟身份与重开](../../peri-resources/src/sessions/remote/full_remote_test.rs)；缺口：会话发现：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-006 | 源码存在 | [契约](../design/11-session-identity.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_workspace_cases_test.rs)；缺口：工作区重定位：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-007 | 源码存在 | [契约](../design/11-session-identity.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_workspace_cases_test_part2_test.rs)；缺口：跨工作区续作：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-008 | 源码存在 | [契约](../design/11-session-identity.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_workspace_storage_v2_test.rs)；缺口：会话归档：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-009 | 源码存在 | [契约](../design/11-session-identity.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_lifecycle_cases_test.rs)；缺口：会话删除：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-SESSION-010 | 源码存在 | [契约](../design/12-session-storage.md#导出会话树) | [CLI 进程](../../peri-tui/tests/cli_session_args.rs)、[JSONL 写入](../../peri-tui/src/session_export_test.rs)、[SQLite](../../peri-resources/src/sessions/sqlite_store/session_export_test.rs)、[PostgreSQL](../../peri-resources/src/sessions/remote/session_export_test.rs)、[长会话与资源验收](../../scripts/verification/session_export.py) | 见[复验记录](session-export.md)。尚未覆盖 macOS 与 Windows |
| F-MQ-001 | 源码存在 | [契约](../design/14-thread-mq.md) | [源码](../../peri-resources/src/sessions)；共享层入队取消安全（[#512](https://github.com/KonghaYao/peri/issues/512)）回归：`cancel_during_enqueue_keeps_pending_until_commit_then_withdraws_once` / `cancel_after_commit_withdraws_once_and_keeps_others` / `failed_enqueue_can_retry_with_stable_id`（`peri-acp-types` queue MQ 测试）；缺口：持久收件箱外置场景/断言与当前 SHA 尚待测试仓对账 | 部分复验（取消安全） |
| F-MQ-002 | 源码存在 | [契约](../design/14-thread-mq.md) | [源码](../../peri-resources/src/sessions)；缺口：原子 Receive的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MQ-003 | 源码存在 | [契约](../design/14-thread-mq.md) | [源码](../../peri-resources/src/sessions)；缺口：子任务结果的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MQ-004 | 源码存在 | [契约](../design/14-thread-mq.md) | [源码](../../peri-resources/src/sessions)；缺口：用户队列的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MQ-005 | 源码存在 | [契约](../design/14-thread-mq.md) | [源码](../../peri-resources/src/sessions)；缺口：晚到消息的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MQ-006 | 源码存在 | [契约](../design/14-thread-mq.md) | [源码](../../peri-resources/src/sessions)；缺口：终态幂等的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MQ-007 | 源码存在 | [契约](../design/14-thread-mq.md) | [源码](../../peri-resources/src/sessions)；缺口：恢复边界的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-HISTORY-001 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_unnegotiated_replay_test.rs)；缺口：标准历史回放：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-HISTORY-002 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/history_page.rs)；[相关测试](../../peri-acp/src/host/history_page_test.rs)；缺口：History V1：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-HISTORY-003 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/history_v2_load.rs)；[相关测试](../../peri-acp/src/host/history_v2_load_test.rs)；缺口：History V2 协商：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-HISTORY-004 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/history_v2_load.rs)；[相关测试](../../peri-acp/src/host/history_v2_end_to_end_test.rs)；缺口：历史 initial：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-HISTORY-005 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/history_v2_adapter.rs)；[相关测试](../../peri-acp/src/host/history_v2_adapter_test.rs)；缺口：历史分页：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-HISTORY-006 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/history_v2_adapter.rs)；[相关测试](../../peri-acp/src/host/history_v2_adapter_visibility_test.rs)；缺口：历史 seek：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-HISTORY-007 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/history_v2_adapter.rs)；[相关测试](../../peri-acp/src/host/history_v2_adapter_body_test.rs)；缺口：历史正文：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-HISTORY-008 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/history_v2_adapter.rs)；[相关测试](../../peri-acp/src/host/history_v2_adapter_test.rs)；缺口：历史失效：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-HISTORY-009 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/history_v2_adapter.rs)；[相关测试](../../peri-acp/src/host/history_v2_adapter_inherited_test.rs)；缺口：继承历史索引：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-HISTORY-010 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-acp/src/host/requests.rs)；[相关测试](../../peri-acp/src/host/requests_history_lifecycle_test.rs)；缺口：只读历史：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-TASK-001 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [后台任务注册](../../peri-agent/src/session/subagent/background_registration_test.rs)、[explorer 及旧名解析](../../peri-middlewares/src/mcp/agent_registry_resource_test.rs)、[派工提示词](../../peri-middlewares/prompts/sections/11_subagent.md) | explorer 派工和交付已做场景模拟，后台任务注册待复验 |
| F-TASK-002 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [源码](../../peri-agent/src/session/subagent/background.rs)；[相关测试](../../peri-agent/src/session/subagent/child_runner_nested_test.rs)；缺口：并发子任务：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-TASK-003 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [源码](../../peri-agent/src/session/subagent/background.rs)；[相关测试](../../peri-agent/src/session/subagent/parked_inbox_test.rs)；缺口：子任务 follow-up：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-TASK-004 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [源码](../../peri-agent/src/session/subagent/background.rs)；[相关测试](../../peri-agent/src/session/subagent/resume_background_cases_test.rs)；缺口：子任务 resume：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-TASK-005 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [源码](../../peri-agent/src/session/subagent/child_runner.rs)；[相关测试](../../peri-agent/src/session/subagent/close_test.rs)；缺口：子任务取消：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-TASK-006 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [源码](../../peri-agent/src/session/subagent/background.rs)；[相关测试](../../peri-agent/src/session/subagent/background_registration_test.rs)；缺口：子任务失败：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-TASK-007 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [源码](../../peri-agent/src/session/subagent/terminal_settlement.rs)；[相关测试](../../peri-agent/src/session/subagent/terminal_settlement_test.rs)；缺口：子任务完成：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-TASK-008 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [源码](../../peri-agent/src/session/subagent/child_runner.rs)；[相关测试](../../peri-agent/src/session/subagent/child_runner_process_test.rs)；缺口：子任务 Shell：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-TASK-009 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [源码](../../peri-agent/src/session/subagent/factory.rs)；[相关测试](../../peri-agent/src/session/subagent/mcp_policy_test.rs)；缺口：子任务配置：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-TASK-010 | 源码存在 | [契约](../design/16-session-async-tasks.md) | [源码](../../peri-agent/src/session/subagent/types.rs)；[相关测试](../../peri-agent/src/session/subagent/child_wire_capture_test.rs)；缺口：旧参数兼容：已有相关测试入口；精确断言覆盖和外置场景需对账 | 未复验 |
| F-INTERACT-001 | 源码存在 | [契约](../design/43-interaction-brokers.md) | [源码](../../peri-middlewares/src/permission)；缺口：工具权限的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-INTERACT-002 | 源码存在 | [契约](../design/43-interaction-brokers.md) | [源码](../../peri-middlewares/src/permission)；缺口：交互归属的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-INTERACT-003 | 源码存在 | [契约](../design/43-interaction-brokers.md) | [源码](../../peri-middlewares/src/permission)；缺口：权限模式的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-INTERACT-004 | 源码存在 | [契约](../design/43-interaction-brokers.md) | [源码](../../peri-middlewares/src/permission)；缺口：用户提问的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-INTERACT-005 | 源码存在 | [契约](../design/43-interaction-brokers.md) | [源码](../../peri-middlewares/src/permission)；缺口：交互取消的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-001 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP 连接的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-002 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：工具发现的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-003 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：工具搜索的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-004 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：间接执行的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-005 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP 资源的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-006 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP 订阅的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-007 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP 任务的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-008 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP 重连的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-009 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP OAuth的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-010 | 源码存在 | [契约](../design/23-mcp-builtin-routing.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP 单出口的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-011 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP 启动诊断的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-012 | 源码存在 | [契约](../design/42-acp-mcp-control.md) | [源码](../../peri-middlewares/src/mcp)；缺口：动态注册的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-013 | 源码存在 | [契约](../design/24-mcp-cache.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP 缓存的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-014 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/mcp)；缺口：MCP 独立服务的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MCP-015 | 源码存在 | [契约](../design/20-tool-system.md) | [别名回归](../../peri-middlewares/src/tool_search/execute_tool_test.rs)、[搜索契约](../../peri-middlewares/src/tool_search/search_tool_test.rs)；旧名仅解析兼容，不另注册 schema | 未复验 |
| F-MCP-016 | 源码存在 | [契约](../design/23-mcp-builtin-routing.md) | [Loader](../../peri-middlewares/src/mcp/loader.rs)、[启动不连接断言](../../peri-middlewares/src/mcp/dynamic_initialize_test.rs)；外置 P01 的范围见 [测试规范](../standards/testing.md)，不以 ACP 动态注册替代 | 未复验 |
| F-WORKSPACE-001 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：文件读取的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-002 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：文件写入的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-003 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：文件编辑的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-004 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：文件搜索的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-005 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：目录操作的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-006 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：Bash 执行的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-007 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：后台 Shell的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-008 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：Shell 取消的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-009 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：文件回退的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-010 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：项目指令的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-011 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：技能发现的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-012 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：技能加载的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-013 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：Agent 目录的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-014 | 源码存在 | [契约](../design/09-git-watch-middleware.md) | [源码](../../mcp-packages/workspace/src)；缺口：Git 观察的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-015 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：路径诊断的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKSPACE-016 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/workspace/src)；缺口：大输出存档的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-EXT-001 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/web/src/web_search.rs)；缺口：Web 搜索的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-EXT-002 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/web/src/web_fetch.rs)；缺口：Web 抓取的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-EXT-003 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../mcp-packages/artifact/src/tool.rs)；缺口：Artifact的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-EXT-004 | 已有内存调度和会话转发。当前确认只清理待发项 | [契约](../design/34-session-cron.md) | [调度](../../mcp-packages/cron/src/mod_test.rs)、[真实 MCP](../../mcp-packages/cron/src/server_test.rs)、[会话隔离](../../peri-acp/src/host/requests_cron_test.rs)。宿主控制授权、拒绝与关闭竞态、实例释放待核对 | 未复验。场景和断言与当前版本仍待测试仓对账 |
| F-EXT-005 | 源码存在 | [契约](../design/26-monitor-mcp.md) | [源码](../../mcp-packages/monitor/src)；缺口：Monitor 启动的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-EXT-006 | 源码存在 | [契约](../design/26-monitor-mcp.md) | [源码](../../mcp-packages/monitor/src/buffer/event_buffer.rs)；缺口：Monitor 读取的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-EXT-007 | 源码存在 | [契约](../design/26-monitor-mcp.md) | [源码](../../mcp-packages/monitor/src)；缺口：Monitor 提醒的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-EXT-008 | 源码存在 | [契约](../design/26-monitor-mcp.md) | [源码](../../mcp-packages/monitor/src/tools.rs)；缺口：Monitor 停止的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-EXT-009 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../mcp-packages/config/src)；缺口：配置资源的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-EXT-010 | 源码存在 | [契约](../design/42-acp-mcp-control.md) | [源码](../../mcp-packages/credentials/src)；缺口：凭据资源的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKFLOW-001 | 源码存在 | [契约](../design/30-workflow.md) | [源码](../../peri-workflow/src)；缺口：Workflow 执行的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKFLOW-002 | 源码存在 | [契约](../design/30-workflow.md) | [源码](../../peri-workflow/src)；缺口：Workflow 委派的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKFLOW-003 | 源码存在 | [契约](../design/30-workflow.md) | [源码](../../peri-workflow/src)；缺口：Workflow 状态的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKFLOW-004 | 源码存在 | [契约](../design/30-workflow.md) | [源码](../../peri-workflow/src)；[MCP 结算回执](../design/31-workflow-mcp.md)；`KillSettlement` 单元/MCP/ACP 映射已覆盖（#495 结算回执切片）；缺口：完整取消竞态矩阵与预算恢复仍待对账 | 未复验 |
| F-WORKFLOW-005 | 源码存在 | [契约](../design/30-workflow.md) | [源码](../../peri-workflow/src)；缺口：Workflow 恢复的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKFLOW-006 | 源码存在 | [契约](../design/30-workflow.md) | [源码](../../peri-workflow/src)；缺口：Workflow 进度的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKFLOW-007 | 源码存在 | [契约](../design/30-workflow.md) | [源码](../../peri-workflow/src)；缺口：Workflow MCP的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-WORKFLOW-009 | 源码存在 | [契约](../design/30-workflow.md) | [源码](../../peri-workflow/src/runtime/tasks.rs)；[真实引擎 E2E](../../peri-acp/src/host/workflow_tool_consumer_test.rs)；[Node 测试](../../npm-packages/@peri-workflow/test/tool.test.ts)；[验收记录](workflow-codemode-tool-2026-11-22.md)；缺口：审批拒绝/超时与真实外部 deferred 工具未验证；peri-e2e #10 固定 SHA 对账未做 | 本地真实引擎 E2E 5/5 通过；审批拒绝与外部 deferred 工具未验证 |
| F-CONFIG-001 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-config/src/assembly.rs)；缺口：配置解析的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-CONFIG-002 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-config/src/source.rs)；缺口：配置作用域的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-CONFIG-003 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-config/src/settings.rs)；缺口：配置保存的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-CONFIG-004 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-config/src/provider.rs)；缺口：Provider 配置的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-CONFIG-005 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-config/src/assembly.rs)；缺口：配置重载的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-CONFIG-006 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-config/src/betas.rs)；缺口：Beta 开关的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-CONFIG-007 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-middlewares/src/plugin)；缺口：插件安装的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-CONFIG-008 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-middlewares/src/plugin)；缺口：插件市场的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-CONFIG-009 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-middlewares/src/plugin)；缺口：命令扩展的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MODEL-001 | 源码存在 | [契约](../design/06-model-adapters.md) | [源码](../../peri-model/src/anthropic)；缺口：Anthropic 请求的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MODEL-002 | 源码存在 | [契约](../design/06-model-adapters.md) | [源码](../../peri-model/src/openai_compatible)；缺口：OpenAI Compatible的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MODEL-003 | 源码存在 | [契约](../design/06-model-adapters.md) | [源码](../../peri-model/src/openai_responses)；缺口：OpenAI Responses的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MODEL-004 | 源码存在 | [契约](../design/06-model-adapters.md) | [源码](../../peri-model/src/runtime)；缺口：模型流解析的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MODEL-005 | 源码存在 | [契约](../design/06-model-adapters.md) | [源码](../../peri-model/src/transport)；缺口：请求取消的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MODEL-006 | 源码存在 | [契约](../design/06-model-adapters.md) | [源码](../../peri-model/src/runtime)；缺口：模型重试的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MODEL-007 | 源码存在 | [契约](../design/06-model-adapters.md) | [源码](../../peri-model/src/anthropic/request.rs)；缺口：推理预算的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-MODEL-008 | 源码存在 | [契约](../design/06-model-adapters.md) | [源码](../../peri-model/src/protocol)；缺口：Token 用量的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-NSH-001 | 本机启动器已实现 | [契约](../../peri-nsh/bridge/README.md) | [生命周期测试](../../peri-nsh/tests/node/mini.test.mjs)、[实测边界](nsh-mini.md) | Web 启停已验，原生平台待验 |
| F-NSH-002 | 图形会话主链已实现 | [契约](../../peri-nsh/README.md) | [端到端场景](../../peri-nsh/tests/e2e/dogfood.py)、[实测边界](nsh-mini.md) | 本机确定性模型，在线模型未验 |
| F-NSH-003 | 导航树已实现 | [契约](../standards/nsh.md) | [拖放路径](../../peri-nsh/tests/e2e/drag.py)、[侧栏交互](../../peri-nsh/tests/ui/sidebar.test.tsx) | Chromium 已验 |
| F-TUI-001 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：输入提交的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-002 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：流式消息的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-003 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：工具活动的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-004 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-agent/src/session/user_input_mailbox)；[相关测试](../../peri-agent/src/session/user_input_mailbox_test.rs)；阶段门定向验证见 [验收记录](steer-stage-gate-2026-11-22.md)；缺口：真实 TUI 交互与外置场景仍待测试仓对账 | 本地定向复验；未跑全量/e2e |
| F-TUI-005 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：历史浏览的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-006 | 源码存在 | [详情时间线契约](../design/54-tui-subagent-activity.md) | [真实 PTY 场景与断言](591-terminal-acceptance.md) · [后台投影测试](../../peri-tui/src/kit/bg_task_live_test.rs) | 本地 TUI 渲染与交互复验 |
| F-TUI-007 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：任务面板的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-008 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：审批面板的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-009 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：问答面板的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-010 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：配置面板的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-011 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：模型面板的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-012 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：插件面板的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-013 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：MCP 面板的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-014 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：Workflow 面板的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-015 | 已有 Cron 面板；底部任务区展示计划行，执行与计划分列 | [契约](../design/34-session-cron.md) | [服务快照](../../peri-tui/src/kit/service_snapshot_test/mod.rs)、[点击路由](../../peri-tui/src/kit/bg_task_click_test.rs)、[面板检查项 P0-60 与 P1-14](tui-integration-cases/13-panel-display.md)。需覆盖从注册到最底部展示、时区、混合活动、只读定位和会话切换 | 未复验。场景和断言与当前版本仍待测试仓对账 |
| F-TUI-016 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：会话浏览器的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-017 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：主题切换的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-018 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：Markdown 渲染的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-019 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：鼠标交互的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-020 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；缺口：输入编辑的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-TUI-021 | 源码存在 | [契约](../design/50-tui-data-flow.md) | 本地工作区（`2cd1a5b5c` + 未提交改动）：[消息区回归](../../peri-tui/src/kit/message_area/genui_action_test.rs)覆盖 Down 分发、折行样式和取消；[storybook 回归](../../peri-tui-components/src/bin/storybook/app_test.rs)覆盖实际鼠标事件下 Buffer 样式变化、恢复与滚动命中。GenUI 整体场景仍待测试仓对账 | 按下态本地复验；未做完整 E2E |
| F-TUI-022 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；按受影响展示测试检查；不强制独立 E2E | 未复验 |
| F-TUI-023 | 源码存在 | [契约](../design/50-tui-data-flow.md) | [源码](../../peri-tui/src/kit)；按受影响展示测试检查；不强制独立 E2E | 未复验 |
| F-SDK-001 | 源码存在 | [契约](../design/44-sdk-chat.md) | [源码](../../npm-packages/@peri-sdk/src/chat)；缺口：ChatManager的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-SDK-002 | 源码存在 | [契约](../design/44-sdk-chat.md) | [源码](../../npm-packages/@peri-sdk/src/chat)；缺口：ChatService的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-SDK-003 | 源码存在 | [契约](../design/44-sdk-chat.md) | [源码](../../npm-packages/@peri-sdk/src/view)；缺口：ChatView的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-SDK-004 | 源码存在 | [契约](../design/44-sdk-chat.md) | [源码](../../npm-packages/@peri-sdk/src/sync)；缺口：ChatReplica的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-SDK-005 | 源码存在 | [契约](../design/44-sdk-chat.md) | [源码](../../npm-packages/@peri-sdk/src/execution)；缺口：会话执行归属的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-SDK-006 | 源码存在 | [契约](../design/44-sdk-chat.md) | [源码](../../npm-packages/@peri-sdk/src/transport)；缺口：Runtime 适配的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-SDK-007 | 源码存在 | [契约](../design/44-sdk-chat.md) | [源码](../../npm-packages/@peri-sdk/src/storage)；缺口：SDK 数据库的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-PLATFORM-001 | 已退役 | [退役记录](../reference/wasm-host-ecosystem.md) | 源码已随 Emscripten/WASM 构建链移除（见 Git 历史）；原缺口：WASM 运行的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-PLATFORM-002 | 已退役 | [退役记录](../reference/wasm-host-ecosystem.md) | 源码已随 Emscripten/WASM 构建链移除（见 Git 历史）；原缺口：执行环境身份的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-PLATFORM-003 | 源码存在（按模式分别验收） | [契约](../design/67-sandbox-instance.md) | [Rust CLI](../../peri-sandbox-service/src/main.rs) 同时提供本地 `run` 与托管 `serve`。[SDK 适配器](../../npm-packages/@peri-sdk/src/sandbox/) 调用本地命令。两者的[启动器](../../peri-sandbox-service/src/lifecycle/launch.rs)与[运行策略](../../peri-sandbox-service/src/lifecycle/policy.rs)由 Rust 维护。[本地与 v1 验收](peri-sandbox-native-v1.md) · [Vault 验收](peri-sandbox-native-vault.md) · [部署手册](../reference/sandbox-image.md) | 各基线与未覆盖平台见验收记录。普通直连 worker 的结果不能证明 SRT 隔离、Vault 或镜像可用。 |
| F-PLATFORM-004 | 源码存在 | [契约](../design/28-time-runtime.md) | [源码](../../peri-time/src)；缺口：时间适配的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-PLATFORM-005 | 源码存在 | [契约](../standards/architecture-contracts.md#arc-workflow-rpc-001) | [源码](../../peri-js-runtime/src)；缺口：JS Runtime的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-PLATFORM-006 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../langfuse-client/src)；缺口：遥测的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-PLATFORM-007 | 部分实现 | [契约](../design/19-resource-lifetimes.md) | [源码](../../peri-agent/src/session/memory_probe.rs)；[测量剧本](447-long-session-memory-playbook.md)（#447 口径与复现步骤）；缺口：固定长时负载曲线尚未按剧本跑满 | 未复验 |
| F-PLATFORM-008 | 源码存在 | [契约](../standards/tui.md) | [源码](../../peri-tui-components/src/lib.rs)；缺口：组件消费的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-PLATFORM-009 | 源码存在 | [契约](../design/70-memory-plugin.md) | [源码](../../npm-packages/memory-plugin/src)；缺口：Memory 插件的场景/断言与当前 SHA 尚待测试仓对账 | 未复验 |
| F-DURABLE-001 | 源码存在 | [契约](../design/13-message-transcript.md) | [源码](../../peri-agent/src/session/transcript.rs)；[相关测试](../../peri-agent/src/session/transcript_persistence_test.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-DURABLE-002 | 源码存在 | [契约](../design/17-session-durability.md) | [源码](../../peri-acp/src/host/recovery)；[相关测试](../../peri-acp/src/host/recovery_behavior_test.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-DURABLE-003 | 源码存在 | [契约](../design/17-session-durability.md) | [源码](../../peri-acp/src/host/recovery)；[相关测试](../../peri-acp/src/host/recovery_child_test.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-DURABLE-004 | 源码存在 | [契约](../design/17-session-durability.md) | [源码](../../peri-acp/src/host/recovery)；[相关测试](../../peri-acp/src/host/recovery_durability_test.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-APPS-001 | 源码存在 | [契约](../design/25-mcp-app-relay.md) | [源码](../../peri-acp/src/host/apps_facade.rs)；[相关测试](../../peri-acp/src/host/apps_facade_attach_test.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-APPS-002 | 源码存在 | [契约](../design/25-mcp-app-relay.md) | [源码](../../peri-acp/src/host/mcp_apps.rs)；[相关测试](../../peri-acp/src/host/mcp_apps_test.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-APPS-003 | 源码存在 | [契约](../design/25-mcp-app-relay.md) | [源码](../../peri-acp/src/host/mcp_apps.rs)；[相关测试](../../peri-acp/src/host/mcp_apps_idle_test.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-EXT-011 | 源码存在 | [契约](../design/04-middleware-system.md) | [源码](../../peri-middlewares/src/hooks)；[相关测试](../../peri-middlewares/src/assembly_once_scope_test.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-EXT-012 | 源码存在 | [契约](../design/07-system-prompt.md) | 基于 `86c6e2e` 的修复通过 ACP 新会话验证。Chat Completions 与 Responses 两个本地严格校验端点分别接收整文件引用、同会话追问和带行范围的多文件引用，均返回 200，文件内容与调用 ID 逐项配对。[中间件回归](../../peri-middlewares/src/at_mention/mod_test/test_cases.rs) | 新文件引用已复验 |
| F-EXT-013 | 源码存在 | [契约](../design/08-system-reminder.md) | [主动续跑](../../peri-middlewares/src/goal/middleware_test.rs)、[工具入参](../../peri-middlewares/src/goal/tool_test.rs)、[定时恢复](../../peri-acp/src/session/goal_state/mod_test.rs) | [15 例 Luna 续接模拟与定时器验证](goal-continuation-2026-12-03.md)；外置端到端场景待对账 |
| F-EXT-014 | 源码存在 | [契约](../design/20-tool-system.md) | [源码](../../peri-middlewares/src/middleware/todo.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-EXT-015 | 源码存在 | [契约](../design/06-model-adapters.md) | [源码](../../peri-middlewares/src/middleware/image)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-EXT-017 | 源码存在 | [契约](../design/35-coordinator-kanban.md) | [源码](../../mcp-packages/kanban)；[相关测试](../../mcp-packages/kanban/src/tool_test.rs)、[存储与旧文件忽略](../../mcp-packages/kanban/src/store_test.rs)、[单卡与目录隔离](../../mcp-packages/kanban/src/server_wire_test.rs)、[并发写入](../../mcp-packages/kanban/src/tool_invocation_test.rs)；[ACP 快照测试](../../peri-acp/src/host/requests/kanban_endpoint_test.rs)；[TUI 面板测试](../../peri-tui/src/kit/panels/kanban/tests.rs)；[TUI footer 测试](../../peri-tui/src/kit/message_area/footer_kanban_test.rs)；[TUI Disabled 轮询测试](../../peri-tui/src/kit/kanban_snapshot.rs)；缺口：`peri/kanban` 实时事件与跨会话 fan-out 未实现；远端/Vault/bare 在冻结期显式关闭（不提供远端看板），跨机/共享存储未覆盖 | 目标测试通过；外置 E2E 未复验 |
| F-CLI-001 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-tui/src/cli_print.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-CLI-002 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-tui/src/cli_auth.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-CLI-003 | 源码存在 | [契约](../design/01-architecture.md) | [源码](../../peri-tui/src/update.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-CLI-004 | 源码存在 | [契约](../design/29-meta-control.md) | [源码](../../peri-tui/src/cli_meta.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-CLI-005 | 源码存在 | [契约](../design/30-workflow.md) | [源码](../../peri-tui/src/cli_workflow.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-CLI-006 | 源码存在 | [契约](../design/02-configuration-authority.md) | [源码](../../peri-tui/src/cli_args.rs)；缺口：精确断言覆盖和外置场景需对账 | 未复验 |
| F-CLI-007 | 源码存在 | [契约](../design/40-acp-protocol.md) | [源码](../../peri-tui/src/startup.rs)、[未配置宿主](../../peri-acp/src/host/stdio/auth_required_gate.rs)、[测试](../../peri-acp/src/host/stdio/auth_required_gate_test.rs)、[进程级握手](../../peri-tui/tests/it/acp_registry_auth.rs)；缺口：真实 Registry 端到端未复验 | 未复验 |
| F-CLI-008 | ACP v2 强制握手。活动会话遇到 session_busy 时等待空闲再恢复。 | [契约](../design/41-acp-stdio.md) | [验收](acp-v2-stdio.md)、[回放忙态与错误码](../../peri-acp/src/host/stdio/v2/replay_test.rs) | 独立 stdio 客户端与协议校验 |
| F-SWARM-001 | 源码存在 | [契约](../design/61-swarm-managed-api.md) | [源码](../../peri-swarm/src/http/mod.rs)；[测试](../../peri-swarm/tests/it/http_contract_test.rs)；[证据](peri-swarm-local-dev.md)、[官方 SDK 对齐](peri-swarm-official-sdk-2026-11-21.md)；缺口：真实第三方调用方的门禁组合未验证 | 本地真实链路已验证；本轮补充既有行 create 在运行中/已预占 turn 上返回 `409 turn_in_progress` 且不写 user item（对齐 §9）；本次未重跑真实链路 |
| F-SWARM-002 | 源码存在 | [契约](../design/60-swarm-host.md) | [源码](../../peri-swarm/src/domain/identity.rs)；[测试](../../peri-swarm/tests/it/actor_runtime_test.rs)；[证据](peri-swarm-local-dev.md)；缺口：跨机接管未验证；创建中断的 root id 核对由预置 `creating` 行测试覆盖，未注入真实进程崩溃 | 本地真实链路已验证；本次未重跑 |
| F-SWARM-003 | 源码存在 | [契约](../design/61-swarm-managed-api.md) | [源码](../../peri-swarm/src/http/sse.rs)；[测试](../../peri-swarm/tests/it/streaming_test.rs)、[items 分页](../../peri-swarm/tests/it/items_pagination_test.rs)、[create-stream 首轮](../../peri-swarm/tests/it/actor_runtime_test.rs)；[证据](peri-swarm-local-dev.md)、[官方 SDK 对齐](peri-swarm-official-sdk-2026-11-21.md)、[官方默认值对齐](peri-swarm-official-defaults-2026-11-21.md)；缺口：`gap` 后中断行为由单测覆盖，多订阅者容量未验证；官方帧未用真实 SDK 进程消费；历史失败 turn 回放为 `completed`；真实 Rivet engine 下 create-stream 未运行 | 无游标实时（含 Tail 不读行）、item 分页/行预算与 lookback 终态由契约测试覆盖；本轮补充 actor 路径官方首轮帧顺序、既有 idle 行 defer 与 `pendingInitial` 不跨进程（§9.3）；items 默认 `order=desc` 与 `include_obfuscation` 接受并忽略由契约测试覆盖；本次未重跑真实链路 |
| F-SWARM-004 | 源码存在 | [契约](../design/61-swarm-managed-api.md) | [键派生](../../peri-swarm/src/domain/input_id.rs)、[失败重放](../../peri-swarm/src/actor/service/turns.rs)、[预留](../../peri-swarm/src/actor/service/commit.rs)；[测试](../../peri-swarm/src/domain/input_id_test.rs)、[幂等契约](../../peri-swarm/tests/it/http_contract/idempotency_keys.rs)；[证据](peri-swarm-agents-compat-item-granularity-2026-11-26.md)、[官方 SDK 追问、重连与幂等](peri-swarm-local-followup-2026-11-23.md)；缺口：Node e2e 未在合并基线运行；非 UUID 键的官方 SDK 探针来自 compat 分支 | 非 UUID `Idempotency-Key` 派生 UUIDv5、header/body 一致与重放 `existing` 由单测和 HTTP 契约覆盖；compat 分支探针 11/11，合并基线未重跑 |
| F-SWARM-005 | 源码存在 | [契约](../design/60-swarm-host.md) | [源码](../../peri-swarm/src/store/postgres/mod.rs)；[测试](../../peri-swarm/src/store/postgres/integration_test.rs)、[两库部署](../../peri-swarm/tests/it/state_store_test.rs)；[证据](peri-swarm-postgres-state-2026-11-24.md)；真实 PG 契约测试默认 ignored；Linux CI 的 `Run PostgreSQL session and Swarm state contracts` [步骤](../../.github/workflows/ci.yml)用一次性 `postgres:18-alpine` 校验主版本，并显式执行远程会话、Swarm store 契约与 `type=none` 删除回归（本地仍需 `PERI_TEST_POSTGRES_URL` / 两个 DSN） | 两库隔离与真实 turn 已在 PostgreSQL 上运行；本次未重跑 Loom 时代记录 |
| F-SWARM-006 | 源码存在（本机 e2e 通过：Mini/进程内 host；Cluster 未验证） | [契约](../design/63-swarm-environments.md) | [源码](../../peri-swarm/src/actor/runtime.rs)、[入口解析](../../peri-swarm/src/http/request.rs)；[测试](../../peri-swarm/tests/it/mcp_injection_test/mod.rs)、[请求解析](../../peri-swarm/src/http/request_test.rs)、[HTTP 契约](../../peri-swarm/tests/it/http_contract_test.rs)；[白名单解析](../../peri-acp-types/src/mcp_tool_policy.rs)、[入站校验](../../peri-swarm/src/http/request/mcp.rs)、[宿主 `_meta` 解析](../../peri-acp/src/host/requests/session_mcp_setup.rs)、[桥接执行](../../peri-middlewares/src/mcp/tool_bridge.rs)、[单元测试](../../peri-acp-types/src/mcp_tool_policy_test.rs)、[e2e](../../peri-swarm/tests/it/mcp_injection_test/mod.rs)；[证据](peri-swarm-agents-compat-item-granularity-2026-11-26.md)、[本地开发](peri-swarm-local-dev.md)、[本轮白名单记录](swarm-allowed-tools-2026-11-24.md)；缺口：`allowed_tools` 仅覆盖工具面（不含 resources/prompts），`{read_only:true}` 不受理；旧对象形状行恢复时降级为 `[]`；Cluster 形态与真实第三方 MCP server 未运行；`defer_loading:false` 的 direct 首轮依赖 MCP server 已连接；`stdio` 无运行时 | 官方 `transport` 形状、平铺别名等价、authorization scheme 幂等、冲突 400 与 `stdio`/未知类型 422 由单测和 HTTP 契约覆盖；本轮 #651：`defer_loading`（Peri 扩展）的 `false` direct、省略/`true` deferred、非布尔 400（`agent.tools[i].defer_loading`）由请求解析单测与 `mcp_injection` 的两条端到端用例（direct opt-in / deferred 对照）覆盖，证明 HTTP→ACP→池→首条模型请求且名仍为 `mcp__{label}__{tool}`；本轮 `allowed_tools`：`null`/`[]`/字符串数组/`{tool_names, read_only:false}` 准入，`{read_only:true}` → `422`（`details.reason=read_only_unavailable`），未知键/非字符串/空串 → `400` 且 `details.field` 精确到层，重复 `server_label` → `400`；`mcp_injection` 四条端到端用例断言被排除工具的 `tools/call` 计数为 0（含 `[]`、跨 server 同名与 `sessions.update` 重建），被准入工具真实执行；集成用本地 MCP fixture + model stub，不是真实第三方 server；[记录](swarm-issue-651-2026-12-01.md)、[白名单记录](swarm-allowed-tools-2026-11-24.md) |
| F-SWARM-007 | 源码存在 | [契约](../design/63-swarm-environments.md) | [沙箱服务](../../peri-sandbox-service/src/lifecycle/mod.rs)、[网关环境服务](../../peri-swarm/src/service/environments.rs)、[客户端](../../peri-swarm/src/sandbox/client.rs)；[契约测试](../../peri-swarm/tests/it/openai_environments_test.rs)、[服务替身](../../peri-swarm/tests/it/sandbox_stub.rs)；[证据](peri-swarm-local-dev.md)；Bun 旧服务已移除，Rust native v1 是唯一实现；缺口：Linux SRT 与跨机调度未验证 | 真实 SRT + Bash 已验证（历史 Bun 桥证据）；本次未重跑 |
| F-SWARM-008 | 源码存在 | [契约](../design/63-swarm-environments.md) | [任务记账](../../peri-sandbox-service/src/mcp/tasks.rs)、[idle 回收](../../peri-sandbox-service/src/idle.rs)；[用户模拟](peri-swarm-local-followup-2026-11-23.md) | 进行中请求及后台任务保活，自动回收后原客户端按需唤醒 |
| F-SWARM-009 | 源码存在 | [契约](../design/60-swarm-host.md) | [中断恢复测试](../../peri-swarm/tests/it/actor_runtime/interrupted.rs)；[用户模拟](peri-swarm-local-followup-2026-11-23.md) | 历史只读，交互恢复并核对持久 MQ，避免重复执行已提交命令 |
| F-SWARM-010 | 源码存在 | [契约](../design/60-swarm-host.md) | [源码](../../peri-swarm/src/bootstrap.rs)、[DSN 契约](../../peri-swarm/src/config.rs)；[证据](peri-swarm-postgres-state-2026-11-24.md)、[1000 空 session 复测](peri-swarm-1000-concurrent-sessions-2026-11-27.md)；缺口：跨机部署与 TLS 未验证；1000 个空 session 创建已验证（修复后 1000/1000、连接耗尽未复现），1000 个同时执行 turn 的 Agent 吞吐/长时内存未验证 | 本地启动序已记录；状态库改为 PostgreSQL DSN 后按 README 顺序启动；本轮补充 1000 并发空 session 修复前/后对比；未重跑旧记录 |
| F-SWARM-011 | 源码存在 | [契约](../design/60-swarm-host.md) | [源码](../../peri-swarm/src/config.rs)、[bootstrap.rs](../../peri-swarm/src/bootstrap.rs)；[测试](../../peri-swarm/src/config_test.rs)、[bootstrap_test.rs](../../peri-swarm/src/bootstrap_test.rs)；[证据](peri-swarm-multi-replica-2026-11-21.md)；缺口：域名实际指向、双进程多副本、单 engine 节点、TLS 未验证 | 配置矩阵与 endpoint 私网校验单测、编译门结果见证据；M0 未执行；人工双进程矩阵未执行 |
| F-SWARM-012 | 源码存在 | [契约](../design/61-swarm-managed-api.md) | [源码](../../peri-swarm/src/http/mod.rs)、[子代理读取](../../peri-swarm/src/actor/runtime/subagents.rs)；[测试](../../peri-swarm/tests/it/session_resources_test.rs)、[子代理测试](../../peri-swarm/tests/it/subagents_test.rs)；[证据](peri-swarm-session-resources-2026-11-21.md)、[官方默认值对齐](peri-swarm-official-defaults-2026-11-21.md)、[subagents](peri-swarm-subagents-2026-11-27.md)；缺口：Loom 存量不做自动迁移；提供一次性离线导入脚本（`import_loom_state.py`，未对真实 Loom 生产快照验证）、engine 上的 delete/update 未验证；subagent 的 items/turns 仍 404，真实官方 SDK 未调用 subagents | 契约测试覆盖 list/update/delete/turns、POST update 与显式 404；真实 `openai@7.60.0` SDK 已对进程内网关执行 create/retrieve/update/turns.list 探针；持久未完成 turn 的 502 准入与取消状态持久化有单测；本轮补充 `prompt_cache_options:{}` 默认 30m、官方会话默认字段与环境 `none` 归一化、`{}` update 与无 body 同为 no-op；subagents list/retrieve 由真实临时 SQLite fixture 经 HTTP 覆盖 direct/nested/closed/hidden、分页与跨会话 404；本轮 #651：`agent.instructions`（字符串/`null`/对象）→ 422 `unsupported_contract`（`reason="frozen_at_session_create"`），`agent.model` 更新不受影响，未知 agent 字段仍 400，创建同 `logicalId` 不同 instructions → 409 由 HTTP 契约覆盖；[记录](swarm-issue-651-2026-12-01.md) |
| F-SWARM-013 | 源码存在 | [契约](../design/61-swarm-managed-api.md) | [源码](../../peri-swarm/src/actor/reader.rs)；[测试](../../peri-swarm/src/actor/reader_test.rs)、[审批与合并行](../../peri-swarm/src/actor/service_test.rs)、[回放与重连](../../peri-swarm/tests/it/actor_runtime_test.rs)；[证据](peri-swarm-agents-compat-item-granularity-2026-11-26.md)；缺口：历史多行真实回放、`afterSeq` 断线重连、审批折叠未实测 | ILOG-1..7 由进程内用例覆盖；真实单 turn `swarm_items` 3 行（2 message + 1 thought，0 持久 delta）；未验证项不构成验收 |
| F-SWARM-014 | 源码存在 | [契约](../design/61-swarm-managed-api.md) | [源码](../../peri-swarm/src/domain/official_item.rs)、[投影](../../peri-swarm/src/service/official_items.rs)；[测试](../../peri-swarm/src/domain/official_item_test.rs)、[投影用例](../../peri-swarm/src/service/official_items_test.rs)、[分页](../../peri-swarm/tests/it/items_pagination_test.rs)；[证据](peri-swarm-agents-compat-item-granularity-2026-11-26.md)；补充证据见下方官方 items 组分页验收；缺口：真实 SDK 只消费过消息项 | 四类官方投影、恢复行排除、悬挂调用状态、游标与回扫上限由用例覆盖；真实 `/items` 为 `raw=3 official=3` |
| F-SWARM-015 | 源码存在 | [契约](../design/61-swarm-managed-api.md) | [源码](../../peri-swarm/src/http/request.rs)、[受理](../../peri-swarm/src/actor/service.rs)、[错误](../../peri-swarm/src/domain/error.rs)；[测试](../../peri-swarm/tests/it/http_contract/official_cancel.rs)、[actor 取消](../../peri-swarm/src/actor/service_cancel_test.rs)、[领取与执行](../../peri-swarm/src/actor/service/turn_job.rs)、[flush 失败](../../peri-swarm/src/actor/reader_test.rs)；[证据](peri-swarm-agents-compat-item-granularity-2026-11-26.md)；缺口：真实宿主 30s 取消超时与重发失败的上游行为未验证；取消 turn 落库失败只记录日志 | 事件解析、202 收据、两类下发失败、管理冲突与取消 turn 保持 `cancelled` 由用例覆盖；真实宿主未跑 |
| F-SWARM-016 | 源码存在 | [契约](../design/61-swarm-managed-api.md) | [源码](../../peri-swarm/src/domain/official.rs)、[实时](../../peri-swarm/src/actor/reader.rs)、[回放](../../peri-swarm/src/service/mod.rs)；[测试](../../peri-swarm/src/actor/reader_test.rs)、[回放用例](../../peri-swarm/src/service/in_memory_test.rs)、[历史多行](../../peri-swarm/src/actor/service_test.rs)；[证据](peri-swarm-official-text-delta-2026-11-26.md)；缺口：reasoning delta 未实现；回放无 chunk 边界；历史同 itemId 多条 complete 行未测；added 首段去重未用真实客户端验证；关闭-广播窄竞态未复现 | 实时 85 chunk / 回放 1 条 336 字符全文 delta 在本地 Compose 单 turn 实测；`72c10cfe9` 上 lib 421 / it 115 / 27 ignored 与 PG 20 通过；未验证项不构成验收 |
| F-SWARM-018 | 源码存在 | [网关用量契约](../design/60-swarm-host.md) | [usage 领域](../../peri-swarm/src/domain/usage.rs)、[usage 聚合](../../peri-swarm/src/service/usage.rs)、[usage 投影](../../peri-swarm/src/actor/reader.rs)、[OTel](../../peri-swarm/src/telemetry.rs)、[HTTP 遥测](../../peri-swarm/src/http/telemetry.rs)、[部署 compose](../../deploy/docker-compose.yml)、[OpenObserve 初始化](../../deploy/init/openobserve-users.sh)；[测试](../../peri-swarm/src/domain/usage_test.rs)、[遥测配置](../../peri-swarm/src/telemetry_test.rs)、[访问日志](../../peri-swarm/src/http/telemetry_test.rs)；缺口：Agent metrics 未对真实网关做端到端验证；完整 Compose 栈未跑；Postgres usage SQL 未对真实数据库运行；p95 为 histogram 桶内近似；`openobserve-init` 不轮换密码、默认保留策略未配置；两副本 `service.instance.id` 未验证；5s shutdown 上限不完全可靠；usage 缺失/显式 0 与调用收据只在 mock/内存链路验证（真实 provider、真实 Postgres/Rivet、双版本互操作、官方 SDK 严格解析未验证） | 阶段 2 网关 460 unit + 127 integration passed / 29 ignored；阶段 3 480 unit + 128 integration（608 passed）/ 29 ignored，OTLP stub 收到三类信号且无敏感泄漏；隔离 compose project 验证 OpenObserve healthy、初始化幂等、OTLP 写入 200 可搜；未验证项不构成验收 |
| F-SWARM-019 | 源码存在 | [契约](../design/63-swarm-environments.md) | [源码](../../peri-swarm/src/http/handlers.rs)、[路由](../../peri-swarm/src/http/mod.rs)、[服务](../../peri-swarm/src/service/environments.rs)、[生产服务](../../peri-swarm/src/service/production.rs)、[集群适配器](../../peri-swarm/src/dispatch/cluster/client.rs)、[沙箱客户端](../../peri-swarm/src/sandbox/client.rs)、[响应领域](../../peri-swarm/src/domain/environment.rs)、[绑定哨兵](../../peri-swarm/src/store/mod.rs)；[测试](../../peri-swarm/tests/it/openai_environments_test.rs)、[文件 API 测试](../../peri-swarm/tests/it/openai_environments_files_test.rs)、[客户端测试](../../peri-swarm/src/sandbox/client_test.rs)、[状态映射](../../peri-swarm/src/service/environments.rs)、[内存分页](../../peri-swarm/src/store/memory_test.rs)、[SQL 哨兵](../../peri-swarm/src/store/postgres/sql_test.rs)；当前生产入口：[Rust Sandbox 服务](../../peri-sandbox-service/src/main.rs)（`peri-sandbox serve`）、[管理面与 v1 路由](../../peri-sandbox-service/src/v1/mod.rs)、[生命周期](../../peri-sandbox-service/src/lifecycle/mod.rs)、[MCP 代理](../../peri-sandbox-service/src/mcp/proxy.rs)、[文件桥](../../peri-sandbox-service/src/files/mod.rs)、[网关 native v1 客户端](../../peri-swarm/src/sandbox/client/native.rs)、[Mini 本机启动](../reference/swarm-mini.md)；[v1 路由测试](../../peri-sandbox-service/tests/standalone_v1.rs)、[MCP 代理测试](../../peri-sandbox-service/tests/mcp_proxy.rs)、[文件桥单测](../../peri-sandbox-service/src/files/bridge_test.rs)、[文件写入单测](../../peri-sandbox-service/src/files/write_test.rs)；缺口：未用真实官方 SDK 调用 environments；`files` 仅支持 inline create/list（`file_id`、下载、删除未实现），且未在真实 sandbox 内验证 `Read` 或官方 SDK files；会话删除后无独立属主标记；idle 回收、多副本同 id 竞争与 amd64 未验证 | Rust v1/Mini 本机证据见 [v1 验收](peri-sandbox-native-v1.md) 与 [Vault 验收](peri-sandbox-native-vault.md)；Bun 旧服务已在本变更中移除；以下为历史基线，不据此扩大部署验收。历史基线（本行结尾新增 Part B 范围说明）：lib 502 passed / 21 ignored、it 140 passed / 8 ignored（openai_environments 12 项覆盖官方形状、422 字段路径、分页与 `type` 过滤、状态投影、attach 与桥失败）；PG 契约 21 passed（真实 Compose PostgreSQL，含新增 keyset）；新增 `RivetSwarmService` 委派回归（此前真实栈落到 trait 默认裸 503）；真实 Compose 栈实测 201 pending → 桥 reserved → 会话复用同一 sandboxId → agent 经 MCP 执行 Bash（uid 10001，workspace 写入 `GATEWAY_MCP_OK`），items 记录 tool_call/tool_result，字段 422 / 空集合 201 / `files` 501；独立镜像跨容器验证 healthz、冷快照、真实 Bash、重启持久化、同 id 复用与 `deleteData` 后 404；[证据](peri-swarm-sandbox-service-2026-11-28.md)；未验证项不构成验收。本轮 #651：`openai_environments` 27 项覆盖 inline create/list、`file_id` 422、路径矩阵、分页、404/503/413、`reserved`+`runId`→`suspended`；`openai_hosted` 15 项覆盖公开 `cwd`=`workspacePath` 与 `none` 回落；TS `files.test.ts` 在桥侧覆盖路径/覆盖/非法 base64/超限/分页/符号链接。Rust 集成用 `SandboxStub` 替身，不是真实 sandbox E2E；[记录](swarm-issue-651-2026-12-01.md) |
| F-SWARM-020 | 源码存在 | [契约](../design/66-swarm-llm-gateway.md) | [实现](../../peri-swarm/src/http/openai.rs)、[路由](../../peri-swarm/src/http/mod.rs)、[配置](../../peri-swarm/src/config.rs)、[错误码](../../peri-swarm/src/domain/error.rs)、[部署接线](../../deploy/images/peri-swarm-entrypoint.sh)；[测试](../../peri-swarm/tests/it/openai_compat_test.rs)；缺口：未用真实 Respan 网关 + nginx + Compose 跑端到端；官方 OpenAI SDK 未实跑；客户端断开的取消时序未观测；多副本 settings 轮换未验证；`/v1/responses`、embeddings、`/v1/models/{id}` 未实现 | 基线：worktree `fix/sandbox-confinement`，HEAD `cc8d03d3c` 加本次未提交改动；`cargo test -p peri-swarm --lib` 514 passed / 22 ignored；`--test it openai_compat` 22 passed；`clippy -D warnings`、`fmt --check`、`check-changed.sh` exit 0。覆盖：401 门禁、别名列表不含 route、model 改写与 client key、SSE 字节一致、非流式、404/400、429 `Retry-After`、5xx/不可达归一、关闭开关 404、配置负例与 Debug 脱敏。未验证项不构成验收 |
| F-SWARM-023 | 源码存在（本机测试） | [契约](../design/63-swarm-environments.md#vault-与凭据) | [HTTP 面](../../peri-swarm/src/http/vaults.rs)、[请求解析](../../peri-swarm/src/http/vault_request.rs)、[领域服务](../../peri-swarm/src/vaults/service.rs)、[配额](../../peri-swarm/src/vaults/limits.rs)；[测试](../../peri-swarm/tests/it/http_vaults_test.rs)、[公开投影](../../peri-swarm/tests/it/http_vaults_test/vault_resource.rs)；缺口：未部署、未连真实 PostgreSQL 跑 Vault 契约、未用官方 SDK 对真实网关；归档与 archived-only 恢复未实现；外置场景交 [peri-e2e #10](https://github.com/KonghaYao/peri-e2e/issues/10)，未登记、未执行 | 未验收（待执行；本机 http_vaults 13 项与 http_contract 36 项退出 0，不构成部署验收） |
| F-SWARM-024 | 源码存在（本机测试） | [契约](../design/63-swarm-environments.md#vault-与凭据) | [加密](../../peri-swarm/src/vaults/crypto.rs)、[离线换钥](../../peri-swarm/src/store/postgres/vault_rekey.rs)、[启动门控](../../peri-swarm/src/config_vaults.rs)、[CLI](../../peri-swarm/src/main.rs)；[测试](../../peri-swarm/src/vaults/crypto_test.rs)、[rekey 单元](../../peri-swarm/src/store/postgres/vault_rekey_test.rs)、[状态库契约](../../peri-swarm/tests/it/state_store_vaults_test.rs)；缺口：真实 PostgreSQL 的 rekey/双表原子场景未运行（`PERI_TEST_POSTGRES_URL` 未提供），COMMIT 未知与失钥恢复只有替身证据；无在线 key ring；外置场景交 [peri-e2e #10](https://github.com/KonghaYao/peri-e2e/issues/10)，未登记、未执行 | 未验收（待执行；本机 crypto/config/store 单测退出 0，真实库 rekey 未执行） |
| F-SWARM-025 | 源码存在（本机测试） | [契约](../design/63-swarm-environments.md#vault-与凭据) | [装配意图](../../peri-swarm/src/http/session_vaults.rs)、[会话快照](../../peri-swarm/src/vaults/session.rs)、[挂载计划](../../peri-swarm/src/vaults/snapshot.rs)、[actor 挂载](../../peri-swarm/src/actor/vault_mount.rs)；[测试](../../peri-swarm/tests/it/session_vaults.rs)、[加密 AAD](../../peri-swarm/src/vaults/crypto_test.rs)；缺口：readiness 前置、专用环境与跨 owner 停止确认只在内存 store/严格桥接替身上验证；未接真实 Compose 双副本或真实 provider；Windows 上装配与存储层曾用宿主 `std::path::Path::is_absolute()` 判定沙箱命名空间路径并导致 16 项失败，现统一按 `vaults::session::is_absolute_workspace` 判定，Windows 复跑待 CI；外置场景交 [peri-e2e #10](https://github.com/KonghaYao/peri-e2e/issues/10)，未登记、未执行 | 基线：分支 `feat/sandbox-confinement-lifecycle`，HEAD `4aef910f7` 加本次未提交改动；Windows CI 汇总 13958 tests run：13942 passed、16 failed、185 skipped，16 项由 8 个竞态屏障 10 秒超时、7 个 `VaultError::SnapshotUnavailable`（HTTP 层为 `vault_snapshot_unavailable`）与 1 个 `VaultRuntimeUnavailable` 组成，根因是把沙箱命名空间路径交给宿主路径语义判定；修复后本机 macOS `cargo test -p peri-swarm --lib` 568 passed / 22 ignored、`--test it` 209 passed / 8 ignored，`fmt --all --check` 与 `clippy -D warnings` exit 0；默认并行运行存在已知抖动：修复后累计 30 次 `cargo test --test it` 中 2 次失败，均为 `session_vaults::recovery::opened_vault_needs_offline_drain_before_another_owner_can_recover` 的 `shutdown_all` 完整性断言（`recovery.rs:521`，`complete=false`），该用例单跑与 `--test-threads=1` 通过、nextest 进程隔离的 CI 未复现，机制未定位（ACP host 关闭偶发未收敛），属 cfg(unix) 测试隔离/时序风险，不涉及路径判定；Windows 未复跑，本机通过不等于 Windows 支持 Vault 执行；未验收（待执行） |
| F-SWARM-026 | 源码存在（本机测试） | [契约](../design/63-swarm-environments.md#vault-与凭据) | [Rust 私桥](../../peri-swarm/src/sandbox/vault.rs)、[wire DTO](../../peri-swarm/src/sandbox/vault_wire.rs)、[TLS 配置](../../peri-swarm/src/bootstrap_vaults/tls.rs)、[Rust Vault 服务](../../peri-sandbox-service/src/vault/)、[Linux 范围](../../peri-sandbox-service/src/vault/scope.rs)、[overlay](../../deploy/docker-compose.vaults.yml)、[nginx](../../deploy/config/nginx/vaults.conf)；[测试](../../peri-swarm/src/sandbox/vault_test.rs)、[Rust Vault 测试](../../peri-sandbox-service/src/vault/vault_test.rs)；缺口：未构建镜像、未启动 Compose、未跑真实 Linux cgroup v2/SRT 出站或两跳 TLS；TLS/overlay 仅静态解析；macOS Vault 执行禁用，跨主机不支持；外置场景交 [peri-e2e #10](https://github.com/KonghaYao/peri-e2e/issues/10)，未登记、未执行 | 未验收（待执行；本机 Rust Vault 测试退出 0；历史 Bun Vault 测试已随服务移除） |
| F-SWARM-027 | 源码存在（本机测试） | [契约](../design/62-swarm-registry.md) | [HTTP 面](../../peri-swarm/src/http/agents.rs)、[请求解析](../../peri-swarm/src/http/agent_request.rs)、[服务](../../peri-swarm/src/service/agents.rs)、[领域模型](../../peri-swarm/src/domain/agents.rs)；[HTTP 测试](../../peri-swarm/tests/it/http_agents_test.rs)、[领域用例](../../peri-swarm/src/domain/agents_test.rs)；缺口：未跑官方 SDK、未部署；真实 PG store 契约已跑（26 passed）；顶层 `agent_id` 已在 C2/F-SWARM-032 支持；嵌套 `agent.agent_id` 按决策保持 `400 unknown_field` | 未验收（本机验证通过；独立复验 it 258 passed / 8 ignored、http_agents 12 passed；SDK/部署未验证） |
| F-SWARM-028 | 源码存在（本机测试） | [契约](../design/62-swarm-registry.md) | [HTTP 面](../../peri-swarm/src/http/templates.rs)、[请求解析](../../peri-swarm/src/http/template_request.rs)、[服务](../../peri-swarm/src/service/templates.rs)、[领域模型](../../peri-swarm/src/domain/environment_template.rs)；[HTTP 测试](../../peri-swarm/tests/it/http_templates_test.rs)、[领域用例](../../peri-swarm/src/domain/environment_template_test.rs)；缺口：模板不应用到沙箱，`environment_template_id` 引用仍 422；未跑官方 SDK、未部署 | 未验收（本机验证通过；独立复验 it 258 passed / 8 ignored、http_templates 9 passed；模板不应用与 SDK/部署未验证） |
| F-SWARM-029 | 源码存在（本机测试） | [契约](../design/62-swarm-registry.md) | [cron](../../peri-swarm/src/scheduler/cron.rs)、[调度](../../peri-swarm/src/scheduler/mod.rs)、[HTTP 面](../../peri-swarm/src/http/automations.rs)；[cron 用例](../../peri-swarm/src/scheduler/cron_test.rs)、[投递用例](../../peri-swarm/src/scheduler/delivery_test.rs)、[HTTP 测试](../../peri-swarm/tests/it/http_automations_test.rs)；缺口：未在真实进程跑 tick、未起停服务验证 SIGTERM 排空、未用官方 SDK；DST 只按 croner 4.0.1 单测 | 未验收（本机验证通过；独立复验 scheduler 28 passed、http_automations 14 passed；真实进程 tick/SIGTERM 与 SDK 未验证） |
| F-SWARM-030 | 源码存在（本机测试） | [契约](../design/62-swarm-registry.md) | [投递](../../peri-swarm/src/scheduler/delivery.rs)、[调度](../../peri-swarm/src/scheduler/mod.rs)、[HTTP 面](../../peri-swarm/src/http/automations.rs)；[投递用例](../../peri-swarm/src/scheduler/delivery_test.rs)、[HTTP 测试](../../peri-swarm/tests/it/http_automations_test.rs)；缺口：未对真实 SwarmService/宿主投递，目标失败仅在投递时观察、无 watcher；未验证 `completed` 与 agent 工作完成的差异；未用官方 SDK | 未验收（本机验证通过；独立复验 http_automations 14 passed；真实宿主投递与 SDK 未验证） |
| F-SWARM-031 | 源码存在（本机测试） | [契约](../design/62-swarm-registry.md) | [PG claim](../../peri-swarm/src/store/postgres/automations.rs)、[memory store](../../peri-swarm/src/store/memory_v3.rs)、[调度](../../peri-swarm/src/scheduler/mod.rs)；[memory 用例](../../peri-swarm/src/store/memory_v3_test.rs)、[PG ignored 用例](../../peri-swarm/src/store/postgres/automations_test.rs)；缺口：多副本实机 claim 竞争与 SIGTERM 未验证 | 未验收（本机验证通过；memory v3 12 项、scheduler 28 项；真实 PG `--ignored store::postgres` 26 passed 覆盖 claim/CAS/occurrence 唯一/lease/attempts/级联；双副本实机未验证） |
| F-SWARM-032 | 已实现创建、附着与投递，组合验收未完成 | [契约](../design/61-swarm-managed-api.md#保存的-agent-如何绑定到会话) | [创建与附着](../../peri-swarm/src/actor/service/create.rs)、[选择器](../../peri-swarm/src/domain/session_agent.rs)、[会话解析](../../peri-swarm/src/service/session_agent.rs)、[请求解析](../../peri-swarm/src/http/request.rs)、[共享可应用性](../../peri-swarm/src/service/agents.rs)、[列表 SQL](../../peri-swarm/src/store/postgres/sql.rs)、[live 快照](../../peri-swarm/src/actor/reader/turns.rs)、[automation 投递](../../peri-swarm/src/scheduler/delivery.rs)；[领域用例](../../peri-swarm/src/domain/session_agent_test.rs)、[服务用例](../../peri-swarm/src/service/session_agent_test.rs)、[请求用例](../../peri-swarm/src/http/request/session_agent_tests.rs)、[HTTP×memory](../../peri-swarm/tests/it/http_agents_test/session_agent.rs)、[Vault 回归](../../peri-swarm/tests/it/session_vaults/agent_guard.rs)、[memory store](../../peri-swarm/src/store/memory_session_agent_test.rs)、[PG 契约（ignored）](../../peri-swarm/src/store/postgres/integration_test.rs)、[automation 投递用例](../../peri-swarm/src/scheduler/delivery_saved_test.rs)、[automation HTTP](../../peri-swarm/tests/it/http_automations_test/saved_agent.rs)、[两库 C3（ignored）](../../peri-swarm/tests/it/state_store_agent_sessions_test.rs)；inline `agent.tools` 覆盖原样写入会话行（受支持形状的 `allowed_tools`、`require_approval`、`defer_loading` 不丢失）；`allowed_tools` 由宿主强制执行，`{read_only:true}` → `422`，旧对象形状在 attach/恢复时转发为 `[]` 并打 `mcp.tool_policy` 警告（行不改写，幂等）；inline override 可整份替换声明（既有契约，不是收窄漏洞）；公开投影仍只回显历史数组形式（对象形式为 `null`，该回显不是执行策略）；`agent_id:"root"` 恒 `404 unknown_agent`。automation `new_session` 的 saved target 已在 C3 复用同一 `SavedAgentSelection`：scheduler 不装配 Agents 端口，首次投递读 live 并冻结，重试 attach 已存快照，下一 invocation 读编辑后的定义。缺口：交互式 create/reopen/recovery 双库 host 级 ignored 用例已在本机一次性隔离 role/库通过（1 passed / 0 failed，1.13s；[记录](peri-swarm-agent-sessions-v4.md)），automation + 双库组合未验证；未跑官方 SDK、真实 Rivet engine；真实 PostgreSQL `--ignored store::postgres` 44 项（含 v4 迁移、过滤/游标/EXPLAIN）已在临时 role/db 通过 | 目标/未验收（交互式双库已通过；automation + 双库未验证；[本机 C2/C3 证据](peri-swarm-agent-sessions-v4.md)；真实 PG 44 passed） |

Part B（基线 `a5170b1c4` 加本次工作树变更）：[会话生命周期用例](../../peri-swarm/tests/it/openai_hosted_lifecycle_test.rs)覆盖 hosted GET 的实时状态和运行 ID、桥失败降级、`sessions.list` 仍为 `state=null`、空 update 无桥请求，以及单会话和共享会话删除。[环境删除用例](../../peri-swarm/tests/it/openai_environments_delete_test.rs)覆盖哨兵、重复 404、引用 409、桥失败保留绑定及桥 404；[内存 store 用例](../../peri-swarm/src/store/memory_test_environments.rs)核对引用而非属主。本地 `peri-swarm` 全套为 510 单测、150 集成通过，29 条 ignored；其中两组环境/hosted 集成 29 条、桥客户端 11 条也分别通过。真实 PostgreSQL 删除与真实桥的启停未在本轮执行。历史记录中的两条 `logical-env-state-*` 绑定尚未在本轮处理：上线后由运营确认无会话引用且桥返回 `404 sandbox_not_found`，再用新 DELETE 清理。

Repair round 1（基线 `a5170b1c4` 加本次工作树修复）：hosted/environment HTTP 集成 33 条通过，覆盖身份或 `runId` 无效时的降级、DELETE 的两类 404、未配置桥时保留绑定、会话停机失败仍删除以及删除非属主。桥客户端、内存引用与两条预留后写入失败的清理检查共 16 条通过。`peri-swarm` 全套为 512 单测、154 集成通过，0 失败、30 条 ignored。新增的 [PostgreSQL 条件删除契约](../../peri-swarm/src/store/postgres/contract_test/mod.rs) 已编译；因未配置 `PERI_TEST_POSTGRES_URL`，未连接真实数据库执行。

独立复验补充（同一基线）：在真实 Compose PostgreSQL 的私有 schema 上执行了条件删除契约（hosted 引用保留绑定、非 hosted 不计数、无引用删除一次、第二次返回 false，fixture 已 `DROP`）；A–E 检查通过。真实 Bun 桥启停、真实 SRT、浏览器 UI 与镜像重建仍留待上线验收。

Live acceptance（基线 `a5170b1c4` 加本次工作树变更，2026-11-29）：以 `--no-cache` 重建 `rust-build-peri` 阶段、重建 `peri-sandbox:local` 并强制重建 `peri-sandbox` 容器后执行。镜像内 `/usr/local/bin/peri mcp-start --help` 含 `--confine-to-workspace`，容器内运行进程的命令行确认为 `peri mcp-start peri --capability workspace --stdio --confine-to-workspace --workspace …`。在容器内用真实 MCP 协议调用 workspace 工具：`Write /tmp/peri-confine-escape.txt`、`Write ../escape-rel.txt`、经 `link -> /tmp` 符号链接写入以及 `Read /etc/hostname` 均返回 `path is outside the workspace root … use a relative path`，且目标文件不存在；相对路径 `rel.txt` 与工作区内含 `sub/../` 的绝对路径均成功。经 peri-chat（`POST /api/conversations`、`POST /api/conversations/{id}/messages`）的真实 turn 中，模型对 `/tmp/peri-escape-live.txt` 的 Write 返回同一错误，`rel-live.txt` 写入并读回 `ok-live`；网关 `GET /v1/agents/sessions/{id}` 采样到 `cold → starting → ready`（`runId run_3dd2f0f7…`），浏览器中沙箱面板的状态值渲染为 `就绪`、Run ID、sandboxId 与 workspacePath。会话 DELETE 后，桥内匹配进程数 13 → 0，workspace 文件仍保留；store 事务会 reassign 或删除绑定，因此随后环境 GET/DELETE 为 404 属预期（纠正早前“会话删除保留绑定”的记述）。环境 DELETE 实时路径：有会话引用时 409 `environment_in_use`，会话删除后 404，预留未启动且无引用时 200 `{deleted:true}`；两条 `logical-env-state-*` 历史绑定已按此清理，环境列表归零。peri-chat 创建失败清理用隔离 mock 上游验证：environment 201、session 500（SDK 重试两次）、随后 `DELETE /v1/agents/environments/env_mock_1` 200，接口返回 502 且未持久化会话。清理后桥 `bindings.json` 为空、本地会话 6 + 2 hidden、上游列表 206 不变。未验证：真实 SRT/systemd/macOS provider 的非容器启动、amd64、registry/TLS、多副本同 id 竞争、环境 DELETE 的 TOCTOU 窗口、`observe_detail` 响应体上限与降级告警的完整口径；Grep 与 Bash 不受工作区约束。

### Swarm Agents / 环境模板 / 自动化（2026-11-28）

基线 `bc2d33cf7` 加本次工作树变更；Rust 命令统一经 `./scripts/cargo-rmcp-patched.sh` 运行。
独立验证实测（2026-11-28，同一工作树，基线 `bc2d33cf7` + 未提交变更）：
`fmt --check` 退出 0；`clippy --locked -p peri-swarm --all-targets -- -D warnings` 退出 0；
**历史基线（不是当前 C2 计数）**：`test --locked -p peri-swarm` 为 lib 668 passed / 26 ignored、
集成 258 passed / 8 ignored、0 failed；
`test --lib scheduler` 28 passed；`test --lib store::memory_v3` 12 passed；
`test --test it http_agents` 12 passed、`http_templates` 9 passed、`http_automations` 14 passed、
`http_route_precedence` 3 passed；`test --test it http_vaults_test::methods_media_types…` 1 passed。
真实 PostgreSQL（临时 role/db @ 127.0.0.1:5432，`PERI_TEST_POSTGRES_URL` 临时设置，验后丢弃）：
`schema::tests::migration` 7 passed（v1→3、v2→3、并发双开、版本写失败回滚、索引修复/漂移拒绝）；
`--ignored store::postgres` 26 passed（含 claim/CAS、occurrence 唯一、lease/attempts、级联删除）；
部署两库集成 it 通过。
WP4 文档检查：`python3 scripts/check-feature-catalog.py` PASS（仅结构与目标，不是运行时验收）；
`git diff --check` 退出 0；`bash scripts/check-file-size.sh` 退出 1（扫描 4009 个文件、67 个超阈值，
均为既存；含 `bootstrap.rs` 1044 行；本机需把 ripgrep 加入 `PATH`，mise shim 失效）。
新增覆盖：`once + existing_session` 目标失败后 automation 为 `paused` +
`pause_reason=target_session_failed` 且 resume 可再次投递；completed one-time 仅由该失败原因重开；
409 `agent_in_use` 的 details 带 `automation_id`/`count`；禁用开关下两个 list 路由的 malformed
query 仍返回 503。

未执行：未启动外部 Rivet/工作区做手工冒烟；未用官方 SDK 实跑；未验证多副本实机 claim 竞争、
SIGTERM 排空与 `Idempotency-Key`。故 F-SWARM-027..031 仍记为“未验收”。

### 沙箱环境块工作目录修复（2026-11-29）

hosted 会话的环境块原先按会话 `cwd`（网关宿主路径）渲染，与 workspace 工具实际
执行的沙箱根不一致。网关现在在内部 `workspace` 条目的
`_meta["peri.workspacePath"]` 携带绑定路径，ACP 只把它用于环境块渲染；会话 `cwd`
与 MCP 流量不变。真实 peri-chat turn 中环境块、`pwd` 与 `sandbox.workspacePath`
三者逐字符相等，会话 `cwd` 仍为 `/var/lib/peri-swarm/workspace/<id>`；证据与
残余见 [验收记录](swarm-sandbox-prompt-cwd-2026-11-29.md)。

### PR #632 CodeRabbit 修复（2026-11-29）

在 `feat/sandbox-confinement-lifecycle` 上分两轮修复评审问题：

1. **Glob 符号链接前缀越界**：[Glob 工具](../../mcp-packages/workspace/src/filesystem/glob/glob_files_tool.rs) 在 confined 模式下对收窄后的实际遍历根重新 `canonicalize`，并校验仍以 canonical **工作区根**（而非搜索根 `search_root`）为前缀；越界返回既有 `path is outside the workspace root …` 约束错误，遍历根不存在时回退全遍历，其它解析错误返回 `Unresolved`。非 confined 行为不变，工作区内 symlink 前缀（含跨子目录）仍可收窄。回归用例在 [glob_more_test.rs](../../mcp-packages/workspace/src/filesystem/glob_more_test.rs)：`test_glob_confined_rejects_symlink_prefix_escape`（覆盖不传 `path` 与 `path="."`）、`test_glob_confined_allows_symlink_prefix_inside_workspace`、`test_glob_confined_symlink_prefix_from_subdirectory_stays_inside_workspace`、`test_glob_unconfined_traverses_symlink_prefix_outside`。
2. **create_session 持久化失败后的清理策略**：[service.rs](../../peri-swarm/src/actor/service.rs) 在新预留的 hosted create 报错后分类处理：`Conflict`（确定性回滚）直接释放本次预留；其它错误复核会话行——行引用本次预留的环境则保留，引用其它环境则释放本次预留，复核不存在或读失败（`COMMIT` 结果未知）保留沙箱；错误映射不变。用例 `test_create_session_keeps_sandbox_when_the_hosted_commit_landed_despite_an_error`、`test_create_session_releases_the_reservation_when_the_visible_row_belongs_to_another_environment`、`test_create_session_releases_the_reservation_after_a_deterministic_conflict`、`test_create_session_keeps_sandbox_when_absence_cannot_prove_the_commit_rolled_back`、`test_create_session_keeps_sandbox_when_the_recheck_read_fails`。
3. **delete_session 仅在 binding 不存在时关闭沙箱**：删除事务后 `Ok(Some(_))` 一律不关闭（含同 id 替换会话并发 create 重新占用 binding），`Err(_)` 告警且不关闭。用例 `test_delete_session_stops_the_sandbox_when_the_binding_is_gone`、`test_delete_session_keeps_the_sandbox_when_the_binding_moved_to_another_session`、`test_delete_session_keeps_the_sandbox_when_a_same_id_replacement_reoccupied_the_binding`，均在同一 [cleanup 测试文件](../../peri-swarm/src/service/environments_cleanup_test.rs) 用假 store/client 记录停机调用。

验证（本地 macOS arm64，未重跑真实 Compose/PostgreSQL/桥）：`cargo fmt --all -- --check` 通过；`./scripts/cargo-rmcp-patched.sh clippy -p peri-mcp-workspace -p peri-swarm --all-targets -- -D warnings` 通过；`test -p peri-mcp-workspace` 504 passed / 2 ignored（glob 过滤 78 passed）；`test -p peri-swarm` 521 lib passed / 22 ignored + 156 integration passed / 8 ignored。残余：同 id 替换竞争由 store 钩子模拟状态，未跑多副本真实竞争；PostgreSQL 契约与真实桥启停未在本轮执行。

### PR #614 Swarm 补充验收

基线为 `bca78fb1b` 加本次补丁。以下均用本地 fixture，未重跑真实 Compose / Rivet 链路。

- F-SWARM-001/004：用 [准入回归](../../peri-swarm/src/actor/service_admission_test.rs) 暂停第一条 user item 的写入，验证竞争输入无收据且可在空闲后用原键重试。
- F-SWARM-003/014：该基线的 [分页回归](../../peri-swarm/tests/it/items_official_pagination_test.rs) 当时保持首个原始页和游标，只前探 `data`；实际 `openai@7.60.0` 对进程内 HTTP 网关迭代，升降序均能跨过纯内部页并读到完整答案。组分页的新契约见下一节。
- F-SWARM-016：[广播回归](../../peri-swarm/src/actor/reader_broadcast_test.rs) 验证发送期间关闭方不能取走 stream、引入帧不重复，以及无订阅者时完成行补发；不代替真实客户端并发验证。

### F-SWARM-003/014 官方 items 组分页验收

基线为 `b9fd1a293` 加本次补丁。测试使用进程内 HTTP 与 Memory store；SDK 探针使用真实
`openai@7.60.0` 访问本地监听端口。本轮未覆盖真实 Postgres、Rivet 或 Compose。

1. [跨页整组](../../peri-swarm/tests/it/items_official_pagination_test.rs)：升序 `afterSeq` 在
   两代 assistant 帧之间时仍返回全组、正文与整页读取一致，`nextCursor` 为组最大 `seq`；降序续页不重选该组。
2. [逐页投影回归](../../peri-swarm/tests/it/items_official_pagination_test.rs)：十组 thought
   多帧与 receipt 交错，`limit=11` 从 `nextCursor=21` 续读与直接 `after=31` 的 answer 正文和 `turn_id` 一致。
3. [请求预算](../../peri-swarm/tests/it/items_official_pagination_test.rs)：第 101 页才有投影时
   返回 `422 items_scan_limit`、无部分页或游标，第 100 页可成功；累计或单组超过 2000 行不返回残组。
4. [读取失败](../../peri-swarm/src/service/official_items_paging_test.rs)：第二存储页或 turn 历史读失败均整页
   返回 `502`；首页有投影不探页；空页游标不推进时返回扫描错误。
5. [SDK 分页探针](../../peri-swarm/scripts/sdk_items_pagination_test.mjs)：升降序分别用原生 `nextCursor`、
   SDK `data` 末项 id 或交替游标遍历，官方 id 不重不漏；SDK 可重扫内部原始行。
6. [SDK 会话 E2E 断言](../../peri-swarm/scripts/sdk_sessions_e2e.mjs)：`data.length <= min(limit, 原始组数)`、
   `data` id 唯一且来自 `items`；有续页时 `nextCursor` 等于末组最大 `seq`，否则为 `null`。
   已用提取函数体的最小 harness 实际执行 `assertOfficialItems`：正常合并页不抛错、
   `data.length <= min(limit, rawItemCount)`、`nextCursor` 为末组最大 `seq`；未跑真实网关。
7. [升序并发追加](../../peri-swarm/src/service/official_items_paging_test.rs)：请求开始 `lastItemSeq=2`，
   每次读页前追加一条独立 receipt；响应 200、只读 1 页、游标停在 2 且不追尾（上限为 100 页）。
8. [组增长去重](../../peri-swarm/src/service/official_items_paging_test.rs)：首读后向无正文 thought
   追加第 4 帧并追加 answer 5；同一响应 `seq=[2,3,4,5]` 唯一。1000 行组增长后只新增 1 帧，
   重复行不把纳入量推到 2000 以上，也不误报 `items_scan_limit`。
9. [SDK 重扫预算差异](../../peri-swarm/tests/it/items_official_pagination_test.rs)：
   `official_pagination::openai_sdk_iterates_past_internal_only_pages`（`#[ignore]`，需 Node.js 与
   `openai@7.60.0`）的脚本在 7 行 fixture 上让真实 SDK 迭代，断言 SDK 从 `data` 末项 id 续页
   会重读内部 receipt 原始行（原始 `seq` 序列出现重复读取）；不覆盖纳入预算。
   SDK 续页因此可能比原生 `nextCursor` 更早触发 `items_scan_limit` 属基于重扫行为的推断，
   本轮未实测 2000 行预算边界，也未在真实 Postgres、Compose 或全链路 E2E 上验证。

### F-TASK-001 补充验收

基线为 `a2c0149` 加本次补丁。在受控本地文件和网页工具上，Luna 将 14/14 个调查委派给 explorer，另 4/4 个已知位置查询或改代码的对照任务均选对执行者。四个交付任务覆盖本地追踪、网页查证、混合核对和网页不可用。首次 3/4 满足取证要求，同一子会话补回混合核对的源码定位后达到 4/4。该模拟未测生产流量、实际联网或后台任务生命周期。

### F-SWARM-018 观测与查询验收

基线为 `feat/peri-swarm-observability` 的提交序列 `a9e544afb`（usage + Agent metrics）→
`9e15c3fae`（OTel）→ `92d61f52d`（OpenObserve 部署）。本节记录各阶段门禁与隔离部署
探针；本节文档变更本身未重跑这些检查。

1. **usage 与 Agent metrics**：网关在 `token_stats=true` 时投影并累加 `usage_update`；
   回放过滤保留，重连不重复计数。`input_tokens = inputTokens - cacheReadTokens -
   cacheCreationTokens`（饱和减），`total_tokens` 为 input/output/cache_read/cache_creation
   之和；`context_used`/`context_size`、`model`、`request_id` 取最新观测，`calls` 累加；
   缺 `_meta` 时只写 context，不伪造 token。每次非 replay usage 立即 upsert，后续写入用
   COALESCE 保留已存值；turn 终止写累计值，实时 `turn.completed`/`turn.failed` 与
   `turns.retrieve` 一致。`sessions.retrieve`（及 create/update 回读）聚合该会话的持久
   turn；`sessions.list` 保持 `usage:null`。
   `GET /v1/agents/metrics?start_time=<us>&end_time=<us>&limit=N` 在 auth guard 内：默认
   最近 24 小时、窗口上限 31 天、`limit` 1..=500、`start_time > end_time` → 400；按会话
   返回 input/output/cache read/cache create/total/turns/calls/last_active_at，`totals`
   覆盖整窗，`truncated` 表示扫描达到上限；没有任何 usage 事实的会话不出现，不显示 0。
   已知缺口：Postgres usage SQL 未对真实数据库运行；`usage_update` 合并进 root turn 的
   边角未单测。
2. **OTel**：标准 OTel 环境变量驱动，未设置 endpoint 或 `OTEL_SDK_DISABLED=true` 时
   no-op（不建连、不报错）。traces、metrics、logs 三类信号走 OTLP/HTTP；`service.name`
   默认 `peri-swarm`，`service.instance.id` 为 `HOSTNAME:pid`，不是共享 machine-id。
   Provider 是进程局部的；`main` 持有 guard 到 `run()` 返回之后，Drop 时 5 秒有界 flush
   （current-thread runtime 下该上限不完全可靠）。HTTP middleware 不读/不缓冲 body；
   `/healthz` 完全跳过；`/events` 不计入延迟直方图。指标为
   `peri_swarm.http.server.requests` 与 `peri_swarm.http.server.duration`。访问日志只含
   method、route、status、duration_ms、session_id、request_id；不记录 header/query/body/
   `Authorization`/`Cookie`/幂等键。阶段 3 的 OTLP stub 收到三类信号，未发现敏感信息泄漏，
   SSE 未被包裹。
3. **OpenObserve 部署**：镜像 `openobserve/openobserve:v1.2.0`（由 `OPENOBSERVE_TAG`
   固定）；一次性 `curlimages/curl:8.11.1` 初始化容器；镜像无 shell/curl/wget/nc/busybox，
   healthcheck 用 `/openobserve node metrics`；命名卷 `openobserve-data`；默认发布
   `${OPENOBSERVE_PUBLISH_HOST:-127.0.0.1}:${OPENOBSERVE_PORT:-5080}:5080`；
   `restart: unless-stopped`、`no-new-privileges`。初始化脚本幂等创建
   `peri-swarm-ingest`（OTLP 写入），OSS v1.2.0 只能创建 admin 账号。网关没有硬
   `depends_on` OpenObserve，OOM/重启不阻塞网关。隔离 compose project 验证：
   `compose config --quiet` 通过；`openobserve` healthy；初始化幂等；错误 root 密码
   401 且非零退出；OTLP logs 写入 200 且可搜；`down -v` 清理成功。未跑完整栈、
   默认 5080 与保留策略。
4. **门禁命令与结果**：

```bash
./scripts/cargo-rmcp-patched.sh fmt --check
./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings
./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm
```

阶段 2 网关 460 unit + 127 integration passed，29 ignored（21 需 `PERI_TEST_POSTGRES_URL`，
8 外部/Rivet），fmt/clippy 通过；阶段 3 480 unit + 128 integration（608 passed）/ 29
ignored，fmt/clippy 通过。以上为阶段记录，本轮文档变更未重跑。

5. **usage 缺失 vs 显式 0（2026-12-07 追加）**：`ObserveEvent::LlmCallEnd.usage` 改为
   `Option<TokenUsage>`（provider 缺失不再折叠为 0；成功/失败路径都保留 `None`；
   `request_id` 独立）；新增客户端能力 `peri.usageCoverage`（默认 false）。只有同时协商
   `peri.tokenStats` 与 `peri.usageCoverage` 时，`usage=None` 的调用才发一条
   `UsageUpdate` 收据（`used=0`/`size` 为 ACP 占位、`_meta.tokensReported=false`，只带
   `model`/`requestId`，不写 token 字段；只协商其一时不发）。**有意的 wire 变化**：基线
   对无 usage 的调用会发 `used=0` 的数值帧（`reason.rs` 曾把缺失折叠成 `Some(0,0)`），
   本变更起该调用不再发数值帧——未协商 `usageCoverage` 的客户端不再收到这条 0 帧，
   其余帧形状不变。`turn.usage` 新增 `model_calls`（全部已观察调用，含收据/失败/子
   Agent 转发）、`request_ids`（最近 32 个，越界从队首丢弃并计 `request_ids_omitted`）
   与派生 `coverage`（`complete`/`partial`/`none`/`unknown`）；`calls` 保持「有 token
   上报的调用数」旧语义。四组输入（缺失/缺失、0/0、缺失/33、22/33）分别得到
   `calls` 缺省+`model_calls=2`+`total` 缺省+`coverage=none`、`2/2/0/complete`、
   `1/2/33/partial`、`2/2/55/complete`；旧 `usage_json` 照常解码，聚合把无
   `model_calls` 的旧行计入 `turns_without_model_calls` 并令 `coverage=unknown`
   （`model_calls` 只是下限）。辅助调用（标题/预测/compact）不在 turn 计量范围，子
   Agent 调用并入父 turn、`request_ids` 可能混合 root/child。TUI 与 cli_print 忽略
   `tokensReported=false` 收据（不写 0 token/cache）；Langfuse 两处转换不再伪造 0 计费。
   无 schema/列变更、无新依赖。验收证据：[`swarm-usage-coverage-2026-12-07.md`](swarm-usage-coverage-2026-12-07.md)
   （四组输入、旧行、投影逐帧持久化与门禁命令）。未验证：真实
   provider 无 usage 的端到端、真实 Postgres/Rivet、双版本二进制互操作、官方 SDK
   严格解析收据-only turn。以上缺口不构成验收。

明确缺口：真实网关 Agent metrics 端到端、完整 Compose 栈、Postgres usage SQL 实跑、
p95 精确性均未验证；`openobserve-init` 不轮换密码、默认保留策略未配置；两副本
`service.instance.id` 未在真实 Compose 下核对；OTel 5 秒 shutdown 上限不完全可靠。
以上缺口不构成验收。

### 历史验收：WASM ACP（已退役）

以下结果产生于 `peri-wasm` 与 Emscripten/WASM 构建链移除前（2026-11-24），只作历史证据；当前仓库不含该构建链，不能据此声称现行为仍通过。原验收基线由 Git 历史保留。

在 PostgreSQL 19 上，SDK 已分别通过 TCP 和 Neon 兼容 HTTP 验证。两个独立 Bun 进程运行完整 WASM ACP，
前一进程通过 `session/new` 创建会话，后一进程通过 `session/resume` 恢复了相同 ID。
完整 WASM ACP 的会话与生命周期 smoke 均通过，覆盖两个连接独立取消、正常关闭及重启后的回复回放。
打包 SDK 的 WASM 集成测试通过 2 项、24 个断言。
空投递队列的 WASM 修正也经过原生 `peri-agent --lib` 验证，1,603 项通过、5 项忽略。


## 历史记录的验收边界

旧任务曾混合记录原始现象、已实施修复和未复验的组合场景。下表保留会影响当前验收结论的区别。复现时使用当前能力与版本；有新证据时更新对应功能行或现有工单。旧现场描述不能单独证明当前仍有缺陷。[原始记录目录](https://github.com/KonghaYao/peri/tree/d4ea19c72b401786440c54879c0002c9c05aa7a6/spec/issues)

| 场景 | 可直接沿用的证据，及仍需独立验证的部分 |
| --- | --- |
| 中断与重新进入 | 历史 SQL 样例缺少可重跑日志。真实进程退出、SQLite 提交边界、远端 MQ 短时查询失败、显式 Stop 与 child 迟到结果需分别核对接纳、归属和去重。[恢复设计](../design/17-session-durability.md) |
| 真正的异步与取消 | 核对真实 MCP producer、背压与无响应连接下取消的耗时及 wire 通知；并发关闭根与 child 后，区分工具停止、结果入库和父会话收到结果。Monitor 离线通知、强制 abort 后的 unknown 状态、事件缺口重同步仍依赖相应场景。[异步任务](../design/16-session-async-tasks.md) · [Monitor](../design/26-monitor-mcp.md) |
| 长会话资源与回读 | 限制容器资源后反复恢复、并发委派、取消和滚动，核对 RSS/heap、对象和任务能否释放；已确认正文仍可回读。成功/失败绑定读取、继承段 rewind、未确保持久化工具卡与不同 child 的历史区间须分别核对。[已有恢复记录](history-restore-scroll.md) · [#447](https://github.com/KonghaYao/peri/issues/447) |
| 模型与上下文 | 核对超长输入准入、真实模型首次委派及 Compact 后能否回查原工具输出。默认日志应能把 provider/工具/child/workflow 的失败关联到特定执行；缺失证据仍显示未知。[模型协议](../design/06-model-adapters.md) · [Compact](../design/18-context-compaction.md) |
| 终端交互与图片 | 已有用户路径矩阵。真实终端中 Enter/Stop/立即重提、同名子任务、审批抢占、窄屏鼠标和加载状态应按会话核对；子面板图片像素、键鼠与滚出清理见 [#591 终端实测](591-terminal-acceptance.md)。冷恢复后的真实视觉模型输入另行验收。[TUI 场景](tui-integration-cases/README.md) · [#591](https://github.com/KonghaYao/peri/issues/591) |
| MCP 单出口与 Apps | 单出口实现及批准条件有记录。真实 Sandbox 断连、重连、冻结会话回滚及首轮模型视图须独立实测。Apps 并发旧别名、单记录及跨 namespace 的字节保留和过期结果另查。[单出口](../design/23-mcp-builtin-routing.md) · [Apps](../design/25-mcp-app-relay.md) |
| Workflow 与可观测性 | 已有脚本和离线 artifact 证据；真实审批拒绝/超时、第三方 Deferred MCP、运行取消与总预算仍按工单验收。Langfuse spool 需要保留慢网、大消息、Windows 锁与退出后 Pending 的证据边界。[脚本测试](workflow-codemode-tool-2026-11-22.md) · [#495](https://github.com/KonghaYao/peri/issues/495) · [#568](https://github.com/KonghaYao/peri/issues/568) |
| 托管部署、Vault 与模型网关 | 已保存 Agent 的双库重开已有记录。automation 双库投递与多副本故障、Vault 的 Linux/TLS/真实 provider 链路、审批和跨进程恢复需独立验收。模型网关在线注册面是批准目标，已有 Compose 数据面不能证明它完成。[会话快照](peri-swarm-agent-sessions-v4.md) · [Vault](../design/63-swarm-environments.md) · [网关](../design/66-swarm-llm-gateway.md) |
| Swarm 环境文件 | 文件读写隔离修复与分页成本分开。列表仍可能逐页扫描整棵树，增量索引和服务端游标尚待裁决。可用真实大目录记录每页遍历与排序成本。[专项核验](swarm-issue-651-2026-12-01.md) · [#651](https://github.com/KonghaYao/peri/issues/651) |
