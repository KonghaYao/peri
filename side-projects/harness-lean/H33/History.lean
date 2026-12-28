import H07.Core

/-! Compare the target set with the marks actually applied. Positions are
user ordinals after grouping. Each user is represented by one cacheability
bit. All fallback searches use the original target set (not prior winners). -/
namespace H33.History
open H07.Prefix

def targets (xs : List Bool) := (List.range xs.length).filter (mark xs.length)
def eligible (xs : List Bool) (i : Nat) := xs[i]?.getD false

def fallback (xs : List Bool) (i : Nat) : List Nat :=
  ((List.range i).reverse.filter fun j =>
    eligible xs j && !((targets xs).contains j)).take 1

def place (xs : List Bool) (i : Nat) :=
  if eligible xs i then [i] else fallback xs i

def applied (xs : List Bool) :=
  (List.range xs.length).filter fun j => ((targets xs).flatMap (place xs)).contains j

theorem placed_eligible {xs : List Bool} {i j : Nat} (h : j ∈ place xs i) :
    eligible xs j = true := by
  unfold place at h
  split at h
  · rename_i yes
    simpa [List.mem_singleton.mp h] using yes
  · exact (Bool.and_eq_true_iff.mp (List.mem_filter.mp (List.mem_of_mem_take h)).2).1

/-- The old theorem's "every user eligible" is sufficient. Exactly the
selected users must be eligible for equality of the two sets of ordinals. -/
theorem exact_targets (xs : List Bool) :
    applied xs = targets xs ↔ ∀ i ∈ targets xs, eligible xs i = true := by
  constructor
  · intro eq i hi
    rw [← eq] at hi
    obtain ⟨_, _, h⟩ := List.mem_flatMap.mp (List.contains_iff_mem.mp (List.mem_filter.mp hi).2)
    exact placed_eligible h
  · intro ok
    have flatten : ∀ ts : List Nat, (∀ i ∈ ts, eligible xs i = true) →
        ts.flatMap (place xs) = ts := by
      intro ts
      induction ts with
      | nil => intro _; rfl
      | cons i is ih =>
        intro good
        simp [place, good i (by simp), ih (fun j h => good j (by simp [h]))]
    unfold applied
    rw [flatten _ ok]
    suffices (List.range xs.length).filter (fun j => (targets xs).contains j) =
        (List.range xs.length).filter (mark xs.length) from this
    apply List.filter_congr
    intro i hi
    apply Bool.eq_iff_iff.mpr
    simp [targets, List.mem_range.mp hi]

theorem positive :
    targets [true,false,true,true] = [0,2,3] ∧
    applied [true,false,true,true] = [0,2,3] := by decide

theorem moved :
    targets [true,true,false,true] = [0,2,3] ∧
    applied [true,true,false,true] = [0,1,3] ∧
    applied [true,true,false,false] = [0,1] := by decide

/-- A concrete reachable-in-model input to the old conditional theorem. -/
theorem marker_example :
    lcp (tagged ["a","b","c"]) (tagged ["a","b","c","d"]) = 1 :=
  marker_break ["a","b","c"] ["d"] (by decide) (by decide)

open H07.LongContext

def plan (limit budget : Nat) (sizes : List Nat) : List Nat :=
  let rows := sizes.zipIdx.map fun (b, i) => { record (i+1) with bytes := b }
  match rows with
  | [] => [0,0]
  | x :: xs => [count (limit-1) budget x xs, (hasMore (limit-1) budget x xs).toNat]

theorem edge :
    plan 2 3 [2,1,1] = [2,1] ∧ plan 2 0 [1,1] = [1,1] ∧
      plan 2 3 [2,1] = [2,0] := by decide

open H07.Durable.Context H07.Core

/-- Positive control with actual growth and different page limits. The
prefix includes two old rows even though the first read has one row per page. -/
theorem paged_example :
    let xs := [record 1, record 2]
    let ys := xs ++ [record 3]
    let s := simple (xs.map Row.payload)
    let changes : List Update := [⟨[(record 3).payload], clean⟩]
    let p := Layout.mk ["Read"] ["rules"] []
    let emit := fun v : Entry × Flags => [v.1.body]
    let a := request p emit (pagedView s xs 0 1)
    let b := request p emit (pagedView (changes.foldl applyUpdate s) ys 1 2)
    a.length = 4 ∧ b.length = 5 ∧ lcp a b = a.length := by
  intro xs ys s changes p emit a b
  refine ⟨rfl, rfl, ?_⟩
  exact paged_prefix s changes xs ys rfl rfl
    (simple_separated _) (simple_separated _) (fun _ _ => rfl) 0 1 1 2 p emit

end H33.History
