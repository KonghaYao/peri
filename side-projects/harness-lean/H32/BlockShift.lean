import H32.Literal

/-! The ordinary literal command carries the whole old block, its
replacement and no coordinates. The decomposition L ++ S ++ R marks
the occurrence the task intends to keep tracking. -/
namespace H32.BlockShift

open Splice (Text)
open BatchResolve (Unique hits hit_iff singleton_iff)
open Schedule (step)

/-- Include starts crossing the boundary between the prefix and S. -/
def clear (l old : Text) : Bool :=
  (hits (l ++ old) old).all fun i => decide (l.length ≤ i)

private theorem before (l old r : Text) (i : Nat) (hi : i < l.length) :
    ((l ++ old ++ r).drop i).take old.length = ((l ++ old).drop i).take old.length := by
  have a : i ≤ (l ++ old).length := by rw [List.length_append]; omega
  have b : old.length ≤ ((l ++ old).drop i).length := by
    rw [List.length_drop, List.length_append]
    omega
  rw [List.drop_append_of_le_length a, List.take_append_of_le_length b]

private theorem later (l old r : Text) (i : Nat) :
    (l ++ old ++ r).drop (l.length + i) = (old ++ r).drop i := by
  rw [List.append_assoc, ← List.drop_drop, List.drop_left]

/-- Partition all candidate starts at the intended start. This criterion
allows both sides of the intended block to change arbitrarily. -/
theorem split (l old r : Text) :
    Unique (l ++ old ++ r) old ↔ clear l old ∧ Unique (old ++ r) old := by
  have atZero : ((old ++ r).drop 0).take old.length = old := by simp
  have atBlock : ((l ++ old ++ r).drop l.length).take old.length = old := by
    simp [List.append_assoc]
  simp only [clear, List.all_eq_true, decide_eq_true_eq]
  constructor
  · intro u
    refine ⟨?_,u.1,⟨0,atZero⟩,?_⟩
    · intro i hi
      by_cases h : l.length ≤ i
      · exact h
      have found := ((hit_iff ..).mp hi).2
      rw [← before l old r i (by omega)] at found
      exact (h (Nat.le_of_eq (u.2.2 _ _ atBlock found))).elim
    · intro i j hi hj
      rw [← later l old r i] at hi
      rw [← later l old r j] at hj
      exact Nat.add_left_cancel (u.2.2 _ _ hi hj)
  · rintro ⟨allowed,u⟩
    have only (i : Nat) (hi : ((l ++ old ++ r).drop i).take old.length = old) :
        i = l.length := by
      by_cases h : i < l.length
      · rw [before l old r i h] at hi
        exact (Nat.not_le.mpr h (allowed i ((hit_iff ..).mpr ⟨u.1,hi⟩))).elim
      · obtain ⟨j,rfl⟩ := Nat.exists_eq_add_of_le (Nat.le_of_not_lt h)
        rw [later] at hi
        rw [u.2.2 j 0 hi atZero, Nat.add_zero]
    exact ⟨u.1,⟨l.length,atBlock⟩,fun i j a b => (only i a).trans (only j b).symm⟩

/-- Changing the replacement text alone cannot resolve a failed search. -/
theorem rejected (doc old v : Text) :
    step doc (old,v) = none ↔ ¬ Unique doc old := by
  constructor
  · intro h u
    obtain ⟨i,hit⟩ := u.2.1
    have src := BatchResolve.split_at doc old 0 i (Nat.zero_le _) hit
    simp only [List.drop_zero,Nat.sub_zero] at src
    let post := doc.take i ++ v ++ doc.drop (i+old.length)
    have ok : step doc (old,v) = some post := (Schedule.step_iff ..).mpr ⟨u,_,_,src,rfl⟩
    rw [h] at ok
    contradiction
  · intro no
    cases h : step doc (old,v) with
    | none => rfl
    | some y => exact (no ((Schedule.step_iff ..).mp h).1).elim

/-- A surviving block is either rejected or changed at its intended
occurrence. The surviving suffix inherits its old uniqueness. -/
theorem shifted (p q old r v : Text) (ready : Unique (p ++ old ++ r) old) :
    step (q ++ old ++ r) (old,v) =
      if clear q old then some (q ++ v ++ r) else none := by
  have suffix := ((split ..).mp ready).2
  split
  · next h => exact Schedule.intended q r (old,v) ((split ..).mpr ⟨h,suffix⟩)
  · next h => exact (rejected ..).mpr fun u => h ((split ..).mp u).1

/-- The first write may insert or remove any number of atoms before
the second one. Re-evaluate even when the two old blocks are disjoint. -/
theorem pair (l a b gap old r v : Text)
    (first : Unique (l ++ a ++ (gap ++ old ++ r)) a)
    (second : Unique (l ++ a ++ (gap ++ old ++ r)) old) :
    let post := l ++ b ++ gap
    Schedule.run (l ++ a ++ (gap ++ old ++ r)) [(a,b),(old,v)] =
      if clear post old then some [post ++ old ++ r,post ++ v ++ r] else none := by
  have one := Schedule.intended l (gap ++ old ++ r) (a,b) first
  have ok : Unique (l ++ a ++ gap ++ old ++ r) old := by
    simpa only [List.append_assoc] using second
  have two := shifted (l ++ a ++ gap) (l ++ b ++ gap) old r v ok
  dsimp only
  rw [Schedule.run, one]
  simp only [bind, Option.some_bind, Schedule.run, ← List.append_assoc, two]
  split <;> rfl

/-- Deleting an initial prefix creates no new boundary inside the
remaining text. The old block is still the sole possible match. -/
theorem drop_front (removed l old r v : Text)
    (ready : Unique (removed ++ (l ++ old ++ r)) old) :
    step (l ++ old ++ r) (old,v) = some (l ++ v ++ r) := by
  apply Schedule.intended l r (old,v)
  refine ⟨ready.1,⟨l.length,by simp [List.append_assoc]⟩,?_⟩
  intro i j a b
  apply Nat.add_left_cancel (n := removed.length)
  apply ready.2.2 <;> rw [← List.drop_drop,List.drop_left] <;> assumption

/-- Any number of reads of an unchanged file can change the proposed
payload but cannot make a missing or ambiguous literal unique. -/
theorem retries (doc old : Text) (values : List Text) (bad : ¬ Unique doc old) :
    values.map (fun v => step doc (old,v)) = List.replicate values.length none := by
  induction values with
  | nil => rfl
  | cons v vs ih =>
    rw [List.map_cons, (rejected ..).mpr bad, ih, List.length_cons, List.replicate_succ]

/-- If the intended occurrence has been destroyed, any successful
stale command writes at a different start. -/
theorem elsewhere (doc old v result : Text) (i : Nat)
    (lost : (doc.drop i).take old.length ≠ old) (ok : step doc (old,v) = some result) :
    ∃ j, j ≠ i ∧ hits doc old = [j] ∧ Splice.apply? doc ⟨j,old,v⟩ = some result := by
  unfold step DualContext.execute at ok
  split at ok
  · next j h =>
    exact ⟨j,fun eq => lost (eq ▸ ((singleton_iff ..).mp h).1),h,ok⟩
  · contradiction

/-- Neither the old prefix nor the new prefix contains BB on its own.
In ABBBC the new match overlaps the surviving original one. -/
theorem crossing :
    hits [1,2] [2,2] = [] ∧ clear [1,2] [2,2] = false ∧
    step [1,2,2,3] ([2,2],[9,2]) = some [1,9,2,3] ∧
    step [1,2,2,3] ([1],[1,2]) = some [1,2,2,2,3] ∧
    hits [1,2,2,2,3] [2,2] = [1,2] ∧
    step [1,2,2,2,3] ([2,2],[9,2]) = none ∧
    step [1,2,2,2,3] ([2,2,3],[9,2,3]) = some [1,2,9,2,3] := by decide +kernel

/-- After insertion of a twin, BC still works while B alone fails.
A change to C alone produces the opposite result. -/
theorem context :
    Schedule.run [1,2,3] [([1],[1,2]),([2,3],[9,3])] =
      some [[1,2,2,3],[1,2,9,3]] ∧
    step [1,2,2,3] ([2],[9]) = none ∧
    step [1,2,4] ([2,3],[9,3]) = none ∧
    step [1,2,4] ([2],[9]) = some [1,9,4] := by decide +kernel

/-- The original B remains the target. Its C context is gone. A new
BC elsewhere absorbs the stale write without a tool error. -/
theorem redirected :
    let plan := [([2,3,4,5],[2,6,2,3]),([2,3],[9,3])]
    let task : Schedule.Task := ⟨[1,2,3,4,5],[1,9,6,2,3],[]⟩
    hits task.src [2,3] = [1] ∧ hits [1,2,6,2,3] [2,3] = [3] ∧
    Schedule.run task.src plan = some [[1,2,6,2,3],[1,2,6,9,3]] ∧
    Schedule.passes task plan = false := by decide +kernel

end H32.BlockShift
