import H32.Tokens

/-! The sum of fields may differ from the length of the complete message.
Only the given error bounds constrain lengths. The two plans may vary independently. -/
namespace H32.Residual

def Fits (s ε actual : Nat) : Prop :=
  actual ≤ s + ε ∧ s ≤ actual + ε

theorem endpoints (s ε : Nat) : Fits s ε (s + ε) ∧ Fits s ε (s - ε) := by
  unfold Fits
  omega

/-- The worst allowed pair is realizable in the interval model, even when
the lower endpoint is clipped at zero. -/
theorem strict_iff (x c ex ec : Nat) :
    (∀ a b, Fits x ex a → Fits c ec b → a < b) ↔ x + ex + ec < c := by
  constructor
  · intro h
    have := h _ _ (endpoints x ex).1 (endpoints c ec).2
    omega
  · intro h a b ha hb
    unfold Fits at *
    omega

theorem weak_iff (x c ex ec : Nat) :
    (∀ a b, Fits x ex a → Fits c ec b → a ≤ b) ↔ x + ex = 0 ∨ x + ex + ec ≤ c := by
  constructor
  · intro h
    have := h _ _ (endpoints x ex).1 (endpoints c ec).2
    omega
  · intro h a b ha hb
    unfold Fits at *
    omega

theorem tie_iff (x c ex ec : Nat) :
    (∃ a, Fits x ex a ∧ Fits c ec a) ↔ x ≤ c + ex + ec ∧ c ≤ x + ex + ec := by
  unfold Fits
  constructor
  · rintro ⟨a, ha, hb⟩
    omega
  · intro h
    exact ⟨min (x + ex) (c + ec), by omega⟩

theorem boundary (x c ex ec : Nat) (eq : x + ex + ec = c) :
    (∀ a b, Fits x ex a → Fits c ec b → a ≤ b) ∧
      Fits x ex (x + ex) ∧ Fits c ec (x + ex) := by
  exact ⟨(weak_iff ..).2 (Or.inr (by omega)), (endpoints x ex).1, by unfold Fits; omega⟩

theorem add {x y ex ey a b : Nat} (h : Fits x ex a) (k : Fits y ey b) :
    Fits (x+y) (ex+ey) (a+b) := by
  unfold Fits at *
  omega

theorem scale {x e a : Nat} (n : Nat) (h : Fits x e a) : Fits (n*x) (n*e) (n*a) := by
  unfold Fits
  simp only [← Nat.mul_add]
  exact ⟨Nat.mul_le_mul_left n h.1, Nat.mul_le_mul_left n h.2⟩

structure Observation where
  fields : Tokens.Turn
  error : Tokens.Turn
  message : Tokens.Turn
  request : Fits fields.1 error.1 message.1
  response : Fits fields.2 error.2 message.2

/-- Apply the same ledger to the two error allowances. Earlier messages
count repeatedly for full-history input and only once for fresh content. -/
theorem totals (xs : List Observation) :
    Fits (Tokens.fresh (xs.map Observation.fields)) (Tokens.fresh (xs.map Observation.error))
      (Tokens.fresh (xs.map Observation.message)) ∧
    Fits (Tokens.input (xs.map Observation.fields)) (Tokens.input (xs.map Observation.error))
      (Tokens.input (xs.map Observation.message)) := by
  induction xs with
  | nil => exact ⟨⟨Nat.le_refl _, Nat.le_refl _⟩, ⟨Nat.le_refl _, Nat.le_refl _⟩⟩
  | cons x xs ih =>
    have h : Fits (Tokens.size x.fields) (Tokens.size x.error) (Tokens.size x.message) :=
      add x.request x.response
    simp only [List.map_cons, Tokens.cons, List.length_map]
    exact ⟨add h ih.1, add (scale (xs.length+1) h) ih.2⟩

end H32.Residual
