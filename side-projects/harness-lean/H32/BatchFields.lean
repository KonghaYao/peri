import H32.Optimal

/-! Batch Exact uses one version-bearing read and one framed atomic write.
The marker includes the fields and receipt repeated for each pair. Every
candidate must still pass the independent observation test in Optimal. -/
namespace H32.BatchFields

open Fields Optimal Tokens

theorem sum (b : Batch) :
    let x := b.format .batchExact
    fresh (encode b .batchExact) =
      size b.task.read + x.labels + size x.frame +
        (b.extraSites+1) * (size x.mark + b.task.old + b.task.new + 2*x.context) := by
  dsimp only [encode]
  rw [batch_sum]
  simp only [literal, emit, List.sum_cons, List.sum_nil, size, Nat.mul_add,
    Nat.mul_left_comm (b.extraSites+1) 2]
  omega

def overhead (b : Batch) :=
  let x := b.format .batchExact
  x.labels + size x.frame + (b.extraSites+1) * (size x.mark + 2*x.context)

/-- The old text cancels only against methods sending it at every site.
A shared rule sends a single pair, with one capture credit on each side. -/
def left (b : Batch) (m : Method) : Nat :=
  let n := b.extraSites+1
  let s := b.task
  match m with
  | .row | .snapshot | .lsp | .whole => overhead b + n*s.old
  | .replaceAll => overhead b + b.extraSites*(s.old+s.new)
  | .regex | .ast => overhead b + b.extraSites*(s.old+s.new) + 2*(b.format m).captured
  | _ => overhead b

def right (b : Batch) (m : Method) : Nat :=
  let n := b.extraSites+1
  let s := b.task
  let x := b.format m
  match m with
  | .claude => n*(size s.exact+2*s.unique)
  | .peri => n*(size x.frame+2*x.context)
  | .replaceAll => size s.exact + b.flag
  | .span => size s.exact + 2*(b.gaps+b.outside)
  | .codex | .git => size x.frame + n*(2*s.edge+x.context+size x.mark)
  | .row | .snapshot => x.labels + size x.frame + n*(s.edge+size x.mark)
  | .aider => size x.frame + n*(2*(s.edge+x.context)+size x.mark)
  | .lsp => size x.frame + n*size x.mark
  | .whole => size x.frame + b.unchanged
  | .regex | .ast => size x.frame + x.mark.1 + x.context
  | .sloppy => size x.frame + n*(2*(x.retained+x.context)+size x.mark)
  | .batchExact => overhead b

private theorem rule_sum (s : Task) (f : Turn) (a c q : Nat) :
    fresh (rule s f a c q) = size s.read + size f + a + c + (s.old-q) + (s.new-q) := by
  simp only [rule, fresh, List.map_cons, List.map_nil, List.sum_cons, List.sum_nil,
    emit, size]
  omega

/-- Conservation of the signed cost gap, expressed without natural subtraction. -/
theorem balance (b : Batch) (m : Method) (h : valid b m) :
    fresh (encode b .batchExact) + right b m = fresh (encode b m) + left b m := by
  rw [sum]
  cases m <;> simp only [valid, decide_eq_true_eq] at h <;>
    simp only [left, right, overhead, encode, claude, separate_sum, patch, anchored,
      paired, ranges, span, whole, rule_sum, batch_sum, site, literal, emit,
      List.sum_cons, List.sum_nil, size, Nat.mul_add, Nat.mul_zero,
      Nat.mul_left_comm (b.extraSites+1) 2, Nat.succ_mul b.extraSites b.task.old,
      Nat.succ_mul b.extraSites b.task.new] <;> omega

theorem strict_iff (b : Batch) (m : Method) (h : valid b m) :
    fresh (encode b .batchExact) < fresh (encode b m) ↔ left b m < right b m := by
  have := balance b m h
  omega

theorem le_iff (b : Batch) (m : Method) (h : valid b m) :
    fresh (encode b .batchExact) ≤ fresh (encode b m) ↔ left b m ≤ right b m := by
  have := balance b m h
  omega

theorem tie_iff (b : Batch) (m : Method) (h : valid b m) :
    fresh (encode b .batchExact) = fresh (encode b m) ↔ left b m = right b m := by
  have := balance b m h
  omega

/-- Extra exchanges may include failed attempts, diagnostics, or a read that
only one path needs. They do not share the cancellation of the ordinary read. -/
theorem extra_iff (b : Batch) (m : Method) (h : valid b m) (x y : List Turn) :
    fresh (x ++ encode b .batchExact) < fresh (y ++ encode b m) ↔
      fresh x + left b m < fresh y + right b m := by
  rw [fresh_append, fresh_append]
  have := balance b m h
  omega

/-- Break-even against Peri when field lengths are held fixed across site counts.
Strict savings start at quotient plus one only when marginal savings are positive. -/
theorem peri_count (b : Batch) :
    let x := b.format .batchExact
    let p := size x.mark + 2*x.context
    let y := b.format .peri
    let budget := size y.frame + 2*y.context
    fresh (encode b .batchExact) < fresh (encode b .peri) ↔
      p < budget ∧ (x.labels + size x.frame)/(budget-p) < b.extraSites+1 := by
  exact (strict_iff b .peri rfl).trans (Thresholds.crossing _ _ _ _)

/-- A read before each single-site change. Supply the fields for the
one-site version, e.g. the unchanged text cost of that particular version. -/
def single (b : Batch) := {b with extraSites := 0, gaps := 0}

theorem serial_iff (b : Batch) (m : Method) (h : valid b m) (n : Nat) (hn : 0 < n) :
    fresh (Thresholds.rounds n (encode (single b) .batchExact)) <
      fresh (Thresholds.rounds n (encode (single b) m)) ↔
    left (single b) m < right (single b) m := by
  rw [Thresholds.serial_iff n hn]
  exact strict_iff _ _ (by cases m <;> exact h)

def transcript (bs : List Batch) (m : Method) :=
  (bs.map fun b => encode b m).flatten

/-- A new batch starts after each required observation. Site count, old
and new text lengths, context, and version labels may all change. -/
theorem variable_iff (bs : List Batch) (m : Method) (h : ∀ b ∈ bs, valid b m)
    (x y : List Turn) :
    fresh (x ++ transcript bs .batchExact) < fresh (y ++ transcript bs m) ↔
    fresh x + (bs.map fun b => left b m).sum < fresh y + (bs.map fun b => right b m).sum := by
  have total : fresh (transcript bs .batchExact) + (bs.map fun b => right b m).sum =
      fresh (transcript bs m) + (bs.map fun b => left b m).sum := by
    induction bs with
    | nil => rfl
    | cons b bs ih =>
      have step := balance b m (h b List.mem_cons_self)
      have tail := ih (fun a ha => h a (List.mem_cons_of_mem _ ha))
      simp only [transcript, List.map_cons, List.flatten_cons, fresh_append,
        List.sum_cons] at tail ⊢
      omega
  rw [fresh_append, fresh_append]
  omega

/-- The optimality region among all admissible competitors. Invalid
captures, wrong intermediate versions and rejected trials do not set a bound. -/
theorem winner_iff (b : Batch) (out : Method → Option Images) (goal : Images) :
    Method.batchExact ∈ best fresh goal (candidates b out) ↔
      out .batchExact = some goal ∧
      ∀ m, (trial b out m).observed = some goal → left b m ≤ right b m := by
  rw [catalog_iff]
  apply and_congr Iff.rfl
  apply forall_congr'
  intro m
  apply forall_congr'
  intro ok
  apply le_iff
  cases h : valid b m with
  | true => rfl
  | false => simp [trial, h] at ok

/-- A continuation can reuse a sufficient view supplied by the previous
step. Its receipt was charged then. The two contenders may differ both in
this ability and in diagnostics or failed attempts before the next success.
This is accounting only. A stale, insufficient view cannot justify reuse. -/
structure Phase where
  b : Batch
  other : Method
  reuseBatch : Bool
  reuseOther : Bool
  extraBatch : List Turn
  extraOther : List Turn

def saved (b : Batch) (m : Method) (reuse : Bool) :=
  if reuse then
    size b.task.read + match m with
      | .row | .snapshot | .batchExact => (b.format m).labels
      | _ => 0
  else 0

def resume (b : Batch) (m : Method) (reuse : Bool) (extra : List Turn) :=
  extra ++ (if reuse then (encode b m).drop 1 else encode b m)

private theorem resume_sum (b : Batch) (m : Method) (reuse : Bool) (extra : List Turn) :
    fresh (resume b m reuse extra) + saved b m reuse = fresh extra + fresh (encode b m) := by
  rw [resume, fresh_append]
  cases reuse with
  | false => simp [saved]
  | true =>
    have h : fresh ((encode b m).take 1) = saved b m true := by
      cases m <;> simp [encode, claude, separate, rule, patch, anchored, batch, paired,
        ranges, span, whole, saved, fresh, Protocols.marked_size]
    have e := fresh_append ((encode b m).take 1) ((encode b m).drop 1)
    rw [List.take_append_drop, h] at e
    simp only [if_true]
    omega

def batchPath (p : Phase) := resume p.b .batchExact p.reuseBatch p.extraBatch
def otherPath (p : Phase) := resume p.b p.other p.reuseOther p.extraOther

/-- Move each saved read to the opposite side, retaining the labels of
the method that would have read them. This avoids truncated subtraction. -/
def batchTerms (p : Phase) :=
  left p.b p.other + fresh p.extraBatch + saved p.b p.other p.reuseOther

def otherTerms (p : Phase) :=
  right p.b p.other + fresh p.extraOther + saved p.b .batchExact p.reuseBatch

theorem adaptive_iff (ps : List Phase) (h : ∀ p ∈ ps, valid p.b p.other) :
    fresh (ps.map batchPath).flatten < fresh (ps.map otherPath).flatten ↔
    (ps.map batchTerms).sum < (ps.map otherTerms).sum := by
  have eq : fresh (ps.map batchPath).flatten + (ps.map otherTerms).sum =
      fresh (ps.map otherPath).flatten + (ps.map batchTerms).sum := by
    induction ps with
    | nil => rfl
    | cons p ps ih =>
      have step := balance p.b p.other (h p List.mem_cons_self)
      have tail := ih (fun q hq => h q (List.mem_cons_of_mem _ hq))
      have hb := resume_sum p.b .batchExact p.reuseBatch p.extraBatch
      have ho := resume_sum p.b p.other p.reuseOther p.extraOther
      simp only [List.map_cons, List.flatten_cons, fresh_append, List.sum_cons,
        batchPath, otherPath, batchTerms, otherTerms]
      omega
  omega

end H32.BatchFields
