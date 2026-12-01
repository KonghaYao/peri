# Peri Swarm LLM Gateway 逻辑拓扑

> 状态：已批准目标设计（2026-11-29；修订 2）
>
> 本轮裁决：一个部署 = 一个信任域（单租户）；范围限完整 Compose，`peri-swarm-mini`
> 暂不接入；外部调用方只提交 profile 别名。
>
> 范围：peri-swarm 部署架构中的 LLM 网关抽象、注册面、内部地址与信任边界。
> 本文只描述逻辑拓扑与契约边界，不记录实施批次或验收结论；契约条目标为
> 「目标（未实现）」时附当前适配器的观测形状，用来区分目标与现状，不代表目标调整。
>
> 事实源：契约面由本文定义，不依赖任何网关厂商。Respan Gateway 只作为首个适配器，
> 其专有配置只出现在第 16 节；peri-swarm 的 provider/profile 形状以代码与
> `deploy/` 下的完整 Compose 为准。

## 0. 不变量与范围

- 一个 peri-swarm 部署就是一个信任域；tenant 只作注册记账，不是鉴权或配额边界。
- 外部调用方只提交 profile 别名（`fable` / `opus` / `sonnet` / `haiku`）；route 名与上游模型不对外。
- 上游 provider 凭据只存在于网关；peri-swarm 只持有网关 client key。
- provider / model / route 生效前必须 validate 与 activate；失败保留旧版本。
- 网关不发布宿主端口；mini 保持两容器直连，不在本文范围。

```mermaid
flowchart LR
    subgraph IN["本文范围"]
        FULL["完整 Compose<br/>+ llm-gateway 容器"]
    end
    subgraph OUT["不在本文范围"]
        MINI["peri-swarm-mini<br/>两容器直连上游"]
        MT["多租户鉴权 / 配额"]
        SBX["沙箱内独立推理"]
    end
    FULL -.->|"后续迁移需单独变更"| MINI
```

mini 接入、多租户和沙箱内独立推理都要改既有契约与验收，不能由本设计顺带承诺。

## 1. 契约面与适配器面

```mermaid
flowchart LR
    subgraph EXT["外部"]
        T["注册方<br/>模型提供方 / 平台运维"]
        C["调用方<br/>SDK / 外部 Agent"]
    end
    subgraph STABLE["稳定契约面 · 不随网关替换"]
        REG["注册面 API<br/>/v1/llm/*"]
        SW["peri-swarm API<br/>会话 / 推理入口"]
        DP["数据面契约<br/>OpenAI Chat Completions"]
    end
    subgraph PORT["网关端口 · 能力下限"]
        CAP["provider / model / route<br/>client key / validate / activate / health"]
    end
    subgraph ADP["适配器 · 唯一替换点"]
        RS["Adapter A<br/>当前实现"]
        FUT["Adapter B<br/>未来实现"]
    end
    subgraph UP["上游"]
        LLM["外部 LLM"]
    end
    T --> REG
    C --> SW
    REG --> CAP
    SW --> DP
    DP --> CAP
    CAP --> RS
    CAP -.->|"替换"| FUT
    RS --> LLM
    FUT -.-> LLM
```

外部只依赖左侧契约层；适配器选择是部署配置（`gateway.adapter`），不出现在任何外部 API 中。`/v1/chat/completions` 与 `/v1/models` 是同一层的直通数据面；会话路径仍经 Agent。

## 2. 角色

```mermaid
flowchart LR
    subgraph OUT["部署边界外"]
        REGP["注册方<br/>模型提供方 / 平台运维"]
        CALLER["调用方<br/>SDK / 外部 Agent"]
    end
    subgraph BOUND["peri-swarm 部署边界"]
        REG["注册面 API<br/>仅运维入口"]
        STORE[("配置存储<br/>PostgreSQL")]
        GW["LLM Gateway<br/>可替换实现"]
        SWARM["peri-swarm<br/>Session / Agent / Sandbox"]
        ING["入口 / 反向代理<br/>nginx"]
    end
    subgraph UP["上游"]
        PROVIDER["外部 LLM<br/>OpenAI / Anthropic / 兼容端点"]
        OBS["网关自身观测<br/>可选"]
    end
    REGP -->|"provider / model / route"| REG
    REG --> STORE
    REG -->|"validate + activate"| GW
    CALLER --> ING
    ING --> SWARM
    SWARM -->|"内部地址 + client key"| GW
    GW -->|"上游凭据"| PROVIDER
    GW -.->|"trace（可选）"| OBS
```

注册方是部署运维或模型提供方，不是外部租户；注册面只对运维入口开放。

## 3. 三个平面

```mermaid
flowchart TB
    subgraph CFG["配置面 · 低频 · 需授权"]
        R1["注册面 API"] --> R2["配置存储"]
        R2 --> R3["编译适配器配置"]
        R3 --> R4["validate + activate"]
    end
    subgraph DATA["数据面 · 高频"]
        D1["peri-swarm Agent"] --> D2["Gateway route"]
        D2 --> D3["上游 provider"]
    end
    subgraph CTRL["控制面 · 会话"]
        C1["外部调用方"] --> C2["peri-swarm HTTP / SSE"]
        C2 --> C3["Rivet actor / sandbox"]
    end
    R4 -.->|"只替换路由表"| D2
```

配置面变更不重启 peri-swarm；控制面与会话语义不感知 provider 选择。

## 4. 部署拓扑（完整 Compose）

```mermaid
flowchart TB
    subgraph COMPOSE["完整 Compose"]
        N["nginx<br/>TLS / SSE 透传"]
        REGAPI["注册面 API<br/>仅运维入口"]
        N --> S1["peri-swarm #1"]
        N --> S2["peri-swarm #2"]
        S1 --> G["llm-gateway<br/>不发布宿主端口"]
        S2 --> G
        S1 --> PG[("postgres<br/>会话库 + 状态库 + 配置")]
        S2 --> PG
        S1 --> RIV["rivet-engine"]
        S2 --> RIV
        S1 --> SB["peri-sandbox<br/>单副本"]
        S2 --> SB
        S1 --> OBS["openobserve"]
        REGAPI --> PG
        REGAPI -->|"validate + activate"| G
    end
    U["外部调用方"] --> N
    OPS["部署运维"] --> REGAPI
    G -->|"TLS 出网"| UP["上游 LLM"]
    G -.->|"可选 trace"| HOSTED["网关观测"]
```

`llm-gateway` 只 `expose: 8080`，不写 `ports:`；`peri-swarm` 依赖它健康启动，停止时先排空 `peri-swarm` 再停网关。

## 5. 注册与生效

```mermaid
sequenceDiagram
    autonumber
    participant O as 部署运维
    participant R as 注册面 API
    participant DB as 配置存储
    participant C as 配置编译器
    participant A as 网关适配器
    participant G as 网关实现
    O->>R: POST /v1/llm/providers
    R->>DB: 写入 provider（仅 credential_ref）
    R-->>O: 201 provider_id（凭据不回显）
    O->>R: POST /v1/llm/models
    R->>DB: 写入 model
    O->>R: PUT /v1/llm/routes/{name}
    R->>DB: 写入 route + targets（expected_version）
    R->>C: 触发编译
    C->>A: 提交领域配置
    A->>A: 编译为适配器配置
    A->>A: validate
    alt 校验失败
        A-->>C: validation_failed
        C-->>R: 保留旧配置
        R-->>O: 422 + 失败项
    else 校验通过
        A->>G: activate
        G-->>A: 新路由生效
        A-->>R: 版本号 + 生效时间
        R-->>O: 200 配置版本
    end
    O->>R: POST /v1/llm/client-keys
    R-->>O: 一次性返回 client key（仅运维可见）
```

注册面是部署侧新增的控制面，不镜像任何厂商的管理 API。client key 只交付给部署运维，由运维写入 Compose secret；外部调用方不参与注册。

## 6. 稳定字段与扩展

| 字段 | 语义 | 稳定性 |
| --- | --- | --- |
| `provider.endpoint` | 上游 base URL | 稳定 |
| `provider.protocol` | `openai-chat` / `anthropic-messages` / `gemini` | 稳定 |
| `provider.credential` | 只写凭据，不回显，存储为 `credential_ref` | 稳定 |
| `model.upstream_model` | 上游模型 ID | 稳定 |
| `route.targets` | 有序回退列表 | 稳定 |
| `route.strategy` | `fallback` 必选，其余可选 | 部分稳定 |
| `client_key.scope` | 允许的 route 集合 | 稳定 |
| `extensions` | 厂商特有能力 | 不保证 |

- 未知 `extensions` 必须被忽略或显式拒绝，不能静默改变语义。
- 目标（未实现）：响应不返回网关实现名、版本或上游原始错误文本。当前 Respan 适配器
  在 502 里直接返回 provider 名、内部地址和原始 cause，观测形状见第 14 节。
- 目标（未实现）：错误码归一为 `invalid_credential` / `unreachable_upstream` /
  `validation_failed` / `conflict` / `not_found` / `rate_limited` / `upstream_failed`，
  并附 correlation id。当前适配器只透传自己的 `type`/`code`，没有 correlation id。
- 写 route/provider 必须带 `expected_version`；冲突返回 `409 conflict`，不允许后写覆盖先写。

### 6.1 凭据与配置落盘

```mermaid
flowchart LR
    REQ["注册请求含凭据"] --> ADP["适配器材质化"]
    ADP --> MAT["网关密钥材料<br/>0600 / 持久卷"]
    ADP --> REF["配置存储只写 credential_ref"]
    MAT --> VAL["validate"]
    VAL --> ACT["activate"]
    ACT -.->|"失败"| ROLL["保留上一版本 + 告警"]
```

配置存储不保存凭据明文或密文，只保存引用；网关配置卷是材料的持久载体，丢失需重新注册。

### 6.2 数据面一致性

```mermaid
flowchart LR
    P["peri-model<br/>openai_compatible"] -->|"Chat Completions SSE"| G["llm-gateway"]
    G -->|"openai-chat"| O["OpenAI 兼容上游"]
    G -->|"anthropic-messages"| A["Anthropic"]
    G -->|"gemini"| M["Gemini"]
    G -.->|"无法保真"| R["显式拒绝"]
```

Peri 侧只支持 `type=openai` 指向网关；`openai_responses` 不在本设计内。网关必须保持 tool call 与 result 配对、reasoning/signature、usage、`finish_reason`、`[DONE]` 与取消语义，不能静默丢失；Qwen/Kimi 等上游差异由适配器处理，不能依赖 Peri 从 route 名推断。

## 7. 推理链路

```mermaid
sequenceDiagram
    autonumber
    participant C as 外部调用方
    participant S as peri-swarm
    participant A as Agent
    participant G as Gateway
    participant P as 主 provider
    participant P2 as 回退 provider
    C->>S: POST /v1/agents/sessions<br/>model = sonnet（profile 别名）
    S->>S: profile → route
    S->>A: 启动 / 恢复会话
    A->>G: chat/completions（model = route 名）
    G->>G: route → targets 顺序
    G->>P: 转发（上游凭据）
    alt 上游 5xx / 限流 / 超时
        G->>P2: 回退到下一个 target
        P2-->>G: 流式响应
    else 正常
        P-->>G: 流式响应
    end
    G-->>A: 统一格式流
    A-->>S: ReAct 事件
    S-->>C: SSE
```

调用方只提交 profile 别名，默认取 `active_alias`；route 名只在 `settings.json` 与注册面出现。`usage.model` 对外返回别名，route 与上游模型只进内部遥测。

外部应用也可以不经过 Agent，把同一别名直接用于 Chat Completions 直通：

```mermaid
sequenceDiagram
    autonumber
    participant C as 外部 OpenAI SDK
    participant S as peri-swarm
    participant G as Gateway
    C->>S: POST /v1/chat/completions<br/>model = sonnet（profile 别名）
    S->>S: 别名 → route（settings.json）
    S->>G: chat/completions（model = route 名 + client key）
    G-->>S: SSE / JSON
    S-->>C: 原样流式回传（不缓冲）
```

两条路径共用别名、route 与同一个网关；直通不创建会话，也不经过 Agent 的工具、
记忆或 items/turns。外部仍然只需要 peri-swarm 的部署 Bearer，route 名与 client key
都不出内网。

## 8. 配置数据模型

```mermaid
erDiagram
    PROVIDER ||--o{ MODEL : serves
    ROUTE ||--o{ ROUTE_TARGET : orders
    MODEL ||--o{ ROUTE_TARGET : selected_by
    GATEWAY_CONFIG_VERSION ||--o{ ROUTE_TARGET : snapshots
    PROVIDER {
        string id
        string endpoint
        string protocol
        string credential_ref
    }
    MODEL {
        string id
        string upstream_model
    }
    ROUTE {
        string name
        string strategy
    }
    CLIENT_KEY {
        string id
        string hash
        string scope
    }
    GATEWAY_CONFIG_VERSION {
        string version
        string state
    }
```

跨边界标识只有 profile 别名与 client key；`endpoint` 与 `credential_ref` 不离开注册面和网关。

## 9. peri-swarm 接入点

```mermaid
flowchart LR
    subgraph SET["settings.json"]
        P["providers 条目<br/>type=openai<br/>baseUrl=网关内部地址<br/>apiKey=client key"]
        PR["profiles<br/>fable / opus / sonnet / haiku<br/>model = route 名"]
    end
    PR -->|"provider + route"| P
    P -->|"OpenAI Chat Completions"| G["llm-gateway:8080"]
    G --> R1["route: fable"]
    G --> R2["route: opus"]
    G --> R3["route: sonnet"]
    G --> R4["route: haiku"]
```

接入改动只落在 provider 的 `baseUrl` / `apiKey` 与 profile 的 `model`；Agent、Session、沙箱与 MCP 契约不变。容量（`contextWindow` / `max_tokens`）仍由 profile 决定，route 切换不改变 Peri 侧容量。

同一份 settings 文档也供 peri-swarm 的 `/v1/chat/completions` 直通读取（`PERI_SWARM_OPENAI_PASSTHROUGH` 开启时）：provider 必须是全部 profile 引用的唯一 `type=openai` 条目，profile 的 `model` 就是转发给网关的 route 名。

## 10. 信任边界

```mermaid
flowchart LR
    subgraph SECRET["只存在于网关"]
        K1["上游 provider API key"]
        K2["上游 endpoint"]
    end
    subgraph GWZONE["gateway 边界"]
        GW["Gateway"]
        K1 --> GW
        K2 --> GW
    end
    OPS["部署运维"] -->|"client key（一次）"| SW["peri-swarm"]
    EXT["外部调用方"] -->|"peri-swarm API key"| SW
    SW -->|"仅 client key + route 名"| GW
    GW -->|"仅模型响应"| SW
```

两套凭据不交叉：外部拿不到 client key，peri-swarm 拿不到上游 key，网关不暴露给外部。

## 11. 地址方向

```mermaid
flowchart LR
    E["外部调用方"] -->|"外部地址"| ING["nginx"]
    ING -->|"http://peri-swarm:8080"| S["peri-swarm"]
    S -->|"http://llm-gateway:8080/v1"| G["LLM Gateway"]
    G -->|"出网"| U["上游 LLM"]
```

| 地址 | 使用方 | 出网 | 发布宿主 |
| --- | --- | --- | --- |
| `http://llm-gateway:8080` | peri-swarm | 否 | 否 |
| `http://peri-swarm:8080` | nginx / 同网调用方 | 否 | 否（nginx 暴露） |
| `http://peri-sandbox:8081` | peri-swarm | 否 | 否 |
| 注册面 API | 部署运维 | 否 | 否（运维入口） |
| 上游 provider URL | gateway | 是 | — |
| 网关自身观测入口 | gateway（可选） | 是 | — |

mini 不接入本文：它仍使用 `peri-swarm-mini` 服务名、两个容器，并直连上游；迁移到网关需要单独变更与验收。

## 12. 配置生命周期

```mermaid
stateDiagram-v2
    state "草稿" as Draft
    state "已校验" as Validated
    state "已拒绝" as Rejected
    state "生效中" as Active
    state "已替代" as Superseded
    state "已吊销" as Revoked
    [*] --> Draft: 注册写入
    Draft --> Validated: validate 通过
    Draft --> Rejected: validate 失败
    Validated --> Active: activate 成功
    Active --> Superseded: 新版本生效
    Superseded --> Active: 回滚旧版本
    Active --> Revoked: 配置吊销
    Rejected --> [*]
    Revoked --> [*]
```

版本不可变；回滚是重新激活旧版本，不是原地改文件。

## 13. 单租户边界

```mermaid
flowchart LR
    subgraph TRUST["一个部署 = 一个信任域"]
        OP["部署运维 / 注册方"]
        REG["注册面"]
        GW["llm-gateway"]
        SW["peri-swarm"]
    end
    OP -->|"注册 provider / route"| REG
    REG --> GW
    EXT["外部调用方"] -->|"peri-swarm API key"| SW
    SW -->|"client key"| GW
```

tenant 只作注册记账，不产生按租户的鉴权、配额或故障隔离；多租户需要另立设计并改 peri-swarm 鉴权契约。

## 14. 故障与降级

```mermaid
flowchart LR
    F1["网关不可达"] --> D1["peri-swarm 显式失败<br/>不直连上游"]
    F2["route 全部 target 失败"] --> D2["目标：错误归一<br/>upstream_failed / rate_limited<br/>当前：502 + 原始 cause"]
    F3["注册面不可用"] --> D3["旧配置继续服务"]
    F4["activate 失败"] --> D4["保留上一版本<br/>告警"]
    F5["client key 吊销"] --> D5["401<br/>invalid_credential"]
```

所有路径都 fail closed；部署里没有“绕过网关照常调用”的旁路。

目标是外部响应只给归一错误码与 correlation id，原始 cause 保留在网关日志（ARC-SECRET-001
对多方可读外部契约的显式例外）；**当前 Respan 适配器未实现这一层**。实测 route 的所有
target 都失败时，网关返回 `502`，响应体是 OpenAI 错误形状，直接暴露 provider 名、内部
地址和原始 cause，也没有 correlation id：

```json
{"error":{"message":"provider 'dead' at 127.0.0.1:1 could not be reached: Connection refused (os error 111)","type":"upstream","param":null,"code":"upstream"}}
```

当前网关自身仍未归一。外部 OpenAI 直通（`/v1/chat/completions`）在 peri-swarm 边界
拦截这一泄漏：非 2xx 的 body 不转发，`429` 保留状态与 `Retry-After`，`400/413/422`
保留状态并返回通用 `invalid_input`，其余返回 `502 upstream_unavailable`；原始 cause 只
留在内部日志。会话路径仍在 Compose 内网，能看到原始 cause 但不越过信任边界。在网关
自身实现归一与 correlation id 之前，仍不能把网关直接发布给外部调用方。

## 15. 适配器替换路径

```mermaid
flowchart LR
    subgraph STABLE["替换时不变"]
        REG["注册面路径<br/>/v1/llm/*"]
        DNS["服务名<br/>llm-gateway:8080"]
        KEY["client key 语义"]
        SW["peri-swarm settings"]
    end
    subgraph SWAP["唯一替换点"]
        ADP["gateway adapter"]
    end
    subgraph IMPL["网关实现"]
        A["当前实现"]
        B["新实现"]
    end
    REG --> ADP
    DNS --> ADP
    KEY --> ADP
    SW --> DNS
    ADP -->|"active"| A
    ADP -.->|"切换"| B
```

```mermaid
sequenceDiagram
    participant Ops as 运维
    participant R as 注册面
    participant A as 适配器
    participant N as 新网关
    participant S as peri-swarm
    Ops->>R: 冻结写入
    R->>A: 导出领域配置
    A->>N: 编译 + validate
    N-->>A: 通过
    Ops->>R: 切换 active adapter
    R->>N: activate
    Note over S: 地址与 settings 不变
    Ops->>R: 解冻写入
```

替换的验收标准是：注册路径、内部地址与 peri-swarm 配置都不需要改，client key 语义不变。若新网关不能导入既有 key，则按一次受控轮换处理，peri-swarm 只更新一次 `apiKey`。

## 16. Respan 适配器

```mermaid
flowchart LR
    subgraph DOMAIN["领域配置"]
        P["provider<br/>endpoint / protocol / credential"]
        R["route<br/>targets / strategy"]
        K["client key"]
    end
    subgraph ADP["respan adapter"]
        M1["providers.*<br/>vendor 或 base_url / key"]
        M2["routes.*<br/>to / hedge"]
        M3["client_keys"]
        M4["validate<br/>respan-gateway check"]
        M5["activate<br/>原子替换 + SIGHUP"]
    end
    P --> M1
    R --> M2
    K --> M3
    M4 --> M5
```

| 领域概念 | Respan 落点 | 适配器内部处理 |
| --- | --- | --- |
| `provider.endpoint` | `[providers.<id>].base_url` 或内置 `vendor` | 能识别的厂商映射为 vendor，否则落自定义端点 |
| `provider.protocol` | `formats`（自定义端点） | `openai-chat` 映射为对应格式数组 |
| `provider.credential` | `key` | `env:` 引用或 0600 字面量由适配器决定 |
| `route.targets` | `[routes.<name>].to` | 有序回退 |
| `route.strategy` | 固定 fallback | `hedge` 等放 `extensions` |
| `client_key` | `client_keys` | 签发与吊销 |

`gateway.toml`、`respan-gateway check`、SIGHUP 与 `formats` 都只属于这一节；契约面不引用它们。

## 17. 未决项

| 事项 | 需要裁决的内容 |
| --- | --- |
| 适配器能力下限 | 除 fallback 外，哪些策略必须进入稳定字段 |
| `extensions` 承诺 | 是否允许厂商特有能力影响外部可见语义 |
| 外部入口形态 | TLS、域名与注册面运维入口的归属 |
| 注册面认证 | 单租户下的运维身份用哪种凭据；不是租户身份 |
| 凭据持久载体 | 网关配置卷、外部 secret manager 或适配器密钥后端的取舍 |
| 网关观测 | 是否允许网关自身出网到托管观测；默认关闭还是默认开启 |
| client key 迁移 | 新网关能否导入既有 key；不能导入时的受控轮换流程 |
| route 容量兼容 | 同一 profile 下不同 target 的上下文/输出上限是否要求一致 |
