# H32　快照 Hashline 的行漂移实测

**前写移动了旧行时，已读证据有机会随行移动。前写替换了内容时，原行号相同也不够。** 以下五组断言在 oh-my-pi 的 Rust 定位函数上通过。这里检查的是恢复候选所需的局部证据，结果为真不代表整次编辑一定提交。

| 探针 | 实际输入与观测 |
|---|---|
| 原第 2 行已读，前面插入 1 行 | 原文件三行，当前四行映回旧行的结果为 $[1,\varnothing,2,3]$。新第 3 行继承已读证据，第 2、4 行均未继承 |
| 替换第 2 行，行数不变 | 当前三行映回旧行得到 $[1,\varnothing,3]$。新第 2 行没有相同旧行的映射 |
| 插入后再给原第 2 行追加注释 | 候选正文保留原内容，按新行号 3 检查得到真，按旧行号 2 得到假 |
| 前写又生成一份相同正文 | 同一候选正文与新行号 3 的目标证据检查变为假。当前文件两行去除两端空白后相同 |
| 改写区间 2 至 3 | 正文按顺序携带首尾证据得到真。额外复述区间紧邻的下一行后得到假 |

## 可复核范围

固定版本 [can1357/oh-my-pi b74e692](https://github.com/can1357/oh-my-pi/tree/b74e6928ac1e9d84cf65eaa8d5e53c2eb8bd7906)。[脚本](../scripts/edit_hashline.py) 校验原文件的完整 SHA-256 后，按以下行范围原样抽取并以 Rust 2024 编译。无网络下载，不运行 Cargo 或上游构建脚本。

| 原文件 | 保留的片段 |
|---|---|
| [crates/diff/src/lib.rs](https://github.com/can1357/oh-my-pi/blob/b74e6928ac1e9d84cf65eaa8d5e53c2eb8bd7906/crates/diff/src/lib.rs) | 第 8 至 282 行，含逐行编码与 Myers 差异计算 |
| [crates/edit/src/modes/hashline/patcher.rs](https://github.com/can1357/oh-my-pi/blob/b74e6928ac1e9d84cf65eaa8d5e53c2eb8bd7906/crates/edit/src/modes/hashline/patcher.rs) | 第 241、282 至 317、342 至 438 行，含证据长度下限、shifted_images、VersionMap、images_seen、body_targets 及其辅助函数 |

在研究目录中执行以下命令，参数为上述提交的 LF 源码根目录，仅需这两个文件。

```sh
python3 -B scripts/edit_hashline.py /path/to/oh-my-pi
```

驱动提供一份旧快照的已读行集合与候选正文。差异对齐、映射、唯一性与正文判定均由上游代码执行。没有执行快照标签签发、完整恢复流程、格式化、并发提交或模型调用。样本没有测量任务成功率、token 或时延，不能推断所有位移都能恢复，也不能由单条证据失败推出必须回读全文。逐行标签实现与文件快照实现的差别见[协议对照](Methods.md)。
