# 用真实 Peri 试跑客户端

在客户端根目录执行下列命令。需要 Node.js 22 或更新版本和可信的 Peri 可执行文件。已验证的是 [Peri agent-v5.8.0](https://github.com/KonghaYao/peri/releases/tag/agent-v5.8.0) 的 Linux x86_64 发行包，测试不需要用户的模型密钥。

```sh
export PERI_NSH_TEST_BIN="$(command -v peri)"
node --test --test-concurrency=1 tests/live/adapter.mjs tests/live/bridge.mjs
```

每个场景会启动独立的 Peri 子进程，使用临时 HOME、工作目录、设置和会话库。模拟模型只监听 127.0.0.1，按 Anthropic Messages SSE 格式返回预设内容。正常结束时删除临时目录。文件演练只在此目录写入 `test-write.txt`，prepare 强制 bypass，因此不经过审批。

| 范围 | 验收依据 |
| --- | --- |
| 流式对话 | 中文片段归并一致。重启后只读打开原会话，再直接恢复同一会话继续；标识不变，模型收到前文。 |
| 模型与图片 | 切换模型和思考力度后核对 ACP 配置，模拟模型收到目标模型标识和完整 PNG 字节 |
| 文件工具 | 验证 bypass 下 Write 和 Bash 直接执行，无 permission 事件，核对文件状态、命令输出和工具结果 |
| 插件 | 为测试账户登记无可执行代码的动态 MCP 定义，检查模型收到插件指引和开关写入结果 |
| 首次配置 | 空配置显式要求 setup，未提交模型请求 |
| 本机服务 | 使用实例标识测试同源 Web 请求和桌面配对请求，共同读取会话，验证工具直接执行、取消、模型连接关闭与同会话直接续聊 |

这里的 HTTP 用例用 Node 发送两种请求头。原生控件和网页交互需在实际界面另行检查。测试覆盖本地协议和会话行为，无法评估模型回答质量、真实计费、远端 MCP 或在线授权。

## 手动试用

```sh
nsh package --target web
PERI_NSH_TEST_BIN="$(command -v peri)" node tests/live/serve.mjs
```

打开终端打印的地址，在客户端连接本机 Peri。网页目录默认是 `.nsh/out/Peri`，可用 `--dist` 指定另一份打包目录。端口默认是 49168，`--port 0` 可为网页试跑自动选端口。结束时按 Ctrl+C。

- 发送普通消息会收到标明“本地模拟”的分段答复。上传小图片可查看模型侧收到的上下文。侧栏的 MCP 服务器列表读取当前活动会话；本文件不启动真实 MCP 服务，列表可能为空。
- 在新的对话中只输入“审批演练”，工具在 bypass 下直接写入临时目录。
- 只输入“停止演练”，中途点停止，然后继续发送普通消息。

服务端临时配置与浏览器、原生应用保存的客户端数据相互独立。建议在临时浏览器配置中使用合成测试内容。切勿将这里的测试服务开放给其他用户。
