# H32　协议与可复核证据

[研究结论](report.md) · [最优分界](Optimal.md) · [数学证明](Proofs.md)

**同批先定位、逐项重搜和允许部分提交是三个独立选择。** 例如 `abb` 上按初稿定位并执行 `a→b` 和 `bb→a` 得到 `ba`。若逐笔重搜，首笔生成 `bbb`，Peri 按非重叠匹配取前两个 `b`，两笔均成功却得到 `ab`。本页区分各协议实际检查的证据、受控回放的结果和逻辑字节量。任何字节量均不能直接换算为 token。

## H32.34　前写、定位与费用的独立复核

运行 `lake build H32.Shift` 后运行 [python3 -B scripts/edit_shift.py](../scripts/edit_shift.py)。57,649 组输入全部一致。其中 33,875 组核对行为，23,774 组核对采购价格。Python 给每个原始行分配独立对象身份，用插入、删除和替换保留未改对象。Lean 只得到前后缀、待发偏移和旧段，无法读取 Python 的验收答案。脚本同时核对独立探测、按序实际写入的局部计数、两类凭据失效数、跨界候选与字面请求的整份后像。

| 插行后结果 | 旧锚点拒绝 | 旧锚点成功但错写 | 合计 |
|---|---:|---:|---:|
| Claude 原段正确 | 16,920 | 7,050 | 23,970 |
| Claude 原段拒绝 | 2,640 | 1,407 | 4,047 |
| 合计 | 19,560 | 8,457 | 28,017 |

插行组枚举三种行值、原长 2 至 6。选取每个原本唯一的相邻两行段，在段首或之前的每个间隙插入三种行值之一。目标是改掉原段第一行。插入必然引起位移，故沿用旧行号没有正确命中。两边都照发原请求，不允许试探前更新证据。这里的 7,050 是特定构造计数，不能用作生产错误率或两种优化策略的胜率。

另有等长前缀 1,260 组、增长 840 组、缩短 840 组、破坏目标段 2 组，以及 729 条连续前写，每条按相对初稿的净位移 $+2,+1,-1,0$ 核对 4 次。每次试探使用当时稿件的副本，不影响下一次前写。异位后回到原位也要重新判断有效性。

费用对照取初读行数 0、1、2、3、6、7、8、12，后续 0 至 3 轮。每轮枚举初读前至多三行的全部需求子集。Python 枚举按需采购的每一种分批方式，只在第一次提供全发选择。后续轮假设旧凭据确实失效，不能从已有标签抵扣。

| 故意引入的错误 | 与 Lean 不同的组数 |
|---|---:|
| 同文必为同一对象 | 11,368 |
| 位移必定触发拒绝 | 11,368 |
| 文件一变全拒绝 | 12,937 |
| 整段按首个命中执行 | 7,645 |
| 忽略重叠候选 | 1,431 |
| 忽略前缀与原段交界 | 1,458 |
| 继续使用已失效的凭据 | 23,388 |
| 每一段都凭空获得初读全发的机会 | 10,474 |

负对照分别计数，输入可以重叠。一般性保证与反例见[证明](Proofs.md)，具体任务的付费规则见[最优报告](Optimal.md)。

## H32.27–31、33　两种独立策略的对抗验证

先运行 `lake build H32.Duel`，再运行 [python3 -B scripts/edit_duel.py](../scripts/edit_duel.py)。Python 独立生成请求、执行并计价，用相同输入向 Lean 查询最小费用或无解。没有调用分词器。完整运行共 3,026 组，全部一致。

| 核对内容 | 组数 | 独立算法与范围 |
|---|---:|---|
| 单次唯一字面替换 | 961 | 长度 0 至 4 的 31 个二元串，两两组合。按长度差枚举非空旧文和可行长度的全部新文，含空稿和变长。两种原子分别计 1 和 8 |
| 左侧或双向消歧 | 702 | 枚举可用起止位置，直接核验唯一性和全文后像，含插入、删除与非等价宽度 |
| 重排、合并与观察点 | 522 | 用位掩码切分相邻窗口后枚举排列，按指定次序消费中间正文。含全程无需中间版本与强制中间版本两种要求 |
| 普通与全替换的等长单调路径 | 341 | 长度 0 至 4 的所有等长二元串对。Python 枚举旧子串与等长新串，用 Dijkstra 搜索。Lean 枚举中间正文并按剩余差异递归 |
| 行标签 | 500 | 每轮 5 种需求，连续 3 轮，初读行数为 2、7、14、30。按每行首次出现的轮次独立计算最低价 |

故意改坏 Python 规则后，放宽唯一性为首个命中有 102 组与 Lean 不同，允许全替换消费重叠命中有 44 组不同，跳过观察点有 182 组不同，重复计收标签有 226 组不同。四组负对照都触发了差异。数字只表示这些构造输入能检出特定错误。一般性结论由[数学证明](Proofs.md)和 [Lean](Duel.lean) 给出，十三项任务的参数见[报告](report.md)。

## 读写交替的模型对照

先运行 `lake build H32.Flow` 和 [python3 -B scripts/edit_methods.py](../scripts/edit_methods.py)。底层方法与长流程模型可单独构建，不依赖代价表或固定场景。Python 用首尾字节查找和正向拼接作独立参考。双方按同一序列刷新或保留旧视图，逐步核对所见版本、实际版本、文件、发布标志、整次拒绝、混合提交与逐项位图。

固定种子 32023，48 条序列各 384 次编辑，共 5,406 次读和 18,432 次编辑。逐步结果均一致，含 6,388 次发布，其中 442 次部分成功。输入会刻意复用旧证据、给出空或缺失窗口。12,044 次整次拒绝是构造样本计数，不能外推失败率。六个单步负对照均产生分歧，覆盖唯一与首处互换、忽略行标签、正文或版本、以及把部分成功改成整批拒绝。

[长流程见证](Scenarios.lean)单独检查 3 个边界。首批 `A→XY、D→Z` 在 `AB` 上只通过第一项，若沿用首次快照补 `B→Z` 会被拒绝。按实际位图更新后无需重读即可得到 `XYZ`。首写生成重复旧文时，即使读了也可能仍需消歧。若外部写者在第二次调用前把 `DBC` 改为 `CBC`，中间一行随后改为 `F`，重放者仍以为首行是 `D`，末次裸改 `C→G` 会产生 `GFC`，重读者加前文则得到目标 `CFG`。两条路径的三份回执完全相同。

### 复算长链账单

[LongRun.lean](LongRun.lean) 逐项执行四种方法（Hashline 分两种）并核对计数、终稿和各项费用。以下在课题根目录运行，输出每个方法的尝试数、读取数、拒绝数、终稿与新增 token。列顺序为逐次读、重放、报错后读、始终沿用首次视图。最后一列未完成目标。输入费率见[费用表](Optimal.md)。

```sh
lake build H32.LongRun
lake env lean --stdin <<'LEAN'
import H32.LongRun
open H32 H32.LongLoop H32.LongPrice H32.Flow
#eval LongRisk.kinds.map (fun m =>
  let inspect := fun p n =>
    let t := start p (state 0) (stages m n)
    (t.log.length, t.reads.length, t.errors, t.final.doc, sampleCost m t)
  (m, [inspect always 100, inspect replay 100, inspect onError 199, inspect keep 100]))
LEAN
```

## Peri 的查找与文件流量

基线 [8f4ed58](https://github.com/KonghaYao/peri/tree/8f4ed5826af9350b0551cff81c0975054fa98680) 的 [Edit](../../../mcp-packages/workspace/src/filesystem/edit/edit_file_tool.rs) 在读前拒绝空旧串。持[进程内目标锁](../../../mcp-packages/workspace/src/filesystem/transaction.rs)读完整文件，成功时写临时文件再重命名。每次调用独立提交。锁只约束参与同一进程内锁协议的写者。

设已有 UTF-8 文件 $x$，非空旧串 $u$，新串 $v$，从左到右有 $m$ 次非重叠命中。路径、编码、保护和提交均允许时，默认替换要求 $m=1$，全替要求 $m>0$。扫描每命中一次就消费 $|u|$ 个源字节、输出 $|v|$ 个字节，否则原样复制一字节。扫描不回到新文，对剩余长度归纳，成功后的文件 $y$ 满足

$$
|y|+m|u|=|x|+m|v|.
$$

只从原文推进游标，计数独立于新文。拒绝时文件不变。见 [Model.lean](Model.lean) 中 `H32.Peri` 的 `length_eq`、`same_count`、`accepted` 和 `rejected`。

- **歧义。** `ab` 先改 `a→b`，再发 `b→x` 会被拒。读到 `bb` 后发 `bb→bx` 才能只改第二处。相反，`aaa` 中 `aa` 虽有两个起点，非重叠扫描只计一次，`aa→b` 得 `ba`。批量模型逐个检查所有起点，会拒绝该项。
- **身份漂移。** `ab→ba` 后发旧指令 `a→x` 成功得到 `bx`。若要改原第一位置，则需要 `xa`。即便旧串是此前整个文件，外部追加后它仍可能是唯一前缀。见 `ambiguity`、`stale_unique`、`overlap`、`whole_stale`。

记内部读取 $P$、其中拒绝所读 $D$、成功写入 $W$、首末长度 $F_0,F_t$。每次成功的前后长度差逐项相消得 $W+F_0+D=P+F_t$。加上显式回读 $R$，文件流量为 $P+W+R$。取 $b^{k+1}a^n$，$n\ge1$、$F=k+n+1$。每次 `ba→bb` 恰好向右推进唯一边界一位，归纳得 $n$ 步后为 $b^F$。逐写、写间全读、一次全替 `a→b` 分别花 $2nF,(3n-1)F,2F$ 字节。$k=0,n=32$ 时为 **2,112、3,135、66 B**。全替要求所有匹配均属目标且不要求中间版本。对应 `byte_ledger`、`repeated`、`batched`、`strict_saving`。

## 批次与逐项的差分对照

[edit_batch.py](../scripts/edit_batch.py) 用 Python 首尾查找和正向拼接，核对 Lean 的全起点枚举与逆序写。字母表 `ab`，文件长 0–4，旧串长 0–2，新串取空、`a`、`b`、`xy`，批长 0–2。共 25,203 组，另加 5 组 3–4 项的定向样本，覆盖多字节、换行和长度变化。

**整批要求全部通过。** [Batch.lean](Batch.lean) 的 25,208 组均与参考实现一致，556 组通过准备。以下仅比较其中 292 个多项请求与逐次 Peri。逐次执行在一项被拒后继续尝试。

| 逐次结果 | 通过准备的全部 292 组 | 每项均改变旧文的 246 组 |
|---|---:|---:|
| 全部提交且同文 | 241 | 201 |
| 缺少提交 | 35 | 29 |
| 全部提交但异文 | 16 | 16 |

35 组少提交中有 6 组终稿仍相同，故只验终稿为 247 同、45 异。同文替换仅用于探测执行边界。反方向有 24 个重叠起点单项及 1,688 个多项逐次全提交但整批拒绝，包含乱序或依赖前写的情况。负对照中忽略版本、忽略正文、整批失败后只发布首项分别产生 556、556、7,105 组分歧。忽略正文一项刻意注入同版本异文，正常交错不产生这种状态。

**允许跳过失败项。** [Partial.lean](Partial.lean) 在相同的 25,208 组上核对逐项准入、发布结果和回执，全部与独立参考一致。另对八个有序独立窗口穷举 256 种成功与失败组合，检查变长替换后的终稿与逐项回执。11,393 组同时含成功和失败项，其中 4,288 组在一次失败后仍有后项通过。例如 `ABC` 上依次请求 `A→XX`、`D→Y`、`C→Z`，得到“通过、拒绝、通过”，同版提交 `XXBZ`。若每项改为对中间稿从头重搜，每次仍检查所有起点的唯一性，但不再沿用初稿游标，则全部样本中有 1,227 组终稿不同。这个对照同时改变了搜索版本和游标。混合批次的局部通过也不能绕过整份快照的版本核对。

**逐次 Rust 对照。** 既有 `--peri` 回放核对 25,177 个非空序列、49,492 步，逐步状态和文件与独立参考一致。[edit_peri.py](../scripts/edit_peri.py) 另核对 Rust 与 Lean 的 1,321 组、1,448 步及文件流量，放宽唯一门槛后 73 组出现预期分歧。[保护标记检查](../../../peri-acp-types/src/sentinel.rs)的单独拒绝样本不计入。脚本校验源码切片摘要并复用锁内读写、匹配、保护与临时文件替换，适配路径、错误和锁注册，省略回滚记录。未运行完整 MCP、跨进程竞争或故障注入。两种批次策略都仅在模型中执行。

## 各方案读取哪一版

公开文档与源码对照日期为 2026-12-21。除注明的固定提交与样本，链接所指实现可能变化。以下只列影响建模的接口差异。

- **按当前内容查找。** [Claude Code Edit](https://code.claude.com/docs/en/tools-reference#edit-tool-behavior) 每次给一对旧文和新文，要求唯一或明确全替。预读因工具和权限而异。[Aider](https://aider.chat/docs/more/edit-formats.html) 可发全文，或按 [SEARCH/REPLACE](https://github.com/Aider-AI/aider/blob/main/aider/coders/editblock_coder.py) 逐块写入，后块可能看到前块结果。
- **按原文或版本定位。** [Git apply](https://git-scm.com/docs/git-apply) 默认因不可用块整体中止，`--reject` 允许成功块落地。[LSP](https://github.com/microsoft/language-server-protocol/blob/gh-pages/_specifications/specification-3-14.md#textedit) 使用文档范围，可核对版本。[sloppy](https://github.com/can1357/oh-my-pi/blob/main/docs/tools/edit.md#sloppy-mode-default) 的同文件块基于原文，省略上下文后仍须定位到正确目标。
- **按规则选取。** [Regex](https://docs.python.org/3/library/re.html#re.sub) 按当前文本作非重叠替换，[ast-grep](https://ast-grep.github.io/guide/rewrite-code) 以语法节点和捕获模板选取目标。两者都需核对完整命中集合。其他编辑表示的任务见 [Diff-XYZ](https://arxiv.org/abs/2510.12487)。

### Codex 多段补丁

固定 [e22a98b 的 apply-patch 源码](https://github.com/openai/codex/tree/e22a98b11ee838bdd41c04d6ac397336e9df9f69/codex-rs/apply-patch/src)。`compute_replacements` 沿初稿推进游标，`seek_sequence` 从精确匹配逐级放宽空白与部分 Unicode 差异，每级取首处。解析全部区间后再重建文件。

初稿 `left / x / right / old`，目标 `left / old / right / new`，斜线代表换行。一次两段请求 82 B，正确。分两次只给裸 `old` 共 140 B，误改左侧。即使中间回读 19 B 仍然错。第二次带 `right` 时共 147 B，正确。若第二块应消费第一块新文，初稿上可能找不到，也可能误取别处的同名旧行。

[edit_codex.py](../scripts/edit_codex.py) 对直接工具、独立命令和固定 Rust 片段各检查 18 条轨迹、26 次调用，其中 23 次返回成功、3 次定位拒绝。`alias`、`duplicate`、`serial`、`read-bare` 均出现成功却错改。脚本标识的旧命令构建在 `context` 中还会丢失四个空格。片段驱动替代解析和文件 I/O，只覆盖样例语法。

### Hashline

[逐行标签](https://pi.dev/packages/pi-hashline-edit)在每个可见行计费，可返回新的局部锚点。[oh-my-pi 的快照模式](https://github.com/can1357/oh-my-pi/blob/main/docs/tools/edit.md#hashline-input) 每文件用一个标签，允许尝试恢复旧位置。短标签不保证历史身份。

[edit_hashline.py](../scripts/edit_hashline.py) 抽取 [b74e692](https://github.com/can1357/oh-my-pi/tree/b74e6928ac1e9d84cf65eaa8d5e53c2eb8bd7906) 的 `crates/diff/src/lib.rs` 与 `crates/edit/src/modes/hashline/patcher.rs`。五组定位检查表明，插入后旧第 2 行的证据可移至第 3 行，原位改写后不继承。带原正文的追加在新行号通过、旧行号失败。生成同文副本后证据失效。区间首尾证据有序可通过，多复述邻行会失败。这里只检查局部候选，未运行完整快照恢复或提交。

## 编码字节与复验

[edit_matrix.py](../scripts/edit_matrix.py) 在内存核对 512 个小文件定位探针、7 种编码共 224 组费用、124 种前缀长度共 372 个闭式数值。样例使用 128 行、每行 128 个 ASCII 字节另加 LF，路径 `/p`，初读带行号，独立改第 1、17、…、113 行。取每处前缀 $5\le m\le128$ 字节，每次工具调用另计非负整数 $\lambda$。由 [Cost.lean](Cost.lean) 中 `H32.Matrix` 对读写与最小锚点回执求和得

$$
C_{\rm literal}=17334+16m+9\lambda,\qquad
C_{\rm snapshot}=18100+2\lambda,\qquad
C_{\rm patch}=19088+2\lambda.
$$

精确替换低于快照恰好当 $16m+7\lambda<766$。按纯字节比较，分界在 47 与 48 之间。对同行连续 8 写，逐行标签每次写省 105 B，每次全读多 384 B，所以只初读时省，逐次全读时反而更贵。全部 128 行改同一字符的全替为 17,005 B，只改 8 行却全替会误改 120 行。计量省略通用回执、权限、诊断及外层封装，工具次数不代表模型轮数。

在 `side-projects/harness-lean` 用 Python 3.10 以上运行。核心模型不依赖外部源码，`--peri` 和 Peri 片段另需 rustc。

```sh
lake build H32
python3 -B scripts/edit_batch.py
python3 -B scripts/edit_batch.py --peri
python3 -B scripts/edit_peri.py
python3 -B scripts/edit_matrix.py --details
```

外部对照按需选用。默认 Codex 命令从 PATH 取 `apply_patch`，交互入口逐条交给直接工具并回填 `ok` 或 `missing`。源码入口校验固定提交的 LF 文件摘要，用支持 2024 edition 的 rustc 编译。

```sh
python3 -B scripts/edit_codex.py
python3 -B scripts/edit_codex.py --interactive
python3 -B scripts/edit_codex.py --upstream /path/to/codex/codex-rs/apply-patch/src
python3 -B scripts/edit_hashline.py /path/to/oh-my-pi
```
