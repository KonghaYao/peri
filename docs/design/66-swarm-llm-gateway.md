# Swarm 模型网关与配置生效

> 状态：完整 Compose 已接入 Respan 数据面与文件配置编译器。可替换网关的在线注册、版本并发控制和统一错误协议属于已批准目标。Mini 部署保持独立的上游配置。[完整部署](../../deploy/docker-compose.yml) · [Mini 部署](../../deploy/peri-swarm-mini/README.md)

## 现行推理链路

| 调用方 | 入口与路由 | 持有的凭据 |
| --- | --- | --- |
| 会话中的 Peri 模型适配器 | 由 profile 选择 OpenAI Chat Completions provider，profile 的 model 作为内部路由名；模型网关选择对应上游。 | 网关 client key |
| 外部直通客户端 | 开启 `PERI_SWARM_OPENAI_PASSTHROUGH` 后可请求 Swarm 的 `/v1/models` 与 `/v1/chat/completions`。对外使用 profile 别名，转发时换为内部路由。 | Swarm 部署 Bearer |
| 模型网关 | 依据路由将请求发往上游模型，承担协议适配与 fallback。完整 Compose 只在内网暴露此服务。 | 上游 provider 凭据 |

会话历史、审批、工具执行与 Agent 归属仍由 Peri 和 Swarm 维护。profile 的上下文与输出上限也由 Peri 配置持有，切换上游不会自动重新计算。内部网关不可用时显式失败；直通入口不会绕过路由直接访问 provider。[模型适配器](06-model-adapters.md) · [直通实现](../../peri-swarm/src/http/openai.rs)

## 配置如何生效

运维维护 `upstreams.json` 的 providers、models、profiles 和有序目标，凭据放在独立 env 文件。显式运行配置编译器，先校验模型引用、协议、别名及必需凭据，再生成 Respan 的 `gateway.toml` 和 Peri 的 `settings.json`。前者保留上游凭据的环境变量引用；后者包含 client key，限制文件权限。配置文件分别原子替换，操作方不能由此假定两份文件具有跨文件事务语义。[编译器](../../deploy/tools/render-gateway-config.py) · [输入示例](../../deploy/config/llm-gateway/upstreams.example.json)

Compose 通过 Respan 的 `--watch` 观察网关配置；Swarm 直通配置在进程启动时读取，更换 client key 或修改别名需让该进程重新载入配置。模型路由变化与 Swarm 的对外别名变化有不同的生效时刻。部署前应保持两者的路由、key 与容量相容。

直通默认关闭，开启时所有 profile 必须指向同一个支持的 OpenAI provider。响应经过 Swarm 边界：上游非 2xx 原文不提供给外部调用者；429 保留状态与可用的 Retry-After，400/413/422 返回归一的输入错误，其他失败映射为 502。成功的 SSE/非流式响应沿直通数据面返回。直通不创建会话，也不生成 Agent 的工具调用、items 或 turns。内部 Respan 错误可能包含上游名称和网络细节，部署拓扑只向外暴露 Swarm 入口。

## 已批准的在线管理目标

完整部署以一个信任域运行。外部调用方使用 profile 别名与 Swarm Bearer；部署运维管理 provider、route 与 client key。即使在注册数据中记录 tenant，也不产生按租户的鉴权、配额或故障隔离。沙箱不持有上游凭据。

### 注册资源与回执

以下路径属于目标注册面，当前完整 Compose 从部署文件加载配置。注册写入不等于数据面已生效。

| 运维请求 | 可观察的契约 |
| --- | --- |
| `POST /v1/llm/providers` | 登记 endpoint、protocol 及只写 credential，返回 201 与 provider ID。上游协议为 openai-chat、anthropic-messages 或 gemini。配置只存 credential_ref，密钥材料由适配器保管；丢失材料需重新注册。 |
| `POST /v1/llm/models` | 为已注册 provider 关联上游模型 ID；外部调用方仍只提交 profile 别名。 |
| `PUT /v1/llm/routes/{name}` | 提交按优先级排序的 model targets，至少支持 fallback。写 route/provider 时检查 expected_version，冲突返回 `409 conflict`；校验失败返回 422 及失败项，成功返回 200、配置版本与生效时间。 |
| `POST /v1/llm/client-keys` | 限定 key 可访问的路由。签发只向运维展示一次；吊销后调用返回 `401 invalid_credential`。外部调用方始终使用部署 Bearer。 |

厂商扩展不属于通用协议。未知扩展可以显式拒绝或忽略，不得悄悄改变稳定字段的执行结果。目标数据面要求保留 tool call/result 配对、流终态、usage、reasoning/signature 与取消语义；无法保真时向调用方明确失败。

### 激活、故障与回退

配置版本不可变。注册写入产生草稿，验证通过才能激活；激活完成后旧版本标为已替代。回滚重新激活一个已知版本；已拒绝和已吊销版本不得继续服务。运维注册面故障时，数据面继续使用当前生效配置。激活失败时保留旧版本并告警；所有 target 失败时返回归一错误，禁止绕过网关直连。

外部失败应只包含归一错误码和 correlation ID。错误分类包括 `invalid_credential`、`unreachable_upstream`、`validation_failed`、`conflict`、`not_found`、`rate_limited`、`upstream_failed`。原始 cause 留在内部日志，不在多方可读的响应中暴露内部地址、上游名称、实现版本或凭据。当前直通的脱敏边界见上文；Respan 自身不提供完整目标错误协议。

替换适配器时冻结注册写入、导出领域配置，在新适配器编译并验证后切换、激活，再恢复写入。验收要求注册路径、内部服务地址、Peri 配置和 client key 语义保持稳定。若新实现不能导入原 key，则执行一次受控轮换并同步更新 Swarm 的 apiKey。

目标范围与未验收项见 [模型网关设计任务](../../spec/issues/2026-11-29-swarm-llm-gateway.md)。

[返回 60 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)
