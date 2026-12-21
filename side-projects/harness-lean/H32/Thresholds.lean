import H32.Fields

/-! Integer boundaries, including zero saving, exact ties and costs of
rereading. The number of sites in one group is k + 1. -/
namespace H32.Thresholds

open Fields Tokens

/-- Nonpositive marginal savings cannot amortize any fixed cost.
The divisor is known positive exactly in the first conjunct. -/
theorem crossing (fixed per budget n : Nat) :
    fixed + n*per < n*budget ↔ per < budget ∧ fixed/(budget-per) < n := by
  by_cases h : per < budget
  · rw [Nat.div_lt_iff_lt_mul (by omega), Nat.mul_sub]
    omega
  · have bound := Nat.mul_le_mul_left n (Nat.le_of_not_lt h)
    omega

theorem patch_count (s : Task) (f a : Turn) (c k : Nat) :
    let m := 2*s.edge+c+size a
    fresh (patch s f a c k) < fresh (claude s k) ↔
      m < allowance s ∧ size f / (allowance s - m) < k+1 := by
  intro m
  rw [patch_iff, crossing]

theorem anchor_count (s : Task) (f a : Turn) (labels k : Nat) :
    let m := s.edge+size a
    fresh (anchored s f a labels k) < fresh (claude s k) ↔
      m < allowance s+s.old ∧ (labels+size f) / (allowance s+s.old-m) < k+1 := by
  intro m
  rw [anchored_iff, crossing]

/-- Maximum visible row count with a strict saving. No feasible reading
even at zero rows when the writing overhead already exhausts the budget. -/
theorem visible_rows (s : Task) (f a : Turn) (rate rows k : Nat) (pos : 0 < rate) :
    let room := (k+1)*(allowance s+s.old)
    let used := size f + (k+1)*(s.edge+size a)
    fresh (anchored s f a (rows*rate) k) < fresh (claude s k) ↔
      used < room ∧ rows ≤ (room-used-1)/rate := by
  intro room used
  rw [anchored_iff, Nat.le_div_iff_mul_le pos]
  unfold room used
  omega

/-- A direct comparison, without passing through Claude as a reference. -/
theorem anchor_patch (s : Task) (fh ah fp ap : Turn) (d c k : Nat) :
    fresh (anchored s fh ah d k) < fresh (patch s fp ap c k) ↔
    d + size fh + (k+1)*size ah < size fp + (k+1)*(s.old+s.edge+c+size ap) := by
  rw [anchored, patch, batch_sum, batch_sum]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

theorem tags (s : Task) (fh ah fs asnap : Turn) (rows rate tag k : Nat) :
    fresh (anchored s fh ah (rows*rate) k) < fresh (anchored s fs asnap tag k) ↔
      rows*rate + size fh + (k+1)*size ah < tag + size fs + (k+1)*size asnap := by
  rw [anchored, anchored, batch_sum, batch_sum]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

/-- Repeating equal-length exchange patterns, not equal file contents.
A required read before every write is the case k=0 of every field boundary. -/
def rounds (m : Nat) (xs : List Turn) := (List.replicate m xs).flatten

theorem rounds_sum (m : Nat) (xs : List Turn) : fresh (rounds m xs) = m * fresh xs := by
  induction m with
  | zero => simp [rounds, fresh]
  | succ m ih =>
    rw [rounds, List.replicate_succ, List.flatten_cons, fresh_append, Nat.succ_mul]
    unfold rounds at ih
    omega

theorem serial_iff (m : Nat) (pos : 0 < m) (x y : List Turn) :
    fresh (rounds m x) < fresh (rounds m y) ↔ fresh x < fresh y := by
  rw [rounds_sum, rounds_sum, Nat.mul_lt_mul_left pos]

theorem serial_patch (s : Task) (f a : Turn) (c m : Nat) (pos : 0 < m) :
    fresh (rounds m (patch s f a c 0)) < fresh (rounds m (claude s 0)) ↔
      size f + 2*s.edge + c + size a < allowance s := by
  rw [serial_iff m pos, patch_iff]
  simp only [Nat.zero_add, Nat.one_mul]
  omega

theorem serial_anchor (s : Task) (f a : Turn) (d m : Nat) (pos : 0 < m) :
    fresh (rounds m (anchored s f a d 0)) < fresh (rounds m (claude s 0)) ↔
      d + size f + s.edge + size a < allowance s + s.old := by
  rw [serial_iff m pos, anchored_iff]
  simp only [Nat.zero_add, Nat.one_mul]
  omega

/-- Strictly better in one batch and strictly worse as m independent
read/write iterations. The right inequality excludes the serial tie. -/
theorem patch_flip (s : Task) (f a : Turn) (c k : Nat) :
    let b := 2*s.edge+c+size a
    (fresh (patch s f a c k) < fresh (claude s k) ∧
     fresh (rounds (k+1) (claude s 0)) < fresh (rounds (k+1) (patch s f a c 0))) ↔
    size f + (k+1)*b < (k+1)*allowance s ∧ allowance s < size f+b := by
  intro b
  rw [patch_iff, serial_iff (k+1) (by omega), baseline, patch, batch_sum]
  unfold b
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.zero_add, Nat.one_mul]
  omega

/-- Unlike the run of equal-sized groups, groups in xs can have
different lengths, e.g. a new anchor width or longer disambiguator. -/
theorem variable_sum (xs : List (List Turn)) :
    fresh xs.flatten = (xs.map fresh).sum := by
  induction xs with
  | nil => rfl
  | cons x xs ih => rw [List.flatten_cons, fresh_append, ih, List.map_cons, List.sum_cons]

/-- A new discriminator in both literal fields versus one copy of
additional external patch context. Diagnostics are separate from either. -/
theorem extra_context (s : Task) (f a : Turn) (c moreP moreC k : Nat)
    (px cx : List Turn) :
    fresh (patch s f a c k ++ px) + moreP <
    fresh (claude s k ++ cx) + 2*moreC ↔
      size f + (k+1)*(2*s.edge+c+size a) + fresh px + moreP <
      (k+1)*allowance s + fresh cx + 2*moreC := by
  rw [fresh_append, fresh_append, patch, batch_sum, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add,
    Nat.mul_left_comm (k+1) 2 s.edge]
  omega

/-- An early read surcharge is paid twice in a two-turn interaction,
while a marker returned by the write is only seen by the final summary. -/
theorem anchor_patch_history (s : Task) (fh ah fp ap : Turn) (d c k : Nat) :
    input (anchored s fh ah d k) < input (patch s fp ap c k) ↔
    2*d + size fh + (k+1)*size ah < size fp + (k+1)*(s.old+s.edge+c+size ap) := by
  simp only [anchored, patch, batch, Tokens.cons, List.length_cons, List.length_nil,
    Protocols.marked_size, merge, List.map_replicate, List.sum_replicate_nat]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

/-- Each group starts with its own read. For a dependent sequence
take k=0 at every step. Fields can change after each write. -/
structure Group where
  task : Task
  k : Nat
  frame : Turn
  marker : Turn
  context : Nat
  labels : Nat

def run (xs : List Group) (plan : Group → List Turn) :=
  (xs.map plan).flatten

def exactPlan (g : Group) := claude g.task g.k
def patchPlan (g : Group) := patch g.task g.frame g.marker g.context g.k
def anchorPlan (g : Group) := anchored g.task g.frame g.marker g.labels g.k

private theorem cancel (xs : List Group) (x y : Group → List Turn) (l r : Group → Nat)
    (h : ∀ g, fresh (x g) + r g = fresh (y g) + l g) :
    fresh (run xs x) < fresh (run xs y) ↔ (xs.map l).sum < (xs.map r).sum := by
  have balance : fresh (run xs x) + (xs.map r).sum = fresh (run xs y) + (xs.map l).sum := by
    induction xs with
    | nil => rfl
    | cons g gs ih =>
      have equal := h g
      simp only [run, List.map_cons, List.flatten_cons, fresh_append, List.sum_cons] at ih ⊢
      omega
  omega

theorem variable_patch (xs : List Group) :
    fresh (run xs patchPlan) < fresh (run xs exactPlan) ↔
      (xs.map fun g => size g.frame + (g.k+1)*(2*g.task.edge+g.context+size g.marker)).sum <
      (xs.map fun g => (g.k+1)*allowance g.task).sum := by
  apply cancel
  intro g
  rw [patchPlan, patch, batch_sum, exactPlan, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add,
    Nat.mul_left_comm (g.k+1) 2 g.task.edge]
  omega

theorem variable_anchor (xs : List Group) :
    fresh (run xs anchorPlan) < fresh (run xs exactPlan) ↔
      (xs.map fun g => g.labels+size g.frame+(g.k+1)*(g.task.edge+size g.marker)).sum <
      (xs.map fun g => (g.k+1)*(allowance g.task+g.task.old)).sum := by
  apply cancel
  intro g
  rw [anchorPlan, anchored, batch_sum, exactPlan, baseline]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

/-- A family of witnesses: the header exactly consumes m+1 per-site
savings. The tie is real, one more site wins, and a serial write loses. -/
theorem tie_then_win (s : Task) (f a : Turn) (c m gain : Nat)
    (sites : 0 < m) (positive : 0 < gain)
    (unitCost : allowance s = 2*s.edge+c+size a+gain)
    (header : size f = (m+1)*gain) :
    fresh (patch s f a c m) = fresh (claude s m) ∧
    fresh (patch s f a c (m+1)) < fresh (claude s (m+1)) ∧
    fresh (rounds (m+2) (claude s 0)) < fresh (rounds (m+2) (patch s f a c 0)) := by
  have serial : 2*s.edge+c+size a+gain < size f+(2*s.edge+c+size a) := by
    have h := Nat.mul_pos sites positive
    rw [header, Nat.succ_mul m gain]
    omega
  have win : size f + (m+1+1)*(2*s.edge+c+size a) < (m+1+1)*allowance s := by
    rw [unitCost, Nat.mul_add (m+1+1) _ gain, Nat.succ_mul (m+1) gain, header]
    omega
  refine ⟨?_, (patch_flip s f a c (m+1)).mpr ⟨win, by rw [unitCost]; exact serial⟩⟩
  rw [patch, batch_sum, baseline, unitCost, header]
  simp only [site, emit, size, List.sum_cons, List.sum_nil, Nat.mul_add,
    Nat.mul_left_comm (m+1) 2 s.edge]
  omega

end H32.Thresholds
