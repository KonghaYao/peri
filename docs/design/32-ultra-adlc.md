# Ultra-ADLC 大型交付编排

状态：现行的 builtin skill 策略。此处约定用户入口、职责、证据与完成条件；逐步执行协议和脚本模板由 [内置 skill](../../mcp-packages/workspace/src/resources/builtin/skills/ultra-adlc/SKILL.md) 维护。

显式 `/ultra-adlc <目标>` 选择此模式；用户明确要求同规模完整交付也符合 skill 的使用范围。Main Agent 负责补齐仓库事实、保留用户授权、协调交付和汇报。普通修复和临时并行工作使用通常的 Agent 流程。

## 两个逻辑 Workflow

| 阶段 | 谁负责 | 输出及转移条件 |
| --- | --- | --- |
| `discovery-design` | 探索者、设计者、综合者、独立 Decision Arbiter | 综合者提交 Decision Packet。Main 冻结其路径、revision 与精确字节的 SHA-256 后交给未参与设计的裁决者。可裁决事项通过后才进入交付。 |
| `delivery-convergence` | 工作包 owner、集成者、独立 Completion Assessor | 按写入范围并行实现，再按依赖证据汇合。缺口可修复就留在此阶段修复、复验，每轮由一名 fresh assessor 裁定。 |

恢复产生的新 run ID 仍归原逻辑阶段。跨 Agent 的 Handoff 为不可覆盖的新文件，标明任务、工作包、输入/依赖、契约 revision、证据与下一消费者。大产物独立存放，Workflow 结果传路径和摘要。并发写的范围须互斥，共享写入指定唯一 owner。

## 文件和裁决

| 权威文件 | 回答的问题 |
| --- | --- |
| `contracts/intent.md` | 用户最终需要什么，哪些结果、约束和操作得到授权？ |
| `contracts/execution.md` | 工作包、依赖、写入 owner、模型 profile、验收方法和停止条件是什么？ |
| `contracts/evidence.md` | 当前版本的哪些证据覆盖哪些验收场景，缺口和评估结论是什么？ |

任务根为工作区内 `.peri/adlc/tasks/<id>/`，各类决策、Handoff、证据、manifest 依 revision 关联；真实 Workflow journal 仍在 [Workflow 的 run 目录](30-workflow.md)。路径须确认在允许根内，写入不覆盖既有决策。Handoff 文本或模型自报身份/hash 均不能充当权限与 provenance。

Decision Arbiter 默认使用 fresh `opus`。同一 packet 上两次 fresh Opus 均未能合法裁决后可升级一次 fresh `fable`。`decided` 才接受；`needs_evidence` 继续补证；`invalid` 修正失配；只有产品意图、授权、不可逆动作或外部必要事实缺失等 `needs_user` 情形由 Main 询问用户。裁决不授予外部写入或发布权限。

## ADLC-DELIVERY-STATUS-001

Workflow execution、acceptance、post-processing、delivery 分开记录。引擎完成、返回报告或进度显示 100% 均不能替代独立验收。每个必需检查须有当前、可归因的结果；进度取需求覆盖、工作包完成、验收通过、缺口关闭四者的最低值。范围或完成条件改变须更新分母 revision。

Assessor 的 verdict 为 `complete`、`incomplete` 或 `blocked`。可修复的 `incomplete` 继续第二个 Workflow；用户任务终态为 `complete`、`blocked` 或 `cancelled`。仅在本轮完整证据支持 `complete` 后向用户报告交付完成。任务经验可进入项目本地记录，单次结果不会自动改写 skill 或全局策略。

## 契约索引

| 稳定 ID | 适用边界 |
| --- | --- |
| ADLC-ENTRY-001、ADLC-WORKFLOW-001、ADLC-COMPAT-001 | 上述用户入口、两个逻辑阶段、沿用现行 Workflow 工具与事件面。 |
| ADLC-STORAGE-001、ADLC-HANDOFF-001 | 任务根、文件不覆盖、可信来源和交接归属。 |
| ADLC-ARBITRATION-001、ADLC-HITL-001 | 独立裁决、裁决重试和仅由 Main 与用户交互。 |
| ADLC-MODEL-001、ADLC-CONCURRENCY-001 | 按节点代价选择 profile；独占写入、依赖就绪和并发上限。 |
| ADLC-GIT-BASELINE-001 | `writeIntent.path_allowlist` 以本次 Git 基线为比较边界；ignored 路径及已有 dirty 文件的同状态内容变化可能不可见，需结合实际 diff 与产物核对。 |
| ADLC-PROGRESS-001、ADLC-COMPLETE-001、ADLC-EVOLUTION-001 | 进度分母、独立完成判定、任务经验只入本地记录。 |

[返回 30 Workflow 编排](30-workflow.md) · [设计目录](README.md)
