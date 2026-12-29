# Artifact 远程存储配置

> 面向使用者：怎么把 `artifact` 工具的上传目标从默认公共服务换到你自己的远程存储。
> 本文是操作参考，不构成仓库设计或工程规则；发生冲突时以代码、`docs/standards/` 与
> `docs/design/` 为准。内置实例的名字、工具与关闭键见 [MCP packages 索引](../code-index/mcp-packages.md)。

## 1. 这个能力做什么

`artifact` 工具把本地文件上传到**远程存储服务**，返回一个带过期时间的公开链接：

- 只接受 `.html` / `.htm` / `.md` 三种文件；
- `.md` 会在上传前转成带样式的 HTML 页面（表格、任务列表、脚注、删除线、代码块、引用、标题），`.html` / `.htm` 原样上传；
- 默认请求保留 7 天，也可请求 30 天；实际过期由存储服务决定；
- 适合上传生成的报告、看板、原型页面，把链接丢给同事或贴进 issue。

链接是**公开**的：任何拿到 URL 的人都能访问（你的服务若不做鉴权）。**不要把密钥、凭据、内部数据传上去。**

## 2. 默认行为

不配置任何东西时，上传目标是一个公共服务：

| 项 | 默认值 |
| --- | --- |
| 服务地址 | `https://cloud-artifacts.claude-code-best.win` |
| 凭据 | 内置的共享标识（不是你的个人凭据，也不需要你申请） |

含义：**不配置就等于把文件交给第三方公共服务**。如果内容不能出内网，或者要自己控制留存与访问，就按下一节换成你自己的服务。

## 3. 配置：两个环境变量

| 变量 | 作用 | 自建时 |
| --- | --- | --- |
| `PERI_ARTIFACTS_URL` | 存储服务**基地址**。上传实际打向 `{该值}/upload`（结尾的 `/` 会被自动去掉） | 必填 |
| `PERI_ARTIFACTS_TOKEN` | 以 `Authorization: Bearer <token>` 发送的凭据 | 按你的服务要求；不设置时回退到内置共享标识 |

在默认 v5 单出口中，把变量写进 `mcpServers.peri.env`（全局 `~/.peri/.mcp.json` 或项目 `.mcp.json` 的顶层 `mcpServers`；`~/.peri/settings.json` 的旧 `mcpServers` 字段不再读取）。值可用 `${VAR}` 引用宿主进程环境；只在 shell 中 export 而未映射到实例 env 不会生效。旧 `artifact.env` 只适用于显式 legacy 装配，v5 不迁移该条目中的环境变量。

```jsonc
// ~/.peri/.mcp.json
{
  "mcpServers": {
    "peri": {
      "env": {
        "PERI_ARTIFACTS_URL": "${ARTIFACT_ENDPOINT}",
        "PERI_ARTIFACTS_TOKEN": "${ARTIFACT_SECRET}"
      }
    }
  }
}
```

然后在**启动 Peri 之前**、同一个 shell 里提供被引用的变量：

```bash
export ARTIFACT_ENDPOINT="https://artifacts.example.internal"
export ARTIFACT_SECRET="<你的服务签发的 token>"
peri
```

实例环境在 Peri 装配内置 MCP 连接时读取，不会因每次新建会话自动读取。**改完重启 Peri**（内置 `peri` 属于 Builtin 来源，不能由 `DiscoverMCP update` 刷新）。

凭据纪律：不要把 token 写进仓库、配置模板或截图，也不要贴进 issue；用环境变量或机密管理器注入。Peri 不会把 token 打印到工具输出或错误信息里；传输失败的错误文本可能包含请求 URL（reqwest 错误），因此也不要把凭据塞进 URL。

## 4. 你的服务要实现什么（对接契约）

最小实现就是一个 `POST /upload` 端点。

**请求**（Peri → 你的服务）：

```http
POST {PERI_ARTIFACTS_URL}/upload
Authorization: Bearer <PERI_ARTIFACTS_TOKEN>
Content-Type: text/html
Accept-Encoding: identity
X-TTL: 7d

<文件内容：UTF-8 文本；.md 已转成 HTML>
```

**响应**：成功必须是 2xx，并返回 JSON。Peri 先检查 HTTP 状态：非 2xx 一律按失败处理；2xx 的 JSON 若含字符串值的 `error` 字段也按失败处理（兼容永远返回 200 的托管平台）：

成功响应：

```json
{ "url": "https://artifacts.example.internal/a/9f3c.html", "expiresAt": "2026-10-03T12:00:00Z" }
```

失败响应（HTTP 状态可以是 200、4xx 或 5xx）：

```json
{ "error": "token 无效" }
```

字段约定：

| 字段 | 要求 |
| --- | --- |
| `url` | 成功时必填，去除首尾空白后必须是非空的绝对 `http` / `https` URL |
| `expiresAt` | 可选（也接受 `expires_at`），展示为链接过期时间 |
| `error` | 失败时填。非 2xx 时 Peri 优先展示该字段；2xx 时字符串值按失败处理；`null` 视为未提供 |
| `id` | 可以返回，会被忽略 |

其他约定：

- 响应 JSON 要小，并且**不要用 Brotli 压缩**（Peri 已声明 `Accept-Encoding: identity`，就是这个原因）。
- `PERI_ARTIFACTS_URL` 只写到基地址，**不要**自带 `/upload`（否则会变成 `/upload/upload`）。
- `X-TTL` 只是期望留存时长的声明（`7d` 或 `30d`）；实际过期由你的服务决定，用 `expiresAt` 告诉用户。

### 本机验证用的最小桩

```js
// stub.mjs —— 只回链接、不真的存文件，够验证配置链路
// 用法：node stub.mjs
// 再按 §3 把 mcpServers.peri.env 的 PERI_ARTIFACTS_URL 配成 http://127.0.0.1:8787，重启 peri
import { createServer } from 'node:http'

createServer((req, res) => {
  if (req.method !== 'POST' || req.url !== '/upload') {
    res.writeHead(404).end()
    return
  }
  let body = ''
  req.setEncoding('utf8')
  req.on('data', (chunk) => (body += chunk))
  req.on('end', () => {
    const id = Math.random().toString(36).slice(2, 10)
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(
      JSON.stringify({
        url: `http://127.0.0.1:8787/a/${id}.html`,
        expiresAt: new Date(Date.now() + 7 * 864e5).toISOString(),
      }),
    )
  })
}).listen(8787)
```

也可以不启动 Peri，直接用 curl 验证你的服务是否符合契约：

```bash
curl -sS -X POST "$PERI_ARTIFACTS_URL/upload" \
  -H "Authorization: Bearer $PERI_ARTIFACTS_TOKEN" \
  -H 'Content-Type: text/html' \
  -H 'X-TTL: 7d' \
  --data-binary @page.html
```

## 5. 上传侧的限制与行为

| 项 | 行为 |
| --- | --- |
| 扩展名 | 只接受 `.html` / `.htm` / `.md`（大小写不敏感），其他直接拒绝 |
| 大小 | 单文件上限 **10 MiB**（10,485,760 字节） |
| 工具参数 | `file_path`（必填；相对路径按当前会话工作目录解析）、`ttl`（`7d` 默认，可传 `30d`） |
| 成功输出 | `Artifact uploaded: <url>`，服务返回过期时间时追加 `Expires: <时间>` |
| 输出格式 | 纯文本 URL。终端里的可点击链接由界面渲染，工具输出本身不含控制序列 |

失败时返回一行文本（工具结果标记 `isError=true`），前缀标明失败发生在哪一步：

| 前缀 | 含义 |
| --- | --- |
| `File not found` / `Not a file` | 路径不存在，或指向目录 |
| `Only HTML or Markdown files are supported` | 扩展名不在白名单 |
| `File too large` | 超过 10 MiB |
| `Upload failed` | 连不上服务：地址写错、DNS、超时、网络不通 |
| `HTTP <status>` | 服务返回非 2xx；优先附带 body 中的 `error`，否则附带截断后的 body |
| `Upload error` | HTTP 2xx 但 JSON 里返回了 `error`（非 2xx 走 `HTTP <status>`） |
| `Failed to parse response` | 响应不是合法 JSON（会附带截断后的 body 片段） |
| `Failed to read response` | 响应体读取失败（例如被压缩编码噎住） |
| `Artifact response has no usable URL` | 2xx 但 `url` 缺失或为空白 |
| `Artifact response URL is invalid` | `url` 不是绝对 `http` / `https` 地址 |

错误文本（响应 body 或 2xx 响应的 `error` 字段）最多保留 4 KiB，超出部分会被截断，避免超大响应淹没工具输出。

## 6. 排查

| 现象 | 先查什么 |
| --- | --- |
| `Upload failed` | `PERI_ARTIFACTS_URL` 是否只写到基地址、服务是否在监听、本机能否访问该地址 |
| `HTTP <status>` | 服务返回了非 2xx；按 §4 让成功响应为 2xx，并在 body 里补 `{"error": "..."}` 以获得具体诊断 |
| `Upload error: ...` | 服务返回的错误文本；常见是 token 不匹配、超限、内容被策略拒绝 |
| `Failed to parse response` | 服务返回了 HTML 错误页或空 body；按 §4 返回 JSON，并检查是否压缩了响应 |
| `Artifact response has no usable URL` / `... URL is invalid` | 成功响应缺少 `url`，或 `url` 不是非空绝对 `http` / `https` 地址 |
| 改了环境变量没变化 | 变量在建立实例连接时读取：重启 Peri；并确认默认 v5 配的是 `mcpServers.peri.env`（§3），不是只 export 到 shell |
| 上传成功但链接打不开 | `url` 由你的服务给出，Peri 不做代理也不托管内容；确认该地址真的对外可访问 |

## 7. 不需要这个能力时

三条关闭路径（任一即可，效果是模型侧不再有原名 `artifact`，且 tool search 目录、子 agent 继承面、workflow 工具列表同步移除）：

```jsonc
// 1) 会话级策略键：项目 .peri/settings.json 或 ~/.peri/settings.json
{ "config": { "meta_harness": { "ArtifactMiddleware": false } } }
```

```jsonc
// 2) 兼容配置入口：项目 .mcp.json；v5 将该条目映射为关闭 artifact 能力
{ "mcpServers": { "artifact": { "disabled": true } } }
```

```jsonc
// 2') 同一关闭开关也可写在 ~/.peri/.mcp.json
{ "mcpServers": { "artifact": { "disabled": true } } }
```

```bash
# 3) 进程级紧急闸门：一次关掉全部内置实例（web / artifact / cron / monitor / workspace / workflow）
export PERI_MCP_BUILTIN=off
```

`{"artifact": {"disabled": true, "system_mcp": true}}` 会被加载期拒绝（禁用与「声明为 system 依赖」互斥）。路径 1 只关 `artifact`；想连 Web 能力一起关，把 `"WebMiddleware": false` 写进同一个 `meta_harness` 对象。

## 8. 边界（诚实说明）

- Peri 只做「上传 + 展示链接」：**存储、过期回收、访问控制、内容审查都由你的服务负责**。
- 默认公共服务的可用性、留存时长与配额不属于本项目的承诺；要可控就自建。
- 上传的是 HTML 正文而非应用层加密密文；用 HTTPS 保护传输，并且不要上传密钥。
- `artifact` 与 Web 抓取能力互相独立：`WebSearch` / `WebFetch` 不读本文的两个变量；其后端通过默认 v5 的 `mcpServers.peri.env` 配置 `PERI_WEB_SEARCH_URL` / `PERI_WEB_FETCH_URL`，各自可附带 `_TOKEN` 凭据。v5 对启用中的 `web` 能力保留旧 `mcpServers.web.env` 的兼容回退，但 `peri.env` 同名键优先。
