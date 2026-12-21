import H32.Thresholds

/-! Fresh-token minimization over three plans assumed to pass the same
file checks. A constructed field profile below illustrates crossings.
Its constants are not measurements or vendor-specific rankings. -/
namespace H32.Envelope

open Tokens

structure Inputs where
  task : Fields.Task
  patchFrame : Turn
  patchMarker : Turn
  context : Nat
  anchorFrame : Turn
  anchorMarker : Turn
  labels : Nat

inductive Method where
  | literal | patch | anchor

def plan (x : Inputs) (k : Nat) : Method → List Turn
  | .literal => Fields.claude x.task k
  | .patch => Fields.patch x.task x.patchFrame x.patchMarker x.context k
  | .anchor => Fields.anchored x.task x.anchorFrame x.anchorMarker x.labels k

def Optimal (x : Inputs) (k : Nat) (m : Method) :=
  ∀ y, fresh (plan x k m) ≤ fresh (plan x k y)

/-- Only one ordinary read and the changed new text are common to all. -/
def excess (x : Inputs) (k : Nat) : Method → Nat
  | .literal => (k+1)*(size x.task.exact + 2*x.task.unique + x.task.old)
  | .patch => size x.patchFrame +
      (k+1)*(x.task.old + 2*x.task.edge + x.context + size x.patchMarker)
  | .anchor => x.labels + size x.anchorFrame +
      (k+1)*(x.task.edge + size x.anchorMarker)

theorem cost (x : Inputs) (k : Nat) (m : Method) :
    fresh (plan x k m) = size x.task.read + (k+1)*x.task.new + excess x k m := by
  cases m with
  | literal =>
    rw [plan, Fields.baseline, Fields.allowance, excess, Nat.mul_add]
    omega
  | patch =>
    rw [plan, Fields.patch, Fields.batch_sum, excess]
    simp only [Fields.site, Fields.emit, size, List.sum_cons, List.sum_nil, Nat.mul_add,
      Nat.mul_left_comm (k+1) 2 x.task.edge]
    omega
  | anchor =>
    rw [plan, Fields.anchored, Fields.batch_sum, excess]
    simp only [Fields.site, Fields.emit, size, List.sum_cons, List.sum_nil, Nat.mul_add]
    omega

/-- Ties are retained for all additive field assignments. -/
theorem regions (x : Inputs) (k : Nat) :
    let c := excess x k .literal
    let p := excess x k .patch
    let h := excess x k .anchor
    (Optimal x k .literal ↔ c ≤ p ∧ c ≤ h) ∧
    (Optimal x k .patch ↔ p ≤ c ∧ p ≤ h) ∧
    (Optimal x k .anchor ↔ h ≤ c ∧ h ≤ p) := by
  intro c p h
  simp only [Optimal, cost, Nat.add_le_add_iff_left]
  unfold c p h
  refine ⟨⟨fun ok => ⟨ok .patch,ok .anchor⟩, ?_⟩,
    ⟨fun ok => ⟨ok .literal,ok .anchor⟩, ?_⟩, ⟨fun ok => ⟨ok .literal,ok .patch⟩, ?_⟩⟩
  all_goals rintro ⟨a,b⟩ y; cases y <;> first | exact a | exact b | exact Nat.le_refl _

/-- Only the indicated sums are fixed. The ordinary read and all new
payload lengths are free variables throughout this family. -/
structure Profile (x : Inputs) : Prop where
  old : x.task.old = 10
  unique : x.task.unique = 0
  edge : x.task.edge = 0
  exactSize : size x.task.exact = 12
  patchSize : size x.patchFrame = 24
  perPatch : x.context + size x.patchMarker = 4
  anchorSize : x.labels + size x.anchorFrame = 72
  perAnchor : size x.anchorMarker = 6

def sample (r : Turn) (v : Nat) : Inputs :=
  ⟨⟨r,(10,2),10,v,0,0⟩, (22,2), (2,0), 2, (10,2), (4,2), 60⟩

theorem realized (r : Turn) (v : Nat) : Profile (sample r v) :=
  ⟨rfl,rfl,rfl,rfl,rfl,rfl,rfl,rfl⟩

theorem lines (x : Inputs) (h : Profile x) (k : Nat) :
    excess x k .literal = 22*(k+1) ∧
    excess x k .patch = 24+14*(k+1) ∧
    excess x k .anchor = 72+6*(k+1) := by
  simp only [excess, h.old, h.unique, h.edge, h.exactSize, h.patchSize, h.anchorSize,
    h.perAnchor, Nat.mul_zero, Nat.zero_add, Nat.add_zero, Nat.add_assoc, h.perPatch]
  omega

theorem winners (x : Inputs) (h : Profile x) (k : Nat) :
    (Optimal x k .literal ↔ k+1 ≤ 3) ∧
    (Optimal x k .patch ↔ 3 ≤ k+1 ∧ k+1 ≤ 6) ∧
    (Optimal x k .anchor ↔ 6 ≤ k+1) := by
  obtain ⟨c,p,a⟩ := regions x k
  obtain ⟨ec,ep,ea⟩ := lines x h k
  rw [c,p,a,ec,ep,ea]
  omega

/-- Every required version has its own read and a one-site write. -/
theorem serial (x : Inputs) (h : Profile x) (m : Nat) (positive : 0 < m) :
    fresh (Thresholds.rounds m (plan x 0 .literal)) <
      fresh (Thresholds.rounds m (plan x 0 .patch)) ∧
    fresh (Thresholds.rounds m (plan x 0 .literal)) <
      fresh (Thresholds.rounds m (plan x 0 .anchor)) := by
  obtain ⟨c,p,a⟩ := lines x h 0
  simp only [Thresholds.serial_iff m positive, cost, c, p, a]
  omega

/-- The versions are observed, but a known write result lets us retain
the view. We pay the first read once and still emit one call per version.
Use the first read and the actual single-write suffix of each encoding. -/
def retained (x : Inputs) (m : Nat) (a : Method) :=
  (plan x 0 a).take 1 ++ Thresholds.rounds m ((plan x 0 a).drop 1)

/-- The split 60+12 matters when the label display is reused. -/
theorem retained_sample (r : Turn) (v m : Nat) (pos : 0 < m) :
    let x := sample r v
    let c := fresh (retained x m .literal)
    let p := fresh (retained x m .patch)
    let h := fresh (retained x m .anchor)
    c = size r + m*v + 22*m ∧ p = size r + m*v + 38*m ∧
    h = size r + m*v + 60 + 18*m ∧
    c < p ∧ (c ≤ h ↔ m ≤ 15) ∧ (h ≤ c ↔ 15 ≤ m) := by
  simp only [retained, fresh_append, Thresholds.rounds_sum]
  simp only [plan, sample,
    Fields.claude, Fields.separate, Fields.anchored, Fields.patch, Fields.batch,
    Fields.merge, Fields.site, Fields.literal, Fields.emit, Protocols.marked, fresh, size,
    List.take_succ_cons, List.take_zero, List.drop_succ_cons, List.drop_zero,
    List.map_cons, List.map_nil, List.map_replicate, List.sum_cons, List.sum_nil,
    List.sum_replicate_nat, Nat.mul_add, Nat.one_mul, Nat.mul_zero, Nat.zero_add]
  omega

end H32.Envelope
