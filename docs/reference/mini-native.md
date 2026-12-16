# 用 mise 发布 Mini、Sandbox 和 NSH

用户安装、凭据和回滚步骤见[随包指南](../../deploy/peri-mini-native/README.md)。客户端仅连接 Mini，Mini 仅管理网关和 PGBoxDB。Sandbox 独立安装、认证和停机。既有镜像流水线可以继续维护，以下构建、安装和运行路径都不需要容器引擎。

## 发布边界

[原生发布工作流](../../.github/workflows/release-mini-native.yml)分别使用 Linux x86_64 和 AArch64 构建机。手动触发仅创建测试制品。新建 `peri-mini-vX.Y.Z` 标签会在两个平台都通过后创建独立的 GitHub Release，保留 Agent 的 Latest。现有 Sandbox 版本及其发布标签由原流程管理。

| 归档 | 内容 |
| --- | --- |
| `peri-swarm-mini-linux-<arch>.tar.gz` | Rust 网关、Workflow 资源、Python 本机进程管理入口及许可文件 |
| `peri-mini-mise-linux-<arch>.zip` | runtime 的 Mini 归档、设置示例，runtime 和 sandbox 各自的 mise.toml 与 mise.lock |
| *.sha256 和 checksums.txt | 单包及全平台汇总 SHA-256，需从可信渠道取得 |
| `peri-nsh-mise-linux-<arch>.zip` | 客户端独立制包时生成，含原始 NSH 归档及 client 的两份 mise 文件 |

[打包程序](../../scripts/package-mini-native.py)从仓库的 mise.lock 选取目标平台的 Python 和 Node。PGBoxDB 和官方 peri-sandbox 使用 [mise.mini.toml](../../mise.mini.toml) 与 [mise.mini.lock](../../mise.mini.lock) 的固定版本、URL、校验和。升级时先更新上游的配置及摘要，再运行 `mise -E mini lock --platform linux-x64,linux-arm64,macos-arm64 http:pgboxdb http:peri-sandbox` 并复核两个文件。仅将目标平台需要的字段投影到各角色。Mini 和 NSH 从各自配置目录下的归档安装，版本带归档摘要前缀，避免同版本重打包复用旧缓存。请在可信目录解压并审核配置后再执行 mise trust。

## 从源码制包

准备[仓库工具链](../standards/testing.md#project-tools)，在目标架构的 Linux 主机上进入仓库根目录。使用空的 staging 和输出目录。版本号仅用于本机验收。

```console
mise run sidecar:build -- --out-dir "$PWD/staging"
mise run cargo -- build --locked --release --no-default-features -p peri-swarm --bin peri-swarm
install -m 755 -t staging target/release/peri-swarm
mise exec -- python3 scripts/package-mini-native.py --bin-dir staging --version 0.0.0 --platform "linux-$(uname -m)" --output dist
```

若已有对应的独立 NSH 客户端归档，可单独生成其部署包。NSH 客户端源码与安装说明由独立仓库 [KonghaYao/peri-nsh](https://github.com/KonghaYao/peri-nsh) 维护。以下示例要求一个顶层目录，内含 start.mjs、tui/peri-nsh 和客户端资源。打包器保留原始字节，校验目录结构，不编译客户端。发布方需核实客户端架构和来源。

```console
mise exec -- python3 scripts/package-mini-native.py --client-archive /path/to/peri-nsh-0.1.0-linux-x64.tar.gz --version 0.1.0 --platform linux-x86_64 --output dist
```

## 发布前检查

使用无特权账号，确保 5432、8080、8081 端口空闲。解压 ZIP 到仓库外的独立目录。按[安装步骤](../../deploy/peri-mini-native/README.md#安装)分别在 runtime 和 sandbox 目录完成 mise 安装，保持服务未启动，再在仓库根目录运行以下命令。

```console
mise exec -- python3 scripts/test-mini.py
mise exec -- python3 scripts/test-mini-native.py
mise exec -- python3 scripts/verification/mini_native.py --profiles /path/to/unpacked
```

[联测](../../scripts/verification/mini_native.py)验证两个工具环境、Sandbox doctor、NSH 外接连接鉴权、回环模型和本机写入、hosted 上传、网关停止后独立读取及重启后恢复绑定。测试使用临时 HOME 和临时密钥。隔离命令执行另需按[完整验收](swarm-mini.md#验证)在支持 SRT 的主机上执行带 `--hosted` 的测试。
