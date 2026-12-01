# P1：`environments.files` 固定 501，原始附件无法进入沙箱

**状态**：修复已实现（工作树改动未提交），待独立验收。
**优先级**：P1。
**类型**：能力缺口 / 契约未映射。
**创建日期**：2026-12-01。
**来源**：GitHub issue #651（piwork 在 peri-swarm Agents API 上的施工档案，§3 P1）。
**确认方式**：explorer 只读确认 + plan 在 `origin/feat/sandbox-confinement-lifecycle`（确认基线 `4aef910f7`；实现/验证基线 `b5d152f6e`）复核。

## 确认证据

- 路由仍只注册 `GET`/`POST` 并指向 `unsupported_environment_files`：`peri-swarm/src/http/mod.rs`（`/v1/agents/environments/{environment_id}/files`）。
- handler 返回 `SwarmError::unsupported_environment_files()`：`peri-swarm/src/http/handlers.rs`。
- 错误构造为 `501 NotImplemented` + `unsupported_contract`，`details.resource="environments.files"`：`peri-swarm/src/domain/error.rs`。
- 契约测试同时断言 GET/POST 501：`peri-swarm/tests/it/openai_environments_test.rs::environment_files_are_501`。
- 官方 `openai@7.60.0` 契约（本机 `.claude/dogfood/node_modules/openai`）：
  - `POST /v1/agents/environments/{environmentID}/files`，body 为 `{"type":"inline","path":"/workspace/...","data":"<标准 base64>"}` 或 `{"type":"file_id","file_id":"...","path":"/workspace/..."}`；同路径替换普通文件。
  - `GET` 同路径，query `limit`(1..=100)、`order`(asc/desc，按路径分量大小写敏感排序)、`path`(目录过滤)、`page`(不透明游标)；响应 `{data,has_more,next}`。
  - 条目字段：`environment_id`、`object:"agent.environment.file"`、`path`、`size_bytes`。
  - 路径规则：必须以 `/workspace/` 开头，拒绝 `\`、NUL、空段、`.`、`..`、`.codex`、`.managed-agents*`、`/workspace/outputs`。
- 桥当前只有 sandbox reserve/observe/delete 与 `/mcp` 代理，没有任何文件 REST：`npm-packages/peri-sandbox/src/swarm/server.ts`；网关 `BunSandboxClient` 也只有 reserve/observe/delete/close：`peri-swarm/src/sandbox/client.rs`。

## 根因链

客户端按官方契约上传附件 → 网关没有映射 `environments.files`，直接返回 501 → 原始 PDF/Office/图片无法写入沙箱 workspace → 模型只能看到宿主抽取的文本，工作区里也没有原文件。这是显式声明的能力缺口，不是回归。

## 影响面

- 用户影响：项目附件无法进入沙箱；文档型产品最核心的文件链路不可用。
- 受影响模块：`peri-swarm` HTTP/domain/service/sandbox client；`npm-packages/peri-sandbox` 桥路由。
- 是否可规避：只能由宿主抽取文本后注入 prompt，无法让沙箱工具直接读取原文件。

## 修复方案

- 范围：
  - 桥新增 `GET/POST /v1/sandboxes/{logicalEnvId}/files`，只写入/列举 `sandbox.workspacePath` 下的普通文件；冷沙箱不启动 SRT。
  - 网关实现官方 `POST`（仅 inline base64）与 `GET` list（limit/order/path/page），复用现有绑定与鉴权；`file_id` 变体明确返回 422 `unsupported_contract`。
  - 路径校验、原子写、符号链接拒绝、大小上限（网关解码后 4 MiB、桥 8 MiB）、分页游标、错误码映射。
  - 同步 README、设计文档与验收记录。
- 明确不做：`/v1/files` 与 `file_id` 存储、文件下载/删除/批量 create、环境文件持久化表或 schema 迁移、`EnvironmentInfo.files` 初始文件引用。
- 回归测试：
  - TS：`npm-packages/peri-sandbox/tests/swarm/files.test.ts`（路径矩阵、覆盖、非法 base64、超限、分页、符号链接）。
  - Rust：`peri-swarm/tests/it/openai_environments_test.rs` 替换 501 用例；`http/request_test.rs` 路径/base64/窗口解析。
  - 端到端：写入后沙箱内 `Read` 同路径可读（验收记录）。

## 验收标准

1. `POST .../files` inline 成功返回 `{environment_id,object:"agent.environment.file",path,size_bytes}`，物理文件落在 `sandbox.workspacePath` 下。
2. `type:"file_id"` → 422 `unsupported_contract`，`details.field=="type"`。
3. 路径矩阵（`..`、`//`、`\`、NUL、`.codex`、`.managed-agents*`、`/workspace/outputs`、符号链接父级、目标为目录）全部被拒绝，且不会在 workspace 之外留下文件。
4. `GET .../files` 返回 `{data,has_more,next}`，`limit 1..=100`、`order` 默认 desc、`path` 过滤、`page` 翻页不重不漏。
5. 未知环境 → 404 `unknown_environment`；桥 404 → 404；桥不可达 → 503；不再出现 501。
6. 解码后 >4 MiB → 413 `request_too_large`。

## 验证记录

- 2026-12-01，实现/验证基线 `origin/feat/sandbox-confinement-lifecycle` =
  `b5d152f6e`；完整记录见
  [swarm-issue-651-2026-12-01.md](../../docs/verification/swarm-issue-651-2026-12-01.md)。
- TS（`npm-packages/peri-sandbox`）：`bun run typecheck` 通过；`bun run test:swarm`
  55 passed / 1 skipped / 0 failed；本次 4 个改动文件 `bunx biome format` 通过；
  `bun run format:check` 在基线仍有 18 个未格式化文件，与本次改动无关。
- Rust：`./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib`
  586 passed / 22 ignored；`--test it` 220 passed / 8 ignored；其中
  `openai_environments` 27、`openai_hosted` 15、`http_contract` 38、
  `mcp_injection` 6 全通过；`clippy -p peri-swarm --all-targets -- -D warnings`
  通过；`cargo fmt --all -- --check` 通过。
- 行为差异：`POST .../files` inline 成功返回 **`200`**（原验收标准未指定状态码；实现与
  测试锁定 `200`）。list 的桥侧 50,000 条目扫描预算超出时映射为
  `413 request_too_large`，不返回部分页。
- 未验证：真实 sandbox 内 `Read` 读取、真实官方 SDK 调用 files、真实 bridge 冷/热
  切换、文件下载/删除、`file_id`、多副本；Rust 集成使用 BunStub，不是真实 sandbox
  E2E；MCP direct 首轮就绪依赖 server 已连接；环境状态依赖桥 `runId` 语义。
