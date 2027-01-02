# PR #873 过度防御审计汇总

- 对象：`KonghaYao/peri` PR #873（`origin/codex/rcra-core-20261230` vs `origin/main`，约 849 文件 +23937/−62171），PR 头 `e1090d2c9`
- 日期：2027-01-01
- 方法：6 个只读 explorer 分域静态审计（未构建、未跑测试）；行号取自 PR 头。本文件是各域回执的汇总，未做独立复核。证据强度（observed/inferred）沿用各回执，未逐条重标。
- 定义（CLAUDE.md 开发关注点 6）：保护规则、收益门槛与额外校验必须对实际效果有正收益；若把正常路径切碎、拖慢或导致反复触发，就应简化或删除，不再叠加例外。

## 1. Compact / 上下文预算（`peri-agent/src/agent/compact_v2`、`stages/compact`、`token.rs`、`peri-acp-types/src/compact.rs`）

| # | 位置 | 过度防御内容 | 后果 / 建议 |
| --- | --- | --- | --- |
| C1 | selection.rs:327-330,398-403; compact_stage.rs:186-205,256-258 | 门槛用全历史 `reclaimable` 代替实际选中段；floor 用 `"x"` 假摘要；首段 `min_window_gain=0` | 选到 10–145 token 的极小段；应按真实选中段与真实最小摘要成本判定 |
| C2 | compact_stage.rs:14,20,194-201,245-273; runtime.rs:74-101; compact.rs:531-539 | 首段 window/10 与续段 window/20 口径不一致；`auto_compact_target=0.60` 串段 | 日志中每 StepCommitted 后反复 CompactScheduled，续段全部被拒后下轮重来；统一门槛或删除串段目标 |
| C3 | coverage.rs:71-120; selection.rs:36-88 | 受保护清单（Human/Tool/Reminder + 版本回执）+ 每条摘要永久固定前驱锚点 + 块白名单 | 旧/不匹配回执永久不可压，可压范围碎成孤条；保留未消费输入保护即可 |
| C4 | selection.rs:451-455; compact_stage.rs:294-330; runtime.rs:92-100 | 摘要未净缩小 → 致命 `LlmError`；over/runtime 续压路径不降级 | 13:58:22/13:58:32 日志变 `LLM error` 杀死用户 turn；应改为跳过该段保留原文 |
| C5 | selection.rs:279-289,341-350; pending.rs:103-125 | `RejectedRanges` 按指纹永久拉黑区间（瞬态失败也记） | 一次超时/429 即永久耗尽可压历史；应区分瞬态与永久，限定作用域/TTL |
| C6 | selection.rs:351-394 | `deferred_start` 级联跳过整段连续 run；超大 unit 直接跳过且不计 reclaimable | 长连续可压历史只试最前缀；大 tools 结果永不可压；改为标准滑窗 |
| C7 | compact_stage.rs:169-201; memory_probe.rs:367-384; message_transcript.rs:682-800 | resident bytes 统计 inherited/易失原文，`required_saving=0` 且无滞后 | 继承/易失历史大时每轮触发却压不掉；只统计可回收 own 字节并加滞后 |
| C8 | pending.rs:209-214; generation.rs:23-25,87-124,184-298,378-388 | 3 次请求/180s/目标两次减半与小段失配；空响应只再生一次即 `CompactRecoveryExhausted` | 小段摘要天然比原文长，失败后永久拒收；目标按段大小缩放，超时放在整项工作 |
| C9 | token.rs:126-153,212-225; compact_stage.rs:178-190,226-229,251-273,336-345 | reset 后 pressure sample key 立即变化；`previous` 与 `tokens` suffix 口径不一致 | 同一样本重复扫描、假性"严格下降"；reset 后重建基线，统一口径 |
| C10 | compact.rs:487-515,594-610; compact_stage.rs:51-67,165-168 | 非法 ratio 夹到 0.0、非有限 target 回落 1.0 | 配置笔误 → 每轮必触发 + 持续串段；应回落到文档默认或报错 |

## 2. Agent core（`peri-agent/src/agent` 非 compact、`middleware`、`messages`、`goal`）

| # | 位置 | 过度防御内容 | 后果 / 建议 |
| --- | --- | --- | --- |
| A1 | execution.rs:350-364; mcp_guard.rs:24-59; tool_dispatcher.rs:392-401; receive.rs:332-339; goal/recovery.rs:14-18,77-79 | MCP 持久化 guard 覆盖所有含内置 `Read`/`Bash` 的工具批次；未决即 `UnresolvedMcpDispatch` 并撤销 Active goal 恢复 | 每批工具多一次 MQ 持久化写+删；从未发出的只读调用也会触发警告并停 goal；收窄到有副作用工具 |
| A2 | execution.rs:126-145,670-676,811-821; stage_effective_tool_dispatcher.rs:80-99 | 所有 MCP/内置工具的失败/取消/超时统一标 `Unknown` 并追加"外部执行结果未知，写前先核实" | 只读工具取消/超时也被误导为写未知；按工具语义区分 |
| A3 | react.rs:288-316; agent_model_bridge.rs:592-616; reason.rs:160-163; goal/recovery.rs:14-18,31,75-79 | 空/仅推理的 `EndTurn` 与 `StopReason::Other` 归为终态 Provider 错误，并停 Active goal 恢复 | 部分 provider 空 end_turn 直接失败并停 goal；空 `EndTurn` 应按可恢复处理 |
| A4 | receive.rs:68-85,104-119,332-346; mcp_guard.rs:72-74 | Receive 多页 lookahead + 无进展直接硬错误；`mcp_guard` 混入 Stop 控制消息扫描 | 首页行缺失而后面有 Stop 时整轮失败；guard 泄漏会多页扫描；拆出 guard、无进展先继续后续页 |
| A5 | tool_dispatcher.rs:92-148,164-176,362-372 | 畸形/重复 tool call ID 直接致命 `LlmError`，且历史任一坏 inline block 全批失败 | 模型看不到可读错误，goal 恢复会重复发送；恢复逐条 ToolResult 错误反馈 |
| A6 | middleware/chain.rs:189-200; execution.rs:455-465; tool_dispatcher.rs:180-233,362-372 | ID/name 不可变三层重复校验 + 执行后不变量断言 | 正常路径不可达、错误形状漂移；保留一处权威 |
| A7 | user_input_mailbox/mailbox.rs:279-296; state.rs:158-182; commands.rs:112-118 | tool 边界提交遇任意 pending（含旧 Draft/Steer）降级为 Draft，不自动启动 | 一条旧草稿让新输入"没反应"；门槛只算会抢占的记录 |
| A8 | receive.rs:392-428 | `AlreadyPresent` 提醒每次重投查 flags；查询失败跳过热态镜像 | 重复投递多一次存储读；存储抖动时提醒在视图缺失；失败应按未排除处理 |

## 3. ACP host / session / 事件（`peri-acp/src/host`、`session`、`event`、`dispatch`、`prompt`、`peri-acp-types/src/event_v2`、`session_resources`）

| # | 位置 | 过度防御内容 | 后果 / 建议 |
| --- | --- | --- | --- |
| H1 | activation.rs:240-266; continuation.rs:310-339; prompt_dispatch/post_attempt.rs:18-35 | 取消唤醒用电平触发 `token.cancelled()`；每条请求各 spawn 任务，持锁时无限重发 | 取消期间无界 ContinuationRequest 风暴 + 存储读放大；改为一次性边沿 + 去重 |
| H2 | recovery/parent_notice.rs:147-181,208-245; prompt_dispatch.rs:145-147,729-744,752-753; terminal_settlement.rs:77-83 | 离线收件人终态结算 100ms→5s 无界重试，且在 prompt/dispatch 锁内执行 | 父级离线+存储故障时长期持锁、会话卡死、无法回收；设上限或转后台待办 |
| H3 | pending_continuation.rs:94-102; transport_event_sink.rs:438-447; recovery/runtime_binding.rs:54-99; continuation.rs:387-390; prompt_dispatch.rs:602-620,703-714 | 任何查询失败/无探针都折算 `pendingContinuation=true`（"未知即仍有工作"） | 触发 120s 打印等待、swarm 等续跑、恢复结果不交付；未知应与 pending 分开 |
| H4 | prompt_dispatch.rs:169-180 | 普通 `session/prompt` 强制查 MQ `activation_ids`，失败直接 -32603 无重试 | 存储抖动时正常用户输入被拒；复用有界预算或降级 |
| H5 | prompt/effective_context.rs:60-66,137-171; prompt_dispatch.rs:588-597 | 长历史 `DEFER_AFTER_ENTRIES=128` / `256KiB` 每成功 turn 卸载、每新 prompt 全量重读 | 长会话每轮一次整份快照存储读与内存抖动；提高阈值或以内存压力为据 |
| H6 | continuation.rs:340-353; prompt_dispatch.rs:253-334; post_attempt.rs:67-106 | continuation 资格在调度器/dispatch/收尾三层重复查询 `activation_ids` | 每轮最多 3 次存储查询与多层重试；保留锁内唯一权威 |
| H7 | session_resources.rs:173-185; dispatch/session_fork.rs:84; requests/rewind.rs:239-254 | `restore_compact_order` 元数据异常（重复/缺失锚点）升级为加载/fork/rewind 硬失败 | 个别坏数据让整会话不可用；读取侧降级为 canonical 顺序 + 告警 |
| H8 | transport_event_sink.rs:282-289; recovery/parent_notice.rs:282-394; host/work_state.rs:43-70 | 旧 `Full` 策略兼容分支；提醒多级重建 + 三处重复大小校验；任意错误立即重试一次 | 复杂度与无效 IO；集中在反序列化层兼容，重试仅针对可重试类别 |

## 4. Session 持久化 / 恢复 / 存储 / Swarm（`peri-agent/src/session`、`peri-acp-types/src/{session,store}`、`peri-resources/src/sessions`、`peri-swarm/src/actor`）

| # | 位置 | 过度防御内容 | 后果 / 建议 |
| --- | --- | --- | --- |
| S1 | selection.rs:312-403; compact_stage.rs:11-20,194-273; compact_retry_test.rs:465-484,608-632,792-815 | 见 C1–C3/C5（同域另一回执复述） | 测试直接固化"protected overflow 必 CompactBlocked""不能跨 barrier" |
| S2 | sqlite_store/session_data/mq.rs:618-691,243-246; remote/session_mq.rs:225-245,530-540; subagent/background.rs:851-868 | 已终态子任务重复/变化结算从幂等 no-op 改为 `Conflict`（panic 兜底同 id 不同正文必冲突） | 二次失败文案/通知，破坏 panic 兜底；已终态应返回既有成功 no-op |
| S3 | session/transcript/atomic_batch.rs:62-80 | `commit_tool_exchange` 用 `view_revision` 比较，任意并发 tail append 直接拒绝热发布并报 reload | 已持久化成功的交换在热态丢失、需冷加载；只对影响逻辑前缀的变更校验 |
| S4 | transcript/coverage.rs:71-141; selection.rs:78-88,122,170 | 回执/版本保护永久（同 C3） | 旧数据/版本失配形成永久 barrier；收窄到未消费输入 |
| S5 | compact/pending.rs:99-125; selection.rs:277-289,341-349; compact_stage.rs:177-184 | 会话级 `RejectedRanges` 永久拉黑 + pressure sample 一次性消费（同 C5） | 瞬态失败放大为会话级压缩禁用；按 tick 抑制而非永久 |
| S6 | mq_rows.rs:243-264; sqlite mq.rs:237-270,498-543; remote/session_mq.rs:530-566; in_memory_mq_store.rs:111-147 | 删除"仅 prompt+user_input 严格同文"的分支，改为所有来源同 ID 必须 payload 全等；冲突时 Receive 删行不写历史 | 系统提醒/后台结果重投（如 panic 兜底）被当身份冲突且消息丢失；恢复按来源区分严格性 |
| S7 | coverage.rs:108-137; stages/reason.rs:75-82; selection.rs:248-270,409,434 | 每次 Reason 对全历史回执做全量 SHA-256，且同一消息重复哈希多次；compaction 指纹再算 | 大历史/多模态会话每轮 CPU 放大；缓存版本哈希 |
| S8 | dispatch/session_fork.rs:46,80-84; resources/archive_fork.rs:105-147; store/history.rs:87,143-186 | 归档成员在 expand 校验后又完整重序列化 + 重算 SHA-256 | fork 大归档耗时翻倍、重序列化差异误拒；校验留在加载边界 |
| S9 | peri-swarm actor/service/retirement.rs:515-548,563-579; runtime/tasks.rs:48-52; service/session_runtime.rs:75-94 | 空闲回收对活宿主无条件探测；探测失败按 `pending_background=1` 永久阻断退役/续期 | 空闲会话不退役、5s 周期探测与告警；失败加退避/租约，不把未知当有工作 |
| S10 | user_input_mailbox/mailbox.rs:224-233,496; state.rs:84-100; commands.rs:899-921 | `terminal_identities`/`commands` 无回收；`taken_back` 保留完整用户输入 | 长会话内存无界增长（含多模态原稿）；有界 TTL/窗口并压缩回执内容 |
| S11 | user_input_mailbox/commands.rs:64-87,132-161,262-286,594-614,872-897 | 邮箱在 store 校验后再做多层 fingerprint/selection 校验与重复 `validate_session` | 高频输入额外锁/线性扫描、多层判定可能不一致；保留单处权威 |

## 5. Middlewares（`peri-middlewares/src/**`）

| # | 位置 | 过度防御内容 | 后果 / 建议 |
| --- | --- | --- | --- |
| M1 | plugin/loader.rs:523-571,835-843; plugin/admission/plugin_source_admission.rs:60-68; mcp/config.rs:25-45; prepared_session_inputs.rs:406-413; host_capabilities.rs:427-429,530 | 只读插件发现对任一插件 manifest/settings 错误整体 Err，上层清空全部插件数据（all-or-nothing） | 一个坏插件让全部插件 skills/commands/agents/MCP 同时消失；按插件 warn+skip / partial+diagnostics |
| M2 | plugin/loader.rs:604-616,735-743; mcp/config.rs:33-40 | MCP 初始化用 Strict 全量重验，一个插件 MCP 非法即清空全部插件 MCP server | 一个坏声明连坐其他插件；按插件独立校验 |
| M3 | permission/permission_middleware.rs:660-672 | 批量审批超时对整批剩余调用全部 `ToolRejected{PolicyDenied}`，未过滤免审批工具 | 审批超时连坐拒绝同批 Read/Grep/Glob；只拒绝需审批项 |
| M4 | permission/permission_middleware.rs:324-338,526-596; subagent/tool/subagent_chain_assembler_impl.rs:84-99 | `with_scope_only` 文档称只约束外部 MCP，实际 Default/Auto 无 broker 时全拒敏感工具，AcceptEdit 反而放行外部 MCP | 子链无 broker 时本地 Bash/Write/Edit 也被拒；把 scope 前置，保持各 mode 语义 |
| M5 | skills/skills_middleware.rs:281-302,367-387; subagent/tool/session_binding.rs:69-103; subagent/factory/resume.rs:305-322 | 恢复 hidden child 要求 Skills 段文本/边界哈希精确匹配（仅 2 个历史哈希），否则拒绝 resume | 改文案/自定义模板后旧子线程永久不可恢复；匹配失败降级保留 identity 并按 ceiling 投影 |
| M6 | skills_middleware.rs:36-37,57-63,596-615; mcp_skill_registry.rs:238-255; mcp/skill_discovery/discovery.rs:102-107,160-195 | `discovery_failed` 粘滞，且每次 prompt 注入"Keep skill-dependent work blocked unless..." | 单台 MCP 瞬时失败放大为全局技能阻塞指令并破坏冻结稳定；仅无可用技能时提示 |
| M7 | skills/tools.rs:58-69 | 空目录 + discovery_in_progress()/discovery_failed() 时 SkillTool/DiscoverSkillsTool 直接报错 | 早期调用多一轮重试、无技能环境误报不可用；返回空+提示 |
| M8 | subagent/fork.rs:16-42; subagent/tool/define/sub_agent_tool.rs:226-232 | 父上下文使用率 >75% 硬拒绝 fork | 长会话（最需要 fork 时）几乎不可用；删除/提高门槛或允许继承压缩摘要 |
| M9 | subagent/tool/invocation.rs:157-185; define/sub_agent_tool.rs:135-138 | `Agent.cwd` canonicalize 后必须等于父 cwd，否则 InvalidInput（且最终仍返回父 cwd） | 参数几乎无效，模型传子目录被拒浪费轮次；移除或忽略 |
| M10 | skills/skills_middleware.rs:543-574 | 受限子链遇旧冻结摘要含未装配工具名时整段丢弃 | 恢复旧子链丢技能目录；只剥离不支持的提示行 |

## 6. TUI / Model / Langfuse / 其余（`peri-tui/src/kit`、`acp_client`、`peri-model`、`peri-controller/langfuse`、`langfuse-client`、其余目录）

| # | 位置 | 过度防御内容 | 后果 / 建议 |
| --- | --- | --- | --- |
| R1 | peri-swarm actor/service/retirement.rs:515-548,563-568; session_runtime.rs:75-95; runtime/tasks.rs:22-39 | 空闲退役每次对 live host 强制探测；失败=有后台任务；`retained` 折算 pending（同 S9） | 每 5s 重试探测与告警、无法退役；有界重试/退避，未知不当作 pending=1 |
| R2 | peri-controller/langfuse/tracer/registry/subagent_registry.rs:124-158; closure.rs:77-81,155-269 | `runs_past_turn` 对已收 Stop 的 `PendingInvocation` 仍为真，永久保留 pending/invocation；父链 32 层静默截断 | 长生命周期 tracer 状态累积、孤儿 span 永不导出；收 Stop 即按既有路径收尾；去 32 层静默截断 |
| R3 | peri-tui/src/cli_print.rs:239-295,359-367 | `-p/print` 120s 固定 handoff 硬窗口；到期仍有任务时静默成功 break，无任务时合成 error；`print_unsettled` 失败直接 `?` | 长后台任务被截断或误报；去掉瞬时计数合成错误、窗口可配 |
| R4 | peri-tui/src/kit/acp_events/compact.rs:27-47,72-120 | 压缩中提示清理对 legacy_slot_ranges / 已映射槽位 `continue` 跳过；`has_compacting_note` 同时扫 committed | legacy/映射场景留下永久 "Compressing…" 且抑制后续压缩提示；瞬态行展示层隐藏，不跳清理 |
| R5 | .claude/skills/langfuse/scripts/lib.ts:136-149,145,193-202 | 页数上限直接 throw；`--order` 仅 timestamp.* 否则抛错；429 重试 3 次/120s 上限 | 大 trace/旧参数直接失败；截断返回已取行+truncated，未知排序回退默认 |

## 各域判定为「非发现」的重点项（节选）

- Compact：工具配对/重复调用 ID 保护、副作用回执 typed 终态校验、发布/提交与 DB 一致性校验、epoch/会话归属校验、`guard_final_request`、摘要协议校验、取消/关闭语义、旧投影/硬记忆只读恢复路径。
- Agent core：Stop 意图与执行绑定、Steer 被动/Force、审批/中间件 fail-closed、`validate_exchange` 防不可重放、`tool_pairing`、ModelViewScope 视图缓存、token 口径、request_receipt 语义、子任务投递/lease、AgentContext 批次隔离、`completion_error` 中 content_filter/拒绝与不完整 ToolUse 拒绝。
- ACP host：prompt_dispatch 锁间复核、跨进程 dispatch_lock、recovery 阻断与回执回放、恢复范围环检测、不确定错误码区分、parent_notice 大小上限、MQ 查询重试、`settlement_delivery_id` 幂等、`retains_host` 保活、旧 CompactStrategy 变体兼容。
- Session/Swarm：`restore_compact_order` 写入不变量（仅建议读取降级）、`apply_compaction_change`/`ensure_distinct_ids`、`compact_prefix`/`has_staged` 复核、rewind 清理、`MutationGate` 单次幂等重试、`PendingCompact` epoch/config 校验、邮箱 epoch 锁、archive_fork 授权/catalog、Swarm `reconcile_completion`、`retains_host`/`unsettled_tasks` 真在线义务、`TerminalRetry` 握手、MCP dispatch guard 预占（建议收窄而非删除）、`MqFilter::selected_user_inputs`、Receive 跨页 lookahead。
- Middlewares：hooks 40 文件已删除（无审计对象）、外部 MCP fail-closed、owner 归属、MCP 启动/连接/快照校验、ToolSearch/上下文预算截断、插件/技能信任门禁、插件安装器安全校验、subagent 生命周期保护、attribution 基线、assembly 显式报错、plugin-settings 防覆盖。
- TUI/Model/Langfuse：steer 自动发送门禁、model 流式完整性校验、langfuse-client 交付加固（不重发/原因链）、用量校验、swarm completion 文本对账、压缩中行其余生命周期、其余删除/改名/放宽项。
