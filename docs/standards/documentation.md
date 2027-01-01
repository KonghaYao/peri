# CLAUDE.md 文档规则

### DOC-ROOT-001

- **Scope**：根 `CLAUDE.md`。
- **Rule**：根文件承载项目设计哲学与任务路由：先阐明产品目标、设计取舍、行事风格、代码与测试理念，再提供模块、standards、design、GitHub Issues 与命令入口。理念说明理由、默认选择及适用边界，不充当已实现能力清单；可执行工程细则仍由 standards 单一维护，不复制模块 inventory、实现细节或事故叙事。预算：不超过 6KB 且不超过 120 行。
- **Verify**：`wc -c -l CLAUDE.md`；人工检查是否能据此判断方案取舍，且具体约束与验证仍路由到对应 standards。

### DOC-AUTHORITY-001

- **Scope**：仓库维护的权威文档，包括跨模块和包级契约、工程规则、领域术语与验收记录。
- **Rule**：权威正文集中在 `docs/`。位置例外仅限 `README.md`、`AGENTS.md` 和 `CLAUDE.md`，适用于根和子目录。入口可以直接链接对应专题。包需要离线说明时，从权威源生成发布物；修改回到同一源文档。模型提示词、工具描述、技能加载资源、例子与发布日志按各自的运行和分发位置维护；其中引用产品契约时链接到 `docs/`。
- **Verify**：运行 `python3 scripts/check-feature-catalog.py` 检查功能目录的权威链接和仓内常见权威文档声明。审阅新增 Markdown 时按用途核对归属。

### DOC-LOADER-001

- **Scope**：项目指令与段落覆盖文档的来源（`AgentsMdMiddleware`）。
- **Rule**：文档读取不向父目录递归继承。主会话项目指令由 builtin `workspace` 实例按 `peri-instruction://workspace/{main|local}` 资源提供：主文档候选是 cwd 下的 `AGENTS.md` → `CLAUDE.md` → `.claude/AGENTS.md`（取首个存在；选中文件为空即视为不存在且不试后继），`CLAUDE.local.md` 独立成 local 资源；`@import` 展开（深度上限 3、防环、越界保留占位符并 warn）与 excludes 都在 provider 侧，宿主 `AgentsMdMiddleware` 不直接读盘或回退宿主文件读取；默认注入冻结正文，仅在 [ARC-FROZEN-001](architecture-contracts.md#arc-frozen-001) 规定的已提交 Async Compact 后，由主会话宿主通过同一可信 provider 的既有 `index`、`main`、`local` 资源一次无缓存刷新；刷新端口只在存在宿主 `SessionState` 与执行环境、`AgentsMdMiddleware` 面未关闭且非冷恢复隐藏子线程时绑定（隐藏子线程会进入 `SharedSessions`，由运行时 deny 键禁止刷新），读取只接受 Unix 本地已连接的可信 builtin workspace，任一门禁不满足或读取/来源/摘要校验失败都不发布新快照；子 Agent / Workflow 不自行刷新，沿用继承快照。段落覆盖文档同样经资源面读取（`peri-meta://workspace/{section_id}`，语义见 [meta-harness 设计](../design/03-meta-harness.md)），不可得时准入阶段 warn 并保持内置段落；Async Compact 刷新时必须区分已确认删除与读取失败。段落只重读已启用键，和项目指令一起通过整份快照校验及 CAS 才能生效。
- **Verify**：人工检查 `mcp-packages/workspace/src/resources/instructions.rs`（候选优先级、`@import`、excludes）、`mcp-packages/workspace/src/resources/meta.rs`（段落覆盖来源）与 `peri-middlewares/src/agents_md/mod.rs`（纯 adapter、无 `std::fs`）。

### DOC-STABLE-001

- **Scope**：全部规范和 CLAUDE 文档。
- **Rule**：可执行工程规则在 standards 中使用稳定 ID、Scope、Rule、Verify；根文件的设计哲学不另造规则 ID，具体约束引用适用标准。不写动态数量、固定源码行号或事故叙事。用路径、符号、测试名或命令定位事实源。
- **Verify**：`rg -n ':[0-9]+|[0-9]+\s*个' docs/standards` 后人工确认命中不是命令、ID 或必要语义。

### DOC-UPDATE-001

- **Scope**：改动架构、规则、模块入口或文档 loader。
- **Rule**：实现变更同时检查是否影响对应 standards、测试 canonical 路由和命令；只更新受影响的单一事实源，避免平行副本。
- **Verify**：`git diff --check`；人工按本文件和 `docs/standards/index.md` 检查受影响路由与事实源。

### DOC-HISTORY-001

- **Scope**：活跃工作、调查报告、实施记录与复盘。
- **Rule**：需要跟踪的工作在 [GitHub Issues](https://github.com/KonghaYao/peri/issues) 记录范围、进度、未决事项和验收条件，优先更新已有相关议题。已批准的设计（包括 npm 包和部署契约）由 `docs/design/` 维护；可复核的验收结果记入 `docs/verification/`，注明基线与局限。关闭议题前同步受影响的设计、标准与证据。已移除的过程文档从 Git 历史检索。[变更日志](../../CHANGELOG.md)中区分主线、发布版与独立组件，按对应标签核对资产，不用主线状态改写历史验收。
- **Verify**：抽查相关议题的状态、未验收项及其设计或验证链接；需要引用历史裁决时，核对原提交及文件。复核 #446 历史盘点时，先确保本地可解析清单所列基线，再运行 `python3 scripts/check-feature-catalog.py --inventory`。该命令检查历史集合，不替代当前全仓链接扫描。

### DOC-DESIGN-001

- **Scope**：`docs/design/`。
- **Rule**：只保存已批准的现行设计或目标设计，并在文首标明状态。保留 README 作为总入口，正文文件名采用稳定的双位编号和主题名（如 01-architecture.md）。主文说明执行路径、责任和专题入口，子文档说明行为、失败边界及其代码或验收依据。新增专题使用空闲编号并挂回主文，避免为插入一篇文档重排已有编号。调查报告、迁移批次、实施计划、完成清单、复盘、draft/proposal 与未采纳方案不得留在该目录；需要跟踪的进度更新到对应 GitHub Issue，历史版本由 Git 保留。设计不得复制动态 inventory 或固定源码行号。
- **Verify**：运行 `python3 scripts/check-feature-catalog.py` 检查编号唯一和从 README 可达，再核对每份设计状态；`rg -n '状态：.*(draft|proposal)|分批执行计划|完成清单|本轮仅分析|未采纳' docs/design` 后人工确认无过程文档。

### DOC-REFERENCE-001

- **Scope**：`docs/reference/` 与面向使用者的 `docs/*.md`。
- **Rule**：生态背景、操作手册和可重复 checklist 可以保留，但必须声明不具权威性并链接对应 design/standard；不得保存某次执行的勾选状态或临时结果。
- **Verify**：检查 `docs/reference/README.md` 路由；checklist 不含已完成勾选，引用的权威文档存在。

### DOC-LINK-001

- **Scope**：文档移动、合并与删除。
- **Rule**：同一变更同步根 `CLAUDE.md`、standards、code-index、验证记录和其他受影响的仓内引用，必要时在相关 GitHub Issue 更新入口。历史语境只保留有效的当前导航；被删过程文档通过 Git 检索，不在现行文档中保留失效直链。
- **Verify**：运行 `python3 scripts/check-feature-catalog.py --scan-links` 与 `git diff --check`；用 `rg` 检查旧文件名无残留。
