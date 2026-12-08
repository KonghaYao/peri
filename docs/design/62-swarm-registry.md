# Swarm 注册表与自动化投递

> 状态：现行设计。Agent 定义、环境模板、Automation 与 Invocation 属于 Swarm 状态库。调度器只处理定时及手动投递，目标会话交给 [Swarm 宿主](60-swarm-host.md) 执行。定时投递与[会话调度](65-swarm-session-scheduling.md)各自管理自己的生命周期。[HTTP 入口](../../peri-swarm/src/http/mod.rs) · [状态库模型](../../peri-swarm/src/store/postgres)

## 已保存的资源何时生效

| 资源 | 接口与持久含义 | 应用边界 |
| --- | --- | --- |
| Agent 定义 | `/v1/agents` 保存模型、工具、推理及其他公开配置。更新按字段处理，metadata 整体替换；删除被自动化引用的 Agent 返回 `409 agent_in_use`。 | 资源可保存的定义比运行时可执行的子集宽。交互式创建与自动化 new_session 的首次投递共用会话 owner 的选择器，读取 live 定义一次并冻结为会话快照。 |
| 环境模板 | `/v1/agents/environments/templates` 保存声明式元数据、网络约束、包列表及已引用的技能。 | 非空 env、setup commands、文件、插件、内联技能拒绝。创建环境尚不能把非空 template ID 实例化为沙箱。 |
| Automation | `/v1/agents/automations` 保存 once 或 periodic 调度和目标；周期为五字段 cron 与 IANA 时区。 | 新建会话目标须满足宿主支持的模型、MCP 与环境能力；已有会话目标提供 session ID 和待投递文本。 |
| Invocation | 自动触发或显式运行生成的一次投递记录，关联 automation、来源和目标 session。 | completed 表示目标已接收请求；模型输出或工具成功与否由对应 turn 给出。 |

声明与执行间若出现不支持的配置，API 明确拒绝。例如自动化目标使用未实现的 multi-agent 配置、要求部署不支持的工具或非空 hosted override，不能部分应用。若已经保存的引用在首次投递前被改成不兼容，单次 invocation 记录 `agent_config_unsupported`。调度器只传选择器；同一 invocation 重试附着原快照，下一次 invocation 才读取编辑后的定义。注册表暂时不可用会重试；缺失保存的 Agent 记为 `unknown_agent`，不会按死目标会话暂停任务。[Agent 请求校验](../../peri-swarm/src/http/agent_request.rs) · [运行时应用测试](../../peri-swarm/tests/it/http_automations_test.rs)

## 领用与恢复

1. 任一副本的调度 tick 可以发现到期任务。状态库用行级事务核对预期 `next_run_at`，推进时间并插入 invocation；同一 `(automation_id, scheduled_at)` 只能存在一次。
2. worker 领用 queued 行并记录 lease、worker 与尝试次数。只有仍持有该次 claim 的 worker 可以结算；进程退出后，过期 lease 可重新领取。新 Session 的逻辑 ID 或已有 Session 的 input ID 从投递身份确定，防止重复受理。
3. 错过多个周期时，只补投当前已存的到期 occurrence，然后把下一次时间推进到未来。暂停时清除下次时间，恢复时按 once 或 periodic 规则重算。手动触发只增一条 invocation，不改变原 schedule。
4. 删除 automation 同时删除其 invocation。已发往会话的动作不会被追溯取消。调度器默认启用，部署开关与调度预算在启动时统一解析。[调度器](../../peri-swarm/src/scheduler/mod.rs) · [运维配置](../../peri-swarm/src/config_automations.rs)

| 投递观察 | Invocation | Automation |
| --- | --- | --- |
| 目标接受输入 | completed，记目标会话 | 继续按原调度 |
| 目标不存在或已失败／停止 | failed | paused，保留原因 |
| 目标已有在途 turn | skipped，pending_delivery | 保持当前状态 |
| 输入冲突或不可应用 | failed，保留原因 | 保持当前状态 |
| 上游限流或暂时不可用 | 释放 lease 后重试；超出预算才 failed | 保持当前状态 |

调度行锁与投递 lease 只覆盖本表的抢占；不能提供会话执行的跨宿主停止证明。交互式保存 Agent 的双库重开已验证；automation 加双库的完整投递仍需独立验收。[会话快照证据](../verification/peri-swarm-agent-sessions-v4.md)。其他部署级验证和故障场景见 [托管部署验收边界](../verification/feature-acceptance.md#历史记录的验收边界)。

[返回 60 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)
