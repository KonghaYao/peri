# H32　同一文件上连续调用 apply_patch

**同批两段与连续两次调用会在不同的文件版本上定位。** 本地测试中，第一次写入刚好制造了第二次要找的词。两次调用均报告成功，却改错了段。回读之后仍只发送裸词，错误照旧。保留可区分的上下文才能修正这个例子。

## 相同目标，五种执行顺序

初稿有四行，依次是 `left`、`x`、`right`、`old`。第一处要把左边的 `x` 改成 `old`，第二处要把右边的 `old` 改成 `new`。目标为 `left / old / right / new`，斜线代表换行。两处预期写入的行互不相交。

| [脚本](../scripts/edit_codex.py)中的轨迹 | 发送方式 | 补丁次数 | 请求字节 | 中间回读字节 | 最终结果 |
|---|---|---:|---:|---:|---|
| batch | 同一文件一次更新，两段按源序排列 | 1 | 82 | 0 | 正确 |
| serial | 分两次，第二次只定位 `old` | 2 | 140 | 0 | 错改左侧 |
| read-bare | 回读，从最后一行提取 `old`，仍只用这一行定位 | 2 | 140 | 19 | 错改左侧 |
| serial-right | 第二次带已知的 `right` 上下文 | 2 | 147 | 0 | 正确 |
| read-right | 第二次用回读得到的 `right` 上下文 | 2 | 147 | 19 | 正确 |

请求按 UTF-8、LF、路径统一为 `sample.txt` 计数，包含补丁头尾和末尾换行。回读列只计编辑策略为生成下次请求读取的文件正文。各轨迹起始文件已知，结果核对的额外读取不计入策略。未计工具封装、响应、模型推理、底层文件读写或 token。本例同批比两次带上下文少发送 65 字节。实际已知的右侧标题不变，因此也可省下中间读取。两次裸行写入虽短，却不满足验收条件。

## 前次修改怎样影响下次定位

| 轨迹 | 操作与意图 | 观测 |
|---|---|---|
| grow、reverse | 同一更新中，先将首行扩为两行，再改末行。对照将两段倒序提交 | 顺序成功。倒序第二段不能向前找，整个单文件更新未生效 |
| dependent、chain、chain-read | 先将 `alpha` 改成 `stage`，再改成 `final` | 同一更新找不到新生成的 `stage`，原文件不动。拆成两次均可完成，按回执预测和读回首行两种策略均发 150 字节，后者多读 18 字节 |
| alias | 原文件为 `alpha / stage`。同批两段意图只对首行连续改名 | 返回成功，得到 `stage / final`。第二段找到了原有的第二行。目标应为 `final / stage` |
| stale、reread | 第一次把标题 `tag` 改为 `next`，第二次要改其下的 `old` | 沿用旧上下文被拒，第一次写入保留。回读 9 字节并据此更新标题后成功 |
| duplicate、heading | 两处原本就有 `old`，意图改右侧 | 单独减去 `old` 命中左边。加上 `@@ right` 后命中右边 |
| exact-first、trim | 首行有四空格缩进，发送无缩进的旧行 | 后面有完全相同的行时优先命中后者。只有缩进行时也能成功，替换后的新行不自动恢复缩进 |
| context | 纯上下文行原有四空格，补丁中省略这四空格 | 直接工具与固定 Rust 片段保留原上下文缩进，独立命令在该构建下会丢掉这四个空格 |

每一路均为 18 条构造轨迹、26 次补丁调用，含 23 次成功返回和 3 次定位拒绝。四次策略回读共 65 字节。直接工具和固定 Rust 片段中，`alias`、`duplicate`、`serial`、`read-bare` 四条轨迹有成功返回却错改目标的步骤。独立命令还在 `context` 中影响了一行本应不变的内容。脚本逐步核对返回和实际文件，刻意将这些错误结果列为反例。样例是为触发边界而选取的，比例不能用作一般任务失败率。

## 对应的公开实现

固定 [openai/codex 的 e22a98b](https://github.com/openai/codex/commit/e22a98b11ee838bdd41c04d6ac397336e9df9f69)。[file_update.rs](https://github.com/openai/codex/blob/e22a98b11ee838bdd41c04d6ac397336e9df9f69/codex-rs/apply-patch/src/file_update.rs#L46-L165) 在一次文件更新中先以原始行计算替换区间。非空旧行命中后，搜索起点移到该匹配末端，带标题时先越过标题。[seek_sequence.rs](https://github.com/openai/codex/blob/e22a98b11ee838bdd41c04d6ac397336e9df9f69/codex-rs/apply-patch/src/seek_sequence.rs#L29-L110) 逐级放宽匹配，先精确，后处理行尾空白、两端空白及部分 Unicode 标点，每一级按顺序取第一个命中。[text_file.rs](https://github.com/openai/codex/blob/e22a98b11ee838bdd41c04d6ac397336e9df9f69/codex-rs/apply-patch/src/text_file.rs#L79-L119) 根据已定位的区间重建文件。

它解释了同一组补丁为何可以命中不同位置。批量应用的正确性要求先定位到预期区间，随后才可使用[多写与重定位证明](Splice.md)。第二段若依赖第一段的新内容，需在新版本上定位，或先把两个修改合成为一次替换。确定性更新下的回读条件见[写后观察](Readback.md)。以上测试没有覆盖多文件事务、重命名、EOF 特例、并发写入或跨进程可见性。

## 三条复验路径

在研究目录使用 Python 3.10 或更高版本，测试只写临时目录。

```sh
python3 -B scripts/edit_codex.py
python3 -B scripts/edit_codex.py --upstream /path/to/codex/codex-rs/apply-patch/src
python3 -B scripts/edit_codex.py --interactive
```

1. 第一条调用 PATH 上的 `apply_patch`。本轮命令的 SHA-256 为 `0752792c231e6e0ccb454b068e99832c97faec4bbce029c6f67b933b116c7043`。脚本仅为这一构建单列上下文缩进丢失的预期，其他构建默认要求保留。
2. 第二条需上述固定提交的源码和支持 2024 edition 的 rustc。脚本核对三个源文件摘要，编译原始查找和文件重建模块及原样提取的 `compute_replacements` 函数。补丁解析仅覆盖样例语法，文件读写和错误类型由测试适配。没有运行整个上游仓库的命令行客户端。
3. 第三条用于有直接补丁工具的环境。每行 JSON 的 `patch` 字段含当前临时文件绝对路径。把该字符串交给工具，成功输入 `ok`，明确的找不到预期行输入 `missing`，其他错误应停止。每次反馈后脚本先读取实际文件核对，再发下一步。本轮实际逐条调用了 `tools.apply_patch`。同环境的 `codex --version` 为 `0.172.0-alpha.2`，它不能证明上述三个执行入口共享同一个版本。
