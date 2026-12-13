# ACP v2 验证

运行以下命令构建真实 stdio 宿主。Python 驱动需安装 jsonschema，使用独立 SQLite、回环模型和仓库固定的 [v2 schema](../../scripts/verification/fixtures/acp-v2-schema.json)。使用外部构建目录时，按实际路径指定二进制。

```bash
bash scripts/cargo-rmcp-patched.sh test --locked -p peri-acp
bash scripts/cargo-rmcp-patched.sh build --locked -p peri-tui --bin peri
python3 scripts/verification/acp_v2_stdio.py "${CARGO_TARGET_DIR:-target}/debug/peri"
```

可追加 `--official-client /path/to/v2_one_shot_client`，用上游 Rust SDK 3.5.0 的独立客户端验证创建、发送、流式响应与关闭。

安装各包的依赖后，可在仓库根目录继续运行 SDK、MCP 反向交互和 Apps 的独立联测。Apps 默认检查未授权时拒绝挂载。只有注入会话授权服务的宿主能运行完整的资源与回调流程。

```bash
export PERI_BIN="$(realpath "${CARGO_TARGET_DIR:-target}/debug/peri")"
(cd npm-packages/@peri-sdk && bun scripts/check-acp-v2.ts "$PERI_BIN")
node peri-acp/tests/fixtures/run_0728_acp_e2e.mjs no_interaction_host
(cd side-projects/mcp-apps && bun run check:peri)
```

| 场景 | 验收条件 |
| --- | --- |
| 协商 | 低版本返回 `-32022` 与支持列表，缺少版本、混用旧字段和缺少身份返回 `-32602`。成功前不得开会话，失败后可重新握手。 |
| 会话 | 同一连接上并行运行两个会话，关闭其中一个不影响另一个。未知会话和未授权的内部方法均失败。 |
| 投递 | 输入确认与执行结束独立。相同幂等键跨重启可重试，不同正文复用同键须拒绝。 |
| 恢复 | `session/resume` 的回放以 `replay_complete` 和当前状态收尾。回复之后再发送暂存实时更新。活跃回合返回忙，等待 idle 后再请求。 |
| 交互 | 权限交互期间为 requires_action。拒绝不得执行工具，取消必须正确结算等待者。 |
| SDK | 使用 v2 能力协商，验证 Peri 扩展的输入队列、历史分页、改名和反向请求。 |

MCP 的版本号和 History Window 的版本号独立于 ACP。该矩阵不验证真实外部模型、远端数据库或多机接管。
