import Peri.Comparison.Schedule

namespace Peri.Comparison

/-- 只流逝可重叠的工作，不发布结果。任意分批都给出相同的剩余等待。 -/
theorem tick_many (j : Job) (work : List Nat) :
    work.foldl Job.tick j = j.tick work.sum := by
  induction work generalizing j with
  | nil => simp [Job.tick]
  | cons x xs ih =>
    simp only [List.foldl_cons, List.sum_cons, ih]
    simp [Job.tick, Nat.sub_sub]

theorem wait_after_work (s : State) (j : Job) (c : Config) (work : List Nat)
    (pending : s.job = some j) :
    let ready := work.foldl State.elapse s
    (ready.adopt c).meter.wait = s.meter.wait + (j.remaining - work.sum) ∧
    (ready.adopt c).meter.service = s.meter.service := by
  induction work generalizing s j with
  | nil => simp [State.adopt, pending]
  | cons x xs ih =>
    simp only [List.foldl_cons, List.sum_cons]
    obtain ⟨wait, service⟩ := ih (s.elapse x) (j.tick x) (by simp [State.elapse, pending])
    exact ⟨by simpa [State.elapse, Job.tick, Nat.sub_sub] using wait, service⟩

/-- 与立刻等待同一任务相比，可抵消的前台额外开销最多为已重叠部分。 -/
theorem overlap_break_even (j : Job) (work : List Nat) (extra : Nat) :
    (work.foldl Job.tick j).remaining + extra ≤ j.remaining ↔
    extra ≤ min j.remaining work.sum := by
  rw [tick_many]
  simp only [Job.tick]
  omega

/-- 单次换入总是保留完整追加段。此处是 token 长度，消息顺序另由 AsyncCompact 建模。 -/
theorem landing_preserves_growth (j : Job) (h : History) (growth : Nat)
    (extendsSnapshot : h.size = j.snapshot.size + growth) :
    (j.land h).size = j.cost.replacement + growth := by
  simp [Job.land, extendsSnapshot, Nat.add_sub_cancel_left]

def Meter.total (m : Meter) := m.mainInput + m.auxInput

/-- 每个可复用 token 抵扣 r / d 的输入成本。用等式刻画折扣翻转排序的边界，
避免自然数减法截断。只比较输入，输出价格和质量没有合并到同一分数。 -/
def Meter.discounted (m : Meter) (r d : Nat) := d * m.total - r * m.reusable

theorem discount_break_even (a b : Meter) (r d : Nat) (rate : r ≤ d)
    (ha : a.reusable ≤ a.total) (hb : b.reusable ≤ b.total) :
    a.discounted r d ≤ b.discounted r d ↔
    d * a.total + r * b.reusable ≤ d * b.total + r * a.reusable := by
  have validA := Nat.mul_le_mul rate ha
  have validB := Nat.mul_le_mul rate hb
  unfold Meter.discounted
  omega

end Peri.Comparison
