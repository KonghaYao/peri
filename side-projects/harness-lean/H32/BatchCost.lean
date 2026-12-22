import H32.Optimal
import H32.Partial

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
  have := Thresholds.aggregate bs (fun b => encode b .batchExact) (fun b => encode b m)
    (fun b => left b m) (fun b => right b m) (fun b hb => balance b m (h b hb))
  rw [fresh_append, fresh_append]
  unfold transcript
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
  have eq := Thresholds.aggregate ps batchPath otherPath batchTerms otherTerms (by
    intro p hp
    have step := balance p.b p.other (h p hp)
    have hb := resume_sum p.b .batchExact p.reuseBatch p.extraBatch
    have ho := resume_sum p.b p.other p.reuseOther p.extraOther
    unfold batchPath otherPath batchTerms otherTerms
    omega)
  omega

end H32.BatchFields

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
  rw [price, BatchFields.sum]
  simp only [config, Envelope.sample, size, Nat.mul_add]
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
  unfold wins b
  rw [Envelope.forall_method]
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
    simp [price, BatchRetry.encoding, BatchRetry.initial, BatchRetry.write, config,
      Envelope.sample, Fields.merge, Fields.literal, Fields.emit, Protocols.marked,
      fresh, size, Nat.mul_add, Nat.min_eq_right (by decide : 2 ≤ (31 : Nat))]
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

/-! Two executions reaching the same goal after one mixed first attempt
and one successful repair. No claim that the repair is still applicable.
The first request is shared. Its complete receipt includes any status
vector and acknowledgements of items already committed. -/
namespace H32.PartialCost

open Tokens Fields

structure Repair where
  feedback : Nat
  reads : List Turn
  frame : Turn
  context : Nat

/-- One initially valid site that strict retry must resend, with its
success acknowledgement in the return half of the per-site marker. -/
structure Item where
  mark : Turn
  old : Nat
  new : Nat
  context : Nat

def item (x : Item) := emit x.mark [x.old, x.context, x.new, x.context]
def weight (x : Item) := size x.mark + x.old + x.new + 2*x.context
def extra (p : Repair) := p.feedback + fresh p.reads + size p.frame + 2*p.context

/-- Common corrected fields for failed sites exclude the distinguishing
context charged twice via Repair.context. The groups may be interleaved
on the wire: grouping changes no sums in this additive metric. -/
def path (request : Nat) (p : Repair) (resend : List Item) (fixed : List Turn) :=
  (request, p.feedback) :: (p.reads ++
    [merge (emit p.frame [p.context, p.context]) (resend.map item ++ fixed)])

private theorem merged (f : Turn) (xs : List Turn) :
    size (merge f xs) = size f + fresh xs := by
  induction xs with
  | nil => simp [size, merge, fresh]
  | cons x xs ih =>
    simp only [size, merge, fresh, List.map_cons, List.sum_cons] at ih ⊢
    omega

theorem total (r : Nat) (p : Repair) (xs : List Item) (ys : List Turn) :
    fresh (path r p xs ys) = r + fresh ys + extra p + (xs.map weight).sum := by
  have h (x : Item) : size (item x) = weight x := by
    simp [item, emit, size, weight]
    omega
  have paid : fresh (xs.map item) = (xs.map weight).sum := by
    simp [fresh, List.map_map, Function.comp_def, h]
  have one (x : Turn) : fresh [x] = size x := by simp [fresh]
  have step (x : Turn) (t : List Turn) : fresh (x::t) = size x + fresh t := rfl
  rw [path, step, fresh_append, one, merged, fresh_append, paid]
  simp only [emit, size, extra, List.sum_cons, List.sum_nil]
  omega

theorem cheaper (r : Nat) (p a : Repair) (xs : List Item) (ys : List Turn) :
    fresh (path r p [] ys) < fresh (path r a xs ys) ↔
      extra p < extra a + (xs.map weight).sum := by
  rw [total, total, List.map_nil, List.sum_nil]
  omega

/-- Exactly one rejection on a published batch. The number of equal-size
items resent by a full retry comes from the actual mask. -/
theorem one_failed (b live : BatchCommit.Snapshot) (req : BatchResolve.Request)
    (ok : (Partial.publish b live req).isSome)
    (one : (Partial.receipt b live req).count false = 1)
    (r : Nat) (p a : Repair) (x : Item) (y : Turn) :
    let k := (Partial.accepted b.doc req).length
    k + 1 = req.length ∧ (
      fresh (path r p [] [y]) < fresh (path r a (List.replicate k x) [y]) ↔
        extra p < extra a + k*(size x.mark + x.old + x.new + 2*x.context)) := by
  intro k
  simp only [Partial.receipt, if_pos ok] at one
  refine ⟨?_, ?_⟩
  · rw [← one]
    exact (Partial.counts b.doc 0 req).2.2
  rw [cheaper, List.map_replicate, List.sum_replicate_nat]
  rfl

/-- When no retry is needed only the extra status tokens
remain, assuming identical requests and otherwise identical replies. -/
theorem all_ok (t : Turn) (status : Nat) :
    fresh [(t.1, t.2 + status)] = fresh [t] + status := by
  simp [fresh, size, Nat.add_assoc]

/-- One survivor, one repair. An extra read can flip the ranking. -/
theorem flip :
    let a : Repair := ⟨2, [], (3,1), 0⟩
    let p : Repair := ⟨5, [], (3,1), 0⟩
    let x : Item := ⟨(1,1), 3, 4, 0⟩
    let bill := fun q xs => fresh (path 21 q xs [(7,1)])
    bill a [x] = 44 ∧ bill p [] = 38 ∧
      bill {p with reads := [(1,5)]} [] = 44 ∧
      bill {p with reads := [(1,6)]} [] = 45 := by decide

end H32.PartialCost
