import H32.Batch
import H32.BatchCost

/-! Partial admission on the same snapshot, in request order. A mask
describes private preparation only. All surviving edits share one publish. -/
namespace H32.Partial

open BatchResolve Splice
open BatchCommit (Snapshot)

def next? (doc : Text) (cursor : Nat) (old : Text) : Option Nat :=
  match hits doc old with
  | [i] => if cursor ≤ i then some (i + old.length) else none
  | _ => none

def mask (doc : Text) (cursor : Nat) : Request → List Bool
  | [] => []
  | op :: rest =>
    let t := next? doc cursor op.1
    t.isSome :: mask doc (t.getD cursor) rest

def keep (doc : Text) (cursor : Nat) (req : Request) : Request :=
  (req.zip (mask doc cursor req)).filterMap fun (op, ok) => if ok then some op else none

def accepted (doc : Text) (req : Request) := keep doc 0 req

def publish (base live : Snapshot) (req : Request) : Option Snapshot :=
  BatchCommit.publish base live (prepare base.doc (accepted base.doc req))

theorem keep_cons (doc : Text) (c : Nat) (op : Text × Text) (xs : Request) :
    keep doc c (op :: xs) =
      match next? doc c op.1 with
      | some t => op :: keep doc t xs
      | none => keep doc c xs := by
  cases h : next? doc c op.1 <;> simp [keep, mask, h]

theorem counts (doc : Text) (c : Nat) (xs : Request) :
    (mask doc c xs).length = xs.length ∧
    (keep doc c xs).length = (mask doc c xs).count true ∧
    (keep doc c xs).length + (mask doc c xs).count false = xs.length := by
  induction xs generalizing c with
  | nil => simp [mask, keep]
  | cons x xs ih =>
    cases h : next? doc c x.1 with
    | none =>
      simp [keep_cons, mask, h, List.count_cons, (ih c).1, (ih c).2.1]
      have := (ih c).2
      omega
    | some t =>
      simp [keep_cons, mask, h, List.count_cons, (ih t).1, (ih t).2.1]
      have := (ih t).2
      omega

/-- Removing any rejected item preserves every other decision and
the entire accepted subrequest, even after an arbitrary prefix. -/
theorem isolate (doc : Text) (c : Nat) (xs : Request) (i : Nat)
    (bad : (mask doc c xs)[i]? = some false) :
    mask doc c (xs.eraseIdx i) = (mask doc c xs).eraseIdx i ∧
    keep doc c (xs.eraseIdx i) = keep doc c xs := by
  induction xs generalizing c i with
  | nil => simp [mask] at bad
  | cons x xs ih =>
    cases i with
    | zero =>
      cases h : next? doc c x.1 <;> simp [mask, keep_cons, h] at bad ⊢
    | succ i =>
      simp only [mask, List.getElem?_cons_succ] at bad
      obtain ⟨hm,hk⟩ := ih _ _ bad
      simp only [List.eraseIdx_cons_succ, mask, hm, keep_cons]
      cases h : next? doc c x.1 <;> simp [h] at hk ⊢ <;> exact hk

theorem step (doc : Text) (c : Nat) (op : Text × Text) (xs : Request) :
    (resolve doc c (op :: xs)).isSome =
      ((next? doc c op.1).isSome && (resolve doc ((next? doc c op.1).getD c) xs).isSome) := by
  obtain ⟨old, put⟩ := op
  rcases h : hits doc old with _ | ⟨i, _ | ⟨j, rest⟩⟩ <;> simp [resolve, next?, h]
  split <;> simp

/-- The retained subsequence always passes the independent strict parser.
The original passes that parser exactly when the mask has no failures. -/
theorem resolved (doc : Text) (c : Nat) (xs : Request) :
    (resolve doc c (keep doc c xs)).isSome = true ∧
    ((resolve doc c xs).isSome = true ↔ false ∉ mask doc c xs) ∧
    (false ∉ mask doc c xs → keep doc c xs = xs) := by
  induction xs generalizing c with
  | nil => simp [keep, mask, resolve]
  | cons x xs ih =>
    cases h : next? doc c x.1 with
    | none => simp [mask, keep_cons, step, h, (ih c).1]
    | some t =>
      simp [mask, keep_cons, step, h, (ih t).1, (ih t).2.1]
      exact (ih t).2.2

/-- The selected items admit an actual source partition. When nonempty
they yield the entire new image under the strict reverse-splice semantics. -/
theorem prepared (doc : Text) (xs : Request) :
    (prepare doc (accepted doc xs)).isSome = true ↔ true ∈ mask doc 0 xs := by
  obtain ⟨⟨ps,tail⟩,ok⟩ := Option.isSome_iff_exists.mp (resolved doc 0 xs).1
  obtain ⟨pairs,src,uniq⟩ := sound _ _ _ _ _ ok
  rw [List.drop_zero] at src
  rw [Option.isSome_iff_exists, ← List.count_pos_iff, ← (counts doc 0 xs).2.1,
    List.length_pos_iff]
  constructor
  · rintro ⟨d,h⟩
    exact ((prepare_iff ..).mp h).1
  · intro h
    exact ⟨render Piece.put tail ps,(prepare_iff ..).mpr ⟨h,ps,tail,pairs,src,uniq,rfl⟩⟩

theorem publish_iff (base live : Snapshot) (xs : Request) :
    (publish base live xs).isSome = true ↔ live = base ∧ true ∈ mask base.doc 0 xs := by
  rw [← prepared, publish, BatchCommit.publish]
  by_cases h : live = base <;> simp [h]

/-- For a delivered reply, report only applied items. No reply at all
is still ambiguous as in BatchCommit.ambiguous_ack. -/
def receipt (base live : Snapshot) (xs : Request) : List Bool :=
  if (publish base live xs).isSome then mask base.doc 0 xs else List.replicate xs.length false

theorem receipt_iff (base live : Snapshot) (xs : Request) (i : Nat) :
    (receipt base live xs)[i]? = some true ↔
      live = base ∧ (mask base.doc 0 xs)[i]? = some true := by
  by_cases h : (publish base live xs).isSome
  · rw [receipt, if_pos h, and_iff_right ((publish_iff ..).mp h).1]
  · have no := mt (publish_iff base live xs).mpr h
    simp only [receipt, if_neg h, List.getElem?_replicate]
    split <;> simp only [reduceCtorEq, Bool.false_eq_true, Option.some.injEq, false_iff]
    all_goals rintro ⟨eq,hit⟩; exact no ⟨eq,List.mem_of_getElem? hit⟩

theorem strict (base live : Snapshot) (xs : Request)
    (ok : (prepare base.doc xs).isSome = true) :
    false ∉ mask base.doc 0 xs ∧
    publish base live xs = BatchCommit.publish base live (prepare base.doc xs) := by
  obtain ⟨d,h⟩ := Option.isSome_iff_exists.mp ok
  obtain ⟨_,ps,tail,rfl,src,uniq,_⟩ := (prepare_iff ..).mp h
  obtain ⟨_,eq,id⟩ := resolved base.doc 0 (ps.map pair)
  have all := eq.mp (Option.isSome_iff_exists.mpr ⟨(ps,tail), complete _ _ _ _ (by simpa) uniq⟩)
  exact ⟨all, by rw [publish, accepted, id all]⟩

/-- Exactly one local rejection if the other items form a valid nonempty
batch. The resulting snapshot is exactly that batch's strict result. -/
theorem single_failure (b : Snapshot) (xs : Request) (i : Nat) (out : Text)
    (bad : (mask b.doc 0 xs)[i]? = some false)
    (ok : prepare b.doc (xs.eraseIdx i) = some out) :
    publish b b xs = some ⟨b.rev+1,out⟩ ∧ (receipt b b xs).count false = 1 := by
  have good := (strict b b _ (Option.isSome_iff_exists.mpr ⟨out,ok⟩)).1
  have kept := (isolate _ _ _ _ bad).2.symm.trans ((resolved _ _ _).2.2 good)
  have effect : publish b b xs = some ⟨b.rev+1,out⟩ := by
    rw [publish, accepted, kept, ok, BatchCommit.commit_ready]
  refine ⟨effect, ?_⟩
  simp only [receipt, effect, Option.isSome_some, ↓reduceIte]
  obtain ⟨lt,_⟩ := List.getElem?_eq_some_iff.mp bad
  rw [(counts b.doc 0 xs).1] at lt
  have count := (counts b.doc 0 xs).2.2
  rw [kept, List.length_eraseIdx_of_lt lt] at count
  omega

/-- Even a nonempty suffix is unaffected by inserting any intrinsically
invalid edit. This applies to empty, absent and ambiguous old fragments. -/
theorem insert_invalid (base live : Snapshot) (pre post : Request) (op : Text × Text)
    (bad : ¬ Unique base.doc op.1) :
    (mask base.doc 0 (pre ++ op :: post))[pre.length]? = some false ∧
    publish base live (pre ++ op :: post) = publish base live (pre ++ post) := by
  have miss (c : Nat) : (mask base.doc c (pre ++ op :: post))[pre.length]? = some false := by
    induction pre generalizing c with
    | nil =>
      have h : next? base.doc c op.1 = none := by
        rcases e : hits base.doc op.1 with _ | ⟨i, _ | ⟨j, rest⟩⟩
        · simp [next?, e]
        · exact (bad ((singleton_iff ..).mp e).2).elim
        · simp [next?, e]
      simp [mask, h]
    | cons x xs ih => simp only [List.cons_append, List.length_cons, mask,
        List.getElem?_cons_succ, ih]
  have eq := (isolate _ _ _ _ (miss 0)).2
  rw [List.eraseIdx_append_of_length_le (Nat.le_refl _), Nat.sub_self,
    List.eraseIdx_cons_zero] at eq
  exact ⟨miss 0, by rw [publish, publish, accepted, accepted, eq]⟩

/-- A fresh snapshot publishes surviving items on either side of a miss.
The same private mask cannot authorize any write after an intervening change. -/
theorem middle :
    let b : Snapshot := ⟨0, [1,2,3]⟩
    let q : Request := [([1],[7,8]), ([4],[9]), ([3],[])]
    mask b.doc 0 q = [true,false,true] ∧ prepare b.doc q = none ∧
    publish b b q = some ⟨1,[7,8,2]⟩ ∧ publish b ⟨1,b.doc⟩ q = none := by decide

/-- First eligible window wins. It need not maximize the number admitted. -/
theorem greedy :
    let q : Request := [([1],[7]), ([2],[8])]
    mask [1,2] 0 (([1,2],[9]) :: q) = [true,false,false] ∧
    mask [1,2] 0 q = [true,true] := by decide

/-- Keep only the chosen windows. Each skipped window becomes part of
the following gap, or of the tail. This works even after lengths change. -/
private theorem regroup (take : Piece → Bool) (src dst : Piece → Text)
    (law : ∀ p, if take p then src p = p.old ∧ dst p = p.put else src p = dst p)
    (ps : List Piece) (tail left : Text) :
    ∃ qs rest, (ps.filter take).map pair = qs.map pair ∧
      left ++ render src tail ps = render Piece.old rest qs ∧
      left ++ render dst tail ps = render Piece.put rest qs := by
  induction ps generalizing left with
  | nil => exact ⟨[], left ++ tail, rfl,rfl,rfl⟩
  | cons p ps ih =>
    have h := law p
    cases b : take p <;> simp [b] at h
    · obtain ⟨qs,t,eq,old,put⟩ := ih (left ++ p.gap ++ dst p)
      refine ⟨qs,t,?_,?_,?_⟩ <;> simp [render,b,h,eq,← old,← put,List.append_assoc]
    · obtain ⟨qs,t,eq,old,put⟩ := ih []
      refine ⟨{p with gap := left ++ p.gap} :: qs,t,?_,?_,?_⟩ <;>
        simp [render,pair,b,h.1,h.2,eq,← old,← put,List.append_assoc]

private theorem chosen (take : Piece → Bool) (src dst : Piece → Text)
    (law : ∀ p, if take p then src p = p.old ∧ dst p = p.put else src p = dst p)
    (ps : List Piece) (tail : Text) (ne : ps.filter take ≠ []) :
    prepare (render src tail ps) ((ps.filter take).map pair) = some (render dst tail ps) ↔
      ∀ p ∈ ps.filter take, Unique (render src tail ps) p.old := by
  rw [prepare_iff]
  have transfer (x y : List Piece) (e : x.map pair = y.map pair)
      (h : ∀ p ∈ y, Unique (render src tail ps) p.old) :
      ∀ p ∈ x, Unique (render src tail ps) p.old := by
    intro p hp
    have mem := List.mem_map_of_mem (f := pair) hp
    rw [e] at mem
    obtain ⟨q,hq,eq⟩ := List.mem_map.mp mem
    exact (show q.old = p.old from congrArg Prod.fst eq) ▸ h q hq
  constructor
  · rintro ⟨_,qs,_,e,_,uniq,_⟩
    exact transfer _ _ e uniq
  · intro uniq
    obtain ⟨qs,t,e,a,b⟩ := regroup take src dst law ps tail []
    exact ⟨fun eq => ne (List.map_eq_nil_iff.mp eq), qs,t,e,a,transfer _ _ e.symm uniq,b⟩

/-- Partition a *corrected* disjoint plan into the survivors of the actual
first request and the remaining repairs. With a fresh second base and no
interference, replaying exactly those remaining windows as one strict batch
reaches the full target iff each is still unique in the intermediate image. -/
theorem repair_iff (ps : List Piece) (tail : Text) (rev : Nat) (req : Request)
    (done : Piece → Bool) (someDone : ps.filter done ≠ [])
    (someLeft : ps.filter (fun p => !done p) ≠ [])
    (matchesPlan : accepted (render Piece.old tail ps) req = (ps.filter done).map pair) :
    let base : Snapshot := ⟨rev,render Piece.old tail ps⟩
    let mid : Snapshot := ⟨rev+1,render (fun p => if done p then p.put else p.old) tail ps⟩
    let rest := ps.filter (fun p => !done p)
    (publish base base req = some mid ∧
      BatchCommit.publish mid mid (prepare mid.doc (rest.map pair)) =
        some ⟨rev+2,render Piece.put tail ps⟩) ↔
    ∀ p ∈ rest, Unique mid.doc p.old := by
  intro base mid rest
  let view := fun p => if done p then p.put else p.old
  have first := chosen done Piece.old view (by intro p; cases h : done p <;> simp [view,h])
    ps tail someDone
  have second := chosen (fun p => !done p) view Piece.put
    (by intro p; cases h : done p <;> simp [view,h]) ps tail someLeft
  have ok : publish base base req = some mid := by
    rw [publish, BatchCommit.publish_iff]
    refine ⟨rfl, ?_, rfl⟩
    unfold base
    rw [matchesPlan]
    apply first.mpr
    obtain ⟨⟨qs,t⟩,resolvedOk⟩ := Option.isSome_iff_exists.mp (resolved (render Piece.old tail ps) 0 req).1
    obtain ⟨pairs,_,uniq⟩ := sound _ _ _ _ _ resolvedOk
    have e : (ps.filter done).map pair = qs.map pair := matchesPlan.symm.trans pairs
    intro p hp
    have mem := List.mem_map_of_mem (f := pair) hp
    rw [e] at mem
    obtain ⟨q,hq,eq⟩ := List.mem_map.mp mem
    exact (show q.old = p.old from congrArg Prod.fst eq) ▸ uniq q hq
  rw [and_iff_right ok, BatchCommit.publish_iff, and_iff_right rfl, and_iff_left rfl]
  exact second

/-- A bad middle item can be repaired on the new version. But a survivor
can also make the corrected literal ambiguous. Resetting the revision
alone may even redirect an initially missing literal to new text. -/
theorem repair_examples :
    let a : Snapshot := ⟨0,[1,2,3]⟩
    let b : Snapshot := ⟨0,[1,2]⟩
    let t : Snapshot := ⟨1,[2,2]⟩
    let w : Snapshot := ⟨1,[4,2]⟩
    publish a a [([1],[7,8]),([4],[9]),([3],[])] = some ⟨1,[7,8,2]⟩ ∧
    prepare [7,8,2] [([2],[9])] = some [7,8,9] ∧
    prepare a.doc [([1],[7,8]),([2],[9]),([3],[])] = some [7,8,9] ∧
    publish b b [([1],[2]),([4],[9])] = some t ∧
    prepare b.doc [([1],[2]),([2],[9])] = some [2,9] ∧
    prepare t.doc [([2],[9])] = none ∧ prepare t.doc [([2,2],[2,9])] = some [2,9] ∧
    publish b b [([1],[4]),([4],[9])] = some w ∧
    publish w w [([4],[9])] = some ⟨2,[9,2]⟩ ∧
    (let c : Snapshot := ⟨0,[1,2,1]⟩
     let q : Request := [([1,2],[3,2]),([1],[9])]
     mask c.doc 0 q = [true,false] ∧ prepare c.doc q = none ∧
     publish c c q = some ⟨1,[3,2,1]⟩ ∧ prepare [3,2,1] q.tail = some [3,2,9]) := by decide

end H32.Partial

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
