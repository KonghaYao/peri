# Rust Vault 验收

验收基线为 #660 的 `8d9bae468`，已纳入普通 Sandbox v1、裸机 Mini 和 Rust Vault。

| 场景 | 本地结果 |
| --- | --- |
| Sandbox 回归 | 本次 Rust 单测 224 项通过。先前的 238 项回归包含单机及双执行端 MCP Bash 读回、重启和退役。 |
| 私有路由 | Rust 路由测试通过鉴权、预留、计划核对、一次性许可、启动重放、停止未确认、重新 fence 与退役。测试替身提供 scope 和 worker 回执。 |
| 凭据交接 | 使用真实 SRT 源读取器验证从 `PVF1` 到继承 pipe 上的 `SRTS1`。通过了占位符、两个请求头、精确主机、响应保护配置和多余帧拒绝检查。 |
| 二进制启动门控 | 普通 TCP 无 Vault 路由。实际程序拒绝旧 HTTP、外置 SRT 和 Vault 裸跑。Unix socket 创建失败时拒绝启动且未写入新 Vault 预留日志。 |
| Swarm | 完整构建和 `--no-default-features` 的 Mini 编译通过。Vault 握手使用 Rust SRT 版本和构建指纹。 |
| 部署 | Compose YAML 和 shell 语法检查通过。普通与 Vault 镜像目标均使用 Rust 二进制。 |
| Unkernel Debian ARM64 | 使用断网 guest、合成凭据和委派 cgroup v2。真实 UDS 握手、内嵌 SRT 启动、一次性许可、MCP Bash、工作区重启读回、fence、关闭与回收通过。关停后移除 Unix socket 和本轮 CA 目录。 |

Unkernel 验收构建对 RSA 和大整数库开启了优化。它发现了旧网络键 `ambiguousRequestTarget` 导致的 worker 启动 502。修订后由 Rust 代理在凭据占位符替换模式下拒绝歧义请求目标，普通 SRT 启动和 Vault 启停均通过。

合成 HTTPS 请求在 guest 中遇到 `CONNECT` 中止。TLS 请求响应和带 PG 的 OpenAI SDK 全链路仍待部署宿主验收。对已有 Vault 状态移交时须核对原 cgroup 归属和同一工作区目录。

[Rust Vault 设计](../design/68-sandbox-vault-runtime.md) · [普通 Sandbox v1 验收](peri-sandbox-native-v1.md)
