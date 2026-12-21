import Init

/-! Common one-row replacement language. Atoms denote equal complete
lines, not stable node IDs. Only the exact tier of a context patch. -/
namespace H32.Locator

abbrev Doc := List Nat

def hit (x ctx : Doc) (start old i : Nat) : Bool :=
  decide (start + ctx.length ≤ i ∧ (x.take i).drop (i - ctx.length) = ctx ∧ x[i]? = some old)

def candidates (x ctx : Doc) (start old : Nat) :=
  (List.range x.length).filter (hit x ctx start old)

def first (x ctx : Doc) (start old : Nat) :=
  (candidates x ctx start old).head?

def unique (x ctx : Doc) (old : Nat) : Option Nat :=
  match candidates x ctx 0 old with
  | [i] => some i
  | _ => none

def position (x : Doc) (i : Nat) := if i < x.length then some i else none

/-- Snapshot compares the resolved base, not just a short tag. -/
def row (tag : Nat → Nat) (x : Doc) (i label : Nat) : Option Nat :=
  if x[i]?.map tag = some label then some i else none

def snapshot (base x : Doc) (i : Nat) :=
  if base = x then position x i else none

def put (x : Doc) (picked : Option Nat) (v : Nat) : Option Doc :=
  picked.map (fun i => x.set i v)

theorem candidate_iff (x ctx : Doc) (start old i : Nat) :
    i ∈ candidates x ctx start old ↔
      start + ctx.length ≤ i ∧ (x.take i).drop (i-ctx.length) = ctx ∧ x[i]? = some old := by
  simp only [candidates, List.mem_filter, List.mem_range, hit, decide_eq_true_eq]
  refine ⟨fun h => h.2, fun h => ⟨?_, h⟩⟩
  exact (List.getElem?_eq_some_iff.mp h.2.2).choose

theorem ordered (x ctx : Doc) (start old : Nat) :
    (candidates x ctx start old).Pairwise (· < ·) :=
  List.pairwise_lt_range.filter _

theorem unique_iff (x ctx : Doc) (old i : Nat) :
    unique x ctx old = some i ↔
      i ∈ candidates x ctx 0 old ∧ ∀ j ∈ candidates x ctx 0 old, j = i := by
  have order := ordered x ctx 0 old
  unfold unique
  generalize candidates x ctx 0 old = xs at *
  rcases xs with _ | ⟨a, _ | ⟨b, bs⟩⟩
  · simp
  · simp [eq_comm]
  · have lt : a < b := (List.pairwise_cons.mp order).1 _ (by simp)
    constructor
    · intro h; contradiction
    · rintro ⟨_, h⟩
      have ha := h a (by simp)
      have hb := h b (by simp)
      omega

theorem first_iff (x ctx : Doc) (start old i : Nat) :
    first x ctx start old = some i ↔
      i ∈ candidates x ctx start old ∧ ∀ j ∈ candidates x ctx start old, i ≤ j := by
  have order := ordered x ctx start old
  unfold first
  generalize candidates x ctx start old = xs at *
  cases xs with
  | nil => simp
  | cons a xs =>
    have ha := (List.pairwise_cons.mp order).1
    simp only [List.head?_cons, Option.some.injEq]
    constructor
    · rintro rfl
      refine ⟨by simp, fun j hj => ?_⟩
      rcases List.mem_cons.mp hj with rfl | h
      · exact Nat.le_refl _
      · exact Nat.le_of_lt (ha j h)
    · rintro ⟨mem, h⟩
      have le := h a (by simp)
      rcases List.mem_cons.mp mem with eq | h'
      · exact eq.symm
      · have := ha i h'
        omega

/-- Success at a different position cannot count as efficiency. -/
theorem correct_iff {x : Doc} {old i v : Nat} (existsAt : x[i]? = some old)
    (changed : old ≠ v) (p : Option Nat) :
    put x p v = some (x.set i v) ↔ p = some i := by
  have lt := (List.getElem?_eq_some_iff.mp existsAt).choose
  cases p with
  | none => simp [put]
  | some j =>
    by_cases eq : j = i
    · simp [put, eq]
    · have diff : x.set j v ≠ x.set i v := by
        intro same
        have h := congrArg (fun d => d[i]?) same
        simp only [List.getElem?_set, if_neg eq, if_pos lt, if_pos rfl, existsAt, Option.some.injEq] at h
        exact changed (by simpa using h)
      simp [put, diff, eq]

theorem unique_implies_first {x ctx : Doc} {old i : Nat}
    (h : unique x ctx old = some i) : first x ctx 0 old = some i := by
  obtain ⟨mem, alone⟩ := (unique_iff ..).mp h
  exact (first_iff ..).mpr ⟨mem, fun j hj => Nat.le_of_eq (alone j hj).symm⟩

theorem fresh_agreement {x ctx : Doc} {old i v : Nat}
    (h : unique x ctx old = some i) (tag : Nat → Nat) :
    let expected := some (x.set i v)
    put x (unique x ctx old) v = expected ∧
    put x (first x ctx 0 old) v = expected ∧
    put x (row tag x i (tag old)) v = expected ∧
    put x (snapshot x x i) v = expected := by
  have actual := ((candidate_iff ..).mp ((unique_iff ..).mp h).1).2.2
  have lt := (List.getElem?_eq_some_iff.mp actual).choose
  simp [put, h, unique_implies_first h, row, actual, snapshot, position, lt]

theorem resolved_snapshot (base x : Doc) (i : Nat) :
    snapshot base x i = some i ↔ base = x ∧ i < x.length := by
  by_cases h : base = x <;> simp [snapshot, position, h]

theorem row_valid (tag : Nat → Nat) (x : Doc) (i label : Nat) :
    row tag x i label = some i ↔ ∃ a, x[i]? = some a ∧ tag a = label := by
  cases eq : x[i]? <;> simp [row, eq]

theorem duplicate_created :
    let x : Doc := [1, 2]
    let y := x.set 0 2
    unique x [] 2 = some 1 ∧ unique y [] 2 = none ∧
    put y (first y [] 0 2) 9 = some [9, 2] ∧
    put y (first y [2] 0 2) 9 = some [2, 9] ∧
    put y (row id y 1 2) 9 = some [2, 9] ∧ snapshot x y 1 = none := by decide

/-- Reading again cannot make an insufficient selector unique. -/
theorem reread_duplicate (x : Doc) (a b old : Nat) (ne : a ≠ b)
    (ha : x[a]? = some old) (hb : x[b]? = some old) : unique x [] old = none := by
  cases eq : unique x [] old with
  | none => rfl
  | some i =>
    have all := ((unique_iff ..).mp eq).2
    have ai := all a ((candidate_iff ..).mpr (by simp [ha]))
    have bi := all b ((candidate_iff ..).mpr (by simp [hb]))
    omega

theorem shifted :
    let x : Doc := [1, 2]
    let y := 3 :: x
    position y 1 = some 1 ∧ row id y 1 2 = none ∧ snapshot x y 1 = none ∧
    unique y [] 2 = some 2 ∧ first y [1] 0 2 = some 2 := by decide

/-- A duplicate before the target fools even a perfect row equality check. -/
theorem twin :
    let x : Doc := [1, 2, 3]
    let y : Doc := [1, 2, 2, 3]
    put y (row id y 1 2) 9 = some [1, 9, 2, 3] ∧
    put y (row id y 1 2) 9 ≠ some (y.set 2 9) ∧
    snapshot x y 1 = none ∧ unique y [] 2 = none := by decide

theorem context_invalidated :
    let x : Doc := [1, 2, 3]
    let y := x.set 0 7
    first x [1] 0 2 = some 1 ∧ first y [1] 0 2 = none ∧
    first y [7] 0 2 = some 1 ∧ unique y [] 2 = some 1 ∧ row id y 1 2 = some 1 := by decide

theorem unique_drift :
    let x : Doc := [1, 2]
    let y := (x.set 1 3).set 0 2
    unique x [] 2 = some 1 ∧ unique y [] 2 = some 0 ∧ first y [] 0 2 = some 0 ∧
    row id y 1 2 = none ∧ snapshot x y 1 = none := by decide

end H32.Locator
