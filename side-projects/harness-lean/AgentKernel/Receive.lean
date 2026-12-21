import Init

/-! The selected FIFO page before storage handoff. We model the observable
policy decisions and the ranks of the two components of each watermark. -/
namespace AgentKernel.Receive

structure Mark where
  time : Nat
  id : Nat
  deriving DecidableEq, Repr

structure Row where
  key : Mark
  hookStop : Bool
  suppressed : Bool
  ensures : Bool
  deriving DecidableEq, Repr

def active (x : Row) : Bool := x.hookStop && !x.suppressed

def later (x w : Mark) : Bool :=
  x.time > w.time || (x.time == w.time && x.id > w.id)

/-- No budget cut without a usable watermark, or with a live stop anywhere
in this page. Evaluate this once on the original page, never on a suffix. -/
def bound (w : Option Mark) (xs : List Row) : Option Mark :=
  if xs.any active then none else w

def hold (b : Option Mark) (x : Row) : Bool :=
  match b with
  | none => false
  | some w => x.ensures && later x.key w

structure Choice where
  stop : Bool
  consumed : List Row
  deferred : List Row
  deriving DecidableEq, Repr

def Choice.count (r : Choice) : Nat := (r.deferred.filter Row.ensures).length

def select (w : Option Mark) (xs : List Row) : Choice :=
  let eligible := fun x => !hold (bound w xs) x
  ⟨xs.any active, xs.takeWhile eligible, xs.dropWhile eligible⟩

theorem stop_iff (w : Option Mark) (xs : List Row) :
    (select w xs).stop = true ↔ ∃ x ∈ xs, x.hookStop = true ∧ x.suppressed = false := by
  simp [select, List.any_eq_true, active]

theorem no_cut (w : Option Mark) (xs : List Row) (h : xs.any active = true ∨ w = none) :
    select w xs = ⟨xs.any active, xs, []⟩ := by
  have clear : bound w xs = none := by
    rcases h with h | h <;> simp [bound, h]
  have all' (ys : List Row) :
      ys.takeWhile (fun _ => true) = ys ∧ ys.dropWhile (fun _ => true) = [] := by
    induction ys with
    | nil => simp
    | cons a tail ih => simp [List.takeWhile_cons, List.dropWhile_cons, ih]
  simpa [select, clear, hold] using all' xs

theorem rejoin (w : Option Mark) (xs : List Row) :
    (select w xs).consumed ++ (select w xs).deferred = xs :=
  List.takeWhile_append_dropWhile

private theorem before (p : Row → Bool) (xs : List Row) (x : Row)
    (h : x ∈ xs.takeWhile (fun r => !p r)) : p x = false := by
  induction xs with
  | nil => simp at h
  | cons a tail ih =>
    cases ha : p a <;> simp [List.takeWhile_cons, ha] at h
    rcases h with rfl | h
    · exact ha
    · exact ih h

theorem consumed_clear (w : Option Mark) (xs : List Row) (x : Row)
    (h : x ∈ (select w xs).consumed) : hold (bound w xs) x = false :=
  before (hold (bound w xs)) xs x h

/-- Any other FIFO prefix obeying this page's cut rule is included in ours. -/
theorem maximal (w : Option Mark) (xs ys : List Row)
    (sub : ys <+: xs) (ok : ∀ x ∈ ys, hold (bound w xs) x = false) :
    ys <+: (select w xs).consumed := by
  let p := hold (bound w xs)
  change ∀ x ∈ ys, p x = false at ok
  change ys <+: xs.takeWhile (fun x => !p x)
  have aux (zs : List Row) (h : ∀ x ∈ zs, p x = false) (tail : List Row) :
      (zs ++ tail).takeWhile (fun x => !p x) =
      zs ++ tail.takeWhile (fun x => !p x) := by
    induction zs with
    | nil => rfl
    | cons a rest ih =>
      have ha := h a (by simp)
      have hr := ih (fun x hx => h x (by simp [hx]))
      simp [List.takeWhile_cons, ha, hr]
  obtain ⟨tail, e⟩ := sub
  -- Rewrite only the input of takeWhile, keeping the original bound fixed.
  rw [← e, aux ys ok]
  exact List.prefix_append _ _

private theorem first (p : Row → Bool) (xs : List Row) (x : Row) (rest : List Row)
    (h : xs.dropWhile (fun r => !p r) = x :: rest) : p x = true := by
  induction xs with
  | nil => simp at h
  | cons a tail ih =>
    cases ha : p a <;> simp [List.dropWhile_cons, ha] at h
    · exact ih h
    · rw [← h.1]; exact ha

theorem deferred_head (w : Option Mark) (xs : List Row) (x : Row) (rest : List Row)
    (h : (select w xs).deferred = x :: rest) :
    xs.any active = false ∧ x.ensures = true ∧ ∃ m, w = some m ∧ later x.key m = true := by
  have ok := first (hold (bound w xs)) xs x rest h
  unfold bound at ok
  cases hs : xs.any active <;> rw [hs] at ok <;> cases w <;>
    simp [hold] at ok ⊢
  exact ok

/-- Exact trigger, including the reverse implication for every input page. -/
theorem cut_iff (w : Option Mark) (xs : List Row) :
    (select w xs).deferred ≠ [] ↔
    xs.any active = false ∧ ∃ m, w = some m ∧
      ∃ x ∈ xs, x.ensures = true ∧ later x.key m = true := by
  constructor
  · intro h
    cases hd : (select w xs).deferred with
    | nil => exact False.elim (h hd)
    | cons x rest =>
      obtain ⟨hs, he, m, hw, hl⟩ := deferred_head w xs x rest hd
      have mem : x ∈ xs := by rw [← rejoin w xs, hd]; simp
      exact ⟨hs, m, hw, x, mem, he, hl⟩
  · rintro ⟨hs, m, hw, x, hx, he, hl⟩ hd
    have eq : (select w xs).consumed = xs := by simpa [hd] using rejoin w xs
    have clear := consumed_clear w xs x (by rw [eq]; exact hx)
    simp [bound, hold, hs, hw, he, hl] at clear

theorem count_positive (w : Option Mark) (xs : List Row) :
    0 < (select w xs).count ↔ (select w xs).deferred ≠ [] := by
  unfold Choice.count
  cases h : (select w xs).deferred with
  | nil => simp
  | cons x rest =>
    have hx := (deferred_head w xs x rest h).2.1
    simp [List.filter_cons_of_pos hx]

theorem count_partition (w : Option Mark) (xs : List Row) :
    ((select w xs).consumed.filter Row.ensures).length + (select w xs).count =
      (xs.filter Row.ensures).length := by
  have h := congrArg (fun ys => (ys.filter Row.ensures).length) (rejoin w xs)
  simpa [Choice.count] using h

/-- A late active stop overrides a cut even before the stop row itself. -/
theorem late_stop :
    let x : Row := ⟨⟨0, 1⟩, false, false, true⟩
    let s : Row := ⟨⟨0, 2⟩, true, false, false⟩
    select (some ⟨0, 0⟩) [x, s] = ⟨true, [x, s], []⟩ := by decide

/-- A stale stop stays in the suffix without increasing its budget count. -/
theorem stale_stop :
    let x : Row := ⟨⟨0, 1⟩, false, false, true⟩
    let s : Row := ⟨⟨0, 2⟩, true, true, false⟩
    let r := select (some ⟨0, 0⟩) [x, s]
    r.deferred = [x, s] ∧ r.count = 1 := by decide

end AgentKernel.Receive
