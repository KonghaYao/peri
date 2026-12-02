# 远程执行环境身份

> 状态：现行设计。本文规定可重启宿主如何辨认原来的会话和工具环境。当前实现位于 Rust 远程会话存储与 Peri Swarm。已移除的 WASM 构建与 Cloudflare 部署可从 Git 历史查阅。

同一用户再次打开会话时有两个独立问题：是否能读旧记录，以及当前环境是否有资格继续执行。宿主可以换进程；一次执行采用的 machine、workspace、相对 cwd 与环境绑定必须能够再次核对。[会话加载](11-session-identity.md) · [存储归属](12-session-storage.md)

## 身份由谁提供

| 身份 | 稳定范围 | 读取与写入约定 |
| --- | --- | --- |
| Machine ID | 部署提供的持久 UUID，可覆盖多个工作区 | Swarm 由配置注入；同一副本组需保持一致。这个 ID 不授予访问权。 |
| Workspace / Project ID | machine 与规范化绝对根共同确定 | 虚拟工作区用二者派生稳定身份，Store 保存归属和绑定。另一个 machine 上相同路径是不同工作区。 |
| Session ID | Peri 的持久 thread | 新进程仍按同一个 ID 读取历史。Swarm 的公开 logical ID 另外映射到 root session ID。 |
| 工具环境 | hosted 的持久绑定 | 沙箱服务返回沙箱命名空间里的 workspace 路径；一次启动的 run ID 会变化。工作区文件的存在与内容由工具环境回答。 |

宿主进程 ID、Chat 句柄 ID 和 actor 的某次激活均不可用作 Machine ID。网关工作目录、工具环境内的目录、环境文件 API 的逻辑根也有不同用途。[沙箱绑定](63-swarm-environments.md)

## 恢复执行的判定

1. 宿主用持久的 machine UUID 和规范化绝对根创建 `RemoteWorkspaceEnvironment::Virtual`。根与子路径按路径组件比较；虚拟工作区不要求本机存在对应的沙箱文件。
2. 从 Store 读取会话绑定、工作区 owner 与执行快照。虚拟快照须为 `virtual-v1` 且根相符，再复核登记或确定性派生的工作区身份、项目身份与相对 cwd。
3. 环境迁移、根变化、归属不一致或快照缺失会使执行准入失败。按 ID 读历史仍依读取权限和 Store 模式判定。重新打开不会重写原绑定。
4. Swarm 另从状态库核对逻辑环境绑定。SDK 多宿主场景由部署路由保证一个 Session 同时只有一个执行者；Store 绑定只能说明执行环境的身份。跨实例接管还需旧执行停止或可靠隔离的证据。

具体错误区分无效绑定、需要重连和执行归属不符。原生工作区有自己的本机目录可用性检查；虚拟环境按归属和快照判断。[虚拟环境输入](../../peri-resources/src/sessions/remote/remote_workspace_environment.rs) · [准入判定](../../peri-resources/src/sessions/remote/remote_execution.rs) · [读写与恢复测试](../../peri-resources/src/sessions/remote/full_remote_test.rs)

[返回 60 Swarm 托管宿主](60-swarm-host.md) · [设计目录](README.md)
