# Swarm Mini 的 Agents API 兼容矩阵

基线为官方 Python SDK 3.76.1 的 [资源方法清单](https://github.com/openai/openai-python/blob/v3.76.1/api.md) 和 Node SDK 7.82.1 的联合类型。只核对 Agents 和 Vaults。将相同 HTTP 方法与路径模板合并，对 Peri 私有扩展单独计数。运行下列命令可逐条列出方法、处理函数、缺失项和事件类型。

```sh
python3 peri-swarm/scripts/check_agents_api.py /path/to/openai-python/api.md --node-root /path/to/node_modules/openai
```

| 资源 | 处理器 / SDK 操作 | 语义限制 |
| --- | --- | --- |
| Agents | 5/5 | 配置、模型与可用工具受网关约束。创建时冻结快照 |
| Automations 和 invocations | 10/10 | 只保证本部署可调度的执行与历史 |
| Environments、templates、files | 10/10 | 沙箱依赖配置，模板内容、凭据和实例化受限 |
| Vaults 和 credentials | 10/10 | 凭据投影仅支持已有的环境变量能力 |
| Sessions、events、items | 8/8 | 单条文本、取消、MCP 审批答复，额外支持 Peri 表单。官方列表用公开 ID 翻页 |
| Artifacts | 4/4 | 需配置对象后端。上传只通过工具 |
| 根 turns、subagents 及其历史 | 9/9 | 子线程仅投影能由会话树与自身 transcript 证明的对话。超限或无法证明时拒绝 |
| History Stores 与 Memory Stores | 15/15 | 管理操作、成员分页与带修订号的笔记。显式登记为 Peri 扩展，工具执行另计 |
| Outcomes 和 traces | 0/3 | 无托管评价与官方 trace 数据源 |
| 合计 | 71/74 | 按声明计数，不能用作端到端兼容率 |

## 字段与运行时缺口

- SSE 声明 17/43。缺环境生命周期 8、评价 7、推理摘要 4、子代理 3、预算 2、过期 1、命令输出增量 1。取消为独立终态。回放没有原始分块时间线。
- 官方输入事件 3/7。缺设置和清除 outcome、计算机操作审批、外部函数结果回填。批量事件、图像、任意角色与非文本内容受限。
- 官方 item 声明 4/17。工具调用与结果、推理、环境、子代理等类型的逐项差异由上方脚本列出。用量由可观测调用累计，缺失时不补零。审批、reasoning、模型选择、服务等级和 HTTP MCP 参数只接受已有实现能兑现的组合。
- 独立单机不承诺云端 fleet、跨机接管、预热池、托管租户隔离、计费额度、自动过期、远端访问程序、托管评估、计算机控制及官方 trace 导入。未配置的存储与沙箱能力须明确失败。现有 OTel 导出不能代替官方 trace 资源。

## 验证入口

运行 `cargo test --locked -p peri-swarm --no-default-features --lib --test it`，检查 HTTP 身份与分页、SQLite 子线程树、取消和回放。使用已启动的 Mini、可控模型与两套独立数据库运行 `node peri-swarm/scripts/sdk_sessions_e2e.mjs`。静态声明审计不会验证参数、事件顺序、存储或实际推理。
