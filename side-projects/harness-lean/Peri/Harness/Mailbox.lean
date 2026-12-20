import Peri.Harness.Context

/-!
# 主模型请求回执与 Full 保护集

固定一个活跃会话，观察 Receive 已提交的结果。结果身份用 delivery ID 表示，
与任务注册票据分开。保护集合合并 Ready、InFlight、Blocked、Suspended，
不表示它们都可以自动执行。省略排队、持久化失败的内部步骤及调度。

对照 session/async_result_mailbox.rs::{capture_request, cover_after_commit}、
agent/stages/{reason,act}.rs 与 agent/compact_v2/planner/compact_planner.rs。
-/

namespace Peri.Harness.Mailbox

open Context

/-- snapshot 和 projected 分别取自 Reason 的保护集和最终主模型消息。
    committed 表示响应有效且提交屏障通过。inFlight 是 Act 结清时各 ID
    仍在途的 attempt 身份，Stop 或阻塞后的 ID 返回 none。 -/
structure Attempt where
  snapshot : List Nat
  projected : List Nat
  attempt : Nat
  committed : Bool
  inFlight : Nat → Option Nat

def Attempt.included (a : Attempt) : List Nat :=
  a.snapshot.filter fun id => id ∈ a.projected

/-- 先整批复核。重复确认时已经离开保护集的 ID 不会阻止其余 ID 结清。
    只建模已经进入历史且 delivery ID 不复用的结果。 -/
def Attempt.valid (a : Attempt) (pending : List Nat) : Bool :=
  a.committed && a.included.all fun id =>
    !(pending.contains id) || a.inFlight id == some a.attempt

/-- 只核对尚未结清且在主模型请求中实际出现的结果。已经结清的同批 ID
    在 cover_after_commit 里直接跳过，不能阻止其余结果确认。 -/
theorem valid_iff (pending : List Nat) (a : Attempt) :
    a.valid pending = true ↔ a.committed = true ∧
      ∀ id ∈ pending, id ∈ a.snapshot → id ∈ a.projected → a.inFlight id = some a.attempt := by
  simp [Attempt.valid, Attempt.included]
  intro _
  constructor
  · intro check id live snap proj
    simpa [live, proj] using check id snap
  · intro check id snap
    by_cases proj : id ∈ a.projected
    · by_cases live : id ∈ pending
      · exact Or.inr (Or.inr (check id live snap proj))
      · exact Or.inr (Or.inl live)
    · exact Or.inl proj

def settle (pending : List Nat) (a : Attempt) : List Nat :=
  if a.valid pending then pending.filter fun id => id ∉ a.included else pending

theorem removed_iff (pending : List Nat) (a : Attempt) (id : Nat) (h : id ∈ pending) :
    id ∉ settle pending a ↔
      a.valid pending = true ∧ id ∈ a.snapshot ∧ id ∈ a.projected := by
  cases v : a.valid pending <;> simp [settle, v, h, Attempt.included]

/-- 在途结果被挂起或改绑后，同一回执内的其他结果也不会部分结清。 -/
theorem stale_preserves_all (pending : List Nat) (a : Attempt) (id : Nat)
    (live : id ∈ pending) (inc : id ∈ a.included)
    (stale : a.inFlight id ≠ some a.attempt) : settle pending a = pending := by
  unfold settle
  split
  · rename_i valid
    obtain ⟨snap, proj⟩ := List.mem_filter.mp inc
    exact (stale (((valid_iff pending a).mp valid).2 id live snap (by simpa using proj))).elim
  · rfl

structure State where
  archive : Transcript
  pending : List Nat

inductive Event where
  | receive (m : Message)
  | act (a : Attempt)
  | full (summary : Message) (hardMemory : Option Message)

def step (s : State) : Event → State
  | .receive m => ⟨commit s.archive (.append [m]), s.pending ++ [m.id]⟩
  | .act a => { s with pending := settle s.pending a }
  | .full summary memory =>
    { s with archive := commit s.archive (.full s.pending.contains summary memory) }

/-- 仅观察一条结果，其他结果可以正常提交。 -/
def Unconfirmed (id : Nat) : Event → Prop
  | .act a => a.committed = true → id ∈ a.snapshot → id ∈ a.projected →
      a.inFlight id ≠ some a.attempt
  | _ => True

def Protected (s : State) (r : Entry) : Prop :=
  r.message.id ∈ s.pending ∧ r ∈ (reload s.archive).own

private theorem keep_step (s : State) (r : Entry) (e : Event) (h : Protected s r)
    (no : Unconfirmed r.message.id e) : Protected (step s e) r := by
  obtain ⟨live, active⟩ := h
  cases e with
  | receive m =>
    refine ⟨List.mem_append_left _ live, ?_⟩
    have unchanged (x : Entry) : (Change.append [m]).reflag x = x := by
      simp [Change.reflag]
    simp only [step, reload, commit, List.filter_append, List.mem_append]
    left
    simpa [reload, show (Change.append [m]).reflag = id from funext unchanged] using active
  | full summary memory =>
    refine ⟨live, ?_⟩
    simp only [step, full_active, List.mem_append]
    exact Or.inl (List.mem_filter.mpr ⟨active, by simp [live]⟩)
  | act a =>
    refine ⟨?_, active⟩
    change r.message.id ∈ settle s.pending a
    apply Decidable.byContradiction
    intro removed
    obtain ⟨v, snap, proj⟩ := (removed_iff _ _ _ live).mp removed
    have stale := no (Bool.and_eq_true_iff.mp v).1 snap proj
    rw [stale_preserves_all _ _ _ live (by simp [Attempt.included, snap, proj]) stale] at removed
    exact removed live

/-- 无论插入多少次 Full 和其他结果的接纳或确认，遗漏投影、无效提交或过期
    attempt 都无法让这条结果退出保护集或从有效历史消失。 -/
theorem survives (s : State) (r : Entry) (events : List Event) (h : Protected s r)
    (no : ∀ e ∈ events, Unconfirmed r.message.id e) :
    Protected (events.foldl step s) r := by
  induction events generalizing s with
  | nil => exact h
  | cons e es ih =>
    exact ih _ (keep_step s r e h (no e List.mem_cons_self))
      (fun x hx => no x (List.mem_cons_of_mem _ hx))

-- 7 已投影，8 在请求中被省略，9 不在保护快照中。单侧出现不能结清。
private theorem require_both_snapshot_and_projection : settle [7, 8, 9] ⟨[7, 8], [7, 9], 4, true, fun _ => some 4⟩ = [8, 9] := by decide

-- 7 已经结清，8 仍由本轮负责，重复确认不会阻止结清 8。
private theorem ignore_already_settled_id : settle [8] ⟨[7, 8], [7, 8], 4, true, fun id =>
    if id == 7 then none else some 4⟩ = [] := by decide

-- 8 已改绑到另一轮，7 仍在途。整张回执失效。
private theorem reject_mixed_stale_receipt : settle [7, 8] ⟨[7, 8], [7, 8], 4, true, fun id =>
    if id == 7 then some 4 else some 5⟩ = [7, 8] := by decide

end Peri.Harness.Mailbox
