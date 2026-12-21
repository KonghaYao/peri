import AgentKernel.Delivery

/-! Full pending-row accounting on the existing multi-ID store.
The application may select arbitrary keys. No FIFO or progress assumption. -/
namespace H31.Accounting
open AgentKernel AgentKernel.Delivery

/-- Only the receive branch of Conflict consumes a row. Commits are
counted separately by the existing delivery ledger. -/
inductive Change where
  | added | cancelled | suppressed | present | removedConflict | other
  deriving DecidableEq, Repr

def classify : MQ.Op → MQ.Result → Change
  | _, .inserted => .added
  | _, .cancelled => .cancelled
  | _, .suppressed => .suppressed
  | _, .alreadyPresent => .present
  | .receive .., .conflict => .removedConflict
  | _, _ => .other

def bit (c : MQ.Cell) := c.pending.isSome.toNat

def unit (tag actual : Change) : Nat := if tag = actual then 1 else 0

def rowLaw (p p' commit : Nat) (x : Change) : Prop :=
  p + unit .added x = p' + commit + unit .cancelled x + unit .suppressed x +
    unit .present x + unit .removedConflict x

theorem cell (c : MQ.Cell) (op : MQ.Op) :
    let r := MQ.step c op
    rowLaw (bit c) (bit r.1) (fresh r.2) (classify op r.2) := by
  rcases c with ⟨_ | p, _ | ⟨x, y⟩⟩ <;> cases op <;>
    simp only [MQ.step] <;> repeat' first | rfl | split

def change (q : Store) (d : Nat) : Event → Change
  | .tx k op _ => if k = d then classify op (MQ.step (q k) op).2 else .other
  | _ => .other

theorem event (q : Store) (d : Nat) (e : Event) :
    rowLaw (bit (q d)) (bit (next q e d)) (writes q d e) (change q d e) := by
  cases e with
  | tx k op installed =>
    by_cases h : k = d
    · subst k
      simpa [next, writes, change] using cell (q d) op
    · simp [next, writes, change, h, rowLaw, unit]
  | erase k =>
    by_cases h : k = d <;> simp [next, bit, writes, change, h, rowLaw, unit]
  | _ => rfl

def count (x : Change) (q : Store) (d : Nat) : List Event → Nat
  | [] => 0
  | e :: es => unit x (change q d e) + count x (next q e) d es

theorem balance (q : Store) (d : Nat) (es : List Event) :
    bit (q d) + count .added q d es =
    bit (es.foldl next q d) + commits q d es +
      count .cancelled q d es + count .suppressed q d es +
      count .present q d es + count .removedConflict q d es := by
  induction es generalizing q with
  | nil => rfl
  | cons e es ih =>
    have step := event q d e
    unfold rowLaw at step
    have tail := ih (next q e)
    simp only [count, List.foldl_cons, commits]
    omega

/-- A row can be present, or a key without history can still be inserted.
A new commit consumes this possibility until an explicit history erase. -/
def remaining (c : MQ.Cell) := max (bit c) (1 - c.history.isSome.toNat)

theorem consumes (c : MQ.Cell) (op : MQ.Op) :
    fresh (MQ.step c op).2 + remaining (MQ.step c op).1 ≤ remaining c := by
  rcases c with ⟨_ | p, _ | ⟨x, y⟩⟩ <;> cases op <;>
    simp only [MQ.step] <;> repeat' split
  all_goals simp [fresh, remaining, bit]

theorem potential (q : Store) (d : Nat) (es : List Event) :
    commits q d es + remaining (es.foldl next q d) ≤ remaining (q d) + erases d es := by
  induction es generalizing q with
  | nil => simp [commits, erases]
  | cons e es ih =>
    have step : writes q d e + remaining (next q e d) ≤ remaining (q d) + erases d [e] := by
      cases e with
      | tx k op installed =>
        by_cases h : k = d
        · subst k
          simpa [next, writes, erases] using consumes (q d) op
        · simp [next, writes, erases, h]
      | erase k =>
        by_cases h : k = d
        · subst k
          have le : bit (q d) ≤ 1 := by unfold bit; cases (q d).pending.isSome <;> decide
          simp [next, writes, erases, remaining, bit] at *
          omega
        · simp [next, writes, erases, h]
      | _ => simp [next, writes, erases]
    have tail := ih (next q e)
    have splitE : erases d (e :: es) = erases d [e] + erases d es := by
      rw [show e :: es = [e] ++ es from rfl]
      simp only [erases, List.filterMap_append, List.count_append]
    rw [commits, List.foldl_cons, splitE]
    omega

/-- With no alternative removal, each insertion is still pending or
committed. Without history deletion a second insertion cannot occur. -/
theorem ordinary (d : Nat) (es : List Event)
    (noCancel : count .cancelled empty d es = 0)
    (noSuppress : count .suppressed empty d es = 0)
    (noPresent : count .present empty d es = 0)
    (noConflict : count .removedConflict empty d es = 0)
    (noErase : erases d es = 0) :
    count .added empty d es = bit (es.foldl next empty d) + commits empty d es ∧
    count .added empty d es ≤ 1 := by
  have eq := balance empty d es
  have bound := potential empty d es
  have init : remaining (empty d) = 1 := rfl
  have final : bit (es.foldl next empty d) ≤ remaining (es.foldl next empty d) := Nat.le_max_left _ _
  have zero : bit (empty d) = 0 := rfl
  omega

/-- A conflicting enqueue leaves the original row, a conflicting
receive removes it. An independent history writer is sufficient. -/
theorem conflict_paths :
    let a : MQ.Body := ⟨1, 10, 0, .userPrompt⟩
    let b : MQ.Body := ⟨1, 11, 0, .userPrompt⟩
    let c := (MQ.step MQ.empty (.enqueue a 2)).1
    let both := (MQ.step c (.external 1 11)).1
    MQ.step c (.enqueue b 3) = (c, .conflict) ∧
    MQ.step both (.receive 1 2 false) = (⟨none, some (1,11)⟩, .conflict) := by
  decide

end H31.Accounting
