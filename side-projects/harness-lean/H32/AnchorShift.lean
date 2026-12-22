import H32.Hashline

/-! Replacing p by q preserves each logical occurrence in the suffix,
not necessarily its coordinate. Old requests see only the old position
and the old content tag. The new position is private to the auditor. -/
namespace H32.AnchorShift

open Locator Edit Flow BatchCommit

theorem suffix (p t : Doc) (i : Nat) :
    (p ++ t)[p.length+i]? = t[i]? := by
  rw [List.getElem?_append_right (by omega), Nat.add_sub_cancel_left]

/-- Judge a single request against replacing the intended occurrence. -/
def audit (s : Snapshot) (atRow target old v : Nat) : Verdict :=
  judge (s.doc.set target v) ⟨s, .row atRow old v⟩

theorem classify (s : Snapshot) (i j old v : Nat) (changed : old ≠ v) :
    audit s i j old v =
      if s.doc[i]? = some old then (if i = j then .correct else .wrong) else .rejected := by
  by_cases seen : s.doc[i]? = some old
  · have same : s.doc.set i v = s.doc.set j v ↔ i = j := by
      simpa [put, eq_comm] using (Locator.correct_iff seen changed (some j))
    simp [audit, judge, Event.ack, Event.result, after, reply, Reply.toolError,
      RowLocal.attempt, seen, same]
  · simp [audit, judge, Event.ack, reply, Reply.toolError, RowLocal.attempt, seen]

theorem stale (p q t : Doc) (rev i old v : Nat) (seen : t[i]? = some old) (changed : old ≠ v) :
    audit ⟨rev,q ++ t⟩ (p.length+i) (q.length+i) old v =
      if p.length = q.length then .correct
      else if (q ++ t)[p.length+i]? = some old then .wrong else .rejected := by
  rw [classify _ _ _ _ _ changed]
  by_cases eq : p.length = q.length
  · simp [eq, suffix, seen]
  · simp [eq]

def cached (p t : Doc) (i : Nat) := ((p ++ t)[p.length+i]?).getD 0

/-- Use the same nontrivial replacement old ↦ old+1 for all probes.
The preceding pointwise theorems allow arbitrary changes. -/
def probe (p q t : Doc) (s : Snapshot) (i : Nat) :=
  audit s (p.length+i) (q.length+i) (cached p t i) (cached p t i + 1)

def tally (vs : List Verdict) :=
  [vs.countP (· == .correct), vs.countP (· == .rejected), vs.countP (· == .wrong)]

def counts (p q t : Doc) (xs : List Nat) :=
  tally (xs.map (probe p q t ⟨1, q ++ t⟩))

/-- Identical content at a stale position includes the case of duplicates
without any collision. An out-of-range position always fails the check. -/
def matchesOld (p q t : Doc) (i : Nat) :=
  decide ((q ++ t)[p.length+i]? = t[i]?)

private theorem complement (p : Nat → Bool) (xs : List Nat) :
    xs.countP (fun i => !p i) = xs.length - xs.countP p := by
  induction xs with
  | nil => rfl
  | cons i is ih =>
    have : is.countP p ≤ is.length := List.countP_le_length
    cases e : p i <;> simp [List.countP_cons,e,ih] <;> omega

/-- xs contains suffix offsets. The entire set of old anchors loses
its targets under a nonzero displacement. Only some errors are visible. -/
theorem count_exact (p q t : Doc) (xs : List Nat) (valid : ∀ i ∈ xs, i < t.length) :
    let hits := xs.countP (matchesOld p q t)
    counts p q t xs =
      if p.length = q.length then [xs.length,0,0] else [0,xs.length-hits,hits] := by
  have point (i : Nat) (h : i ∈ xs) :
      probe p q t ⟨1,q ++ t⟩ i =
        if p.length = q.length then .correct
        else if matchesOld p q t i then .wrong else .rejected := by
    have seen : t[i]? = some (cached p t i) := by
      simp [cached, suffix, List.getElem?_eq_getElem (valid i h)]
    rw [probe, stale _ _ _ _ _ _ _ seen (by omega)]
    simp [matchesOld,seen]
  simp only [counts, tally, List.countP_map]
  by_cases eq : p.length = q.length
  · simp only [eq, if_true, List.cons.injEq, and_true]
    refine ⟨List.countP_eq_length.mpr ?_,List.countP_eq_zero.mpr ?_,List.countP_eq_zero.mpr ?_⟩ <;>
      intro i h <;> simp [Function.comp, point i h, eq]
  · simp only [if_neg eq, List.cons.injEq, and_true]
    rw [← complement]
    refine ⟨List.countP_eq_zero.mpr ?_,List.countP_congr ?_,List.countP_congr ?_⟩ <;>
      intro i h <;> cases he : matchesOld p q t i <;> simp [Function.comp, point i h, eq, he]

/-- Process one stale request after another, even after a refusal.
Audit each against the state immediately before it, not a repaired state. -/
def serial (p q t : Doc) (s : Snapshot) : List Nat → List Verdict
  | [] => []
  | i :: xs =>
    let old := cached p t i
    probe p q t s i :: serial p q t (after s (.row (p.length+i) old (old+1))) xs

private theorem disjoint (p q t : Doc) (base s : Snapshot) (xs : List Nat)
    (unique : xs.Nodup)
    (same : ∀ i ∈ xs, s.doc[p.length+i]? = base.doc[p.length+i]?) :
    serial p q t s xs = xs.map (probe p q t base) := by
  induction xs generalizing s with
  | nil => rfl
  | cons i xs ih =>
    obtain ⟨apart,rest⟩ := List.nodup_cons.mp unique
    rw [serial,List.map_cons]
    congr 1
    · simp only [probe, classify _ _ _ _ _ (Nat.ne_of_lt (Nat.lt_succ_self _)),
        same i (by simp)]
    · refine ih _ rest ?_
      intro j hj
      have ne : i ≠ j := fun e => apart (e ▸ hj)
      exact (RowLocal.independent (show p.length+i ≠ p.length+j by omega)
        _ _ s).trans (same j (List.mem_cons_of_mem _ hj))

/-- Distinct cached offsets preserve one another's checks, even if some
requests are accepted at the wrong row. No final-file guarantee follows. -/
theorem serial_eq (p q t : Doc) (xs : List Nat) (unique : xs.Nodup) :
    tally (serial p q t ⟨1,q ++ t⟩ xs) = counts p q t xs := by
  rw [disjoint p q t ⟨1,q ++ t⟩ _ xs unique (by intros; rfl)]
  rfl

/-- A single duplicate inserted before arbitrarily many equal lines can
redirect every pending command with no refusal. -/
theorem all_wrong (a n : Nat) :
    counts [] [a] (List.replicate n a) (List.range n) = [0,0,n] := by
  have valid (i : Nat) (h : i ∈ List.range n) : i < (List.replicate n a).length := by
    simpa using h
  have full : (List.range n).countP (matchesOld [] [a] (List.replicate n a)) =
      (List.range n).length := by
    apply List.countP_eq_length.mpr
    intro i hi
    have lt := List.mem_range.mp hi
    have lt' : i < n+1 := by omega
    simp [matchesOld, ← List.replicate_succ, List.getElem?_replicate, lt, lt']
  rw [count_exact _ _ _ _ valid]
  simp [full]

/-- Deleting a prefix at least as long as the surviving suffix puts
every old coordinate beyond the new end. -/
theorem all_rejected (p t : Doc) (short : t.length ≤ p.length) (cut : 0 < p.length) :
    counts p [] t (List.range t.length) = [0,t.length,0] := by
  have none : (List.range t.length).countP (matchesOld p [] t) = 0 := by
    apply List.countP_eq_zero.mpr
    intro i hi
    have gone : t.length ≤ p.length+i := by omega
    simp [matchesOld, List.getElem?_eq_none gone, List.getElem?_eq_getElem (List.mem_range.mp hi)]
  rw [count_exact _ _ _ _ (by simp)]
  simp [none, Nat.ne_of_gt cut]

/-! Credential provenance and row resolution are separate. The caller
knows the displacement below. It can move an existing content credential,
but may have to obtain a new credential under a coordinate-bound policy.
Neither policy promises that acknowledgements include a fresh credential. -/

inductive Scope where
  | content | coordinate
  deriving DecidableEq, Repr

def stamp (scope : Scope) (i old : Nat) : Option Nat × Nat :=
  (if scope = .coordinate then some i else none, old)

theorem stamp_iff (scope : Scope) (i j old v : Nat) :
    stamp scope i old = stamp scope j v ↔
      (scope = .content ∨ i = j) ∧ old = v := by
  cases scope <;> simp [stamp]

/-- No observation of the new document in this caller. -/
def carry (scope : Scope) (i j old v : Nat) : Option Command :=
  if stamp scope i old = stamp scope j old then some (.row j old v) else none

theorem rebind (scope : Scope) (p q t : Doc) (rev i old v : Nat) (seen : t[i]? = some old) :
    (carry scope (p.length+i) (q.length+i) old v).map
      (fun cmd => judge ((q ++ t).set (q.length+i) v) ⟨⟨rev,q ++ t⟩,cmd⟩) =
      if scope = .content ∨ p.length = q.length then some .correct else none := by
  simp only [carry, stamp_iff, and_true, Nat.add_right_cancel_iff]
  split <;> simp [judge, Event.ack, Event.result, after, reply, Reply.toolError,
    RowLocal.attempt, suffix, seen]

def issued (scope : Scope) (d : Doc) (i : Nat) := d[i]?.map (stamp scope i)

/-- Count missing credentials for demanded offsets only. Use distinct
offsets for procurement. There is no charge here for unused stale rows. -/
def refreshes (scope : Scope) (p q t : Doc) (xs : List Nat) : Nat :=
  xs.countP fun i =>
    decide (issued scope (p ++ t) (p.length+i) ≠ issued scope (q ++ t) (q.length+i))

theorem refresh_count (scope : Scope) (p q t : Doc) (xs : List Nat)
    (valid : ∀ i ∈ xs, i < t.length) :
    refreshes scope p q t xs =
      if scope = .content ∨ p.length = q.length then 0 else xs.length := by
  unfold refreshes
  split
  · apply List.countP_eq_zero.mpr
    intro i hi
    simp only [issued, suffix, List.getElem?_eq_getElem (valid i hi)]
    simp [stamp_iff, *]
  · apply List.countP_eq_length.mpr
    intro i hi
    simp only [issued, suffix, List.getElem?_eq_getElem (valid i hi)]
    simp [stamp_iff, *]

theorem examples :
    counts [1] [1,4] [2,3] [0,1] = [0,2,0] ∧
    counts [1] [1,2] [2,3] [0,1] = [0,1,1] ∧
    counts [1,2] [1] [2,2,3] [0,1,2] = [0,2,1] ∧
    counts [1,2] [4,5] [2,3] [0,1] = [2,0,0] ∧
    refreshes .content [1] [1,2] [2,3] [0,1] = 0 ∧
    refreshes .coordinate [1] [1,2] [2,3] [0,1] = 2 := by
  decide

end H32.AnchorShift
