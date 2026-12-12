# 双副本与故障恢复验收

## 如何复跑

从交付包内的 Peri 仓库根目录执行。下例使用同一份完整二进制，每次都在一套全新 PostgreSQL 双库上运行。Mini 只有一个网关进程。Cluster 使用两个独立网关进程和一个本机 Rivet Engine。上游只使用本地测试服务。

```bash
set -e
bash scripts/cargo-rmcp-patched.sh build --locked -p peri-swarm
bash ../infra/setup.sh all
export SWARM_OPENAI_VERSION=7.73.0
case_dir=peri-swarm/scripts/distributed
bash ../infra/with-swarm.sh mini node "$case_dir/run.mjs" mini > mini.json
bash ../infra/with-swarm.sh cluster node "$case_dir/run.mjs" cluster > cluster.json
node "$case_dir/compare.mjs" mini.json cluster.json > comparison.json
bash ../infra/with-swarm.sh mini node "$case_dir/stress.mjs" mini > stress-mini.json
bash ../infra/with-swarm.sh cluster node "$case_dir/stress.mjs" cluster > stress-cluster.json
SWARM_STRESS_MODE=delete bash ../infra/with-swarm.sh cluster node "$case_dir/stress.mjs" cluster > delete-cluster.json
```

Node 22.12 或以上、Linux 非 root 用户、Rust 工具链和外部依赖见交付包说明。可通过 `SWARM_TEST_BINARY` 指定构建产物。`SWARM_TEST_SESSIONS` 控制并行操作的会话总数，默认 24，范围 8–1024，每次 8 个并发。对比两种模式时须用相同值。`SWARM_TEST_VERBOSE=1` 仅供本地诊断，原始进程日志不作为公开报告。

每次启动独立临时工作区、临时数据库、临时凭据和回环服务，完成后退出。请只使用测试数据库和专用 Engine。脚本明确向自己创建的网关进程发送 SIGKILL 和 SIGTERM。不接管已有进程。

turn 进入终态和会话释放执行权之间可能存在短暂窗口。删除前和取消后发下一轮输入前，脚本会查询会话的 `state` 与 `status`，最多等待 5 秒让两者都到达 `idle`。若观察到中间态，将保留在 `pendingIdle`。这个等待只读，不重试删除、创建或提交。

## 如何判断结果

进程退出码为 0 且顶层 `passed=true` 才算通过。失败的断言会中止后续运行。删除后的异常读取会汇总到最后再断言，便于统计出现频率。`cases` 的 `requestStart` 和 `requestEnd` 是 `requests` 的左闭右开区间，`callStart` 和 `callEnd` 同理。

`lifecycle` 记录 PID、代次、退出信号及样本。`recentSamples` 保留最近三条样本的序号、时间和关键计数。进程每次启动都使用独立临时文件接收标准输出和错误流，退出后再次读至文件末尾。测试进程不继承外部 `RUST_LOG`，使用完整构建的默认过滤器 `peri_swarm=info,warn`。正常 SIGTERM 除了退出码 0，还须按顺序收到终止信号、`phase=shutdown` 快照、状态库关闭、会话库关闭四项记录，顺序见 `shutdownEvents`。只使用退出快照检查最终资源计数。SIGKILL 没有退出样本，保留最近的周期样本，它可能早于故障注入。`sampledHigh` 是单进程每秒快照和退出快照各字段的最大观测值，快照之间的瞬时峰值可能更高。

1. 同一创建键从两个入口并发提交 8 次，校验唯一会话与唯一 root。同一输入键仅 1 条插入，7 条命中原收据。旧键异文、新键抢占分别断言不同的 409 错误。阻塞该会话的模型响应时，另一会话必须完成。
2. 客户端在拿到第一个持久事件后断开。以 `Last-Event-ID` 经另一入口补读，核对 SSE、官方 SDK 翻页和持久 item 身份。另在 SDK 收到 202 前丢弃一次 HTTP 回执，重试不得产生第二个 turn。
3. 同一个会话共用 32 个订阅名额。第 33 次必须返回可重试的 503，释放一席后新订阅可用，32 位读者各收到相同序号和终态。取消测试先等上游证实工作已开始，再核验取消关闭了连接，重试已用控制键不得误伤下一轮。
4. 双副本同时扫描到期任务。SDK 分开检查一次投递的状态和目标 turn 的结果。手动投递另测 8 个独立新会话和 8 个命中同一忙碌目标的 invocation。保存的 Agent 更新与删除不应改变旧会话快照。
5. 每个网关使用独立记录端口，按照实际收到模型调用的端口识别 owner。强杀 owner 后只重试只读寻址，每次 5 秒超时，轮询预算 65 秒，超时和瞬时路由错误保留在结果中。所有写请求关闭 SDK 自动重试。在幸存进程复核旧收据、提交新输入，核对旧 turn 失败、新 turn 完成和旧调用没有重放。Mini 先重启原网关。Cluster 在幸存者完成新 turn 后才补回被杀副本。
6. 先做 8 个串行请求，再以 8 路并行运行真实 Peri turn，并核对回答与上下文隔离、删除后 404。`createWithTurnMs` 统计从发起 SDK 创建到返回完整首轮结果的时间，`elapsedMs` 还包含逐个核对、删除和 404 验证。Mini 另验缩短到 2 秒的空闲回收和重新附着。流式创建验证错误信封、事件顺序和 SDK `finalResult()`。最后保留活跃 SSE 连接发送 SIGTERM，检查流结束和快照中存活宿主、任务、订阅与未确认停止计数。
7. `compare.mjs` 分别核验每轮结果，再按输入标记比对模型请求历史、调用次数、终态、回执、事件顺序与投递结果。时间、物理副本、独立生成的 ID、观察用的轮询次数允许不同。

## 并发压力与进程退出

`stress.mjs` 可以独立执行。它默认做 3 波，每波 16 个新会话。通过 `SWARM_STRESS_WIDTH` 可将每波并发调到 8–32。交付包的复验入口会分别以 16 和 32 两种宽度运行恢复测试。模型端收到整波调用后才允许回复，同时检查每个 turn 都已进入 `in_progress`。此时的 `placement` 为实际同时持有的模型连接数，数组下标即宿主编号。

1. 第一波保持全部连接跨过 Mini 配置的 2 秒期限，两波都并发重投原键，再释放模型结果。要求一次模型调用、同一条回执、每个会话仅一条完成记录，删除后跨入口确认 404。
2. 第三波杀掉正在执行最多 turn 的网关。该进程的所有模型连接必须断开，其余连接保持。收集每个受影响会话的只读路由恢复耗时，先重试原键再发新输入。必须逐项验证原 root、原 turn 失败、新 turn 完成，每个输入只触发一次模型调用。
3. Cluster 单独验证滚动退出。实际承载执行的副本继续等待模型回包，在另一副本打开 SSE 并向该副本发送 SIGTERM。要求 SSE 结束、owner 连接保持、旧 turn 可完成、重启另一副本后能读到原结果。

`SWARM_STRESS_MODE=delete` 单独验证删除后的可见性。默认做 6 波，每波 16 个新会话。在模型调用结束后并发删除，收到每条成功回执时立即从两个副本各读两次该会话。合计 96 次删除、384 次读取，预期每次都收到 404 和 `unknown_agent`。所有首次读取结果计入 `readsAfterDelete`，不做重试。有异常时 `wrongReads` 保留对应会话、读取副本和错误。立即发送 SIGTERM 检查停机时是否仍有初始化工作、宿主或托管任务。

`createMs` 是整波空会话创建耗时，`admissionMs` 统计整波 202 返回，用同一起点计算的 `allInFlightMs` 还包含上游连接和逐会话状态确认。`completionMs` 计入核对结果的请求。`cases[].ms` 是整个场景的墙钟耗时，包含主动阻塞、故障注入和查询，不能用来估算模型速度。

## 证据范围

运行真实的网关、路由、双库、ACP Host 和 Peri，模型使用本地可控的 OpenAI Chat Completions 流。`environment.type=none`，不覆盖 hosted Sandbox、Vault、远端 MCP、真实推理吞吐、多机网络分区、Engine 自身高可用、跨机接管在途工具或生产容量。上游记录能证明该组输入触发的模型请求次数。它不能单独证明外部工具恰好执行一次。
