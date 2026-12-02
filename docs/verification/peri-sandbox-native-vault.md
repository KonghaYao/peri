# Rust Vault 验收

基线为 #660 的 `cdde77b1e`。它已纳入普通 Sandbox v1 和裸机 Mini。

| 场景 | 本地结果 |
| --- | --- |
| Sandbox 回归 | 239 项通过（`cargo test -p peri-sandbox --lib` 221 + 集成 18）。单机及双执行端实际 MCP Bash 读回、重启和退役通过。 |
| 私有路由 | Rust 路由测试通过鉴权、预留、计划核对、一次性许可、启动重放、停止未确认、重新 fence 与退役。测试替身提供 scope 和 worker 回执。 |
| 凭据交接 | 使用真实 SRT 源读取器验证从 `PVF1` 到继承 pipe 上的 `SRTS1`。通过了占位符、两个请求头、精确主机、响应保护配置和多余帧拒绝检查。 |
| 二进制启动门控 | 普通 TCP 无 Vault 路由。实际程序拒绝旧 HTTP、外置 SRT 和 Vault 裸跑。Unix socket 创建失败时拒绝启动且未写入新 Vault 预留日志。 |
| Swarm | 完整构建和 `--no-default-features` 的 Mini 编译通过。Vault 握手使用 Rust SRT 版本和构建指纹。 |
| 部署 | Compose YAML 和 shell 语法检查通过。普通与 Vault 镜像目标均使用 Rust 二进制。 |

当前执行环境拒绝创建 Unix socket。真实同 UID UDS、委派 cgroup v2 全组回收、TLS 请求响应以及带 PG 的 OpenAI SDK 全链路须在部署宿主验收。对已有 Vault 状态移交时须核对原 cgroup 归属和同一工作区目录。

[Rust Vault 设计](../design/68-sandbox-vault-runtime.md) · [普通 Sandbox v1 验收](peri-sandbox-native-v1.md)
