# Sandbox 镜像

`peri-sandbox` 可直接作为 Linux 或 macOS 二进制启动。容器镜像为该二进制提供 Linux 宿主工具。普通 v1、执行 worker 和同机 Vault 均由 Rust 实现。

## 容器启动

`peri-sandbox` 有两条发布线：

- **二进制**：`peri-sandbox-v*` tag 由 `.github/workflows/peri-sandbox.yml` 发布到 GitHub Release，供 mise 安装（linux-x86_64 / linux-aarch64 / macos-aarch64）。
- **Mini 镜像**：`agent-v*` tag 由 `.github/workflows/release-mini-image.yml` 发布 `ghcr.io/<owner>/peri-sandbox-mini` manifest list（linux/amd64 + linux/arm64）。

多架构镜像由对应平台的 native runner 构建；每个平台在打 tag 前运行真实 worker 冒烟
（`scripts/sandbox-image-smoke.sh`：PUT 201、POST start 200、`state=ready`、日志出现
`sandbox worker is ready`），任一平台失败都不会产生版本 tag。tag 规则：每次发布
`<version>`。只有 tag push 才额外发布 `latest`，且仅 sandbox 在该事件下再发布 `sha-<short>`（提交前 7 位）；手动运行仅发布版本标签。见[镜像发布工作流](../../.github/workflows/release-mini-image.yml)。

安装：`mise use -g peri-sandbox@<ver>`（需 `[tool_alias] peri-sandbox = "github:KonghaYao/peri"`，见 `peri-sandbox-service/README.md`）。
本地或 Compose 仍可用 Dockerfile target `peri-sandbox` 自建镜像：

```bash
docker build -f deploy/images/Dockerfile --target peri-sandbox -t peri-sandbox:local .
docker run --rm --env-file sandbox.env \
  --security-opt seccomp=unconfined --security-opt systempaths=unconfined \
  -p 127.0.0.1:8081:8081 \
  -v peri-sandbox-data:/var/lib/peri-sandbox peri-sandbox:local
```

`sandbox.env` 提供非空 `PERI_SWARM_BUN_TOKEN`、`PERI_SWARM_BUN_BIND=0.0.0.0:8081`、`PERI_SWARM_BUN_BIND_ALLOW_NON_LOOPBACK=1` 和 `PERI_SANDBOX_PUBLIC_BASE_URL=http://127.0.0.1:8081`。两个 security-opt 允许容器内的 SRT 使用 bwrap 所需的 namespace 和 procfs。普通 Sandbox 数据保存在卷的 `s` 目录。

在 arm64 宿主上必须原生运行，不要加 `--platform linux/amd64`：模拟层无法完成 bwrap 的 mount syscall，worker 会在 MCP 握手前退出。修改镜像后本地可用 `scripts/sandbox-image-smoke.sh peri-sandbox:local` 验证真实 worker。

健康检查使用 `GET /healthz`。调用方使用带 Bearer 的 [Sandbox v1](../design/peri-sandbox-v1.openapi.yaml) 预留、启停及访问 Workspace MCP。裸机默认使用内嵌 SRT，显式 `--disabled-srt` 仅用于普通工作区。

Vault 镜像 target 为 `peri-sandbox-vaults`。Vault 需要同 UID 私有 socket、独立状态根、私有 CA tmpfs 和宿主委派的 cgroup v2。[Vault 运行时](../design/68-sandbox-vault-runtime.md) · [裸机 Mini](../../deploy/peri-swarm-mini/README.md)
