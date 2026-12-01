# Peri Swarm LLM Gateway 目标设计跟踪

状态：目标设计已裁决（2026-11-29）；部署层接入已实施（2026-11-29），注册面未实现。

设计：[peri-swarm-llm-gateway.md](../../docs/design/peri-swarm-llm-gateway.md)

## 已裁决

- 单租户信任域：tenant 只作注册记账，不是鉴权或配额边界。
- 范围：完整 Compose；`peri-swarm-mini` 保持两容器直连，暂不接入。
- 模型选择：外部调用方只提交 profile 别名，route 名不对外。

## 本轮实施（部署层，2026-11-29）

已落地：

- `deploy/docker-compose.yml` 新增 `llm-gateway`（Respan，`expose 8080`，不发布宿主端口）、
  `llm-gateway-config`（`--profile tools` 渲染器）与 `mock-upstream`（`--profile tools`
  自检上游）；`peri-swarm` 用 `service_started` 依赖网关。
- 单一事实源 `deploy/config/llm-gateway/upstreams.json`；`deploy/tools/render-gateway-config.py`
  编译出 `gateway.toml`（网关配置）与 `config/peri-swarm/settings.json`（Compose secret）。
- `settings.json` 只有一个 provider `llm-gateway`（`baseUrl=http://llm-gateway:8080/v1`，
  `apiKey`=client key）；profile 的 `model` 等于别名，别名同时是 route 名。
- 上游凭据与 client key 只在 `deploy/config/llm-gateway/gateway.env`（`0600`，gitignored）；
  `.env`、`settings.json` 与 PG 都不含上游凭据。
- 生效与校验：`gateway.toml` 原子替换后由 `--watch` 约 2 秒热重载，非法配置保留旧路由；
  渲染后可用 `respan-gateway check` 离线校验。

与目标设计的差异（本轮边界，不是设计变更）：

- 注册面 API（`/v1/llm/*`）、`expected_version`/`409`、client key 签发与吊销均未实现；
  本轮 `upstreams.json` 就是注册存储，按部署文件做版本管理，PG 不是配置权威。
- provider/model/route 的 `extensions`、非 fallback 策略、租户记账字段未实现。
- 网关没有 healthcheck：镜像 distroless 且无 shell/HTTP 客户端，只能 `service_started`。
- 未匹配 model 会被 Respan 透传到默认 provider；「只提交 profile 别名」不依赖网关侧
  白名单。
- provider 必须声明 `credentialEnv`：Respan 在缺少 `key` 时会把客户端凭据透传给上游，
  渲染器因此强制该字段。

## 验证（2026-11-29，隔离 project `peri-gw-e2e`）

- `docker compose config -q` 通过；三个新服务均无 `ports`。
- 渲染器正例与五个负例（缺 client key、未知 model id、protocol 拼错、activeAlias 不存在、
  缺 `credentialEnv`）均按预期；负例不写任何文件。
- `respan-gateway check` 通过渲染产物。
- 完整栈（postgres / rivet / peri-swarm ×2 / nginx / llm-gateway / mock-upstream）：
  `POST /v1/agents/sessions` + 一条 `agent.session.input.message` 后，session items 出现
  `output_text: "mock reply"`；网关日志 `model=sonnet provider=mock client=peri-swarm status=200`。
- 凭据隔离：peri-swarm 容器环境里没有上游 key 与 client key；`settings.json` 为
  `10001:10001 0600`，只含 client key。
- 热生效：删除 `haiku` 后重新渲染，约 4 秒内 `/v1/models` 不再列出该 route，网关
  `RestartCount=0`。
- 故障演练：停掉网关后 turn 按 transport 错误重试（`max_attempts=10`，指数退避），
  没有直连上游；在重试窗口内恢复网关，该 turn 正常完成。

## 真实上游验证与 usage 修复（2026-11-29）

- 官方 DeepSeek（`deepseek-flash`）与 `inferences.moelove.info`
  （`group/deepseek-v4-1-flash-1017`）经网关直连均返回 200；两者在客户端请求
  `stream_options.include_usage` 时都返回 usage 尾帧，未请求时都不返回。
- 完整会话（重建镜像后）：`sonnet` → 官方 DeepSeek，usage
  `input=5244 output=3 total=13567`；`opus` → moe，usage
  `input=13562 output=67 total=13629`；两者回答均为 `pong`。
- 修复前会话 usage 全为 0。根因：`peri-model/src/openai_compatible/request.rs`
  只在模型名含 `qwen` 时请求 `include_usage`；Respan 按 OpenAI 流式契约隐藏客户端
  未请求的 usage（其源码 `openai/mod.rs` 的 `prepare_call` 明确注释）。
- 修复：所有 OpenAI 兼容流式请求统一发送
  `stream_options: {"include_usage": true}`，并补非 qwen 回归测试；
  `cargo test -p peri-model` 274 passed。

## 外部 OpenAI 兼容直通（2026-11-29）

- `peri-swarm` 新增 opt-in 的 `POST /v1/chat/completions` 与 `GET /v1/models`。外部用
  同一部署 Bearer；`model` 只接受 profile 别名，转发前改写为
  `profiles[alias].model`（route 名），客户端 `Authorization` 不转发。
- 2xx 的 SSE/JSON 逐块回传，不缓冲、不落盘；非 2xx body 不转发：`429` 保留状态与
  `Retry-After`（`rate_limited`），`400/413/422` 保留状态并返回通用 `invalid_input`，
  其余 `502 upstream_unavailable`。网关连接失败同样 `502`，不直连上游。
- 配置：`PERI_SWARM_OPENAI_PASSTHROUGH=1` + `PERI_SWARM_SETTINGS_PATH`（entrypoint
  导出 `$HOME/.peri/settings.json`）。开启但 settings 缺失/无效时启动失败；关闭时两个
  路由返回 `404 passthrough_disabled`。
- 验证：`cargo test -p peri-swarm --lib` 514 passed；`--test it openai_compat`
  22 passed；`clippy -D warnings`、`fmt --check`、`check-changed.sh` 通过。覆盖别名隔离、
  model 改写与 client key、SSE 字节一致、非流式、401/404/400/429/5xx 归一、不可达 502。
- 未验证：真实 Respan 网关 + nginx + Compose 端到端；官方 OpenAI SDK 实跑；客户端
  断开后的取消时序；多副本 settings 轮换；`/v1/responses`、embeddings 与
  `GET /v1/models/{id}` 未实现。

## 未决

- 适配器能力下限（fallback 之外）。
- `extensions` 的稳定性承诺。
- 外部入口/TLS 与注册面运维入口归属。
- 注册面认证与凭据持久载体。
- 网关观测是否出网。
- client key 迁移/受控轮换。
- 同一 profile 下 route target 的容量兼容要求。

## 验收缺口

- `agent.model` 尚未按 profile 别名收紧：未设置 `PERI_SWARM_MODEL` 时接受任意 model
  字符串；目标允许集合待实现。
- 功能目录与验收映射：`F-SWARM-020`（OpenAI Chat Completions 直通）已登记；注册面与
  热生效相关候选 `F-SWARM-021..022` 仍待批准。
- 真实上游回退、吊销与适配器替换演练未做；真实上游推理已覆盖官方 DeepSeek 与一个
  OpenAI 兼容第三方上游（经网关、真实会话）。
- 未验证跨上游协议翻译（`anthropic-messages` / `gemini` 只过了 `respan-gateway check`）。
- 网关无 healthcheck，启动瞬间的就绪性未覆盖。
- 网关错误未归一：route 的所有 target 都失败时实测返回 `502`，响应体是
  `{"error":{"message":"provider 'dead' at 127.0.0.1:1 could not be reached: Connection refused (os error 111)","type":"upstream","param":null,"code":"upstream"}}`；
  没有 `upstream_failed` 归一码，也没有 correlation id，并把 provider 名、内部地址与
  原始 cause 返回给调用方。影响面：网关不发布宿主端口；外部 OpenAI 直通已在 peri-swarm
  边界丢弃非 2xx body 并映射为归一错误，但网关自身仍未归一，会话路径的内部调用方仍能
  看到原始 cause。设计 §6、§14 的网关侧归一/相关性 id 目标未实现，实现前不能把网关直接
  发布给外部调用方。

## 边界

- 不含多租户、mini 接入、沙箱内独立推理。
