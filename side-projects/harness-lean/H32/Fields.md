# H32　从实际发送的字段推导 token 分界

[15 种方案总表](report.md)比较新增 token。独立多写与写后再读采用同一组字段，但付固定开销的次数不同。[Fields.lean](Fields.lean)按字段出现次数构造交换，[Thresholds.lean](Thresholds.lean)在这些交换上证明交叉点。公式是编码模型的结论，不预设厂商模型的分词方式。

## 从字段到交换

设 $n=k+1$。每个交换是一对长度，分别计模型输出的参数、工具返回的内容。记参数与返回之和为交换长度。初读长 $R$。写操作的一次性封装与固定成功回执共计 $f$，只在整批出现一次的正文记为 $z$。每处请求内有若干文本字段和操作标记，成功回执中也可能逐处返回新锚点。标记与相应的逐处回执共计 $a$。普通读以外的标签放在读返回中，另计 $d$。同一个字段只归入一个位置。

设第 $i$ 处除标记外的字段列表为 $P_i$。将请求字段合入一条命令，逐处回执合入返回，得到

$$
U=R+d+f+z+\sum_{i=1}^n\left(a_i+\sum_{x\in P_i}x\right).
$$

等长时最后一项为 $n(a+\sum_{x\in P}x)$。`batch_sum` 对等长列表展开两列求和。逐项执行时每处支付一份封装与回执。Claude 精确替换的列表是 $[o,u,v,u]$，$o,v$ 为目标旧文、新文，$u$ 为一份消歧上下文。故基准为

$$
U_C=R+n(f_C+o+v+2u).
$$

`separate_sum` 与 `baseline` 从逐次交换求和得到这一等式。下文用 $K=f_C+2u$，$J=K+o$。定位时上下文与行内未改正文可以在不同方案中覆盖同一段文字。在同一个方案中没有对同一份已发出的文字重复收费。

**Batch Exact。** 同一初稿保留每项的旧文和新文，固定头由全部请求项共用。若每项发送单份定位上下文 $u_B$ 两次，另付操作标记 $a_B$，则

$$
U_B=R+d_B+f_B+n(o+v+2u_B+a_B).
$$

$d_B$ 计读到版本凭据的额外长度，$f_B$ 计含版本的固定写头与成功回执。字段展开见 [BatchFields.lean](BatchFields.lean)。[对照表](BatchCompare.md)还给出整批失败重传、按版本分轮及单方免读时的分界。

## 旧文与新文何时消去

**精确替换、补丁和成对查找块。** Peri 的逐项成本相同形式，允许不同的封装与消歧长度。Codex 或 Git 的相互分离的补丁块用 $[c,o,e,v,e]$。其中 $e$ 是目标所在行未改的前后两段之和，$c$ 是该块额外携带的上下文行。两份 $e$ 来自旧行与新行。两边消去 $R+n(o+v)$，补丁占优恰好当

$$
 f_P+n(2e+c_P+a_P)<n(f_C+2u).
$$

搜索块与替换块各复制一次上下文时，$c_P$ 换成 $2c$。允许省略捕获时，$e$ 换成仍保留的 $e'$，捕获与引用语法计入 $a$。这一行只覆盖两侧对称保留的编码。路径若逐块重复，重复部分也属于 $a$。相邻修改合并成共享上下文的单块时，逐处单独计算的假设不成立。

**行、快照和列范围。** Hashline 的每项是 $[v,e]$，在读返回中逐行追加 $Lh$ 或对整份视图追加 $t$。其中 $L$ 是可见行数。共同的 $R+nv$ 抵消，只有基准发送的旧文留在右侧。于是

$$
d+f_H+n(e+a_H)<n(f_C+2u+o).
$$

LSP 的精确列范围只发 $[v]$ 和坐标，所以 $e=d=0$，版本标识单独计入固定头。两个 Hashline 协议直接比较，连 $e$ 也抵消。逐行标签严格更省恰好当

$$
Lh+f_H+na_H<t+f_S+na_S.
$$

**跨段替换和整文件。** 整段拼接把中间所有未改间隔 $G$ 与最外层上下文 $s$ 都发送两遍。消去新旧正文和一份相同封装，剩下 $2(G+s)<(n-1)f_C+2nu$。全文重写不发送旧文，只发送一次最终文件中未改的正文 $M$，故 $f_W+M<nJ$。这里 $M$ 不含已经计入 $nv$ 的新文。

**可复用规则。** 全替只发送一次共同旧文和新文，额外发送标志 $b$。消去一份 $f_C+o+v$，分界为 $b<(n-1)(f_C+o+v)+2nu$。当一条正则或结构规则能复用同长片段 $q$，其旧模式和新模板的字面部分分别长 $o-q,v-q$。其余作用域、操作标记和引用符号按实际出现次数归入 $c,a$。此时

$$
f+a+c+(o-q)+(v-q)<n(K+o+v)
\iff
f+a+c<nK+(n-1)(o+v)+2q.
$$

这里 $0\le q\le\min(o,v)$。该表达式针对一个可共用的模板、一次捕获在两侧各少发一份的子集。多次引用、不同长度的展开或多轮规则不满足该表达式的假设。所有命中必须恰好属于目标集合。未通过目标验收的路径不参与排序。

## 修改几处开始反转

对 $F+np<nB$，当 $p\ge B$ 时，左侧不可能严格更小。若 $p<B$，移项并做整数除法得到 $n>\lfloor F/(B-p)\rfloor$。故在其他字段不随 $n$ 改变时，最小正整数修改处数为

$$
n_P=\left\lfloor\frac{f_P}{f_C+2u-2e-c_P-a_P}\right\rfloor+1,\qquad
n_H=\left\lfloor\frac{d+f_H}{f_C+2u+o-e-a_H}\right\rfloor+1.
$$

各式仅在分母严格为正时适用。若分母整除分子，商对应平局，再多一处才严格更省。设补丁每处净节省 $\Delta=f_C+2u-2e-c_P-a_P>0$，固定头恰为 $m\Delta$，$m\ge2$。则 $m$ 处时平局，$m+1$ 处时一次合批严格占优，拆成 $m+1$ 轮且各轮只改一处则严格落后。`tie_then_win` 同时证明这三个结论。

若 $L$ 随文件变化，给定修改处数时也可以解出可见行数上界。令 $T=nJ$，$Z=f_H+n(e+a_H)$。当 $h>0$ 时，逐行 Hashline 胜出的充要条件是

$$
Z<T,\qquad L\le \left\lfloor\frac{T-Z-1}{h}\right\rfloor .
$$

因为严格不等式 $Lh+Z<T$ 对整数等价于 $Lh\le T-Z-1$。额外的 $Z<T$ 排除了预算不足时自然数减法截到零产生的假解。若 $h=0$，只比较 $Z<T$。

## 写后回读与前写影响

每次必须观察新版本并回读，且每轮只改一处时，表中的多写不等式在每一轮取 $n=1$。等长的 $m>0$ 轮都乘 $m$，严格次序保持。若首写后出现重复，第二步的 $u$ 和 $c_P$ 可能增加。对每轮数据不同、每轮含 $n_j$ 处修改的补丁，`variable_patch` 证明

$$
\sum_j [f_{P,j}+n_j(2e_j+c_{P,j}+a_{P,j})]
<
\sum_j n_j(f_{C,j}+2u_j).
$$

各轮可在开始时读不同窗口，双方相同的那一笔普通读取在该轮抵消。`variable_anchor` 对锚点证明相应条件

$$
\sum_j [d_j+f_{H,j}+n_j(e_j+a_{H,j})]
<
\sum_j n_j(f_{C,j}+2u_j+o_j).
$$

若某一方独自补读或触发拒绝，额外交换不能抵消。一次失败把请求固定部分、请求正文和失败诊断计入代价，不含成功回执。[重试证明](Reprice.md)给出首写制造重复后五条正确路径，包含重发新文的反例。

## 直接比较 Hashline 和 Codex

在各自一读一写、均能合批时，两者用相同的最终文本。消去共同的读、每项新文和一份行内未改正文，Hashline 新增量更小当且仅当

$$
d+f_H+na_H < f_P+n(o+e+c_P+a_P).
$$

若计算每次操作独占一轮、历史完整、仅有一次末尾汇总时的累计输入，$d$ 出现两次，写交换只出现一次。`anchor_patch_history` 证明分界仅把左侧的 $d$ 换成 $2d$。这不改变新增量的口径。

## 机器核验

| 命题 | 入口 |
|---|---|
| 交换与基准 | [Fields.lean](Fields.lean) 的 `batch_sum`、`separate_sum`、`baseline` |
| 精确、补丁、成对文本 | `peri`、`patch_iff`、`paired_iff` |
| 标签、范围、整段、全文 | `anchored_iff`、`ranges_iff`、`span_iff`、`whole_iff` |
| 规则和全替 | `rule_iff`、`replace_all_iff` |
| 整数界与直接比较 | [Thresholds.lean](Thresholds.lean) 的 `crossing`、`patch_count`、`anchor_count`、`visible_rows`、`anchor_patch`、`tags`、`anchor_patch_history` |
| 读取频率与排序反转 | `rounds_sum`、`serial_iff`、`serial_patch`、`serial_anchor`、`patch_flip`、`tie_then_win` |
| 可变字段与失败 | `variable_sum`、`variable_patch`、`variable_anchor`、`extra_context`、[Reprice.lean](Reprice.lean) |
| 不可加误差界 | [Residual.md](Residual.md) · [Residual.lean](Residual.lean) |

[研究结论](report.md) · [完整交换模型](Protocols.md) · [协议与源码范围](Methods.md)
