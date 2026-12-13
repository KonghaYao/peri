# NSH 与 Mini 验证记录

2026-12-13，基于 [#770](https://github.com/KonghaYao/peri/pull/770) 的 `e7238e22`，引入 [#764](https://github.com/KonghaYao/peri/pull/764) 的 `5fb5854a` 客户端源码并在同一层重构。只对当前层的客户端和联调路径作结论。复现命令在[工作台说明](../../peri-nsh/README.md#开发与验收)。

## 路径与证据

| 场景 | 核验点 | 自动化入口 |
| --- | --- | --- |
| 冷启动与退出 | 客户端启动本机 Mini，等待鉴权完成。结束启动器后检查 supervisor 状态已清除，复用时不终止他人的实例。 | [服务与启动器](../../peri-nsh/tests/server.test.mjs) |
| 执行与核对 | 浏览器输入自然语言。Mini 在会话目录中写入 release.md 并回读。模型收到带行号的真实工具结果后逐行核对，浏览器展开参数和工具列表。 | [回环模型](../../peri-nsh/tests/model.py) |
| 待答恢复 | 等到问答出现再刷新，重新进入原会话，检查只调用了一次工具。提交单选与多选，要求模型收到精确答案。 | [浏览器流程](../../peri-nsh/tests/dogfood.py) |
| 取消与继续 | 暂停模型流并排队，用户停止后核对没有自动派发。手动取回并发送，正常回合结束后另验恰好一次派发和草稿保留。关闭客户端并重开，从数据目录恢复会话与回复。 | [回合协议](../../peri-nsh/tests/transport.test.mjs) |
| 窄屏与项目整理 | 390×844 打开抽屉。1440×960 通过真实指针移动项目、把会话放到空项目、改变栏宽、折叠、刷新并核对顺序与宽度。 | [拖放验证](../../peri-nsh/tests/drag.py) |
| 资料与本地恢复 | 在工作台创建笔记，取消引用后用 @ 选择，刷新恢复未发送草稿，再发送并核对模型收到的资料。 | [浏览器流程](../../peri-nsh/tests/dogfood.py) |

## 运行结果

- NSH 0.9.0（24aaed6）执行 `nsh check` 通过，`nsh test -j 4` 通过 118 项。Node.js 22.22.0 执行 `node --test --test-concurrency=1 tests/*.test.mjs` 通过 43 项。
- `nsh package --target web` 成功，使用该产物执行 `python3 tests/dogfood.py --chromium <本机 Chromium 路径>`。上述操作均通过，两次启动与退出均完成。截图及日志独立归档。
- `nsh package --target linux` 使用官方预编译宿主构建，`tar -dzf Peri.tar.gz` 与生成目录一致。执行环境没有 GTK 4、WebKitGTK 及图形显示，未启动原生窗口。
- 工程边界、TUI 组件与功能目录检查通过。全仓文件行数检查仍有 42 个既有文件超过 1000 行，本层新增源码与测试均低于上限。

## 运行条件与限制

- Linux x86_64，NSH 0.9.0，Chromium 141。浏览器通过可访问名称、键盘和真实鼠标驱动构建产物，未拦截前端接口、预写应用状态或注入页面。截图只使用隔离环境中的合成数据。
- 使用本机源码构建的 Swarm 和 Sandbox、真实数据库与工作区工具。运行环境禁止绑定 Unix socket，本次执行用独立测试适配器代替 PGBoxDB 0.2.0 的 CLI 控制步骤，以本地 TCP/SCRAM 驱动该发行包的数据库引擎。适配器未进入产品，常规复现使用官方 CLI。
- 模型端返回固定 Chat Completions 流，覆盖受控输入和工具结果，不能衡量在线模型质量。MCP 单次批准与拒绝、异常流、实例替换及外部实例复用另由合同与组件测试覆盖。
- 原生系统窗口、macOS 签名、Windows、官方 CLI 的 Unix socket 路径、真实在线模型及容器集群不在本次浏览器验收结论内。
