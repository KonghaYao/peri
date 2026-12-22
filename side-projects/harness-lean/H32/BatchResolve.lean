import H32.Splice

/-! Proposed single-file batch. Each pair supplies an exact nonempty old
fragment and its replacement. Scan the *whole original* for each fragment,
including overlapping starts. Requests are in source order. This stricter
policy differs from Peri's current non-overlapping count. -/
namespace H32.BatchResolve

open Splice

abbrev Request := List (Text × Text)

def pair (p : Piece) := (p.old, p.put)

def Unique (doc old : Text) : Prop :=
  old ≠ [] ∧ (∃ i, (doc.drop i).take old.length = old) ∧
    ∀ i j, (doc.drop i).take old.length = old →
    (doc.drop j).take old.length = old → i = j

def hits (doc old : Text) : List Nat :=
  (List.range doc.length).filter fun i =>
    decide (old ≠ [] ∧ (doc.drop i).take old.length = old)

theorem hit_iff (doc old : Text) (i : Nat) :
    i ∈ hits doc old ↔ old ≠ [] ∧ (doc.drop i).take old.length = old := by
  simp only [hits, List.mem_filter, List.mem_range, decide_eq_true_eq]
  refine ⟨And.right, fun h => ⟨?_, h⟩⟩
  have pos := List.length_pos_iff.mpr h.1
  have len := congrArg List.length h.2
  rw [List.length_take, List.length_drop] at len
  omega

theorem singleton_iff (doc old : Text) (i : Nat) :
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
def resolve (doc : Text) (cursor : Nat) : Request → Option (List Piece × Text)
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

def prepare (doc : Text) (req : Request) : Option Text :=
  if req = [] then none
  else (resolve doc 0 req).bind fun (ps, _) => run doc (plan Piece.old 0 ps).reverse

theorem split_at (doc old : Text) (cursor i : Nat) (ge : cursor ≤ i)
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
theorem sound (doc : Text) (cursor : Nat) (req : Request) (ps : List Piece) (tail : Text)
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
theorem complete (doc : Text) (cursor : Nat) (ps : List Piece) (tail : Text)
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

/-- The executable reverse splice succeeds exactly for the independent
specification. No prior assumption of resolved coordinates or successful
execution is needed. Replacement text may be empty. -/
theorem prepare_iff (doc : Text) (req : Request) (out : Text) :
    prepare doc req = some out ↔ req ≠ [] ∧ ∃ (ps : List Piece) (tail : Text),
      req = ps.map pair ∧ doc = render Piece.old tail ps ∧
      (∀ p ∈ ps, Unique doc p.old) ∧ out = render Piece.put tail ps := by
  by_cases empty : req = []
  · simp [prepare, empty]
  simp only [prepare, if_neg empty, empty, ne_eq, not_false_eq_true, true_and]
  constructor
  · intro ok
    obtain ⟨⟨ps, tail⟩, resolved, applied⟩ := Option.bind_eq_some.mp ok
    obtain ⟨pairs, src, unique⟩ := sound _ _ _ _ _ resolved
    rw [List.drop_zero] at src
    refine ⟨ps, tail, pairs, src, unique, ?_⟩
    change run doc (plan Piece.old 0 ps).reverse = some out at applied
    rw [src] at applied
    exact Option.some.inj (applied.symm.trans (backward [] tail ps))
  · rintro ⟨ps, tail, rfl, src, unique, rfl⟩
    refine Option.bind_eq_some.mpr ⟨(ps, tail), complete _ _ _ _ (by simpa) unique, ?_⟩
    rw [src]
    exact backward [] tail ps

/-- The first replacement creates a duplicate. Both original targets can
still be edited in one batch. A fresh second singleton would be ambiguous. -/
theorem duplicate :
    prepare [1,2] [([1],[2]), ([2],[9])] = some [2,9] ∧
    prepare [1,2] [([1],[2])] = some [2,2] ∧
    prepare [2,2] [([2],[9])] = none := by decide

/-- A target produced by the preceding edit requires another version. -/
theorem dependency :
    prepare [1,2] [([1],[3,4]), ([4],[5])] = none ∧
    prepare [1,2] [([1],[3,4])] = some [3,4,2] ∧
    prepare [3,4,2] [([4],[5])] = some [3,5,2] := by decide

theorem boundaries :
    prepare [1,2,3] [] = none ∧
    prepare [1,2,3] [([],[7])] = none ∧
    prepare [1,2,3] [([3],[7]), ([1],[8])] = none ∧
    prepare [1,2,3] [([1,2],[7]), ([2,3],[8])] = none ∧
    prepare [1,1,1] [([1,1],[7])] = none ∧
    prepare [1,2,1] [([1,2],[7]), ([1],[8])] = none ∧
    prepare [1,2,3,4,5] [([1],[7,8]), ([3,4],[])] = some [7,8,2,5] := by decide

/-- Batches of every positive size are attainable. Each distinct original
atom may even be replaced by an arbitrary (possibly empty) fragment. -/
theorem attainable (n : Nat) (pos : 0 < n) (f : Nat → Text) :
    prepare (List.range n) ((List.range n).map fun i => ([i], f i)) =
      some ((List.range n).flatMap f) := by
  let piece := fun i => Piece.mk [] [i] (f i)
  have images (xs : Text) :
      render Piece.old [] (xs.map piece) = xs ∧
        render Piece.put [] (xs.map piece) = xs.flatMap f := by
    induction xs with
    | nil => exact ⟨rfl, rfl⟩
    | cons i xs ih => simp [piece, render, ih.1, ih.2]
  have index (i j : Nat) (hit : ((List.range n).drop j).take [i].length = [i]) : j = i := by
    have h := congrArg (fun xs => xs[0]?) hit
    simp [List.getElem?_take] at h
    obtain ⟨lt, eq⟩ := List.getElem?_eq_some_iff.mp h
    exact (List.getElem_range lt).symm.trans eq
  apply (prepare_iff ..).mpr
  refine ⟨List.length_pos_iff.mp (by simpa), (List.range n).map piece, [],
    ?_, (images _).1.symm, ?_, (images _).2.symm⟩
  · rw [List.map_map]
    rfl
  · intro p hp
    obtain ⟨i, hi, rfl⟩ := List.mem_map.mp hp
    have lt := List.mem_range.mp hi
    refine ⟨by simp [piece], ⟨i, ?_⟩, fun j k hj hk =>
      (index i j hj).trans (index i k hk).symm⟩
    simp [piece, List.take_one, List.head?_drop, List.getElem?_range lt]

end H32.BatchResolve
