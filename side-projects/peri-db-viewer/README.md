# Peri DB Viewer

本地只读会话查看器。

这是 Peri `threads.db` 的本地诊断页面。Hono API 与旧 UI 共用一个只读 `ViewerDataAdapter`；消息解析和 schema 能力探测委托给 `agent-defect-analyzer/src/data/loader.ts`，viewer 不复制消息 normalization。

Dashboard 与工具统计覆盖全库自有消息，不重复计入继承快照；详情页可查看继承内容。
离线 `report` 默认仅分析可见主会话，并排除有冲突的调用配对，因此两者的总数不应直接比较。
研究结论以带范围、解析质量与证据引用的离线报告为入口，viewer 用于阅读上下文。

## 运行

```bash
bun install
PERI_DB_PATH=~/.peri/threads/threads.db bun run dev
```

服务固定绑定 `127.0.0.1`，端口默认为 `8741`，可用 `PERI_DB_VIEWER_PORT` 覆盖。`PERI_DB_PATH`（或兼容的 `PERI_THREADS_DB`）指定 SQLite 文件。数据库以只读方式打开；缺库、坏 schema 会在启动时失败并返回明确错误，停止服务会关闭连接。

页面使用仓库内固定路径 `/assets/echarts.min.js` 的 vendored ECharts 6.1.0 资源，不依赖 CDN。资源许可与第三方声明见 [ECharts LICENSE](src/public/assets/ECHARTS-LICENSE.txt) 和 [ECharts NOTICE](src/public/assets/ECHARTS-NOTICE.txt)。

## File Heat

`File Heat` 页面把指定 cwd 下 assistant 消息中的 Read 调用聚合为可折叠的文件树，并按读取频率着色；同时列出 cwd 文件系统中读取次数为 0 的真实文件，用于分析从未被访问的文件与目录。页面默认选择 `/Users/mino/code/peri`（数据库中不存在时选择 cwd 列表第一项），默认分析最近 14 天并勾选 `Show unread (0)`；可切换 7 / 14 / 30 / 90 天窗口、cwd 或是否显示未读文件后重新分析。树默认只展开根节点，其余目录按需展开并懒渲染。摘要显示 `Read Files`、`Unread Files`、`Total Files`、`Worktree Reads` 与 `Worktrees`，图例注明 worktree 路径合并与未读灰色标记。

`GET /api/read-heatmap?cwd=<absolute path>&days=<1-3650>&includeUnread=<0|1>`：

- `cwd` 必填、非空、必须是绝对路径，最长 1024 字符；不满足时返回 400 `{ "error": string }`。
- `days` 可选，默认 14，必须是 1–3650 的整数；非法值返回 400。
- `includeUnread` 可选，默认 1，只接受 `0` 或 `1`；其他值返回 400。为 0 时跳过文件系统扫描，只返回 DB 读取树。
- 时间筛选依据 `threads.created_at`，cutoff 为请求时刻减去 `days * 86400000` 的 ISO 字符串；命中会话的全部持久化消息都纳入，不按 `updated_at` 或消息时间二次过滤。这与 agent-defect-analyzer 离线报告的时间筛选口径一致。
- 只统计 `threads.cwd` 与 cwd 匹配的线程，包含 hidden 子会话；只读取这些线程自己持久化的 assistant 消息，不读取 `inherited_context` 继承快照。SQL 通过 `JOIN threads` 加 `cwd`、`created_at` 与 `role='assistant'` 预过滤。
- 返回 `cwd`、`days`、`since`、`root`、`totalReads`、`files`、`unreadFiles`、`totalFiles`、`dirs`、`externalReads`、`pathlessReads`、`worktreeReads`、`worktrees`、`scanTruncated`、`elapsedMs`、`generatedAt`。树节点路径相对 cwd，根节点路径为 cwd 本身。
- `totalReads` 只包含进入树的 cwd 内读取；绝对路径在 cwd 外或相对路径逃出 cwd 的调用计入 `externalReads`，缺少可用字符串路径（含路径等于 cwd 本身）的调用计入 `pathlessReads`。这两类都不进入树。
- `files` 是至少被 Read 一次的文件节点数；`unreadFiles` 是文件系统中存在但读取次数为 0 的文件节点数；`totalFiles = files + unreadFiles`。`dirs` 包含仅因 0 值文件出现的目录。目录 `total` 仍只累加读取次数，0 值文件不会增加任何目录的 total。`totalFiles` 可能大于文件系统扫描文件数，因为 Read 历史仍可能指向已删除文件或排除目录中的文件。
- 文件系统扫描只读递归 cwd，跳过符号链接、权限错误和不存在的路径；排除目录名 `.git`、`.worktrees`、`target`、`node_modules`、`dist`、`build`、`coverage`、`.next`、`.turbo`、`.cache`、`__pycache__`、`.venv`、`venv`，并排除 `.DS_Store`。保留 `.claude` 等普通隐藏目录。最多收集 50,000 个文件；超过时停止并返回 `scanTruncated: true`，此时未读统计不完整。扫描只避免新增未读节点；如果历史 Read 命中排除目录，该路径仍会作为 read 节点保留在树中。
- `.worktrees/<name>/` 前缀会按完整路径段反复剥离，剩余路径作为 repo-relative 路径参与聚合；因此同一文件在多个 worktree 中的读取会合并。`.worktrees-other` 等名称不匹配，不会被收敛；嵌套前缀（如 `.worktrees/a/.worktrees/b/src/x.rs`）会连续剥离。文件系统扫描排除了 `.worktrees`，因此不会把重复 worktree 文件作为未读项加入树。
- `.worktrees/<name>` 本身或剥离后为空的路径计入 `pathlessReads`，不进入树。`worktreeReads` 是成功收敛到文件的读取次数，`worktrees` 是 Read 路径中出现过的不同 worktree 名数量（含只有 worktree 根路径的读取）。
- 收敛不减少 `totalReads`，只合并路径；`files` 会低于未收敛口径，`dirs` 也可能因目录合并而减少。
- 结果按 cwd、窗口与 includeUnread 缓存 300 秒，缓存 key 为 `/api/read-heatmap:<cwd>:<days>:<includeUnread>`；同一组合的重复请求不会重新扫描数据库或文件系统。
- 树只包含本机路径和读取次数，不返回消息正文或工具参数；页面只在本机展示，服务仍固定绑定 `127.0.0.1`。

路径归一与目录树聚合复用 `agent-defect-analyzer/src/data/read-heatmap.ts` 的 `buildReadHeatmap`，viewer 不复制消息解析逻辑。

## 验证

```bash
bun test src/app.test.ts
bun run typecheck
```

测试覆盖 Hono `app.request` API fixture、真实 SQLite fixture、共享 normalization 的 top-level `tool_calls`、legacy 双写去重、错误结果配对、缺库/坏 schema、错误分页参数、Read 热力图的 cwd 对齐与 own/hidden 线程口径、14 天默认窗口与旧会话过滤、worktree 收敛、文件系统扫描排除项与未读文件、includeUnread 参数、按 cwd+days+includeUnread 缓存和关闭连接。

线程详情消息接口支持 `page`/`perPage`（默认每页 100，单页上限 500），返回 `total`、`offset` 和 `hasMore`；详情页的 “Load more messages” 会继续请求后续页，避免长会话一次性加载全部历史。

`export-analysis.ts` 与 `user-prompts.ts` 是历史一次性查询脚本，已移除；证据导出应接入 agent-defect-analyzer 的统一 CLI，而不再恢复独立入口。
