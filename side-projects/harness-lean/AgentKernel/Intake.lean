import AgentKernel.Receive
import AgentKernel.Joint

/-! Project a completed, serial MQ handoff onto the joint loop trace.
Intermediate folds describe the inside of a batch, not crash boundaries. -/
namespace AgentKernel.Intake

open Receive Delivery
open scoped List

/-- A wake-only prompt is suppressed by storage even when its policy is active.
The second observation says whether a terminal notification was installed. -/
structure Flags where
  wakeOnly : Mark → Bool := fun _ => false
  installed : Mark → Bool := fun _ => true

def attempt (owner : Nat) (f : Flags) (r : Row) : Event :=
  .tx r.key.id (.receive owner r.key.time (r.suppressed || f.wakeOnly r.key)) (f.installed r.key)

def page (owner : Nat) (f : Flags) (w : Option Mark) (xs : List Row) :=
  (select w xs).consumed.map (attempt owner f)

/-- Decode actual attempt keys, including attempts later rejected by the store. -/
def key : Event → Option Mark
  | .tx id (.receive _ time _) _ => some ⟨time, id⟩
  | _ => none

theorem partition (owner : Nat) (f : Flags) (w : Option Mark) (xs : List Row) :
    (page owner f w xs).filterMap key ++ (select w xs).deferred.map Row.key =
    xs.map Row.key := by
  have keys (ys : List Row) :
      (ys.map (attempt owner f)).filterMap key = ys.map Row.key := by
    induction ys with
    | nil => rfl
    | cons a tail ih =>
      rw [List.map_cons, List.filterMap_cons, ih]
      rfl
  rw [page, keys, ← List.map_append, rejoin]

/-- A unique ID left in the suffix keeps its whole storage cell. -/
theorem deferred_unchanged (owner : Nat) (f : Flags) (w : Option Mark)
    (xs : List Row) (q : Store) (unique : (xs.map fun r => r.key.id).Nodup)
    (r : Row) (later : r ∈ (select w xs).deferred) :
    (page owner f w xs).foldl next q r.key.id = q r.key.id := by
  rw [← rejoin w xs, List.map_append] at unique
  have separate := (List.pairwise_append.mp unique).2.2
  have other : ∀ x ∈ (select w xs).consumed, x.key.id ≠ r.key.id :=
    fun x h => separate _ (List.mem_map_of_mem h) _ (List.mem_map_of_mem later)
  unfold page
  generalize (select w xs).consumed = ys at other ⊢
  induction ys generalizing q with
  | nil => rfl
  | cons x tail ih =>
    rw [List.map_cons, List.foldl_cons, ih _ (fun a ha => other a (by simp [ha]))]
    simp [attempt, next, other x (by simp)]

/-- A page appends legal transactions without changing the control phase. -/
theorem extend {b retire base s ms rows}
    (tr : Joint.Trace b retire base s none ms rows)
    (here : s.pc = .receive ∨ s.pc = .steer) (f : Flags) (w : Option Mark) (xs : List Row) :
    Joint.Trace b retire base s none (ms ++ page base.owner f w xs) rows := by
  unfold page
  generalize (select w xs).consumed = ys
  induction ys generalizing ms with
  | nil => simpa using tr
  | cons r tail ih =>
    rw [List.map_cons, ← List.singleton_append, ← List.append_assoc]
    exact ih (Joint.Trace.transaction tr here _ _ _)

/-- A hot signal requires a fresh durable handoff of the actual terminal row.
The empty prompt and a suppressed row must never produce one. -/
theorem notified_iff (owner : Nat) (f : Flags) (r : Row) (q : Store) :
    observe owner q (attempt owner f r) = [.receive r.key.id] ↔
    (q r.key.id).history = none ∧ r.suppressed = false ∧ f.wakeOnly r.key = false ∧
    f.installed r.key = true ∧ ∃ body, (q r.key.id).pending = some ⟨body, r.key.time⟩ ∧
      body.thread = owner ∧ body.kind = .terminal := by
  simp only [attempt, observe]
  constructor
  · intro h
    unfold signal at h
    split at h <;> try contradiction
    rename_i body commit
    obtain ⟨hist, stamp, pending, op⟩ := MQ.committed_from commit
    split at h <;> try contradiction
    rename_i ok
    simp only [MQ.Op.receive.injEq, Bool.or_eq_false_iff] at op
    exact ⟨hist, op.2.2.1, op.2.2.2, ok.2.2, body, op.2.1.symm ▸ pending, ok.1, ok.2.1⟩
  · rintro ⟨hist, policy, wake, hot, body, pending, thread, terminal⟩
    simp [MQ.step, hist, policy, wake, hot, pending, thread, terminal, signal]

theorem signal_shape (owner : Nat) (f : Flags) (r : Row) (q : Store) :
    observe owner q (attempt owner f r) = [] ∨
    observe owner q (attempt owner f r) = [.receive r.key.id] := by
  simp only [attempt, observe]
  unfold signal
  split
  · split <;> simp
  · simp

/-- Missing, suppressed, conflicting or uninstalled rows can remove a signal,
but no signal can overtake another or originate from the deferred suffix. -/
theorem ordered (owner : Nat) (f : Flags) (w : Option Mark) (xs : List Row) (q : Store) :
    Mailbox.handoffs (log owner q (page owner f w xs)) <+
      (select w xs).consumed.map (fun r => r.key.id) := by
  unfold page
  generalize (select w xs).consumed = ys
  induction ys generalizing q with
  | nil => exact .slnil
  | cons r tail ih =>
    have prev := ih (next q (attempt owner f r))
    rw [List.map_cons, List.map_cons, log]
    rcases signal_shape owner f r q with h | h <;> rw [h]
    · exact prev.cons _
    · exact prev.cons₂ _

/-- No outstanding selection with this thread and watermark matches this cell. -/
def spent (owner : Nat) (r : Row) (q : Store) : Prop :=
  ∀ x, (q r.key.id).pending = some x → x.body.thread ≠ owner ∨ x.stamp ≠ r.key.time

theorem stale {owner : Nat} {r : Row} {q : Store} (old : spent owner r q) (f : Flags) :
    next q (attempt owner f r) = q ∧ observe owner q (attempt owner f r) = [] := by
  have miss : MQ.step (q r.key.id)
      (.receive owner r.key.time (r.suppressed || f.wakeOnly r.key)) =
      (q r.key.id, .missing) := by
    cases h : (q r.key.id).pending with
    | none => simp [MQ.step, h]
    | some x =>
      have mismatch := old x h
      simp [MQ.step, h, mismatch]
  constructor
  · funext d
    by_cases eq : r.key.id = d
    · subst d; simp [attempt, next, miss]
    · simp [attempt, next, eq]
  · simp [attempt, observe, miss, signal]

theorem consumed (owner : Nat) (f : Flags) (q : Store) (r : Row) :
    spent owner r (next q (attempt owner f r)) := by
  intro x hx
  simp only [attempt, next, if_true, MQ.step] at hx
  split at hx <;> repeat' first | split at hx | contradiction
  all_goals simp_all

theorem preserve {owner : Nat} {q : Store} {r : Row} (old : spent owner r q)
    (f : Flags) (xs : List Row) :
    spent owner r ((xs.map (attempt owner f)).foldl next q) := by
  induction xs generalizing q with
  | nil => exact old
  | cons a tail ih =>
    apply ih
    intro x hx
    apply old x
    simp only [attempt, next, MQ.step] at hx
    split at hx
    · rename_i eq
      rw [eq] at hx
      split at hx <;> repeat' first | split at hx | contradiction
      all_goals exact hx
    · exact hx

/-- After one completed batch, immediately retrying the same selected rows
changes neither storage nor the mailbox log, even if installation now succeeds. -/
theorem replay (owner : Nat) (f g : Flags) (w : Option Mark) (xs : List Row) (q : Store) :
    let q' := (page owner f w xs).foldl next q
    (page owner g w xs).foldl next q' = q' ∧ log owner q' (page owner g w xs) = [] := by
  unfold page
  generalize (select w xs).consumed = ys
  have done : ∀ r ∈ ys, spent owner r ((ys.map (attempt owner f)).foldl next q) := by
    induction ys generalizing q with
    | nil => simp
    | cons a tail ih =>
      intro r hr
      rcases List.mem_cons.mp hr with rfl | hr
      · exact preserve (consumed owner f q r) f tail
      · exact ih _ r hr
  generalize (ys.map (attempt owner f)).foldl next q = q' at done ⊢
  induction ys with
  | nil => exact ⟨rfl, rfl⟩
  | cons a tail ih =>
    obtain ⟨same, noSignal⟩ := stale (done a (by simp)) g
    simp only [List.map_cons, List.foldl_cons, log, same, noSignal, List.nil_append]
    exact ih (fun x hx => done x (by simp [hx]))

end AgentKernel.Intake
