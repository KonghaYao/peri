# H32　连续编辑的协议与实现对照

一次请求里出现多段补丁，不代表后段能看见前段刚写出的文本。本页比较**定位依据、后段看见的版本和提交后得到的证据**。仅比较末态时，所有方案均允许合并预先可知的中间结果。

下表核对公开文档和源码，检索日为 2026-12-21。外部仓库的 `main` 链接会演进，表中列出定位所需的函数或章节。Peri 对照基线为 [8f4ed58](https://github.com/KonghaYao/peri/tree/8f4ed5826af9350b0551cff81c0975054fa98680)。这些是协议证据，未运行各厂商完整客户端。模型和实验覆盖范围以[课题报告](report.md)为准。

## 三类工具实际检查了什么

| 方式与依据 | 定位及多写 | 前写影响后写时 | 计费时易漏的量 |
|---|---|---|---|
| 逐行 Hashline，见[最初提案](https://stencil.so/blog/the-harness-problem)和独立实现 [pi-hashline-edit](https://pi.dev/packages/pi-hashline-edit) | 提案示例用行号和短标签。独立实现用 `LINE#HASH`，同批对同一旧快照验证，自下而上写 | 独立实现会返回变更区新锚点。严格前置、不相交的漂移可以尝试平移并复核，区间内部也有检查。它比只查端点的简化规则更强 | 读取每行的标签、回传的新锚点、漂移失败后的上下文 |
| oh-my-pi 的 [Hashline 模式](https://github.com/can1357/oh-my-pi/blob/main/docs/tools/edit.md#hashline-input) | 同一文件一次提交引用 `[PATH#TAG]` 中四位十六进制快照标签和行范围，例如 `PUT 4.=6:`。同路径合并，行号均指原快照 | [验证规则](https://github.com/can1357/oh-my-pi/blob/main/docs/tools/edit.md#limits-and-validation)允许查快照链尝试恢复过期标签。冲突重叠通常拒绝，相同范围的替换可能合并。成功返回新标签，可有局部预览。格式化可能改变落盘内容 | 文件级标签、可见区间、快照保存与重定位、诊断和预览。此版文档默认 `sloppy`，需要明确选择 Hashline |
| [Claude Code Edit](https://code.claude.com/docs/en/tools-reference#edit-tool-behavior) | 在当前文件查精确旧串，默认要求唯一。加上下文消歧。`replace_all` 表达同一规则全部替换。每个[调用](https://code.claude.com/docs/en/hooks#edit)携带一对旧串和新串 | 多个不同替换可按先后调用，第二次据当时文本匹配。磁盘有其他变化时，若唯一精确匹配且可免提示读取，仍可能成功。依赖周边时需更新视图 | 模型和权限影响预读要求，部分 Bash 查看可满足要求。不能固定按每写一次就多一次显式 Read 计费 |
| Codex [apply_patch](https://github.com/openai/codex/blob/main/codex-rs/apply-patch/src/file_update.rs) | 单个文件更新内，`compute_replacements` 先在 `original_lines` 上顺序找各块，推进搜索游标，再应用替换。旧区间、上下文和新内容共同构成请求 | [seek_sequence](https://github.com/openai/codex/blob/main/codex-rs/apply-patch/src/seek_sequence.rs) 普通匹配依次尝试精确、忽略尾空白、忽略两端空白、部分 Unicode 归一化，各档取首个命中。后块不能拿前块新文本当作同一旧文件上的定位依据 | 补丁边界、重复上下文、定位提示和失败重发。仅取首个精确命中只覆盖其中一条路径，不能推出所有近似命中都正确 |
| Peri [Edit](../../../mcp-packages/workspace/src/filesystem/edit/edit_file_tool.rs) | 当前 UTF-8 文本上用 Rust 的非重叠匹配计数，默认唯一替换，另有全部替换。找不到时给近似提示 | [目标锁](../../../mcp-packages/workspace/src/filesystem/transaction.rs)串行化同进程配合该锁的写者，一次调用内先读再写。前一次可能使旧串消失、变成两处或出现在不同位置 | 模型没发 Read 时，宿主仍执行 `read_pre`。提交前后像可用于回退，工具返回给模型的是摘要。进程内锁不能阻止其他进程写入 |

**版本差异。** 逐行标签和文件快照是两种成本模型。若展示 $n$ 行，每行另增定长标签 $h$ 字节，标签合计 $nh$。若每份文件视图只增加一个 $g$ 字节头，则该部分为 $g$，另外还要计两边的行号、分隔符及省略标记。把前者的每行开销套给后者，会直接改变交叉点。短标签的相等也不构成逻辑对象身份的证明。

## 可替代的方法

| 方式与公开依据 | 如何组织多写 | 何时需要更新依据或拒绝 |
|---|---|---|
| [Aider whole](https://aider.chat/docs/more/edit-formats.html#whole) | 直接发送目标文件全文。所有修改已知时可只发一次最终全文 | 旧视图上的整文件覆盖可能抹掉别人的修改。需另有版本保护或合并，成本随最终文件长度增长 |
| [Aider diff](https://aider.chat/docs/more/edit-formats.html#diff) | 连续多个 SEARCH/REPLACE 块。[EditBlockCoder.apply_edits](https://github.com/Aider-AI/aider/blob/main/aider/coders/editblock_coder.py) 在实际写入路径逐块取内容并写出成功项 | 后块可能看到前写。精确路径取首处，另有缩进容错和跨聊天文件尝试。部分失败时，已落地的块会改变下一次重试的起点 |
| [Git unified diff](https://git-scm.com/docs/git-apply) | 一个补丁可含多处、多文件。可用 `--check` 预检 | 默认有块不适用时整体不落地。`--reject` 允许部分成功，`--3way` 可能留下冲突。预检不保证随后工作区不变 |
| [LSP 3.14 TextEdit 与 TextDocumentEdit](https://github.com/microsoft/language-server-protocol/blob/gh-pages/_specifications/specification-3-14.md#textedit) | 同一文档版本的非重叠原区间加新文本。同位置多个插入按数组顺序 | 版本标识可供客户端核对。若第二项依赖第一项的新文本，同一版本的旧坐标不能直接描述新目标。计量时须另算坐标编码 |
| [ast-grep 结构替换](https://ast-grep.github.io/guide/rewrite-code) | 模式选择语法节点，模板重用捕获结果，一条规则可作用于多处同结构节点 | 前写改变语法树后，原匹配可能失效。结构命中不保证语义正确 |
| [正则批量替换](https://docs.python.org/3/library/re.html#re.sub) | 例如 `re.subn` 一轮对当前字符串从左往右处理不重叠匹配，同时返回次数 | 第二轮规则可能捕获第一轮刚生成的文本。单轮零命中也可正常返回，调用成功不能推出目标集合正确 |
| [oh-my-pi sloppy](https://github.com/can1357/oh-my-pi/blob/main/docs/tools/edit.md#sloppy-mode-default) | 同一文件各查找块以原文为基准，选择一次、全部或邻接插入，可通过省略捕获减少上下文 | 相交目标或依赖前写新文的查找不满足独立多写条件。其他模式的标签成本与恢复行为不能直接迁移 |

## 区分会改变结论的最小场景

以一行一个符号表示文件，方括号中按原顺序列出各行。比较时先保存预期最终文件，再看工具是否报告成功。

| 初始状态与意图 | 可观察的差异 | 对照要求 |
|---|---|---|
| $[A,B,C]$，先在 $A$ 后插入 $X$，再将原 $C$ 改为 $Z$ | 顺次盲用旧行号 3 会修改 $B$。同一基准上的独立修改可逆序实施，串行调用也可把行号改为 4 | 验收 $[A,X,B,Z]$，记录重定位、拒绝和回读次数 |
| $[A,B]$，先将 $A$ 改为 $B$，再只改原来的 $B$ | 第二步只给 $B$ 时，唯一匹配拒绝，首处匹配会改错，全部替换会多改。更新后的准确位置可消歧 | 目标 $[B,Z]$。额外允许提供唯一上下文，计入请求开销 |
| $[A]$，先写 $B$，再将 $B$ 改为 $C$ | 第二步读取第一步生成的内容，旧快照没有 $B$。若只验末态且最终值已知，可合成 $A$ 到 $C$ | 若中间值必须被测试或被其他工具观察，禁止把两次写合成一次 |
| 写后格式化改变下一处内容 | 更新前视图、仅返回成功和得到真实新片段是三种信息状态 | 分别测试全读、按受影响区域读、使用可信新回执。将新片段或版本查询也计费 |

[Diff-XYZ](https://arxiv.org/abs/2510.12487) 提供不同表示的应用、逆应用与生成任务。H32 额外考察中间版本、视图范围、失败重试和最终断言。[token 分界](Protocols.md)描述给定轨迹的条件，不能推算模型端的成功率。
