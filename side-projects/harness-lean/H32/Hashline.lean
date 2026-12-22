import H32.LongRun
import H32.Optimal

/-! H32.26. Which guarantees and costs are local to a row? The proofs
keep the single-row command unchanged. Range deletion is an explicit
extension. All examples use supplied field widths. -/

namespace H32.RowLocal

open Locator Edit BatchCommit Flow

/-- Ideal identity tags on complete rows, checked at write time. -/
theorem attempt (s : Snapshot) (i old v : Nat) :
    execute s (.row i old v) =
      if s.doc[i]? = some old then some ⟨s.rev+1,s.doc.set i v⟩ else none := by
  by_cases h : s.doc[i]? = some old <;> simp [execute, write, put, row, h]

/-- The list can include unrelated writes, acknowledgements with no effect,
and external changes. Each step must preserve the observed coordinate. -/
def Preserves (i : Nat) (f : Snapshot → Snapshot) := ∀ s, (f s).doc[i]? = s.doc[i]?

theorem independent {j i : Nat} (apart : j ≠ i) (tag value : Nat) :
    Preserves i (fun s => after s (.row j tag value)) := by
  intro s
  by_cases h : s.doc[j]? = some tag <;> simp [after, attempt, h, List.getElem?_set, apart]

theorem chain (steps : List (Snapshot → Snapshot)) (s : Snapshot) (i old v : Nat)
    (seen : s.doc[i]? = some old) (safe : ∀ f ∈ steps, Preserves i f) :
    let t := steps.foldl (fun a f => f a) s
    t.doc[i]? = some old ∧ execute t (.row i old v) = some ⟨t.rev+1,t.doc.set i v⟩ := by
  induction steps generalizing s with
  | nil => simp [attempt, seen]
  | cons f fs ih =>
    exact ih (f s) ((safe f (by simp) s).trans seen)
      (fun g hg => safe g (List.mem_cons_of_mem _ hg))

theorem commute (s : Snapshot) (i j x y a b : Nat) (apart : i ≠ j)
    (one : s.doc[i]? = some x) (two : s.doc[j]? = some y) :
    execute (after s (.row i x a)) (.row j y b) =
      some ⟨s.rev+2,(s.doc.set j b).set i a⟩ ∧
    execute (after s (.row j y b)) (.row i x a) =
      some ⟨s.rev+2,(s.doc.set j b).set i a⟩ := by
  simp [after, attempt, one, two, List.getElem?_set, apart, Ne.symm apart, List.set_comm a b apart]

theorem duplicate (s : Snapshot) (i j old v : Nat) (apart : j ≠ i)
    (one : s.doc[i]? = some old) (two : s.doc[j]? = some old) :
    execute s (.row i old v) = some ⟨s.rev+1,s.doc.set i v⟩ ∧
    execute s (.claude ⟨[],old,v⟩) = none := by
  rw [attempt, if_pos one]
  simp [execute, reread_duplicate _ _ _ _ apart two one, write, put]

/-- Insert x just before the original occurrence. The same stale request
is scored against two distinct goals. Adjusting by the known displacement
uses the original tag without another Read. -/
theorem inserted (p t : Doc) (rev old v x : Nat) (changed : old ≠ v) :
    let s : Snapshot := ⟨rev,p ++ x :: old :: t⟩
    let stale : Event := ⟨s,.row p.length old v⟩
    let moved : Event := ⟨s,.row (p.length+1) old v⟩
    judge (p ++ v :: old :: t) stale = (if x = old then .correct else .rejected) ∧
    judge (p ++ x :: v :: t) stale = (if x = old then .wrong else .rejected) ∧
    judge (p ++ x :: v :: t) moved = .correct := by
  by_cases eq : x = old <;>
    simp [judge, Event.ack, Event.result, reply, Reply.toolError, after, attempt, eq,
      List.set_append, Nat.add_sub_cancel_left, changed, Ne.symm changed]

/-- Inserting a twin before or after the original gives the same full
snapshot. No decision based on that Read alone can recover its origin. -/
theorem lost_origin (p t : Doc) (rev old v : Nat) (changed : old ≠ v) :
    let s : Snapshot := ⟨rev,p ++ old :: old :: t⟩
    let goal := fun (before : Bool) => if before then p ++ old :: v :: t else p ++ v :: old :: t
    ¬ Information.Sufficient (fun _ : Bool => True)
      (fun b q => Information.achieves (fun _ => goal b) s q) (fun _ => s) := by
  intro s goal
  apply Information.conflict _ _ _ (a := true) (b := false) trivial trivial rfl
  intro q a b
  have bad : goal true = goal false := a.2.symm.trans b.2
  simp [goal, changed] at bad

def plan (a : Nat × Nat) := quiet fun v _ => .row a.1 (v.doc[a.1]?.getD 0) a.2
def update (s : Snapshot) (a : Nat × Nat) : Snapshot := ⟨s.rev+1,s.doc.set a.1 a.2⟩

/-- Every request extracts the old value from the same initial view. -/
theorem disjoint (xs : List (Nat × Nat)) (s : Snapshot) (cache : Option Snapshot) (prev : Option Reply)
    (apart : (xs.map Prod.fst).Nodup)
    (seen : ∀ a ∈ xs, ∃ x, s.doc[a.1]? = some x ∧ (cache.getD s).doc[a.1]? = some x) :
    let t := Flow.run keep s cache prev (xs.map plan)
    t.reads.length = (if cache.isSome || xs.isEmpty then 0 else 1) ∧
    t.errors = 0 ∧ t.final = xs.foldl update s := by
  induction xs generalizing s cache prev with
  | nil => simp [Flow.run, Trace.errors]
  | cons a xs ih =>
    obtain ⟨ne,rest⟩ := List.nodup_cons.mp (List.map_cons ▸ apart)
    obtain ⟨x,h,g⟩ := seen a (by simp)
    have next := ih (update s a) (some (cache.getD s)) (some (reply s (.row a.1 x a.2))) rest (by
      intro b hb
      have diff : a.1 ≠ b.1 := fun e => ne (e.symm ▸ List.mem_map_of_mem hb)
      obtain ⟨y,j,k⟩ := seen b (List.mem_cons_of_mem _ hb)
      exact ⟨y, by simp [update, List.getElem?_set, diff, j], k⟩)
    simp only [List.map_cons,Flow.run,plan,quiet,id,Event.ack,Event.result,keep,after,g,
      Option.getD_some,attempt,h,if_true,Trace.errors,List.countP_cons,reply,Reply.toolError,
      List.foldl_cons,update] at next ⊢
    cases cache <;> simpa using next

theorem first_only (xs : List (Nat × Nat)) (s : Snapshot)
    (apart : (xs.map Prod.fst).Nodup) (fits : ∀ a ∈ xs, a.1 < s.doc.length) :
    let t := start keep s (xs.map plan)
    t.reads.length = (if xs.isEmpty then 0 else 1) ∧ t.errors = 0 ∧ t.final = xs.foldl update s := by
  apply disjoint xs s none none apart
  intro a ha
  have h := List.getElem?_eq_getElem (fits a ha)
  exact ⟨_,h,h⟩

end H32.RowLocal

namespace H32.RowSelection

open Locator

private theorem hits (n a j : Nat) (ctx : Doc) :
    j ∈ candidates (List.replicate n a) ctx 0 a ↔
    j < n ∧ ctx.length ≤ j ∧ List.replicate ctx.length a = ctx := by
  rw [candidate_iff, List.getElem?_replicate]
  by_cases h : j < n
  · by_cases k : ctx.length ≤ j
    · simp [h, k, List.take_replicate, List.drop_replicate, Nat.min_eq_left (Nat.le_of_lt h),
        show j - (j - ctx.length) = ctx.length by omega]
    · simp [k]
  · simp [h]

/-- In n identical rows, the first exact hunk from zero needs the entire
prefix. No leading context makes an interior target unique. -/
theorem repeats (n a i : Nat) (ctx : Doc) (inside : i < n) :
    let x := List.replicate n a
    row id x i a = some i ∧
    (first x ctx 0 a = some i ↔ ctx = List.replicate i a) ∧
    (unique x ctx a = some i ↔ ctx = List.replicate i a ∧ i+1 = n) := by
  have locate : first (List.replicate n a) ctx 0 a = some i ↔ ctx = List.replicate i a := by
    rw [first_iff, hits]
    constructor
    · rintro ⟨⟨_,le,same⟩, least⟩
      have ge := least ctx.length ((hits ..).mpr ⟨Nat.lt_of_le_of_lt le inside, (Nat.le_refl _), same⟩)
      rwa [← Nat.le_antisymm le ge, eq_comm]
    · rintro rfl
      refine ⟨by simp [inside], fun j hj => ?_⟩
      simpa using ((hits ..).mp hj).2.1
  refine ⟨(row_valid ..).mpr ⟨a,List.getElem?_replicate_of_lt inside,rfl⟩, locate, ?_⟩
  constructor
  · intro h
    have eq := locate.mp (unique_implies_first h)
    refine ⟨eq, ?_⟩
    have last := ((unique_iff ..).mp h).2
    by_cases atEnd : i+1 = n
    · exact atEnd
    have := last (i+1) ((hits ..).mpr (by rw [eq]; simp; omega))
    omega
  · rintro ⟨rfl,last⟩
    rw [unique_iff, hits]
    refine ⟨by simp [inside], fun j hj => ?_⟩
    have bounds := (hits ..).mp hj
    simp only [List.length_replicate] at bounds
    omega

/-- A view with a single returned row suffices at an arbitrary known
index, irrespective of the unobserved file size. -/
theorem one_row (S : BatchCommit.Snapshot → Prop) (i v : Nat) (ok : Continuation.Changes S i v) :
    Continuation.Safe S (fun s => s.doc[i]?) i v (fun tag => .row i tag v) :=
  (Continuation.row_iff ok).mpr (fun _ _ _ _ eq => eq)

end H32.RowSelection

/-! Range deletion is a separate protocol, outside Edit.Command. Positions
are zero-based. The two endpoint tags belong to rows lo and hi-1. -/
namespace H32.HashRange

open Locator (Doc)

inductive Scope where
  | ends | all
  deriving DecidableEq, Repr

def labels (s : Scope) (tag : Nat → Nat) (xs : Doc) : Doc :=
  match s with
  | .ends => (xs.take 1 ++ xs.reverse.take 1).map tag
  | .all => xs.map tag

/-- The caller supplies tags and bounds only. The current file is private. -/
def erase (s : Scope) (tag : Nat → Nat) (x : Doc) (lo hi : Nat) (expected : Doc) :=
  if lo < hi ∧ hi ≤ x.length ∧ labels s tag ((x.drop lo).take (hi-lo)) = expected
  then some (x.take lo ++ x.drop hi) else none

theorem unchanged (s : Scope) (tag : Nat → Nat) (left old right : Doc)
    (h : 0 < old.length) :
    erase s tag (left ++ old ++ right) left.length (left.length + old.length)
      (labels s tag old) = some (left ++ right) := by
  simp [erase, List.append_assoc, h, Nat.add_sub_cancel_left, ← List.drop_drop]

/-- With collision-free tags, checking every row accepts and rejects
exactly as positional deletion with the old text, even for short files. -/
theorem full_exact (tag : Nat → Nat) (inj : ∀ a b, tag a = tag b → a = b)
    (x old : Doc) (lo : Nat) (h : 0 < old.length) :
    erase .all tag x lo (lo + old.length) (labels .all tag old) =
      Splice.apply? x ⟨lo,old,[]⟩ := by
  simp only [erase, labels, Splice.apply?, Nat.add_sub_cancel_left,
    List.map_inj_right inj, List.append_nil, List.drop_drop]
  by_cases eq : (x.drop lo).take old.length = old
  · have len := congrArg List.length eq
    simp only [List.length_take, List.length_drop] at len
    simp [eq, show lo + old.length ≤ x.length by omega, show lo ≤ x.length by omega, h]
  · simp [eq]

/-- All three protocols delete exactly rows 1 through 64. -/
theorem long_delete :
    let old := List.range' 1 64
    let x := [0] ++ old ++ [65]
    erase .ends id x 1 65 [1,64] = some [0,65] ∧
    erase .all id x 1 65 old = some [0,65] ∧
    Splice.apply? x ⟨1,old,[]⟩ = some [0,65] := by
  decide +kernel

/-- A changed interior row is silently removed despite ideal endpoint tags. -/
theorem hidden_change :
    let old := [1,2,3]
    let x := [0,1,99,3,4]
    erase .ends id x 1 4 (labels .ends id old) = some [0,4] ∧
    erase .all id x 1 4 (labels .all id old) = none ∧
    Splice.apply? x ⟨1,old,[]⟩ = none := by
  decide +kernel

/-- Even the all-row check needs the injectivity premise in full_exact. -/
theorem collision :
    let old := [1,2,3]
    let x := [0,1,12,3,4]
    let tag := fun k : Nat => k % 10
    erase .all tag x 1 4 (labels .all tag old) = some [0,4] ∧
    Splice.apply? x ⟨1,old,[]⟩ = none := by
  decide +kernel

def tagCount (s : Scope) (n : Nat) := match s with
  | .ends => 2
  | .all => n

theorem label_count (s : Scope) (tag : Nat → Nat) (old : Doc) (h : 0 < old.length) :
    (labels s tag old).length = tagCount s old.length := by
  cases s <;> simp [labels, tagCount] <;> omega

/-- Additive fresh tokens for one Read and one successful deletion.
The common Read size and acknowledgement cancel. Each frame includes
its own addressing syntax. Extra Read tokens cover all returned labels. -/
def bill (read extra frame payload ack : Nat) :=
  Tokens.fresh [(0,read+extra),(frame+payload,ack)]

theorem threshold (s : Scope) (tag : Nat → Nat) (old : Doc) (h : 0 < old.length)
    (read extra hashFrame exactFrame perTag oldTokens ack : Nat) :
    let hashed := bill read extra hashFrame ((labels s tag old).length * perTag) ack
    let exact := bill read 0 exactFrame oldTokens ack
    let overhead := extra + hashFrame + tagCount s old.length * perTag
    (hashed < exact ↔ overhead < exactFrame + oldTokens) ∧
    (hashed = exact ↔ overhead = exactFrame + oldTokens) := by
  simp only [bill, Tokens.fresh, Tokens.size, List.map_cons, List.map_nil, List.sum_cons,
    List.sum_nil, label_count s tag old h]
  omega

/-- 64 rows at 10 tokens each, labels cost two each on Read and on
submission. Subtract the common plain Read from all three. -/
theorem prices :
    bill 0 0 10 (64*10) 2 = 652 ∧
    bill 0 (64*2) 10 (tagCount .ends 64 * 2) 2 = 144 ∧
    bill 0 (64*2) 10 (tagCount .all 64 * 2) 2 = 268 := by decide

end H32.HashRange

namespace H32.Cascade
open Flow Edit LongLoop
open BatchCommit (Snapshot)

/-- A successful edit made the first two rows identical. The task is to
put 9 in the second row, then increment *that same row* n times. -/
def src : Snapshot := ⟨1,[2,2,3]⟩
theorem reachable : execute LongRisk.initial (LongRisk.setup src.doc) = some src := by decide

inductive Route where
  | bare | contextual | row
  deriving DecidableEq

def mark (m : Route) : Plan := fun v _ =>
  LongRisk.build (if m = .row then .row else .codex) (m = .contextual) v

/-- Search follows the unique marker produced by the last edit. No intent
check compares its position with the original target, even on a new Read. -/
def follow (m : Route) : Plan := fun v _ =>
  let a := v.doc[0]?.getD 0
  let b := v.doc[1]?.getD 0
  let x := max a b
  if m = .row then .row 1 b (b+1) else .codex [⟨[],x,x+1⟩]

def image (m : Route) (n : Nat) : Snapshot :=
  ⟨2+n, if m = .bare then [9+n,2,3] else [2,9+n,3]⟩

theorem marked (m : Route) : execute src (mark m src none) = some (image m 0) := by
  cases m <;> decide

theorem unique_marker (m : Route) (n : Nat) :
    Locator.candidates (image m n).doc [] 0 (9+n) = [if m = .bare then 0 else 1] := by
  have h : 2 ≠ 9+n := by omega
  have g : 3 ≠ 9+n := by omega
  cases m <;> simp [Locator.candidates, image, List.range_succ, Locator.hit, h, g]

theorem advanced (m : Route) (n : Nat) (a : Option Reply) :
    execute (image m n) (follow m (image m n) a) = some (image m (n+1)) := by
  have uniq := unique_marker m n
  have le : 2 ≤ 9+n := by omega
  cases m <;> simp [image] at uniq <;>
    simp [image, follow, Nat.max_eq_right le, Nat.max_eq_left le, execute, write, patch, Locator.put,
      Locator.row, Locator.first, uniq, Nat.add_assoc]

private theorem tick (s t : Snapshot) (p : Plan) (fs : List Round) (a : Option Reply)
    (hit : execute s (p s a) = some t) :
    counts (run always s none a (quiet p :: fs)) =
      add 1 0 (counts (run always t none (some (reply s (p s a))) fs)) := by
  simp [run, counts, Trace.errors, add, List.countP_cons, Event.result, Event.ack, quiet,
    always, after, hit, reply, Reply.toolError]

private theorem tail (m : Route) (n k : Nat) (a : Option Reply) :
    counts (run always (image m k) none a ((List.replicate n (follow m)).map quiet)) =
      (n,n,0,image m (k+n)) := by
  induction n generalizing k a with
  | zero => rfl
  | succ n ih =>
    rw [List.replicate_succ, List.map_cons, tick _ _ _ _ _ (advanced m k a), ih]
    simp [add, Nat.add_assoc, Nat.add_comm, Nat.add_left_comm]

def path (m : Route) (n : Nat) (p : Policy) :=
  start p src ((mark m :: List.replicate n (follow m)).map quiet)

/-- Every prefix is accepted. Re-reading before each call or faithfully
replaying the local edits produces exactly the same file and error count. -/
theorem cascade (m : Route) (n : Nat) :
    counts (path m n always) = (n+1,n+1,0,image m n) ∧
    counts (path m n replay) = (n+1,1,0,image m n) := by
  have full : counts (path m n always) = (n+1,n+1,0,image m n) := by
    rw [path, start, List.map_cons, tick _ _ _ _ _ (marked m), tail]
    simp [add]
  refine ⟨full, ?_⟩
  rw [path, equivalent]
  simp only [path, counts, Trace.errors, Prod.mk.injEq] at full ⊢
  exact ⟨full.1, rfl, full.2.2⟩

theorem correct_iff (m : Route) (n : Nat) :
    (path m n replay).final.doc = [2,9+n,3] ↔ m ≠ .bare := by
  have eq := congrArg (fun t => t.2.2.2) (cascade m n).2
  change (path m n replay).final = image m n at eq
  have h : 9+n ≠ 2 := by omega
  cases m <;> simp [eq, image, h]

open LongPrice

def swapBack : Plan := fun v _ =>
  let x := v.doc[0]?.getD 0
  .codex [⟨[],x,2⟩,⟨[],2,x⟩]

def audit (n : Nat) := start always (path .bare n replay).final [quiet swapBack]

/-- Restores the final text only. A verification read and a two-hunk command
add 100+72 tokens, and the revision is one ahead of the correct path. -/
theorem repaired (n : Nat) :
    counts (audit n) = (1,1,0,⟨2+n+1,[2,9+n,3]⟩) ∧
    sendRate (swapBack (image .bare n) none) false = 72 ∧ sampleCost .codex (audit n) = 172 := by
  have eq := congrArg (fun t => t.2.2.2) (cascade .bare n).2
  change (path .bare n replay).final = image .bare n at eq
  have uniq := unique_marker .bare n
  simp [image] at uniq
  have hit : execute (image .bare n) (swapBack (image .bare n) none) =
      some ⟨2+n+1,[2,9+n,3]⟩ := by
    simp [swapBack, image, execute, write, patch, Locator.first, uniq,
      show Locator.candidates [9+n,2,3] [] 1 2 = [1] by
        simp [Locator.candidates, List.range_succ, Locator.hit]]
  rw [audit, eq, start, tick _ _ _ _ _ hit]
  refine ⟨rfl,rfl,?_⟩
  simp only [sampleCost, bill, run, List.map_cons, List.sum_cons, quiet, id, Option.getD_none,
    Event.ack, Reply.toolError, reply, hit]
  rfl

private def fees (t : Trace) := (t.log.map fun e => sendRate e.request e.ack.toolError).sum

private theorem more (m : Route) (n k : Nat) (a : Option Reply) :
    fees (run always (image m k) none a ((List.replicate n (follow m)).map quiet)) =
      n * (if m = .row then 28 else 48) := by
  induction n generalizing k a with
  | zero => simp [fees,run]
  | succ n ih =>
    simp only [List.replicate_succ, List.map_cons, run, fees, List.sum_cons, quiet, id,
      Option.getD_none, Event.result, after, always, Event.ack, reply, Reply.toolError, advanced,
      Option.getD_some, Nat.succ_mul, Nat.add_comm (n * _)]
    simp only [fees, Event.ack, reply, Reply.toolError] at ih
    rw [ih]
    cases m <;> rfl

theorem total (n : Nat) :
    sampleCost .codex (path .bare n replay) + sampleCost .codex (audit n) = 320 + n*48 ∧
    sampleCost .codex (path .contextual n replay) = 158 + n*48 ∧
    sampleCost .row (path .row n replay) = 188 + n*28 := by
  rw [(repaired n).2.2]
  have step := more
  simp only [fees, Event.ack, reply, Reply.toolError] at step
  simp only [path, equivalent]
  simp only [sampleCost, bill, start, List.map_cons, run, List.sum_cons,
    quiet, id, Option.getD_none, Event.result, after, always, Event.ack, reply, Reply.toolError,
    marked, Option.getD_some, step]
  change 100 + (48 + n*48) + 172 = _ ∧ 100 + (58 + n*48) = _ ∧ 160 + (28 + n*28) = _
  omega

theorem threshold (n : Nat) :
    sampleCost .codex (path .bare n replay) + sampleCost .codex (audit n) =
      sampleCost .codex (path .contextual n replay) + 162 ∧
    (sampleCost .row (path .row n replay) < sampleCost .codex (path .contextual n replay)
      ↔ 2 ≤ n) := by
  rw [(total n).1, (total n).2.1, (total n).2.2]
  omega

end H32.Cascade

/-! Compare completed paths. Rows use one command per site.
Patches and batches may share a frame when the goal permits packing.
Field widths are independent of matching, never inferred from atom IDs. -/
namespace H32.RowPrice

open LongLoop LongPrice

/-- old and new are the changed fragments. The two line-oriented families
also transmit the retained part of this line. Each quote takes its own
required context u. d is the total additional read and recovery bill. -/
def quote (m : Kind) (o v e u sites calls d : Nat) :=
  match m with
  | .claude => d + sites * (12 + o + v + 2*u)
  | .codex => d + calls*24 + sites * (4 + o + v + 2*e + u)
  | .row | .snapshot => d + sites * (18 + v + e)
  | .batch => d + calls*31 + sites * (2 + o + v + 2*u)

/-- Cross-check the four formats against the shared field encoders.
One ordinary read is common to all. Site count k+1 is positive.
For a partial batch the per-item receipt includes its status bit. -/
theorem encoded (o v e u k d : Nat) :
    let t : Fields.Task := ⟨(0,0),(10,2),o,v,e,u⟩
    Tokens.fresh (Fields.claude t k) = quote .claude o v e u (k+1) (k+1) 0 ∧
    (k+1)*Tokens.fresh (Fields.anchored t (10,2) (4,2) 0 0) + d =
      quote .row o v e u (k+1) (k+1) d ∧
    Tokens.fresh (Fields.patch t (22,2) (4,0) u k) = quote .codex o v e u (k+1) 1 0 ∧
    Tokens.fresh (Fields.batch t (29,2) 6 k [] (Fields.literal t (1,1) u)) =
      quote .batch o v e u (k+1) 1 6 := by
  simp only [Fields.claude, Fields.separate_sum, Fields.anchored, Fields.patch, Fields.batch_sum,
    Fields.site, Fields.literal, Fields.emit, Tokens.size, List.sum_cons, List.sum_nil, quote,
    Nat.mul_add, Nat.mul_zero, Nat.mul_one, Nat.zero_add, Nat.one_mul, Nat.mul_left_comm (k+1) 2]
  omega

/-- On whole-row requests the same prices also come directly from
the executable event tariff. The request is priced, not assumed valid. -/
theorem exchange (m : Kind) (o v u : Nat) :
    let width := fun i : Nat => if i = 0 then o else if i = 1 then v else u
    let q : Edit.Command := match m with
      | .claude => .claude ⟨[2],0,1⟩
      | .codex => .codex [⟨[2],0,1⟩]
      | .row => .row 1 0 1
      | .snapshot => .snapshot [2,0] 1 1
      | .batch => .batch ⟨0,[2,0]⟩ [([2,0],[2,1])]
    attempt exampleTariff width q false = quote m o v 0 u 1 1 0 := by
  cases m <;> simp [attempt, fields, exampleTariff, Tokens.size, quote, Nat.two_mul,
    Nat.add_assoc, Nat.add_comm, Nat.add_left_comm] <;> omega

/-- No equality of read counts, retry costs or required contexts is needed.
The new fragment cancels from every comparison. -/
theorem regions (o v e u c b n p q h x y z : Nat) :
    let H := quote .row o v e 0 n n h
    (H < quote .claude o v e u n n x ↔ h + n*(6+e) < x + n*(o+2*u)) ∧
    (H < quote .codex o v e c n p y ↔ h + 14*n < y + 24*p + n*(o+e+c)) ∧
    (H < quote .batch o v e b n q z ↔ h + n*(16+e) < z + 31*q + n*(o+2*b)) := by
  simp only [quote, Nat.mul_add, Nat.mul_left_comm n 2, Nat.mul_comm n 18, Nat.mul_comm n 12,
    Nat.mul_comm n 4, Nat.mul_comm n 2, Nat.mul_comm n 6, Nat.mul_comm n 16,
    Nat.mul_comm p 24, Nat.mul_comm q 31]
  omega

/-- The caller reads L tagged rows in total (repeats included). Label
price r; same base read volume. No division by a nonpositive margin. -/
theorem threshold (o v e u n L r : Nat) :
    quote .row o v e 0 n n (L*r) < quote .claude o v e u n n 0 ↔
    6+e < o+2*u ∧ L*r / (o+2*u-(6+e)) < n := by
  rw [(regions o v e u 0 0 n n n (L*r) 0 0 0).1, Nat.zero_add, Thresholds.crossing]

/-- For a saving of at least half, include the whole read and recovery
bill on each side. A shared read does not cancel at this ratio. -/
theorem half (o v e u n h x : Nat) :
    2 * quote .row o v e 0 n n h ≤ quote .claude o v e u n n x ↔
    2*h + n*(24+v+2*e) ≤ x + n*(o+2*u) := by
  simp only [quote, Nat.mul_add, Nat.mul_left_comm n 2, Nat.mul_comm n 18, Nat.mul_comm n 12,
    Nat.mul_comm n 24]
  omega

/-- When the fragment is independently addressable, replacing it or
rewriting the entire containing line gives the same postimage. -/
theorem fragment (l old new r : Splice.Text) :
    let before := l ++ old ++ r
    let target := l ++ new ++ r
    Splice.apply? before ⟨l.length,old,new⟩ = some target ∧
    Splice.apply? before ⟨0,before,target⟩ = some target := by
  intro before target
  exact ⟨Splice.replace .., by simpa using Splice.replace [] before target []⟩

/-- A local read and an entire-file read can reverse the comparison.
Ten changes, 20 tokens removed per site, no distinguishing context.
The full common file-read cost cancels on each side of each comparison. -/
theorem windows (v : Nat) :
    let base := quote .claude 20 v 0 0 10 10 0
    quote .row 20 v 0 0 10 10 (10*2) < base ∧
      base < quote .row 20 v 0 0 10 10 (10000*2) := by
  simp [quote, Nat.mul_add]
  omega

/-- Minimum number of edits per single read, for an extra 60 label tokens.
The last two cases are no-win regions, even with free labels. -/
theorem reuse (n v : Nat) :
    let cheaper := fun o e u d => quote .row o v e 0 n n d < quote .claude o v e u n n 0
    (cheaper 10 0 0 60 ↔ 16 ≤ n) ∧ (cheaper 20 0 0 60 ↔ 5 ≤ n) ∧
    (cheaper 30 0 0 60 ↔ 3 ≤ n) ∧ (cheaper 50 0 0 60 ↔ 2 ≤ n) ∧
    (cheaper 100 0 0 60 ↔ 1 ≤ n) ∧ (cheaper 10 0 30 60 ↔ 1 ≤ n) ∧
    ¬cheaper 5 0 0 0 ∧ ¬cheaper 10 4 0 0 := by
  simp only [quote, Nat.mul_add, Nat.mul_zero, Nat.mul_comm n 18, Nat.mul_comm n 12,
    Nat.mul_comm n 10, Nat.mul_comm n 20, Nat.mul_comm n 30, Nat.mul_comm n 50, Nat.mul_comm n 100,
    Nat.mul_comm n 4, Nat.mul_comm n 5, Nat.mul_left_comm n 2, Nat.mul_comm n 2]
  omega

def line (o v e u n s : Nat) :=
  let price := fun m d => 100*s + quote m o v e u n n (s*d)
  (price .claude 0, price .codex 0, price .row 60, price .batch 6)

theorem examples :
    line 5 5 0 0 1 0 = (22,38,23,43) ∧
    line 10 10 0 0 1 0 = (32,48,28,53) ∧
    line 30 30 0 0 1 0 = (72,88,48,93) ∧
    line 100 100 0 0 1 0 = (212,228,118,233) ∧
    line 100 10 0 50 1 0 = (222,188,28,243) ∧
    line 100 10 0 0 1 0 = (122,138,28,143) ∧
    line 500 20 0 100 1 0 = (732,648,38,753) ∧
    line 1 1 200 0 1 0 = (14,430,219,35) := by decide

theorem timeline :
    line 10 10 0 0 100 1 = (3300,4900,2960,5406) ∧
    line 30 30 0 0 100 1 = (7300,8900,4960,9406) ∧
    line 80 80 0 0 100 1 = (17300,18900,9960,19406) ∧
    line 10 10 0 20 100 1 = (7300,6900,2960,9406) ∧
    line 10 10 0 0 100 100 = (13200,14800,18800,15900) := by decide

/-- The 12-site workload is actually executed by LongLoop.sweep_images,
sweep_packed and LongPrice.sweep_cost. Reprice the same edits at two widths. -/
theorem independent :
    let cost := fun o m calls d => 100 + quote m o 10 0 0 12 calls d
    let compare := fun o =>
      (cost o .claude 12 0, cost o .codex 1 0, cost o .row 12 60, cost o .batch 1 6)
    compare 10 = (484,412,496,401) ∧ compare 30 = (724,652,496,641) := by decide

end H32.RowPrice
