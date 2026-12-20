# Claude Code 与 Gemini CLI 的循环和压缩

2026-12-20 核对。下文区分公开行为和特定提交的实现。用逻辑调用数和重复输入量比较工作量时，还需单独记录缓存、重试和耗时，才能估算费用或延迟。

## Claude Code

[交互循环](https://code.claude.com/docs/en/how-claude-code-works#the-agentic-loop)允许收集上下文、调用工具和检查结果交错进行。工具结果回到上下文，模型可继续行动或直接回答，用户可中断。三个阶段不能换算成三次请求。

| 事件 | 可核对的行为 |
| --- | --- |
| 主动压缩 | [模型配置](https://code.claude.com/docs/en/model-config#default-auto-compact-thresholds)允许调整触发点。文档以部分原生 1M 模型为例，自动设置的 400K 窗口约在 367K 触发，指定 1M 时约在 967K 触发。初始提示、恢复会话和提供商等都会影响选择。 |
| 溢出补救 | [PreCompact](https://code.claude.com/docs/en/hooks#precompact)能阻拦压缩。主动压缩被阻拦时继续执行，API 已报上下文溢出时则返回原错误。[反复压缩后立即填满](https://code.claude.com/docs/en/how-claude-code-works#when-context-fills-up)会在几次尝试后停止，文档未给出确切次数。 |
| 空闲或手动 | [空闲压缩](https://code.claude.com/docs/en/settings-reference#idlecompaction)另有客户端、开关和缓存期限等条件，默认门槛为 200K token，空闲约一小时。也可主动运行 `/compact`。 |
| 后台预计算 | 部分套餐和客户端支持[提前生成摘要](https://code.claude.com/docs/en/settings-reference#precomputecompactionenabled)，每次都会计入用量。前台等待时间和摘要工作量要分开统计。 |

[2.1.341 变更记录](https://github.com/anthropics/claude-code/blob/2e0468c387578a14e6f5facb759beb661cccb7cb/CHANGELOG.md#L769-L811)说明自动压缩和 `/compact` 已省去草稿，直接生成摘要。[压缩后上下文](https://code.claude.com/docs/en/context-window#what-survives-compaction)保留系统提示，重新加载项目根指令和记忆，已调用的技能内容可能截短。摘要会丢失细节。

**建模边界。** 公开文档可支持一次直接生成摘要的逻辑步骤。新输入和工具结果在检查前还是检查后计入、实际请求数、有效触发点、保留范围、摘要和重载长度、反复压缩次数上限均须保留为参数或观测值。两个示例不能推出所有模型固定预留 33K。

## Gemini CLI

固定 Google 官方仓库 `84cf74b` 的[非交互循环](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/cli/src/nonInteractiveCli.ts#L353-L710)，排除[实验性上下文管理](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/cli/src/config/config.ts#L1022-L1037)。每轮消费模型事件，将工具请求交给调度器，再用工具结果发起下一轮。无工具请求、显式停止或轮次上限均可结束循环。

1. [请求前检查](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/core/client.ts#L698-L802)先尝试压缩，之后另行遮蔽工具输出、检查待发请求是否溢出。[触发条件](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/context/chatCompressionService.ts#L695-L745)使用上次提示的正 token 数，否则估算历史，不加待发请求。非空历史满足 `计数 ≥ 比例 × 模型上限` 才自动压缩。手动强制跳过比例检查。[配置和实验值](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/config/config.ts#L3486-L3500)均未指定时回退到 [0.5](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/context/chatCompressionService.ts#L42-L45)。
2. [逆序截断](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/context/chatCompressionService.ts#L516-L683)按 50,000 token 预算处理工具响应、嵌套内容和内联数据，超出预算时截断失败可保留原文。普通文本与工具调用本身不占此预算。[切分点](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/context/chatCompressionService.ts#L433-L485)取截断后各条 JSON 的 UTF-16 长度之和达到 70% 后遇到的首个无工具响应的用户消息。找不到时，若末条为无工具调用的模型消息可压缩全部，否则退回上一个合法边界。切点为零时跳过。[会话初始化](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/utils/environmentContext.ts#L84-L111)会添加用户角色的环境消息，实际首个用户问题的偏移量可能大于零。
3. [生成与复核](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/context/chatCompressionService.ts#L777-L865)在原前缀估算量严格低于模型上限时使用原文，否则用截断版。先生成草稿，再把相同前缀和草稿一起交给模型复核。两次串行调用中，前缀长度为 `P`、草稿长度为 `D` 时，仅这两部分的累计输入为 `2P + D`，未计指令与封装。
4. [验收](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/context/chatCompressionService.ts#L863-L938)优先使用非空复核结果，空则回退草稿，两者皆空就保留原历史。以初始历史、摘要、确认消息和截断后的保留尾部重计 token，超过原计数则拒绝，等长可接受。
5. [后续尝试](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/core/client.ts#L1330-L1388)只有自动压缩膨胀会新设失败标记。此后再达门槛时[仅尝试截断](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/context/chatCompressionService.ts#L748-L775)，严格变短才更新，标记仍保留。强制压缩可绕过标记，成功生成并接受摘要后[重建会话并清除标记](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/core/client.ts#L461-L474)。

[旧工具响应折叠](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/core/client.ts#L1393-L1425)另按[字节门槛](https://github.com/google-gemini/gemini-cli/blob/84cf74b131c2fce9c57d6f7aa7fff2602149b146/packages/core/src/context/chatCompressionService.ts#L97-L103)判断，历史达到 256 KiB 即可进入检查。这条路径不产生上述两次摘要调用。
