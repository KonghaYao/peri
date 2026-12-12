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

1. 任一副本的调度 tick 可以发现到期任务。状态库在行锁内核对 `next_run_at` 和此次读取的自动化快照，再用同一事务推进时间并插入 invocation。即使下次时间相同，修改过 cron 的行也要重新读取。同一 `(automation_id, scheduled_at)` 只能存在一次。
2. 每批领用生成独立的 worker 令牌，queued 行记录租约、令牌和尝试次数。同批最多并行投递配置的 batch 数。只有持有当前令牌的领取者可以结算或释放，旧进程的迟到回复不能覆盖已转交的租约。进程退出后，其他副本可重新领取到期行。新会话 ID 和输入键由 invocation ID 确定，重试沿用原键。
3. 错过多个周期时，只补投当前已存的到期 occurrence，然后把下一次时间推进到未来。暂停时清除下次时间，恢复时按 once 或 periodic 规则重算，再在行锁内确认规则未变。一次性任务已经定时触发后不可改写 run_at，重复恢复时新时间至少比已记录的最后一次触发晚一秒。手动触发只增一条 invocation，不改变原 schedule。
4. 删除 automation 同时删除其 invocation。已发往会话的动作不会被追溯取消。调度器默认启用，部署开关与调度预算在启动时统一解析。[调度器](../../peri-swarm/src/scheduler/mod.rs) · [运维配置](../../peri-swarm/src/config_automations.rs)

投递前，状态库核对领取令牌、尝试次数和目标，在已有 `source_json` 内写入目标配置的规范化 SHA-256。该内部字段不出现在公开的 `source`。首次投递后若更新目标，旧 invocation 不会改投新会话。保存的 Agent 只按 ID 参与摘要，运行时定义仍由会话 owner 冻结。升级前尚无摘要的行在首次使用新逻辑时绑定当前目标，无法追溯此前的投递。滚动升级期间要先排空旧调度器，避免旧版处理器跳过校验。

| 投递观察 | Invocation | Automation |
| --- | --- | --- |
| 目标接受输入 | completed，记目标会话 | 继续按原调度 |
| 目标不存在或已失败／停止 | failed | paused，保留原因 |
| 目标已有在途 turn | skipped，pending_delivery | 保持当前状态 |
| 输入冲突、不可应用或收据明确标为 `failed` | failed，保留原因，不生成新输入键 | 保持当前状态 |
| 已绑定目标发生变化 | failed，记录 `target_changed`，既往尝试结果可能未知 | 保持当前状态 |
| 上游限流或暂时不可用 | 释放 lease 后重试；超出预算才 failed | 保持当前状态 |

每批投递共享单调时钟截止点，包含领用与目标校验的耗时。超时时客户端可能已失去受理回执，重试仍须使用同一投递身份。调度器收到关闭通知后停止领取，未结算行保留租约等待恢复。事务准备超时会回滚，COMMIT 未收到确认则按结果未知处理，靠下次读取和条件写入对账。[调度故障测试](../../peri-swarm/src/scheduler/delivery_races_test.rs) · [双连接池竞争测试](../../peri-swarm/src/store/postgres/automation_races_test.rs)

调度行锁与投递 lease 只覆盖本表的抢占，不能提供会话执行的跨宿主停止证明。[双库分布式验收](../../peri-swarm/scripts/distributed/README.md)在 Mini 与本机双副本 Cluster 中经官方 SDK 检查一次定时投递、八个独立新会话和八条竞争同一会话的手动投递。测试使用内联 Agent 与本地模型替身，未覆盖 hosted 环境或外部工具副作用。已保存 Agent 的交互式创建与重开另见[会话快照证据](../verification/peri-swarm-agent-sessions-v4.md)。其他部署级验证和故障场景见 [托管部署验收边界](../verification/feature-acceptance.md#历史记录的验收边界)。

[返回 60 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)
