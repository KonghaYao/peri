# 从选择插件到调用工具

状态：现行设计。用户在 TUI 选中已安装插件后照常输入任务。插件选择随这条输入发送，Agent 根据任务决定是否加载和使用其中的能力。

| 步骤 | 执行者 | 输入和结果 |
| --- | --- | --- |
| 选择 | 客户端 | 插件面板将插件 ID 加入待发输入，可再次选择以移除。先检查当前连接是否支持提交插件选择。 |
| 提交 | ACP 与会话输入队列 | 文本和选择随同一个输入身份进入会话。排队、移交或在运行中提交时，保留这次选择。 |
| 准备指引 | 会话执行器 | 合并显式选择、已移交输入的选择与 slash 命令来源并去重。只有匹配已安装插件及本会话可见 Loader，才生成给模型的指引。 |
| 建立连接 | 模型与 MCP pool | 对 Dynamic 来源，模型可用 ToolSearch 找到对应 Loader，再用 ToolInvoke 调用。Loader 从宿主配置解析来源；池负责连接、能力协商和发现。 |
| 调用业务工具 | 模型与 Agent | 成功发现的工具进入后续 Reason 的会话视图。对于 Deferred 工具，模型搜索参数说明并按目标名称调用；执行器按实际目标处理授权、取消和结果。 |

## 插件来源与范围

Peri 仅从自己的安装登记加载插件。用户目录为 `~/.peri/plugins/`，安装记录保存在 `installed_plugins.json` 的 `plugins` 数组中。清单位于安装目录内的 `.peri-plugin/plugin.json`。插件工具可使用 `${PERI_PLUGIN_ROOT}` 与 `${PERI_PLUGIN_DATA}` 引用当前安装目录与数据目录。

用户、项目和本地启用状态分别保存在 `~/.peri/plugin-settings.json`、`<project>/.peri/plugin-settings.json` 和 `<project>/.peri/plugin-settings.local.json`。模型配置仍由原来的设置文件管理。原生插件提供的技能、子代理、命令和 MCP 来源继续受会话冻结策略约束。关闭 `PluginMiddleware` 会在读取插件目录前排除整个来源。

旧版 Claude Code 安装登记、缓存与外部 Hook 不会被读取或回填。Peri 不自动注册外部市场，也不执行插件清单或设置文件中的 Hook。切换后需要使用的插件须通过 Peri 的插件管理入口安装并启用。[配置读取](../../peri-middlewares/src/plugin/config.rs) · [插件加载](../../peri-middlewares/src/plugin/loader.rs)

## 连接与工具目录何时改变

```mermaid
flowchart TD
    A["用户提交文本和插件 ID"] --> B{"本会话有匹配的 Loader？"}
    B -->|否| C["按普通输入处理"]
    B -->|是| D["宿主生成插件指引"]
    D --> E{"本次任务需要该来源？"}
    E -->|否| C
    E -->|是| F["模型搜索并调用 Loader"]
    F --> G{"连接与发现成功？"}
    G -->|否| H["返回认证或连接结果"]
    G -->|是| I["下次 Reason 读取新目录"]
    I --> J["按目标工具的权限执行"]
```

## 选择与权限

选择中传递插件 ID。连接地址、请求头、工作目录和凭据归宿主配置，客户端无法通过选择附带这些值。没有匹配 Loader 时，本次输入仍按正常路径执行。插件指引只给模型，基础 system prompt 继续沿用会话当前冻结代次。宿主发布新的冻结快照后，后续请求读取新代次。[插件指引生成](../../peri-agent/src/session/exec/executor/plugin_guidance.rs) · [输入协商](../../peri-acp/src/host/prompt/prompt_turn.rs)

Dynamic 控制何时建立连接，Deferred 控制可调用工具如何呈现给模型。已连接来源的工具仍可经 Deferred 发现。一次 Act 的目录在开始时固定，不能把刚加载的业务工具安排在同一批调用中。需要认证、配置已变或连接被关闭时，由 Loader 返回对应结果，用户可以在处理原因后重试。[Loader 实现](../../peri-middlewares/src/mcp/loader.rs) · [工具目录](20-tool-system.md) · [控制与清理](42-acp-mcp-control.md)

## 可观察契约

取消选择不会触发连接。提交后，模型获得的 Loader 必须来自当前会话，后续直接或代理调用都要服从目标权限。客户端回归覆盖选择与输入的绑定，宿主回归覆盖不存在、不可见和重复选择。[面板交互用例](../../peri-tui/src/kit/panels/plugin/panel_handler_test.rs) · [指引用例](../../peri-agent/src/session/exec/executor/plugin_guidance_test.rs)

[返回 20 工具发现与调用](20-tool-system.md) · [设计目录](README.md)
