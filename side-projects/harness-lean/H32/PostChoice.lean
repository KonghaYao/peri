import H32.Reprice

/-! Five concrete continuations of the same first write. The objective is
fresh tokens from now until the target file is reached. These paths need
not leave identical evidence for a further edit. -/
namespace H32.PostChoice

open Reprice Tokens

inductive Path where
  | literal | patch | refresh | retryLiteral | retrySnapshot

def calls : Path → List Call
  | .literal => [.exact]
  | .patch => [.patch]
  | .refresh => [.read, .tagged]
  | .retryLiteral => [.bare, .exact]
  | .retrySnapshot => [.tagged, .read, .tagged]

def accepted (p : Fields) (x : Path) :=
  (replay p post (calls x)).1.file = Impact.goal

def cost (p : Fields) (x : Path) := fresh (trace p (calls x))

def Optimal (p : Fields) (x : Path) :=
  accepted p x ∧ ∀ y, accepted p y → cost p x ≤ cost p y

theorem valid (p : Fields) (x : Path) : accepted p x := by
  obtain ⟨_,_,_,c,b,h,rc,rh⟩ := reached p
  cases x
  · exact c
  · exact b
  · exact h
  · exact rc
  · exact rh

def least (p : Fields) :=
  min (cost p .literal) (min (cost p .patch) (cost p .refresh))

/-- Rejections never reduce fresh cost. Their prices include the failed
request and diagnostic, with no success receipt for the failed call. -/
theorem retries (p : Fields) :
    cost p .retryLiteral = cost p .literal + (p.literal.1 + p.old + p.new + p.ambiguous) ∧
    cost p .retrySnapshot =
      cost p .refresh + (p.snapshot.1 + p.anchor + p.new + p.edges + p.stale) :=
  ⟨(rejection p []).1, (rejection p []).2.2.1⟩

theorem lower (p : Fields) (x : Path) : least p ≤ cost p x := by
  obtain ⟨rc,rh⟩ := retries p
  unfold least
  cases x <;> omega

theorem attained (p : Fields) : ∃ x, accepted p x ∧ cost p x = least p := by
  by_cases c : cost p .literal ≤ min (cost p .patch) (cost p .refresh)
  · exact ⟨.literal, valid p _, by unfold least; omega⟩
  · by_cases b : cost p .patch ≤ cost p .refresh
    · exact ⟨.patch, valid p _, by unfold least; omega⟩
    · exact ⟨.refresh, valid p _, by unfold least; omega⟩

theorem optimal_iff (p : Fields) (x : Path) : Optimal p x ↔ cost p x = least p := by
  obtain ⟨y, ok, eq⟩ := attained p
  constructor
  · intro h
    exact Nat.le_antisymm (eq ▸ h.2 y ok) (lower p x)
  · intro h
    exact ⟨valid p x, fun z _ => h.symm ▸ lower p z⟩

/-- Every direct route sends the new text once. -/
theorem minimum (p : Fields) :
    least p = p.new + min (size p.literal + p.old + 2*p.context)
      (min (size p.patch + p.marks + p.context + p.old + 2*p.edges)
        (size p.read + p.labels + size p.snapshot + p.anchor + p.edges)) := by
  obtain ⟨c,b,h,_⟩ := paths p
  simp only [least, cost, calls, c, b, h]
  simp [fresh, size, Reprice.measure, payload, frame]
  omega

/-- Weak inequalities are deliberate. All cheapest routes are retained. -/
theorem direct_iff (p : Fields) :
    (Optimal p .literal ↔
      size p.literal + p.context ≤ size p.patch + p.marks + 2*p.edges ∧
      size p.literal + p.old + 2*p.context ≤
        size p.read + p.labels + size p.snapshot + p.anchor + p.edges) ∧
    (Optimal p .patch ↔
      size p.patch + p.marks + 2*p.edges ≤ size p.literal + p.context ∧
      size p.patch + p.marks + p.context + p.old + p.edges ≤
        size p.read + p.labels + size p.snapshot + p.anchor) ∧
    (Optimal p .refresh ↔
      size p.read + p.labels + size p.snapshot + p.anchor + p.edges ≤
        size p.literal + p.old + 2*p.context ∧
      size p.read + p.labels + size p.snapshot + p.anchor ≤
        size p.patch + p.marks + p.context + p.old + p.edges) := by
  obtain ⟨c,b,h,_⟩ := paths p
  simp only [optimal_iff, minimum, cost, calls, c, b, h]
  simp [fresh, size, Reprice.measure, payload, frame]
  omega

theorem retry_iff (p : Fields) :
    (Optimal p .retryLiteral ↔ Optimal p .literal ∧
      p.literal.1 + p.old + p.new + p.ambiguous = 0) ∧
    (Optimal p .retrySnapshot ↔ Optimal p .refresh ∧
      p.snapshot.1 + p.anchor + p.new + p.edges + p.stale = 0) := by
  obtain ⟨rc,rh⟩ := retries p
  have c := lower p .literal
  have h := lower p .refresh
  simp only [optimal_iff, rc, rh]
  omega

end H32.PostChoice
