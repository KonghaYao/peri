# H32　字段代价与完整消息长度的误差

旧文、新文、上下文与锚点分别计价后，其和未必等于最终消息长度。设两条通过同一验收的路径 $X,C$ 的字段和为 $x,c$。完整消息的实际总量为 $a,b$，允许误差为 $\varepsilon_X,\varepsilon_C$。所有量均为非负整数。两个区间内的取值可独立变化，除此之外不作假设。

$$
\max(0,x-\varepsilon_X)\le a\le x+\varepsilon_X,\qquad
\max(0,c-\varepsilon_C)\le b\le c+\varepsilon_C.
$$

## 稳定的排序

**对所有允许的长度，$X$ 都严格更省，当且仅当字段和的优势大于两侧误差之和。**

$$
(\forall a,b\text{ 在区间内},\ a<b)
\iff x+\varepsilon_X+\varepsilon_C<c.
$$

**证明。** 最不利的取值是 $a=x+\varepsilon_X$、$b=\max(0,c-\varepsilon_C)$，两者都在允许范围内。若此时仍有 $a<b$，则 $b>0$，下界没有被截成零，移项即得右式。反向同时利用 $a\le x+\varepsilon_X$ 与 $c\le b+\varepsilon_C$ 即得。见 [Residual.lean](Residual.lean) 的 `endpoints`、`strict_iff`。

- 当 $x+\varepsilon_X+\varepsilon_C=c$ 时，所有允许情形都有 $a\le b$，并且 $a=b=x+\varepsilon_X$ 可达。见 `boundary`。
- 一般地，存在平局当且仅当两个区间相交，即 $|x-c|\le\varepsilon_X+\varepsilon_C$。见 `tie_iff`。
- 若只要求始终不更贵，条件是 $x+\varepsilon_X+\varepsilon_C\le c$ 或 $x+\varepsilon_X=0$。后一个情形来自长度下界为零。见 `weak_iff`。

上述必要性只针对两侧可独立取遍区间的模型。若共享字段造成误差相关，或区间只是宽松上界，严格优势条件仍然充分，但未必必要。两边完全相同的完整交换在新增量中可先抵消。若两条路径中它出现的次数不同，累计历史输入不能直接抵消。

## 从每次交换到整条路径

设第 $i$ 次交换的请求和返回分别有误差上界 $p_i,q_i$。令 $e_i=p_i+q_i$。沿用[序列证明](Tokens.md)的口径，$n$ 次交换的两种总误差界为

$$
\varepsilon_U=\sum_{i=1}^n e_i,\qquad
\varepsilon_I=\sum_{i=1}^n(n-i+1)e_i.
$$

**证明。** 两个区间的上下界可以逐项相加，也可整体乘以非负整数。按交换序列归纳，新增量中每项计一次。完整历史保留且有末尾汇总时，第 $i$ 次交换计入后续 $n-i+1$ 次请求。见 `add`、`scale`、`totals`。

这些公式只传播给定的误差界，不推断任何具体模型的误差值。当两侧误差为零时，严格比较恰好还原为字段和的比较。
