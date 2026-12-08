# Swarm Mini 恢复与观察示例

使用官方 `openai` TypeScript SDK 调用 Peri Swarm 的 Managed Agents 契约，演示两个外部控制器常见场景：

- `recover.ts`：读取 session / turn / items，用 `turn.requestId/startedAt` 判定执行者是否仍存活；演示同键重试只返回旧回执、新键输入才触发恢复；用 `turns.retrieve` 复核终态。
- `observe.ts`：`sessions.list` 全量分页，至少 6 个会话并发观察；每会话读 `turns` / `items`，用 `afterSeq` 续读 SSE，`gap` 后用最后持久 item 的 `seq` 重连，游标写入 JSON 文件。

契约细节见 [Peri Swarm 外部 Agent 接入指南](../../docs/reference/swarm-agent-integration.md) 的 §4、§6.5、§7。

## 环境

- Peri Swarm（Mini 或 Cluster）可访问，且已完成最小创建与首轮。
- Node.js 20+ 或 Bun。示例用 `bun install` 安装依赖，`tsx`/`bun` 直接运行 TypeScript。

| 变量 | 必填 | 默认值 |
| --- | --- | --- |
| `PERI_SWARM_BASE_URL` | 否 | `http://127.0.0.1:8080/v1` |
| `PERI_SWARM_API_KEY` | 是 | —（部署级 Bearer） |

## 安装与类型检查

```bash
cd examples/swarm-mini-ops
bun install
bunx tsc --noEmit
```

## 恢复一个丢失宿主的会话

```bash
export PERI_SWARM_API_KEY='...'
bun run recover agent-demo-01 --text '继续' --old-key '<原 Idempotency-Key>'
```

参数：

| 参数 | 默认 | 说明 |
| --- | --- | --- |
| `--text` | `继续` | 恢复时提交的新用户输入 |
| `--old-key` | 无 | 先演示同键重试：应返回 `202 existing`，且不结算旧 turn |
| `--observe-seconds` | `3` | `in_progress` 且无活 turn 时的观察窗口 |
| `--wait-seconds` | `600` | 等待新 turn 终态的上限 |

脚本只使用公开接口：`sessions.retrieve`、`turns.list`、`items.list`、`events.create(...).asResponse()`。它不会修改数据库，也不会按正文去重。

## 并发观察多个会话

```bash
export PERI_SWARM_API_KEY='...'
bun run observe --sessions 6 --seconds 20 --state ./swarm-observe-state.json
```

- `--sessions`：并发观察的会话数（默认 6；不足时观察全部并提示）。
- `--seconds`：每个会话的 SSE 观察窗口。
- `--state`：每会话 `{lastSeq}` 游标文件；断流或重启后从该值续读。

## 已知坑

- `events.stream(id, query, options)` 必须是**三个实参**；两实参时 `{ after }` 会被当作 `RequestOptions`，订阅行为不符合预期。
- `afterSeq` 是 Peri 扩展，官方 `EventStreamParams` 类型没有它，示例用类型断言；`events.create` 的返回类型是 `void`，读 `202` 收据必须 `.asResponse()`。
- `items` 的完整原始行游标在响应体 `nextCursor`（页尾组最大 `seq`）；SDK 把 `body` 标为 `protected`，TypeScript 需要断言后读取。官方 `data` 的自动翻页不等于原始行翻页。
- `sessions.list` 按 `logicalId` 排序，不是时间序；`after` 是上一页末项 `logicalId`，`usage` 恒为 `null`，用 `has_more` 判停（`nextCursor` 字段始终存在、末页为 `null`）。
- `sessions.list` 不返回活 turn；只有 `sessions.retrieve` 的 `turn.requestId/startedAt` 是活执行信号。重启后该字段为 `null`，但首个模型调用完成前也可能为 `null`，不能单独判死。
- SSE 心跳的 `lastItemSeq` 是会话当前 `MAX(seq)`，不是本流位置；模型思考与流式期间不变。死会话也会持续心跳。
- `gap` 后流会结束；用最后处理的持久 item `seq` 重连，不要用 `query.lastItemSeq`。
- 终态帧可能不补发：收尾必须用 `turns.retrieve` / `turns.list` 复核。
- 同键重试永不恢复；恢复必须用新 `Idempotency-Key`，恢复会关闭旧 turn（`internal_error`）并开启新 turn。已落库 item 保留，未 flush 的流式文本丢失。
