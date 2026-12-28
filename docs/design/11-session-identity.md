# 会话身份与工作区执行绑定

状态：现行设计。按 Session ID 找历史，按保存的工作区绑定判断能否执行。用户从另一个终端或目录打开会话，不会改变原会话的执行目录。

## 1. 稳定身份

| 身份 | 表达的事实 |
| --- | --- |
| Machine ID | 部署下的一台机器环境。原生默认在 `~/.peri/machine-id` 原子创建 UUID；`PERI_MACHINE_ID` 可显式覆盖。错误文件拒绝使用；已初始化的进程沿用其缓存身份 |
| Project ID | 同一本地仓库的关联 worktree 可聚合为项目。独立 clone 即使 remote 相同，也不会自动获得相同身份 |
| Workspace ID | 机器与规范绝对根路径确定的一份工作树；不同 linked worktree 各有工作区 |
| Thread ID | 一个会话的持久身份。父子用 `parent_thread_id` 关联；cwd、分支和连接地址都是定位或展示信息 |

显式接纳另一机器身份前需结束原执行，核对当前和目标身份；更改身份文件在重启后生效，不批量搬移历史。复制身份文件或复用 override 会让两个部署共享机器身份。[机器身份实现](../../peri-resources/src/sessions/machine.rs)

## 2. 新会话怎样绑定

宿主按创建请求的执行目录发现工作区，保存 `project_id`、`workspace_id` 和工作区内的相对 cwd，并冻结该会话的配置。根会话可在仓库子目录执行；子会话继承归属，独立 fork 则按目标工作区建新 ID。运行时据该绑定装配 MCP、配置和工具端口。装配未完成时不能发布新的 active session，已占用的资源须随失败收回。[宿主环境](../../peri-acp/src/host/workspace/session_environment.rs)

## 3. 工作区发现与准入

### 3.1 Git 发现

新登记时 Git 提供工作树根、common directory 等项目线索。普通 worktree 用本树根，子模块用自己的仓库，bare 仓库目录本身不能作为执行工作区。路径按宿主文件系统规范化，不用目录名、分支或文件 inode 充当持久 ID。

Git 确认非仓库时使用启动目录。首次探测找不到 Git，或 macOS 启动器明确报告开发工具缺失、开发目录失效时，也使用启动目录，但将观测标为未验证，不能据此覆盖已有 Git 布局。权限、损坏或 unsafe repository 等错误原样报告。Git 已确认仓库后，后续探测失败仍报错。[发现实现](../../peri-resources/src/sessions/discovery.rs) · [发现测试](../../peri-resources/src/sessions/sqlite_store/discovery_test.rs) · [会话登记测试](../../peri-resources/src/sessions/sqlite_store/workspace_probe_test.rs)

在 macOS 上，工作区发现、分支读取与 Git 引用采样共用[安装提示检查](../../peri-process/src/lib.rs)。系统没有配置开发工具且 PATH 选中 `/usr/bin/git` 时，跳过自动探测，避免触发安装窗口。PATH 优先选中的独立 Git 仍可使用。检查结果不确定时继续正常探测。

### 3.2 绑定复核

本机恢复校验归属行、机器与保存的 cwd。目录存在、可访问且规范路径仍一致，同路径重建目录或修改 Git 布局不会使旧会话失效。远端 Native 还需保存的 root 快照取得 cwd，并核对远端登记；Virtual 由部署提供机器与规范 root，复核虚拟快照和 project。绑定、机器或保存位置不匹配时保留历史，明确拒绝执行。普通 load 不借请求中的 cwd 修补失败，也不改写已绑定记录。[本地复核](../../peri-resources/src/sessions/sqlite_store/workspace.rs) · [远端复核](../../peri-resources/src/sessions/remote/remote_execution.rs)

## 4. 恢复、切换与旧数据

- 按 ID 和只读历史接口查看异地会话时，不授予该目录文件访问。真正进入会话再按绑定装配；中断工作能否续跑由[恢复设计](17-session-durability.md)决定。
- 已有不可变绑定不能就地改指新路径。工作树搬迁后可在新位置创建会话或按目标归属派生 fork，旧历史仍按原 ID 可查。
- 无绑定的旧根会话有独立接纳路径。使用已保存的绝对 cwd 发现当前环境，原子登记绑定并在必要时补兼容冻结快照；保存目录缺失或无法验证时保留只读历史。重复接纳沿用已提交结果。
- 项目、工作区、机器或精确目录筛选是列表操作。跨进程唯一执行由部署负责；SQLite 事务、项目归组和读到 Session ID 都不会给另一实例发放执行租约。[数据归属和迁移](12-session-storage.md)

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
