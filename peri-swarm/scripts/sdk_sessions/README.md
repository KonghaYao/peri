# 官方 SDK 端到端验收

从交付包内的 Peri 仓库根目录执行。使用 Linux 普通用户、Node 22.12 及以上版本和本项目的 Rust 工具链。复用分布式验收的本地夹具，每次为 Mini 网关创建独立的两套 PostgreSQL 数据库、工作区和临时密钥。模型由同包的 `local_model_stub.mjs` 提供，无需外部 API Key 或付费模型。

```bash
set -eu
bash scripts/cargo-rmcp-patched.sh build --locked -p peri-swarm
bash ../infra/setup.sh all
for version in 7.60.0 7.73.0
do
  SWARM_OPENAI_VERSION="$version" bash ../infra/with-swarm.sh mini \
    node peri-swarm/scripts/sdk_sessions/local.mjs mini > "sdk-$version.json"
done
```

设定 `SWARM_TEST_BINARY` 可以复用现有网关二进制。结果同时要求命令退出码为 0、JSON 中 `ok=true`，以及 `sdk.version` 与选定版本一致。报告包含实际执行的网关 SHA-256、SDK 版本、请求时序、逐项断言、原始帧和丢帧统计。脚本校验自身和模块文件在执行前后的一致性。源码包缺少 Git 元数据时，`git.sourceArchive` 为真，提交信息为 `null`。

## 验证内容

- 以官方 SDK 流式创建会话，验证首帧、助手消息投影、关闭填充和 `finalResult()`。第二个客户端追问，核实它能读到首轮的随机验证码。
- 默认订阅验证增量填充。用 `Last-Event-ID` 续读并关闭填充，核对游标后的行、最终回复、turn ID 和 item ID。重复提交相同幂等键，验证模型调用数不增加。
- 对比 SDK 自动分页、显式正反序列表和逐项原始游标。批量输入被拒后核实没有启动模型调用或改写日志。
- 等待本地模型实际收到第三轮请求后发起取消。检查 SDK 收到终态、会话回到 idle，且持久记录与流一致。若上游先完成，报告会在 `differences` 标记，需单独查看 `cancelFrames` 和 `turns`，不能据此判定取消生效。

本驱动验证 API 与会话全过程。跨副本路由、重启、并发、终止和压力场景使用[分布式模拟](../distributed/README.md)。

## 请求失败与副作用

```bash
SWARM_OPENAI_VERSION=7.73.0 bash ../infra/with-swarm.sh mini \
  node peri-swarm/scripts/sdk_sessions/admission.mjs mini > sdk-admission.json
```

此轮以原始 HTTP 发送 13 种 SDK 类型检查无法完整表达的错误请求。检查状态码、错误参数及请求值脱敏，再用官方 SDK 验证持久视图。新会话创建失败时列表应为空。已有会话的更新和输入失败后，元数据、日志游标和 turn 记录应保持不变。模型桩接到的调用数必须为零。
