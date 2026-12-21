import AgentKernel.Queue

/-! A proposed serial byte budget across host-owned resources. The key is
an allocation generation, not a reusable task ID. The final-release witness
is trusted; neither allocator behavior nor external servers are modeled. -/
namespace H30.WorkingSet
open AgentKernel

structure State where
  queued : List Nat := []
  active : List Nat := []
  retiring : List Nat := []
  fresh : Nat := 0

inductive Op where
  | offer (key : Nat)
  | activate (n : Nat)
  | detach (n : Nat)
  | release (key : Nat) (lastRefGone : Bool)

def held (s : State) := s.retiring ++ (s.active ++ s.queued)

def weight (bytes : Nat → Nat) (ids : List Nat) := (ids.map bytes).sum

def charge (bytes : Nat → Nat) (s : State) := weight bytes (held s)

def step (bytes : Nat → Nat) (cap : Nat) (s : State) : Op → State
  | .offer k =>
      if s.fresh ≤ k ∧ charge bytes s + bytes k ≤ cap then
        { s with queued := s.queued ++ [k], fresh := k+1 }
      else s
  | .activate n =>
      { s with active := s.active ++ Queue.serve s.queued [] n,
               queued := Queue.wait s.queued [] n }
  | .detach n =>
      { s with retiring := s.retiring ++ Queue.serve s.active [] n,
               active := Queue.wait s.active [] n }
  | .release k gone =>
      if gone then { s with retiring := s.retiring.erase k } else s

theorem transfer (bytes cap s n) :
    held (step bytes cap s (.activate n)) = held s ∧
    held (step bytes cap s (.detach n)) = held s := by
  constructor
  · simp only [step, held, List.append_assoc, Queue.rejoin, List.append_nil]
  · simp only [step, held, List.append_assoc]
    rw [← List.append_assoc (Queue.serve _ _ _), Queue.rejoin, List.append_nil]

theorem refused (bytes cap s k) (full : cap < charge bytes s + bytes k) :
    step bytes cap s (.offer k) = s := by simp [step, Nat.not_le.mpr full]

theorem no_refund (bytes cap s k gone)
    (no : gone = false ∨ k ∉ s.retiring) :
    step bytes cap s (.release k gone) = s := by
  rcases no with rfl | h
  · rfl
  · cases gone <;> simp [step, List.erase_of_not_mem h]

private theorem snoc (bytes : Nat → Nat) (xs : List Nat) (k : Nat) :
    weight bytes (xs ++ [k]) = weight bytes xs + bytes k := by
  unfold weight
  induction xs with
  | nil => simp
  | cons _ _ ih => simp only [List.cons_append, List.map_cons, List.sum_cons, ih, Nat.add_assoc]

private theorem refund (bytes : Nat → Nat) (xs : List Nat) (k : Nat) (mem : k ∈ xs) :
    weight bytes (xs.erase k) + bytes k = weight bytes xs := by
  induction xs with
  | nil => simp at mem
  | cons x xs ih =>
    by_cases same : x = k
    · subst x; simp [weight, Nat.add_comm]
    · have old := ih ((List.mem_cons.mp mem).resolve_left (Ne.symm same))
      simp only [weight, List.erase_cons_tail (by simpa using same : ¬(x == k) = true),
        List.map_cons, List.sum_cons, Nat.add_assoc] at *
      rw [old]

private theorem nodup_snoc (xs : List Nat) (k : Nat) (uniq : xs.Nodup) (new : k ∉ xs) :
    (xs ++ [k]).Nodup := by
  induction xs with
  | nil => simp
  | cons x xs ih =>
    simp only [List.nodup_cons, List.mem_cons, not_or] at uniq new
    simp [uniq.1, Ne.symm new.1, ih uniq.2 new.2]

/-- Every transition preserves the exact inventory, appends one freshly
budgeted key, or removes one retiring key. -/
theorem changes (bytes cap s op) :
    let t := step bytes cap s op
    (held t = held s ∧ t.fresh = s.fresh) ∨
    (∃ k, op = .offer k ∧ s.fresh ≤ k ∧ charge bytes s + bytes k ≤ cap ∧
      held t = held s ++ [k] ∧ t.fresh = k+1) ∨
    (∃ k, op = .release k true ∧ k ∈ s.retiring ∧
      held t = (held s).erase k ∧ t.fresh = s.fresh) := by
  cases op with
  | activate n => exact .inl ⟨(transfer bytes cap s n).1, rfl⟩
  | detach n => exact .inl ⟨(transfer bytes cap s n).2, rfl⟩
  | offer k =>
    by_cases h : s.fresh ≤ k ∧ charge bytes s + bytes k ≤ cap
    · exact .inr (.inl ⟨k, rfl, h.1, h.2, by simp [step, h, held, List.append_assoc],
        by simp [step, h]⟩)
    · exact .inl (by simp [step, h])
  | release k gone =>
    by_cases h : gone = false ∨ k ∉ s.retiring
    · exact .inl (by simp [no_refund bytes cap s k gone h])
    · simp only [not_or, Bool.not_eq_false, Classical.not_not] at h
      exact .inr (.inr ⟨k, by rw [h.1], h.2,
        by simp [step, h.1, held, List.erase_append_left _ h.2], by simp [step, h.1]⟩)

def Safe (bytes : Nat → Nat) (cap : Nat) (s : State) : Prop :=
  charge bytes s ≤ cap ∧ (held s).Nodup ∧ ∀ k ∈ held s, k < s.fresh

theorem preserve (bytes cap s op) (ok : Safe bytes cap s) :
    Safe bytes cap (step bytes cap s op) := by
  obtain ⟨bound, uniq, old⟩ := ok
  unfold Safe charge
  rcases changes bytes cap s op with ⟨same, eq⟩ |
      ⟨k, _, fresh, fits, add, eq⟩ | ⟨k, _, mem, del, eq⟩
  · rw [same, eq]
    exact ⟨bound, uniq, old⟩
  · rw [add, eq, snoc]
    have new : k ∉ held s := fun h => Nat.not_lt.mpr fresh (old k h)
    refine ⟨fits, nodup_snoc _ _ uniq new, ?_⟩
    intro j hj
    rcases List.mem_append.mp hj with prev | last
    · exact Nat.lt_succ_of_le (Nat.le_trans (Nat.le_of_lt (old j prev)) fresh)
    · simp at last; omega
  · rw [del, eq]
    have ret := refund bytes (held s) k (List.mem_append.mpr (.inl mem))
    unfold charge at bound
    exact ⟨by omega, uniq.erase k, fun j hj => old j (List.erase_subset hj)⟩

theorem bounded (bytes cap) (ops : List Op) :
    Safe bytes cap (ops.foldl (step bytes cap) {}) := by
  suffices ∀ s, Safe bytes cap s → Safe bytes cap (ops.foldl (step bytes cap) s) from
    this {} (by simp [Safe, charge, weight, held])
  induction ops with
  | nil => exact fun _ h => h
  | cons op _ ih => exact fun s h => ih _ (preserve bytes cap s op h)

/-- Completeness of the inventory and per-allocation upper bounds are
external obligations. Sizes may change at every observation. -/
theorem actual_bound (bytes cap) (ops : List Op) (actual : Nat → Nat)
    (cover : ∀ k ∈ held (ops.foldl (step bytes cap) {}), actual k ≤ bytes k) :
    charge actual (ops.foldl (step bytes cap) {}) ≤ cap := by
  apply Nat.le_trans _ (bounded bytes cap ops).1
  unfold charge weight
  generalize held _ = xs at *
  induction xs with
  | nil => exact Nat.le_refl _
  | cons k xs ih =>
    simp only [List.map_cons, List.sum_cons]
    exact Nat.add_le_add (cover k (by simp)) (ih fun j h => cover j (List.mem_cons_of_mem _ h))

def reserve (bytes : Nat → Nat) (cap : Nat) (s : State) : Op → Nat
  | .offer k => if s.fresh ≤ k ∧ charge bytes s + bytes k ≤ cap then bytes k else 0
  | _ => 0

def returned (bytes : Nat → Nat) (s : State) : Op → Nat
  | .release k true => if k ∈ s.retiring then bytes k else 0
  | _ => 0

theorem balance (bytes cap s op) :
    charge bytes (step bytes cap s op) + returned bytes s op =
      charge bytes s + reserve bytes cap s op := by
  cases op with
  | activate n => simp [charge, (transfer bytes cap s n).1, returned, reserve]
  | detach n => simp [charge, (transfer bytes cap s n).2, returned, reserve]
  | offer k =>
    by_cases h : s.fresh ≤ k ∧ charge bytes s + bytes k ≤ cap
    · have eq : held (step bytes cap s (.offer k)) = held s ++ [k] := by
        simp [step, h, held, List.append_assoc]
      simp only [returned, reserve, if_pos h, Nat.add_zero]
      exact (congrArg (weight bytes) eq).trans (snoc _ _ _)
    · simp [step, reserve, returned, h]
  | release k gone =>
    cases gone with
    | false => rfl
    | true =>
      by_cases mem : k ∈ s.retiring
      · have ret := refund bytes (held s) k (List.mem_append.mpr (.inl mem))
        simpa [charge, held, returned, reserve, step, mem, List.erase_append_left _ mem] using ret
      · simp [step, reserve, returned, mem, List.erase_of_not_mem mem]

def total (f : State → Op → Nat) (bytes : Nat → Nat) (cap : Nat) : State → List Op → Nat
  | _, [] => 0
  | s, op :: ops => f s op + total f bytes cap (step bytes cap s op) ops

theorem ledger (bytes cap s) (ops : List Op) :
    charge bytes (ops.foldl (step bytes cap) s) + total (returned bytes) bytes cap s ops =
      charge bytes s + total (reserve bytes cap) bytes cap s ops := by
  induction ops generalizing s with
  | nil => rfl
  | cons op ops ih =>
    simp only [List.foldl_cons, total]
    have first := balance bytes cap s op
    have rest := ih (step bytes cap s op)
    omega

private theorem never_again (bytes cap k) (ops : List Op) (s : State)
    (old : k < s.fresh) (gone : k ∉ held s) :
    k ∉ held (ops.foldl (step bytes cap) s) := by
  induction ops generalizing s with
  | nil => exact gone
  | cons op _ ih =>
    rcases changes bytes cap s op with ⟨same, eq⟩ |
        ⟨j, _, fresh, _, add, eq⟩ | ⟨j, _, _, del, eq⟩
    · exact ih _ (eq.symm ▸ old : k < (step bytes cap s op).fresh) (by rw [same]; exact gone)
    · apply ih
      · rw [eq]; omega
      · rw [add]; simp [gone, Nat.ne_of_lt (Nat.lt_of_lt_of_le old fresh)]
    · apply ih
      · rw [eq]; exact old
      · rw [del]; exact fun h => gone (List.erase_subset h)

/-- A delayed release can never debit a subsequently admitted allocation. -/
theorem delayed (bytes cap s k) (ok : Safe bytes cap s) (mem : k ∈ s.retiring)
    (ops : List Op) :
    let t := ops.foldl (step bytes cap) (step bytes cap s (.release k true))
    step bytes cap t (.release k true) = t ∧ returned bytes t (.release k true) = 0 := by
  intro t
  have old := ok.2.2 k (List.mem_append.mpr (.inl mem))
  have gone : k ∉ held (step bytes cap s (.release k true)) := by
    simpa [step, held, List.erase_append_left _ mem] using
      (ok.2.1.not_mem_erase (a := k))
  have absent : k ∉ held t := never_again bytes cap k ops _ old gone
  have missing : k ∉ t.retiring := fun h => absent (List.mem_append.mpr (.inl h))
  exact ⟨no_refund _ _ _ _ _ (.inr missing), by simp [returned, missing]⟩

/-- Even a one-slot FIFO and a per-object cap are insufficient. The first
object fills the budget while retiring. A new generation needs more credit. -/
theorem slots_fail (b : Nat) (pos : 0 < b) :
    let bytes := fun _ : Nat => b
    let s := [Op.offer 0, .activate 1, .detach 1, .release 0 false].foldl (step bytes b) {}
    Queue.offer 1 s.queued [] 1 = .accept ∧ charge bytes s + bytes 1 > b ∧
    step bytes b s (.offer 1) = s ∧
    (step bytes b (step bytes b s (.release 0 true)) (.offer 1)).queued = [1] := by
  simp [step, held, charge, weight, Queue.offer, Queue.serve, Queue.wait, pos]

end H30.WorkingSet
