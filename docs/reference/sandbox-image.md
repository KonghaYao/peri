# Sandbox 镜像

`peri-sandbox` 可直接作为 Linux 或 macOS 二进制启动。容器镜像为该二进制提供 Linux 宿主工具。普通 v1、执行 worker 和同机 Vault 均由 Rust 实现。

## 容器启动

公开发布面是 **mise 可安装的 GitHub Release 二进制**（`.github/workflows/peri-sandbox.yml`），不是 GHCR。
安装：`mise use -g 'github:KonghaYao/peri[matching=peri-sandbox-,version_prefix=peri-sandbox-v]@<ver>'`（见 `peri-sandbox-service/README.md`）。
本地或 Compose 仍可用 Dockerfile target `peri-sandbox` 自建镜像：

```bash
docker build -f deploy/images/Dockerfile --target peri-sandbox -t peri-sandbox:local .
docker run --rm --env-file sandbox.env \
  --security-opt seccomp=unconfined --security-opt systempaths=unconfined \
  -p 127.0.0.1:8081:8081 \
  -v peri-sandbox-data:/var/lib/peri-sandbox peri-sandbox:local
```

`sandbox.env` 提供非空 `PERI_SWARM_BUN_TOKEN`、`PERI_SWARM_BUN_BIND=0.0.0.0:8081`、`PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK=1` 和 `PERI_SANDBOX_PUBLIC_BASE_URL=http://127.0.0.1:8081`。两个 security-opt 允许容器内的 SRT 使用 bwrap 所需的 namespace 和 procfs。普通 Sandbox 数据保存在卷的 `s` 目录。

健康检查使用 `GET /healthz`。调用方使用带 Bearer 的 [Sandbox v1](../design/peri-sandbox-v1.openapi.yaml) 预留、启停及访问 Workspace MCP。裸机默认使用内嵌 SRT，显式 `--disabled-srt` 仅用于普通工作区。

Vault 镜像 target 为 `peri-sandbox-vaults`。Vault 需要同 UID 私有 socket、独立状态根、私有 CA tmpfs 和宿主委派的 cgroup v2。[Vault 运行时](../design/68-sandbox-vault-runtime.md) · [裸机 Mini](../../deploy/peri-swarm-mini/README.md)
