import H32.BatchFields

/-! A single invalid site can reject a complete batch. Compare only paths
that eventually satisfy the same observations. Each rejected request has
the same field *lengths* as the final request, even if re-planning changes
the version or text. These are explicit rejections before publication,
not missing acknowledgements of a possibly committed write. -/
namespace H32.BatchRetry

open Optimal Tokens BatchFields

structure Failure where
  diagnostic : Nat
  /-- An additional read with any labels included. Omit only when a usable
  current view is already available, e.g. in the charged diagnostic. -/
  refresh : Option Turn

def write (b : Batch) : Turn :=
  let x := b.format .batchExact
  Fields.merge (Fields.emit x.frame [])
    (List.replicate (b.extraSites+1) (Fields.literal b.task x.mark x.context))

def initial (b : Batch) := Protocols.marked b.task.read (b.format .batchExact).labels

theorem encoding (b : Batch) : encode b .batchExact = [initial b, write b] := rfl

def failed (b : Batch) (f : Failure) :=
  ((write b).1, f.diagnostic) :: f.refresh.toList

/-- The request half of each pair is repeated. Neither the fixed success
receipt nor any per-site success receipt occurs on the failure path. -/
def fee (b : Batch) (f : Failure) :=
  let x := b.format .batchExact
  x.frame.1 + (b.extraSites+1)*(x.mark.1 + b.task.old + b.task.new + 2*x.context) +
    f.diagnostic + fresh f.refresh.toList

theorem failed_sum (b : Batch) (f : Failure) : fresh (failed b f) = fee b f := by
  simp only [failed, write, Fields.merge, Fields.emit, Fields.literal, fee, fresh,
    List.map_cons, List.sum_cons, List.sum_nil, List.map_replicate, List.sum_replicate_nat,
    size, Nat.mul_add, Nat.mul_left_comm (b.extraSites+1) 2]
  omega

/-- One initial read, k rejections with optional refreshes, one success. -/
def trace (b : Batch) (f : Failure) (k : Nat) :=
  [initial b] ++ Thresholds.rounds k (failed b f) ++ [write b]

theorem trace_sum (b : Batch) (f : Failure) (k : Nat) :
    fresh (trace b f k) = fresh (encode b .batchExact) + k*fee b f := by
  rw [trace, fresh_append, fresh_append, Thresholds.rounds_sum, failed_sum, encoding]
  simp only [fresh, List.map_cons, List.map_nil, List.sum_cons, List.sum_nil]
  omega

theorem strict_iff (b : Batch) (m : Method) (h : valid b m) (f : Failure) (k : Nat) :
    fresh (trace b f k) < fresh (encode b m) ↔ left b m + k*fee b f < right b m := by
  rw [trace_sum]
  have := balance b m h
  omega

theorem tie_iff (b : Batch) (m : Method) (h : valid b m) (f : Failure) (k : Nat) :
    fresh (trace b f k) = fresh (encode b m) ↔ left b m + k*fee b f = right b m := by
  rw [trace_sum]
  have := balance b m h
  omega

/-- One stale rejection suffices to erase a strict advantage exactly when
the original positive margin fits inside the full failed exchange. -/
theorem one_stale (b : Batch) (m : Method) (h : valid b m) (f : Failure) :
    (fresh (encode b .batchExact) < fresh (encode b m) ∧
      fresh (encode b m) ≤ fresh (trace b f 1)) ↔
    left b m < right b m ∧ right b m ≤ left b m + fee b f := by
  rw [BatchFields.strict_iff b m h, ← Nat.not_lt, strict_iff b m h, Nat.one_mul, Nat.not_lt]

/-- Number of failures that first erase strict savings. Already tied or
behind means zero. A positive advantage and zero fee means no such count. -/
def firstLoss (b : Batch) (m : Method) (f : Failure) : Option Nat :=
  let gain := right b m - left b m
  if gain = 0 then some 0
  else if fee b f = 0 then none
  else some ((gain-1)/fee b f + 1)

theorem loss_iff (b : Batch) (m : Method) (h : valid b m) (f : Failure) (k : Nat) :
    fresh (encode b m) ≤ fresh (trace b f k) ↔
      ∃ n, firstLoss b m f = some n ∧ n ≤ k := by
  rw [← Nat.not_lt, strict_iff b m h]
  unfold firstLoss
  dsimp only
  split
  · simp only [Option.some.injEq, exists_eq_left']
    omega
  · split
    · next zero => simp [zero]; omega
    · next pos =>
        simp only [Option.some.injEq, exists_eq_left', Nat.add_one_le_iff]
        rw [Nat.div_lt_iff_lt_mul (Nat.pos_of_ne_zero pos)]
        omega

/-- The crossing is a tie precisely at an integer multiple of the fee.
Otherwise the first count achieving loss strictly overshoots. -/
theorem tie_at (b : Batch) (m : Method) (h : valid b m) (f : Failure) (k : Nat)
    (gain : left b m < right b m) (atLoss : firstLoss b m f = some k) :
    fresh (trace b f k) = fresh (encode b m) ↔ (right b m-left b m) % fee b f = 0 := by
  rw [tie_iff b m h]
  constructor
  · intro eq
    have diff : right b m-left b m = k*fee b f := by omega
    rw [diff, Nat.mul_mod_left]
  · intro divides
    have exactFee := Nat.mul_div_cancel' (Nat.dvd_of_mod_eq_zero divides)
    rw [Nat.mul_comm] at exactFee
    have atK := (loss_iff b m h f k).mpr ⟨k,atLoss,Nat.le_refl _⟩
    have atQuot := (loss_iff b m h f ((right b m-left b m)/fee b f)).mp
    rw [trace_sum] at atK atQuot
    have := balance b m h
    obtain ⟨n,eq,le⟩ := atQuot (by omega)
    rw [atLoss, Option.some.injEq] at eq
    subst n
    have upper := Nat.mul_le_mul_right (fee b f) le
    omega

end H32.BatchRetry
