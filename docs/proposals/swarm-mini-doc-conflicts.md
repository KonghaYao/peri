# Swarm / Mini 文档冲突总表

> 状态：审计摘要，待裁决。日期：2026-12-13。
> 来源：`.peri/plans/audit-swarm-mini-docs.md`（完整报告，445 行）。本文件只保留位置、两侧事实、权威来源和建议改法，不复制全文。
> 统计：P0 1 条、P1 6 条、P2 9 条，另撤回 3 条。本轮不改任何现有文档或代码。
> 口径：A 侧 = 当前文档表述；B 侧 = 代码或权威文档事实。位置只列关键行，完整行号见报告。

## P0

| 编号 | 位置 | A 侧摘要 | B 侧事实 | 权威来源 | 建议改法 |
|---|---|---|---|---|---|
| P0-01 | `docs/standards/environment-variables.md:141`；`peri-swarm/src/store/postgres/vault_rekey.rs:26`（`peri-swarm/README.md` 已由 #765 更新为 v4） | 环境变量文档仍写当前 schema v3；`vault-rekey` 错误文案仍写 v2 | 当前 schema 是 v4；v1/v2/v3 都迁移到 v4；`vault-rekey` 实际要求 v4 | `peri-swarm/src/store/postgres/schema.rs:25`、`:295-322`；`docs/design/60-swarm-host.md:30`；`docs/reference/swarm-agent-integration.md:924` | `environment-variables.md` 的当前版本改 v4；`vault_rekey.rs:26` 文案单独改 v4；README 已修，无需再改 |

## P1

| 编号 | 位置 | A 侧摘要 | B 侧事实 | 权威来源 | 建议改法 |
|---|---|---|---|---|---|
| P1-01 | `deploy/peri-swarm-mini/README.md:29`、`:122`；`Dockerfile:6`；`docker-compose.yml:6`、`:36`；`entrypoint.sh:6`；`peri-sandbox-service/README.md:326` | 首次启动下载/启用 `pg_search` | 应用代码不消费全文检索；pgx v0.3.0 tag 不安装 `pg_search`，只要求 PG18 | `deploy/peri-swarm-mini/mise.lock:5-8`；pgx v0.3.0 tag；应用代码 | 删除全部 `pg_search` 表述，只留 pgx 0.3.0 + PG18；BM25 若需要另立变更 |
| P1-02 | `peri-swarm/README.md:25`、`:36`、`:112`、`:249` | 需要构建 `peri` 二进制并设置 `PERI_PATH` | worker 用 `current_exe()`；没有代码读取 `PERI_PATH`；`mcp-start peri` 的 `peri` 是实例名 | `peri-sandbox-service/src/lifecycle/worker.rs:242-247`、`:674-684` | 删除当前步骤中的 `PERI_PATH` 与构建 `peri` 前置；历史验收文档保留并注明 |
| P1-03 | `deploy/README.md:603`；`docs/reference/swarm-agent-integration.md:251`、`:829-831` | `type=none` 直接使用网关宿主工作区；可执行工具集为空 | 没有 workspace MCP；但内部 middleware（SubAgent、AskUser 等）仍在；当前 `builtin_mcp=false` | `peri-swarm/src/actor/runtime/host_open.rs:163-187`；`peri-agent/src/session/factory.rs:26-27` | 改为「调用方声明的 MCP 工具集为空；内部 middleware 工具仍在；builtin 是否开启取决于部署」 |
| P1-04 | `peri-swarm/README.md:504`、`:507`、`:631-637` | 「没有子 agent 调度与 queued/waiting」 | Peri Agent 内部 SubAgent 可用并有运行时测试；不支持的是 OpenAI `multi_agent` 外部编排；`subagents/{id}/items`、`turns` 仍 404 | `peri-swarm/tests/it/swarm_background_idle_test.rs:141-173`、`:332-355`；`subagents_test.rs:541-575`；`docs/design/60-swarm-host.md:20` | 统一限定为「网关不提供外部编排；内部 SubAgent 可用；`sessions.subagents` 只读子线程树」 |
| P1-05 | `deploy/peri-swarm-mini/README.md:120-130`；`docker-compose.yml:21-42`、`:75`、`:103-106`；`.env.example:2` | Compose 段落只给 telemetry 镜像的 `docker build`，没有启动串联 | `.env`、settings secret、Compose 文件都已存在；缺 README 前置说明；缺文件会直接失败 | `entrypoint.sh:29-33`；`config/settings.example.json`；`docker compose config` 实测 | 补 `cp .env.example .env` → 填 token → `cp config/settings.example.json config/settings.json` → `docker compose up -d --build`；注明 Compose 无 Vault |
| P1-06 | `deploy/peri-swarm-mini/README.md:22-29`、`:122`；`docs/reference/swarm-agent-integration.md:915` | pgx 0.3.0 + PG18 标准路径 | Mini 原生 e2e 是 PG17.12；Compose 示例 16；CI 当前 17；网关镜像没有启动 smoke；pgx+PG18+entrypoint+Compose 无运行时证据 | `docs/verification/peri-sandbox-native-v1.md:39`、`:53`；`.github/workflows/ci.yml:248`；`deploy/docker-compose.yml:19`；`release-mini-image.yml:166-173` | 补 Mini smoke；README 写版本矩阵；明确标注 pgx/Compose 路径未验收 |

## P2

| 编号 | 位置 | A 侧摘要 | B 侧事实 | 权威来源 | 建议改法 |
|---|---|---|---|---|---|
| P2-01 | `deploy/README.md:486-488`；`peri-swarm/README.md`（8 个索引表述已由 #765 移除） | README 旧表述为首次启动 8 个索引 | 实际 9 个显式索引（含 1 个 UNIQUE）；README 现只写「建表、建索引」 | `peri-swarm/src/store/postgres/schema_test.rs:174-190` | 冲突已消除；`deploy/README.md` 已是 9，保留 v4 索引说明即可 |
| P2-02 | `deploy/README.md:1`、`:3`；`docs/design/65-swarm-session-scheduling.md:187`；Mini README:3 | 「单机 Compose」；`--mini` 与精简构建「相同能力下等价」 | 该 Compose 实际是 Cluster 单机演练；等价仅指启动/遥测初始化 | 同左正文；`design/60:9-10` | 标题改「Cluster 单机演练 Compose」；等价条件限定为启动/遥测 |
| P2-03 | `CLAUDE.md:10`；`release-mini-image.yml:11-18`、`:221-239` | 「`agent-v*` 发布资产不分发 Swarm」 | Release 二进制资产确实不分发；同一 tag 另发 GHCR 的 Mini OCI 镜像 | `release-agent.yml` 与 `release-mini-image.yml` | 写「GitHub Release 二进制资产不分发 Swarm；Mini OCI 镜像由同一 tag 发布」 |
| P2-05 | `deploy/peri-swarm-mini/.env.example:6`；`peri-swarm/src/config.rs:90-97` | Bearer「至少 16 字节」 | 代码只拒绝空串；sandbox token 只要求非空且无空白 | 同左代码 | 代码强制 16 字节，或把文档改成建议 |
| P2-06 | `deploy/peri-swarm-mini/README.md:118`；`docs/design/68-sandbox-vault-runtime.md:1-3` | Vault 使用同一 Rust Sandbox；无生产警告 | Vault 生产范围未验收；Mini Compose 无 Vault 配置 | `peri-swarm/README.md:337`、`:341` | 两处加「仅 Linux cgroup v2 裸机验证；生产开关未开放；Mini Compose 未配置 Vault」 |
| P2-07 | `deploy/peri-swarm-mini/README.md:5`、`:66`；`host_open.rs:164`；`peri-tui/src/startup.rs:44-45` | 「裸机启动」「显式裸跑」 | `host_open.rs:164` 是 `bare: false`；`--bare` 是 CLI 极简模式，两者不同 | 同左代码 | 标题改「本机启动（bare metal）」，注明不是 `--bare` |
| P2-08 | `docs/verification/peri-swarm-postgres-state-2026-11-24.md:1`；`docs/verification/peri-swarm-local-2026-11-20.md:1` | 只有历史验收标题 | 当前 schema v4、PG 矩阵与 feature 已变化；这些文档是历史基线 | 当前代码与设计 | 顶部加「历史基线，不代表当前 schema/feature/PG 版本」横幅，不改正文 |
| P2-09 | `deploy/peri-swarm-mini/README.md:26`、`:29`；`Dockerfile:78` | 「pgx 先下载自身平台二进制」 | pgx 已由 mise/镜像提供；首次启动下载的是 PostgreSQL | 同左脚本 | 改为「pgx 由 mise/镜像安装；首次 `pgx start` 下载 PostgreSQL 18」 |
| P2-11 | `deploy/README.md:849` | 「状态库首次启动必须是空的」 | 全新部署必须为空；已有合法 v1/v2/v3 会迁移到 v4 | `peri-swarm/src/store/postgres/schema.rs:295-322` | 改为「全新部署必须为空；已有 v1/v2/v3 会在事务内校验并迁移到 v4」 |

## 已撤回项

1. **P2-04 gateway amd64-only**：撤回冲突判定。`peri-sandbox-mini` 是多架构 manifest，gateway 仅 amd64；对象不同，不构成矛盾。只保留「gateway 是否补 arm64」待裁决。
2. **P2-10 `doctor`**：撤回。`peri-sandbox-service/README.md:16` 与 `:312` 的平台依赖说明一致，未发现冲突。
3. **P2-12 `--mini`**：撤回冲突判定。Mini README:7 已说明 `--no-default-features` 构建；裸写 `peri-swarm` 的行为取决于是否编译 `rivet` feature。保留为构建方式说明。

## 清理顺序

1. **P0-01 + `vault_rekey.rs:26` 错误文案**：先阻止用户按错误版本迁移；文案修正单独修，不与文档混提交。
2. **P1-01、P1-02、P1-05**：先删除假能力和过期步骤，再补 Compose 最小流程。
3. **P1-06 + P1-03、P1-04**：先标未验收与版本矩阵，再修 `type=none`/SubAgent 的语义措辞。
4. **P2 批量**：每批保持一个主题，避免大杂烩。
5. **提案裁决后**：再更新 `design/60`、`design/65`、Mini README 与 `deploy/README`；本 PR 不执行这些修改。

## 待用户裁决

1. gateway 镜像是否补 arm64。
2. 是否需要 `pg_search`/BM25。
3. PG 支持矩阵如何声明（Mini 18、Compose 16、CI 17、原生 e2e 17.12）。
4. Mini Compose 是否支持 Vault。
