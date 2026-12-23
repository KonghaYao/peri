import Init

/-! H26.1 and H26.5. A view is everything the decision may observe.
The truth label is supplied independently of the view and the predictor. -/
namespace H26.Information

variable {H V W Y : Type}

/-- H26.1. Exact recoverability of the *task*, not of the source transcript. -/
def Recoverable (view : H → V) (task : H → Y) : Prop :=
  ∃ answer : V → Y, ∀ h, answer (view h) = task h

theorem recoverable_iff [Inhabited Y] (view : H → V) (task : H → Y) :
    Recoverable view task ↔ ∀ a b, view a = view b → task a = task b := by
  constructor
  · rintro ⟨answer, ok⟩ a b same
    rw [← ok a, ← ok b, same]
  · intro consistent
    classical
    refine ⟨fun v => if hv : ∃ h, view h = v then task (Classical.choose hv) else default, ?_⟩
    intro h
    have hv : ∃ x, view x = view h := ⟨h, rfl⟩
    simp only [dif_pos hv]
    exact consistent _ h (Classical.choose_spec hv)

/-- The side channel only needs to distinguish task-relevant collisions. -/
theorem augment_iff [Inhabited Y] (view : H → V) (extra : H → W) (task : H → Y) :
    Recoverable (fun h => (view h, extra h)) task ↔
      ∀ a b, view a = view b → task a ≠ task b → extra a ≠ extra b := by
  rw [recoverable_iff]
  constructor
  · intro ok a b same different eq
    exact different (ok a b (Prod.ext same eq))
  · intro ok a b same
    exact Classical.byContradiction fun ne =>
      ok a b (congrArg Prod.fst same) ne (congrArg Prod.snd same)

theorem postprocess (view : H → V) (f : V → W) (task : H → Y)
    (ok : Recoverable (f ∘ view) task) : Recoverable view task := by
  obtain ⟨answer, works⟩ := ok
  exact ⟨answer ∘ f, works⟩

/-- H26.5. Observable reasoning checkpoints and final answers are separate labels. -/
theorem joint_iff (view : H → V) (action : H → W) (outcome : H → Y) :
    Recoverable view (fun h => (action h, outcome h)) ↔
      Recoverable view action ∧ Recoverable view outcome := by
  constructor
  · rintro ⟨f, ok⟩
    exact ⟨⟨Prod.fst ∘ f, fun h => congrArg Prod.fst (ok h)⟩,
           ⟨Prod.snd ∘ f, fun h => congrArg Prod.snd (ok h)⟩⟩
  · rintro ⟨⟨f, a⟩, ⟨g, b⟩⟩
    exact ⟨fun v => (f v, g v), fun h => Prod.ext (a h) (b h)⟩

/-- Evaluate every row of a finite sample, including repeated cases. -/
def errors (view : H → V) (truth : H → Bool) (predict : V → Bool) (xs : List H) : Nat :=
  xs.countP fun x => truth x != predict (view x)

section Binary
variable [DecidableEq V] (view : H → V) (truth : H → Bool)

def freq (xs : List H) (v : V) (y : Bool) : Nat :=
  xs.countP fun x => decide (view x = v) && (truth x == y)

def floorErrors (xs : List H) (keys : List V) : Nat :=
  (keys.map fun v => min (freq view truth xs v false) (freq view truth xs v true)).sum

def majority (xs : List H) (v : V) : Bool :=
  decide (freq view truth xs v false ≤ freq view truth xs v true)

/-- Grouping a flat error count by key preserves multiplicities. -/
theorem split_errors (predict : V → Bool) (v : V) (keys : List V) (fresh : v ∉ keys)
    (xs : List H) :
    xs.countP (fun x => decide (view x ∈ v :: keys) && (truth x != predict (view x))) =
      freq view truth xs v (!(predict v)) +
        xs.countP (fun x => decide (view x ∈ keys) && (truth x != predict (view x))) := by
  unfold freq
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    simp only [List.countP_cons, ih]
    by_cases h : view x = v
    · simp [h, fresh]
      cases truth x <;> cases predict v <;> simp <;> omega
    · simp [h, Nat.add_assoc]

theorem grouped_errors (predict : V → Bool) (xs : List H) (keys : List V)
    (unique : keys.Nodup) (cover : ∀ x ∈ xs, view x ∈ keys) :
    errors view truth predict xs =
      (keys.map fun v => freq view truth xs v (!(predict v))).sum := by
  unfold errors
  refine Eq.trans (b := xs.countP (fun x => decide (view x ∈ keys) && (truth x != predict (view x)))) ?_ ?_
  · exact List.countP_congr fun x hx => by simp [cover x hx]
  clear cover
  induction keys with
  | nil => simp
  | cons v keys ih =>
    obtain ⟨fresh, rest⟩ := List.nodup_cons.mp unique
    rw [split_errors view truth predict v keys fresh xs, ih rest]
    simp

theorem lower_bound (predict : V → Bool) (xs : List H) (keys : List V)
    (unique : keys.Nodup) (cover : ∀ x ∈ xs, view x ∈ keys) :
    floorErrors view truth xs keys ≤ errors view truth predict xs := by
  rw [grouped_errors view truth predict xs keys unique cover]
  clear unique cover
  unfold floorErrors
  induction keys with
  | nil => exact Nat.le_refl _
  | cons v keys ih =>
    simp only [List.map_cons, List.sum_cons]
    apply Nat.add_le_add _ ih
    cases predict v
    · exact Nat.min_le_right _ _
    · exact Nat.min_le_left _ _

theorem sharp (xs : List H) (keys : List V)
    (unique : keys.Nodup) (cover : ∀ x ∈ xs, view x ∈ keys) :
    errors view truth (majority view truth xs) xs = floorErrors view truth xs keys := by
  rw [grouped_errors view truth _ xs keys unique cover]
  unfold floorErrors
  congr 1
  apply List.map_congr_left
  intro v _
  by_cases h : freq view truth xs v false ≤ freq view truth xs v true
  · simp [majority, h, Nat.min_eq_left h]
  · simp [majority, h, Nat.min_eq_right (Nat.le_of_not_ge h)]

/-- Connect the finite metric to the same recovery condition on observed rows. -/
theorem zero_iff (xs : List H) (keys : List V)
    (unique : keys.Nodup) (cover : ∀ x ∈ xs, view x ∈ keys) :
    floorErrors view truth xs keys = 0 ↔
      ∀ a ∈ xs, ∀ b ∈ xs, view a = view b → truth a = truth b := by
  constructor
  · intro zero a ha b hb same
    have allGood : ∀ h ∈ xs, truth h = majority view truth xs (view h) := by
      rw [← sharp view truth xs keys unique cover] at zero
      simpa [errors, List.countP_eq_zero] using zero
    rw [allGood a ha, allGood b hb, same]
  · intro consistent
    let member := {x // x ∈ xs}
    obtain ⟨predict, ok⟩ := (recoverable_iff (fun x : member => view x.val)
      (fun x => truth x.val)).mpr (fun a b => consistent a.val a.property b.val b.property)
    have zero : errors view truth predict xs = 0 := by
      apply List.countP_eq_zero.mpr
      intro h hh
      have eq : predict (view h) = truth h := ok ⟨h, hh⟩
      simp [eq]
    exact Nat.eq_zero_of_le_zero (zero ▸ lower_bound view truth predict xs keys unique cover)

end Binary

/-- Coarsening the view can never improve the best possible empirical error. -/
theorem coarser [DecidableEq V] [DecidableEq W] (view : H → V) (f : V → W)
    (truth : H → Bool) (xs : List H) (keys : List V) (coarse : List W)
    (unique : keys.Nodup) (cover : ∀ x ∈ xs, view x ∈ keys)
    (unique' : coarse.Nodup) (cover' : ∀ x ∈ xs, f (view x) ∈ coarse) :
    floorErrors view truth xs keys ≤ floorErrors (f ∘ view) truth xs coarse := by
  rw [← sharp (f ∘ view) truth xs coarse unique' cover']
  exact lower_bound view truth (majority (f ∘ view) truth xs ∘ f) xs keys unique cover

/-! Synthetic pairs (testPassed, mustCollectLog). The summary only keeps the test status. -/
def sample : List (Bool × Bool) :=
  [(true, false), (true, false), (true, false), (true, true),
   (false, true), (false, true), (false, false)]

theorem status_insufficient :
    Recoverable (@Prod.fst Bool Bool) Prod.fst ∧
    ¬ Recoverable (@Prod.fst Bool Bool) Prod.snd ∧
    Recoverable (fun h : Bool × Bool => (h.1, h.2)) Prod.snd := by
  refine ⟨⟨id, fun _ => rfl⟩, ?_, ⟨Prod.snd, fun _ => rfl⟩⟩
  intro ok
  have bad := (recoverable_iff _ _).mp ok (true, false) (true, true) rfl
  exact Bool.false_ne_true bad

theorem sample_bounds :
    (∀ p, 2 ≤ errors Prod.fst Prod.snd p sample) ∧
    errors Prod.fst Prod.snd (majority Prod.fst Prod.snd sample) sample = 2 ∧
    errors Prod.fst Prod.fst id sample = 0 ∧
    errors id Prod.snd Prod.snd sample = 0 := by
  constructor
  · intro p
    have covers : ∀ h ∈ sample, h.1 ∈ [false, true] := by
      intro h _
      cases h.1 <;> decide
    exact lower_bound Prod.fst Prod.snd p sample [false, true] (by decide) covers
  · decide

end H26.Information
