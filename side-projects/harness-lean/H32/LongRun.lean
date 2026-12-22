import H32.Flow
import H32.Tokens

namespace H32.LongLoop

open Flow Edit
open BatchCommit (Snapshot)

inductive Kind where
  | claude | codex | row | snapshot | batch
  deriving Repr, DecidableEq

/-- One visible row. Each command increments the value it *saw*, not the
private current value. The exact hunk needs no context on this task. -/
def state (k : Nat) : Snapshot := ⟨k,[k]⟩
def request (m : Kind) (v : Snapshot) : Command :=
  let k := v.doc.headD 0
  match m with
  | .claude => .claude ⟨[],k,k+1⟩
  | .codex => .codex [⟨[],k,k+1⟩]
  | .row => .row 0 k (k+1)
  | .snapshot => .snapshot v.doc 0 (k+1)
  | .batch => .batch v [([k],[k+1])]

def inc (m : Kind) : Plan := fun v _ => request m v
def stages (m : Kind) (n : Nat) := List.replicate n (quiet (inc m))
def counts (t : Trace) := (t.log.length, t.reads.length, t.errors, t.final)

theorem step (m : Kind) (k seen : Nat) :
    execute (state k) (request m (state seen)) =
      if k = seen then some (state (k+1)) else none := by
  have find (k : Nat) : Locator.candidates [k] [] 0 seen = if k = seen then [0] else [] := by
    by_cases h : k = seen <;> simp [Locator.candidates, List.range_succ, Locator.hit, h]
  have prepare : BatchResolve.prepare [seen] [([seen],[seen+1])] = some [seen+1] := by
    simp [BatchResolve.prepare, BatchResolve.resolve, BatchResolve.hits, List.range_succ,
      Splice.run, Splice.plan, Splice.apply?]
  cases m with
  | batch =>
    change Partial.publish (state seen) (state k) [([seen],[seen+1])] = _
    rw [(Partial.strict _ _ _ (by simp [state, prepare])).2]
    by_cases eq : k = seen <;> simp [state, prepare, eq, BatchCommit.publish]
  | _ =>
    by_cases eq : k = seen <;>
      simp [state, request, execute, write, patch, Locator.put, Locator.row, Locator.snapshot,
        Locator.position, Locator.first, Locator.unique, find, eq, eq_comm (a := seen) (b := k)]

def ack (m : Kind) (k seen : Nat) := reply (state k) (request m (state seen))

theorem success (m : Kind) (k : Nat) :
    (ack m k k).toolError = false := by simp [ack, Reply.toolError, reply, step]

theorem rejection (m : Kind) (k : Nat) :
    (ack m (k+1) k).toolError = true := by simp [ack, rejected, step]

def add (r e : Nat) (s : Nat × Nat × Nat × Snapshot) :=
  (s.1 + 1, s.2.1 + r, s.2.2.1 + e, s.2.2.2)

theorem fresh (m : Kind) (p : Policy) (k n : Nat) (a : Option Reply) :
    counts (run p (state k) none a (stages m (n+1))) =
    add 1 0 (counts (run p (state (k+1))
      (p (state k) (request m (state k)) (ack m k k)) (some (ack m k k)) (stages m n))) := by
  simp [stages, List.replicate_succ, run, counts, Trace.errors, add, List.countP_cons,
    Event.result, Event.ack, quiet, inc, after, step, ack, reply, Reply.toolError]

theorem stale (m : Kind) (p : Policy) (k n : Nat) (a : Option Reply) :
    counts (run p (state (k+1)) (some (state k)) a (stages m (n+1))) =
    add 0 1 (counts (run p (state (k+1))
      (p (state k) (request m (state k)) (ack m (k+1) k)) (some (ack m (k+1) k)) (stages m n))) := by
  simp [stages, List.replicate_succ, run, counts, Trace.errors, add, List.countP_cons,
    Event.result, Event.ack, quiet, inc, after, step, ack, reply, Reply.toolError]

theorem rates (m : Kind) (k n : Nat) (a : Option Reply) :
    counts (run always (state k) none a (stages m n)) = (n,n,0,state (k+n)) ∧
    counts (run keep (state (k+1)) (some (state k)) a (stages m n)) = (n,0,n,state (k+1)) ∧
    counts (run onError (state k) none a (stages m (2*n+1))) =
      (2*n+1,n+1,n,state (k+n+1)) := by
  induction n generalizing k a with
  | zero => rw [fresh]; exact ⟨rfl,rfl,rfl⟩
  | succ n ih =>
    rw [Nat.mul_succ, show 2*n+2+1 = (2*n+1)+1+1 from rfl, fresh, stale, fresh]
    simp only [always, keep, onError, success, Bool.false_eq_true, ↓reduceIte, stale,
      rejection, (ih (k+1) (some (ack m k k))).1, (ih k (some (ack m (k+1) k))).2.1,
      (ih (k+1) (some (ack m (k+1) k))).2.2]
    simp [add, Nat.add_assoc, Nat.add_comm, Nat.add_left_comm]

/-- Compare actual calls, Reads including the first, rejected calls and final
snapshot. The fourth trace stops early in terms of achieved progress. -/
theorem increments (m : Kind) (n : Nat) :
    counts (start always (state 0) (stages m (n+1))) = (n+1,n+1,0,state (n+1)) ∧
    counts (start replay (state 0) (stages m (n+1))) = (n+1,1,0,state (n+1)) ∧
    counts (start onError (state 0) (stages m (2*n+1))) = (2*n+1,n+1,n,state (n+1)) ∧
    counts (start keep (state 0) (stages m (n+1))) = (n+1,1,n,state 1) := by
  have full := (rates m 0 (n+1) none).1
  have retry := (rates m 0 n none).2.2
  simp only [Nat.zero_add] at full retry
  refine ⟨full, ?_, retry, ?_⟩
  · have eq := equivalent (state 0) (List.replicate (n+1) (inc m))
    simp only [List.map_replicate, List.isEmpty_replicate, Nat.succ_ne_zero,
      decide_false, Bool.false_eq_true, ↓reduceIte] at eq
    rw [stages, eq]
    simp only [start, counts, Trace.errors, Prod.mk.injEq] at full ⊢
    exact ⟨full.1, rfl, full.2.2⟩
  · rw [start, fresh]
    simp only [keep, (rates m 0 n (some (ack m 0 0))).2.1]
    rfl

end H32.LongLoop

namespace H32.LongLoop

open Flow Edit
open BatchCommit (Snapshot)

/-- Each old line is unique. Edits preserve positions and never introduce
a later target. The plan takes the old token from the visible row only. -/
def clearAt (m : Kind) (i : Nat) : Plan := fun v _ =>
  let k := v.doc[i]?.getD 0
  match m with
  | .claude => .claude ⟨[],k,0⟩
  | .codex => .codex [⟨[],k,0⟩]
  | .row => .row i k 0
  | .snapshot => .snapshot v.doc i 0
  | .batch => .batch v [([k],[0])]

def sweep (m : Kind) (n : Nat) (p : Policy) :=
  start p ⟨0,List.range' 1 n⟩ (((List.range n).map (clearAt m)).map quiet)

theorem disjoint_twelve (m : Kind) :
    let done : Snapshot := ⟨12,List.replicate 12 0⟩
    let first : Snapshot := ⟨1,0 :: List.range' 2 11⟩
    counts (sweep m 12 keep) = (match m with
      | .snapshot | .batch => (12,1,11,first)
      | _ => (12,1,0,done)) ∧
    counts (sweep m 12 replay) = (12,1,0,done) := by
  cases m <;> decide +kernel

/-- Every intermediate image is scored, including the unchanged suffix
following a whole-snapshot rejection. -/
theorem sweep_images (m : Kind) :
    let goal := fun i : Nat => Snapshot.mk i (List.replicate i 0 ++ List.range' (i+1) (12-i))
    let all := (List.range' 1 12).map goal
    (sweep m 12 keep).log.map Event.result = (match m with
      | .snapshot | .batch => List.replicate 12 (goal 1)
      | _ => all) ∧
    (sweep m 12 replay).log.map Event.result = all := by
  cases m <;> decide +kernel

def packed (p : Plan) := start keep ⟨0,List.range' 1 12⟩ [quiet p]

/-- The same target can be achieved in one command when all twelve
independent changes are available together. -/
theorem sweep_packed :
    let b := packed fun v _ => .batch v (v.doc.map fun k => ([k],[0]))
    let c := packed fun v _ => .codex (v.doc.map fun k => ⟨[],k,0⟩)
    let done : Snapshot := ⟨1,List.replicate 12 0⟩
    counts b = (1,1,0,done) ∧ b.log.map Event.ack = [⟨true,List.replicate 12 true⟩] ∧
    counts c = (1,1,0,done) := by
  decide +kernel

end H32.LongLoop

namespace H32.LongRisk

open Flow Edit Locator BatchCommit

/-- The goal is to set *current row 2* to 9. Every setup starts from ABC.
For the last case two length-changing windows reproduce the original text. -/
def initial : Snapshot := ⟨0,[1,2,3]⟩
def setup (doc : Doc) : Command :=
  .batch initial (if doc = initial.doc then [([1],[1,2]), ([2,3],[3])] else [(initial.doc,doc)])

open H32.LongLoop (Kind)

def kinds : List Kind := [.claude, .codex, .row, .snapshot, .batch]

/-- Only the caller's view supplies operands. An optional one-row prefix
disambiguates all repeated targets in this particular corpus. -/
def build (m : Kind) (adapt : Bool) (v : Snapshot) : Command :=
  let old := v.doc[1]?.getD 0
  let ctx := if adapt && v.doc.count old > 1 then v.doc.take 1 else []
  match m with
  | .claude => .claude ⟨ctx,old,9⟩
  | .codex => .codex [⟨ctx,old,9⟩]
  | .row => .row 1 old 9
  | .snapshot => .snapshot v.doc 1 9
  | .batch => .batch v [(ctx ++ [old],ctx ++ [9])]

def trial (p : Policy) (adapt : Bool) (doc : Doc) (m : Kind) :=
  start p initial [quiet (fun _ _ => setup doc), quiet (fun v _ => build m adapt v)]

def verdicts (p : Policy) (adapt : Bool) (doc : Doc) :=
  kinds.flatMap fun m => ((trial p adapt doc m).log.drop 1).map (judge (doc.set 1 9))

def caseset : List Doc := [[4,2,3], [2,2,3], [1,2,2], [2,4,3], [1,4,3], [1,2,3]]

theorem reachable :
    caseset.map (fun d => execute initial (setup d)) =
      caseset.map (fun d => some (Snapshot.mk 1 d)) := by decide

open Verdict

/-- Columns in kinds order. No guessing: a wrong answer has a successful
tool receipt but a different resulting file. -/
theorem stale :
    caseset.map (verdicts keep false) =
      [[correct,correct,correct,rejected,rejected],
       [rejected,wrong,correct,rejected,rejected],
       [rejected,correct,correct,rejected,rejected],
       [wrong,wrong,rejected,rejected,rejected],
       [rejected,rejected,rejected,rejected,rejected],
       [correct,correct,correct,correct,rejected]] := by decide

theorem fresh_bare :
    verdicts always false [2,2,3] =
      [rejected,wrong,correct,correct,rejected] := by decide

/-- Both recovery paths rebuild the request. Only one pays for another read. -/
theorem rebuilt :
    caseset.all (fun d => kinds.all (fun m =>
      let a := trial always true d m
      let r := trial replay true d m
      a.log == r.log && a.errors == 0 && a.final.doc == d.set 1 9 &&
        a.readAt == [1,2] && r.readAt == [1])) = true := by decide

end H32.LongRisk

namespace H32.LongPrice

open Flow Edit LongLoop
open BatchCommit (Snapshot)

/-- Frame and per-item markers split request and normal reply. A rejection
replaces the normal reply with a diagnostic. Partial status bits are extra,
including on an all-false reply. Read tariffs include the request and labels. -/
structure Tariff where
  frame : Tokens.Turn
  mark : Tokens.Turn
  diagnostic : Nat
  status : Nat := 0

def fields (width : Nat → Nat) (q : Command) : Kind × Nat × Nat :=
  let text := fun xs : Locator.Doc => (xs.map width).sum
  let body := fun xs : BatchResolve.Request => (xs.map fun x => text x.1 + text x.2).sum
  match q with
  | .claude h => (.claude, 1, width h.old + width h.new + 2 * text h.ctx)
  | .codex hs => (.codex, hs.length, (hs.map fun h => width h.old + width h.new + text h.ctx).sum)
  | .row _ _ v => (.row, 1, width v)
  | .snapshot _ _ v => (.snapshot, 1, width v)
  | .strict _ xs | .batch _ xs => (.batch, xs.length, body xs)

def attempt (prices : Kind → Tariff) (width : Nat → Nat) (q : Command) (failed : Bool) :=
  let (m,n,payload) := fields width q
  let b := prices m
  let bits := match q with | .batch _ _ => n * b.status | _ => 0
  Tokens.size (b.frame.1 + n*b.mark.1 + payload,
    (if failed then b.diagnostic else b.frame.2 + n*b.mark.2) + bits)

/-- The same trace can be repriced. Each actual attempt (including repairs)
and each actual read appears exactly once. Wrong writes still cost tokens. -/
def bill (read : Snapshot → Nat) (send : Command → Bool → Nat) (t : Trace) :=
  (t.reads.map (fun r => read r.2)).sum +
    (t.log.map (fun e => send e.request e.ack.toolError)).sum

section Accounting

variable (send : Command → Bool → Nat) (R W F : Nat)

private theorem tally (xs : List Event)
    (uniform : ∀ e ∈ xs, send e.request e.ack.toolError = if e.ack.toolError then F else W) :
    (xs.map (fun e => send e.request e.ack.toolError)).sum + xs.countP (·.ack.toolError) * W =
      xs.length * W + xs.countP (·.ack.toolError) * F := by
  induction xs with
  | nil => simp
  | cons x xs ih =>
    specialize ih (fun e he => uniform e (List.mem_cons_of_mem _ he))
    simp only [List.map_cons, List.sum_cons, uniform x (by simp), List.countP_cons, List.length_cons]
    cases h : x.ack.toolError <;> simp [Nat.add_mul] <;> omega

theorem charge (t : Trace) (n s k : Nat) (goal : Snapshot)
    (done : counts t = (n+k,s,k,goal))
    (uniform : ∀ e ∈ t.log, send e.request e.ack.toolError = if e.ack.toolError then F else W) :
    bill (fun _ => R) send t = s*R + n*W + k*F := by
  have a := tally send W F t.log uniform
  simp only [counts, Prod.mk.injEq, Trace.errors] at done
  rw [done.1, done.2.2.1, Nat.add_mul] at a
  have reads : (t.reads.map (fun _ => R)).sum = s*R := by
    simp [List.map_const', done.2.1]
  rw [bill, reads]
  omega

private theorem generated (m : Kind) (p : Policy) (s : Snapshot) (v : Option Snapshot)
    (a : Option Reply) (n : Nat) :
    ∀ e ∈ (run p s v a (stages m n)).log, ∃ w, e.request = request m w := by
  induction n generalizing s v a with
  | zero => simp [stages,run]
  | succ n ih =>
    rw [stages, List.replicate_succ, run]
    simp only [List.mem_cons]
    rintro e (rfl|h)
    · exact ⟨_,rfl⟩
    · exact ih _ _ _ e h

/-- Arbitrary length, all methods. Only the three plans that attain the
same final snapshot are compared. A successful retry is one of n+1 writes. -/
theorem prices (m : Kind) (n : Nat)
    (flat : ∀ v f, send (request m v) f = if f then F else W) :
    let cost := fun p i => bill (fun _ => R) send (start p (state 0) (stages m i))
    cost always (n+1) = (n+1)*R + (n+1)*W ∧
    cost replay (n+1) = R + (n+1)*W ∧
    cost onError (2*n+1) = (n+1)*R + (n+1)*W + n*F := by
  have uniform (p : Policy) (i : Nat) :
      ∀ e ∈ (start p (state 0) (stages m i)).log,
        send e.request e.ack.toolError = if e.ack.toolError then F else W := by
    intro e h
    obtain ⟨v,hv⟩ := generated m p _ none none i e h
    rw [hv, flat]
  obtain ⟨a,b,c,_⟩ := increments m n
  rw [show 2*n+1 = n+1+n by omega] at c
  refine ⟨?_, ?_, ?_⟩
  · simpa using charge send R W F _ (n+1) _ 0 _ a (uniform always _)
  · simpa using charge send R W F _ (n+1) _ 0 _ b (uniform replay _)
  · rw [show 2*n+1 = n+1+n by omega]
    exact charge send R W F _ (n+1) _ n _ c (uniform onError _)

end Accounting

/-- An explicit, replaceable example. No rates of failure or frequencies
of reads are inferred from this tariff. -/
def exampleTariff : Kind → Tariff
  | .claude => ⟨(10,2),(0,0),6,0⟩
  | .codex => ⟨(22,2),(4,0),6,0⟩
  | .row | .snapshot => ⟨(10,2),(4,2),6,0⟩
  | .batch => ⟨(29,2),(1,0),6,1⟩

def readRate : Kind → Nat
  | .claude | .codex => 100
  | .row | .snapshot => 160
  | .batch => 106

def sendRate := attempt exampleTariff (fun _ => 10)
def sampleCost (m : Kind) := bill (fun _ => readRate m) sendRate

def W (m : Kind) := sendRate (request m (state 0)) false
def F (m : Kind) := sendRate (request m (state 0)) true

theorem example_prices (m : Kind) (n : Nat) :
    let cost := fun p i => sampleCost m (start p (state 0) (stages m i))
    cost always (n+1) = (n+1)*readRate m + (n+1)*W m ∧
    cost replay (n+1) = readRate m + (n+1)*W m ∧
    cost onError (2*n+1) = (n+1)*readRate m + (n+1)*W m + n*F m := by
  apply prices sendRate (readRate m) (W m) (F m) m n
  intro v f
  cases m <;> cases f <;> rfl

/-- For an accepted path with N completed single writes, s scheduled reads
(including the first) and k rejections, each followed by one extra read. -/
def ledger (R W F N s k : Nat) := (s+k)*R + N*W + k*F

theorem retry_threshold (R W F n k : Nat) :
    ledger R W F (n+1) 1 k < ledger R W F (n+1) (n+1) 0 ↔ k*(R+F) < n*R := by
  simp only [ledger, Nat.mul_add, Nat.add_mul, Nat.zero_mul, Nat.one_mul]
  omega

def hundred (m : Kind) (s k : Nat) := ledger (readRate m) (W m) (F m) 100 s k

theorem table :
    (LongRisk.kinds.map fun m =>
      (W m, F m, hundred m 100 0, hundred m 1 0, hundred m 1 99)) =
    [(32,36,13200,3300,16764), (48,52,14800,4900,19948),
     (28,30,18800,2960,21770), (28,30,18800,2960,21770),
     (53,57,15900,5406,21543)] := by decide

theorem thresholds (m : Kind) (k : Nat) :
    hundred m 1 k < hundred m 100 0 ↔ k ≤ (match m with
      | .claude => 72 | .codex => 65 | .row | .snapshot => 83 | .batch => 64) := by
  cases m <;> simp [hundred, ledger, readRate, W, F, sendRate, attempt, request, fields,
    Tokens.size, exampleTariff] <;> omega

theorem flips (s c h : Nat) :
    (hundred .row s 0 < hundred .claude s 0 ↔ s ≤ 6) ∧
    (hundred .row 1 h < hundred .claude 1 c ↔ 190*h < 340 + 136*c) ∧
    (hundred .row 1 h < hundred .claude 1 h ↔ h ≤ 6) := by
  change (s*160 + 100*28 + 0 < s*100 + 100*32 + 0 ↔ _) ∧
    ((1+h)*160 + 100*28 + h*30 < (1+c)*100 + 100*32 + c*36 ↔ _) ∧
    ((1+h)*160 + 100*28 + h*30 < (1+h)*100 + 100*32 + h*36 ↔ _)
  omega

/-- One unambiguous row per edit, same added prefix on both sides of
Claude, once per hunk for Codex. For the packed comparison no context
is needed, only one read, and the final text alone matters. -/
theorem grouping (u b : Nat) :
    (48 + u < 32 + 2*u ↔ 16 < u) ∧
    (106 + 31 + 22*b < 100 + 32*b ↔ 4 ≤ b) ∧
    (106 + 31 + 22*b < 100 + 24 + 24*b ↔ 7 ≤ b) := by omega

open LongRisk

/-- Start after the common setup. Reconstruct from the receipt or keep the
old ABC view. The stale patch needs a verification Read despite success. -/
def duplicatePath (m : Kind) (rebuild : Bool) : Trace :=
  let first := setup [2,2,3]
  let live := after initial first
  let view := if rebuild then reconstruct initial first (reply initial first) else initial
  let attempt := quiet (fun v _ => build m rebuild v)
  let repair := quiet (fun v _ =>
    match m with
    | .codex => if v.doc = [9,2,3] then .codex [⟨[],9,2⟩,⟨[],2,9⟩] else build m true v
    | _ => build m true v)
  let tail := if rebuild || m == .row then [] else [repair]
  run always live (some view) (some (reply initial first)) (attempt :: tail)

/-- Equal final text only. The two-hunk repair cannot undo exposure of
the wrong intermediate document, nor restore the same revision. -/
theorem duplicate_final :
    kinds.all (fun m =>
      let d := duplicatePath m true
      let t := duplicatePath m false
      d.final.doc == [2,9,3] && d.reads.isEmpty && d.errors == 0 &&
        t.final.doc == d.final.doc && t.readAt == (if m == .row then [] else [2])) = true ∧
    (kinds.map fun m => (duplicatePath m false).errors) = [1,0,0,1,1] ∧
    (duplicatePath .codex false).log.map Event.result =
      [⟨2,[9,2,3]⟩, ⟨3,[2,9,3]⟩] := by decide

theorem duplicate_cost :
    (kinds.map fun m => sampleCost m (duplicatePath m true)) = [52,58,28,28,73] ∧
    (kinds.map fun m => sampleCost m (duplicatePath m false)) = [188,220,28,218,236] := by decide

/-- Disjoint workload. The first five paths expose twelve successive
versions. The last two deliberately relax this to final-text equality. -/
theorem sweep_cost :
    (LongRisk.kinds.map fun m => sampleCost m (sweep m 12 replay)) =
      [484,676,496,496,742] ∧
    sampleCost .batch (packed fun v _ => .batch v (v.doc.map fun k => ([k],[0]))) = 401 ∧
    sampleCost .codex (packed fun v _ => .codex (v.doc.map fun k => ⟨[],k,0⟩)) = 412 := by
  decide +kernel

/-- The first receipt is mixed. On a stale base, even the corrected single
item is rejected, so the error-only policy needs a third call. -/
def partialPath (p : Policy) (retry : Bool) :=
  let initial : Snapshot := ⟨0,[1,2]⟩
  let a : Plan := fun v _ => .batch v [([1],[7,8]),([4],[9])]
  let b : Plan := fun v prev =>
    if prev.map Reply.items = some [true,false] then .batch v [([2],[9])] else .batch v []
  let c : Plan := fun v _ => .batch v [([2],[9])]
  start p initial ([quiet a,quiet b] ++ (if retry then [quiet c] else []))

theorem partial_cost :
    let report := fun t : Trace => (t.final,t.mixed,t.errors,t.readAt,sampleCost .batch t)
    let done : Snapshot := ⟨2,[7,8,9]⟩
    report (partialPath replay false) = (done,1,0,[1],244) ∧
    report (partialPath always false) = (done,1,0,[1,2],350) ∧
    report (partialPath onError true) = (done,1,1,[1,3],407) := by decide

end H32.LongPrice
