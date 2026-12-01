# P1：`environments.files` 固定 501，原始附件无法进入沙箱

**状态**：已修复。PR #655（已 rebase 到 main；两轮独立验证：首轮 F1–F6；第二轮
F5 残留 + F6 措辞，最终复验 PASS；list 在扫描期间父目录被替换为 symlink 时可返回
workspace 外条目，属未修复的已知读取越界风险）；完整验证记录见
[swarm-issue-651-2026-12-01.md](../../docs/verification/swarm-issue-651-2026-12-01.md)。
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
  - 物理写入在宿主独立子进程内完成：逐段 `O_NOFOLLOW` 打开并 `chdir`，以 `(dev,ino)`
    复核进入目录；提交前后逐级复核身份；目录被移出 workspace 时在复核窗口内回滚并返回冲突。
  - 保留目录（`.codex`、`.managed-agents*`、`/workspace/outputs`）按 ASCII 大小写
    不敏感比较，与桥一致。
  - 同步 README、设计文档与验收记录。
- 明确不做：`/v1/files` 与 `file_id` 存储、文件下载/删除/批量 create、保留目录的 Unicode/文件系统级折叠（ASCII 折叠之外的别名，作为已知限制记录）、环境文件持久化表或 schema 迁移、`EnvironmentInfo.files` 初始文件引用。
- 回归测试：
  - TS：`npm-packages/peri-sandbox/tests/swarm/files.test.ts`（路径矩阵、覆盖、非法 base64、超限、分页、符号链接）。
  - Rust：`peri-swarm/tests/it/openai_environments_test.rs` 替换 501 用例；`http/request_test.rs` 路径/base64/窗口解析。
  - 端到端：写入后沙箱内 `Read` 同路径可读（验收记录）。

## 验收标准

1. `POST .../files` inline 成功返回 `{environment_id,object:"agent.environment.file",path,size_bytes}`，物理文件落在 `sandbox.workspacePath` 下。
2. `type:"file_id"` → 422 `unsupported_contract`，`details.field=="type"`。
3. 路径矩阵（`..`、`//`、`\`、NUL、`.codex`、`.managed-agents*`、`/workspace/outputs`、符号链接父级、目标为目录）全部被拒绝，且不会在 workspace 之外留下文件；保留目录的大小写变体（`.Codex`、`.MANAGED-AGENTS`、`.Managed-Agents-1`、`Outputs`）同样拒绝，并发目录替换（已打开目录被换成符号链接、提交后目录被移出 workspace）在复核窗口内发现时返回 409 并回滚；最后一次复核之后目录才被移出时请求仍为 200，文件随目录离开 workspace。
4. `GET .../files` 返回 `{data,has_more,next}`，`limit 1..=100`、`order` 默认 desc、`path` 过滤、`page` 翻页不重不漏。
5. 未知环境 → 404 `unknown_environment`；桥 404 → 404；桥不可达 → 503；不再出现 501。
6. 解码后 >4 MiB → 413 `request_too_large`。

## 验证记录

- 2026-12-01，原始基线 `origin/feat/sandbox-confinement-lifecycle` =
  `b5d152f6e`；PR #655 已由用户 rebase 到 `origin/main` = `07984045f`，目标分支
  为 `main`。实现与两轮修复（F1–F6 + 第二轮 F5/F6）见 PR #655 的提交。完整记录见
  [swarm-issue-651-2026-12-01.md](../../docs/verification/swarm-issue-651-2026-12-01.md)。
- 独立验证发现并已修复：F1 写入 TOCTOU（改独立子进程 + `O_NOFOLLOW`/`(dev,ino)`
  复核）、F2 保留目录大小写绕过（ASCII 折叠）、F3 临时名超长（固定短随机名）、
  F4 list 413 语义（`scan_budget_exceeded`）、F5 list 并发删除 500/503 与替换为
  普通文件时逐条 `lstat` 的 `ENOTDIR`（best-effort 快照）、F6 文档同步（第二轮更正
  三处过度声明）。逐项证据与残留限制见验证记录 §4。
- 第二轮最终复验（head `18cce0ff5`）F5/F6 PASS：修复前 dist 负向对照复现
  `ENOTDIR` 500（自建 harness 32/300、原始 harness 38/600）；修复后
  replace-with-file 3000 次、rename-away 600 次、delete 240 次、filter 120 次，
  合计 3960 次 list 请求 0 个 500；replace-with-file 与 rename-away 攻击前后静态
  list 均为 200 / 100 条 / hasMore=true，`.peri-*.tmp` 残留 0；新测试换回旧
  `files.ts` 后以 `ENOTDIR` 失败，有区分力；`bun run test:swarm` 为
  65 tests / 64 passed / 1 skipped / 0 failed。EACCES 仍 500（有意），`ESTALE` 未
  实测；Rust 本轮无改动（NOT_RUN）。
- TS（`npm-packages/peri-sandbox`）：`bun run typecheck` 通过；`bun run test:swarm`
  首轮 63 passed / 1 skipped；第二轮补修后 64 passed / 1 skipped / 0 failed
  （65 tests）；首轮的 5 个改动文件单独 `bunx biome check` 通过；
  全树 `bunx biome check src tests` 仍有 62 errors / 29 warnings，均为基线既有文件。
- Rust：`./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib`
  587 passed / 22 ignored；`--test it` 220 passed / 8 ignored；其中
  `openai_environments` 27、`openai_hosted` 15、`http_contract` 38、
  `mcp_injection` 6 全通过；`clippy -p peri-swarm --all-targets -- -D warnings`
  通过；`cargo fmt --all -- --check` 通过；
  `python3 scripts/check-feature-catalog.py` PASS。直接 `cargo test` 会因 rmcp
  未打补丁而编译失败，使用仓库标准脚本（不是产品失败）。
- 行为差异：`POST .../files` inline 成功返回 **`200`**（原验收标准未指定状态码；实现与
  测试锁定 `200`）。list 的桥侧 50,000 条目扫描预算超出时映射为
  `413 request_too_large`，`details={"field":"page","reason":"scan_budget_exceeded"}`
  （不是文件 4 MiB 的 `maxBytes`），不返回部分页。
- 未验证：真实 sandbox 内 `Read` 读取、真实官方 SDK 调用 files、真实 bridge 冷/热
  切换、文件下载/删除、`file_id`、多副本；Rust 集成使用 BunStub，不是真实 sandbox
  E2E；MCP direct 首轮就绪依赖 server 已连接；环境状态依赖桥 `runId` 语义。PR
  目标分支为 `main`；远端 CI/CodeRabbit 结果以 PR #655 的 checks 为准。
- 残留风险：路径与目标类型检查是检查时判定；并发写同一目标按 `rename` 顺序生效
  （最后写入者胜），不产生半写文件；目录被移出 workspace 时，桥只能在复核窗口内
  发现并回滚，最后一次复核之后目录才被移出时请求仍为 `200`，文件随目录离开
  workspace；写入成功后沙箱仍可移动文件；子进程超时被 kill 时父进程无法回滚已提交
  的写入（窗口极小）。
- 已知限制（第二轮，未修复，读取越界）：最终组件是 symlink 时 list 按扫描时的
  `lstat` 跳过；但扫描期间父目录被替换为指向 workspace 外的 symlink 时，
  `readdir`/`lstat` 会沿路径跟随，list 可返回 workspace 外的文件名与大小。确定性
  探针复现 `/workspace/target/secret-host.txt`（6 字节）；并发探测指向外部目录
  182/200 返回 `200`、18/200 返回 500（`EINVAL`），自指环 25/200 返回 500
  （`ELOOP`）。读路径没有目录句柄级的无跟随隔离，属待决策的已知读取越界风险，本轮
  未修复；保留目录的 Unicode 折叠别名（APFS 上 `ſ` → `s`）仍可写入物理保留目录，
  只文档化、不拦截。
