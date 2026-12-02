# Swarm Agents / Environment Templates / Automations 实施跟踪

状态：本机实现（工作树未提交）；未部署、未验收。基线 `bc2d33cf7`，分支
`feat/swarm-agents-automations-templates`；Saved Agent 会话切片 C1/C2 的基线为
`7db67d569`/`2e5089df0`（分支 `feat/swarm-agent-sessions`，PR #661），C3 以未提交
工作树实现，状态库 v4 已合入该分支。

设计：`.peri/plans/swarm-agents-automations-templates.md`（本计划为唯一设计契约，含批准
DDL 与 422 矩阵）。本文件只记录实施进度、真实命令结果与缺口，不替代设计或源码。

批准依据：用户授权 Rust + PostgreSQL 实现与 `SWARM_STATE_SCHEMA_VERSION` 2→3；批准范围
即本文件 `## 已批准 DDL` 的四表与五个索引。迁移必须 additive、fail-closed，版本更新与
DDL 在同一把 advisory lock 事务内；不修改既有 6+3 表列/语义，contract 仍
`peri.swarm.postgres/v1`。

## 已批准范围

- 新增 `swarm_agents`、`swarm_environment_templates`、`swarm_automations`、
  `swarm_automation_invocations` 四表与 5 个索引；v1→3、v2→3 各用一次 UPDATE 登记
  版本 3。v3 已提交后不支持在线降级。
- 新增 `/v1/agents`、`/v1/agents/{agent_id}`、`/v1/agents/environments/templates`、
  `/v1/agents/environments/templates/{id}`、`/v1/agents/automations`、
  `/v1/agents/automations/{id}`、`.../pause`、`.../resume`、`.../invocations`、
  `.../invocations/{invocation_id}`；认证、contract header 与 405 JSON 信封沿用既有面。
- Agents：CRUD 接受官方全部字段并按 resolved 形状回显；只有自动化应用时才把不可兑现的
  非默认值显式 422（`multi_agent.enabled`、`reasoning`、`service_tier`、`text`、
  `compaction.async`、`experimental.time_awareness`、非 MCP 工具与 MCP 不可兑现项）。
  被 automation 引用时删除 409 `agent_in_use`。
- Environment Templates：安全元数据可存可回；`env`、`setup_commands`、`files`、
  `plugins`、inline `skills` 非空 422；`blocked_domains` 可存但永不返回；引用仍 422。
- Automations：periodic（严格 5 字段 cron + IANA 时区）与 once（未来 `run_at`）；
  `new_session`/`existing_session` target；pause/resume/delete/手动 invocation；进程内调度
  使用 `FOR UPDATE SKIP LOCKED` + occurrence 唯一 + lease/attempts + 确定性投递身份。
- 功能开关 `PERI_SWARM_AUTOMATIONS_ENABLED` 默认 `true`；关闭时 automation 路由
  `503 automations_disabled`（先于 body 解析）且不启动调度任务。
- 不在范围：官方 artifacts/traces/files/models/responses/embeddings；`sessions.create`
  的嵌套 `agent.agent_id` 别名（顶层 `agent_id` 已在 C2 支持）；模板应用；
  `Idempotency-Key` 重放。

## 已批准 DDL

实现文件：`peri-swarm/src/store/postgres/swarm_v3_schema.sql`。

```sql
CREATE TABLE swarm_agents (
    id           TEXT COLLATE "C" PRIMARY KEY,
    created_at   BIGINT NOT NULL CHECK (created_at >= 0),
    updated_at   BIGINT NOT NULL CHECK (updated_at >= created_at),
    name         TEXT CHECK (name IS NULL OR octet_length(name) BETWEEN 1 AND 256),
    model        TEXT NOT NULL CHECK (octet_length(model) BETWEEN 1 AND 256),
    instructions TEXT CHECK (instructions IS NULL OR octet_length(instructions) <= 65536),
    metadata     JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(metadata) = 'object'),
    multi_agent  JSONB NOT NULL CHECK (jsonb_typeof(multi_agent) = 'object'),
    reasoning    JSONB NOT NULL CHECK (jsonb_typeof(reasoning) = 'object'),
    service_tier TEXT NOT NULL DEFAULT 'auto'
        CHECK (service_tier IN ('auto','default','flex','priority','fast','ultrafast')),
    text         JSONB NOT NULL CHECK (jsonb_typeof(text) = 'object'),
    tools        JSONB NOT NULL DEFAULT '[]'::jsonb
        CHECK (jsonb_typeof(tools) = 'array' AND pg_column_size(tools) <= 4194304),
    compaction   JSONB NOT NULL CHECK (jsonb_typeof(compaction) = 'object'),
    experimental JSONB NOT NULL CHECK (jsonb_typeof(experimental) = 'object')
);

CREATE TABLE swarm_environment_templates (
    id                     TEXT COLLATE "C" PRIMARY KEY,
    created_at             BIGINT NOT NULL CHECK (created_at >= 0),
    updated_at             BIGINT NOT NULL CHECK (updated_at >= created_at),
    name                   TEXT CHECK (name IS NULL OR octet_length(name) BETWEEN 1 AND 256),
    capability_directories JSONB NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(capability_directories) = 'array'),
    desktop                JSONB CHECK (desktop IS NULL OR jsonb_typeof(desktop) = 'object'),
    network                JSONB NOT NULL CHECK (jsonb_typeof(network) = 'object'),
    packages               JSONB NOT NULL CHECK (jsonb_typeof(packages) = 'object'),
    skills                 JSONB NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(skills) = 'array')
);

CREATE TABLE swarm_automations (
    id                TEXT COLLATE "C" PRIMARY KEY,
    created_at        BIGINT NOT NULL CHECK (created_at >= 0),
    name              TEXT NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 256),
    type              TEXT NOT NULL CHECK (type IN ('once','periodic')),
    status            TEXT NOT NULL CHECK (status IN ('active','paused','completed')),
    pause_reason      TEXT CHECK (pause_reason IS NULL OR pause_reason = 'target_session_failed'),
    created_by        JSONB NOT NULL CHECK (jsonb_typeof(created_by) = 'object'
                        AND created_by->>'type' IN ('developer','agent')),
    metadata          JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(metadata) = 'object'),
    expression        TEXT,
    timezone          TEXT,
    run_at            BIGINT CHECK (run_at IS NULL OR run_at >= 0),
    next_run_at       BIGINT CHECK (next_run_at IS NULL OR next_run_at >= 0),
    target_json       JSONB NOT NULL CHECK (jsonb_typeof(target_json) = 'object'
                        AND target_json->>'type' IN ('new_session','existing_session')),
    target_agent_id   TEXT REFERENCES swarm_agents(id) ON DELETE RESTRICT,
    target_session_id TEXT,
    CHECK ((type = 'periodic' AND expression IS NOT NULL AND timezone IS NOT NULL AND run_at IS NULL)
        OR (type = 'once' AND run_at IS NOT NULL AND expression IS NULL AND timezone IS NULL)),
    CHECK ((status = 'active' AND next_run_at IS NOT NULL)
        OR (status IN ('paused','completed') AND next_run_at IS NULL)),
    CHECK (type = 'once' OR status <> 'completed'),
    CHECK (pause_reason IS NULL OR status = 'paused'),
    CHECK (target_agent_id IS NOT DISTINCT FROM (target_json->>'agent_id')),
    CHECK (target_session_id IS NOT DISTINCT FROM (target_json->>'session_id'))
);

CREATE INDEX swarm_automations_due ON swarm_automations (next_run_at, id)
    WHERE status = 'active' AND next_run_at IS NOT NULL;
CREATE INDEX swarm_automations_by_target_session ON swarm_automations (target_session_id, id)
    WHERE target_session_id IS NOT NULL;
CREATE INDEX swarm_automations_by_target_agent ON swarm_automations (target_agent_id, id)
    WHERE target_agent_id IS NOT NULL;

CREATE TABLE swarm_automation_invocations (
    automation_id  TEXT COLLATE "C" NOT NULL REFERENCES swarm_automations(id) ON DELETE CASCADE,
    id             TEXT COLLATE "C" NOT NULL,
    created_at     BIGINT NOT NULL CHECK (created_at >= 0),
    scheduled_at   BIGINT CHECK (scheduled_at IS NULL OR scheduled_at >= 0),
    status         TEXT NOT NULL CHECK (status IN ('queued','completed','failed','skipped')),
    source_json    JSONB NOT NULL CHECK (jsonb_typeof(source_json) = 'object'),
    session_id     TEXT,
    error_json     JSONB CHECK (error_json IS NULL OR jsonb_typeof(error_json) = 'object'),
    skip_reason    TEXT CHECK (skip_reason IS NULL OR skip_reason = 'pending_delivery'),
    claimed_by     TEXT,
    lease_expires_at BIGINT,
    attempts       INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    finished_at    BIGINT,
    PRIMARY KEY (automation_id, id),
    CHECK ((claimed_by IS NULL) = (lease_expires_at IS NULL)),
    CHECK (status = 'queued' OR (claimed_by IS NULL AND lease_expires_at IS NULL)),
    CHECK (skip_reason IS NULL OR status = 'skipped'),
    CHECK (error_json IS NULL OR status = 'failed')
);

CREATE UNIQUE INDEX swarm_automation_invocations_occurrence
    ON swarm_automation_invocations (automation_id, scheduled_at)
    WHERE scheduled_at IS NOT NULL;
CREATE INDEX swarm_automation_invocations_queue
    ON swarm_automation_invocations (created_at, id)
    WHERE status = 'queued';
```

## 实现位置

- domain：`domain/{agents,environment_template,automation,resource_id,patch,page}.rs` 及
  `*_test.rs`。
- store：`store/{agents,templates,automations}.rs`；`store/memory_v3.rs` 与测试；
  `store/postgres/{swarm_v3_schema.rs,swarm_v3_schema.sql,agents.rs,templates.rs,automations.rs,automations_test.rs}`；
  `schema.rs` 的 `SchemaEpoch`、v1/v2→3 迁移与索引校验。
- HTTP：`http/{agents,templates,automations}.rs` 与
  `{agent,template,automation}_request.rs`；`http/mod.rs` 路由、405 fallback 与
  `AppState::with_registry`。
- service：`service/{agents,templates,automations,automation_agent}.rs`；调度器
  `scheduler/{mod,cron,delivery,wiring}.rs` 与 `{cron,delivery}_test.rs`。
- 配置：`config_automations.rs` 与 `config.rs` 的 `SwarmConfig.automations`；
  `bootstrap.rs` 只做 service/store 共享、registry 接线、scheduler spawn/drain。
- 未新增 `SwarmService` 方法；调度只调用 `create_session(defer_initial_turn)`、
  `accept_input` 与 `run_pending_turn`。`AutomationStore` 增加
  `list_due_automations(now, limit)`（计划 §2.4 的 trait 草图未列，调度扫描需要）。
- `Cargo.toml` 新增 `croner = "4"`、`chrono-tz = "0.10"`，复用 lock 中 4.0.1/0.10.4；
  未改 rmcp 条目。
- `tests/it/http_vaults_test.rs` 的 harness 补 registry：动态 `/v1/agents/{agent_id}`
  使 `/v1/agents/vaults` 变成未知 agent；生产行为仍是 `404 unknown_agent`，原断言意图
  不变。

## 已执行的检查（实际结果）

| 命令 | 结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh fmt --check` | exit 0 |
| `./scripts/cargo-rmcp-patched.sh clippy --locked -p peri-swarm --all-targets -- -D warnings` | exit 0 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm` | lib `668 passed / 26 ignored`；it `258 passed / 8 ignored`；`0 failed` |
| `... test --lib scheduler` | `28 passed` |
| `... test --lib store::memory_v3` | `12 passed` |
| `... test --test it http_agents` / `http_templates` | `12 passed` / `9 passed` |
| `... test --test it http_automations` / `http_route_precedence` | `14 passed` / `3 passed` |
| `... test --test it http_vaults_test::methods_media_types...` | `1 passed` |
| PG `schema::tests::migration`（临时 role/db） | `7 passed`：v1→3、v2→3、并发双开、版本写失败回滚、索引修复/漂移拒绝 |
| PG `--ignored store::postgres`（临时 role/db） | `26 passed`：含 claim/CAS、occurrence 唯一、lease/attempts、级联删除 |
| 部署两库集成 it（临时 role/db） | 通过 |
| 手动启动冒烟 | 未执行：需外部 Rivet/workspace；本轮不启停容器 |
| `bash scripts/check-file-size.sh` | WP3 无法运行（`rg` 为 mise shim 且无版本）；WP4 用 mise 安装的 rg 14.1.1 运行，exit 1，67 个既有超阈值（源码 30/测试 37，含 `bootstrap.rs` 1044 行）；本次新增文件均 ≤1000 行 |
| `python3 scripts/check-feature-catalog.py` | WP4 通过（文档结构与本地链接） |
| `git diff --check` | WP4 exit 0 |

## 验收缺口

- **官方 SDK 实跑**：未对 Agents/Templates/Automations 运行真实 `openai@7.60.0` SDK；
  全部证据为本机 HTTP 契约测试。
- **真实 PostgreSQL**：已用临时 role/db（127.0.0.1:5432，`PERI_TEST_POSTGRES_URL` 临时
  设置，验后丢弃，未改动部署库）执行：`schema::tests::migration` 7 passed（v1→3、v2→3、
  并发双开、版本写失败回滚、索引修复/漂移拒绝）；`--ignored store::postgres` 26 passed
  （claim/CAS、occurrence 唯一、lease、attempts、级联删除）；部署两库集成 it 通过。
  未验证：多副本并发 claim 竞争；版本 UPDATE 次数未单独断言（不推断）。
- **SIGTERM**：未在真实进程验证 cancel → drain（10s 宽限）→ scheduler 停止；未验证停机
  跨过 `next_run_at` 的补发。
- **`Idempotency-Key`**：所有新 create 接受该头但不重放；同一键重试会再建资源，不得声称
  幂等。
- **Saved Agent 会话（C2/C3）**：顶层 `agent_id`、inline 覆盖、同 logical ID
  attach/`409 identity_conflict`、`agent_id` 精确过滤与 POST update 已在本机实现；
  automation `new_session` 的 saved target 也已改为同一 `SavedAgentSelection`：scheduler
  不再装配 Agents 端口，首次投递由 create owner 读 live 并冻结快照，同一 invocation
  重试 attach 已存快照（无第二会话行/初始 user item），下一 invocation 读编辑后的定义。
  验证为本机单元/HTTP/memory service 契约（`scheduler::tests::saved` 8 项、
  `http_automations_test::saved_agent` 3 项）。新增双库 host 级 C3 用例已注册并编译，
  但本机没有两个隔离 PostgreSQL DSN，标记 **NOT_RUN**。未跑官方 SDK、真实 Rivet
  engine 或生产 PostgreSQL 迁移。嵌套 `agent.agent_id`/`agent.id`/`agent.name` 仍按
  用户决策 `400 unknown_field`（不是创建/更新字段）。
- **模板不应用**：模板是声明式注册表；`environments.create` 与 automation target 的
  `environment_template_id` 仍 422；session create 的该字段仍是既有 `400 unknown_field`
  缺口。
- **target failure 观察滞后**：目标会话不存在/失败/停止只在投递时检测，没有后台
  watcher；自动化暂停最多滞后到下一次投递。
- **bootstrap 超行数**：`peri-swarm/src/bootstrap.rs` 当前 1044 行（计划记录基线 1018，
  超出计划的 ≤4 行接线预算），超过 1000 行；本轮未重构，需另立拆分任务。
- **未部署/多副本**：未构建镜像、未启动 Compose、未跑双副本 claim 竞争或真实宿主投递；
  多副本不双投只有内存/单测论证。
- **DST**：只在 `croner 4.0.1` 单测覆盖春季 gap 与秋季重复小时，未跨真实时区切换运行。

## 边界与已知差异

- 官方未文档化 Agents/Templates/Automations 的 4xx；本部署状态码（400/404/405/409/413/
  415/422/503）是契约，不是官方承诺。
- DST 采用 `croner 4.0.1` 语义，不自定义规则；停机错过的 occurrence 采用“补发一次”，
  官方未定义。
- invocation `completed` 只表示投递被会话接受，不表示 agent 工作完成。
- `AutomationStore.list_due_automations` 是调度扫描新增的窄端口方法；`SwarmService`
  与 `http/request.rs` 未改。
- WP4 未重跑运行时；其后的独立验证已重跑全量（见上）。文档变更不改变代码。

## 不做

- 不实现 artifacts/traces/files/models/responses/embeddings。
- 不实现 `Idempotency-Key` 重放、模板应用、`sessions.create` 的嵌套 `agent.agent_id`
  别名（顶层 `agent_id` 已支持）。C3 的 automation 快照投递已实现，但双库端到端证据
  仍待隔离 DSN。
- 不新增调度存储或旁路 `SwarmService` 的投递路径。
