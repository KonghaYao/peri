import H32.Tokens

/-! The price of each complete block is fixed independently of its neighbours.
Quantification is over all such meters, without fitting a tokenizer. -/
namespace H32.Meter

variable {α : Type} [DecidableEq α]

def total (meter : α → Nat) (xs : List α) := (xs.map meter).sum

omit [DecidableEq α] in
private theorem extract (meter : α → Nat) (a : α) (s t : List α) :
    total meter (s ++ a :: t) = meter a + total meter (s ++ t) := by
  induction s with
  | nil => simp [total]
  | cons x s ih =>
    simp only [total, List.cons_append, List.map_cons, List.sum_cons] at *
    omega

/-- Pair each occurrence on the left with a distinct occurrence on the right. -/
theorem monotone (xs ys : List α) (h : ∀ a, xs.count a ≤ ys.count a)
    (meter : α → Nat) : total meter xs ≤ total meter ys := by
  induction xs generalizing ys with
  | nil => simp [total]
  | cons x xs ih =>
    have present : x ∈ ys := by
      apply List.count_pos_iff.mp
      have hx := h x
      rw [List.count_cons_self] at hx
      omega
    obtain ⟨s,t,rfl⟩ := List.mem_iff_append.mp present
    rw [extract]
    apply Nat.add_le_add_left (ih (s ++ t) ?_) (meter x)
    intro a
    specialize h a
    simp only [List.count_append, List.count_cons] at *
    omega

/-- A strictly positive price with a premium for one distinguished block. -/
def tilt (a : α) (k : Nat) (x : α) := 1 + if x = a then k else 0

theorem tilt_total (a : α) (k : Nat) (xs : List α) :
    total (tilt a k) xs = xs.length + xs.count a * k := by
  induction xs with
  | nil => simp [total]
  | cons x xs ih =>
    by_cases h : x = a
    · subst x
      simp only [total, List.map_cons, List.sum_cons, List.length_cons,
        List.count_cons_self, Nat.succ_mul, tilt, ↓reduceIte] at *
      omega
    · simp only [total, List.map_cons, List.sum_cons, List.length_cons,
        List.count_cons_of_ne h, tilt, if_neg h] at *
      omega

/-- A single excess occurrence suffices, irrespective of the total lengths. -/
theorem witness (xs ys : List α) (a : α) (extra : xs.count a < ys.count a) :
    ∃ meter : α → Nat, (∀ b, 0 < meter b) ∧ total meter xs < total meter ys := by
  refine ⟨tilt a (xs.length + 1), fun b => by unfold tilt; omega, ?_⟩
  rw [tilt_total, tilt_total]
  have bound := Nat.mul_le_mul_right (xs.length + 1) (Nat.succ_le_of_lt extra)
  rw [Nat.succ_mul] at bound
  omega

theorem positive_iff (xs ys : List α) :
    (∀ meter : α → Nat, (∀ b, 0 < meter b) → total meter xs ≤ total meter ys) ↔
      ∀ a, xs.count a ≤ ys.count a := by
  constructor
  · intro h a
    apply Nat.not_lt.mp
    intro more
    obtain ⟨meter, pos, lt⟩ := witness ys xs a more
    exact Nat.not_lt.mpr (h meter pos) lt
  · exact fun h meter _ => monotone xs ys h meter

theorem universal_iff (xs ys : List α) :
    (∀ meter : α → Nat, (xs.map meter).sum ≤ (ys.map meter).sum) ↔
      ∀ a, xs.count a ≤ ys.count a := by
  constructor
  · exact fun h => (positive_iff xs ys).mp (fun meter _ => h meter)
  · exact fun h => monotone xs ys h

theorem reversal (xs ys : List α) (a b : α)
    (extraX : ys.count a < xs.count a) (extraY : xs.count b < ys.count b) :
    ∃ m n : α → Nat, (∀ c, 0 < m c) ∧ (∀ c, 0 < n c) ∧
      total m xs < total m ys ∧ total n ys < total n xs := by
  obtain ⟨m, pm, hm⟩ := witness xs ys b extraY
  obtain ⟨n, pn, hn⟩ := witness ys xs a extraX
  exact ⟨m,n,pm,pn,hm,hn⟩

def blocks (xs : List (α × α)) := xs.flatMap fun x => [x.1, x.2]

def turns (meter : α → Nat) (xs : List (α × α)) : List Tokens.Turn :=
  xs.map fun x => (meter x.1, meter x.2)

omit [DecidableEq α] in
theorem fresh_blocks (meter : α → Nat) (xs : List (α × α)) :
    Tokens.fresh (turns meter xs) = total meter (blocks xs) := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    simp only [turns, Tokens.fresh, Tokens.size, List.map_cons, List.sum_cons,
      blocks, total, List.flatMap_cons, List.cons_append, List.nil_append] at *
    omega

theorem fresh_iff (xs ys : List (α × α)) :
    (∀ meter : α → Nat, Tokens.fresh (turns meter xs) ≤ Tokens.fresh (turns meter ys)) ↔
      ∀ a, (blocks xs).count a ≤ (blocks ys).count a := by
  simp only [fresh_blocks, total]
  exact universal_iff _ _

/-- Multiplicities in full history, grouped by turn of origin. The actual
arrival order is irrelevant only after fixing an additive block meter. -/
def exposures : List (α × α) → List (α × α)
  | [] => []
  | x :: xs => List.replicate (xs.length + 1) x ++ exposures xs

omit [DecidableEq α] in
theorem history (meter : α → Nat) (xs : List (α × α)) :
    Tokens.input (turns meter xs) = Tokens.fresh (turns meter (exposures xs)) := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    simp only [turns, exposures, List.map_cons, Tokens.cons, List.length_map,
      List.map_append, List.map_replicate, Tokens.fresh_append] at *
    rw [ih]
    simp only [Tokens.fresh, List.map_replicate, List.sum_replicate_nat]

theorem input_iff (xs ys : List (α × α)) :
    (∀ meter : α → Nat, Tokens.input (turns meter xs) ≤ Tokens.input (turns meter ys)) ↔
      ∀ a, (blocks (exposures xs)).count a ≤ (blocks (exposures ys)).count a := by
  simp only [history]
  exact fresh_iff _ _

omit [DecidableEq α] in
/-- The first write is identical. Reading changes the second request but
both successful writes still receive the same acknowledgement. -/
theorem read_changes_write (meter : α → Nat) (w w' ok query reply : α) :
    let x := turns meter [(w,ok), (w,ok)]
    let y := turns meter [(w,ok), (query,reply), (w',ok)]
    (Tokens.fresh y < Tokens.fresh x ↔ meter query + meter reply + meter w' < meter w) ∧
    Tokens.input y = Tokens.input x + 2 * (meter query + meter reply) +
      meter w' + meter ok := by
  simp only [turns, List.map_cons, List.map_nil, Tokens.cons, List.length_cons,
    List.length_nil, Tokens.fresh, List.sum_cons, List.sum_nil, Tokens.size]
  omega

end H32.Meter
