# Swarm Dashboard 的数据与操作

> 状态：现行设计。Dashboard 是独立的终端 HTTP 客户端，管理一个已配置的 Swarm 网关。会话操作遵循 [托管 API](61-swarm-managed-api.md)，运维接入见 [Dashboard 手册](../../peri-swarm/dashboard/README.md)。

## 页面以什么为准

| 用户操作 | 数据与限制 |
| --- | --- |
| 查看会话、Timeline、Turns、Info | 网关 sessions、items、turns 的持久投影。列表先从网关拿一页，再在已载入集合按最近活跃排序；仅凭这一页不能推断后续记录的全局顺序。 |
| 创建、编辑、发送、取消、审批与删除 | 每次操作经网关校验，终态另行刷新；已有会话只编辑 API 支持的字段，使用 `agent.model`，不可修改 instructions。 |
| 读取 Vault 及 credential | 走带 Agents beta 头的只读路由，只展示公开字段；没有显示 secret、创建、删除或轮换的操作。 |
| Agent metrics | 网关聚合 turn 用量；窗口和扫描上限会影响统计范围，truncated 要明确显示，缺失的 token 值保留为空。 |
| Core metrics、Request log、Query | 单独配置的 OpenObserve。Core metrics 读 PromQL 计数器和直方图；Request log 查请求流；Query 只提交有界的单条 SELECT，手动分页。 |

侧栏存在而后端尚无数据来源的页面展示能力说明，例如 Sandbox metrics 没有 CPU、内存数据。Agents 和 Automations 等资源即使已有网关 API，Dashboard 也不会把空页面显示为可管理的实体列表。各页能力见 [页面状态](../../peri-swarm/dashboard/src/app/types.rs)。

## 交互、并发与失败

终端线程渲染页面、焦点、表单与 HitMap。一次渲染同时生成命中区域，鼠标和键盘都进入同一动作状态机；宽度变化后按最新布局命中。后台 worker 单独持有 HTTP 客户端。切换页面、连接或筛选时使旧请求代次失效，晚到响应不能覆盖新的视图。[交互状态](../../peri-swarm/dashboard/src/app.rs) · [后台客户端](../../peri-swarm/dashboard/src/worker.rs)

可见页面按用途轮询，Query 只有手动运行。成功刷新替换有效结果；暂时失败保留最近成功的数据并标出陈旧状态，退避不会让慢页面更频繁。401 暂停受保护请求并提供重试和设置入口，未认证的健康检查不能消除鉴权失败。409、502 等保留网关给出的可恢复性与原因，不会用本地推测改写会话状态。[轮询策略](../../peri-swarm/dashboard/src/poll.rs) · [客户端契约](../../peri-swarm/dashboard/src/api.rs)

## 连接与凭据

首次连接先检查无 Bearer 的 health，再校验带 Bearer 的会话列表请求，通过后才保存本地配置。配置编辑失败保留当前连接，退出登录要确认文件实际删除。配置通过临时文件原子替换，在 Unix 上限制目录、文件权限；日志、调试输出与设置页不回显密钥。网关客户端禁止自动重定向以免转移凭据。[配置](../../peri-swarm/dashboard/src/config.rs)

OpenObserve 与网关有独立地址和凭据，数据由网关 OTel 导出。未配置观测端点时，相关页显示配置入口，网关 Agent metrics 仍可工作。Query 客户端约束查询形状与返回量；实际权限由 OpenObserve 账户和部署访问控制决定。专用账户在当前部署具有管理权限，不能把页面 SELECT 检查当作远端只读授权。[查询校验](../../peri-swarm/dashboard/src/query.rs) · [部署配置](../../deploy/README.md)

[返回 60 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)
