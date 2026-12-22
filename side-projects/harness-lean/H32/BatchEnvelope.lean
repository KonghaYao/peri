import H32.Envelope
import H32.BatchRetry

/-! Add one actual batch encoding to the original three-way example.
Every comparison here presupposes the four traces pass the same checks. -/
namespace H32.BatchEnvelope

open Tokens

/-- Same old rows, ordinary read and new payload as Envelope.sample.
The frame includes the snapshot handle and receipt. One token per pair,
no disambiguating context, a six-token view header in the example. -/
def config (r : Turn) (v k d f : Nat) : Optimal.Batch :=
  ⟨(Envelope.sample r v).task, k, 0, 0, 0, 0,
    fun _ => ⟨(f - 2, min f 2), (1,0), 0, 0, 0, d⟩⟩

def price (r : Turn) (v k d f : Nat) : List Turn :=
  Optimal.encode (config r v k d f) .batchExact

theorem price_eq (r : Turn) (v k d f : Nat) :
    fresh (price r v k d f) = size r + (k+1)*v + (d+f+11*(k+1)) := by
  simp only [price, config, Optimal.encode, Fields.batch_sum, Fields.literal, Fields.emit,
    Envelope.sample, size, List.sum_cons, List.sum_nil, Nat.mul_add]
  omega

/-- All four minima, with both winners on either integer tie. -/
theorem regions (r : Turn) (v k : Nat) :
    let x := Envelope.sample r v
    let b := fresh (price r v k 6 31)
    let wins := fun j => Envelope.Optimal x k j ∧ fresh (Envelope.plan x k j) ≤ b
    (wins .literal ↔ k+1 ≤ 3) ∧
    (wins .patch ↔ 3 ≤ k+1 ∧ k+1 ≤ 4) ∧
    ((∀ j, b ≤ fresh (Envelope.plan x k j)) ↔ 5 ≤ k+1 ∧ k+1 ≤ 7) ∧
    (wins .anchor ↔ 7 ≤ k+1) := by
  intro x b wins
  have h : Envelope.Profile x := Envelope.realized _ _
  obtain ⟨c,p,a⟩ := Envelope.winners x h k
  obtain ⟨ec,ep,ea⟩ := Envelope.lines x h k
  have all : (∀ j, b ≤ fresh (Envelope.plan x k j)) ↔
      b ≤ fresh (Envelope.plan x k .literal) ∧ b ≤ fresh (Envelope.plan x k .patch) ∧
      b ≤ fresh (Envelope.plan x k .anchor) :=
    ⟨fun h => ⟨h _,h _,h _⟩, fun h j => by
      cases j
      · exact h.1
      · exact h.2.1
      · exact h.2.2⟩
  unfold wins
  rw [all]
  unfold b
  simp only [c,p,a,Envelope.cost,ec,ep,ea,price_eq]
  have hv : x.task.new = v := rfl
  have hr : x.task.read = r := rfl
  rw [hv,hr]
  omega

/-- One parameter changes the outcome of the eight-site example. -/
theorem eight (r : Turn) (v d f : Nat) :
    let h := fresh (Envelope.plan (Envelope.sample r v) 7 .anchor)
    let b := fresh (price r v 7 d f)
    (b < h ↔ d+f < 32) ∧ (b = h ↔ d+f = 32) := by
  obtain ⟨_,_,a⟩ := Envelope.lines _ (Envelope.realized r v) 7
  simp only [Envelope.cost, a, price_eq]
  simp only [Envelope.sample]
  omega

/-- At five independent sites, one full rejection flips the verdict
against a patch that succeeds immediately, even with free diagnostics.
Both eventual successes must still satisfy the original observations. -/
theorem five (r : Turn) (v : Nat) (fail : BatchRetry.Failure) :
    let p := fresh (Envelope.plan (Envelope.sample r v) 4 .patch)
    let b := config r v 4 6 31
    fresh (price r v 4 6 31) + 2 = p ∧
    fresh (BatchRetry.trace b fail 1) =
      p + 82 + 5*v + fail.diagnostic + fresh fail.refresh.toList := by
  intro p b
  obtain ⟨_,a,_⟩ := Envelope.lines _ (Envelope.realized r v) 4
  have eq : fresh (price r v 4 6 31) + 2 = p := by
    unfold p
    rw [price_eq, Envelope.cost, a]
    simp only [Envelope.sample]
  refine ⟨eq, ?_⟩
  rw [BatchRetry.trace_sum, Nat.one_mul]
  have fee : BatchRetry.fee b fail =
      84 + 5*v + fail.diagnostic + fresh fail.refresh.toList := by
    simp only [BatchRetry.fee, b, config, Envelope.sample, Nat.mul_add]
    omega
  rw [fee]
  change fresh (Optimal.encode b .batchExact) + 2 = p at eq
  omega

/-- One exchange per version. Preserving a view assumes that every
success returns a usable new version and its price is in the write frame. -/
def retained (r : Turn) (v m : Nat) :=
  (price r v 0 6 31).take 1 ++ Thresholds.rounds m ((price r v 0 6 31).drop 1)

theorem serial (r : Turn) (v m : Nat) (pos : 0 < m) :
    let x := Envelope.sample r v
    let b := fresh (Thresholds.rounds m (price r v 0 6 31))
    let a := fresh (retained r v m)
    b = m * (size r + v + 48) ∧ a = size r + m*v + 6 + 42*m ∧
    fresh (Thresholds.rounds m (Envelope.plan x 0 .literal)) < b ∧
    fresh (Envelope.retained x m .literal) < a := by
  intro x b a
  have h : a = size r + m*v + 6 + 42*m := by
    simp only [a, retained, fresh_append, Thresholds.rounds_sum]
    simp only [price, config, Optimal.encode, Envelope.sample, Fields.batch, Fields.merge,
      Fields.literal, Fields.emit, Protocols.marked, fresh, size,
      List.take_succ_cons, List.take_zero, List.drop_succ_cons, List.drop_zero,
      List.map_cons, List.map_nil, List.map_replicate, List.sum_cons, List.sum_nil,
      List.sum_replicate_nat, Nat.mul_add, Nat.one_mul, Nat.mul_zero, Nat.zero_add,
      Nat.min_eq_right (by decide : 2 ≤ (31 : Nat))]
    omega
  refine ⟨?_, h, ?_, ?_⟩
  · simp [b, Thresholds.rounds_sum, price_eq]
  · obtain ⟨c,_,_⟩ := Envelope.lines _ (Envelope.realized r v) 0
    unfold b x
    rw [Thresholds.serial_iff _ pos, Envelope.cost, c, price_eq]
    simp [Envelope.sample]
  · unfold x
    rw [(Envelope.retained_sample r v m pos).1, h]
    omega

end H32.BatchEnvelope
