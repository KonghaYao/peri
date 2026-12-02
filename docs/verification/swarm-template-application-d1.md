# Swarm 环境模板 D1：阶段 2 验收

原验收基线：`feat/swarm-template-application`（基于 `d4ea19c72`）的 D1 阶段 1、2 提交。范围是独立环境 create 的冷态 inline 文件预置、`environment_id` 附着和恢复；直接会话与 automation `new_session` 选择模板仍返回 `422`。权威契约见 [Swarm 注册表](../design/62-swarm-registry.md#模板正文与应用) 与 [Sandbox seed 桥](../design/67-sandbox-instance.md#swarm-模板冷态-seed)。

## 证据范围

- [HTTP/Memory + 桥替身](../../peri-swarm/tests/it/template_application_test.rs)：模板 CRUD 安全清单、413/422/400、50 文件 / 4 MiB、整批对象验证、坏回执拒绝发布、无旧桥回退、不热更、既有环境附着、删除保留对象/工作区。
- [应用服务故障注入](../../peri-swarm/src/service/environment_application_test.rs) 和 [CRUD 写序](../../peri-swarm/src/service/templates_test.rs)：摘要/清单不一致、确定回滚才 abort、提交确认丢失只对账、对象先于 INSERT、失败留下可核查 orphan、延迟清理不复删已被重新引用的对象。
- [TS seed 单测](../../npm-packages/peri-sandbox/tests/swarm/seed.test.ts)：本机 Node 测试 runner、实际受限文件 writer、fake `startSandbox`；固定摘要、权限、流式体积上限、原子发布与进程重建后的 attach。它不证明 Bun HTTP 生产进程、SRT 隔离或真实 provider 行为。

## 本机检查（2026-12-02）

- `./scripts/cargo-rmcp-patched.sh fmt --all -- --check`：通过。
- `./scripts/cargo-rmcp-patched.sh clippy -p peri-swarm --all-targets -- -D warnings`：通过。
- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib`：756 passed / 0 failed / 51 ignored（含延迟清理回归 1 项）。
- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- --test-threads=1`：284 passed / 0 failed / 11 ignored。
- Bun 构建后 `node --test dist/tests/swarm/*.test.js`：92 passed / 0 failed（含 seed 6 项）。
- 合并 `origin/main`（#662–#665）后在同一 worktree 复核：fmt、clippy、feature catalog 脚本通过；lib 756 / it 284。

## #666 合并后的 CodeRabbit 修复复验

基线：`5093db600` 与后续审查修复。Rust `fmt --all -- --check`、`clippy -p peri-swarm --all-targets --locked -- -D warnings` 通过；`test -p peri-swarm --lib --locked` 为 757 passed / 0 failed / 53 ignored，`test -p peri-swarm --test it --locked -- --test-threads=1` 为 285 passed / 0 failed / 11 ignored。Bun 构建后 Node 的 Swarm 套件为 93 passed / 0 failed / 1 skipped（需要真实 workspace provider）。

新增或加强的本机证据包括：绑定失败回滚和 seed 关停、按分区选 S3 endpoint 与 loopback HTTP transport、退役对象缺失后只重读一次且不混用快照、完整 CHECK 形状、`null`/`[]` 各自清空非空 bundle，以及 MCP 结果拒绝错误信封。真实 PostgreSQL 上的外键缺失、删除策略漂移及弱化 CHECK 回归由协调方在隔离库复跑，结果见下节。

## 调度方验收

协调方执行（非实现侧自检），真实 PostgreSQL 16.16（隔离临时 role/database，未输出 DSN）。原 D1 基线：v5 schema 套件 18 passed / 0 failed（阶段 1 形状与迁移）、application 快照套件 1 passed / 0 failed（application 与 binding 同事务提交、模板删除后 manifest 保留）。`#666` 合并与审查修复后，以同一隔离方式在审查修复树上复跑：v5 schema 套件 20 passed / 0 failed（含外键缺失与弱化 CHECK 拒绝）、application 快照套件 1 passed / 0 failed。实现侧本机未连接真实 PostgreSQL。

以下为 NOT_RUN：

| 面 | 隔离条件与验证命令 |
| --- | --- |
| 两库与会话附着 | 在两个独立的测试数据库设置 `PERI_SWARM_SESSION_STORE`、`PERI_SWARM_STATE_STORE`。每次运行用新的 machine UUID 派生会话 logical ID，可在同一对隔离测试库中复跑。运行 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it template_application_two_postgres -- --ignored --test-threads=1`。 |
| S3 / S3-compatible | 私有测试桶 `PERI_TEST_S3_BUCKET`、`PERI_TEST_S3_REGION`，端点等可选 `PERI_TEST_S3_*` 配置；凭据用标准 AWS 链。运行 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib template_object_store_s3 -- --ignored --test-threads=1`。 |
| Bun + SRT + Peri | 先构建 `./scripts/cargo-rmcp-patched.sh build --locked -p peri-tui --bin peri`，准备 `peri-sandbox` 包依赖。设置 `PERI_PATH` 为构建得到的 `peri` 的绝对路径、`PERI_TEST_TEMPLATE_REAL_SANDBOX=1`，运行 `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it template_application_real_sandbox -- --ignored --test-threads=1 --nocapture`。夹具使用 loopback 随机端口和临时根；记录平台/provider、50 文件 / 4 MiB 预置耗时、冷态以及恢复，不作为吞吐承诺。 |

Compose 本轮仅改配置文本，不读取部署秘密、不操作容器或卷；不作部署或官方 SDK 验收声明。
