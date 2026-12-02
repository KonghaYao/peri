# 工作区 Git 引用变化提醒

> 状态：现行设计。

内置 workspace 能力提供 `workspace://git/ref`。它在工具成功运行后比较分支名和 HEAD，让后续模型请求知道仓库引用已经变化。变更文件、暂存区和未追踪文件均不参与比较。[采样状态机](../../mcp-packages/workspace/src/git_watch.rs)

## 从工具调用到提醒

1. 宿主按能力策略和实例的订阅设置建立资源订阅。`peri` 单出口和旧 workspace 实例共享默认 URI；显式订阅（包括空配置）优先。
2. 成功的 workspace 工具调用检查是否有订阅者。有订阅才调度异步采样，工具响应不等待 git。其他来源改变分支，要等下次符合条件的 workspace 调用才会观察到。
3. 实例第一次成功采样记录基线。之后仅在完整 HEAD 或分支发生变化时发出资源更新。只有分支变化时，正文也可以只有分支行。
4. 宿主按通知回读资源，把有界正文装进 canonical reminder。该 URI 的默认队列语义为 Info，等待正常消费。回读失败时保留通用资源更新提醒。[订阅处理](../../peri-middlewares/src/mcp/client/subscription.rs)

## 采样与资源成本

能力以实例 cwd 执行单次 `git rev-parse --is-inside-work-tree HEAD --abbrev-ref HEAD`，设置 `GIT_OPTIONAL_LOCKS=0`。同一实例单飞，成功完成后的 60 秒内跳过新采样，单次采样预算为 1 秒。失败或超时保持旧快照，不推进节流，下次成功工具调用可重试。

能明确解析为非工作树时，实例缓存 `NotRepository` 并停止探测。普通非仓库目录中的 git 通常直接非零退出，归为采样失败，后续调用可能重试。无订阅者或关闭 workspace 时才可据此保证零采样。该能力没有独立轮询定时器。

资源正文区分尚未采样、当前快照、引用已变更，显示短 hash 并保留固定英文说明。通知正文受宿主大小界限约束，不能作为仓库操作授权。Git 提交署名由独立持有者处理。验证时应同时覆盖静默基线、变更通知、无订阅与失败重试。[采样测试](../../mcp-packages/workspace/src/git_watch_test.rs) · [默认订阅](../../peri-middlewares/src/mcp/builtin/workspace_subscription.rs) · [System Reminder](08-system-reminder.md)

[返回 01 总体架构](01-architecture.md) · [设计目录](README.md)
