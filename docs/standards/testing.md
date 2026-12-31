# Perihelion 测试规范

> 状态：现行标准
>
> 本文是测试范围、证据与命令的单一事实源；具体架构测试入口仍以相邻代码和
> `docs/standards/architecture-contracts.md` 的 Verify 项为准。

> 根 workspace 范围以根 `Cargo.toml` 与 `cargo metadata --no-deps` 为准；submodule 与独立项目必须进入各自目录执行其本地命令。

---

## 一、测试代码存放位置

| 测试类型 | 存放位置 | 适用条件 |
|----------|----------|----------|
| **单元测试** | 同目录 `_test.rs` 文件（如 `config_test.rs`） | 测试代码 ≥ 30 行 |
| **单元测试** | 同文件末尾 `#[cfg(test)] mod tests { ... }` | 测试代码 < 30 行 |
| **集成测试** | crate 根目录 `tests/` 目录（如 `tests/integration_test.rs`） | 跨模块端到端验证，只能访问 crate 的 `pub` API |
| **集成测试（合并）** | `tests/it/main.rs` 根 + `tests/it/<stem>.rs` 模块 | 未被 CI 逐 binary 门禁的端到端文件，合用一个 target 以减少链接成本；`scripts/ci-test-inventory.sh` 的 `required_suites` / `per_binary_suites` 命中者保持独立 target 与文件名 |
| **测试辅助代码** | 各测试文件内部局部定义 | 不设共享 test_helpers 模块 |

无 `#[test]` 的 bin target 在 `[[bin]]` 设 `test = false`，不为空测试 harness 支付链接成本；有测试则保持默认。

### 文件命名

```
src/foo/mod.rs              # 模块主体
src/foo/mod_test.rs         # 单元测试（≥30行）
src/foo/bar.rs              # 子模块（末尾可含 #[cfg(test)] mod tests）
```

### 测试模块挂载与命名

生产模块内的 `_test.rs` 不会被 cargo 自动发现：必须在实现文件里挂载，否则 `cargo test` 以 0 tests 退出（假绿）。

```rust
#[cfg(test)]
#[path = "foo_test.rs"]
mod tests;        // 或 mod foo_tests;（见下）
```

模块名参与 `cargo test -- <过滤词>` 匹配，因此当某个测试文件是 canonical 命令的命中目标时，模块名必须让该过滤词成立：过滤 `mcp::mcp_v4_seam` 的文件要挂成 `mod mcp_v4_seam_tests;`，沿用 `mod tests;` 会让过滤词命中不到（`cargo test` 仍以 0 tests 退出 0）。

合并的集成测试在 `tests/it/main.rs` 用文件 stem 声明模块，用例全名变为 `<stem>::<test>`：canonical 命令、`--exact` 子进程自调用与 nextest 过滤器（`-E 'test(...)'`、`default-filter`、测试组）都必须用完整新名。子进程 `current_exe()` 重新执行自身时改传完整名，否则 `--exact` 命中零用例而假绿。

过滤词同时必须是**精确**模块路径：过宽前缀会连带命中同目录的其他测试模块（例：`mcp::builtin` 会一并命中 `mcp::builtin_apply_tests`、`mcp::builtin_runtime_tests` 与 `mcp::builtin::tests`），使命令覆盖范围与意图不符；需要单个模块时写完整路径（如 `mcp::builtin::tests`）。

---

## 二、测试优先级分层

### P0：必须测（落入此层漏测 = bug 风险）

| 类别 | 典型示例 | 为何必须测 |
|------|----------|-----------|
| **数据结构序列化** | serde roundtrip、`#[serde(rename)]` 别名、不完全 JSON 反序列化 | 字段错位/丢失直接导致数据损坏 |
| **事件/消息映射** | `ExecutorEvent → SessionUpdate`（`mapper.rs`） | forward_to_tui、source_agent_id 透传错乱→UI 状态残留 |
| **纯逻辑函数** | `classify_summary_step()`、`infer_tool_kind()` | 无 I/O、输入确定→输出唯一，天然可测 |
| **工具系统** | Edit/Write/Read/Bash 文件系统工具 | 每个工具至少 3 条错误路径（not found / ambiguous / permission） |
| **中间件链** | `MiddlewareChain` 顺序、cancel 传播、before/after 钩子 | 中间件顺序错乱 = 安全/功能问题 |
| **CLI/配置解析** | `clap::Parser`、env override 逻辑 | 用户直接暴露的接口 |

### P1：应该测

| 类别 | 典型示例 | 说明 |
|------|----------|------|
| **复杂状态机** | `EditorState` 多行光标、`ThreadStore` SQLite CRUD | 状态转换多→穷举关键路径 |
| **协议编解码** | JSON-RPC codec 帧分割、ACP transport 分片重组 | 边界场景容易出 bug |
| **异步通道** | `EventBus` 三层通道（render/state/observe）、满时丢弃行为 | 需 `#[tokio::test]` |
| **安全敏感** | Crypto encrypt/decrypt、SSRF guard、auth token | 错误密钥、截断数据、边界值 |
| **Prompt 构建** | `build_system_prompt()` sections 拼接、frozen 区域 | 用户暴露的提示词拼错→体验差 |

### P2：可选测

| 类别 | 典型示例 | 说明 |
|------|----------|------|
| 简单 DTO 构造 | `PlanEntry::default()` 所有字段默认值 | 低价值，但 serde 相关仍归 P1 |
| Display/Debug 实现 | `impl Display for Foo` | 仅当被外部消费时测 |
| 常量/枚举完整列表 | `BUILTIN_MCP_INSTANCES` 的逐工具 `direct` 声明 | 新增/删除项时需同步更新测试 |

### 不测

- **TUI 渲染输出**：ratatui-kit 组件的 render body——眼测即可，无视觉回归框架
- **外部 API 调用**：用 mock 替换 trait 接口，不测实际网络
- **纯样板代码**：`fn get_x(&self) -> &X { &self.x }`
- **独立/side project**：不纳入根 workspace 的测试门禁；若目录内存在 manifest 或测试，则按该项目本地命令验证，不能一概标记为“零测试”

---

## 三、测试颗粒度

### 3.1 一条断言法则

每个 `#[test]` / `#[tokio::test]` 验证**一个场景**。不强求一条 assert，但多条 assert 必须验证同一场景的不同侧面。

```rust
// 好：同一场景（Edit 单次替换），三条 assert 验证不同侧面
#[test]
fn test_edit_file_single_replace() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f.txt"), "hello foo world").unwrap();
    let tool = EditFileTool::new(dir.path().to_str().unwrap());
    let result = tool.invoke(json!({"file_path": "f.txt", ...})).await.unwrap();
    assert!(result.contains("Replaced text"), "unexpected: {result}");
    let content = std::fs::read_to_string(dir.path().join("f.txt")).unwrap();
    assert_eq!(content, "hello bar world");
}
```

```rust
// 好：每个测试一个独立场景
#[test] fn test_edit_file_old_string_not_found() { /* ... */ }
#[test] fn test_edit_file_replace_all()          { /* ... */ }
#[test] fn test_edit_file_ambiguous()            { /* ... */ }
```

```rust
// 反模式：拆分过细，每个 assert 一个测试
#[test] fn test_default_value_x() { assert_eq!(X::default().a, 0); }
#[test] fn test_default_value_y() { assert_eq!(X::default().b, 0); }
```

### 3.2 集成测试颗粒度

验证**一个端到端路径**。如 `Transport → Broker → Approval` 完整流程，或 `Session → Executor → Event → ViewModel` 链路。

### 3.3 回归测试

`peri-acp-types/src/event_v2/bus_test.rs` 中的回归测试：

```rust
/// [回归测试] StepCommitted 必须在 render_tx 通道中，与同迭代 Render 事件 FIFO。
///
/// 历史背景：StepCommitted 原在 StateEvent（state_tx 独立通道），biased select!
/// 只保证单次迭代内优先级，不保证跨迭代——iter2 的 TextChunk 会先于 iter1 的
/// StepCommitted 被消费，TUI 把 iter2 文本追加到 iter1 partial 上，渲染出
/// "新文本在旧工具之前"的错乱（P2-C 修复后回归）。
#[tokio::test]
async fn test_event_bus_step_committed_in_render_channel_preserves_cross_iter_order() {
    // ...
}
```

说明：上例为现行实现名（`StepCommitted`），见 [ARC-EVENT-001](architecture-contracts.md#arc-event-001) 与 [ARC-TURN-001](architecture-contracts.md#arc-turn-001)。每 Act 提交不是 Turn 或 Attempt 的终态。

---

## 四、有效测试标准

一个测试满足以下 4 条才算有效：

### 4.1 确定性

无随机数、无时间依赖（mock `Instant::now()` 或参数化）、无外部网络。

### 4.2 覆盖关键路径

正常路径 + **≥1 条错误路径**。不是"跑得通就算"。

### 4.3 断言精确

不用 `assert!(result.is_ok())` 完事。对 error 也要断言 **error 类型/消息内容**。

```rust
// 差：不验证错误类型，无效测试
#[test]
fn test_edit_error() {
    let result = tool.invoke(...).await;
    assert!(result.is_err());  // 什么错都行
}

// 好：精确验证错误内容
#[test]
fn test_edit_file_old_string_not_found() {
    let err = tool.invoke(...).await.unwrap_err();
    assert!(err.to_string().contains("not found"), "should report not found: {err}");
}
```

### 4.4 独立可运行

`cargo test -p <crate> --lib -- <test_name>` 可单独通过，不依赖其他测试的副作用。

```rust
// 差：依赖全局可变状态
static mut COUNTER: i32 = 0;
#[test] fn test_a() { unsafe { COUNTER += 1; } }
#[test] fn test_b() { unsafe { assert_eq!(COUNTER, 1); } }  // 跑单测就挂
```

### TEST-EVIDENCE-001

- **Scope**：测试、lint、build、workflow 与后台验证任务。
- **Rule**：验证结论必须来自最终退出状态和可核对结果。过滤测试须确认实际执行了非零目标用例；不得用未启用 `pipefail` 的 `| tail`、`| grep` 等 pipeline 作为通过证据；后台任务、workflow 和 CI 必须等待终态，并核对阶段结果非空、未截断。预期失败用例按验收目标分类，不按输出中的 `error` 字样机械判失败。
- **Verify**：报告精确命令、exit status、实际执行用例数或结构化 verdict；所有检查标注 passed / skipped / blocked，started 或 completed 通知本身不算通过。

### TEST-HERMETIC-001

- **Scope**：访问 HOME、cache、配置、凭据、时间、网络或进程级全局状态的测试。
- **Rule**：测试必须使用临时 HOME/cache/config 和固定时钟；不得默认读取开发者 `~/.peri`、真实凭据、持久 cache 或外部网络。修改进程级环境变量或全局状态时必须隔离并串行化。时间窗口、TTL、epoch、backoff 与碰撞测试使用可控时钟，不以真实墙钟断言精确次数。
- **Verify**：单独运行与全套运行结果一致；重复或并发运行稳定；测试结束后不修改用户目录或真实配置。

### TEST-LIFECYCLE-001

- **Scope**：持久缓存、动态 discovery、异步通知、重连/恢复、外部进程和 transport 行为。
- **Rule**：集成测试必须跨越功能声称支持的真实生命周期。持久缓存至少覆盖 cold fetch → 写盘 → 进程退出 → 新进程 warm hit → invalidate 后回源；动态通知至少覆盖首发与状态变化后的后续事件；transport 行为使用真实 wire/ordering；外部进程功能必须在声称支持的平台执行 runtime 路径。静态共享代码、单进程 unit test、cross-target compile 或 ignored test 不得替代这些证明。
- **Verify**：断言用户可观察结果及必要的请求数、事件顺序、进程边界或目标平台结果；无法运行的矩阵明确标记 blocked/unsupported。

---

## 五、Mock 与 Fixture 模式

### 5.1 不共享原则

**所有 mock/fixture 在测试文件内部局部定义**。项目不设共享 `test_helpers` 模块，不设 workspace 级测试辅助 crate。

理由：
- 避免 mock 行为隐性耦合（改共享 mock → 多个 crate 测试受影响）
- mock 保持简单（trait 不大→手写成本低）
- 每个测试文件的 mock 可以只实现该文件需要的 trait 方法

### 5.2 标准 mock 模式

```rust
// 简单 stub：make_ 前缀工厂函数
fn make_ids() -> (TurnId, AgentId) {
    (TurnId::new(), AgentId::new())
}

// 中等 mock：手写 trait impl（具体工具）
struct StubTool;
#[async_trait::async_trait]
impl BaseTool for StubTool {
    fn name(&self) -> &str { "Stub" }
    fn description(&self) -> &str { "返回固定输出" }
    fn parameters(&self) -> serde_json::Value { serde_json::json!({}) }
    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        Ok("fixed".into())
    }
}
// 需要锁某个契约方法时再单独覆盖即可（如 execution_test.rs 的 `LimitedTool`
// 只覆盖 `output_char_limit()` 来锁截断行为）。

// 复杂 mock（如 LLM）：手写 trait impl + 返回固定/echo 数据
struct EchoLLM;
#[async_trait::async_trait]
impl ReactLLM for EchoLLM {
    async fn generate_reasoning(&self, ...) -> AgentResult<Reasoning> {
        // ...
    }
}
```

### 5.3 常用测试依赖

| crate | 用途 |
|-------|------|
| `tempfile::TempDir` | 几乎所有 crate——文件系统操作隔离 |
| `serial_test` / `#[serial]` | 进程内全局状态（env、全局 atom）的本地 `cargo test` 互斥；nextest 一测试一进程，迁移到 nextest 的目标无需再依赖它 |
| `filetime` | 文件时间戳修改 |
| `mockito` | HTTP mock server（langfuse-client、peri-acp） |
| `temp-env` | 临时环境变量设置 |
| `tokio-test` | tokio 测试辅助 |

### 5.4 禁止项

- 禁止用 `mockall` / `mock!` 宏框架——手写更显式、易调试
- 禁止用 `Mock struct`——mock 工厂统一用 `make_` 前缀命名
- 禁止在非测试代码中 `#[cfg(feature = "test-utils")]` 导出测试专用 API

---

## 六、测试风格速查

| 项目 | 规范 |
|------|------|
| **命名** | `test_<对象>_<场景>`（如 `test_serde_roundtrip`、`test_llm_call_end_maps_to_enriched_usage_update`） |
| **注释/断言** | 中文 |
| **结构** | **Arrange-Act-Assert 三段，段间无空行** |
| **文件命名** | `_test.rs` 后缀 |
| **异步测试** | `#[tokio::test]` |
| **全局状态测试** | `#[serial]`（兜住本地 `cargo test` 的进程内并发）或用 `Mutex<()>` 加锁；CI 的 nextest 逐测试独立进程，不依赖它 |
| **不使用** | 自定义 test harness、`mockall`、`#[cfg(feature = "test-utils")]` |

---

## 七、新增功能 Checklist

- [ ] 新增数据结构（含 serde） → serde roundtrip + 不完全 JSON 反序列化测试
- [ ] 新增 `ExecutorEvent`/`ObserveEvent` 变体 → `mapper_test.rs` 增加映射测试 + `variant_coverage_test.rs` 扩展覆盖
- [ ] 新增 v2 事件变体（`RenderEvent`/`StateEvent`/`ObserveEvent`） → `peri-acp-types/src/event_v2/{types,bus,executor_mapping}_test.rs` 的对应覆盖同步更新（如 peri-acp/event 层有对应映射，需同时验证下游）
- [ ] 新增 Core 工具 → `core_tools_test.rs` 同步
- [ ] 新增中间件 → `before_agent`/`after_agent`/`before_tool`/`after_tool` 关键路径各 ≥1 条
- [ ] 文件系统工具操作 → 各错误路径（not found / ambiguous / permission / not unique）
- [ ] 回归修复 → 带 `/// [回归测试]` 注释 + 历史背景
- [ ] 新增 `SessionUpdate` 变体 → 同步 TUI 侧 `acp_notifier.rs` handler

---

## 八、运行命令

<a id="project-tools"></a>
### 项目工具与开发入口

项目维护的外部二进制在 [mise.toml](../../mise.toml) 或使用它们的目录、配置环境中声明。提交对应的 mise 锁文件。Rust 版本、组件与 profile 由 mise 直接读取 [rust-toolchain.toml](../../rust-toolchain.toml)，普通 rustup 用户使用同一份声明。Cargo 包及 `cargo install` 的工具由 Cargo 管理，Node 包使用现有的包管理器与锁文件。

| 工作 | 从仓库根目录执行 |
| --- | --- |
| 初始化 | `mise trust`、`mise install --locked`。Debian/Ubuntu 首次编译可先用 `mise bootstrap packages apply --manager apt` 安装宿主构建依赖 |
| 启动 TUI / 组件预览 | `mise run dev -- --cwd=examples/minimal` / `mise run dev:tui -- --dump` |
| 本地编译 / 带补丁的 Cargo | `mise run build` / `mise run cargo -- check --locked -p peri-tui` |
| 编辑后快速反馈 | `mise run quick` 检查直接改动包的库单元测试目标。用 `mise run quick -- -p peri-agent --test-only user_input_mailbox` 筛选用例。[目标范围和缓存](../reference/dev-build-cache.md#quick) |
| 本地检查 | `mise run check:changed`、`mise run hooks:install`、`mise run hooks` |
| Linux 原生 Mini 与 Sandbox 发行 | `python3 scripts/test-mini.py`、`python3 scripts/test-mini-native.py`。按[原生发布路径](../reference/mini-native.md)解压后在两个服务目录分别执行 `mise install --locked`，运行 `python3 scripts/verification/mini_native.py --profiles <解压目录>` 校验连接和重启。 |
| 本地 Rust 沙箱与 TypeScript SDK 联测（Linux / macOS） | `mise run test:sandbox-sdk`。可用 `PERI_SANDBOX_TEST_BIN` 指定已有二进制。覆盖范围见[验收记录](../verification/peri-sandbox-native-v1.md)。 |
| 测试 / 后台全量检查 | `mise run test`、`mise run test:doc` / `mise run verify -- start`、`mise run verify -- read` |
| 交叉编译 / sidecar | `mise -E cross tasks ls` / `mise run sidecar:build` |

新任务优先复用已有脚本，交互式 TUI 使用 raw 模式。CI 的 `MISE_ENABLE_TOOLS` 按 job 选择工具。Linux 链接器读取 [CI 配置](../../mise.ci.toml)，交叉编译的 Zig 读取 [cross 配置](../../mise.cross.toml)。Docker 运行层以 [镜像清单](../../deploy/images/mise.toml) 选择系统包，发行版管理 ABI 和补丁更新。Docker Engine、Xcode SDK 和 Windows MSVC 由宿主提供。

升级工具时修改所属声明，在该配置目录重新生成对应平台的锁。例如在根目录执行 `mise -E cross lock --platform linux-x64,linux-arm64,macos-x64,macos-arm64,windows-x64`。升级 Bun 后用 `mise run sidecar:build` 校验产物身份。

### TEST-GATES-001

- **Scope**：本地提交、普通 PR／分支 CI、Peri Agent 正式发布。
- **Rule**：
  - **本地提交**：按 [Lefthook 配置](../../lefthook.yml) 运行 `mise run hooks`。格式检查和 `cargo check --locked` 仅由 Rust 文件 glob 触发，类型检查仍采用 Cargo 默认包与目标范围。只有 Clippy 按暂存路径选择直接涉及的 crate，共享构建输入变更时改查整个 workspace；macOS/Linux 用 `--all-targets`，Windows 用 `--lib --bins`，均用 `-D warnings`。Cargo 读取工作树；若局部暂存使工作树与拟提交内容不同，按 [GIT-COMMIT-001](git.md#git-commit-001) 另行验证暂存快照。本地 hook 可跳过，不能代替远端检查。
  - **普通 CI**：以 [CI workflow](../../.github/workflows/ci.yml) 的同一提交运行和汇总检查 `CI result` 为准。保留静态检查、三平台 Rust 测试与 doctest、Linux 真实二进制的离线 E2E，以及 Workflow sidecar 构建与身份校验（不上传供发布的 sidecar）；不额外运行 workspace 全目标 Build 或 Clippy。仅按 workflow 允许的策略跳过；分类失败或应运行的检查失败、取消、意外跳过均不能当通过。汇总通过不等于启用了 GitHub required check；启用时保持检查名称稳定，核对分支保护。
  - **变更分流**：纯文档白名单或仅改 `side-projects/harness-lean/` 时跳过三平台 Rust、sidecar 和离线 E2E。触及该 Lean 目录即运行其 `check.sh` 并纳入 `CI result`，混合改动还运行完整 Rust 验证。未能分类时不跳过 Rust。
  - **主线复用**：仅对单提交 squash 的首次主线推送，按工作流核对 24 小时内同仓 PR 最后一次成功验证。要求父提交、PR 头、实际检出的 Git 树（含工作流、工具锁和补丁）、矩阵标签和必跑任务一致。各构建任务必须精确命中 Rust 缓存，且跑过完整验证。Linux 省去 Swarm 类型检查时不写入完整验证标记。Sandbox 的 dev 构建也不能代替完整验证。证据不全、缓存未命中或手动重跑时按原规则执行。主线仍运行分类、文档门禁、适用的 Lean 检查、`CI result` 及命中的 Sandbox 包测试。复用记录链接至 PR 运行，主线不重复归档；发布与部署保持独立。
  - **macOS 排队**：仅对同仓、当前 PR 或 main 的最新失败运行，首次尝试中出现唯一等待 900–930 秒、没有执行机和步骤的 macOS 取消任务，且其他任务无实际失败时，自动申请一次单任务重跑。整体取消、已启动任务、旧提交和发布均不重跑。策略测试见 `python3 scripts/test-ci-retry-macos.py` 和 `python3 scripts/test-ci-verified-pr.py`。
  - **Sandbox 构建**：在 [Sandbox 工作流](../../.github/workflows/peri-sandbox.yml) 中，普通共享 Rust 源码 PR 保留独立测试和 Linux x64、Linux ARM64、macOS ARM64 的 dev 链接，省去发布归档与上传。平台判断会读取变更文件的新旧版本，确保只改动平台条件块内部也能识别。Sandbox 自身、平台或构建输入、无法安全归类的 PR、未复用的主线推送、标签和手动运行仍走完整 release 构建。普通 PR 和 main 的 Sandbox 使用 macOS 15 ARM64，标签和手动运行保留 macos-latest。原生构建按目标、镜像、profile 和依赖输入缓存编译依赖，仅成功的主线推送写入。标签只恢复下载缓存。
  - **依赖缓存**：Windows 工作区测试与非标签 Sandbox 构建按平台和用途隔离，使用[外部依赖键](../../scripts/ci-dependency-cache.py)。只改工作区包之间的引用或复用已锁定的依赖时，保留第三方产物，由 Cargo 按指纹校验特性和实际编译输入。外部锁定包、工具链、编译环境、profile 配置或补丁变化时换键，首次构建需要预热。仅成功的 main 推送写入，交叉构建只缓存宿主下载。验证见 `python3 scripts/test-ci-dependency-cache.py`。
  - **发布验证**：以 [Agent release](../../.github/workflows/release-agent.yml) 对候选提交的运行和实际产物为准；普通 CI 绿灯、本地 `--release` 构建均不能替代发布平台矩阵、归档内容及校验和检查。Workflow sidecar 构建和身份校验失败时，不得进入发布构建；校验归档时仍须核对 sidecar 内容身份。发布只编译各流程指定的交付目标，不等同于 workspace 全目标构建；若变更需要验证例程、基准等常规目标的独立编译与链接，手动运行下面的全目标命令。
- **Verify**：交付报告分别列出本地命令与终态、普通 CI 的提交与汇总结果、发布候选的 tag／提交与产物结果；未执行或未纳入范围的阶段明确标注，不写成已通过。

### 8.1 根 workspace

根 workspace 的实际 package 集合以 `cargo metadata --no-deps` 为验证事实源；根 `Cargo.toml` 的 `[workspace].members` 是显式入口，但 Cargo 还可能自动纳入 workspace 根目录下、被成员依赖的 path package。不要只按目录名、members 文本或历史 issue 推断最终集合。

```bash
# 列出当前根 workspace packages
cargo metadata --no-deps --format-version 1

# 根 workspace 全量运行（包含 peri-theme）
cargo test --workspace

# 显式验证 workspace 全目标，包括例程和基准的独立编译与链接
./scripts/cargo-rmcp-patched.sh build --locked --workspace --all-targets

# 单 crate
cargo test -p peri-agent --lib
cargo test -p peri-acp --lib
cargo test -p peri-middlewares --lib
cargo test -p peri-tui --lib
cargo test -p peri-theme

# 单测过滤
cargo test -p <crate> --lib -- <test_name>

# Turn/Attempt 硬切守卫（传基线提交，或用 TURN_ATTEMPT_BASE_REF）
bash scripts/check-turn-attempt-cutover.sh <基线提交>

# Turn 公开字段白名单回归
cargo test -p peri-swarm --lib -- turns_public_fields_whitelist_unchanged

# 资源面重点路由（只列实际可执行入口，见各 crate 索引）
cargo test -p peri-acp-types --lib -- workspace_resources
cargo test -p peri-mcp-workspace --lib -- resources
cargo test -p peri-middlewares --lib -- mcp::skill_activation
cargo test -p peri-middlewares --lib -- mcp::skill_discovery::core_face_tests
cargo test -p peri-middlewares --lib -- mcp::agent_registry
cargo test -p peri-acp --lib -- host::requests::tests::skill_resources
cargo test -p peri-acp --lib -- host::requests::tests::meta_resources

# 集成测试目标（crate 根 tests/，只访问 crate 的 pub API）
cargo test -p <crate> --test <target>

# 改进程级环境变量或起真实子进程/真实 wire 的目标
# nextest 一测试一进程，跨测试互斥由进程隔离保证；本地 cargo test 在同一二进制内多线程
# 并发，才需要 --test-threads=1 兜住进程内共享状态
cargo nextest run -p <crate> --test <target>
cargo test -p <crate> --test <target> -- --test-threads=1    # 仅本地 cargo test 兜底

# pre-commit（本地；不运行 workspace Rust 测试套件）
mise run hooks    # 实际检查范围见 lefthook.yml
```

### 8.2 Peri TUI E2E（外部仓 + 固定 commit）

Rust 单测与 E2E 分离：E2E 套件与 fixture 在公开仓 `KonghaYao/peri-e2e`，Peri 只用
`.github/peri-e2e.rev` 固定其 40 位 commit；CI 校验 pin 格式后 checkout 该 commit 运行。
新增或修改 E2E 命令时改新仓 README/scripts，并同步本节；不要写逐文件手跑清单。

两个仓各有一个方向相反的 pin，更新顺序固定：

1. Peri 源码变更先落到 Peri commit 并 push（可以是待合并 PR 的 head）。
2. 在 `peri-e2e` 把 `.github/peri-rev` 更新到该 Peri commit，运行 `e2e:replay:world-sync`，
   提交 world leaf 与 `world/seal.json`，通过 e2e CI 后合并。`peri-rev` 决定 e2e CI 构建和
   world-check 使用的 Peri 源码，必须在 e2e CI 前更新。
3. 把 Peri `.github/peri-e2e.rev` bump 到第 2 步的 e2e 合并 commit；Peri CI 用它 checkout
   套件，并用当前 Peri 检出作为 world-check 的源码根。

首次使用把新仓 checkout 到 Peri 同级目录（CI 为 `$GITHUB_WORKSPACE/peri-e2e`）：

```bash
git clone https://github.com/KonghaYao/peri-e2e ../peri-e2e
git -C ../peri-e2e checkout "$(cat .github/peri-e2e.rev)"
npm ci --prefix ../peri-e2e
```

```bash
node --test peri-swarm/scripts/sdk_session_events.test.mjs peri-acp/tests/fixtures/run_0728_acp_e2e.test.mjs
PERI_E2E_CONTRACT_SELF_TEST=clean node peri-swarm/scripts/sdk_sessions_e2e.mjs
npm --prefix ../peri-e2e run e2e:replay:check
export PERI_SOURCE_ROOT="$PWD" PERI_BINARY="$PWD/target/debug/peri"
npm --prefix ../peri-e2e run e2e:replay:world-check
npm --prefix ../peri-e2e run e2e:replay:unit
npm --prefix ../peri-e2e run e2e:replay:verify         # source-anchored（CI 入口）
(cd ../peri-e2e && node scripts/check-replay-catalog.mjs)
# CI 每次使用空的输出目录，避免把旧报告计入结果。
export PERI_E2E_REPLAY_RESULTS="$(mktemp -d)"
npm --prefix ../peri-e2e run e2e:replay
(cd ../peri-e2e && node scripts/check-replay-catalog.mjs --results "$PERI_E2E_REPLAY_RESULTS")

# 非 CI 默认门禁：本地全等核对。
npm --prefix ../peri-e2e run e2e:replay:verify:strict
```

仅在显式要求重录时单独执行以下命令；它改写 cassette，不随上面的验证一起跑：

```bash
npm --prefix ../peri-e2e run e2e:replay:record
```

`PERI_BINARY` 是已构建 `peri` 的绝对路径；`PERI_SOURCE_ROOT` 指向 Peri 检出，须与
`PERI_BINARY` 同次构建，replay 与 world-check 都依赖它读取提示词/工具来源。默认 runner
不启动录制上游、不生成缺失 cassette、不回退在线模型。fixture 的 seed/configure 约束、
每场景报告与终态断言以新仓 README 为准。未指定输出路径时，报告落在新仓 `results/replay-v2/`。

运行回放时，`TMPDIR` 应指向可写目录。回放进程通过 `GIT_CEILING_DIRECTORIES` 将 Git
仓库探测限制在隔离环境内，避免临时目录上层的工作树改变 `/system/1/text` 中的 Git 状态。
遇到这类失败先核对实际请求的环境段和搜索上界，保留原始录制和匹配规则。

CI 使用 runner 临时目录，逐次分配空的报告目录。回放失败后仍运行目录核验并上传本轮证据。
本地复跑也要保留首次失败报告，给下一次运行另建目录。验收同时看测试进程退出码、报告和阻塞项。
Swarm 的本地探针只覆盖流结束、超时和会话状态收敛，实际网关的会话协议仍需独立验证。

插件动态 MCP 的用户闭环由 P01 覆盖：选择插件后提交任务，模型只经 `ToolSearch` / `ToolInvoke`
调用 Loader，下一轮搜索到业务工具 schema 并执行真实本地 HTTP MCP，同会话复用连接，关闭会话后
连接归零。场景目录、阻塞项与录制基线以 `peri-e2e` 的 `fixtures/replay-v2/README.md` 为准。
Peri 主仓也运行完整的固定版本 Linux 回放并检查结果目录；以日志中两仓实际 SHA、场景名和通过数
为准，不以步骤标题推断数量。确定性回放不等于真实模型、发行二进制或历史用例等价验收。

world 映射的唯一事实源是 `peri-e2e/scripts/replay-world-sources.mjs`：`sys.block0.main`
（`01_intro`–`06_tone_style` 组合）、`sys.skills`、`sys.compact.summary`、`sys.compact.user`、
`sys.block1.{main,replay-worker,subagent}.prefix`（`07_runtime`/`10_hitl`/`11_subagent`/
`12_ask_user` 源段加固定 catalog/persona 模板）、`tools.Agent.*` 与 `tools.Bash.*`。
`sys.compact.user` 的 `{summary_target_tokens}` 按录制固定目标 8000 替换后冻结；运行时目标不同
需更新 replay 映射并重录对应场景。`tools.Agent.*` 只有
description 与 send_only 从源同步，`tools.Bash.*` 只有 description 从源同步（内置 workspace MCP
的 `bash.md`），其余字段锚定在 `llm-replay/world-source-templates/` 的全量模板。world-sync 只写
受影响的 leaf 与 `world/seal.json`：block0 固定为 leaf + seal 两个文件，Bash/Agent 工具描述按
协议成对写 anthropic/responses 两个 leaf；源未变化时不写文件。未映射 leaf（如带内容哈希的
`sys.block1.<class>.prefix.<sha8>` 变体、单条消息）无法由 world-sync 解释，必须重录受影响场景。

verify 的 drift 策略：CI 入口 `e2e:replay:verify` 使用 `--drift-policy=source-anchored`，
只放行与当前 Peri 源逐字节等价的 mapped leaf drift，并在 `approvedDrift` 中列出 cassette、
entry 与 recorded/current/source 哈希；未映射、源不等价或源定义不可用仍失败。strict 策略
（`e2e:replay:verify:strict`）要求 worldDrift=0，仅用于本地全等核对和负例，不是 CI 门禁。
world-check 另按 cassette seal 的 `worldRefs` 交叉校验：源等价的 mapped drift 归入
`sourceAnchoredDrift`（不要求重录），其余归入 `unanchoredDrift` 并给出 `staleReasons`。

重录注意：录制路径仍可能把 compact user prompt 写成 literal 而非 `sys.compact.user` ref。
重录 U06 后在 `peri-e2e` 仓运行
`PERI_SOURCE_ROOT=<peri> node scripts/migrate-compact-user-ref.mjs`（可先加 `--dry-run`）
迁成 ref；脚本要求 raw/canonical/response 字节等价。禁止手改 cassette JSON 或 seal 绕过校验。

升级契约：改 world 映射源文件时，按上面的顺序运行 `e2e:replay:world-sync` 并提交，再 bump
`.github/peri-e2e.rev`；source-anchored verify 负责证明 mapped drift 与源等价，不需要把
worldDrift 压到 0。通用 re-anchor 脚本已被 ref + source-anchored 取代；`reanchor-world.mjs`
仍是 #374 的一次性迁移脚本，不得用于日常同步。录放 fixture 的任何改动都必须进入 e2e commit
并随 pin 一起审查。

自主委派评测需要真实模型，默认跳过：
`PERI_E2E_AUTONOMY=1 npm --prefix ../peri-e2e run e2e -- --file tests/subagent/autonomous-delegation.test.ts --serial --retry 0`。
默认要求至少 1 次有效委派；`PERI_E2E_AUTONOMY_MIN_DELEGATIONS=0` 只记录指标、不要求委派。

### 8.3 Submodule 与独立项目

- `.gitmodules` 当前只声明 `peri-cool/`；它不是根 Cargo workspace crate。先初始化 submodule，再进入其目录读取 manifest/README 并运行本地命令。E2E 套件已迁至 `KonghaYao/peri-e2e`，不再以 submodule 形式存在。
- `peri-nsh` 已迁至独立仓库 [KonghaYao/peri-nsh](https://github.com/KonghaYao/peri-nsh)。客户端检查与验收在该仓库按[工作台说明](https://github.com/KonghaYao/peri-nsh/blob/main/README.md)执行 `mise run check`、`mise run test`、`mise run build` 与 `mise run verify`；改变交互或 Mini 接入时执行 `mise -E mini exec -- npm run dogfood`，保留截图和实际覆盖范围。
- `side-projects/` 下项目有各自的 `Cargo.toml` 或 `package.json`，不由 `cargo test --workspace` 覆盖。只在任务涉及对应项目时进入目录，按其 manifest scripts 或 README 执行。
- 仓库顶层出现目录不等于属于根 workspace。`peri-theme/` 虽未写入根 `Cargo.toml` 的显式 members 列表，但当前 `cargo metadata` 将其识别为 workspace package，因此使用 `cargo test -p peri-theme`；分类以命令输出为准。
- `acp-hub/` 与 `agm/` 当前工作树中不存在 manifest；不得保留或执行旧测试矩阵命令，也不得从历史 issue 猜测迁移位置。仅在当前代码重新出现 manifest 后，按其实际归属补回命令。

### 8.4 CI nextest profile 与超时护栏

三平台各用一次 `cargo nextest list --locked --workspace --profile ci --list-type binaries-only` 编译默认特性的测试目标。所有 `nextest run --profile ci` 复用本 job 的包图和二进制清单，不跨提交复用。macOS 仅将主测试并发设为 5，保留互斥组。主调用排除 Compact 四套对抗，再逐 binary 运行四次。常规目标由 `scripts/ci-test-inventory.sh --check` 与 workflow 双向核对。

Linux 主测试与 [Swarm 特性检查](../../scripts/check-swarm-features.sh) 并行，两者都必须成功。每种特性组合只读取一次普通依赖树，同时断言直接、传递依赖并报告相邻组合的特性差异。每组独立执行 `cargo check --all-targets`，开始时主测试仍在运行则限两个编译任务，主测试结束后新启动的组合恢复 Cargo 原有并发。

PR 若只改工作区成员的 `src/`、`tests/`、`examples/`、`benches/` 下的 Rust 源码（可附带白名单文档），[路径分类](../../scripts/ci-classify-changes.sh) 会收集候选目录，包含重命名前后两侧。[Swarm 依赖判断](../../scripts/ci-swarm-scope.py) 复用 Linux 测试构建生成的 `target/ci-cargo.json`，按清单目录识别实际工作区成员，从 `peri-swarm` 沿全特性解析图遍历普通、构建和开发依赖。只有全部候选目录都属于图外成员时，才省去四组类型检查，仍执行四组依赖树断言。例如只改 `peri-sandbox-service/src/` 下的 Rust 源码可以精简，改到 `peri-sandbox-protocol` 或间接依赖 `peri-workflow` 则保留完整检查。构建输入、未知目录、分类或元数据异常、未复用的主线均执行完整检查。

Linux 的 PostgreSQL 18 契约复用同一构建，另加三次 `--run-ignored=only --no-tests=fail`，分别筛选 peri-resources 库的 `sessions::remote::`、peri-swarm 库的 `store::postgres` 和集成目标 it 的 `state_store_none_delete`。各组最多并发两例，独立要求非零命中，不计入常规覆盖。会话与 Swarm 状态仍使用独立数据库。

配置见 [.config/nextest.toml](../../.config/nextest.toml)。`[profile.ci]` 继承 `[profile.default]` 的 `default-filter`、`overrides` 与 `test-groups`，只追加护栏：

- `slow-timeout = { period = "60s", terminate-after = 2, grace-period = "10s" }`：单测试超过 60s 标记 slow，累计约 120s 后终止，再留 10s 收集输出（Windows 忽略 grace）。挂起用例按失败暴露，不等到 job 的 `timeout-minutes`。
- `global-timeout = "50m"`：**单次 nextest 运行**的上限。每次 nextest 调用独立计时，包含 Linux 的三组 PostgreSQL 契约。job 的 `timeout-minutes: 60` 覆盖整个 job（含上述全部步骤），才是最后兜底。
- `retries = 0`、`fail-fast = false`：不用重试掩盖 flake，一次挂起也不遮蔽其余用例的失败。

已确认超过 120s 的用例在 `[[profile.ci.overrides]]` 放宽到 2×120s，按测试名精确匹配（`#[path]` 引入的模块名不等于文件名，例如 `kit::steer_consumer::tests`）。新增 override 前先确认过滤器实际命中的测试，不要按包整体放宽。

隔离：`serial-process-state`（middlewares lib + 6 个 MCP 能力包）与 `process-isolation`（`peri-process` 与 `peri-swarm` 中绑定真实监听器的集成目标）都是 `max-threads = 1` 的互斥组。nextest 一个测试一个进程，`#[serial]` 只保护本地 `cargo test` 的进程内并发，在 CI 下是 no-op；跨进程共享资源（文件锁、固定端口）仍需代码自身保证。

---

## 九、根 Workspace Crate 测试覆盖范围（参考）

测试数量随演进变化，不作为规范基线；以根 `Cargo.toml`、`cargo metadata`、crate 内测试与 CI 为准。下表概览主要 crate，不逐一列举全部 workspace 成员，也不包含 submodule 或独立/side projects。

| Crate | 主要测试类型 |
|-------|--------------|
| peri-middlewares | 工具、中间件、MCP、hooks、plugin、subagent |
| peri-acp | 事件映射、session、命令、prompt、协议适配 |
| peri-agent | v2 事件、线程、LLM 适配、中间件链 |
| peri-controller | Langfuse bridge、控制面与跨层转发 |
| peri-runtime | 多 session 编排、事件路由、cancel 转发 |
| peri-resources | 配置、会话存储与外部资源 context |
| peri-model | provider 无关协议、流式适配、传输与重试 |
| peri-tui | kit、配置、同步、CLI 与 ACP client |
| peri-acp-types | DTO、identity、事件与协议 serde roundtrip |
| peri-theme | 主题加载、palette 与 atoms |
| langfuse-client | 客户端、类型、batcher |
| peri-workflow | runner、protocol、registry |
| peri-js-runtime | JS host、RPC、artifact 安装与 invocation 生命周期 |
