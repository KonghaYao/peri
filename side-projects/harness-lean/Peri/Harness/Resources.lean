import Std

/-!
# 后台注册票据与展示窗口（ARC-RCRA-MESSAGE-001）

取已经开始执行、使用 Kill 句柄的一次 Shell 注册，按注册表操作的串行边界观察。
token 抽象 TaskRegistrationTicket.same_registration 的回执身份。即使公开任务 ID
相同，不同注册的 token 也不同。accepted 指注册票据已结算（含无回调的本地收尾），
stopped 指注册表已收到外部停止确认。两者都由外界提供，不证明 OS 进程实际终止。
投递失败时仍保留责任。模型不推断回调最终到达，也不证明并发操作可线性化。

对照 docs/design/16-session-async-tasks.md、19-resource-lifetimes.md 和
peri-agent/src/agent/async_tasks/ 下的 registration.rs、
registry/background_task_registry.rs、settlement/registry_settlement.rs、
task_projection.rs 与 projection_retention_test.rs。
-/

namespace Peri.Harness.Resources

inductive Event where
  | accepted (token : Nat)
  | stopped (token : Nat)
  | cancelled
  | deliveryFailed
  | projectionPressure
  deriving DecidableEq

structure Receipt where
  accepted : Bool
  stopped : Bool
  deriving DecidableEq

def step (token : Nat) (s : Receipt) : Event → Receipt
  | .accepted t => { s with accepted := s.accepted || token == t }
  | .stopped t => { s with stopped := s.stopped || token == t }
  | .cancelled | .deliveryFailed | .projectionPressure => s

/-- 任意有限轨迹中，两项状态各自只累积与本票据相符的证据。 -/
theorem receipt_trace (t : Nat) (events : List Event) (s : Receipt) :
    let r := events.foldl (step t) s
    (r.accepted = true ↔ s.accepted = true ∨ .accepted t ∈ events) ∧
    (r.stopped = true ↔ s.stopped = true ∨ .stopped t ∈ events) := by
  induction events generalizing s with
  | nil => simp
  | cons e rest ih =>
    simp only [List.foldl_cons]
    obtain ⟨ha, hs⟩ := ih (step t s e)
    simp only [ha, hs]
    cases e <;> simp [step, or_assoc]

/-- 公开 ID 复用后，在轨迹的任意位置插入旧回执都不影响新注册的状态。 -/
theorem stale_inert (old current : Nat) (h : current ≠ old) (s : Receipt)
    (before after : List Event) :
    let run := List.foldl (step current) s
    run (before ++ Event.accepted old :: after) = run (before ++ after) ∧
    run (before ++ Event.stopped old :: after) = run (before ++ after) := by
  have h₀ : (current == old) = false := by simp [h]
  simp [List.foldl_append, step, h₀]

/-- 检查回收时另查两份待办表。票据已经结算也不能忽略这些持有者。 -/
structure Outstanding where
  delivery : Bool
  cancelledCleanup : Bool

def releasable (t : Nat) (events : List Event) (owed : Outstanding) : Bool :=
  let r := events.foldl (step t) ⟨false, false⟩
  r.accepted && r.stopped && !owed.delivery && !owed.cancelledCleanup

theorem release_iff (t : Nat) (events : List Event) (owed : Outstanding) :
    releasable t events owed = true ↔ .accepted t ∈ events ∧ .stopped t ∈ events ∧
      owed.delivery = false ∧ owed.cancelledCleanup = false := by
  obtain ⟨ha, hs⟩ := receipt_trace t events ⟨false, false⟩
  simp [releasable, ha, hs, and_assoc]

/-- 仅统计已结清投影，按时间从旧到新排列，以 retained_bytes 作为每条的开销。
    假定每条记录只登记一次、记账准确且 usize 运算不溢出。 -/
structure Budget where
  count : Nat
  bytes : Nat

abbrev Fits (b : Budget) (q : List Nat) : Prop :=
  q.length ≤ b.count ∧ q.sum ≤ b.bytes

def trim (b : Budget) : List Nat → List Nat
  | [] => []
  | n :: q => if Fits b (n :: q) then n :: q else trim b q

/-- 淘汰后只保留同时满足两项预算的后缀，包含零预算情形。 -/
theorem trim_spec (b : Budget) (q : List Nat) :
    Fits b (trim b q) ∧ ∃ dropped, q = dropped ++ trim b q := by
  induction q with
  | nil => simp [trim, Fits]
  | cons n q ih =>
    rw [trim]
    split
    · exact ⟨by assumption, [], rfl⟩
    · obtain ⟨fits, dropped, h⟩ := ih
      exact ⟨fits, n :: dropped, congrArg (List.cons n) h⟩

/-- 任意符合预算的后缀，其长度均不超过 FIFO 实际留下的后缀。 -/
theorem trim_longest (b : Budget) (dropped kept : List Nat) (h : Fits b kept) :
    kept.length ≤ (trim b (dropped ++ kept)).length := by
  induction dropped with
  | nil =>
    cases kept with
    | nil => simp
    | cons n q =>
      rw [List.nil_append, trim, if_pos h]
      exact Nat.le_refl _
  | cons n rest ih =>
    rw [List.cons_append, trim]
    split
    · simp only [List.length_cons, List.length_append]
      omega
    · exact ih

/-- 在轨迹末端评估一次回收资格。none 表示仍须持有注册。
    some [] 表示已释放注册，但最新展示记录也已被淘汰。 -/
def retire (b : Budget) (q : List Nat) (charge t : Nat) (events : List Event)
    (owed : Outstanding) : Option (List Nat) :=
  if releasable t events owed then some (trim b (q ++ [charge])) else none

theorem retirement_safe (b : Budget) (q : List Nat) (charge t : Nat)
    (events : List Event) (owed : Outstanding) (out : List Nat)
    (h : retire b q charge t events owed = some out) :
    .accepted t ∈ events ∧ .stopped t ∈ events ∧ owed.delivery = false ∧
      owed.cancelledCleanup = false ∧ Fits b out := by
  simp only [retire, release_iff] at h
  split at h
  · rename_i evidence
    obtain ⟨accepted, stopped, delivered, cleaned⟩ := evidence
    cases h
    exact ⟨accepted, stopped, delivered, cleaned, (trim_spec _ _).1⟩
  · contradiction

-- 结果已经接纳，旧票据的停止回执仍不能证明新执行已清理。
private theorem reject_stale_stop : retire ⟨2, 7⟩ [1] 4 2 [.accepted 2, .projectionPressure, .stopped 1]
    ⟨false, false⟩ = none := by decide

-- 取消后的投递失败，即使确认执行已停止，注册表也须保留责任。
private theorem retain_failed_delivery : retire ⟨0, 0⟩ [] 8 2 [.cancelled, .deliveryFailed, .stopped 2,
    .projectionPressure, .accepted 1] ⟨true, false⟩ = none := by decide

-- 即使两项证据齐备，仍不能忽略待清理表。
private theorem retain_pending_cleanup : retire ⟨2, 7⟩ [] 1 2 [.accepted 2, .stopped 2] ⟨false, true⟩ = none := by decide

-- 重试成功后准许回收。最新一条本身已超出字节预算。
private theorem release_after_retry : retire ⟨2, 7⟩ [1] 8 2 [.cancelled, .deliveryFailed, .stopped 2,
    .projectionPressure, .accepted 2] ⟨false, false⟩ = some [] := by decide

end Peri.Harness.Resources
