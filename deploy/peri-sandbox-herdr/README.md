# peri-sandbox + herdr-compose（多机执行池）

[KonghaYao/herdr-compose](https://github.com/KonghaYao/herdr-compose) 负责：登记机器、SSH、远端起 `peri-sandbox`、端口转发到主控 loopback。  
主控 `peri-sandbox` 只读 loopback `NODES_FILE` 做放置与统一 Sandbox v1 门面，**不**做 SSH。  
`peri-swarm` 只连一个出口：`PERI_SWARM_SANDBOX_BASE_URL=http://127.0.0.1:8081`。

勿安装 PyPI `ropali/herdr-compose`（布局工具，无关）。

## 拓扑

```
peri-swarm → http://127.0.0.1:8081  (主控门面)
               → 127.0.0.1:18081  (compose ← box-a:8081)
               → 127.0.0.1:18082  (compose ← box-b:8081)
```

## 步骤

1. 编辑 `herdr-compose.yml`：真实 `ssh`、**绝对路径** `command`（如 `/opt/peri/bin/peri-sandbox`；裸 `peri-sandbox` 无 artifacts 时 compose 校验失败）、worker token / 状态根。
2. 主控安装 Herdr Core（`hc`）与 herdr-compose（`mise use -g github:KonghaYao/herdr-compose`）。
3. 启动转发：

```bash
herdr-compose -f herdr-compose.yml up
curl -fsS http://127.0.0.1:18081/healthz
curl -fsS http://127.0.0.1:18082/healthz
```

4. 生成主控清单（无 SSH 字段）：

```bash
python3 generate-nodes-file.py herdr-compose.yml > nodes.generated.yml
# 或：peri-sandbox compose-nodes -f herdr-compose.yml > nodes.generated.yml
```

5. 起主控门面：

```bash
export BOX_A_TOKEN='replace-worker-a-token'   # 与远端 PERI_SWARM_BUN_TOKEN 一致
export BOX_B_TOKEN='replace-worker-b-token'
export PERI_SWARM_BUN_TOKEN='<controller-shared>'  # ≠ 执行端
export PERI_SANDBOX_NODES_FILE="$PWD/nodes.generated.yml"
export PERI_SWARM_SANDBOXES_ROOT="$HOME/.peri-swarm/sandboxes-controller"
peri-sandbox serve
```

6. Swarm：

```bash
export PERI_SWARM_SANDBOX_BASE_URL=http://127.0.0.1:8081
# 与主控共用 PERI_SWARM_BUN_TOKEN
```

运维：`herdr-compose -f herdr-compose.yml ps` / `down`。

`token_env`：`box-a` → `BOX_A_TOKEN`（非字母数字 → `_`，大写，后缀 `_TOKEN`）。

## 无 Herdr 本地模拟

```bash
# Prefer a built binary, or the published Linux asset (check uname -m):
#   peri-sandbox-v0.2.0 / peri-sandbox-linux-x86_64.tar.gz  or …-aarch64.tar.gz
export PERI_SANDBOX_BIN=/path/to/peri-sandbox
./simulate-local-multi-port.sh
```

本机起两个执行端（18081 / 18082）+ 主控 8081，用同一生成器写 `NODES_FILE`，再 curl 主控 `/healthz`（即 `PERI_SWARM_SANDBOX_BASE_URL`）。不需要 `hc` / SSH。绑定地址用环境变量 `PERI_SWARM_BUN_BIND`（无 `--bind` 旗标）；沙箱根需 `0700`（脚本已处理）。

## 保留与外移

| 保留 | 外移给 herdr-compose |
| --- | --- |
| `cluster.rs` 放置 / 序号 / v1 代理；sticky 执行端不可达时 fail-close（退役，不迁移） | SSH、进程启停、端口转发 |
| 执行端 HTTP、本地根、Vault | 手写 Herdr 转发运维 |
| Swarm 单一 BASE_URL | — |

`generate-nodes-file.py` 与 `peri-sandbox compose-nodes` 必须同规则；有二进制时优先
`compose-nodes`。
