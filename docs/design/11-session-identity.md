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

新登记时 Git 提供工作树根、common directory 等项目线索。普通 worktree 用本树根，子模块用自己的仓库，bare 仓库目录本身不能作为执行工作区。Git 确认非仓库时使用启动目录；Git 不可用时将观测标为未验证。权限、损坏或 unsafe repository 等错误原样报告，不把它们当作普通非 Git 目录。路径按宿主文件系统规范化，不用目录名、分支或文件 inode 充当持久 ID。[发现实现](../../peri-resources/src/sessions/discovery.rs) · [发现测试](../../peri-resources/src/sessions/sqlite_store/workspace_discovery_test.rs)

### 3.2 绑定复核

本机恢复校验归属行、机器与保存的 cwd。目录存在、可访问且规范路径仍一致，同路径重建目录或修改 Git 布局不会使旧会话失效。远端 Native 还需保存的 root 快照取得 cwd，并核对远端登记；Virtual 由部署提供机器与规范 root，复核虚拟快照和 project。绑定、机器或保存位置不匹配时保留历史，明确拒绝执行。普通 load 不借请求中的 cwd 修补失败，也不改写已绑定记录。[本地复核](../../peri-resources/src/sessions/sqlite_store/workspace.rs) · [远端复核](../../peri-resources/src/sessions/remote/remote_execution.rs)

## 4. 恢复、切换与旧数据

- 按 ID 和只读历史接口查看异地会话时，不授予该目录文件访问。真正进入会话再按绑定装配；中断工作能否续跑由[恢复设计](17-session-durability.md)决定。
- 已有不可变绑定不能就地改指新路径。工作树搬迁后可在新位置创建会话或按目标归属派生 fork，旧历史仍按原 ID 可查。
- 无绑定的旧根会话有独立接纳路径。使用已保存的绝对 cwd 发现当前环境，原子登记绑定并在必要时补兼容冻结快照；保存目录缺失或无法验证时保留只读历史。重复接纳沿用已提交结果。
- 项目、工作区、机器或精确目录筛选是列表操作。跨进程唯一执行由部署负责；SQLite 事务、项目归组和读到 Session ID 都不会给另一实例发放执行租约。[数据归属和迁移](12-session-storage.md)

## 5. 会话内切换执行目标

本地 SQLite 会话可以在创建时启用执行目标。宿主仍按本地 cwd 计算 Workspace ID 并保存 SessionBinding。切换只更新该会话的执行版本，不搬运历史、文件或远端进程。其他会话即使打开同一目录也独立选机。保持原项目身份和改绑到另一工作区是两种操作，后者仍走上一节的规则。

### 配置和使用

在宿主全局设置中增加以下字段。项目设置和模型参数无权登记机器。未配置时保持原来的本地行为。

```json
{
  "execution": {
    "defaultTarget": "local",
    "targets": {
      "build-api": { "host": "build-box", "root": "/srv/api", "startDir": "server" },
      "docs": { "type": "ssh", "host": "build-box", "root": "/srv/docs" },
      "lab": {
        "type": "http", "protocol": "opensandbox-execd",
        "baseUrl": "https://sandbox.example", "credentialRef": "LAB_EXECD_TOKEN",
        "root": "/workspace"
      }
    }
  }
}
```

- `local` 自动指向本地原目录。远端省略类型时使用 SSH。预先登记 SSH 别名、可信主机公钥和非交互认证。支持简单的 OpenSSH Host 条目，运行时禁用交互、转发与自定义命令。首次登记和密码交互由用户在会话外完成。
- 每次远端执行都从绝对 `root` 和相对子目录 `startDir`（默认 `.`）定位，复核物理路径。缺失目录、越界链接或启动路径变化会中止调用。任意 Bash 的权限由目标账户和系统决定。
- HTTP 显式启用 OpenSandbox execd 的命令接口。`credentialRef` 是宿主的环境变量名。远端按请求执行 Bash，不需要部署 Peri 或常驻 worker。
- 一期远端文件工具按 GNU/Linux 验证。目录定位需要支持 `cd -Pe` 的 Bash。读取使用 `head`、`base64`，写入另需 `flock`、`cmp`、`mktemp`、GNU `mv -T` 和 `chmod --reference` 等工具。检索使用 `find` 与 `rg`。缺少所需工具时对应操作失败，不回退到宿主文件。
- 在 TUI 状态栏选择执行位置。主 Agent 也可通过独立的 `RestartWorkspace` 调用提出建议。工具结果持久化后结束本轮，用户在空闲时确认。新一轮执行会使原建议过期。

### 准入、发布与恢复

`_peri/workspace/targets` 返回已登记目标、当前版本和待确认建议。`_peri/workspace/switch` 接受当前连接的 sessionId、targetId、workspaceEpoch、switchId 和可选 requestId。Host 以非等待方式获得会话回合锁、线程派发锁及工作区独占许可。未完成的输入、挂起回合、活跃或无法确认状态的任务阻止切换。存在定时委派时先由用户处理。预检期间不持有全局会话表锁。

候选包含命令通道、目录、目标环境和项目指令。SQLite 在同一事务内检查旧版本、更新 `threads.config.workspaceExecution` 并写入一条被动 Info 提醒。Agent 在后续推理前收到提醒，无需另发请求。提交后刷新目录和 App 执行凭据，整体发布新版本。明确失败保留原目标，提交状态不明则暂停执行。重试最近一次相同操作可读回原结果。冷恢复验证登记、执行位置和目标修订，远端不可用时拒绝执行。

当前范围是可写本地存储与内置 Workspace，不与 Board、Vault 或独立远端 Workspace 服务混用。远端禁用依赖本地目录的 hooks、项目技能、子 Agent 和本地文件补全。切换后禁用旧文件回退和历史工作流重放。全局模型设置、会话权限策略、外部 MCP 服务以及宿主凭据仍在本机。

[Host 准入](../../peri-acp/src/host/requests/execution.rs) · [执行契约](../../peri-acp-types/src/workspace_execution.rs) · [传输](../../peri-middlewares/src/workspace_transport.rs) · [往返测试](../../peri-acp/src/host/requests/execution_test.rs)

[返回 10 Agent 执行循环](10-agent-loop.md) · [设计目录](README.md)
