# ============================================================
# Peri TUI — 简体中文 (zh-CN) Translation File
# Key names must match en/main.ftl exactly.
# ============================================================

# ---- i18n 基础设施测试 key ----
test-hello = 你好，世界！
test-greeting = 你好，{ $name }！
ui-empty = 无

# ---- Command Descriptions ----

command-help-description = 列出所有可用命令
command-clear-description = 清空消息列表
command-exit-description = 退出应用
command-compact-description = 压缩对话上下文（结构化摘要 + 重新注入最近文件/Skills）
command-model-description = 打开模型选择面板（Provider + 级别 + Thinking）；带参数时直接切换别名（opus/sonnet/haiku）
command-login-description = 管理 Provider 配置（新建/编辑/删除）
command-cost-description = 查看当前会话费用和 token 消耗
command-context-description = 查看上下文使用率和会话统计
command-agents-description = 打开 Agent 选择面板
command-mcp-description = 管理 MCP 服务器连接
command-memory-description = 编辑用户/项目级 CLAUDE.md 记忆文件
command-history-description = 打开历史对话浏览面板
command-loop-description = 注册定时循环任务（自然语言描述，如 /loop 每隔5分钟提醒我喝水）
command-cron-list-description = 查看和管理定时任务
command-tasks-description = 查看 agent 线程和定时任务
command-plugin-description = 管理插件（浏览、安装、卸载）
command-config-description = 全局配置（autocompact、语言、系统提示词覆盖）
command-hooks-description = 查看 Hook 配置
command-effort-description = 查看或设置推理力度（low/medium/high/xhigh/max）
command-rename-description = 查看或修改当前会话标题
command-lang-description = 切换界面语言（如 /lang zh-CN）
command-setup-description = 打开配置向导，设置 Provider
command-agent-description = 设置 Agent 定义，切换不同的 Agent 角色

# ---- Command Execution Messages ----

# help command
help-available-commands = 可用命令：
help-alias-prefix = （别名: /{ $aliases }）
help-skills-count = Skills（{ $count } 个可用）: 输入 # 前缀查看
help-skills-empty = Skills: 将 .md 文件放入 .claude/skills/ 目录即可添加
help-shortcuts = 快捷键：Shift+Tab 切换权限模式 │ { $model_key } 切换模型 │ Shift+Enter 换行 │ Esc 退出 │ Ctrl+C 中断

# compact command
compact-agent-running = Agent 运行中，无法执行压缩

# history command
history-agent-running = Agent 运行中，无法打开历史面板

# model command
config-save-failed = 配置保存失败: { $error }
config-handle-missing = 配置不可用: { $handle } 未初始化
config-draft-conflict = 配置已变化，重新载入后再保存
config-runtime-sync-failed = 配置已保存，但运行端同步失败: { $error }
model-panel-active-provider-unavailable = 选中档位缺少可用的 Provider 或模型。部分 Responses 模型需要先填写上下文窗口。
config-reloaded = 配置已重新载入
config-reload-failed = 配置重新载入失败: { $error }

# effort command
effort-set = 推理力度已设为 { $effort }
effort-current = 当前推理力度: { $effort }
effort-usage = 用法: /effort low|medium|high|xhigh|max

# loop command
loop-usage = 用法: /loop <自然语言时间描述> <提示词>
loop-example = 例如: /loop 每隔5分钟提醒我喝水

# rename command
rename-no-session = 当前无活跃会话，无法重命名
rename-current-title = 当前标题: { $title }
rename-updated = 会话标题已更新为: { $name }
rename-failed = 重命名失败: { $error }
rename-untitled = （无标题）

# lang command
lang-switched = 语言已切换为 { $lang }
lang-available = 可用语言: { $langs }
lang-unsupported = 不支持的语言: { $lang }

# ---- Status Bar ----

statusbar-permission-dont-ask = Don't Ask
statusbar-initializing = 初始化中…
statusbar-preparing = 正在准备会话…
composer-submitting = 正在提交…
statusbar-permission-accept-edit = Accept Edit
statusbar-permission-auto = Auto Mode
statusbar-permission-bypass = Bypass
statusbar-coordinator = Coordinator
statusbar-copied = 已复制 { $count } 个字符
statusbar-no-agent = 无
statusbar-bg-indicator = [BG: { $count }]
statusbar-retrying = 重试 { $attempt }/{ $max } ({ $delay }s): { $error }
statusbar-mcp-connecting =  MCP ({ $connected }/{ $total })...
statusbar-mcp-ready =  MCP 就绪 ({ $total } 个服务器)
statusbar-mcp-failed =  MCP 失败: { $msg }

# ---- Status Bar Shortcut Hints ----

statusbar-hint-quit-pending =  再次按 Ctrl+C 退出，其他键取消 
statusbar-hint-popup =  Esc: 关闭 | Enter: 确认 
statusbar-hint-menu =  Esc: 关闭 | Tab: 导航 | Enter: 选择 
statusbar-hint-main =  /: 命令 | Shift+Enter: 换行 | Shift+Tab: 模式 

# ---- 会话恢复 ----

session-restoring = 正在恢复会话…

# ---- Welcome Page ----

welcome-title = Peri Agent Framework
welcome-divider = ────── 我能做什么？ ──────
welcome-feature-code = 让我帮你编写、调试或重构代码
welcome-feature-files = 管理文件和运行终端命令
welcome-feature-agents = 将任务委派给专业子 Agent
welcome-login-hint-1 = 请输入
welcome-login-hint-2 = 配置 API Key 开始使用
welcome-shortcuts = Enter 发送  |  Shift+Enter 换行  |  @ 提及文件
welcome-shortcut-quit = :退出
welcome-shortcut-stop = :停止
welcome-shortcut-newline = :换行
welcome-shortcut-mode = :模式
welcome-shortcut-model = :模型
welcome-skills-available = { $count } 个 skills 可用

# ---- Tips (18 items) ----

tip-0 = 按 / 输入命令，Tab 补全
tip-1 = Ctrl+C 中断 Agent，Shift+Tab 切换权限模式
tip-2 = Ctrl+T 切换模型（opus / sonnet / haiku），Ctrl+Shift+T 切换 Provider
tip-3 = Shift+Enter 在输入框中换行
tip-4 = 拖拽文件或图片到终端可自动附加到消息
tip-5 = 长按 Ctrl+V 粘贴剪贴板图片
tip-6 = Ctrl+U/D 滚动消息历史，↑/↓ 浏览输入历史
tip-7 = Ctrl+N/P 切换 Session，Ctrl+W 关闭
tip-8 = Esc 关闭弹窗或面板，Enter 确认选择
tip-9 = /compact 压缩上下文节省 token
tip-10 = /clear 清空当前对话
tip-11 = /model 切换 LLM 模型
tip-12 = /history 浏览历史对话记录
tip-13 = /loop 创建定时循环任务
tip-14 = /plugin 管理 Claude Code 插件
tip-15 = 在 .claude/skills/ 中添加自定义 Skills
tip-16 = 在 .claude/agents/ 中定义 SubAgent
tip-17 = 对复杂任务让 Agent 先制定计划再执行

# ---- Setup Wizard ----

setup-welcome-title =  ── Peri 设置 ── 欢迎
setup-choose-provider =  选择如何配置你的 Provider：
setup-source-custom-api = Custom API
setup-source-migrate = 从 Claude Code 迁移
setup-source-chatgpt = 使用 ChatGPT 订阅登录
setup-source-chatgpt-desc = 通过 Peri 自己的 OAuth，不导入 Codex 凭据
setup-chatgpt-title =  ── Peri 配置 ── ChatGPT 订阅
setup-chatgpt-intro = 使用 ChatGPT 订阅连接 Peri
setup-chatgpt-login-step = 01  在 Login 登录并保存 Provider
setup-chatgpt-login-detail =      使用 Peri 的 OAuth 授权；登录信息不在此页填写。
setup-chatgpt-model-step = 02  在 Model 配置当前档位
setup-chatgpt-model-detail =      首次配置填写模型；已知订阅模型默认使用 1M 上下文窗口。
setup-chatgpt-privacy =      不导入 Codex 凭据，也不在引导页修改配置。
setup-chatgpt-continue = 继续前往 Login
setup-chatgpt-cancel = 返回来源选择
setup-chatgpt-complete-model = 请在 /model 设置当前档位的 Provider、Model；若需窗口再填写，按 Esc 继续。
setup-chatgpt-login-hint = 请在 /login 登录并保存 Provider，随后在 /model 配置当前档位。
setup-source-preset = 供应商预设
setup-source-custom-desc = 手动输入 Provider 详情
setup-source-migrate-desc = 从 ~/.claude/ 导入配置
setup-source-preset-desc = 一键填入主流厂商的端点与四档模型
setup-key-confirm = 确认
setup-key-select = 选择
setup-key-quit = 退出
setup-configure-title =  ── Peri 设置 ── 配置 Providers
setup-submit = 提交
setup-key-edit-submit = 编辑/提交
setup-key-check = 勾选
setup-key-back = 返回
setup-edit-title =  ── 设置 ── 编辑: { $type } ({ $id })
setup-field-type = 类型
setup-field-id = ID
setup-field-base-url = 基础URL
setup-field-test-connectivity = 连通性
setup-hint-base-url-v1 = OpenAI Base URL 需要 /v1 后缀
setup-field-api-key = API密钥
setup-field-fable = Fable
setup-field-opus = Opus
setup-field-sonnet = Sonnet
setup-field-haiku = Haiku
setup-model-label = 模型
setup-label-key = 密钥：
setup-provider-anthropic = Anthropic
setup-provider-openai = OpenAI 兼容
setup-provider-openai-responses = OpenAI Responses
model-panel-edit-window-hint = 按 Enter 编辑该档的准确上下文窗口。
model-panel-context-window = 上下文窗口
model-panel-window-edit-controls = Enter 保存 · Ctrl+U 清空 · Esc 取消
model-panel-window-invalid = 请输入正的整数 tokens。
model-panel-provider-manage-hint = Ctrl+L 管理 Provider · 认证：/login
setup-confirm = 确认
setup-test-connectivity = 测试端点
setup-key-switch-type = 切换类型
setup-key-back-list = 返回列表
setup-complete-title =  ── 确认设置
setup-press-enter = 按
setup-to-start = 保存并启用配置
setup-save-failed = 设置未能保存。请检查配置文件和写入权限；若配置被外部修改，请重启后再试。
setup-no-key = (无密钥)
setup-no-providers = 未配置任何 Provider，请选择"Custom API"或从 Claude Code 导入。

setup-language-title = ── Peri 设置 ── 语言
setup-language-prompt = 选择界面语言：
setup-language-press-enter = 按 Enter 确认

setup-preset-title =  ── Peri 设置 ── 供应商预设
setup-preset-prompt =   选择供应商预设：

# ---- Config Panel ----

config-panel-title =  /config — 配置
config-beta-section = Beta · 新会话生效
# Beta flag 描述（key = beta-desc-<flag id>；缺失回退注册表 canonical 文本）
config-field-autocompact = Autocompact
config-field-compact-threshold = Compact 阈值
config-field-language = 语言
config-field-persona = Persona
config-field-tone = Tone
config-field-proactiveness = Proactiveness
config-field-cache-warning = 缓存警告
config-field-diff = 显示 Diff
config-field-1m-context = 1M 上下文
config-field-active-alias = 当前别名
config-field-permission-mode = 当前会话权限
config-value-on = 开
config-value-off = 关
config-streaming-value-streaming = streaming
config-streaming-value-block = 块式
config-streaming-value-none = 无
config-language-value-en = English
config-language-value-zh = 中文
config-saved = 配置已保存
panel-config-nav-hint =   ↑/↓::导航  Enter::切换  ←/→::切换  Esc::关闭

# Config panel groups
config-group-general = 通用
config-group-prompt-overrides = 提示词覆盖

# Config field descriptions
config-desc-autocompact = （开/关 — 上下文满时自动压缩）
config-desc-threshold = 50-99% — 自动压缩触发阈值
config-desc-language = en, zh-CN，或留空为自动
config-desc-persona = 覆盖系统提示词 persona（留空=默认）
config-desc-tone = 覆盖系统提示词 tone（留空=默认）
config-desc-proactiveness = low / medium / high — agent 主动性级别
config-desc-cache-warning = （开/关 — 在对话中显示最终缓存覆盖率过低警告）
config-desc-diff = （开/关 — 显示 Write/Edit 工具的内联 diff）
config-field-streaming = 渲染模式
config-desc-streaming = streaming / block / none — LLM 输出渲染粒度

# Scroll FPS
config-field-scroll-fps = 滚动帧率
config-fps-value-60 = 60fps
config-fps-value-30 = 30fps
config-fps-value-20 = 20fps

# ---- Login Panel ----

login-panel-title-browse =  /login — Provider 管理
login-panel-title-edit = /login — 编辑 Provider
login-panel-title-new = /login — 新建 Provider
login-panel-title-confirm-delete = /login — 确认删除
login-no-model = （未设置）
login-browse-plan-unchecked = ChatGPT plan · 打开编辑页查看状态
login-empty-hint =   （无 provider，按 Ctrl+N 新建）
login-confirm-delete-label =  确认删除
login-confirm-delete-question =  ？
login-key-new = :新建
login-key-delete = :删除
login-key-paste = :粘贴
login-confirm-delete = :确认删除
login-confirm-delete-warning =   此操作不可撤销。
login-confirm = 确认
login-model-defaults-source-missing = 未找到可复用的默认模型；请填写上表，或在 Model 面板配置
login-model-label = 默认模型
login-field-auth-mode = 认证方式
login-field-store = 凭据目录
login-field-account = 账号引用
login-field-subject = 身份
login-field-client-id = Client ID
login-section-basic = 基本信息
login-section-auth = 认证
login-section-advanced = 高级
login-status-label = 登录状态
login-auth-signed-in-no-email = 已登录
login-error-credentials-incomplete = 凭据引用不完整；请重新登录 ChatGPT 或采用已验证账号
login-auth-api-key = API key
login-auth-chatgpt-plan = ChatGPT plan
login-auth-actions = 认证操作
login-auth-endpoint-locked = 官方 endpoint，已锁定
login-auth-plan-endpoint-warning = 保存时会将自定义 Base URL 替换为官方 Responses endpoint。
login-auth-unchecked = ChatGPT plan · 尚未检查状态
login-auth-checking = 正在检查 ChatGPT 状态…
login-auth-starting = 正在启动 ChatGPT 登录…
login-auth-waiting = 等待浏览器回调…
login-auth-cancelling = 已停止等待，正在确认状态…
login-auth-signed-out = 此凭据目录尚未登录
login-auth-signed-in = 已登录：{ $identity }
login-auth-plan-enabled = Plan 推理权限：已授予
login-auth-plan-disabled = Plan 推理权限：未授予
login-auth-token-valid = 访问令牌有效期至：{ $time }（UTC）
login-auth-token-expiring = 访问令牌将在 { $time }（UTC）到期；使用时会自动刷新
login-auth-token-expired = 本地记录的访问令牌已于 { $time }（UTC）到期；使用时会自动刷新，仅在刷新失败时需要重新登录
login-auth-token-unknown = 无法确认访问令牌有效期
login-auth-identity-mismatch = 保存的凭据与已验证账号不一致；选择“使用此账号”采用
login-auth-identity-required = ChatGPT plan 凭据缺少已验证身份；请登录、查询状态或采用已验证账号
login-auth-identity-checking = 正在查询登录状态；完成后会自动采用已验证账号，请稍候保存
login-auth-identity-unchecked = 尚未检查登录状态；请先查询状态或登录 ChatGPT
login-auth-identity-signed-out = 此凭据目录尚未登录；请先登录 ChatGPT
login-auth-identity-incomplete = 已验证账号缺少可保存的身份；请重新登录
login-auth-identity-scope-changed = 登录状态与当前凭据目录/账号不一致；请先查询状态
login-auth-identity-status-failed = 无法确认登录状态（{ $reason }）；请重试查询状态或登录
login-auth-identity-outcome-unknown = 登录结果未知；请先查询状态
login-auth-credentials-missing = 此 Provider 已保存 ChatGPT 引用，但凭据目录当前未登录；运行时将失败，请重新登录
login-auth-logging-out = 正在注销…
login-auth-cancelling-logout = 已停止等待远端撤销，本地清理继续…
login-auth-local-cleared = 本地凭据已清除
login-auth-remote-revoked = 远端授权已撤销
login-auth-remote-unconfirmed = 远端撤销未确认
login-auth-logout-cleared-remote-revoked = 本地凭据已清除；远端授权已撤销
login-auth-logout-cleared-remote-unconfirmed = 本地凭据已清除；远端撤销未确认
login-auth-logout-uncleared-remote-revoked = 本地凭据未清除；远端授权已撤销
login-auth-logout-uncleared-remote-unconfirmed = 本地凭据未清除；远端撤销未确认
login-auth-outcome-unknown = 结果未知；请先查询状态，不要假定已登录或已注销
login-auth-unknown-query = 使用“查询状态”确认
login-auth-error-storage = 凭据目录不可用或权限不安全
login-auth-error-unavailable = ChatGPT 认证服务不可用
login-auth-error-denied = ChatGPT 登录被拒绝
login-auth-error-callback = 登录回调校验失败
login-auth-error-identity = 登录身份与此 Provider 引用不匹配
login-auth-error-generic = ChatGPT 认证失败
login-auth-ended = 登录已结束或被取消，请重新登录
login-auth-platform-unsupported = 此平台暂不支持 ChatGPT plan 凭据
login-auth-no-plan-scope = 已登录，但未授予直接 Plan 推理权限
login-auth-target-required = 请先设置凭据目录
login-auth-login = 登录 ChatGPT
login-auth-status = 查询状态
login-auth-use-account = 使用此账号
login-auth-logout = 注销
login-auth-cancel-logout-wait = 取消注销等待
login-auth-cancel = 取消登录
login-auth-title = ChatGPT 登录
login-auth-url-label = 授权 URL
login-auth-loopback-local-hint = 回调在本机（127.0.0.1）接收；SSH 或容器需要端口转发。
login-auth-open-browser = 打开浏览器
login-auth-copy-url = 复制链接
login-auth-browser-requested = 已请求打开浏览器
login-auth-browser-failed = 无法打开浏览器；可复制链接手动打开
login-auth-copy-failed = 无法复制链接
login-auth-url-copied = 已复制授权链接
login-auth-unsaved = ChatGPT 凭据已保存，但 Provider 配置尚未保存
login-auth-credentials-saved = ChatGPT 凭据已保存
login-auth-account-adopted = 已采用验证账号的身份
login-auth-detail-hint = ↑/↓ 选择 · Enter 执行 · Esc 取消登录
login-auth-logout-title = 确认注销 ChatGPT
login-auth-logout-confirm = 注销当前 ChatGPT 凭据？共享此凭据目录的 Provider：{ $providers }
login-auth-logout-scope-note = 不会删除 Provider 配置；已发送的请求不保证撤回。
login-auth-cancel-logout = 取消
login-auth-confirm-logout = 注销
login-auth-logout-hint = ←/→ 选择 · Enter 执行 · Esc 返回（默认取消）
login-auth-busy-save = 请先完成或取消认证操作，再保存配置
login-auth-busy = 另一个认证操作仍在进行中
login-auth-wait-before-edit = 认证进行中；请等待或取消后再修改目标
login-error-store-absolute = 凭据目录必须是绝对路径
login-error-account-reference = 凭据引用无效；请检查配置或重新登录
login-type-locked-hint = 已保存的类型，按 Enter 更改
login-type-change-title =  /login — 更改 Provider 类型
login-type-change-confirm = Enter：确认更改 · Esc：取消
login-type-change-impact = 绑定到此 Provider 的档位（{ $profiles }）保持原有绑定；模型与上下文窗口请在 Model 面板配置。
login-type-change-none = 无
login-save-summary = 保存：Provider { $id }
login-error-id-empty = Provider 名称不能为空
login-error-id-duplicate = Provider 名称已存在
login-error-profile-model-missing = 档位 { $alias } 没有可用模型；请填写对应默认模型，或在 Model 面板设置
login-error-profile-window-missing = 档位 { $alias } 缺少上下文窗口；请到 Model 面板设置
login-error-profile-provider-missing = 档位 { $alias } 的 Provider 绑定不可解析；请到 Model 面板重新选择
login-error-profile-resolver = { $alias } 无法解析：{ $error }；请到 Model 面板配置
login-warning-existing-unresolved = 已保存；以下档位此前就无法解析，请在 Model 面板修复：{ $aliases }
login-error-single-line = 单行字段不接受换行和控制字符
login-error-unknown-type = 已保存的 Provider 类型未知，请选择受支持的类型
login-error-authority = 配置 authority 不可用；检查配置源后重新打开 /login
login-error-provider = Provider 校验失败：{ $error }
login-error-provider-missing = 已保存的 Provider 已不存在；请重新载入并打开 /login。
login-conflict-reload-hint = 按 Ctrl+R 重新载入最新配置并放弃当前草稿。

# ---- HITL Popup ----

hitl-single-title =  ⚠ 工具审批 (1 项)
hitl-batch-title =  ⚠ 批量工具审批
hitl-approved = [批准]
hitl-rejected = [拒绝]
hitl-summary = 已选: { $approved } 批准 / { $rejected } 拒绝

# ---- AskUser Popup ----

ask-user-placeholder = 输入自定义内容...

# ---- App Messages ----

app-provider-ready = { $name } ({ $model }) 已就绪
app-not-configured = 未配置
app-empty = 无
app-no-api-key-warning = 警告: 所选 Provider 未配置 API Key
app-interrupted-resumed = 已强制中断
app-interrupt-done = 已中断
app-interrupted-background = 已强制中断
app-config-saved = 配置已保存
app-config-save-failed = 配置保存失败: { $error }
app-provider-activated = 已激活 Provider: { $name }
app-provider-created = 已新建并激活 Provider: { $name }
app-provider-saved = 已保存并激活 Provider: { $name }
app-provider-deleted = 已删除 Provider: { $name }
app-provider-name-empty = 保存失败：Provider 名称不能为空
app-agent-reset = Agent 已重置（未设置 agent_id）
app-agent-switched = Agent 已切换为: { $name } ({ $id })
app-agent-disconnected = Agent 连接异常断开，请重试发送消息
app-compact-no-context = 无可压缩的上下文（历史消息为空）
app-compact-no-provider = 压缩失败: settings 中未配置 LLM Provider
app-compact-compressing = 压缩上下文
app-compact-done = 上下文已压缩
app-compact-failed = 压缩失败: { $error }
app-compact-auto-cleared = 自动清理：释放了 { $count } 个工具调用结果
app-compact-limit-reached = 上下文压缩后仍超出限制，已停止自动继续。请使用 /compact 手动压缩或 /clear 清空历史。
app-model-switched = 模型已切换为: { $alias } ({ $effort } effort)
app-1m-context-enabled = 已启用 1M 上下文模式（context window: 1,000,000 tokens）
app-prompt-cache-low = Prompt cache 覆盖率 { $rate }% < 80% (req: { $req })
app-no-mcp-configured = 无 MCP 服务器配置（请在 .mcp.json 或 settings.json 中添加）
app-no-cron-tasks = 无定时任务
app-cron-deleted = 已删除定时任务: { $preview }
app-submit-attachments = { $input } [ { $count } 张图片 ]
app-no-provider-submit = 未配置 API Key，请输入 /login 配置 Provider
app-bg-task-done = [后台任务 { $id } 已完成] Agent: { $agent } | 工具调用: { $tools } | 耗时: { $duration }ms
app-bg-task-done-with-result = [后台任务 { $id } 已完成] Agent: { $agent } | 工具调用: { $tools } | 耗时: { $duration }ms\n结果:\n{ $result }
app-bg-task-failed = [后台任务 { $id } 执行失败] Agent: { $agent } | { $error }
app-bg-task-failed-with-error = [后台任务 { $id } 执行失败] Agent: { $agent }\n错误:\n{ $error }
app-bg-continuation = 正在回顾 { $count } 个后台 Agent 结果...

# ---- Panel Status Bar Hints ----

# Login panel
hint-login-browse = :导航
hint-login-edit = :编辑
hint-login-new = :新建
hint-login-delete = :删除
hint-login-close = :关闭
hint-login-field = :字段
hint-login-confirm = :确认
hint-login-paste = :粘贴
hint-login-toggle = :切换
hint-login-back = :返回

# Config panel
hint-config-field = :字段
hint-config-toggle = :切换
hint-config-save = :保存并关闭

# Model panel
hint-model-navigate = :导航
hint-model-confirm = :确认
hint-model-effort = :Effort
hint-model-close = :关闭

# Agent panel
hint-agent-select = :选择
hint-agent-confirm = :确认
hint-agent-cancel = :取消

# MCP panel
hint-mcp-navigate = :导航
hint-mcp-detail = :详情
hint-mcp-reconnect = :重连
hint-mcp-delete = :删除
hint-mcp-execute = :执行
hint-mcp-back = :返回
hint-mcp-close = :关闭

# ---- MCP Panel Content ----

mcp-server-count = { $count } 个服务器
mcp-section-project = 项目 MCP
mcp-section-project-path = 项目 MCP ({ $path })
mcp-section-user = 用户 MCP
mcp-section-user-path = 用户 MCP ({ $path })
mcp-section-plugin = 插件 MCP
mcp-no-servers = 未配置 MCP 服务器。编辑 .mcp.json 或 settings.json
mcp-panel-title = 管理 MCP 服务器
# Status
mcp-status-connected = 已连接
mcp-status-needs-auth = 需要认证
mcp-status-error = 错误
mcp-status-disabled = 已禁用
mcp-status-uninitialized = 未初始化
mcp-status-offline = 离线
# Auth
mcp-auth-authenticated = 已认证
mcp-auth-none = 无
# Labels
mcp-label-status = 状态:
mcp-label-auth = 认证:
mcp-label-url = URL:
mcp-label-config-location = 配置位置:
mcp-label-plugin = 插件
mcp-label-plugin-source = 插件 - { $source }
mcp-label-capabilities = 能力:
mcp-label-tools = 工具:
mcp-label-tools-count = { $count } 个工具
# Capabilities
mcp-capability-tools = 工具
mcp-capability-resources = 资源
# Actions
mcp-action-hide-tools = 隐藏工具
mcp-action-view-tools = 查看工具
mcp-action-reauthenticate = 重新认证
mcp-action-clear-auth = 清除认证
mcp-action-reconnect = 重新连接
mcp-action-disable = 禁用
mcp-action-enable = 启用
# OAuth Messages
mcp-oauth-completed = [i] OAuth 授权完成: { $server }
mcp-oauth-failed = [i] OAuth 授权失败: { $server } - { $error }
mcp-oauth-restored = [i] 已使用已保存凭证连接: { $server }
mcp-clear-auth-ok = [i] OAuth 凭证已清除: { $server }
mcp-clear-auth-failed = [i] 清除 OAuth 凭证失败: { $server }
mcp-action-ok = [i] 操作完成: { $server }
mcp-action-failed = [i] 操作失败: { $server }

# Plugin panel
hint-plugin-uninstall = :确认卸载
hint-plugin-cancel = :取消
hint-plugin-delete = :确认删除
hint-plugin-add = :添加
hint-plugin-exit-search = :退出搜索
hint-plugin-tab = :Tab
hint-plugin-install = :安装
hint-plugin-remove = :Remove
hint-plugin-navigate = :导航
hint-plugin-execute = :执行
hint-plugin-back = :返回列表
hint-plugin-select = :选择
hint-plugin-search = :搜索

# Cron panel
hint-cron-confirm-delete = :确认删除
hint-cron-navigate = :导航
hint-cron-toggle = :切换
hint-cron-delete = :删除
hint-cron-close = :关闭

# Status panel
hint-status-tab = :切换Tab
hint-status-close = :关闭

# History panel
hint-history-confirm-delete = :确认删除
hint-history-exit-search = :退出搜索
hint-history-close = :关闭

# Hooks panel
hint-hooks-navigate = :导航
hint-hooks-close = :关闭

# Memory panel
hint-memory-select = :选择
hint-memory-edit = :编辑
hint-memory-close = :关闭

# ---- Plugin Panel Messages ----

app-plugin-updating = 正在更新 marketplace: { $name }
app-plugin-delete-failed = 删除失败: { $error }
app-plugin-add-failed = 添加失败: { $error }
app-plugin-added = Marketplace 已添加: { $name } (正在获取内容...)

# ---- 面板确认目标守卫 ----

# 确认期间被确认的对象消失（退出确认时按稳定身份定位失败）；操作未执行。
app-confirm-target-missing = 确认的目标已不存在: { $target }

# 后台 Agent 管理栏
bg-bar-focus-hint = 按 Esc 退出聚焦

# ---- 模型面板 ----

model-panel-title =  选择模型 
model-panel-selection-legend = ● 生效 · ❯ 选中
model-panel-description =   切换模型。仅对当前会话生效。
model-field-max-token = 最大 Token
model-field-effort = 推理力度
model-field-1m-context = 1M 上下文
model-effort-low = 低
model-effort-medium = 中
model-effort-high = 高
model-effort-xhigh = 超高
model-effort-max = 最大
panel-model-nav-hint =   ↑/↓::选择  Enter::激活  Tab::左右  →/←::改值  Esc::退出/关闭
panel-model-inline-toggle-hint =   Enter 切换

# ---- 状态面板 ----

status-panel-title =  状态 
status-tab-cost = 费用
status-tab-context =  上下文
status-label-duration = 会话时长
status-label-input-tokens = 输入 Tokens
status-label-output-tokens = 输出 Tokens
status-label-cache-create = Cache 创建
status-label-cache-read = Cache 读取
status-label-llm-calls = LLM 调用次数
status-label-estimated-cost = 估算费用
status-label-current-model = 当前模型
status-label-context = 上下文
status-label-used = 已用
status-label-messages = 消息
status-label-tools = 工具
status-empty-data = 暂无请求数据
panel-status-nav-hint =   ←/→::切换  Esc::关闭

status-tab-service =  服务
status-label-provider = 提供商:
status-label-model = 模型:
status-label-permission = 权限:
status-label-cpu = CPU:
status-label-memory = 内存:
status-label-mcp = MCP:
status-label-cron = Cron:
status-label-cwd = 工作目录:
status-label-total-vms = 视图总数:
status-label-user-turns = 用户轮次:
status-label-assistant-turns = 助手轮次:
status-label-tool-calls = 工具调用:
status-label-subagent-groups = 子代理组:
status-label-system-notes = 系统注释:

# ---- Agent 面板 ----

agent-panel-title-none =  Agent 选择 (无) 
agent-panel-title =  Agent 选择 
agent-panel-none-label = 无 Agent（默认）
agent-panel-empty-hint = 在 .claude/agents/ 目录中添加 Agent 定义文件
panel-agent-nav-hint =   ↑/↓::导航  Enter::关闭  Esc::关闭

# ---- Agent 会话信息面板 ----

agent-panel-title-session =   当前 Agent 会话
agent-label-provider = 提供商
agent-label-model = 模型
agent-label-permission-mode = 权限模式
agent-label-cwd = 工作目录
agent-label-messages = 消息数
agent-label-total-messages = 总消息数
agent-subagents-count =   子 Agent（{ $count }）
agent-no-subagents =   此会话中未派生子 Agent
agent-collapsed = （已折叠）
agent-expanded = （已展开）
agent-message-count =   { $count } 条消息

# ---- Hook 面板 ----

hooks-panel-title-none =  Hook 配置 (无) 
hooks-panel-title =  Hook 配置 
hooks-configured-count = 已配置 { $count } 个 hook
hooks-readonly-hint = 此面板为只读。要添加或修改 hook，请编辑插件的 hooks.json。
hooks-no-hooks =   未配置 hook。
hooks-no-hooks-hint =   Hook 可通过插件 hooks/hooks.json 添加。
panel-hooks-nav-hint =   ↑/↓::导航  Enter::关闭  Esc::关闭
hook-event-before-tool = 工具执行前
hook-event-after-tool = 工具执行后
hook-event-after-tool-fail = 工具执行失败后
hook-event-before-auto-mode = 自动模式决策前
hook-event-user-submit = 用户提交提示词时
hook-event-session-start = 新会话开始时
hook-event-session-end = 会话结束时
hook-event-agent-stop = Agent 停止时
hook-event-agent-stop-fail = Agent 运行失败时
hook-event-parallel-tools-done = 所有并行工具完成时
hook-event-subagent-start = SubAgent 开始时
hook-event-subagent-stop = SubAgent 停止时
hook-event-before-compact = 上下文压缩前
hook-event-after-compact = 上下文压缩后
hook-event-needs-input = Agent 需要用户输入时

# ---- 主题面板 ----

theme-desc = 切换配色主题
theme-title = 主题
theme-preview = 预览
theme-list = 主题列表
theme-confirm = 确认
theme-cancel = 取消
theme-current = 当前
theme-source-builtin = 内置
theme-source-file = 文件
theme-switched = 主题已切换
theme-navigate = 浏览

# ---- 历史浏览器 ----

thread-browser-title = 恢复会话
thread-browser-search-placeholder = 搜索…
thread-browser-empty =   （暂无对话）
thread-browser-no-match =   （无匹配对话）
thread-browser-untitled = （无标题）
thread-browser-time-just-now = 刚刚
thread-browser-time-minutes = { $count } 分钟前
thread-browser-time-hours = { $count } 小时前
thread-browser-time-days = { $count } 天前
panel-threads-header-hint =   Enter::继续 · v::查看历史 · Esc::关闭
panel-threads-nav-hint =   ↑/↓::选择  Enter::继续  v::查看  Tab::范围  d::删除  Esc::关闭
panel-threads-confirm-hint =   Enter::confirm  Esc::cancel

# ---- Rewind 弹窗 ----

rewind-title = 回滚
rewind-msg-count = ({ $count }条消息)
rewind-mode-messages = 1. 回到此 prompt
rewind-mode-files = 2. 回到此 prompt + 恢复文件
rewind-mode-confirm = ⚠ 确认: 恢复文件?
rewind-files-to-restore = 将恢复的文件:
rewind-confirm-hint = Enter 确认, Esc 取消
rewind-write-op = Write → 删除+Git restore
rewind-edit-op = Edit → 恢复
# ---- Rewind v2（弹窗与消费者文案）----
rewind-executing = 正在回退…
rewind-budget-title = 回退将撤销 { $count } 个文件改动：
rewind-budget-more = ... 还有 { $count } 项
rewind-budget-confirm-hint = Enter 确认回退 · Esc 返回候选
rewind-query-failed = 查询失败: { $error }
rewind-loading = 正在加载回退候选…
rewind-empty = 无可回退的消息。
rewind-empty-hint = 完成一轮对话后双击 Esc 即可回滚。
rewind-title-count = 回退到（{ $count }）
rewind-enter-hint = Enter 回退 · Esc 关闭
rewind-error-no-client = ACP client 未初始化，无法查询回退候选
rewind-error-no-session = 无活动会话，无法查询回退候选
rewind-error-query-failed = 候选查询失败: { $error }
rewind-error-budget-missing = rewind-preview 响应缺少 file_changes 数组
rewind-error-path-missing = 预算项缺少 path
rewind-execute-failed = 回退执行失败: { $error }

# ---- OAuth 弹窗 ----

oauth-title =  OAuth 授权 — { $server } 
oauth-prompt = 选择「打开浏览器」开始授权，授权完成后将授权码粘贴到输入框提交：
oauth-callback-label = 授权码 > 
oauth-btn-open = 打开浏览器
oauth-btn-copy = 复制链接
oauth-btn-cancel = 取消
oauth-hint-btn-focus =   ←→: 选择按钮  |  Enter: 激活  |  Tab: 输入授权码  |  Esc: 取消
oauth-hint-input-focus =   粘贴授权码后 Enter 提交  |  Tab: 切回按钮  |  Esc: 取消
oauth-copied-hint =   ✓ 授权链接已复制（可在浏览器打开）
oauth-opened-hint =   已在浏览器打开授权页（未弹出可复制链接）

# ---- Login 面板 ----

login-field-name = 名称
login-field-type = 类型
login-field-base-url = 基础 URL
login-field-api-key = API 密钥
login-field-fable-model = Fable 模型
login-field-opus-model = Opus 模型
login-field-sonnet-model = Sonnet 模型
login-field-haiku-model = Haiku 模型

# ---- 配置面板补充 ----

config-lang-display-en = English
config-lang-display-zh = 简体中文
config-lang-display-auto = auto
config-streaming-display-streaming = streaming
config-streaming-display-block = block
config-streaming-display-none = none
config-proactiveness-display-low = low
config-proactiveness-display-medium = medium
config-proactiveness-display-high = high

# ---- 命令输出 ----

command-channel-desc = 管理 MCP 频道连接: open <source> / close / status
command-channel-usage = 用法: /channel open <source> | /channel close | /channel status
command-channel-not-init = Channel 系统未初始化
command-channel-unavailable = 服务器 { $server } 不支持 channel 功能或未连接
command-channel-opened = 频道已开启: { $source }
command-channel-all-closed = 所有频道已关闭
command-channel-closed = 频道已关闭: { $server }
command-channel-no-channels = 没有开启的频道。使用 /channel open <source> 开启
command-channel-list-header = 已开启的频道:
command-channel-list-item =   { $source }
command-bg-usage = 用法: /bg <命令描述>
    例如: /bg 用中文搜索 Rust 2026 roadmap 最新进展
command-loop-usage = 用法: /loop <自然语言时间描述> <提示词>
    例如: /loop 每隔5分钟提醒我喝水
command-plugin-add-failed-detail = 添加 marketplace 失败: { $error }
command-plugin-install-failed = 安装插件失败: { $error }
command-plugin-update-failed = 更新 marketplace 失败: { $error }
command-agent-reset = Agent 已重置（未设置 agent_id）
command-agent-switched = Agent 已切换为: { $name } ({ $id })
command-lang-current-suffix =  (当前)
command-config-save-failed = 配置保存失败: { $error }
command-plugin-help = 用法:
    /plugin                                    — 打开插件面板
    /plugin marketplace add <url>              — 添加市场源
    /plugin install <name>@<marketplace>       — 安装插件
    /plugin marketplace update <name>          — 更新市场缓存

# ---- 消息渲染 ----

render-batch-all-failed = { $count } 个 agent 失败
render-batch-partial = { $done } 个 agent 已完成，{ $failed } 个失败
render-batch-done = { $count } 个 agent 已完成
render-status-failed = 失败
render-status-done = 完成
render-tool-uses = · { $count } 次工具调用
render-user-answered = 用户回答了 Peri 的问题：
render-thought-for = 思考了 { $count } 字符
render-more-lines = … 还有 { $count } 行
render-todo-summary = { $done }/{ $total } 任务
render-todo-summary-active = { $done }/{ $total } 任务 · { $active }
render-agent-header = Agent

# ---- 消息区 Spinner ----

msg-spinner-tokens = · ↓ { $count } tokens
msg-spinner-brewed =   ✻  处理耗时 { $duration }
msg-keepgoing = 继续
msg-copy-md = 复制
genui-run-unsupported = gen-ui：TUI 不支持 @Run、Query 和 Mutation。
genui-open-url-unsupported = gen-ui：TUI 不支持 @OpenUrl。
genui-action-failed = gen-ui 动作失败：{ $error }
genui-partial-state-unsupported = gen-ui：块仍在流式生成，状态操作暂不可用。
msg-tip-prefix =   ⎿  提示: 
msg-todo-available =  (可开始)


# ---- @image 行（image-p0-p1-spec §4 T4）----
# 用户气泡 `@image <path>` 行的 meta 行文案；$name 为文件名（hover 时为绝对路径），
# $size 为人类可读大小（user-image-size-*）或缺失文案（user-image-missing）。
user-image-meta = [Image: { $name } · { $size }]
user-image-missing = 缺失
user-image-size-bytes = { $count } B
user-image-size-kb = { $count } KB
user-image-size-mb = { $count } MB
user-image-open-failed = 打开图片失败

# ---- 粘贴图片附件（上传式附件，无文件名，按粘贴顺序编号）----
# $index 为附件在同批提交中的序号（1 起）；composer 标签与消息区记录共用同一编号。
attachment-image-name = 图片 { $index }
# $size 为人类可读大小（user-image-size-*）。
user-attachment-image-meta = [图片] { $name } · { $size }
# 超出展示预算的工具结果图片：$index 从 1 起，$mime 为媒体类型。
tool-image-meta = [图片 { $index }] { $mime }
# 有图源但当前帧放不下像素：1 行可点击标签。$index 从 1 起。
tool-image-encoding = [图片 { $index }] 编码中… · 点击或按 Enter 打开
# $index 从 1 起，$mime 为媒体类型。
tool-image-over-budget = [图片 { $index }] { $mime } · 超出内联行预算 · 点击或按 Enter 打开
# 终端无内联图片协议（或缺单元格尺寸）：终态文案，不会停在「编码中」。
# $index 从 1 起，$mime 为媒体类型。
tool-image-no-graphics = [图片 { $index }] { $mime } · 当前终端不支持内联图片
# 服务端为控制展示体积而未下发的工具结果图片：$count 为省略张数，
# 文本占位 `[image: mime]` 仍保留在工具输出里。
tool-image-omitted = [图片过大未展示：{ $count } 张]

# ---- 图片预览浮层（image-p0-p1-spec §7 T7）----
# 上下文 overlay 预览：meta 行（$w/$h 为像素尺寸，JPEG/GIF/WebP 未解析时为 0）、
# 解码中行、手工路径降级提示、校验/解码失败固定文案（不显示原因细节）。
image-preview-meta = [Image: { $name } · { $w }×{ $h } · { $size } · { $mime }]
image-preview-loading = [Image: { $name }]
image-preview-degraded = 仅受管理目录（~/.peri/images）内的图片可自动预览
image-preview-error = 无法预览此图片
image-preview-no-protocol = 当前终端无法进行图片像素渲染（缺少图形协议或单元格尺寸），仅显示文本信息

# ---- 缩放查看器（image_viewer，spec §2）----
# 标题、工具栏动作、比例标签、等待/失败/降级状态，以及图形后端无法自动清理时
# 的说明。按钮文本保持短标签，便于窄窗口工具栏排布。
image-viewer-title = 图片查看器 · { $name }
image-viewer-upload-name = 上传的图片
image-viewer-action-zoom-out = −
image-viewer-action-zoom-in = +
image-viewer-action-fit = 适应
image-viewer-action-close = ×
image-viewer-zoom-percent = { $percent }%
image-viewer-status-loading = 正在加载图片…
image-viewer-status-error = 无法打开此图片
image-viewer-status-no-protocol = 当前终端无法进行图片像素渲染，请关闭查看器继续
image-viewer-status-too-small = 窗口太小，无法显示图片
image-viewer-cleanup-repaint = 当前终端的图形协议无法保证自动清理，请先重绘该区域再继续
image-viewer-unverified-cleanup = 当前终端的全屏图片清理路径尚未验收，已保留行内图片
image-inline-too-wide = 图片超出可见宽度，点击打开查看器
# 有图源但当前帧放不下像素的用户附件：1 行可点击标签替代缩略图。
image-inline-over-budget = [图片超出内联预览行数 · 点击或按 Enter 打开]
# 退化态查看器（终端放不下外框）：保留可见的关闭入口。
image-viewer-close-hint = 按 Esc 或点击任意位置关闭

# ---- 消息条目状态后备文案（spec §4.1：符号的文本后备）----
msg-status-running = 运行中
msg-status-done = 完成
msg-status-failed = 失败
msg-status-needs-approval = 需要审批
msg-status-collapsed = 已折叠
msg-status-expanded = 已展开
msg-status-queued = 排队中
msg-user-prompt = 你
msg-assistant-prompt = Perihelion
msg-status-loading = 加载中
msg-new-output = 新输出
render-group-failed-count = { $count } 个失败
render-group-steps = { $count } 项过程
render-group-thought = 思考
render-group-note = 通知
render-group-reminder = 提醒

# ---- Interaction block（§6.8，Slice 4）----
# inline transcript block 与 AskUser 面板 / HITL 弹窗双轨（D5）——
# result 文案为纯文本（无符号），渲染层负责状态符号与颜色。

render-interaction-title-permission = 需要批准
render-interaction-title-ask-user = 询问用户
render-interaction-question-permission = { $verb } 想要运行：{ $summary }
render-interaction-tool-unknown = 未知工具
render-interaction-allow-once = 允许一次
render-interaction-deny = 拒绝
render-interaction-result-allowed-once = 已允许一次
render-interaction-result-denied = 已拒绝
render-interaction-result-answered = 已回答
render-interaction-result-rejected = 已拒绝
# AskUser completed block：自由文本/多选拼接的答案（不匹配任何预设选项）。
render-interaction-selected = 已选：{ $result }
# AskUser completed block：多问调用的已答复问数（inline 只展示首问）。
render-interaction-answered-questions = 已答复 { $count } 问
# AskUser Collapsed 单行：问题 header + 答案。
render-interaction-collapsed-ask-user = { $header }：{ $result }

# ---- Composer（§10）----

composer-attachments = @ { $count } 个文件
# 图片附件（§粘贴图片）：$name 为 `attachment-image-name`，多张带数量与前若干名称。
composer-image-attachment = [图片] { $name }
composer-image-attachments = [图片] ×{ $count } · { $names }
composer-plugin-selections = 插件: { $plugins }
composer-context-usage = { $pct }% ctx
composer-context-usage-unknown = ctx 未知

# ---- 消息视图占位符 ----

msg-placeholder-image = [图片]
msg-placeholder-document = [文档: { $name }]

# ---- 应用杂项 ----

app-cli-no-input = 无输入 prompt。用法: peri -p "你的问题" 或 echo "问题" | peri -p
app-thread-deleted = 已删除对话: { $title }
app-memory-project = 项目说明
app-memory-user = 用户全局

# ---- 状态栏补充 ----

statusbar-rewind-wait =  Agent 运行中，请等待后再撤销 
statusbar-rewind-pending =  再按 ESC 回滚对话 
statusbar-rewind-action = 回滚对话
statusbar-rewind-other-key = 其他键
statusbar-rewind-move = 移动
statusbar-rewind-switch-file = 切换回退文件

# ---- Common (P0) ----
common-loading = 正在加载
common-esc-close =   Esc: close
common-empty =   (empty)

# ---- Setup Wizard (P0) ----
setup-no-provider = 未配置 Provider · Agent 功能暂不可用
setup-config-hint-title = 可通过以下任一方式完成配置：
setup-close-hint = Enter::close · Esc::close
setup-step-1 =   1. 进入主界面后打开 Login 页面配置 API Key
setup-step-2 =   2. 或打开 Settings 页面调整 Provider 配置
setup-step-3 =   3. 或手动编辑 
setup-skip-hint = Enter::skip · Esc::close
setup-wizard-title =  Setup Wizard 
setup-welcome = 欢迎使用 Peri TUI

# ---- Notifications (P0) ----
paste-truncated = 粘贴已截断至 { $max } 字符
paste-in-progress = 正在处理剪贴板粘贴，请稍候
paste-image-failed = 无法粘贴图片：PNG 无效或超过 20 MiB
paste-terminal-hint = 这里读不到本机剪贴板——请用终端原生粘贴（Cmd+V / Ctrl+Shift+V）
submit-blocked = 当前请求运行中，稍后再执行该命令
submit-plugin-selection-unavailable = 插件选择需要更新的 Agent；草稿与选择已保留
export-success = 已导出消息文本：{ $path }
export-fail = 导出消息文本失败：{ $error }
cancel-request-sent = 已发送取消请求
bg-task-notify-completed = [✓] { $name } 完成 ({ $duration }s)
bg-task-notify-failed = [✗] { $name } 失败 ({ $duration }s)

# ---- Thread Load (P0) ----
thread-switch-confirm-title = 切换 thread 确认
thread-switch-bg-tasks-message = 当前 thread 有 { $count } 个后台任务仍在运行
thread-switch-task-counts =   { $shell } shell  { $agent } agent  { $workflow } workflow
thread-switch-bg-note = 切换会先关闭当前会话并停止可取消的任务；需要交接的独立任务可能阻止切换。已保存的历史会保留。

# ---- System Reminders (P0) ----
reminder-cron-task = Cron 任务
reminder-bg-task = 后台任务
reminder-fork-mode = Fork 模式
reminder-context-compaction = 上下文压缩
reminder-system-prompt = 系统提示
reminder-trust-boundary = 信任边界
reminder-tool-reminder = 工具提醒
reminder-subagent-result = 子Agent 结果
reminder-system-reminder = 系统提醒
reminder-legacy-marker = 旧版提醒
reminder-required-marker = 必达提醒
reminder-structured-marker = 系统提醒
reminder-legacy-source = 旧版历史
reminder-relayed-from = 转发自子任务 { $name } · 由该子任务继续处理
channel-wechat = 微信
channel-feishu = 飞书
channel-dingtalk = 钉钉

# ---- Common (P1) ----
common-no-matches =   (no matches)
common-na = —
common-on = ON
common-off = OFF

# ---- Panel Titles ----
panel-title-model = Model
panel-title-login = Login
panel-title-agent = Agent
panel-title-hooks = Hooks
panel-title-config = Config
panel-title-threads = Threads
panel-title-mcp = MCP
panel-title-plugin = Plugin
panel-title-cron = Cron
panel-title-status = Status
panel-title-memory = Memory
panel-title-tasks = Tasks
panel-title-workflow = Workflow
panel-title-ask-user = Ask User
panel-title-theme = Theme
panel-title-subagent-detail = SubAgent 详情
panel-title-shell-detail = Shell 详情
panel-title-goal = Goal

# ---- Panel Descriptions ----
panel-desc-model = Model 别名选择
panel-desc-login = Provider 凭证管理
panel-desc-agent = SubAgent 定义
panel-desc-hooks = Hook 事件
panel-desc-config = PeriConfig 编辑器
panel-desc-threads = 历史对话浏览器
panel-desc-mcp = MCP 服务器池
panel-desc-plugin = 已安装插件
panel-desc-cron = 定时任务
panel-desc-status = 服务快照
panel-desc-memory = 持久化记忆
panel-desc-tasks = 后台任务
panel-desc-workflow = Workflow 运行
panel-desc-ask-user = Agent 用户提问（自动打开）
panel-desc-theme = 配色方案选择
panel-desc-subagent-detail = SubAgent 嵌套消息详情
panel-desc-shell-detail = 后台 Shell 任务详情
panel-desc-goal = 当前 Goal 详情
goal-status-active = 进行中
goal-status-complete = 已完成
goal-status-blocked = 已阻塞
goal-detail-status = 状态
goal-detail-continuations = 主动接续次数
goal-detail-blocked-reason = 阻塞原因
goal-detail-empty = 当前会话没有可用的 Goal。
subagent-detail-not-found = 未找到该 SubAgent — 会话可能已重置。
subagent-preview-omitted = 部分临时预览已释放；可查看已保存的子会话历史。
subagent-history-open-hint = h：查看子会话历史（含多次运行）
subagent-history-title = 已保存的子会话历史（含多次运行）
subagent-history-tool-error = 工具结果（失败）
subagent-history-page-keys = [ / ]：更早 / 更新一页 · Tab：选择大条目 · Enter：读取 · r：刷新 · h/Esc：返回预览
subagent-history-body-keys = n：下一块 · p：从头读取 · b：返回历史页 · h/Esc：返回预览
subagent-history-loading = 正在读取已保存的历史…
subagent-history-empty-page = 本页没有可展示内容。有后续页时可用 [ / ] 继续。
subagent-history-large-entry = 大型历史条目
subagent-history-invalid-response = 历史响应已失效或不属于当前快照，请按 r 重新打开。
subagent-history-page-too-large = 本页超过展示预算，未保留其内容。
shell-detail-not-found = 未找到该 Shell 任务 — 可能已结束或会话已重置。
shell-detail-no-output = 运行中的 Shell 任务不会向 TUI 推送输出流。
shell-detail-running = 运行中…
shell-detail-output-preview = 输出预览
shell-detail-status-running = 状态：运行中
shell-detail-status-succeeded = 状态：成功
shell-detail-status-failed = 状态：失败
shell-detail-status-cancelled = 状态：已取消
bg-task-unknown-kind = 未知的后台任务类型 — 未打开抽屉。
bg-task-status-lost = 连接中断
bg-task-status-reconciling = 正在重连
bg-task-status-running = 运行中
bg-task-status-pending-delivery = 待投递
bg-task-status-completed = 已完成
bg-task-status-failed = 失败
bg-task-status-cancelled = 已取消
bg-task-status-unknown = 未知
workflow-run-not-synced = 所选 Workflow 运行不在当前快照中（可能已结束或尚未同步）。


# ---- Cron Panel ----
panel-cron-stats =   { $configured } 个已配置，{ $enabled } 个已启用
service-projection-startup = 当前显示启动配置的插件与 Hooks；会话 MCP 和定时任务数据需要活跃会话。
service-projection-no-client = 服务数据不可用：未连接 ACP 客户端。
service-projection-session-unavailable = 会话正在切换或尚未就绪，服务数据暂不可用。
service-projection-failed = 服务数据刷新失败：{ $detail }
panel-cron-action-failed = 定时任务操作失败：{ $detail }
panel-cron-outcome-unknown = 定时任务结果未知（已尝试重新读取列表）：{ $detail }
panel-cron-no-client = 定时任务操作需要连接 ACP 客户端。
panel-cron-no-session = 定时任务操作需要活跃会话。
panel-cron-confirm-hint =   Enter::confirm  Esc::close
panel-cron-nav-hint =   ↑/↓::navigate  Enter::toggle  Esc::close
panel-cron-empty =   暂未配置定时任务
panel-cron-empty-hint =   让 Agent 帮你设置定时任务
panel-cron-next-fire =      next: { $time }
panel-cron-status-on = ON
panel-cron-status-off = OFF
panel-cron-status-format = [{ $status }]
panel-cron-loading =   正在读取定时任务…
panel-cron-unavailable =   定时任务暂不可用：需要活跃会话。
panel-cron-failed =   定时任务读取失败：{ $detail }
panel-cron-stale =   定时任务读取失败，显示上次成功结果（过期）：{ $detail }

# ---- 底部计划行 ----
bg-task-cron-enabled = 已启用
bg-task-cron-paused = 已暂停
bg-task-cron-enabled-count = { $count } 已启用
bg-task-cron-paused-count = { $count } 暂停
bg-task-cron-next = 下次 { $time }
bg-task-cron-no-next = 无下次时间
bg-task-cron-unavailable = 计划暂不可用
bg-task-cron-failed = 计划读取失败：{ $detail }
bg-task-cron-stale = 计划读取失败，显示上次成功结果：{ $detail }
bg-task-cron-stale-mark = 过期
bg-task-cron-stale-reason = 上次读取失败，显示的是过期只读值
bg-task-cron-retry = 重试
bg-task-cron-target-gone = 计划已不存在：{ $target }

# ---- 计划读取状态（/tasks 与 Status 面板共用）----
panel-cron-read-only-hint =   ↑/↓::navigate  Esc::close  （读取失败后保留的只读值）
panel-cron-read-only-action = 定时任务读取失败后保留的是过期只读值，不能启停或删除；请先重新读取。
panel-tasks-cron-unknown = 未知
panel-tasks-cron-loading =   Cron：正在读取计划…
panel-tasks-cron-unavailable =   Cron：暂不可用
panel-tasks-cron-failed =   Cron 读取失败：{ $detail }
panel-tasks-cron-stale =   Cron：过期只读值（上次刷新失败：{ $detail }）
status-cron-loading = 读取中…
status-cron-unavailable = 不可用
status-cron-failed = 读取失败

# ---- MCP Panel ----
panel-mcp-phase-pending = pending
panel-mcp-phase-initializing = initializing
panel-mcp-phase-ready = ready
panel-mcp-phase-failed = failed
panel-mcp-pool-label =   MCP Pool: 
panel-mcp-connected =    { $connected }/{ $total } 已连接
panel-mcp-empty =   暂未配置 MCP 服务器
panel-mcp-empty-hint =   通过 ~/.claude/settings.json (mcpServers) 添加服务器
panel-mcp-needs-auth =  [需要授权]
panel-mcp-installed-col-name = 名称
panel-mcp-installed-col-transport = 传输
panel-mcp-installed-col-tools = 工具
panel-mcp-installed-col-skills = 技能
panel-mcp-installed-col-version = 版本
panel-mcp-installed-col-status = 状态
panel-mcp-list-hint =   Enter: 查看详情  |  Tab: 切换页签  |  Esc: 关闭
panel-mcp-oauth-hint =   Enter: 查看详情  |  Esc: 关闭
panel-mcp-tab-installed = 已安装
panel-mcp-tab-market = 市场
panel-mcp-tab-doctor = 诊断
# MCP 面板详情视图（OAuth 授权入口）
panel-mcp-detail-url = URL:
panel-mcp-detail-cache = 缓存：
panel-mcp-detail-protocol = 协议版本：
panel-mcp-detail-connected = 连接于：
panel-mcp-detail-cache-none = 暂无缓存活动
panel-mcp-detail-error = 错误：
panel-mcp-detail-btn-auth = 授权
panel-mcp-detail-btn-copy = 复制
panel-mcp-detail-btn-back = 返回
panel-mcp-detail-btn-check-update = 检查更新
panel-mcp-detail-btn-uninstall = 卸载
panel-mcp-detail-btn-doctor = 诊断
panel-mcp-detail-copied = 已复制错误原文
panel-mcp-detail-copy-failed = 复制失败：{ $error }
panel-mcp-detail-hint =   ←→: 选择操作  |  Enter: 确认  |  Esc: 返回列表
panel-mcp-oauth-start-failed = MCP 授权启动失败：{ $error }
panel-mcp-oauth-start-no-session = MCP 授权启动失败：没有活动会话
panel-mcp-market-source =   来源：
panel-mcp-market-search =   搜索：
panel-mcp-market-loading =   正在加载目录…
panel-mcp-market-offline =   目录离线
panel-mcp-market-rate-limited =   已限流 — 请稍后再翻页
panel-mcp-market-rate-limited-after =   已限流 — { $after } 后再试
panel-mcp-market-empty =   无匹配条目
panel-mcp-market-press-to-browse =   按 Enter 或 R 浏览
panel-mcp-market-more =   ↓ / N: 下一页
panel-mcp-market-hint =   /: 搜索  |  S: 切换来源  |  a: 添加来源  |  Enter: 详情  |  Tab: 页签  |  Esc: 关闭
panel-mcp-market-add-source-title = 新增来源
panel-mcp-market-add-source-alias =   别名：
panel-mcp-market-add-source-url =   URL：
panel-mcp-market-add-source-hint =   Tab: 切换字段  |  Enter: 保存  |  Esc: 取消
panel-mcp-market-add-source-empty-alias = 别名不能为空
panel-mcp-market-add-source-invalid-alias = 别名不能包含空白
panel-mcp-market-add-source-invalid-url = URL 无效：{ $detail }
panel-mcp-market-add-source-exists = 来源 { $alias } 已存在
panel-mcp-market-add-source-save-failed = 保存来源失败
panel-mcp-market-add-source-added = 已添加来源 { $alias }
panel-mcp-market-detail-hint =   ←→: 选择  |  Enter: 确认  |  Esc: 返回
panel-mcp-market-install = 安装
panel-mcp-market-installing = 安装中…
panel-mcp-market-local-name =   本地名：
panel-mcp-market-command =   命令：
panel-mcp-market-url =   URL：
panel-mcp-market-deps =   依赖：
panel-mcp-market-status-unknown = 状态未提供
panel-mcp-market-deprecated = 废弃版本 — 请明确确认
panel-mcp-market-not-installable = 不可安装
panel-mcp-market-not-installable-deleted = 已删除条目禁止新装
panel-mcp-market-already-installed = 已安装 — 请到「已安装」管理
panel-mcp-market-installed-as = 已安装为 { $name }
panel-mcp-market-install-saved = 已保存并应用
panel-mcp-market-saved-apply-failed = 已保存，但应用失败：{ $detail }
panel-mcp-market-conflict = 冲突：{ $detail }
panel-mcp-market-install-failed = 安装失败：{ $detail }
panel-mcp-market-config-unavailable = 配置权威不可用
panel-mcp-market-search-too-short = 搜索至少需要 3 个字符
panel-mcp-market-source-disabled = 所选来源已禁用
panel-mcp-market-col-name = 名称
panel-mcp-market-col-version = 版本
panel-mcp-market-col-status = 状态
panel-mcp-market-col-description = 描述
panel-mcp-doctor-summary =   诊断：
panel-mcp-doctor-problems = { $count } 个问题
panel-mcp-doctor-filter-all = 全部
panel-mcp-doctor-filter-problems = 仅问题
panel-mcp-doctor-col-status = 状态
panel-mcp-doctor-col-instance = 实例
panel-mcp-doctor-col-scope = 类型
panel-mcp-doctor-col-transport = 传输
panel-mcp-doctor-col-result = 结论
panel-mcp-doctor-scope-global = 全局
panel-mcp-doctor-scope-project = 项目
panel-mcp-doctor-scope-plugin = 插件
panel-mcp-doctor-scope-builtin = 内置
panel-mcp-doctor-scope-acp = ACP
panel-mcp-doctor-scope-remote = 远程
panel-mcp-doctor-scope-unknown = 未知
panel-mcp-doctor-loading =   检查中…
panel-mcp-doctor-empty =   按 R 运行静态检查
panel-mcp-doctor-no-rows =   当前过滤无结果
panel-mcp-doctor-hint =   F: 过滤  |  R: 重检  |  D: 深度  |  G: 跳到实例  |  Enter: 展开
panel-mcp-doctor-rechecked = 静态检查完成
panel-mcp-doctor-deep-done = 已完成 { $name } 的深度检查
panel-mcp-doctor-select-instance = 请先选中实例行
panel-mcp-registry-not-managed = 该实例不是 Registry 受管项
panel-mcp-registry-check-failed = 检查更新失败：{ $detail }
panel-mcp-registry-up-to-date = 已是最新（{ $version }）
panel-mcp-registry-update-available = { $name }：{ $old } → { $new }（需确认后更新）
panel-mcp-registry-uninstalled = 已卸载 { $name }
panel-mcp-registry-uninstall-failed = 卸载失败：{ $detail }
panel-mcp-icon-connected = ✅
panel-mcp-icon-error = ❌
panel-mcp-icon-unknown = ❓
panel-mcp-cache-hit = 缓存命中
panel-mcp-cache-version-hit = 缓存版本命中
panel-mcp-cache-protocol-hit = 协议缓存命中
panel-mcp-cache-saved = 缓存已保存
panel-mcp-cache-ready = 缓存就绪
panel-mcp-cache-disabled = 缓存已关闭：已认证服务
panel-mcp-cache-disabled-config = 缓存关闭：配置
panel-mcp-cache-pending = 缓存等待初始化
panel-mcp-cache-live-fetch = 持久化缓存：实时读取
panel-mcp-cache-none = 持久化缓存：—
panel-mcp-table-title = { $label } · { $count }
panel-mcp-table-tools = 工具
panel-mcp-table-skills = 技能
panel-mcp-table-agents = 代理
panel-mcp-table-subscriptions = 订阅
panel-mcp-table-col-name = 名称
panel-mcp-table-col-description = 描述
panel-mcp-table-col-item = 项目
panel-mcp-table-col-value = 值
panel-mcp-table-empty = —
panel-mcp-table-more = … 另有 { $count } 项
panel-mcp-sub-resources = 资源
panel-mcp-sub-tools-list-changed = tools/list_changed
panel-mcp-sub-prompts-list-changed = prompts/list_changed
panel-mcp-sub-resources-list-changed = resources/list_changed
panel-mcp-sub-on = 开
panel-mcp-sub-off = 关

# ---- Memory Panel ----
panel-memory-stats =   { $count } 个记忆文件在 ~/.claude/memory 中
panel-memory-nav-hint =   Enter) 在 $EDITOR 中编辑  Esc) 关闭
panel-memory-empty =   未找到记忆文件
panel-memory-empty-hint =   创建 ~/.claude/memory/<名称>.md 以持久化跨会话笔记
panel-memory-unit-b = B
panel-memory-unit-kb = KB
panel-memory-unit-mb = MB
panel-memory-unit-gb = GB
panel-memory-time-just-now = 刚刚
panel-memory-time-min-ago = { $n } 分钟前
panel-memory-time-hour-ago = { $n } 小时前
panel-memory-time-day-ago = { $n } 天前

# ---- Plugin Panel ----
panel-plugin-stats =   { $count } 个插件已加载
panel-plugin-readonly-hint =   (只读 — 通过 ~/.claude/plugins/config.json 切换)
panel-plugin-empty =   暂未安装插件
panel-plugin-empty-hint =   安装方式: agm install <名称>
panel-plugin-version-unknown = ?

# ---- Plugin Panel Tabs ----
panel-plugin-tab-installed = 已安装
panel-plugin-tab-discover = 探索
panel-plugin-tab-marketplaces = 市场
panel-plugin-tab-errors = 错误

# ---- Plugin Panel Discover ----
panel-plugin-discover-coming = 探索 — Phase 2 即将推出
panel-plugin-discover-hint = 从市场中搜索和安装插件
panel-plugin-discover-install-user = 安装（用户级）
panel-plugin-discover-install-project = 安装（项目级）
panel-plugin-discover-field-version = 版本
panel-plugin-discover-field-marketplace = 市场
panel-plugin-discover-field-author = 作者
panel-plugin-discover-field-description = 描述

# ---- Plugin Panel Marketplaces ----
panel-plugin-marketplaces-coming = 市场 — Phase 2 即将推出
panel-plugin-marketplaces-hint = 管理插件市场

# ---- Plugin Panel Errors ----
panel-plugin-errors-coming = 错误 — Phase 2 即将推出
panel-plugin-errors-hint = 查看插件加载错误

# ---- Plugin Panel Detail ----
panel-plugin-detail-title = 详情: { $name }
panel-plugin-detail-marketplace = 来源市场
panel-plugin-detail-author = 作者
panel-plugin-detail-path = 路径
panel-plugin-detail-scope = 作用域
panel-plugin-detail-error = 加载错误
panel-plugin-detail-hint = ↑/↓: 选择  |  Enter: 执行  |  Esc: 返回

# ---- Plugin Panel Actions ----
panel-plugin-action-disable = 禁用插件
panel-plugin-action-enable = 启用插件
panel-plugin-action-uninstall = 卸载
panel-plugin-action-update = 更新
panel-plugin-action-back = 返回插件列表
panel-plugin-detail-actions = 操作

# ---- Plugin Panel Fields ----
panel-plugin-field-skills = Skills
panel-plugin-field-commands = Commands
panel-plugin-field-agents = Agents
panel-plugin-field-mcp = MCP

# ---- Plugin Panel Discover ----
panel-plugin-discover-search = 搜索插件...
panel-plugin-discover-empty = 未找到结果

# ---- Plugin Panel Marketplaces ----
panel-plugin-marketplaces-add = 添加市场...
panel-plugin-marketplace-add-label = 添加:
panel-plugin-marketplaces-delete = 删除
panel-plugin-marketplaces-empty = 未配置市场

# ---- Plugin Panel Errors ----
panel-plugin-errors-title = 加载错误
panel-plugin-errors-empty = 无错误
panel-plugin-errors-hint-keys = ←/→/Tab: 切换视图  |  Enter: 切回已安装  |  Esc: 关闭

# ---- Plugin Panel Status ----
panel-plugin-status-enabled = 已启用
panel-plugin-status-disabled = 已禁用

# ---- Plugin Panel Confirm ----
panel-plugin-confirm-uninstall = ⚠ 确认卸载？Enter 确认，Esc 取消
panel-plugin-confirm-delete-mp = ⚠ 确认删除市场？Enter 确认，Esc 取消
panel-plugin-confirm-hint = Enter: 确认  Esc: 取消

# ---- Plugin Panel Marketplace ----
panel-plugin-marketplaces-online = 在线
panel-plugin-marketplaces-offline = 离线
panel-plugin-marketplace-refreshing = 刷新中...
panel-plugin-marketplace-hint-keys = Enter: 详情/添加  |  ↑/↓: 导航  |  Esc: 关闭
panel-plugin-marketplace-add-url-hint = 输入 URL (github.com/org/repo, /path/to/dir, 等)
panel-plugin-marketplace-add-input-footer = Enter: 保存  Esc: 取消
panel-plugin-marketplace-action-refresh = 刷新
panel-plugin-marketplace-action-delete = 删除
panel-plugin-marketplace-detail-hint = ↑/↓: 选择  |  Enter: 执行  |  Esc: 返回

# ---- Plugin Panel Search ----
panel-plugin-discover-input = 输入以搜索...

# ---- Plugin Panel Search ----
panel-plugin-search-loading = 搜索中...
panel-plugin-search-no-results = 未找到结果
panel-plugin-search-error = 搜索失败: { $error }
panel-plugin-search-invalid-response = 搜索响应格式无效
panel-plugin-operation-complete = 操作完成
panel-plugin-operation-failed = 操作失败
panel-plugin-operation-status = 操作状态
panel-plugin-management-unsupported = 此插件无法在明确且可写的安装作用域中进行管理操作。
panel-plugin-operation-wait-hint = Esc 仅停止客户端等待
panel-plugin-operation-wait-cancelled = 已停止客户端等待。服务端结果未知，请核对状态后再决定是否重试。
panel-plugin-operation-timed-out = 客户端等待超时。服务端结果未知，请核对状态后再决定是否重试。
panel-plugin-operation-session-changed = 会话已变更。服务端结果未知，请核对状态后再决定是否重试。
panel-plugin-discover-press-enter = 按 Enter 搜索
panel-plugin-action-install = 安装
panel-plugin-list-count = 发现 { $count } 个插件
panel-plugin-discover-hint-keys = Enter: 查看详情  |  输入: 过滤  |  ←/→/Tab: 切换视图

# ---- Plugin Panel Navigation ----
panel-plugin-list-hint = ←/→/Tab: 切换视图  |  ↑/↓: 导航  |  Space: 用于下次任务  |  Enter: 查看详情  |  Esc: 关闭
panel-plugin-selection-added = 已加入下次任务: { $name }
panel-plugin-selection-removed = 已从下次任务移除: { $name }
panel-plugin-selection-unavailable = 插件选择需要更新的 Agent

# ---- Tasks Panel ----
panel-tasks-total-label =   总计: 
panel-tasks-breakdown =    ({ $bg } 后台, { $cron } 定时, { $subagent } 子代理)
panel-tasks-section-bg =   ▼ 后台任务 ({ $count })
panel-tasks-kind-sh = [sh]
panel-tasks-kind-ag = [ag]
panel-tasks-kind-wf = [wf]
panel-tasks-kind-unknown = [?]
panel-tasks-pid =  pid:{ $pid }
panel-tasks-section-cron =   ▼ 定时任务 ({ $count })
panel-tasks-section-subagent =   ▼ 子代理 ({ $count })
panel-tasks-collapsed =  (已折叠)
panel-tasks-live =  (运行中)
panel-tasks-msgs =   { $count } 条消息
panel-tasks-empty =   当前无活跃任务
panel-tasks-empty-hint-1 =   通过 /loop 命令调度定时任务；
panel-tasks-empty-hint-2 =   子代理由 Task / SubAgent 工具创建。
panel-tasks-nav-hint =   ↑/↓::导航  Enter::取消  Esc::关闭
panel-tasks-nav-hint-close =   ↑/↓::导航  Enter::关闭  Esc::关闭
panel-tasks-cancel-no-session =   未发送取消请求: 当前无活动会话
panel-tasks-cancel-target-gone =   未发送取消请求: 任务已不在列表中
panel-tasks-cancel-failed =   取消任务失败: { $detail }

# ---- Theme Panel ----
panel-theme-active-mark =  *
panel-theme-nav-hint =   ↑/↓::navigate  Enter::switch  Esc::close
panel-theme-empty =   (未找到主题)
panel-theme-preview = 预览
panel-theme-tab-dark = 暗色
panel-theme-tab-light = 浅色
panel-theme-tab-hint =   Tab::切换分类
panel-theme-daily-on = 开
panel-theme-daily-off = 关
panel-theme-download-label = 从 GitHub 下载
panel-theme-footer-hint =   Ctrl+T::daily({ $status })  Ctrl+D::{ $download }

# ---- Workflow Panel ----
workflow-loading-runs = 正在加载工作流运行信息
workflow-no-runs = 当前会话无工作流运行
workflow-footer-shortcuts = Tab::切换运行 · Shift+Tab::上一个 · ←/→::切换面板 · ↑/↓::导航 · Enter::终止运行 · Esc::关闭
workflow-phases-header = 阶段（共 { $count } 个 agent）
workflow-model-header = 模型
workflow-kill-no-session = 无活动会话，无法终止运行
workflow-kill-failed = 终止运行失败
workflow-kill-requested = 已请求终止运行 { $run }

# ---- AskUser Panel ----
panel-ask-user-empty =   暂无待答问题。
panel-ask-user-malformed =   Agent 询问了 0 个问题（请求异常）。
panel-ask-user-answered-mark =  ✓ 
panel-ask-user-url-title = 需要外部授权
panel-ask-user-url-host = 目标域名
panel-ask-user-url-opened = 已打开链接
panel-ask-user-cancel = 取消本次授权
panel-ask-user-decline = 拒绝作答
panel-ask-user-no-options =   (无可用选项)
panel-ask-user-hint-tab-multi-answered =   Tab::next-question · ↑/↓::navigate · Space::select · Enter::submit · Esc::cancel
panel-ask-user-hint-tab-multi-unanswered =   Tab::next-question · ↑/↓::navigate · Space::select · Enter::next · Esc::cancel
panel-ask-user-hint-single-answered =   ↑/↓::navigate · Space::select · Enter::submit · Esc::cancel
panel-ask-user-hint-single-unanswered =   ↑/↓::navigate · Space::select · Esc::cancel
panel-ask-user-hint-tab-multi-select-answered =   Tab::下一题 · ↑/↓::导航 · Space::多选 · Enter::提交 · Esc::取消
panel-ask-user-hint-tab-multi-select-unanswered =   Tab::下一题 · ↑/↓::导航 · Space::多选 · Enter::下一题 · Esc::取消
panel-ask-user-hint-single-multi-select-answered =   ↑/↓::导航 · Space::多选 · Enter::提交 · Esc::取消
panel-ask-user-hint-single-multi-select-unanswered =   ↑/↓::导航 · Space::多选 · Esc::取消
panel-ask-user-hint-typing =   输入中 · Ctrl+W::删词 · Backspace::删字 · Enter::确认 · Esc::取消

# ---- Others ----
bg-task-overflow = … { $count } more
bg-task-tools-running = { $name } · { $count } tools
bg-task-tools-done = · { $count } tools
tool-name-shell = Shell
tool-name-folder = Folder
mention-popup-title =  @{ $name } 
slash-completion-title =  /{ $name } 

# ---- HITL Popup (P2) ----
popup-hitl-empty =   暂无待审批请求。
popup-hitl-tool-label =   工具: { $name }
popup-hitl-non-serializable = <无法序列化>
popup-hitl-truncated-info =     ... (共 { $chars } 字符)
popup-hitl-batch-header =   批量 ({ $more } 项):
popup-hitl-batch-item =     - { $name } ({ $input })
popup-hitl-batch-more =     ... 还有 { $count } 项
popup-hitl-action-hint =   Enter: 批准  |  Esc: 拒绝
popup-hitl-title =  审批请求

# ---- AskUser Popup (P2) ----
popup-ask-user-empty =   暂无待答问题。
popup-ask-user-malformed =   Agent 询问了 0 个问题（请求异常）。
popup-ask-user-answered-mark =  ✓ 
popup-ask-user-no-options =   (无可用选项)
popup-ask-user-hint-multi-submit =   Tab::下一题 · ↑/↓::导航 · Space::选择 · Enter::提交 · Esc::取消
popup-ask-user-hint-multi-next =   Tab::下一题 · ↑/↓::导航 · Space::选择 · Enter::下一题 · Esc::取消
popup-ask-user-hint-single-submit =   ↑/↓::导航 · Space::选择 · Enter::提交 · Esc::取消
popup-ask-user-hint-single-unsubmitted =   ↑/↓::导航 · Space::选择 · Esc::取消
popup-ask-user-title =  用户问答

# ---- Confirm Popup (P2) ----
# 风险选择的取消项：与具体风险种类无关，各风险说明共用。
risk-choice-cancel = 取消（默认）

popup-confirm-empty =   暂无待确认项。
popup-confirm-superseded = 确认内容已更新，请重新确认。
popup-confirm-action-hint =   Enter: 确认  Esc: 取消
popup-confirm-btn-confirm = 确认
popup-confirm-btn-back = 返回
popup-confirm-title =  确认
popup-confirm-reject-title = 拒绝回答
popup-confirm-reject-message = 是否拒绝回答？拒绝后 Agent 将收到拒绝信号并结束工具调用。

# ---- 下载进度弹窗 ----

popup-download-title-active = 正在下载主题 ({ $done }/{ $total })
popup-download-title-done = 下载完成 ({ $total } 个文件, { $success } 成功, { $failed } 失败)
popup-download-footer-active = 下载中，请稍候...
popup-download-footer-done = 按 Esc 关闭
popup-download-empty = （无可下载的文件）
popup-download-finished-notify = 主题下载完成: { $success }/{ $total } 成功, { $failed } 失败

# ---- System Notes (app message stream) ----
app-note-budget-warning = 上下文窗口使用率 { NUMBER($pct, maximumFractionDigits: 0) }%（{ $used }/{ $limit }）
app-note-compact-completed = { $type }完成 { $detail }
app-note-compact-completed-summary = { $type }完成 { $detail } —— { $summary }
app-note-compact-detail = （压缩 { $messages } 条消息，估算节省 { $tokens } tokens，重新注入 { $files } 个文件、{ $skills } 个 Skills）
app-note-compact-detail-full = （压缩 { $messages } 条消息，token 节省量未测量，重新注入 { $files } 个文件、{ $skills } 个 Skills）
app-note-compact-error = 上下文压缩失败: { $message }
app-note-rewind-error = 回退失败: { $message }
app-note-compact-type-full = 完整压缩
app-note-compact-type-micro = 微压缩
app-note-compact-type-smart = 智能压缩
app-note-agent-failed = Agent 执行失败: { $message }
app-note-cache-hit-low = Prompt cache 覆盖率 {$pct}% < 80%（req: { $req_id }）
app-note-cache-coverage-low = Prompt cache 覆盖率 {$pct}% < 80% — 已缓存 {$cached} / 输入 {$input}，未缓存 {$uncached}（req: {$req_id}）

# ---- 语义工具卡片 ----

reminder-compact-file = 文件上下文
reminder-compact-skill = Skill 指令
reminder-compact-summary = 压缩摘要

# 待发送队列
steer-queue-title = 待发送 { $count }
steer-input-rejected = 输入未被接收，原稿已保留。
steer-input-rejected-reason = 输入未被接收：{ $error }。原稿已保留。
steer-input-uncertain = 暂未收到输入回执，正在核对并重试。
steer-session-unavailable = 会话未能建立：{ $error }。原稿已保留。
steer-fatal-not-sent = 执行失败，{ $count } 条尚未发出的输入已恢复到输入框。
steer-fatal-uncertain = 执行失败，{ $count } 条输入结果未知，原文已保留在待发送区，正在核对。
steer-fatal-mixed = 执行失败，{ $not_sent } 条输入已恢复到输入框，{ $uncertain } 条结果未知，原文已保留在待发送区。
steer-item-uncertain = 未确认

thread-browser-project = 项目
thread-browser-workspace = 工作区
thread-browser-count = 已加载 { $count } 个会话
thread-browser-count-more = 已加载 { $count } 个会话 · 还有更多
thread-browser-filter-label = 筛选：
thread-browser-status-label = 状态：
thread-browser-status-active = 活跃
thread-browser-messages = { $count } 条消息
panel-threads-more-hint =   ↑/↓::浏览（到末尾自动加载）  PgUp/PgDn::翻页  Tab::范围  n::更多  d::删除
thread-browser-all = 全部
thread-browser-selected = 选中：{ $title }
thread-browser-selected-path = 路径：{ $path } · ID：{ $id }
thread-browser-actions = ↑↓ 选择  Enter 继续  v 查看  Tab 范围  a 归档/恢复  r 切换归档  d 删除  Esc 关闭
thread-browser-actions-compact = Enter 继续  a 切换归档  r 归档页  d 删除  Esc 关闭
thread-browser-archived = 已归档
thread-browser-delete-error = 删除会话失败
thread-browser-archive-error = 更新归档状态失败
thread-browser-machine = { $name }（{ $id }）· { $count } 个工作区
thread-browser-preview-actions = v 返回  ↑↓ 滚动  PgUp/PgDn 翻页  Esc 关闭
thread-history-preview-hint = 只读历史 · ↑/↓::滚动 · v::返回 · Esc::关闭
thread-history-loading = 正在加载历史…
thread-history-disconnected = 未连接，无法读取历史。
thread-history-user = 用户
thread-history-assistant = 助手
thread-history-system = 系统上下文
thread-history-tool = 工具结果
session-restore-failed = 会话恢复失败：{ $error }。可重新发送消息重试，或使用 /clear 新建会话；也可在 /threads 选择历史会话。
session-recovery-blocked = 历史已加载，但恢复准备失败（{ $kind }）：{ $detail }。该会话当前不可执行；可重新进入重试，或用 /clear 新建会话。
session-recovery-failed-retryable = 历史已加载，但恢复准备失败（{ $kind }）：{ $detail }。可重试发送消息继续。
session-recovery-partial = 历史已加载；{ $count } 个相关子线程需要显式 resume（缺少投递目标或恢复失败）。
steer-recovery-blocked = 会话恢复未能完成，执行被阻止：{ $error }。原稿已保留；可重新进入会话重试，或用 /clear 新建。
prompt-recovery-blocked = 会话恢复未能完成，执行被阻止：{ $error }。可重新进入会话重试，或用 /clear 新建。
submit-cancelled-session-changed = 排队中的消息未发送：会话已切换。
session-creation-failed = 会话创建失败：{ $error }

panel-host-settings = 宿主配置

permission-mode-update-failed = 权限模式更新失败：{ $error }
setup-activation-failed = 设置已保存，但未能在当前运行中启用。请按 Enter 重试。
setup-saving = 正在保存并启用设置…
setup-connectivity-checking = 正在检查端点…
setup-connectivity-invalid = 请输入有效的 HTTP(S) URL，且不要内嵌凭据。
setup-connectivity-failed = 端点检查失败或超时。请检查 URL 和网络。
setup-connectivity-reachable = 端点可达；尚未验证 API Key 和模型。
setup-connectivity-status = 端点返回 HTTP { $status }；尚未验证 API Key 和模型。
setup-migration-failed = 未能在 ~/.claude/settings.json 找到有效的 Provider。请选择自定义 API 手动填写。
setup-provider-incomplete = 请至少选中一个 Provider，并填写完整的 ID、API Key 和模型。
setup-field-id-readonly = ID（只读）
msg-history-tool-result-missing = 历史记录不完整：未记录工具结果；未恢复执行。
shell-detail-status-unobserved = 状态：未观察到当前执行

# ---- 退出提示 ----

exit-resume-hint = 恢复本会话：peri -r { $session }

panel-title-history-detail = 历史详情
panel-desc-history-detail = 超大历史条目详情
panel-title-mermaid-diagram = 图详情
panel-desc-mermaid-diagram = Mermaid 概览、分组、全图与源码

# ACP MCP 运行控制
panel-mcp-detail-btn-restart = 重启
panel-mcp-detail-btn-stop = 关闭
panel-mcp-restarting = 正在重启 MCP… Esc 仅停止等待。
panel-mcp-stopping = 正在关闭 MCP… Esc 仅停止等待。
panel-mcp-control-connected = MCP 已连接。
panel-mcp-control-stopped = MCP 已关闭。
panel-mcp-control-needs-auth = MCP 需要授权，请选择「授权」继续。
panel-mcp-control-failed = MCP 操作失败：{ $detail }
panel-mcp-control-unknown = MCP 操作结果未知，请核对刷新后的状态再重试。
panel-mcp-control-target-unavailable = 此 MCP 服务已不可执行该操作。
panel-mcp-control-unavailable = MCP 运行控制不可用。
panel-mcp-control-builtin = 内置 MCP 服务由宿主管理。
panel-mcp-control-workspace = 工作区连接由宿主管理。
panel-mcp-control-system = System MCP 服务由宿主管理。
panel-mcp-control-acp = MCP over ACP 不支持运行控制。
panel-mcp-control-session-policy = 当前会话已禁用 MCP 运行控制。

# ---- Mermaid 流式预览 ----

mermaid-generating = 图表生成中…
mermaid-unclosed = Mermaid 块未闭合，闭合后会自动重试；源码可在图详情查看。
mermaid-interrupted = Mermaid 块中断：{ $reason }
mermaid-render-failed = Mermaid 预览不可用：{ $reason }
mermaid-unknown-statement = 存在无法识别的 Mermaid 语句，预览已暂停；源码可在图详情查看。
mermaid-too-large = 图源码过大，无法内联绘制（{ $bytes } 字节）；源码可在图详情查看。
mermaid-clipped = 已截断：共 { $total } 行，按 f 查看全图
mermaid-full-generating = 全图生成中…
mermaid-full-failed = 全图生成失败：{ $reason }
mermaid-full-width-changed = 宽度已变化，按 f 按当前宽度重排
mermaid-open-scope = 分组 { $label } · 已确认 { $count } 条语句
mermaid-unsupported = 图未内联绘制：{ $reason }。源码可在图详情查看。
mermaid-open-diagram = 查看图
mermaid-detail-copied = 已复制图源码。

## Board
board-thread = 讨论
board-page = 项（本页）
board-page-short = /页
board-open = 待处理
board-tasks = 任务
board-inbox = 收件箱
board-loading = 加载中…
board-all = 全部
board-claimed = 进行中
board-ready = 可领取
board-waiting = 等待
board-failed = 失败
board-blocked = 阻塞
board-completed = 已完成
board-canceled = 已取消
board-expand = 展开
board-collapse = 收起
board-reopen = 重新打开
board-unblock = 解除阻塞
board-more = 更多操作
board-affects = 影响下游
board-saving = 正在提交…
board-empty = 暂无内容
board-offline = 暂时无法连接
board-denied = 无权执行此操作
board-disabled = 当前会话未启用
board-invalid = 请求参数无效
board-missing = 任务已不存在
board-refresh = 刷新
board-state = 状态
board-id = 编号
board-title = 任务
board-actor = 执行者
board-needs = 前置任务
board-replies = 回复
board-stale = 列表已过期
board-details = 任务详情
board-activity = 活动
board-upgrade = 请升级 vb 后查看活动
board-readonly = 只读
board-idle = 空闲
board-agent = Agent
board-unknown-activity = 进度未知
board-attempt = 尝试
board-start = 开始
board-kind = 类型
board-kind-review = 评审
board-kind-verification = 验证
board-kind-implementation = 实现
board-kind-investigation = 排查
board-kind-research = 调研
board-creator = 创建者
board-owner = 负责人
board-assignee = 指派给
board-claimant = 领取者
board-session = 会话
board-evidence = 结果与证据
board-revision = 打回原因
board-reason = 原因
board-result = 结果
board-event-task-created = 已创建
board-event-task-assigned = 已指派
board-event-task-needs-changed = 前置任务变更
board-event-task-ready = 可领取
board-event-task-claimed = 已领取
board-event-task-released = 已释放
board-event-task-expired = 领取超时
board-event-task-completed = 已完成
board-event-task-failed = 失败
board-event-task-blocked = 已阻塞
board-event-task-unblocked = 已解除阻塞
board-event-task-canceled = 已取消
board-event-task-reopened = 已重新打开
board-event-task-revised = 已打回
board-event-task-invalidated = 已失效
board-event-message-posted = 已发布
board-event-message-edited = 已编辑
board-event-message-deleted = 已删除
board-view-task = 查看任务

# Quest 视图
quest-all = 全部
quest-starred = 已星标
quest-archived = 已归档
quest-star = 星标
quest-archive = 归档
quest-restore = 还原
quest-you = 我
quest-reply = 回复
quest-resume = 继续回复
quest-draft = 输入回复…
quest-send = 发送
quest-cancel = 取消
quest-unread = { $count } 条新回复
quest-empty = 在下方输入，发起第一个 Quest。
quest-no-text = 暂无可显示的文字
quest-no-stars = 暂无星标 Quest。
quest-no-archive = 暂无已归档的 Quest。
quest-new-hint = 新建 Quest
quest-storage-error = 无法读写 Quest 偏好设置
quest-send-error = 回复发送失败
quest-read-only = 会话暂不可执行，回复已保留。
quest-queue-full = 待发送队列已满，草稿已保留。
