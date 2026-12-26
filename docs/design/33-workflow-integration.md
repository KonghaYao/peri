# Workflow 引擎的宿主集成协议

状态：现行设计。适用于 `@peri-code/workflow` 的 Node runner 和使用它的宿主。Peri 会话的启动、验收与关闭见 [Workflow](30-workflow.md)，MCP 的任务认领见 [Workflow 任务回填](31-workflow-mcp.md)。

一个子进程执行一个物理 run。宿主写 stdin、读 stdout，按换行分帧传输 UTF-8 JSON-RPC 2.0。请求用 `id` 匹配响应；任务和结果以无 `id` 的通知传递。所有运行输出须维持协议分帧，额外诊断可写 stderr。

## 协议版本

`package.json` 与 TypeScript 常量声明的协议为 **3**，当前 build ID 为 `@peri-code/workflow@0.3.0`。宿主以启动响应校验二者。仅匹配 npm 包版本不能证明 wire 或执行文件匹配。早期 `agent/run` 请求/响应与现行任务通知不兼容。

## 最小握手示例

先构建包。在包目录运行 `node dist/peri-workflow.js`，向 stdin 写入一行请求并保持输入打开：

```json
{"jsonrpc":"2.0","id":1,"method":"workflow/start","params":{"runId":"hello-1","cwd":".","script":"export const meta = {name:'hello', description:'Wire check'}; return {ok:true}","maxConcurrency":1}}
```

读到启动响应后继续逐行处理通知，以对应 `runId` 的 `workflow/done` 为运行终态。未知方法回错误 `-32601`，非法预算或回放结构回 `-32602`。如果脚本解析或异步执行在握手后失败，错误随终态通知返回。检查正常退出码时也要读取终态的 status。

## 请求、通知与任务

### 传输层

- **通道**：stdin（宿主→runner）+ stdout（runner→宿主）
- **帧格式**：newline-delimited JSON（每行一个完整的 JSON 对象）
- **编码**：UTF-8
- **协议**：JSON-RPC 2.0

### 消息类型

| 类型 | jsonrpc | id | method | params | result/error |
|------|---------|-----|--------|--------|-------------|
| Request | "2.0" | 有 | 有 | 有 | 无 |
| Response | "2.0" | 有 | 无 | 无 | 有（result 或 error） |
| Notification | "2.0" | 无 | 有 | 有 | 无 |

### 宿主 → Runner（入站请求）

#### `workflow/start`

启动一个新的 workflow run。

```typescript
// 请求
{ jsonrpc: "2.0", id: 1, method: "workflow/start", params: {
  runId:    string,        // 物理运行 ID，宿主通常生成 UUID
  cwd:      string,        // 工作目录
  budgetTotal?: number,     // token 预算，省略为无限制
  limits?: { maxAgents?: number, maxToolCalls?: number, maxElapsedMs?: number },
  resumeFromRunId?: string, // 宿主恢复时绑定来源 run
  resume?:  JournalEntry[], // 续跑时的历史 journal
  resumeTools?: ToolJournalEntry[] | null, // 续跑时的脚本工具调用记录；省略/null = 不回放
  script:   string,        // workflow 脚本函数体及可选 meta 声明
  args?:    unknown,       // 用户传入的参数（args 变量）
  maxConcurrency?: number, // 最大并发 agent 数
} }
// 响应
{ jsonrpc: "2.0", id: 1, result: { ok: true, protocolVersion: 3, buildId: "@peri-code/workflow@0.3.0" } }
```

成功响应表示启动参数已获接收；随后才解析脚本并异步执行。宿主必须在收到响应后随时准备好处理后续的 `agent/task` 通知与 `progress/event` 通知。

#### `workflow/kill`

中止当前运行的 workflow。

```typescript
// 请求
{ jsonrpc: "2.0", id: 2, method: "workflow/kill", params: { runId: string } }
// 响应
{ jsonrpc: "2.0", id: 2, result: { ok: true } }
```

**效果**：设置 `AbortController.abort()`。未完成任务的等待项以取消编码 `dead { reason: "killed" }` 结算（adapter 抛 `WorkflowAbortedError`）。workflow 停止推进并发送 `workflow/done` 通知（status: "killed"）。

### Agent 任务与结果

#### `agent/task`

发布一个 agent 任务（**通知**，无 `id`、无响应）。宿主登记 `taskId` → 认领执行 → 以 `agent/result` 通知回投结果（按 `taskId` 幂等）。旧版 `agent/run` 请求/响应已删除。

```typescript
// 发布（通知；无 id）
{ jsonrpc: "2.0", method: "agent/task", params: {
  taskId:   string,        // 单次 run 内唯一（`<runId>:<seq>`）；回填按它去重
  runId:    string,
  agentId:  number,        // 引擎层序列号（不是核心 AgentId）
  prompt:   string,
  schema?:   object,       // JSON Schema，要求结构化输出
  model?:   string,        // 模型选择
  maxTokens?: number,
  agentType?: string,      // 子 agent 类型
  isolation?: "worktree",  // 是否隔离工作区
  allowedTools?: string[], // 工具白名单
  label?:    string,       // 展示名称
  phase?:    string,       // 所属阶段
} }
```

#### `agent/result`

宿主回投任务结果（**通知**，无 `id`）。

```typescript
// 回填（宿主 → runner，通知；无 id）
{ jsonrpc: "2.0", method: "agent/result", params: {
  runId:  string,
  taskId: string,   // 与发布一致；未知/重复 taskId 忽略（幂等结算等待表）
  result: AgentRunResult,
} }
```

`AgentRunResult` 判别联合：
- `{ kind: "ok", output: string|object, usage: { outputTokens: number }, model?, toolCount?, tokenCount? }`
- `{ kind: "skipped" }`
- `{ kind: "dead", reason?: string, detail?: string }` —— `killed` 为取消编码，adapter 据此抛 `WorkflowAbortedError`。

**等待表与幂等**：adapter 发布前登记 `taskId → pending`（`registerTask`）；`agent/result` 按 `taskId` 结算（`handleTaskResult`），未知或重复投递直接忽略；run 结束/kill 收口时以 `dead { reason: "killed" }` 结算全部未完成项（`rejectPendingTasks`），不残留悬挂 promise。

**宿主职责**：
1. 加载正确的 LLM 模型（使用 `model` 参数）
2. 执行 ReAct 循环（prompt → LLM → tool calls → results → LLM → ...）
3. 管理 API 密钥及 runner 继承的进程环境，避免把宿主凭据交给脚本
4. 应用 `allowedTools` 过滤
5. 返回结果时包含 `usage.outputTokens`
6. 执行完成后以 `agent/result` 通知回投（`taskId` 幂等；取消/中止编码为 `dead { reason: "killed" }`）

**任务结算编码**：任务结果不再经请求/错误响应，统一在 `agent/result` 中编码：
- 取消/中止：`dead { reason: "killed" }` → adapter 抛 `WorkflowAbortedError`（旧链等价 `-32000` 错误响应）；
- 宿主内部失败：`dead { reason: "runagent-threw", detail }`（adapter 对空投递兜底同一 reason）；
- `-32603` 等 generic error 仅适用于仍有响应的宿主 → runner 请求（`workflow/start`、`workflow/kill`）。

### 脚本工具调用信道

脚本 `tool()` 的三条通知：`tool/task`（runner → 宿主，发布）、`tool/result`（宿主 → runner，回投）与 `tool/replayed`（runner → 宿主，续跑回放）。与 agent 任务共用回填幂等约定，但使用独立等待表，在宿主共享任务表中按工具种类分派，不占 Agent 并发槽，不计入 Agent token/工具计数。每次调用的持久记录（`tools.jsonl`）由 **Rust 宿主**写入，Node 侧只消费 `resumeTools` 前缀。

#### `tool/task`

发布一次脚本工具调用（**通知**，无 `id`）。宿主在会话可见视图内按 effective 名解析工具、走既有审批与 canonical 调用管线，并以 `tool/result` 通知回投终态。该任务与 Agent 任务共享宿主登记、领取和终态提交机制；工具任务不受 Agent 并发槽限制。

```typescript
// 发布（通知；无 id）
{ jsonrpc: "2.0", method: "tool/task", params: {
  taskId:   string,   // 单次 run 内唯一（`tool-<seq>`）；回填按它去重
  runId:    string,
  toolName: string,   // 只接受 effective 名；宿主解析，本进程不做前缀归一
  arguments: object,  // 省略 = 空对象；数组/null/原始值在 Node 侧即拒绝
  toolSeq:  number,   // 脚本工具调用在 run 内的连续序号（从 0 起，回放与 live 共用）
  agentSeq: number,   // 该调用前已完成的 agent() 数（= 已观察到的 agent_done 数）
} }
```

`taskId` 的 `tool-<n>` 序号与 `toolSeq` 是两套编号：前者只用于 `tool/result` 回填去重，后者是 `tools.jsonl` 的回放位置。

#### `tool/result`

宿主回投脚本工具调用终态（**通知**，无 `id`）。与 `agent/result` 同一条投递契约：任务表提交先于投递，Node 侧按 `taskId` 去重；未知 `taskId` 只记 stderr 警告，不影响其他未决调用。

```typescript
// 回填（宿主 → runner，通知；无 id）
{ jsonrpc: "2.0", method: "tool/result", params: {
  runId:  string,
  taskId: string,   // 与 tool/task 发布一致
  outcome:
    | { kind: "ok", content: string, structuredContent?: unknown }
    | { kind: "error", code: string, tool: string, message: string, details?: unknown },
} }
```

- `kind` 只有 `"ok"` / `"error"`；`content` 恒为字符串，`structuredContent` / `details` 无值时字段省略。
- `code` 取值为 `tool_not_found` | `invalid_arguments` | `tool_unavailable` | `policy_denied` | `approval_unavailable` | `not_executed` | `tool_error` | `protocol_error` | `task_accepted` | `outcome_unknown` | `cancelled`。
- 运行结束或取消时，`rejectPendingToolCalls` 以 `cancelled` 结算未决调用。
  取消信号生效后、工具入口卸载前，新调用也以 `cancelled` 拒绝，不占用工具序号，
  不发送 `tool/task` 或 `tool/replayed`。

#### `tool/replayed`

续跑回放一条已记录的工具调用（**通知**，无 `id`）。每回放一条在把记录值返回脚本**之前**发送一次；宿主据此把该条目补记进本 run 的 `tools.jsonl`。回放不发布 `tool/task`，不触发审批或真实执行。

```typescript
// 回放（runner → 宿主，通知；无 id）
{ jsonrpc: "2.0", method: "tool/replayed", params: {
  runId: string,
  entry: ToolJournalEntry, // { toolSeq, agentSeq, taskId, toolName, arguments, outcome }
} }
```

### 进度、持久化与终态通知

#### `progress/event`

工作流进度事件。宿主通常用于更新 UI panel。

```typescript
{ jsonrpc: "2.0", method: "progress/event", params: {
  type: "run_started"|"phase_started"|"phase_done"|"agent_started"|"agent_progress"|"agent_done"|"log"|"run_done",
  runId: string,
  // 每类事件特有的字段，见 ProgressEvent 类型
} }
```

#### `journal/append`

持久化一条 journal 记录。宿主应将条目追加到磁盘。

```typescript
{ jsonrpc: "2.0", method: "journal/append", params: {
  runId: string,
  entry: { key: string; seq: number; result: AgentRunResult }
} }
```

#### `journal/truncate`

清空当前 run 的 journal。

```typescript
{ jsonrpc: "2.0", method: "journal/truncate", params: { runId: string } }
```

#### `log`

引擎日志消息。

```typescript
{ jsonrpc: "2.0", method: "log", params: {
  level: "debug"|"event"|"warn"|"error",
  message: string,
  meta?: Record<string, unknown>
} }
```

#### `workflow/done`

workflow 执行完毕（不管成功/失败/中止）。

```typescript
{ jsonrpc: "2.0", method: "workflow/done", params: {
  runId: string,
  status: "completed"|"failed"|"killed",
  returnValue?: unknown,
  error?: string,
} }
```

这是**终态通知**——此通知后 runner 进程退出。宿主应清理资源、统计 token 用量、通知用户结果。

## 脚本工具与确定性回放

run 期间本进程把 `globalThis.tool` 安装到当前 run（`installToolGlobal`，run 结束时在
`finally` 恢复宿主旧值）。脚本可把确定性 MCP 工具调用交给宿主：

```js
const result = await tool('Read', { file_path: '/abs/path' })
// structuredContent 存在（非 null）→ 返回它；否则返回文本字符串
// 失败 → throw WorkflowToolError { code, tool, message, details? }
```

- `effectiveName` 必须是非空字符串；`arguments` 必须是普通对象或省略。数组 / `null` /
  原始值在本地以 `invalid_arguments` 拒绝，不发布 `tool/task`。
- `tool()` 发布 `tool/task`、等待 `tool/result`，按 `taskId` 结算；不注册 agent 任务，
  不占用 `maxConcurrency`，也不计入 `maxToolCalls` / token。
- 错误抛类型化 `WorkflowToolError`，脚本可 `try/catch`；run 结束/kill 时未决调用以
  `cancelled` 结算。回放记录中的 error 同样抛 `WorkflowToolError`（保留 `code`）。
- **结果不截断**、不做 schema 校验：schema 归 MCP 服务端，本进程只做 wire 形状检查。
- **不是安全边界**：脚本仍可使用 Node 原生能力（`process`、`require` 等）；`tool()`
  只把 MCP 调用交给宿主审批与执行，不提供沙箱或权限提升。
- 嵌套 `workflow()` 在同一进程、同一 run 内串行执行，共用同一 hook，不另建 run。
  宿主未接入工具通道的部署形态（如非会话路径）以 `tool_unavailable` 失败。

### 恢复与确定性回放

宿主以新的 run ID 启动恢复，将来源 run 写入 `resumeFromRunId`。严格读取 `journal.jsonl` 和 `tools.jsonl` 时，缺文件、I/O 错误、非法 JSON 或不连续的 Agent 序号需向调用方报告；有效的空文件表示来源运行没有相应调用。Agent 仅复用从 seq=0 起、参数 key 匹配的连续成功前缀；遇到 dead、skipped 或分叉后重新执行后续调用。脚本工具依据同一前缀决定是否复用，规则如下。

新建的 run 在发布脚本工具任务前，将序号和任务 ID 持久化到 `tools-issued.jsonl`。结果落盘后才提交工具终态；结果落盘失败会将任务记为 `outcome_unknown` 并使 run 失败。恢复前，宿主核对每条已发布调用的结果。旧格式保留有效 `tools.jsonl` 的读取能力。Unix 上运行目录及其父目录的新增条目也在首次准入前同步到磁盘；其他平台沿用文件系统对目录项的掉电保证。磁盘清理保留最近 50 个已结束且已释放运行锁的目录，正在运行或无法确认状态的目录单独保留。

恢复运行复制完继承的工具前缀、转入实时调用或未被取消而自然结束后，宿主才移除 `tool-replay.pending`。若取消打断了复制，即使随后收到 `workflow/done`，也保留标记并拒绝将该运行作为新的恢复来源，避免重复执行未复制的工具调用。

宿主把每次脚本工具调用写入本 run 的 `tools.jsonl`（`ToolJournalEntry`，字段：
`toolSeq` / `agentSeq` / `taskId` / `toolName` / `arguments` / `outcome`）。续跑时宿主经
`workflow/start.resumeTools` 回传该文件，Node 侧按下述规则前缀回放：

- 工具回放模块接管校验后的记录数组。只有引擎实际调用 `journalStore.read()` 时，
  `configureToolReplay(reusableAgentPrefix)` 才启用回放。新运行或脚本变更时不启用。
- **匹配条件**（全部满足才回放）：`entry.toolSeq === cursor`（当前脚本工具序号）、
  `entry.agentSeq <= reusableAgentPrefix`、`toolName` 严格相等、`arguments` 与
  `args ?? {}` JSON 深度相等。
- 命中时从回放数组移除该记录，递增 `cursor`，发送 `tool/replayed`，按记录
  `outcome` 返回 `structuredContent ?? content` 或抛错。此时不发布 `tool/task`。
- 首次转入实时调用或引擎因 journal 分叉执行 `truncate` 时，立即释放剩余回放记录，
  **不复位 `cursor`**。已回放的条目仍占用序号，后续实时调用从当前 `cursor`
  取 `tool/task.toolSeq` 并递增。取消和运行结束时也释放尚未消费的记录。
- 每次 `agent_done` 进度事件使已完成 agent 计数 +1（含 journal 命中的 agent），
  live `tool/task.agentSeq` 取该计数。
- 非安全边界不变：回放只复用宿主记录的结果，不校验 MCP schema、不截断结果。

## 运行结果落盘格式

宿主（Rust 侧 `peri-workflow` crate）在每次运行时把结果落到 `.claude/workflow-runs/<runId>/` 目录，npm 侧 `src/reader.ts`（`read` / `list` 子命令）读取同一格式。**本节是跨侧契约的单一事实源**：Rust 侧写入（[`WorkflowJournalStore`](../../peri-workflow/src/journal/workflow_journal_store.rs)）↔ npm 侧读取（`src/reader.ts`）双向对齐，任何字段变更必须两侧同步修改。

```
.claude/workflow-runs/<runId>/
├── script.js       # workflow 脚本源码副本（宿主 init_run 写入；reader 不消费）
├── state.json      # 最终状态快照（run_done 时原子写入：先写 .tmp 再 rename）
├── journal.jsonl   # 按序记录 Agent 调用，可在分叉时 truncate
├── tools.jsonl     # 脚本工具结果，与 Agent 序列分开
├── tools-issued.jsonl  # 已发布或已回放工具的位置、任务 ID
├── run-v2.lock     # 运行期间持有的文件锁及日志格式标识
├── tool-replay.pending # 恢复运行继承的工具前缀尚未确认
└── outputs/        # 超长文本提取文件（可选；return_value 无长文本时不存在）
    └── <label>.txt
```

### state.json 字段

宿主序列化 Rust `RunState`。顶层字段通常使用 snake_case；`unknownSideEffects` 保留其 wire 拼写。

| 字段 | 类型 | 说明 |
|------|------|------|
| `run_id` | string | 运行 UUID（与目录名一致） |
| `workflow_name` | string | 脚本 `meta.name` |
| `status` | string | `"completed"` \| `"failed"` \| `"killed"` |
| `outcome` | string \| 省略 | 引擎级 `"completed"` \| `"blocked"` \| `"failed"` \| `"killed"` \| `"unknown"`；`completed` 不代表验收通过，旧记录缺省为 unknown |
| `attempts` | array \| 省略 | journal attempt 记录；`attemptIndex` 为宿主观测到的执行尝试序号（引擎重试递增，cache 命中保留原值） |
| `execution_status` / `acceptance_status` / `post_processing_status` / `delivery_status` | string | 各自记录四维终态；旧记录缺少证据时保持未知。 |
| `write_intent`、`delivery_reason`、`git_observation_scope`、`postcondition_observation` | 可选 | 记录写入范围与 Git 观测边界。 |
| `budget_total`、`limits`、`limit_breaches`、`token_usage` | 运行限额与用量 | 使用当前物理运行的预算；旧记录缺失字段不作成功证明。 |
| `unknownSideEffects` | true \| 省略 | 存在未确认的脚本工具副作用时写 true；旧文件缺失不提供观测证明。 |
| `return_value` | unknown \| 省略 | 脚本顶层 return（超长字符串已外置为占位符，见下） |
| `script` | string | 脚本源码副本 |
| `args` | unknown \| 省略 | 新运行保存的启动参数，ACP resume 原样恢复；旧记录缺失时不可重建 |
| `max_concurrency` | number \| 省略 | 启动并发数；旧记录缺失时 Rust 兼容默认 3 |
| `started_at` | string | 运行启动 ISO 时间戳 |
| `finished_at` | string \| 省略 | 完成时间戳 |
| `error` | string \| 省略 | 失败原因（非失败时省略） |

### journal.jsonl 字段

每行一条 `JournalEntry`，包含 `key`、`seq`、`result` 与可选的 `attempt`：

| 字段 | 类型 | 说明 |
|------|------|------|
| `key` | string | agent 参数摘要（SHA256 哈希，用于 resume cache-hit） |
| `seq` | number | agent() 调用顺序号（跨子 workflow 单调递增；reader 按它升序） |
| `result` | object | `AgentRunResult`（camelCase wire 命名，见下） |

`result` 为 `kind` 判别联合：

- `{ "kind": "ok", "output": string\|object, "usage": { "outputTokens": number }, "model"?, "toolCount"?, "tokenCount"?, "phase"?, "durationMs"? }`
- `{ "kind": "skipped" }`
- `{ "kind": "dead", "reason"?, "detail"?, "durationMs"?, "tokenCount"? }`

其中 `toolCount` / `tokenCount` / `durationMs` / `phase` / `model` / `reason` / `detail` 均为可选，宿主未提供时省略；reader 读取时 `tokens` 取 `tokenCount`，缺失时回退 `usage.outputTokens`。dead 的 `durationMs`/`tokenCount` 缺省表示宿主未测量，不得当作 0。

### outputs/*.txt 与 `${label}` 占位符

`return_value` 中超过阈值（200 字节，宿主常量 `LONGTEXT_EXTRACT_THRESHOLD_BYTES`）的字符串由宿主 `extract_long_texts`（[输出提取](../../peri-workflow/src/journal/output.rs)）递归提取：

- **label 规则**：字符串在 JSON 中的字段路径即文件名——对象字段按点路径拼接（`a.b` → `outputs/a.b.txt`），数组元素按下标 `[i]`（`items[0]` → `outputs/items[0].txt`）；路径分隔符与控制字符替换为 `_`，连续点折叠为 `._`，空 label 回落 `unnamed`，同一 run 内归一到同名时追加 `-2`、`-3`…（宿主 `output_label` 是唯一权威）。占位符与文件名取同一 label，因此读取侧按 label 解析必然命中。
- 原位置替换为 `${label}` 占位符（如 `"${a.b}"`）；reader 用 `/^\$\{([^}]+)\}$/` **精确匹配整个字符串**，命中且存在对应文件则替换回原文，未命中（无对应文件 / 非整串占位符）时原样保留

## 分发与依据

Peri 使用离线 sidecar，按包名、版本、协议、build ID 与入口 SHA-256 校验，启动时不拉取 npm。独立宿主也能从显式版本的 npm 包运行同一 CLI。构建产物变化时，发布方需同时更新宿主校验依据；文档打包与 JS 入口摘要分开。

[TypeScript wire 类型](../../npm-packages/@peri-workflow/src/types.ts) · [runner 启动与终态](../../npm-packages/@peri-workflow/src/server.ts) · [工具回放](../../npm-packages/@peri-workflow/src/tool.ts) · [Rust wire](../../peri-workflow/src/protocol.rs) · [sidecar 校验](../../scripts/verify-workflow-sidecar.sh) · [运行手册](../../npm-packages/@peri-workflow/README.md)

[返回 Workflow](30-workflow.md) · [设计目录](README.md)
