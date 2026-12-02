# Monitor 后台进程与事件读取

状态：现行设计。

Monitor 运行一条有截止时间的 shell 命令，把 stdout 和 stderr 收集到任务自己的有界缓冲区。调用方用游标拉取输出，宿主对符合条件的 alert 和终态向发起会话发送提醒。任务与输出随 Monitor 实例存在。

## 使用与身份

| Wire 工具 | 参数与结果 |
| --- | --- |
| `monitor_start` | 必填 `command`，可选 `cwd`、`label`、正则 `alert` 及时间/缓冲区预算。通过宿主启动时，回执同时给出宿主 `task_id` 和 `monitor_id`。 |
| `monitor_read` | 以 **monitor_id** 作参数 `task_id`；`after_seq` 为排他游标，`limit` 和 `max_bytes` 限制单页。消费者根据返回游标续读，并保留缺口/截断标记。 |
| `monitor_list` | 查看本 owner 的任务，返回可用于读、停的服务端 `taskId`。面板与宿主任务管理使用回执的宿主 ID。 |
| `monitor_stop` | 依 monitor ID 请求停止进程树。取消受理与进程真正退出分别发生；查询终态确认收尾。 |

服务端校验任务的会话 owner，跨 owner 与未知 ID 返回同类错误。启动命令属于敏感操作，服从工具审批；捕获的命令输出始终作为不可信数据返回。

## 输出、内存与终态

- 每个任务内 `seq` 单调增长，事件记录 stream、时间、字节数和文本。行过长截断，未换行尾部标为 partial；读取页被截断与单条事件被截断分别表示。环形缓冲逐出旧事件时保留缺口信息。
- 默认每任务保留 2,000 个事件、1 MiB；单条最多 16 KiB。实例对活动及已结束任务的事件缓冲共用 **32 MiB** 预算，超额轮转回收。该预算只计算受管缓冲，不能作为进程 RSS 上限。
- 实例任务记录上限为 128。终态默认保留 5 分钟并主动清扫，释放缓冲无须等待下一次 start/read。仍在执行的任务不会因为达到终态保留时间被清除。
- 到达 deadline 时终止进程树（默认 1 小时，最长 24 小时）；退出、超时、取消的竞争只允许一次终态提交。实例替换或进程重启后无法由原 ID 恢复输出。

## 消费者何时读完

将每页返回的 `nextSeq` 原样用作下次 `after_seq`。页级 `truncated=true` 表示达到条数或字节限制：即使进程已经终止，仍应继续读；读到终态且页级 `truncated=false` 才结束。单条已保存的事件大于读取预算时仍至少交付一条，使游标前进。`dropped` 是累计逐出数，提醒中的 `lastAlertSeq` 不能代替读取游标。

`monitor_stop` 对终态任务幂等，运行中最多等待 3 秒报告一次快照。以 `cleanup.processTerminated` 判断进程树是否已经清理，单看 `cancelled` 不足以确认清理完成。MCP `tasks/get` 和 `tasks/cancel` 也使用 monitor ID。[工具与返回字段](../../mcp-packages/monitor/src/tools.rs)

## 提醒

服务端在 `tasks/get` 的 `_meta["peri/monitor"]` 中提供累计命中数、最后命中序号与标签。宿主订阅比较累计值，首次观察到新命中即可提醒，运行中按任务合并 30 秒内的重复提醒。终态最多向发起会话投递一次，并合并尚未报告的命中数。离线或 inbox 不可用时按 best effort 处理；普通输出通过游标读取。

[事件预算](../../mcp-packages/monitor/src/buffer_budget.rs) · [定时回收](../../mcp-packages/monitor/src/retention.rs) · [宿主任务回执](../../peri-middlewares/src/mcp/tool_execution.rs) · [提醒与 ID 往返测试](../../peri-middlewares/src/mcp/client/monitor_subscription_test.rs)

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
