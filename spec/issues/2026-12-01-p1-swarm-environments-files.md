# P1：`environments.files` 固定 501，原始附件无法进入沙箱

**状态**：核心修复已合并（PR #655 合并于 `18cce0ff5`，含首轮 F1–F6 与第二轮
F5/F6 修复）。第三轮 CodeRabbit 修复（list 读子进程隔离、写路径并发/删除/回滚
边界与网关映射收尾）在同一分支的 `225c955fd`/`c0ac931cd`/`46cd595d7`，独立复验
PASS，但尚未并入 `main`；合并前以包含这些提交的 PR checks 为准。完整验证记录见
[swarm-issue-651-2026-12-01.md](../../docs/verification/swarm-issue-651-2026-12-01.md)。
PR #656 复核修复见验证记录 §7.7。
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
  - list 读路径同样在独立子进程内锚定：逐段 open/`fstat`/相对 `lstat`/`chdir`/身份
    比对，枚举后回父目录复核再 `lstat(child)`；`chdir` 成功但身份不符 → 409 中止，
    枚举后名字被替换 → 丢弃子树，不返回 workspace 外条目。目录在最后一次复核之后
    被移出时仍返回已读条目，属同类残留窗口。
  - 写路径并发边界：准入 64 请求/64 MiB 声明字节；同目标 `(sandboxId, 逻辑路径)`
    进程内 FIFO，上限 8；15s 超时后 typed `503 write_outcome_unknown`；桥
    `DELETE ?deleteData=true` 与 `closeAll` 在删除前等待在途写；回滚按
    `(dev,ino)` 所有权，只删除本次临时文件。
  - 桥在 HTTP 层看到 `content-length` > 12 MiB → `413 file_too_large`（不读
    body）；`Bun.serve` 全桥 `maxRequestBodySize` 同为 12 MiB。
  - 网关映射：桥 409 对外是 `400 invalid_request`（#14）；桥
    `503 write_queue_full`/`write_outcome_unknown` → `503 sandbox_bridge_unavailable`，
    保留 `details.upstreamStatus`/`details.upstreamCode`。
  - 保留目录（`.codex`、`.managed-agents*`、`/workspace/outputs`）按 ASCII 大小写
    不敏感比较，与桥一致。
  - 同步 README、设计文档与验收记录。
- 明确不做：`/v1/files` 与 `file_id` 存储、文件下载/删除/批量 create、保留目录的 Unicode/文件系统级折叠（ASCII 折叠之外的别名，作为已知限制记录）、环境文件持久化表或 schema 迁移、`EnvironmentInfo.files` 初始文件引用、list 增量扫描/缓存/索引（#9，另见 [P2 issue](2026-12-01-p2-swarm-list-scan-performance.md)）。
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
7. list 不返回 workspace 外条目：静态 symlink 父级不跟随；扫描窗口内替换被跳过或丢弃；`chdir` 成功但身份不符时 409 中止；目录在最后一次复核之后被移出时，已读条目仍返回（同一 inode，不跟随攻击者指定的 symlink）。
8. 写路径准入与队列：超过 64 个在途写请求或 64 MiB 声明字节 → `503 write_queue_full`；同目标第 9 个在途写 → `503 write_queue_full`；不同目标不共享目标 FIFO，但所有写请求共享全局准入（64 请求 / 64 MiB 声明字节）与 4 个 confined 写子进程槽位，4 个槽位占满时第 5 个不同目标的写入也会等待；15s 超时 → `503 write_outcome_unknown`。
9. 桥 `DELETE ?deleteData=true` 与 `closeAll` 屏障：在途写完成前不删除数据；delete 先赢时写复查得 404，写先赢时 delete 等写完成后删除且不重建目录。
10. 回滚所有权：提交后复核失败时，先用 `(dev,ino)` 判断目标是否仍是本次临时文件，不是则原样保留；是则把该目录项原子移动到同目录的 `.peri-<24 hex>.tmp` 私有名，复核移动后的 inode 仍属于本次写入才删除；所有权检查之后才落地的替换被移动到私有名复核，确认不是本次写入后用硬链接放回原名：`link` 在目标已存在时失败，成功后保留私有名（与目标是同一 inode 的第二个硬链接，不按路径删除）；目标已被重建或文件系统不支持硬链接时保留在私有名下，绝不覆盖或删除他人文件。
11. 桥在 HTTP 层看到 `content-length` > 12 MiB → 413 且不读取 body；网关对桥 409 返回 `400 invalid_request`，对桥 `write_queue_full`/`write_outcome_unknown` 返回 `503 sandbox_bridge_unavailable` 并保留 `details.upstreamStatus`/`upstreamCode`。

## 验证记录

- 2026-12-01，原始基线 `origin/feat/sandbox-confinement-lifecycle` =
  `b5d152f6e`；PR #655 已由用户 rebase 到 `origin/main` = `07984045f`，目标分支
  为 `main`。实现与首/二轮修复（F1–F6 + 第二轮 F5/F6）见 PR #655 的提交；第三轮
  CodeRabbit 修复在 `225c955fd`/`c0ac931cd`/`46cd595d7`，尚未并入 `main`。完整记录见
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
- 第三轮（CodeRabbit，head `46cd595d7`）：list 改为锚定读子进程
  （`confined-read.ts`），确定性探针证明 `beforeRead` 外部 symlink 替换只返回
  `keep.txt`、`afterOpen` 替换跳过、`afterList` 同父目录替换丢弃子树且 200、
  静态 symlink 父级不返回外部条目、`path=/workspace/escape` → 400、`workspace`
  变 symlink → 409；写路径新增回滚所有权、准入 64 请求/64 MiB、同目标 8 FIFO、
  DELETE 屏障、15s typed 503 与 12 MiB body 预检。检查：TS `bun run test:swarm`
  83 tests / 82 passed / 1 skipped / 0 failed，Task 2 coder 连跑 10 次一致；
  `bun run typecheck` 通过；改动文件 `biome check` 通过，全树仍 62 errors /
  29 warnings（未改文件）；Rust `-p peri-config` 235 passed / 1 ignored、
  `-p peri-swarm --lib` 587 passed / 22 ignored、`--test it` 220 passed /
  8 ignored、`mcp_injection` 6 passed ×20 连跑；clippy `-D warnings`、
  `cargo fmt --all -- --check`、`check-feature-catalog.py` PASS。负向对照：回滚
  改回按名 `unlink` → 所有权用例失败；移除 `closeEntry` 的 `writesSettled` →
  两个屏障用例失败。

  独立复验（同一 head，2026-12-01 19:08–19:21，macOS 26.6.2 / APFS 大小写不敏感）
  **VERDICT PASS、无阻断项**：list 读路径确定性套件 6/6，950 次并发 churn
  （400/300/250）全部 200、400/409/500 计数为 0、128 次请求落在 symlink 活跃窗口，
  无外部文件名或 31337 字节泄漏；旧 `18cce0ff5` 负向对照仍泄漏
  `/workspace/target/secret-host.txt`（6 字节）。写路径：所有权回滚 + inode 对照、
  8 并发 HTTP 写全 200 且第 9 个 `503 write_queue_full`、64 lease 后第 65 个 503、
  超 64 MiB 预算 503、13 MiB 声明 413 且 `bodyUsed=false`、DELETE 屏障（写暂停
  150ms 期间未完成，释放后 200 且不重建）、`timeoutMs=1` → `503 write_outcome_unknown`
  （端到端 2.01ms，20 次最大 2.66ms，无残留子进程）；两个 `dist/` 负向对照均按
  预期失败。计数一致：peri-config 235/1、peri-swarm `--lib` 587/22、`--test it`
  220/8（8 次默认并行中 2 次撞未改动 `session_vaults` 的已知并行抖动，串行与
  单跑通过）、`mcp_injection` 20/20 次 6 passed、TS `test:swarm` 10/10 次
  83/82/1/0、typecheck 0、包内顶层 102/102、clippy/fmt 通过。未测项与残留见验证
  记录 §7.5/§7.6。
- 第四轮（PR #656 复核，head `9c46dc41f`，第三轮提交 cherry-pick 到 `main`
  `bc2d33cf7` 之上）：处理 CodeRabbit 10 条（1 Major 回滚 `unlink` 检查-删除竞态 +
  9 Minor quick wins）。回滚改为 `(dev,ino)` 确认后原子移动到同目录
  `.peri-<24 hex>.tmp` 私有名、复核移动后的 inode 才删除；竞态替换用 no-replace
  硬链接放回（`link` 在目标已存在时失败），失败/崩溃保留私有名，成功放回也保留私有名
  （同一 inode 的第二个硬链接），绝不覆盖他人文件。
  cursor 上界 32,778 字符；写队列第 9 请求 5s 上界与 `finally` 顺序、manager lease
  `finally` 顺序、Rust `wait_for_mcp_ready` 的
  `timeout_at`/`mcp/list timed out`。新增用例：所有权检查后替换的目标原样保留（旧按名
  `unlink` 会删除）、放回前由写者 C 新建的目标不被覆盖（旧 `rename` 会覆盖），以及
  cursor 最长键/+1 用例；`test:swarm` 在 `b96fc80cf` 上 5 次 85/84/1/0，no-replace
  修复后的新 head 5 次（coder 3 + 协调者 2）86/85/1/0；typecheck 0，4 个改动 TS 文件
  biome 通过，`mcp_injection_test` 6 passed / 0 failed / 222 filtered out，fmt 0，
  clippy 无警告。负向对照两次：`rename(target, quarantine)` → `unlink(target)` 后新
  用例失败（`keep.txt` ENOENT），还原后 85/84/1/0；`linkSync(quarantine, target)`
  → `renameSync` 后单跑失败（`keep.txt` 为 `third` 而非 `fourth`），还原
  （sha256 `49f5e18ad9817c0b573b21b57962a626986920d57125c8491cd236c82b48659a`）
  后 86/85/1/0。未测项与残留见验证记录 §7.7；Windows 首次 Build 的
  `caller_mcp_servers_are_initialized_by_the_session_host` 120s 超时以重跑后的
  PR checks 为准。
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
  目标分支为 `main`；远端 CI/CodeRabbit 结果以包含对应提交的 PR checks 为准。
- 残留风险：路径与目标类型检查是检查时判定；写路径同目标 FIFO 只覆盖本桥进程，
  最终 last-rename-wins，外部写者/多副本不协调；回滚不恢复原内容，所有权检查之后
  落地的替换可能被移动到 `.peri-<24 hex>.tmp` 私有名——放回用硬链接，目标已存在或
  文件系统不支持硬链接时条目留在私有名下，绝不覆盖或删除他人文件；进程在移动与放回
  之间崩溃时条目留在私有名下，成功放回则保留隐藏私有名（同一 inode 的第二个硬链接；
  按路径 `unlink` 无法只删掉仍指向该 inode 的名字）；目录（写入或读取）在最后一次
  复核之后才被移出 workspace 时，请求仍可能返回 200 与已写/已读数据（读路径返回
  同一 inode 的内容，不跟随攻击者指定的 symlink）；
  写入成功后沙箱仍可移动文件；写子进程超时被 kill 时父进程无法回滚已提交写入；
  读路径 `ESTALE` 未实测、`chdir` 后身份不符窗口无确定性钩子、Windows 不支持；
  EACCES 仍返回 500（代码声明的有意行为）；`Bun.serve` 的 12 MiB 上限没有被 Node 测试
  真实经过；跨进程/重启不协调（FIFO、准入、lease 均为进程内状态）。保留目录的
  Unicode 折叠别名（APFS 上 `ſ` → `s`）仍可写入物理保留目录，只文档化、不拦截。
