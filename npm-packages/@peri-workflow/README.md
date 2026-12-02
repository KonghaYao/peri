# @peri-code/workflow

> Workflow runner for the Perihelion agent — JSON-RPC 2.0 stdio bridge with built-in CLI subcommands.
> **Host-language-agnostic**: any language that can spawn a Node.js child process and speak JSON-RPC over stdin/stdout can integrate.

## 这是什么？

`@peri-code/workflow` 是一个独立的 Node.js 进程，承担两件事：

1. **工作流编排（JSON-RPC 模式，主路径）**——解析用户编写的 workflow 脚本，按 DAG 逻辑调度 agent 调用（`agent()`、`parallel()`、`phase()`），并通过 JSON-RPC 2.0 协议与宿主进程通信。
2. **运行诊断（CLI 子命令模式）**——读取运行结果、验证脚本，并提供 ADLC 文件边界与阶段产物检查。

宿主进程（Rust、Go、Python 等）负责**执行 agent**——管理 LLM API 密钥、运行 ReAct 循环、执行工具调用。

```
用户编写 workflow 脚本
        │
        ▼
┌───────────────────┐   JSON-RPC 2.0   ┌─────────────────────┐
│  peri-workflow    │◄────────────────►│  宿主进程 (Rust)     │
│  (此包, Node.js)  │   stdin/stdout   │                     │
│                   │                  │  执行 agent()       │
│  编排 agent()     │──agent/task─────►│  管理 LLM 密钥       │
│  parallel()       │                  │  运行工具            │
│  pipeline()       │◄──agent/result───│                     │
│  phase()          │                  │                     │
└───────────────────┘                  └─────────────────────┘
```

无参数运行时为 JSON-RPC 模式；`read`、`list`、`validate`、`boundary`、`adlc` 和 help 使用 CLI 模式。

## 安装

Peri（Rust 宿主）**随二进制分发本包构建出的单文件 bundle 作为 sidecar**，不把 JS 嵌入二进制：发行归档在可执行文件旁携带
`peri-resources/workflow/<内容身份>/`（`<内容身份>` = `dist/peri-workflow.js` 构建产物的 sha256 前 12 位），
首次使用时校验身份与摘要并发布到本机缓存 `~/.peri/workflow/<version>/<内容身份>/`，之后离线复用。
`peri workflow --help` 与 workflow 工具走同一份已校验产物。

- 默认**不联网**：按顺序尝试各本地来源，仅当没有任何来源通过身份与摘要校验时 fail closed（缓存缺失但 sidecar 有效时仍可运行；错误信息给出 sidecar 路径与可选入口）。
- Peri 运行时不访问 npm/registry；下面是给非 Peri 宿主或手工调试的独立渠道。
- 部署方可显式指定包目录：`PERI_WORKFLOW_ARTIFACT_DIR`（仍按随包身份与 `WORKFLOW_ENTRY_SHA256` 校验）。
- `dist/` 为构建产物（`bun run build` 可复现字节）、**不入库**：由发布链在打包前构建并随发布包携带，消费方按固定 SHA-256 pin 校验。仓库开发时先 `bun run build`，再用 `node dist/peri-workflow.js --help`。

npm 渠道（给非 Peri 宿主或手工调试）仍然可用：

```bash
npm install -g @peri-code/workflow
```

或通过 npx / bunx 使用（无需全局安装）：`npx -y @peri-code/workflow@0.3.0` / `bunx @peri-code/workflow@0.3.0`

> **⚠️ npx 必须带显式版本号**：机器上若全局装过旧版（如 0.1.1），`npx -y @peri-code/workflow` 会**静默复用全局旧版**而不下载最新版——旧版没有 CLI 子命令，`list` / `read` / `validate` / `--help` 全部无输出且 exit 0（看似成功实则什么都没跑）。显式 `@0.3.0` 才能强制使用 registry 上的目标版本。清理全局旧版：`npm uninstall -g @peri-code/workflow`。
>
> **版本兼容**：0.3.0 的 Node wire 为 `agent/task` + `agent/result`（`periProtocolVersion = 3`），与 0.2.0（`agent/run` 请求/响应）**不兼容**，宿主与引擎必须成对升级（见 [Workflow 宿主集成协议](https://github.com/KonghaYao/peri/blob/main/docs/design/33-workflow-integration.md)「协议版本」）。
>
> 该路径属于手工/调试用法：Peri 自身按上文的 sidecar + 摘要校验消费，不使用 npx 直接执行。

**消费端无需构建**：发布的包自带 `dist/peri-workflow.js`（自包含单文件，engine 一并打包、零运行时依赖），Node.js ≥ 18 直接运行。

## 快速开始

### 1. 写一个 workflow 脚本

脚本是 AsyncFunction body，**只允许一个 `export const meta`**（name + description 必填，执行前剥离）；engine 注入顶层自由函数 `agent()` / `parallel()` / `phase()`，结果用**顶层 `return`** 返回，禁止 import 和其他 export。

```javascript
// workflow-demo.js
export const meta = {
  name: 'demo-workflow',
  description: 'A simple demo',
}

const research = await agent('Research quantum computing', {
  agentType: 'explorer',
})

const summary = await agent('Summarize the findings', {
  model: 'claude-sonnet-4-20250514',
})

return { research, summary }
```

### 2. 宿主启动 workflow

宿主需要实现两个能力：

**A) 解析并启动已校验的引擎产物**（宿主自选校验口径；Peri 的做法见下）：

```rust
// 伪代码 (Rust) — 宿主先从随包 sidecar 或本机缓存解析入口，校验后直接运行 node。
// Peri 的实际实现：sidecar `peri-resources/workflow/<内容身份>/` → 缓存
// `~/.peri/workflow/<version>/<内容身份>/`，身份 + sha256 摘要均校验（见
// peri-workflow/src/runner/artifact.rs）；不执行未经校验的网络内容。
let entry = resolve_and_validate_local_artifact()?; // 例如 node 直跑已验证的 dist/peri-workflow.js
let child = Command::new("node")
    .arg(&entry)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .spawn()?;

// 发送 workflow/start
send_json(&mut child.stdin, json!({
    "jsonrpc": "2.0", "id": 1,
    "method": "workflow/start",
    "params": {
        "runId": "<uuid>",
        "cwd": "/home/user/project",
        "budgetTotal": 200_000,
        "script": fs::read_to_string("workflow-demo.js")?,
    }
}));
```

**B) 响应 agent/task 通知并以 agent/result 回投**：

```rust
// 读取 stdout，解析 agent/task 通知（无 id、无响应）
if method == "agent/task" {
    let task_id = params["taskId"].as_str().unwrap();
    let prompt = params["prompt"].as_str().unwrap();
    let result = execute_llm_agent(prompt, &api_key).await?;
    // 回投：通知形式，按 taskId 幂等结算 Node 侧等待表
    send_json(&mut child.stdin, json!({
        "jsonrpc": "2.0", "method": "agent/result",
        "params": { "runId": params["runId"], "taskId": task_id,
                    "result": { "kind": "ok", "output": result, "usage": {"outputTokens": 500} } }
    }));
}
```

### 3. 接收结果

宿主监听 `workflow/done` 通知：

```rust
// stdout 中收到
{ "jsonrpc": "2.0", "method": "workflow/done", "params": {
    "runId": "<uuid>",
    "status": "completed",
    "returnValue": "..."
}}
```

## 协议

完整的 JSON-RPC 2.0 协议规范（传输层、消息类型、请求/响应/错误码约定、时序）见 [Workflow 宿主集成协议](https://github.com/KonghaYao/peri/blob/main/docs/design/33-workflow-integration.md)。

### 宿主 → Runner

| 方法 | 类型 | 描述 |
|------|------|------|
| `workflow/start` | Request | 启动一个 workflow run（含脚本源码，立即返回，异步执行） |
| `workflow/kill` | Request | 中止当前 workflow（发送 `workflow/done`，status: "killed"） |
| `agent/result` | Notification | 回投任务结果（`AgentRunResult`；取消编码 `dead { reason: "killed" }`，adapter 转为 `WorkflowAbortedError`） |

### Runner → 宿主

| 方法 | 类型 | 描述 |
|------|------|------|
| `agent/task` | Notification | 发布一个 agent 任务（宿主登记 `taskId` → 执行 → 以 `agent/result` 通知回投；按 `taskId` 幂等） |
| `progress/event` | Notification | 进度更新（run_started / phase_started / phase_done ...） |
| `journal/append` | Notification | 持久化 journal |
| `workflow/done` | Notification | workflow 完成 |

## 宿主实现检查清单

想对接 `@peri-code/workflow`，你的宿主需要实现：

- [ ] 解析并校验本地引擎产物（随包 sidecar 或校验过的本机缓存；显式路径优先）后 `node <entry>` 启动；不要直接执行未经校验的网络内容
- [ ] 在 `stdin` 上写 newline-delimited JSON，在 `stdout` 上读 newline-delimited JSON
- [ ] 发送 `workflow/start` 请求（含脚本源码）
- [ ] 处理 `agent/task` 通知：登记 `taskId` 并执行 LLM agent，完成后以 `agent/result` 通知回投（`taskId` 幂等；取消/中止编码为 `dead { reason: "killed" }`）
- [ ] 处理 `progress/event` 通知（更新 UI progress panel）
- [ ] 处理 `journal/append` 通知（持久化到磁盘）
- [ ] 处理 `workflow/done` 通知（清理资源、通知用户）
- [ ] 实现 `workflow/kill` 发送（用户中止 workflow 时）
- [ ] **安全：子进程 env_clear()，禁止注入 API 密钥**

## 读取运行结果（CLI 子命令）

宿主（Rust 侧 `peri-workflow`）把每次运行落到 `.claude/workflow-runs/<runId>/`：
`state.json`（状态与 return value，超长文本以 `${label}` 占位符外置）、`outputs/`（外置长文本）、`journal.jsonl`（每个 agent 调用的结果）。

`peri-workflow` 二进制内置读取子命令（从仓库任意子目录运行，自动向上定位 `workflow-runs` 根；占位符原位替换回完整内容）：

```bash
peri-workflow read <runId>         # 完整报告：状态 + return value + 每个 agent 全量输出
peri-workflow read <runId> --short # 仅状态与 agent 统计表
peri-workflow read <runId> --json  # 结构化 JSON（stdout 只输出 JSON，供脚本消费）
peri-workflow list                 # 列出所有 run（按结束时间倒序）
peri-workflow list --json          # 同上，JSON 形式
peri-workflow validate <script.mjs> # 校验 workflow 脚本语法（exit 0/1）
peri-workflow validate <script.mjs> --json # 结构化校验结果
peri-workflow boundary snapshot <request.json> # 有界文件基线
peri-workflow boundary compare <request.json>  # 基线与当前文件对账
peri-workflow adlc check-stage <request.json>  # 必需产物和身份检查
peri-workflow adlc plan <request.json>         # 按依赖和缺口生成恢复建议
peri-workflow --help               # 用法帮助
```

无参数运行时保持 JSON-RPC 模式（宿主集成）；带子命令即 CLI 模式，互不干扰。通过 `npx` / `bunx` 也可直接用（npm 渠道，手工/调试）：

```bash
npx -y @peri-code/workflow@0.3.0 list
npx -y @peri-code/workflow@0.3.0 read 019fc025-c4d9-7d52-a30a-7409229e3148 --short
npx -y @peri-code/workflow@0.3.0 validate my-workflow.mjs
```

Peri 用户可把上述前缀替换为 `peri workflow`，始终使用随二进制分发并校验过的同版本 bundle
（随包 sidecar 或已校验缓存 `~/.peri/workflow/<ver>/<内容身份>/`）。
`boundary` 和 `adlc` 使用请求文件，返回 JSON；非零退出或 `ok: false` 不能当作检查通过。
请求类型和固定上限见 `src/boundary.ts`、`src/adlc.ts`；编排策略与完整步骤由
[ultra-adlc skill](https://github.com/KonghaYao/peri/blob/main/mcp-packages/workspace/src/resources/builtin/skills/ultra-adlc/SKILL.md) 维护。
文件 gate 不评价产品语义，通用 Workflow 仍允许零次 Agent 调用；任何检查都不构成写权限沙箱。

### validate：agent 写脚本前的语法校验

workflow 脚本由引擎执行，但引擎的 `parseScript` 只查语法 / export / import；**常见的运行时错误**（`workflow.agent(...)` 旧式调用、缺 `export const meta`、无顶层 `return`）要等执行时才炸。`validate` 在引擎检查之外补了这些静态检查，agent 写完脚本先跑一遍再执行：

```bash
peri-workflow validate my-workflow.mjs
# ✓ my-workflow.mjs 校验通过 (demo-workflow)
# ✗ my-workflow.mjs 校验失败（2 个错误）：
#   ✗ 检测到旧式调用 workflow.agent(...)：引擎注入的是顶层自由函数，请改为直接调用 agent(...)（无需 workflow. 前缀）。
#   ✗ workflow 脚本必须包含 export const meta = { name, description }（宿主依赖 meta.name 标识 workflow）。请补上 meta 声明。
```

检查项：

| 级别 | 检查 | 来源 |
|------|------|------|
| error | 语法错误 / 多余 export（含 `export default`）/ `import` / meta 非字面量或缺字段 | 引擎 `parseScript` |
| error | `workflow.agent(...)` 等旧式调用（含修复指引） | 静态检查 |
| error | 缺 `export const meta = { name, description }` | 静态检查 |
| warning | 无 `return` 语句（脚本将返回 undefined） | 静态检查 |

```bash
# 结构化输出（供脚本 / agent 消费）
peri-workflow validate my-workflow.mjs --json
# { "file": "...", "ok": false, "meta": {...}, "errors": [...], "warnings": [...] }
```

> **旧格式脚本说明**：早期遗留的 workflow 脚本可能没有 `export const meta`（或使用
> `workflow.agent(...)` 旧式调用），validate 会将其标为 error。这是**预期行为**——按当前
> 引擎与宿主协议，新脚本必须带 `export const meta = { name, description }`；旧脚本
> 执行前建议先用 validate 检查并按提示修正（错误信息自带修复指引）。

## 构建与测试（参与开发）

源码按职责拆分为 `src/` 下的多个模块（types / rpc / adapter / server / jsonrpc / reader / cli / index，
其中 jsonrpc.ts 承担 readline 主循环），构建时由 `bun build src/index.ts` 打包为单文件；测试用 `bun test`（`test/` 目录：各模块单测 +
`test/e2e.test.ts` 黑盒模拟宿主通过 JSON-RPC 驱动真实二进制全链路）。

```bash
# 1. 类型检查（tsc --noEmit）
npm run typecheck
# 2. 单元 + e2e 测试（bun test）
npm test
# 3. 覆盖率门禁（行覆盖率 ≥ 80%，不达标 exit 1）
npm run test:coverage
# 4. 打包为单文件（零外部依赖）
npm run build   # 等价于：
#   bun build src/index.ts \
#     --outfile=dist/peri-workflow.js \
#     --target=node \
#     --format=esm \
#     --banner:js='#!/usr/bin/env node'

# 验证
node dist/peri-workflow.js < /dev/null && echo "OK"
```

输出是一个完整的自包含 Node.js 脚本（engine 一并打包进该单文件），无需 `node_modules`。

## 发布（Publishing）

> npm 发布仅服务非 Peri 宿主；Peri 的 sidecar 由 release workflow 从同一构建产物打包，不依赖 npm registry。

### 前置条件

- npm 账号已登录且拥有 `@peri-code` scope 的发布权限：`npm login`
- bun `1.4.5`（release 工作流固定的版本，见 `.github/workflows/workflow-sidecar.yml`；
  版本漂移会改变 bundle 字节，使已提交的 `WORKFLOW_ENTRY_SHA256` 在发布时失效）

### 发布流程（checklist）

```bash
# 1. bump 版本：直接改 package.json 的 version / periBuildId / periProtocolVersion
#    （`npm version` 会顺手打 git tag，需要 tag 时才用；仓库流程里版本由 release workflow 管理）
# 2. 本地自检（prepublishOnly 在 publish 时会自动重跑 build + coverage）
npm run typecheck && npm run test:coverage && node dist/peri-workflow.js < /dev/null && echo OK
# 3. 发布
npm publish --access public
```

**4. 同步 Peri 宿主（关键联动）**：`dist/peri-workflow.js` 是发行内容与摘要校验的事实源，
构建产物确定后必须让 Rust 侧与它一致（无论是否发布到 npm；`peri-workflow/src/runner/artifact.rs`）：

- `WORKFLOW_NPM_VERSION` / `WORKFLOW_BUILD_ID` / `WORKFLOW_PROTOCOL_VERSION` 决定期望的包身份、
  缓存路径 `~/.peri/workflow/<version>/<内容身份>/` 与启动握手校验值；
- `WORKFLOW_ENTRY_SHA256` 必须改为新 `dist` 的完整 sha256（`repository_bundle_matches_pinned_digest`
  测试会比对构建产物与 pin，不一致即失败——先在 `npm-packages/@peri-workflow` 运行 `bun run build`）；
- 内容身份目录名（sha256 前 12 位）由发行归档的打包步骤与发布门自动推导，无需手工同步；
- 发布门 `scripts/verify-workflow-sidecar.sh` 会核对归档内元数据、JS 完整 sha256、目录身份与
  上述 Rust 常量四者一致。

**5. 验证**：重编 peri 后，用**隔离的空缓存**运行 `peri workflow --help`（例如把 `HOME`/`USERPROFILE`
指向临时目录，且不设置 `PERI_WORKFLOW_ARTIFACT_DIR`），确认首次调用从随包 sidecar 校验并发布到
`~/.peri/workflow/<ver>/<内容身份>/`（离线，无需 npm/网络）；没有任何来源通过校验时 fail closed，
不存在网络获取路径。若复用已有缓存，解析会先命中缓存，不能证明 sidecar 可用。

> 若协议有变更，同步更新 [Workflow 宿主集成协议](https://github.com/KonghaYao/peri/blob/main/docs/design/33-workflow-integration.md) 的「协议版本」表。

### 发布内容

`package.json` 的 `files` 白名单：

| 文件 | 用途 |
|------|------|
| `dist/` | 可执行主文件（`bin` 指向；含 JSON-RPC 引擎 + read/list 子命令） |
| `src/` | 源码（`types` 指向 `src/index.ts`，供 TS 宿主获得类型声明） |
| `README.md` / `dist/DESIGN.md` | 使用手册与打包时生成的宿主集成契约。 |

### 谁在用、要不要构建

| 使用方 | 接入方式 | 需要构建？ |
|--------|----------|-----------|
| Peri 宿主（Rust） | 从随包 sidecar 或已校验缓存解析入口（身份 + sha256 校验），`node` 直跑 `dist/peri-workflow.js`；缺产物时 fail closed | 不需要（重编时同步 `WORKFLOW_NPM_VERSION` 与 `WORKFLOW_ENTRY_SHA256`） |
| 临时手动 / 调试 | `npx -y @peri-code/workflow@<version>` 或 `bunx @peri-code/workflow@<version>`（显式版本；不带版本会在全局已有同名 bin 时静默复用旧版） | 不需要 |
| 其他宿主集成 | 按上方「宿主实现检查清单」spawn 子进程 + JSON-RPC 协议 | 不需要 |
| 参与开发 / 发布 | 仓库内 `bun build src/index.ts`（npm run build） | 需要（bun） |

**结论：消费端永远不需要构建**——`dist/peri-workflow.js` 是自包含单文件（`@claude-code-best/workflow-engine`
已打包进该 JS bundle，零运行时依赖），Node.js ≥ 18 直接跑。

## 技术栈

- **TypeScript**（`src/` 多模块：types / rpc / adapter / server / jsonrpc / reader / cli / index 等）→ `bun build` → 单文件 JS
- **测试**：`bun test`（`test/` 目录，模块单测 + e2e 黑盒模拟；行覆盖率 ≥ 80% 门禁）
- **类型检查**：`tsc --noEmit`（严格模式）
- **运行时**：Node.js ≥ 18
- **内部引擎**：`@claude-code-best/workflow-engine`（构建时打包进 JS 单文件 bundle；Rust 侧不嵌入 JS 产物）
- **无生产依赖**：打包后为单文件，零运行时依赖

## 架构

详见 [Workflow 宿主集成协议](https://github.com/KonghaYao/peri/blob/main/docs/design/33-workflow-integration.md)。核心原则：

- **宿主拥有 agent 执行权**（模型选择、API 密钥、工具、安全）
- **此包拥有 workflow 编排权**（DAG 调度、并行、重试、journal 回放）
- **边界在 `agent/task` 发布 + `agent/result` 回投**：宿主决定"怎么执行 agent"，此包决定"agent 之间怎么编排"

## 许可

Apache-2.0
