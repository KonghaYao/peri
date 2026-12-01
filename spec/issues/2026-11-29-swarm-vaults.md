# Peri Swarm Vaults 实施跟踪

状态：实施进行中（2026-11-29 批准 DDL 与推荐默认），未部署、未验收。

设计：[vaults-design-2026-11-29.md](../../.peri/plans/vaults-design-2026-11-29.md)（提案基线 `e8669a319`）

批准依据：用户在协调者列出 `§10` 六项决策与推荐默认后，以「完成实现」指令要求按设计施工；DDL 批准范围即本文件所载 SQL，任何列的增删改须重新确认。

## 已批准范围

- 新增 `swarm_vaults`、`swarm_vault_credentials`、`swarm_session_vault_mounts` 三表与索引 `swarm_vault_credentials_by_vault`。
- `SWARM_STATE_SCHEMA_VERSION` `1→2`；迁移与版本更新在同一 `pg_advisory_xact_lock` 事务内；不改既有 6 表列/语义；contract 保持 `peri.swarm.postgres/v1`。
- v2 已提交后不支持在线降级；回退只能靠成对备份 + 对应主密钥恢复。
- 主密钥：`PERI_SWARM_VAULT_KEY_ENV` 指定变量名，默认 `PERI_SWARM_VAULT_KEY`；离线 `vault-rekey` 原子换钥；缺失/错配 fail-closed。
- 传输：同宿主私有 AF_UNIX（0600）+ SRT `tlsTerminate` / env mask，固定 patch 版本；不使用现有明文 TCP 桥承载秘密。
- 首版 auth：仅 `environment_variable`；`static_bearer` / `mcp_oauth` 固定 422；Dashboard 只读。
- 删除语义：持久 snapshot，DELETE 不终止已受理工作，阻断下一次新输入/启动；硬删除。
- 平台：Linux Compose 必验，macOS 实测后启用；dogfood 用两个不复用 persona。

```sql
CREATE TABLE swarm_vaults (
    id          TEXT COLLATE "C" PRIMARY KEY,
    created_at  BIGINT NOT NULL CHECK (created_at >= 0),
    name        TEXT CHECK (name IS NULL OR octet_length(name) BETWEEN 1 AND 256),
    metadata    JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(metadata) = 'object')
);

CREATE TABLE swarm_vault_credentials (
    id              TEXT COLLATE "C" PRIMARY KEY,
    vault_id        TEXT COLLATE "C" NOT NULL REFERENCES swarm_vaults(id) ON DELETE CASCADE,
    created_at      BIGINT NOT NULL CHECK (created_at >= 0),
    updated_at      BIGINT NOT NULL CHECK (updated_at >= created_at),
    name            TEXT NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 256),
    metadata        JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(metadata) = 'object'),
    auth_type       TEXT NOT NULL CHECK (auth_type = 'environment_variable'),
    secret_name     TEXT COLLATE "C" NOT NULL CHECK (secret_name ~ '^[A-Za-z_][A-Za-z0-9_]{0,127}$'),
    networking_type TEXT NOT NULL CHECK (networking_type IN ('limited', 'unrestricted')),
    allowed_hosts   TEXT[] NOT NULL DEFAULT ARRAY[]::TEXT[],
    secret_revision BIGINT NOT NULL DEFAULT 1 CHECK (secret_revision >= 1),
    crypto_version  SMALLINT NOT NULL DEFAULT 1 CHECK (crypto_version = 1),
    key_id          TEXT COLLATE "C" NOT NULL CHECK (key_id ~ '^[0-9a-f]{32}$'),
    nonce           BYTEA NOT NULL CHECK (octet_length(nonce) = 12),
    ciphertext      BYTEA NOT NULL CHECK (octet_length(ciphertext) BETWEEN 17 AND 8208),
    CHECK (array_position(allowed_hosts, NULL) IS NULL),
    CHECK ((networking_type = 'limited' AND cardinality(allowed_hosts) BETWEEN 1 AND 16)
        OR (networking_type = 'unrestricted' AND cardinality(allowed_hosts) = 0))
);

CREATE INDEX swarm_vault_credentials_by_vault
    ON swarm_vault_credentials (vault_id, id);

CREATE TABLE swarm_session_vault_mounts (
    logical_id      TEXT PRIMARY KEY REFERENCES swarm_sessions(logical_id) ON DELETE CASCADE,
    generation      BIGINT NOT NULL CHECK (generation >= 1),
    vault_ids       TEXT[] NOT NULL DEFAULT ARRAY[]::TEXT[],
    allowed_domains TEXT[],
    crypto_version  SMALLINT,
    key_id          TEXT COLLATE "C",
    nonce           BYTEA,
    ciphertext      BYTEA,
    CHECK (cardinality(vault_ids) <= 16 AND array_position(vault_ids, NULL) IS NULL),
    CHECK (allowed_domains IS NULL OR
           (cardinality(allowed_domains) BETWEEN 1 AND 32 AND array_position(allowed_domains, NULL) IS NULL)),
    CHECK ((cardinality(vault_ids) = 0 AND crypto_version IS NULL
            AND key_id IS NULL AND nonce IS NULL AND ciphertext IS NULL)
        OR (cardinality(vault_ids) > 0 AND crypto_version IS NOT NULL AND crypto_version = 1
            AND key_id IS NOT NULL AND key_id ~ '^[0-9a-f]{32}$'
            AND nonce IS NOT NULL AND octet_length(nonce) = 12
            AND ciphertext IS NOT NULL AND octet_length(ciphertext) BETWEEN 17 AND 524304))
);
```

## 阶段 1 本地验证

基线 `e8669a319`，验证对象为未提交工作树。使用 macOS 和隔离 PostgreSQL 17.12（仅 Unix socket），会话库与状态库分开。以下命令均退出 0；测试计数有重叠，不相加。

| 命令 | 实际结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib vaults` | 25 通过；含 AEAD/AAD golden vectors、双连接 v1→v2 和两表启动 key 校验。 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib store` | 112 通过、22 ignored；含迁移回滚、schema 漂移、双池异 key 首写、双表原子重封、坏 tag 回滚和反向换钥。 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib -- --ignored store::postgres --test-threads=2` | 单独执行上述 22 个 ignored PostgreSQL 合同用例，全部通过。 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it -- --ignored state_store --test-threads=1` | 4 通过；核验两库职责分离和连接失败时不降级。 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it state_store_vaults_test::binary_rejects_mismatched_startup_and_rekeys_with_only_the_state_store -- --exact` | 1 通过；真实进程拒绝错配启动，仅配状态库也能完成离线换钥。 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib bootstrap_does_not_let_rivet_use_the_vault_key_variable` | 1 通过；校验配置层不把主密钥目标当作 Rivet 配置。 |
| `./scripts/cargo-rmcp-patched.sh check --locked -p peri-swarm --all-targets` | 全目标编译检查通过，不等于执行所有目标的测试。 |

## A2 私有桥与 workspace 接线（未完成）

基线 `e8669a319`，macOS 未提交工作树；未启动 Vault Compose，也未连接隔离 PostgreSQL。

- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib sandbox::vault` 退出 0，8 通过（6 个本机 AF_UNIX 协议夹具、2 个 PVF1 帧用例）；覆盖原操作回读、共享许可单次提交和目标 fence 停止记录，不是 Rust → Bun → SRT 实栈验收。
- `./scripts/cargo-rmcp-patched.sh test --locked -p peri-acp -p peri-middlewares --lib -- --quiet` 退出 0：ACP 1664 通过、2 ignored；middlewares 2104 通过、2 ignored。这是接线后的一般回归，不代替可信 workspace 的定向行为验收。
- sandbox 目录 `bun run check`、`bun run test:vault`、`bun run test:swarm` 均退出 0；Vault 79 个用例和 Bun UDS 检查通过，普通 Swarm 47 个用例通过。已登记的同 operation `prepare` 只回状态，`reserve` 重放不推进代；这不覆盖淘汰后的操作 ID。
- **发布阻塞**：Bun 的操作表满 512 条会淘汰终态。同一 boot/epoch 中，其他前置条件匹配时，已淘汰的 operation 仍可能被当作首次 `prepare`。需要明确何时停止接受旧 ID、状态保留多久，以及容量满时如何失败或安全滚动；不能继续淘汰并把未知 ID 当新授权。
- 关停重试已保留未完成的 reader 和 ACP host 句柄；构造失败后的 ACP 排空 owner 仍需接回 Session actor。Bun fence 不是 ACP 停止证据；当前未证明故障时不会开放下一代。
- Bootstrap 尚未接通私有桥；TLS/限流、两份 Compose overlay、当前 run 的可信 workspace 行为、隔离 DB、真实 Linux/macOS Vault provider 与 smoke 均未验收。不得启用生产入口。

## A2′ 本地差量与阻塞（未交付）

基线 `e8669a319`，验证对象为 macOS 未提交工作树；没有启用生产私有桥、启动 Compose 或连接隔离 PostgreSQL。A2 的待裁决项已确定：同一 `bootId` 的已用 `operationId`（含终态）占用 512 条预算，不淘汰、不复用；只有显式对账确认全部终态才可换代。专用 fence/close 只有在 sandbox 和 ACP 均确认停止后才算成功；未确认不得推进挂载代或启动新 run。

| 命令 | 本轮实际结果 |
| --- | --- |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` | 退出 0，562 通过；22 个 PostgreSQL 用例未运行。 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it session_vaults` | 退出 0，11 通过；使用内存 store 和严格桥接夹具。 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it http_vaults` | 退出 0，13 通过。 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it http_contract` | 退出 0，36 通过。 |
| `./scripts/cargo-rmcp-patched.sh test --locked -p peri-acp -p peri-middlewares --lib` | 退出 101，编译期磁盘空间不足，未执行用例。 |
| `./scripts/cargo-rmcp-patched.sh check --locked --workspace --all-targets` | 退出 101，磁盘空间不足。 |
| `cd npm-packages/peri-sandbox && bun run check && bun run test:vault && bun run test:swarm` | 退出 0，Vault 80 通过，Bun UDS 检查通过，普通 Swarm 47 通过。 |

- Bun 用例覆盖满表后的三类新操作拒绝、旧操作仍可查且不重签或重启、活跃 run/未终态操作阻断显式换代，以及换代后预留记录的 `generation` 不变。Bun 的对账只证明 sandbox 侧；重启新建的内存表不能证明上一周期已收尾。
- Rust 原 owner 能保留构造中或待关停的 ACP 句柄，但当前注册表只在进程内共享。Rivet sleep/destroy 的现有路径不能把旧副本 ACP 已停止的证据交给接手者，hook 返回错误也不能阻止回收。生产 Session actor 仍未接私有桥，未以 Bun 回包、ACP abort 或不存在本地句柄代替双重确认。
- 仍需验证跨 owner 双重停止、异常 boot 恢复、关停与状态回包均丢失后的原 root 恢复、可信 workspace readiness 与重连。公开写入 TLS、真实 provider 和部署 smoke 仍属后续门禁。
- 停用及满表恢复的边界见 [Swarm 运维说明](../../peri-swarm/README.md#vault-专用会话停用与满表恢复尚未开放)；当前不能把 Bun 对账当作可单独使用的生产恢复入口。

## A2″ 停止证明与生产入口（本地门禁通过，实栈未验收）

基线 `e8669a319`，验证对象为 macOS 未提交工作树。生产 Bootstrap 已接专用 UDS 私桥：显式启用时先取 writer 锁、核验 provider、旧 boot 终止证明和固定 SRT 指纹，再开数据库；未启用时不装配私桥或 Vault TLS，普通 TCP 桥不变。这里的“已接线”不代表已部署或验收。

- D3：ACP 停止确认限于原 actor 实例；退役后即使同进程或原实例曾完成 fence，新实例也不继承确认。未确认不得开 run、变更挂载或提交下一代。显式 `vault-drain` 要求先由运维核实原 owner 和 ACP 已退出，再在排除合规 writer 的锁内确认 Bun 已无存活操作、持久化并回读 turn 终态，才可恢复原 root、workspace 和挂载代。锁不能代替对不合规 writer 的退出核验。见 [Swarm 运维说明](../../peri-swarm/README.md#vault-专用会话停用与满表恢复尚未开放)。
- D4：首次受理前保留范围身份和预留日志；缺失任一份、范围不符或任一旧 sandbox 未确认停止，都不开放 Vault。新 boot 的空表不是证明；同 boot 的 512 条登记预算不变。Linux 委派 cgroup v2 是当前实现的证明路径；macOS 普通进程组、systemd 或无可信范围时禁用 Vault，不影响普通 sandbox。

| 命令 | 本轮实际结果 |
| --- | --- |
| `CARGO_INCREMENTAL=0 ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --lib` | 退出 0，测试运行器报 567 通过、22 个既有 PostgreSQL 用例忽略；另有 5 个计入通过的 Vault PostgreSQL 用例因缺 `PERI_TEST_POSTGRES_URL` 提前返回，不计 DB 覆盖。 |
| `CARGO_INCREMENTAL=0 ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it session_vaults` | 退出 0，16 通过；使用内存 store 和严格桥接夹具。 |
| `CARGO_INCREMENTAL=0 ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it http_vaults` | 退出 0，13 通过。 |
| `CARGO_INCREMENTAL=0 ./scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --test it http_contract` | 退出 0，36 通过。 |
| `CARGO_INCREMENTAL=0 ./scripts/cargo-rmcp-patched.sh test --locked -p peri-acp -p peri-middlewares --lib`（真实 Node v24.18.0 的 `bin` 放在 `PATH` 首位） | 退出 0，ACP 1664 通过、2 忽略；middlewares 2104 通过、2 忽略。默认 `PATH` 初跑退出 101，ACP 的 wire fixture 通道关闭，未运行 middlewares；未改测试。 |
| `CARGO_INCREMENTAL=0 ./scripts/cargo-rmcp-patched.sh check --locked --workspace --all-targets` | 退出 0，只证明编译；开跑前可用空间为 18 GiB。 |
| `cd npm-packages/peri-sandbox && bun run check && bun run test:vault && bun run test:swarm` | 退出 0，类型检查通过；Vault 82、普通 Swarm 47 通过；Bun UDS 检查通过并验证本机 macOS 不开放 Vault。 |

- `binary_gateway_and_offline_drain_keep_vault_owner_boundaries` 未运行（环境跳过）：未提供两个隔离 PostgreSQL 库和隔离 Rivet。该用例即使通过，provider scope 与 SRT 子进程仍是替身；未使用部署资源补测。
- 真实 Linux Compose/provider 与出站、部署 NGINX/TLS、可信 workspace readiness/reconnect、关停和状态回包均丢失后的原 root 恢复、macOS 正向均无本轮实栈证据。生产 Vault 开关保持关闭。

## §5.1 部署接线（仅静态验收）

基线 `e8669a319`，验证对象为 macOS 未提交工作树。Compose v5.5.0 在独立环境中对基础配置、[Vaults overlay](../../deploy/docker-compose.vaults.yml)、叠加[隔离验收 overlay](../../deploy/docker-compose.vaults-test.yml) 三种组合执行 `config --quiet`，均退出 0。使用 `--env-file /dev/null`、占位变量、镜像标签及 TLS/settings 路径，未读取部署环境文件或真实材料。

- 合并模型断言覆盖无副本直连端口、HTTPS 健康探针、两个服务的同路径私有卷（Swarm 只读）、TLS 文件挂载、密钥变量透传与验收项目隔离；默认 Compose 和 nginx 配置未修改。
- 启动脚本通过 `sh -n` 和模拟 SAN/开关测试。未构建镜像、未运行 `nginx -t`、未启动容器或执行 DDL；挂载权限的真实连接、两跳 TLS 握手、SSE 与故障日志边界仍需隔离实栈验证。

## 验收缺口

- 换钥对账在隔离库验证了已提交、未应用、混合和空集合；未注入真实 COMMIT 回包丢失。未演练成对备份恢复、旧二进制拒 v2、PostgreSQL 16 或全子进程环境隔离。
- Vault HTTP 契约、会话装配和 UDS/SRT 注入不在阶段 1，未交付、未验收。
- Linux Compose 下 Bun/bwrap FD、CA 私钥可见性、双副本 UDS、TLS 入口均为未实测门禁。
- 未做真实出站请求验证；没有捕获输出值不算成功。
- 功能目录 `F-SWARM-023..026` 与验收映射待登记。
- Dogfood 未开始。

## 边界

- 不含 `static_bearer` / `mcp_oauth`、环境资源级挂载、归档、在线 key ring、跨主机多副本。
- 不改 Peri 会话 SQLite 库；不改既有 `swarm_bindings` 归属语义。
- 不把秘密放进模型上下文、tool args、普通 MCP headers 或日志。
