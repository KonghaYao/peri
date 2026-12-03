# #447 长会话内存治理：测量剧本（口径冻结）

> 状态：可复现测量剧本；**不是**曲线验收完成声明。  
> 关联：[#447](https://github.com/KonghaYao/peri/issues/447) · [资源生命周期契约](../design/19-resource-lifetimes.md) · F-PLATFORM-007  
> 基线日：2026-12-03。本文件只冻结「测什么 / 怎么采 / 如何判定有界」，不把未跑满的 RSS 截图当作通过。

## 1. 目标

把长寿命对象的「所有者 → 预算/上限 → 背压或淘汰 → 取消/关闭时释放确认」写成可比较的证据链；区分 allocator 高水位、预期缓存与真正累积保留。

## 2. 资源所有者清单（当前 main 起点）

| 资源面 | Owner（单一维护位置） | 已有预算/探针 | 待补证据 |
| --- | --- | --- | --- |
| 执行 transcript / 有效上下文 | Agent session + Compact | [memory_probe](../../peri-agent/src/session/memory_probe.rs)、transcript 对象级回归 | 固定负载下 compact 前后驻留集合 |
| 历史显示窗口 | TUI HistoryWindow | 正文/页/pending tool 字节预算；窗口回归 | 双向深翻 × N 后 RSS 与 `retained_bytes` 收敛 |
| 后台任务展示与待投递责任 | async_tasks 注册表 | 条数/字节预算；projection retention 回归 | 完成可回收 vs 未交接责任仍可追踪 |
| MCP 连接 / Monitor 缓冲 | Middleware MCP pool + Monitor retention | 动态清理与到期清理回归 | 重连/停订后订阅与任务数归零 |
| 子 Agent 完成与 resume | subagent factory / claim | resume 撤回与 MQ 取消安全（#512） | resume×N 后无幽灵 prompt、无 Active 残留 |

不另建资源管理中心；与 Middleware 能力关闭闭包共用既有事实源。

## 3. 固定负载剧本（最小可复现）

在**同一会话**上顺序执行；每阶段采样一次，关闭/取消后再采样一次。

1. **仅恢复浏览**：打开已有长历史会话，双向翻页 ≥20 次（或直到窗口预算触发淘汰），不发起新 turn。  
2. **开始执行**：同一会话发起短 turn（本地假模型或 fixture）；再启停 1 个子 Agent（完成路径）。  
3. **取消/关闭结算**：取消在途 turn 或关闭会话，等待清理完成（宿主 shutdown / session boundary）。  
4. **可选加压**：重复步骤 1–3 共 K=5 轮，观察驻留集合是否趋于有界而非线性增长。

用户路径细节可落 peri-e2e；模块级对象计数优先复用既有 probe / retention 测试，不堆新细节 E2E。

## 4. 采样字段

每采样点记录：

- 平台、构建、commit SHA、预热是否完成  
- 进程 RSS（及可用时的 heap/allocator 高水位说明）  
- 活跃对象代理：transcript 驻留字节、HistoryWindow `retained_bytes`、任务注册表条数、MCP 连接/订阅数、MQ 待发行数  
- 阶段标签：`browse` / `execute` / `settle` / `round_k`

## 5. 通过条件（曲线跑满时）

- 同一固定负载下，settle 后关键 owner 计数回到该 owner 文档声明的基线容差内。  
- K 轮加压后峰值可上升，但 settle 后的驻留集合不得随 K 近似线性累积（允许固定缓存平台）。  
- 不得以删除用户持久历史、丢弃未交接结果、或提前宣称取消完成来换取下降。  
- 阈值、预热与容差写进当次验收记录；本剧本文件本身不填具体数字。

## 6. 本轮边界

- **已交付**：口径、owner 表、最小剧本与 F-PLATFORM-007 回链。  
- **未交付**：按本剧本跑满的 RSS/heap 曲线与阈值判定表（后续 PR / 测量机）。  
- **不在范围**：#671/#562 等局部性能债的实现修复（可并行跟踪）。
