import Init

/-! Private batch preparation for one file. Every request is interpreted on
one snapshot. Positions are zero-based. An atom stands for an entire line.
The project layer alone decides whether a prepared result becomes visible. -/
namespace H32.Locator

abbrev Doc := List Nat

end H32.Locator

namespace H32.BatchResolve

open Locator (Doc)

abbrev Request := List (Doc × Doc)

/-- A source partition records all unchanged gaps and the terminal suffix.
The same partition renders either the initial image or the requested one. -/
structure Piece where
  gap : Doc
  old : Doc
  put : Doc
  deriving DecidableEq, Repr

def render (pick : Piece → Doc) (tail : Doc) : List Piece → Doc
  | [] => tail
  | x :: xs => x.gap ++ pick x ++ render pick tail xs

def pair (p : Piece) := (p.old, p.put)

def Unique (doc old : Doc) : Prop :=
  old ≠ [] ∧ (∃ i, (doc.drop i).take old.length = old) ∧
    ∀ i j, (doc.drop i).take old.length = old →
    (doc.drop j).take old.length = old → i = j

def hits (doc old : Doc) : List Nat :=
  (List.range doc.length).filter fun i =>
    decide (old ≠ [] ∧ (doc.drop i).take old.length = old)

theorem hit_iff (doc old : Doc) (i : Nat) :
    i ∈ hits doc old ↔ old ≠ [] ∧ (doc.drop i).take old.length = old := by
  simp only [hits, List.mem_filter, List.mem_range, decide_eq_true_eq]
  refine ⟨And.right, fun h => ⟨?_, h⟩⟩
  have pos := List.length_pos_iff.mpr h.1
  have len := congrArg List.length h.2
  rw [List.length_take, List.length_drop] at len
  omega

theorem singleton_iff (doc old : Doc) (i : Nat) :
    hits doc old = [i] ↔ (doc.drop i).take old.length = old ∧ Unique doc old := by
  constructor
  · intro eq
    obtain ⟨ne, hit⟩ := (hit_iff doc old i).mp (by simp [eq])
    refine ⟨hit, ne, ⟨i, hit⟩, fun j k hj hk => ?_⟩
    have a := (hit_iff doc old j).mpr ⟨ne, hj⟩
    have b := (hit_iff doc old k).mpr ⟨ne, hk⟩
    simp only [eq, List.mem_singleton] at a b
    exact a.trans b.symm
  · rintro ⟨hi, ne, _, single⟩
    have mem := (hit_iff doc old i).mpr ⟨ne, hi⟩
    have same : ∀ j ∈ hits doc old, j = i :=
      fun j hj => single j i ((hit_iff ..).mp hj).2 hi
    have order : (hits doc old).Pairwise (· < ·) := List.pairwise_lt_range.filter _
    generalize hits doc old = xs at *
    rcases xs with _ | ⟨a, _ | ⟨b, bs⟩⟩
    · contradiction
    · simp at mem
      rw [mem]
    · have lt : a < b := (List.pairwise_cons.mp order).1 _ (by simp)
      have ha := same a (by simp)
      have hb := same b (by simp)
      omega

/-- The cursor bounds only the *accepted* start. Restricting the search
itself to the unprocessed suffix would miss earlier duplicate matches. -/
def resolve (doc : Doc) (cursor : Nat) : Request → Option (List Piece × Doc)
  | [] => some ([], doc.drop cursor)
  | (old, put) :: rest =>
    match hits doc old with
    | [i] =>
      if cursor ≤ i then
        let gap := (doc.drop cursor).take (i - cursor)
        (resolve doc (i + old.length) rest).map fun (ps, tail) =>
          (⟨gap, old, put⟩ :: ps, tail)
      else none
    | _ => none

def prepare (doc : Doc) (req : Request) : Option Doc :=
  if req = [] then none
  else (resolve doc 0 req).map fun (ps, tail) => render Piece.put tail ps

theorem split_at (doc old : Doc) (cursor i : Nat) (ge : cursor ≤ i)
    (hit : (doc.drop i).take old.length = old) :
    doc.drop cursor = (doc.drop cursor).take (i - cursor) ++ old ++
      doc.drop (i + old.length) := by
  have before := List.take_append_drop (i - cursor) (doc.drop cursor)
  rw [List.drop_drop, Nat.add_sub_of_le ge] at before
  have after := List.take_append_drop old.length (doc.drop i)
  rw [hit, List.drop_drop] at after
  rw [List.append_assoc, after, before]

/-- Every resolved plan is a partition of the unprocessed suffix, with
unique targets in the original even if the replacements create duplicates. -/
theorem sound (doc : Doc) (cursor : Nat) (req : Request) (ps : List Piece) (tail : Doc)
    (ok : resolve doc cursor req = some (ps, tail)) :
    req = ps.map pair ∧ doc.drop cursor = render Piece.old tail ps ∧
      ∀ p ∈ ps, Unique doc p.old := by
  induction req generalizing cursor ps tail with
  | nil =>
    simp only [resolve, Option.some.injEq, Prod.mk.injEq] at ok
    obtain ⟨rfl, rfl⟩ := ok
    simp [render]
  | cons x rest ih =>
    obtain ⟨old, put⟩ := x
    simp only [resolve] at ok
    split at ok
    · next i single =>
      split at ok
      · next ge =>
        obtain ⟨⟨qs, last⟩, h, eq⟩ := Option.map_eq_some.mp ok
        simp only [Prod.mk.injEq] at eq
        obtain ⟨rfl, rfl⟩ := eq
        obtain ⟨reqEq, suffixEq, uniq⟩ := ih _ _ _ h
        obtain ⟨hit, one⟩ := (singleton_iff ..).mp single
        refine ⟨by simp [pair, reqEq], ?_, List.forall_mem_cons.mpr ⟨one, uniq⟩⟩
        simp only [render, ← suffixEq]
        exact split_at _ _ _ _ ge hit
      · contradiction
    · contradiction

/-- Conversely, an ordered disjoint partition whose targets are globally
unique resolves to exactly the given pieces, including the untouched gaps. -/
theorem complete (doc : Doc) (cursor : Nat) (ps : List Piece) (tail : Doc)
    (src : doc.drop cursor = render Piece.old tail ps)
    (uniq : ∀ p ∈ ps, Unique doc p.old) :
    resolve doc cursor (ps.map pair) = some (ps, tail) := by
  induction ps generalizing cursor with
  | nil => simp [resolve, src, render]
  | cons p ps ih =>
    obtain ⟨one, rest⟩ := List.forall_mem_cons.mp uniq
    simp only [render, List.append_assoc] at src
    have afterGap : doc.drop (cursor + p.gap.length) = p.old ++ render Piece.old tail ps := by
      rw [← List.drop_drop, src, List.drop_left]
    have afterOld : doc.drop (cursor + p.gap.length + p.old.length) =
        render Piece.old tail ps := by
      rw [← List.drop_drop, afterGap, List.drop_left]
    have single : hits doc p.old = [cursor + p.gap.length] :=
      (singleton_iff ..).mpr ⟨by rw [afterGap, List.take_left], one⟩
    simp only [List.map_cons, pair, resolve, single, if_pos (Nat.le_add_right _ _),
      Nat.add_sub_cancel_left, ih _ afterOld rest, src, List.take_left]
    rfl

/-- The strict request is nonempty. Its nonempty old fragments are globally
unique (including overlapping matches) and appear in order without overlap.
Every other atom survives in the same gap, even after length changes. -/
theorem prepare_iff (doc : Doc) (req : Request) (out : Doc) :
    prepare doc req = some out ↔ req ≠ [] ∧ ∃ (ps : List Piece) (tail : Doc),
      req = ps.map pair ∧ doc = render Piece.old tail ps ∧
      (∀ p ∈ ps, Unique doc p.old) ∧ out = render Piece.put tail ps := by
  by_cases empty : req = []
  · simp [prepare, empty]
  simp only [prepare, if_neg empty, empty, ne_eq, not_false_eq_true, true_and]
  constructor
  · intro ok
    obtain ⟨⟨ps, tail⟩, resolved, applied⟩ := Option.map_eq_some.mp ok
    obtain ⟨pairs, src, unique⟩ := sound _ _ _ _ _ resolved
    rw [List.drop_zero] at src
    exact ⟨ps, tail, pairs, src, unique, applied.symm⟩
  · rintro ⟨ps, tail, rfl, src, unique, rfl⟩
    exact Option.map_eq_some.mpr ⟨(ps, tail), complete _ _ _ _ (by simpa) unique, rfl⟩

end H32.BatchResolve

namespace H32.BatchCommit

open Locator (Doc)

structure Snapshot where
  rev : Nat
  doc : Doc
  deriving DecidableEq, Repr

/-- A proposal requires the same content and revision, even after a rewrite
that reinstates the previous content. The new revision is still private. -/
def publish (base live : Snapshot) (prepared : Option Doc) : Option Snapshot :=
  if live = base then prepared.map fun doc => ⟨live.rev + 1, doc⟩ else none

theorem publish_iff (base live : Snapshot) (prepared : Option Doc) (s : Snapshot) :
    publish base live prepared = some s ↔
      live = base ∧ prepared = some s.doc ∧ s.rev = base.rev + 1 := by
  cases s
  by_cases h : live = base
  · cases prepared <;> simp [publish, h, eq_comm, and_comm]
  · simp [publish, h]

theorem commit_ready (base : Snapshot) (doc : Doc) :
    publish base base (some doc) = some ⟨base.rev + 1, doc⟩ := by
  simp [publish]

end H32.BatchCommit

/-! Partial admission on the same snapshot, in request order. A mask
describes private preparation only. All surviving edits share one publish. -/
namespace H32.Partial

open BatchResolve
open Locator (Doc)
open BatchCommit (Snapshot)

def next? (doc : Doc) (cursor : Nat) (old : Doc) : Option Nat :=
  match hits doc old with
  | [i] => if cursor ≤ i then some (i + old.length) else none
  | _ => none

def mask (doc : Doc) (cursor : Nat) : Request → List Bool
  | [] => []
  | op :: rest =>
    let t := next? doc cursor op.1
    t.isSome :: mask doc (t.getD cursor) rest

def keep (doc : Doc) (cursor : Nat) (req : Request) : Request :=
  (req.zip (mask doc cursor req)).filterMap fun (op, ok) => if ok then some op else none

def accepted (doc : Doc) (req : Request) := keep doc 0 req

def publish (base live : Snapshot) (req : Request) : Option Snapshot :=
  BatchCommit.publish base live (prepare base.doc (accepted base.doc req))

theorem keep_cons (doc : Doc) (c : Nat) (op : Doc × Doc) (xs : Request) :
    keep doc c (op :: xs) =
      match next? doc c op.1 with
      | some t => op :: keep doc t xs
      | none => keep doc c xs := by
  cases h : next? doc c op.1 <;> simp [keep, mask, h]

theorem counts (doc : Doc) (c : Nat) (xs : Request) :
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
theorem isolate (doc : Doc) (c : Nat) (xs : Request) (i : Nat)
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

theorem step (doc : Doc) (c : Nat) (op : Doc × Doc) (xs : Request) :
    (resolve doc c (op :: xs)).isSome =
      ((next? doc c op.1).isSome && (resolve doc ((next? doc c op.1).getD c) xs).isSome) := by
  obtain ⟨old, put⟩ := op
  rcases h : hits doc old with _ | ⟨i, _ | ⟨j, rest⟩⟩ <;> simp [resolve, next?, h]
  split <;> simp

/-- The retained subsequence always passes the independent strict parser.
The original passes that parser exactly when the mask has no failures. -/
theorem resolved (doc : Doc) (c : Nat) (xs : Request) :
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
they yield the same image as a strict request for the accepted subsequence. -/
theorem prepared (doc : Doc) (xs : Request) :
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

/-- A delivered reply reports applied items only. A stale snapshot or
a wholly rejected request yields an all-false receipt. -/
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
theorem single_failure (b : Snapshot) (xs : Request) (i : Nat) (out : Doc)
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
theorem insert_invalid (base live : Snapshot) (pre post : Request) (op : Doc × Doc)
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

/-- Keep only the chosen windows. Each skipped window becomes part of
the following gap, or of the tail. This works even after lengths change. -/
private theorem regroup (take : Piece → Bool) (src dst : Piece → Doc)
    (law : ∀ p, if take p then src p = p.old ∧ dst p = p.put else src p = dst p)
    (ps : List Piece) (tail left : Doc) :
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

private theorem chosen (take : Piece → Bool) (src dst : Piece → Doc)
    (law : ∀ p, if take p then src p = p.old ∧ dst p = p.put else src p = dst p)
    (ps : List Piece) (tail : Doc) (ne : ps.filter take ≠ []) :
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
theorem repair_iff (ps : List Piece) (tail : Doc) (rev : Nat) (req : Request)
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

end H32.Partial
