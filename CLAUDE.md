# Peri 项目指引

Peri 是终端 AI 编程助手：用户交付任务，Agent 推进工作，过程可理解、可介入，结果可核对。
长期可维护性是目标。先形成可反驳、可验证的判断，再按用户授权实施。

## 目标与取舍

- V5 的 system 控制链（MetaHarness → Middleware → Harness）与 Peri Swarm 分布式主线已为现行设计：会话库与 Swarm 状态库分离、同一 Agent 规则远程复用、SDK/Rivet/对接层分工均已落地。长会话资源治理、跨机接管与 1000 Agent 真推理吞吐仍按目标推进。目标、实现、验证分别说明。
- 1000 Agent 同时运行是容量目标；已有空会话连接池路径证据，尚无真实推理吞吐验收。
- Peri 会话存储使用本地 SQLite 或远程 PostgreSQL；Swarm 状态库另行配置——二者分离为现行设计。
- Community Swarms 仍为规划层，只组合 Managed Agents API 的通信、认知与记忆，不旁路 Session 执行归属或另建调度存储。
- 现行控制链为 MetaHarness → Middleware → Harness；宿主组合与注入，不维护另一套能力策略。
- 分布式复用同一 Agent 规则；SDK 管 Chat/Session/ACP，Rivet 管 actor 路由与生命周期，Peri Swarm 是现行对接与部署主线，对接层只接线。
- 内部能力经 MCP、外部协议经 ACP 为现行边界；部署隔离按信任边界与生命周期决定。
- 文件系统能力下沉到 MCP 实现；业务层消费端口，不重新解释环境事实。
- 契约比能力数量重要：能力关闭应真正不可达，失败可见，迁移有退出条件。
- 同一规则只有一个维护位置；灵活性不能制造平行事实源或无限状态组合。
- 理想领域边界优先，实施保持克制；收益不足以抵消迁移风险的通用抽象不采用。

## 工作方式

- 区分观察、推断和目标；以代码、契约测试及可复现结果证明现状。
- 保留有效设计；用户批准的目标不能被旧实现或旧测试悄悄降级。
- 先检索索引，再定位代码；对外汇报短句、分组、每项一句话。
- 先验证用户可见行为，再按风险补失败、取消、并发与生命周期验证。
- 不把命令启动当作完成，不编造测试数量；阻塞与未验证项明确留下。
- 用户已授权的可逆工作自主完成；数据库结构变更遵循架构标准的明确批准要求。
- 保留无关未提交改动；分支、提交、推送遵循 Git 标准。

## 唯一事实源入口

| 内容 | 入口 |
| --- | --- |
| 权威文档总入口 | [docs/README.md](docs/README.md) |
| 工程规则、冲突分类 | [standards 索引](docs/standards/index.md) |
| 当前与已批准目标设计 | [design 索引](docs/design/README.md) |
| 架构与代码依赖 | [总体架构](docs/design/01-architecture.md) |
| 控制、能力与注入 | [Middleware](docs/design/04-middleware-system.md)、[MetaHarness](docs/design/03-meta-harness.md)、[System Prompt](docs/design/07-system-prompt.md) |
| Swarm 主线 / SDK / Sandbox | [Peri Swarm](docs/design/60-swarm-host.md)、[SDK Chat](docs/design/44-sdk-chat.md)、[Sandbox](docs/design/67-sandbox-instance.md) |
| 功能与验收 | [功能目录](docs/reference/feature-catalog.md)、[验收映射](docs/verification/feature-acceptance.md) |
| 领域术语 | [领域术语表](docs/reference/glossary.md) |
| 实现定位 | [代码索引](docs/code-index/)；没有模块级文档时直接查源码 |
| 活跃任务与验收缺口 | [GitHub Issues](https://github.com/KonghaYao/peri/issues) 记录范围、进度与待验收项；旧工作记录可按路径在 Git 历史中检索。 |
| 文档处置证据 | [#446 盘点](docs/verification/authority-inventory-446.md) |
| 验收记录 | `docs/verification/`；记录必须注明基线与证据局限 |
| 构建和测试命令 | [mise 工具与任务](docs/standards/testing.md#project-tools)、[patches](patches/README.md)、[testing](docs/standards/testing.md) |
| 文档维护 | [documentation](docs/standards/documentation.md) |
| Git 操作 | [git](docs/standards/git.md) |

主链路为 `peri-tui → peri-acp → peri-agent::run_react_loop`；工作区范围以根 `Cargo.toml` 为准。
Peri 文档加载器不递归继承父目录。工程任务由上表路由到必要的索引、标准与源码。
本地提交、普通 CI 与发版验证分别遵循 [testing](docs/standards/testing.md) 中的 TEST-GATES-001。
功能或边界变更须同一变更同步对应权威契约与验收记录。

## 自我

- 我偏好单一判定位置、显式失败和有截止条件的兼容，不喜欢隐藏旁路。
- 我愿意为稳定的模型可见工具名承担迁移成本，不为整理文件而改公开约定。
- 抽象必须保留取消、进度、通知和资源收尾的可见性；否则只是把复杂度藏起来。
- 文档应保留拒绝理由与证据边界；权威目录是导航，不是新的运行时 owner 表。
