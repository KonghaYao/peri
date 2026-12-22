import H32.Model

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

/-! One file. All writers share one indivisible compare-and-replace of the
revision and complete image. Revisions are unbounded and never reset.
Preparation is private. A process may stop on either side of the operation.
Storage rollback, device durability and multi-file publication are outside
this transition system. -/
namespace H32.BatchCommit

open Splice (Text)

structure Snapshot where
  rev : Nat
  doc : Text
  deriving DecidableEq, Repr

/-- The successful result is a whole replacement at the next revision.
A rejected comparison or failed preparation makes no public write. -/
def publish (base live : Snapshot) (prepared : Option Text) : Option Snapshot :=
  if live = base then prepared.map fun doc => ⟨live.rev + 1, doc⟩ else none

theorem publish_iff (base live : Snapshot) (prepared : Option Text) (s : Snapshot) :
    publish base live prepared = some s ↔
      live = base ∧ prepared = some s.doc ∧ s.rev = base.rev + 1 := by
  cases s
  by_cases h : live = base
  · cases prepared <;> simp [publish, h, eq_comm, and_comm]
  · simp [publish, h]

theorem publish_none (base live : Snapshot) (prepared : Option Text) :
    publish base live prepared = none ↔ live ≠ base ∨ prepared = none := by
  by_cases h : live = base <;> simp [publish, h]

theorem commit_ready (base : Snapshot) (doc : Text) :
    publish base base (some doc) = some ⟨base.rev + 1, doc⟩ := by
  simp [publish]

inductive Cut where
  | before | after | reply
  deriving DecidableEq, Repr

/-- The expected view and private output may differ on every attempt. -/
structure Attempt where
  base : Snapshot
  prepared : Option Text
  cut : Cut
  deriving DecidableEq, Repr

def effect (live : Snapshot) (a : Attempt) : Option Snapshot :=
  if a.cut = .before then none else publish a.base live a.prepared

def advance (live : Snapshot) (a : Attempt) : Snapshot :=
  (effect live a).getD live

/-- A missing reply is distinct from a negative one. -/
def receipt (live : Snapshot) (a : Attempt) : Option Bool :=
  if a.cut = .reply then some (effect live a).isSome else none

theorem effect_iff (live : Snapshot) (a : Attempt) (s : Snapshot) :
    effect live a = some s ↔
      a.cut ≠ .before ∧ live = a.base ∧ a.prepared = some s.doc ∧ s.rev = a.base.rev + 1 := by
  by_cases h : a.cut = .before <;> simp [effect, h, publish_iff]

theorem old_or_new (live : Snapshot) (a : Attempt) :
    advance live a = live ∨
      (live = a.base ∧ a.prepared = some (advance live a).doc ∧
        (advance live a).rev = live.rev + 1) := by
  cases e : effect live a with
  | none => exact Or.inl (by simp [advance, e])
  | some s =>
    obtain ⟨_, hb, hp, hr⟩ := (effect_iff live a s).mp e
    right
    exact ⟨hb, by simpa [advance, e] using hp, by rw [advance, e, Option.getD_some, hr, hb]⟩

theorem no_effect (live : Snapshot) (a : Attempt) :
    advance live a = live ↔ effect live a = none := by
  cases e : effect live a with
  | none => simp [advance, e]
  | some s =>
    obtain ⟨_, hb, _, hr⟩ := (effect_iff live a s).mp e
    have h : s ≠ live := by
      intro he
      rw [he, hb] at hr
      omega
    simp [advance, e, h]

theorem unchanged_iff (live : Snapshot) (a : Attempt) :
    advance live a = live ↔
      a.cut = .before ∨ live ≠ a.base ∨ a.prepared = none := by
  by_cases h : a.cut = .before <;> simp [no_effect, effect, h, publish_none]

theorem receipt_yes (live : Snapshot) (a : Attempt) :
    receipt live a = some true ↔ a.cut = .reply ∧ advance live a ≠ live := by
  rw [Ne, no_effect]
  cases e : effect live a <;> simp [receipt, e]

theorem receipt_no (live : Snapshot) (a : Attempt) :
    receipt live a = some false ↔ a.cut = .reply ∧ advance live a = live := by
  rw [no_effect]
  cases e : effect live a <;> simp [receipt, e]

theorem ambiguous_ack (b : Snapshot) (doc : Text) :
    let x : Attempt := ⟨b, some doc, .before⟩
    let y : Attempt := ⟨b, some doc, .after⟩
    receipt b x = none ∧ receipt b y = none ∧ advance b x = b ∧
      advance b y = ⟨b.rev + 1, doc⟩ ∧ advance b x ≠ advance b y := by
  simp [receipt, advance, effect, commit_ready]
  intro h
  have := congrArg Snapshot.rev h
  simp at this

/-- Any finite interleaving of attempts, stopping at any prefix. -/
def run (live : Snapshot) (xs : List Attempt) : Snapshot :=
  xs.foldl advance live

/-- Record the *requested* revision of each effective write, including
lost acknowledgements. There is no attempt ID or deduplication table. -/
def spent (live : Snapshot) : List Attempt → List Nat
  | [] => []
  | a :: xs =>
    match effect live a with
    | none => spent live xs
    | some s => a.base.rev :: spent s xs

theorem ledger (live : Snapshot) (xs : List Attempt) :
    (run live xs).rev = live.rev + (spent live xs).length ∧
      spent live xs = List.range' live.rev (spent live xs).length := by
  induction xs generalizing live with
  | nil => simp [spent, run]
  | cons a xs ih =>
    change (run (advance live a) xs).rev = _ ∧ _
    cases e : effect live a with
    | none => simpa only [advance, spent, e, Option.getD_none] using ih live
    | some s =>
      obtain ⟨_, hb, _, hr⟩ := (effect_iff live a s).mp e
      obtain ⟨h₁, h₂⟩ := ih s
      simp only [advance, spent, e, Option.getD_some, List.length_cons, List.range'_succ]
      constructor
      · rw [h₁, hr, hb]
        omega
      · rw [hb, ← hr]
        exact congrArg (List.cons a.base.rev) h₂

/-- No two successful writers consume the same revision. They may have
different private images, failure points, and expected snapshots. -/
theorem at_most_once (live : Snapshot) (xs : List Attempt) :
    (spent live xs).Nodup := by
  rw [(ledger live xs).2]
  exact List.nodup_range'

/-- Following an effective write, replaying its base after *any* further
interleaving is rejected, even for a different prepared body. -/
theorem no_replay (live : Snapshot) (a : Attempt) (s : Snapshot)
    (h : effect live a = some s) (xs : List Attempt) (other : Option Text) :
    publish a.base (run s xs) other = none := by
  obtain ⟨_, _, _, hr⟩ := (effect_iff live a s).mp h
  apply (publish_none ..).mpr
  left
  intro bad
  have rev := (ledger s xs).1
  rw [bad] at rev
  omega

theorem stale_retries (live base : Snapshot) (h : live ≠ base) (doc : Text)
    (cuts : List Cut) :
    run live (cuts.map fun c => ⟨base, some doc, c⟩) = live := by
  induction cuts with
  | nil => rfl
  | cons c cs ih =>
    change run (advance live ⟨base, some doc, c⟩) _ = live
    simpa [advance, effect, publish, h] using ih

/-- Isolated retries of one private image cannot expose an intermediate
document. The image is published iff at least one attempt reaches the
primitive. With competing writers use old_or_new at each step. -/
theorem retry_images (base : Snapshot) (doc : Text) (cuts : List Cut) :
    run base (cuts.map fun c => ⟨base, some doc, c⟩) =
      if cuts.all (· == .before) then base else ⟨base.rev + 1, doc⟩ := by
  have stale : (⟨base.rev + 1, doc⟩ : Snapshot) ≠ base := by
    intro bad
    have := congrArg Snapshot.rev bad
    simp at this
  induction cuts with
  | nil => rfl
  | cons c cs ih =>
    change run (advance base ⟨base, some doc, c⟩) _ = _
    cases c
    · simpa [advance, effect] using ih
    · simpa [advance, effect, commit_ready] using stale_retries _ _ stale doc cs
    · simpa [advance, effect, commit_ready] using stale_retries _ _ stale doc cs

/-- Negative control. A body-only conditional write cannot detect a pair
of intervening commits that restore the original contents. -/
def bodyOnly (base live : Snapshot) (doc : Text) : Option Snapshot :=
  if live.doc = base.doc then some ⟨live.rev + 1, doc⟩ else none

theorem aba :
    let x : Snapshot := ⟨0, [1]⟩
    let y : Snapshot := ⟨1, [2]⟩
    let z : Snapshot := ⟨2, [1]⟩
    publish x x (some [2]) = some y ∧ publish y y (some [1]) = some z ∧
      bodyOnly x z [3] = some ⟨3, [3]⟩ ∧ publish x z (some [3]) = none := by decide

/-- Negative control. Reading the full snapshot before acquiring exclusive
write access still leaves an interval for a competing commit. -/
def splitWrite (base checked live : Snapshot) (doc : Text) : Option Snapshot :=
  if checked = base then some ⟨live.rev + 1, doc⟩ else none

theorem split_race :
    let x : Snapshot := ⟨0, [1, 2]⟩
    let y : Snapshot := ⟨1, [1, 3]⟩
    publish x x (some [1, 3]) = some y ∧
      splitWrite x x y [4, 2] = some ⟨2, [4, 2]⟩ ∧
      publish x y (some [4, 2]) = none := by decide

/-- The same current snapshot and own missing receipt can hide either
an effective write or a competitor's identical write. A CAS alone gives
no evidence of authorship. -/
theorem indistinguishable_writer :
    let b : Snapshot := ⟨0, [1]⟩
    let a : Attempt := ⟨b, some [2], .after⟩
    let peer : Attempt := ⟨b, some [2], .reply⟩
    let t := advance b peer
    receipt b a = none ∧ receipt t a = none ∧
      effect b a = some ⟨1, [2]⟩ ∧ effect t a = none ∧
      run b [a, peer] = run b [peer, a] := by decide

end H32.BatchCommit
