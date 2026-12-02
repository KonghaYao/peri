# MCP Apps 的 ACP 会话与请求复用

状态：现行设计。以下描述下游 Host 与 Peri 之间的 Apps facade。

MCP App 的界面运行在下游 Host。Peri 保管 MCP 连接并把已获准的工具调用、资源和交互投影到 ACP。页面只取得限定作用域的 attachment；iframe、CSP、前端握手与展示生命周期由 Host 实施。

## 部署与准入

`PERI_MCP_APPS` 开启协议能力后，服务化部署还须通过 `AcpServerConfig.session_authorization` 注入可信会话授权。授权身份取自服务端连接，以 grant 的覆盖范围分别控制 AttachApps、AppOperations 与 ControlApps。缺少授权端口时，受控操作返回 `entitlement_denied`。敏感工具审批若没有在线接收端，返回 `approval_unavailable`；用户明确拒绝才是 `policy_denied`。

## 从工具结果打开页面

1. 启动环境中存在 `PERI_MCP_APPS` 即启用（包括空值或 `0`）。连接 profile 在进程内固定，并在 MCP 协商时传播 UI 能力。未启用时 Apps 方法报告能力关闭，普通 MCP 仍可运行。
2. 工具的 `_meta.ui.resourceUri` 声明关联资源，visibility 决定模型、App 各自可见性。合格的规范调用产生服务端 record；客户端通过 `peri/mcp/apps/list` 取得当前会话可附着的 descriptor。
3. `apps/attach` 绑定当前客户端和页面，返回 attachment 身份、连接 epoch 及请求上下文。attach 只交付已签发的快照（包含 effective 输入和原始结果），不会再次调用业务工具或触发第二次审批。实例化工具的 `isError: true` 也可作为可展示结果。资源 URI 来自服务端 record；调用方随后通过 `apps/request` 读取 `ui://` 资源，Host 消费内容及 metadata 后启动页面。[附着契约测试](../../peri-acp/src/host/apps_facade_attach_test.rs)
4. App 的 `tools/call` 经同一执行分派与适用的权限、交互审批。App 的响应保留 MCP 结果结构；模型或 Host 发起的调用由相应事件投影给页面，避免重复消费同一结果。

## 请求、重试与关闭

| 操作（前缀 `peri/mcp/apps/`） | 稳定行为 |
| --- | --- |
| `list`、`attach` | 按会话及在线连接列举、初次附着或重附着。客户端提供的页面 ID 用于定位，执行资格取决于服务端绑定。 |
| `request` | 受理 `tools/call`、`resources/read`、`resources/list`。携带 attachment、epoch、单调 seq；服务端按 namespace 与请求指纹登记。 |
| `cancel`、`detach`、`close` | 分别针对请求、页面附件、整个 App 的交互资格。关闭 App 不撤销已经 dispatch 的执行。 |
| `rerun` | 可信 Host 在自己的 namespace 对已知目标发起新调用，产生独立调用身份。 |

传输 JSON-RPC id 只匹配该次往返。业务重试复用原 seq 和同一操作，已在执行则加入等待，已完成则取原结果。序号冲突、跳跃、结果回收、namespace 失效均返回明确判决；结果过期不会重新执行。容量不足且未登记不消耗 seq。信封不合法或调用者没有在线 endpoint 在 ACP 层报错。

资源保留 `contents[]`、URI、MIME、text/blob 及条目 metadata；工具结果保留 `content`、`structuredContent`、`_meta`、`isError`。错误工具结果与 transport 错误分别传递。Host 在呈现前执行 origin、MIME 与隔离策略，页面不持有 peer 或服务器凭据。

## 兼容面

`peri/mcp/open`、`resource`、`app`、`invoke` 为旧客户端适配字段并复用同一 facade。旧 `app`、`resource` 由服务端生成请求键并进入同一账本。旧 `invoke` 复用规范执行与审批路径，但只取 Host 归属序号，不能为该别名承诺按键去重、容量判定或重取结果。新调用方使用上表方法。ACP facade 版本、旧信封版本及官方 Apps 协议版本分别标识不同契约，不能互相推导。

[Facade 类型与预算](../../peri-acp-types/src/mcp_apps_facade.rs) · [ACP 方法分发与别名](../../peri-acp/src/host/mcp_apps.rs) · [请求账本](../../peri-acp/src/host/apps_ledger.rs) · [交互归属](43-interaction-brokers.md)

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
