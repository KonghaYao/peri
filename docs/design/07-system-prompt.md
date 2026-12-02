# System Prompt 的冻结、派生与请求组装

> 状态：现行设计。

同一会话需要稳定的指令前缀，也需要让模型看到本轮工具目录和正确的执行身份。Peri 在创建会话时保存稳定输入，在每次 Reason 构造请求时读取本次贡献。[渲染器](../../peri-acp/src/prompt/prompt_template.rs) · [模型桥](../../peri-agent/src/agent/agent_model_bridge.rs)

## 每段内容何时确定

| 内容 | 持有者与时机 |
| --- | --- |
| 基础行为、语言、技能、委派与交互指引 | 各 middleware 声明段落 ID、zone 和 order。冻结时从已装配 owner 收集并应用允许的覆盖。审批与提问各有独立 owner。 |
| 项目说明、技能目录、Git 署名与工具目录贡献 | 由本次执行的链按稳定顺序收集。项目正文来自冻结的 workspace 输入；当前可用工具说明随已绑定目录变化。 |
| 外部指令 | ACP 在 `session/new` 接纳 `_meta["peri.instructions"]`，作为独立字段逐字保存。交互式 TUI 可在此传入自己的渲染指引。 |
| 环境与执行 ID | `env` 段正文使用冻结的 cwd、日期和环境，在 V3 快照中单独保存。请求组装时才加当前 session ID；普通 fork 和子会话使用各自身份。 |

最终顺序为 **内部静态段 → 缓存分界 → 内部动态段 → 外部指令 → 逐请求贡献 → env**。空贡献保留原有字节。收集器以空行连接非空贡献并校验保留字；读取贡献后释放锁，再等待模型。工具授权始终由实际绑定与策略执行。[Middleware](04-middleware-system.md)

## 创建与派生

外部指令可缺省或为空；非字符串、超过 64 KiB 或含保留缓存控制字的输入在创建 thread 前被拒绝。已接纳的正文保留空白、换行与标签，不参与模板或 import 解析。headless print 和 stdio 不自动附加 TUI 指引；load 使用原快照。

| 场景 | 如何获得提示词 |
| --- | --- |
| 继续主会话、普通 ACP fork | 复用 source 的已保存冻结输入；普通 fork 复用其快照字节。当前磁盘变动不会替换正文。 |
| 新建 SubAgent、fork 类型的子 Agent、workflow | 按冻结来源、派生执行面和实际工具重建内部身份，再由模型桥附加同一外部字段。没有 owner 的段落不能因存在覆盖而被重新引入。 |
| 恢复已有子 Agent | 已记录的技能权限与当前允许工具取交集。早期身份缺权限记录时，移除可识别的技能段。无法唯一定位需替换的段时显式拒绝。 |
| 早期快照 | V1 无独立外部字段；旧主会话保留原字节，含不可分离外部标记的派生请求被拒绝。V2 起显式保存外部字段，V3 起显式保存环境字段（均可为 null）。可执行历史的验证见 [会话持久性](17-session-durability.md)。 |

会话冻结输入及可信资源的条件见 [MetaHarness](03-meta-harness.md)。运行时消息和系统提醒进入各自的消息投影；主会话的组合提示词不写入 canonical Transcript。

当用户输入 `@path` 时，AtMention 通过 Workspace 的 `workspace/readMention` 读取文件或目录。中间件用符合模型协议的函数名 `workspace_readMention` 创建工具调用，读取结果通过同一调用 ID 进入本轮上下文。

## 段落覆盖与缓存

段落来源、ID 和 `(zone, order)` 必须确定且唯一。Cached 段只接受静态正文。覆盖文本在冻结准入点检查单段及总量、空内容、模板占位符和保留控制字。非法覆盖保留内置段并记录来源。恢复旧覆盖时用同样的渲染校验，不改变已保存快照。

`SYSTEM_PROMPT_DYNAMIC_BOUNDARY` 只用于 Peri 内部跨字符串传递缓存分界。Anthropic 在合法单分界上拆分静态/动态 system 块；重复分界剥离并禁用显式 breakpoint。其他 adapter 保持字节顺序并剥离控制字。外部指令、逐请求贡献和 env 均位于分界之后，实际命中缓存由 provider 决定。

核对时可以从真实请求确认工具关闭后段落与绑定均撤下、外部正文仅出现一次、派生 ID 正确、wire 不含控制字。[缓存边界测试](../../peri-acp/tests/prompt_cache_boundary.rs) · [模型协议](06-model-adapters.md)

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
