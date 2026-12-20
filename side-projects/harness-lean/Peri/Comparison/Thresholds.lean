import Peri.Comparison.Policy

/-! 直接验证各检查点的动作。阈值使用自然数运算，保留向下取整与严格不等号。 -/
namespace Peri.Comparison

/-- 同步紧急区允许 Micro 当且仅当净收益至少为窗口的十分之一，
且压缩后能留足预留空间。预留超过窗口时，可用空间饱和到零。 -/
theorem peri_emergency_micro_iff (c : Config) (used gain : Nat)
    (hw : c.window > 0) (high : 100 * used ≥ 95 * c.window) :
    periAction c false used gain = .micro ↔
      10 * gain ≥ c.window ∧ used - gain ≤ c.window - c.reserves := by
  have mid : ¬100 * used < 75 * c.window := by omega
  simp [periAction, Nat.ne_of_gt hw, mid, high, minimumGain, reclaim]
  omega

theorem peri_async_never_micro (c : Config) (q : Checkpoint) :
    action .periAsync c q ≠ .micro := by
  simp [action, periAction, show (Profile.periAsync == Profile.periAsync) = true from rfl]
  split <;> (try split) <;> simp

theorem peri_async_prepare_iff (c : Config) (q : Checkpoint) :
    action .periAsync c q = .prepare ↔
      75 * c.window ≤ 100 * (q.used + q.pending) ∧
      100 * (q.used + q.pending) < 95 * c.window := by
  simp [action, periAction, show (Profile.periAsync == Profile.periAsync) = true from rfl]
  split <;> (try split) <;> simp <;> omega

theorem pi_full_iff (c : Config) (q : Checkpoint) :
    action .pi c q = .full ↔ q.used + 16384 > c.window := by
  simp [action]

theorem codex_full_iff (c : Config) (q : Checkpoint) :
    action .codexLocal c q = .full ↔ q.used + q.pending ≥ c.window * 9 / 10 := by
  simp [action, show (Profile.codexLocal == Profile.codexAsync) = false from rfl]

/-- 异步预备不改变 Codex 三种策略进入 Full 的阈值。 -/
theorem codex_profiles_agree (c : Config) (q : Checkpoint) :
    (action .codexRemote c q = .full ↔ action .codexLocal c q = .full) ∧
    (action .codexAsync c q = .full ↔ action .codexLocal c q = .full) := by
  simp only [action]
  split
  · simp
  · repeat' split
    all_goals simp

/-- 固定待提交输入，改变历史长度。Pi 在等号处跳过，Codex 把待提交输入计入。
取 Pi 仍跳过的最长历史即可判定是否存在只有 Codex 触发的区间。 -/
theorem codex_first_iff (c : Config) (pending : Nat) (hw : c.window ≥ 16384) :
    (∃ used, action .codexLocal c { used, pending } = .full ∧
             action .pi c { used, pending } ≠ .full) ↔
      c.window + 10 * pending ≥ 163831 := by
  simp only [ne_eq, codex_full_iff, pi_full_iff]
  constructor
  · rintro ⟨used, h₁, h₂⟩
    omega
  · intro h
    exact ⟨c.window - 16384, by omega⟩

/-- 反向取 Pi 首次触发的历史。两个界限之间的十个整数上，两者同时触发。 -/
theorem pi_first_iff (c : Config) (pending : Nat) (hw : c.window ≥ 16384) :
    (∃ used, action .pi c { used, pending } = .full ∧
             action .codexLocal c { used, pending } ≠ .full) ↔
      c.window + 10 * pending ≤ 163820 := by
  simp only [ne_eq, codex_full_iff, pi_full_iff]
  constructor
  · rintro ⟨used, h₁, h₂⟩
    omega
  · intro h
    exact ⟨c.window - 16384 + 1, by omega⟩

theorem simultaneous (c : Config) (pending used : Nat)
    (lo : 163821 ≤ c.window + 10 * pending) (hi : c.window + 10 * pending ≤ 163830) :
    action .pi c { used, pending } = .full ↔
    action .codexLocal c { used, pending } = .full := by
  simp only [pi_full_iff, codex_full_iff]
  omega

private theorem peri_edges :
    periAction { window := 0 } true 0 0 = .skip ∧
    periAction {} true 95999 0 = .skip ∧
    periAction {} true 96000 0 = .prepare ∧
    periAction {} true 121600 12800 = .full ∧
    periAction {} false 121600 12800 = .micro ∧
    periAction {} false 124801 12800 = .full := by decide

private theorem pending_boundary :
    action .pi {} { used := 111616, pending := 3584 } = .skip ∧
    action .codexLocal {} { used := 111616, pending := 3583 } = .skip ∧
    action .codexLocal {} { used := 111616, pending := 3584 } = .full := by decide

end Peri.Comparison
