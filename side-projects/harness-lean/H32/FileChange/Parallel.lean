import H32.FileChange.Project

/-! Each job linearizes once. A wave admits any ordering of these points.
The independence test permits shared read-only files and includes copy
sources and revision guards. It is sufficient, not necessary. -/
namespace H32.FileChange.Parallel

def Independent (a b : Job) : Prop :=
  (∀ p ∈ a.writes, p ∉ b.deps) ∧ (∀ p ∈ b.writes, p ∉ a.deps)

instance (a b : Job) : Decidable (Independent a b) := by
  unfold Independent
  infer_instance

theorem symm {a b : Job} (h : Independent a b) : Independent b a := ⟨h.2,h.1⟩

private theorem unchanged (s : Project) (a b : Job) (h : Independent a b) :
    b.ack (a.after s) = b.ack s ∧ ∀ p ∈ b.writes, b.after (a.after s) p = b.after s p := by
  apply b.locality
  intro p seen
  exact a.frame s p (fun hp => h.1 p hp seen)

/-- Compare by job, not by arrival position. Rejections participate too. -/
theorem commute (s : Project) (a b : Job) (h : Independent a b) :
    b.after (a.after s) = a.after (b.after s) ∧
    b.ack (a.after s) = b.ack s ∧ a.ack (b.after s) = a.ack s := by
  obtain ⟨rb,wb⟩ := unchanged s a b h
  obtain ⟨ra,wa⟩ := unchanged s b a (symm h)
  refine ⟨?_,rb,ra⟩
  funext p
  by_cases ha : p ∈ a.writes
  · have hb : p ∉ b.writes := fun x => h.2 p x (a.readsWrite p ha)
    rw [b.frame _ p hb,wa p ha]
  · rw [a.frame _ p ha]
    by_cases hb : p ∈ b.writes
    · exact wb p hb
    · rw [b.frame _ p hb,a.frame _ p ha,b.frame _ p hb]

def finish (s : Project) (xs : List Job) :=
  xs.foldl (fun t j => j.after t) s

def reported (s : Project) : List Job → List (Job × Ack)
  | [] => []
  | j :: js => (j,j.ack s) :: reported (j.after s) js

theorem sameReceipts (s : Project) (xs : List Job) (safe : xs.Pairwise Independent) :
    reported s xs = xs.map fun j => (j,j.ack s) := by
  induction xs generalizing s with
  | nil => rfl
  | cons j js ih =>
    obtain ⟨apart,tail⟩ := List.pairwise_cons.mp safe
    rw [reported,ih _ tail,List.map_cons]
    congr 1
    apply List.map_congr_left
    intro k hk
    rw [(unchanged s j k (apart k hk)).1]

theorem sameFinal (s : Project) {xs ys : List Job}
    (safe : xs.Pairwise Independent) (perm : xs.Perm ys) :
    finish s xs = finish s ys := by
  induction perm generalizing s with
  | nil => rfl
  | cons j _ ih =>
    exact ih _ (List.pairwise_cons.mp safe).2
  | swap a b rest =>
    have h : Independent b a := (List.pairwise_cons.mp safe).1 a (by simp)
    simp only [finish,List.foldl_cons,(commute s b a h).1]
  | trans pq _ ih jk =>
    exact (ih s safe).trans (jk s (pq.pairwise safe symm))

/-- Same final project and multiset of job-specific receipts. Intermediate
observations of a partly finished wave are deliberately excluded. -/
theorem wave (s : Project) {xs ys : List Job}
    (safe : xs.Pairwise Independent) (perm : xs.Perm ys) :
    finish s xs = finish s ys ∧ (reported s xs).Perm (reported s ys) := by
  refine ⟨sameFinal s safe perm,?_⟩
  rw [sameReceipts s xs safe,sameReceipts s ys (perm.pairwise safe symm)]
  exact perm.map _

theorem outside (s : Project) (xs : List Job) (p : Path)
    (untouched : ∀ j ∈ xs, p ∉ j.writes) : finish s xs p = s p := by
  induction xs generalizing s with
  | nil => rfl
  | cons j js ih =>
    exact (ih (j.after s) (fun y hy => untouched y (by simp [hy]))).trans
      (j.frame _ _ (untouched j (by simp)))

private def src : Project := fun p => ⟨0,if p = 0 then some [7] else none⟩
private def cloneTo (p : Path) : Job := ⟨[],[⟨p,.copy 0⟩]⟩
private def erase : Job := ⟨[],[⟨0,.remove⟩]⟩
private def create (v : Nat) : Job := ⟨[],[⟨2,.create [v]⟩]⟩

/-- Shared reads are safe. A reader between the two publications can
still see different states, even though both jobs succeed. -/
theorem shared :
    Independent (cloneTo 1) (cloneTo 2) ∧
    ((cloneTo 1).ack src).wrote ∧ ((cloneTo 2).ack src).wrote ∧
    (finish src [cloneTo 1] 1).body = some [7] ∧
    (finish src [cloneTo 2] 1).body = none := by decide +kernel

/-- Different destinations do not guarantee independence. Removing the
source before the copy changes both the receipt and the final project. -/
theorem readConflict :
    (cloneTo 1).writes = [1] ∧ erase.writes = [0] ∧
    ¬ Independent (cloneTo 1) erase ∧
    ((cloneTo 1).ack src).wrote ∧ ¬ ((cloneTo 1).ack (erase.after src)).wrote ∧
    (finish src [cloneTo 1,erase] 1).body = some [7] ∧
    (finish src [erase,cloneTo 1] 1).body = none := by decide +kernel

theorem writeConflict :
    ¬ Independent (create 3) (create 4) ∧
    (finish src [create 3,create 4] 2).body = some [3] ∧
    (finish src [create 4,create 3] 2).body = some [4] := by decide +kernel

/-- Exponentially many cuts, no enumeration of interleavings. The
initial and final states are included, as are cuts after a refusal. -/
def allCuts (inv : Project → Bool) (s : Project) : List Job → Bool
  | [] => inv s
  | j :: js => allCuts inv s js && allCuts inv (j.after s) js

theorem allCuts_iff (inv : Project → Bool) (s : Project) (xs : List Job) :
    allCuts inv s xs ↔ ∀ ys, ys.Sublist xs → inv (finish s ys) := by
  induction xs generalizing s with
  | nil => simp [allCuts,finish]
  | cons j js ih =>
    rw [allCuts,Bool.and_eq_true,ih,ih]
    constructor
    · rintro ⟨skip,take⟩ ys sub
      cases sub with
      | cons _ tail => exact skip ys tail
      | cons₂ _ tail => exact take _ tail
    · exact fun h => ⟨fun ys sub => h ys (.cons j sub),
        fun ys sub => h (j :: ys) (.cons₂ j sub)⟩

theorem allCuts_perm (inv : Project → Bool) (s : Project) {xs ys zs : List Job}
    (safe : xs.Pairwise Independent) (ok : allCuts inv s xs)
    (sub : ys.Sublist xs) (perm : ys.Perm zs) : inv (finish s zs) := by
  rw [← sameFinal s (safe.sublist sub) perm]
  exact (allCuts_iff ..).mp ok _ sub

/-- With pairwise independence these are exactly the observable prefixes
of schedules, including a run that stops between any two publications. -/
theorem allCuts_prefix (inv : Project → Bool) (s : Project) (xs : List Job)
    (safe : xs.Pairwise Independent) :
    allCuts inv s xs ↔ ∀ ys rest, xs.Perm (ys ++ rest) → inv (finish s ys) := by
  constructor
  · intro ok ys rest perm
    obtain ⟨_,order,sub⟩ := List.exists_perm_sublist (List.sublist_append_left ys rest) perm.symm
    exact allCuts_perm inv s safe ok sub order
  · intro ok
    apply (allCuts_iff ..).mpr
    intro ys sub
    obtain ⟨rest,perm⟩ := sub.exists_perm_append
    exact ok ys rest perm

/-- Both orders finish in sync, but neither preserves synchronization
after the first publication. One two-path publication preserves it. -/
theorem coupled :
    let s : Project := fun p => ⟨0,if p < 2 then some [7] else none⟩
    let sync := fun t : Project => (t 0).body == (t 1).body
    let change := fun i => Change.mk i (.modify (.literal [7] [8] false))
    let a : Job := ⟨[],[change 0]⟩
    let b : Job := ⟨[],[change 1]⟩
    let both : Job := ⟨[],[change 0,change 1]⟩
    Independent a b ∧ sync s ∧ sync (finish s [a,b]) ∧ sync (finish s [b,a]) ∧
    (finish s [a,b] 0).body = some [8] ∧ (finish s [b,a] 0).body = some [8] ∧
    ¬ sync (a.after s) ∧ ¬ sync (b.after s) ∧ ¬ allCuts sync s [a,b] ∧
    allCuts sync s [both] ∧ (both.after s 0).body = some [8] := by decide +kernel

end H32.FileChange.Parallel
