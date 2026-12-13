# Swarm Mini 的 PGX 验证记录

2026-12-13，Linux x86_64，Debian 13。Mini 使用 [PGX（PGBoxDB 0.2.0）](../reference/swarm-mini.md#数据库选择)，Cluster 继续使用 PostgreSQL 18。两者共用 PostgreSQL 协议和 Rust 存储层。以下结果只覆盖列出的路径。

## 已验证

- 对照上游发行校验值核验 Linux amd64、Linux arm64、macOS arm64 三个归档。实际执行的是 Linux amd64 包。引擎提交为 `278a875bfe`，自报 PostgreSQL 18.6 协议兼容。
- 真实 PGBoxDB 引擎通过 59 项 Swarm 存储契约测试。范围包括同库别名拒绝、跨库锁独立、另一网关进程抢占失败、锁失效检测、并发收据、事务回滚、状态库 v4 新建和迁移。
- 使用真实网关、Sandbox 服务、PGBoxDB 引擎和本机模型桩完成两次启动。验证会话工作目录读写与终端工具、SSE、重启后续聊、托管环境文件上传与重启后逐字节下载、AskUserQuestion 应答和后续模型调用。
- 将会话空闲阈值设为两秒。真实分钟时钟上的 Cron 提醒在空闲阈值之后到达模型桩，删除任务后会话按预期退役。
- 14 项独立的启动管理测试使用替身进程，覆盖凭据、错误实例和临时库拒绝、停机、旧数据保护等行为。

## 环境限制

测试环境禁止绑定 Unix 域套接字，官方 `pgboxdb serve` 初次设置密码时返回 `Operation not permitted`。本次数据库联测单独启动了同一发行包的引擎，使用私有临时数据目录、回环 TCP、SCRAM 认证和开启同步写入的配置。这个测试入口不在 Mini 启动代码中。官方 CLI 从空目录初始化到就绪的链路仍需在允许创建套接字的主机上执行。

托管文件验证只经过 Sandbox 的文件接口。SRT worker 的命令执行、依赖 Unix 套接字的 Vault 用例、两种架构的容器启动需在具备相应能力的环境中验证。上述结果不构成生产可用性或崩溃恢复保证。

## 复验

在[本机运行指南](../reference/swarm-mini.md)所列环境中，将完整 PGBoxDB 发行包的 `bin`、两个 Peri 服务和 Node 放入 PATH。以下命令使用临时状态目录和本机模型桩。

```bash
python3 scripts/test-mini.py
python3 scripts/verification/swarm_mini.py --cron
```

宿主支持 SRT 时附加 `--hosted`，进一步验证托管 worker 的文件与终端工具。OCI 镜像复验见 [Mini Compose](../../deploy/peri-swarm-mini/README.md#版本与验收)。

存储契约测试需要单独的临时实例。把 `PERI_TEST_POSTGRES_URL`、`PERI_SWARM_SESSION_STORE` 和 `PERI_SWARM_STATE_STORE` 分别指向该实例内三个不同的专用测试库。测试会建表、迁移、并发写入和终止测试连接。不要使用实际会话数据库。不要把含密码的 URL 写进日志。

```bash
bash scripts/cargo-rmcp-patched.sh test --locked -p peri-swarm --no-default-features --lib -- --ignored store::postgres --test-threads=1
```
