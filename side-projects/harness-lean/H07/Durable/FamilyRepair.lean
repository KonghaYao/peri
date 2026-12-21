import H07.Durable.Family
import H07.Durable.FamilyResult
import H07.Durable.FamilyRetry

namespace DurableFamily
open H07.Durable.Family H07.Durable.Routing

def patched (j : Job) (a : Attempt) : Job := { j with coldBody := recovered a }

theorem completed_iff (j : Job) (a : Attempt)
    (ok : Eligible j.plan j.child j.visit j.parent) (stable : Stable a.prior a.after) :
    Equivalent (patched j a) ↔ Ready a j.result :=
  (equivalent_iff (j := patched j a) ok).trans (sends_iff _ _ stable)

theorem one_copy (j : Job) (a : Attempt)
    (ok : Eligible j.plan j.child j.visit j.parent) (stable : Stable a.prior a.after)
    (ready : Ready a j.result) (xs : List Action) :
    let d := (run (patched j a) (start false) xs).disk
    d.mq.toList ++ d.history =
      if d.childResult.isSome then [notice j false] else [] := by
  have source := (sends_iff _ _ stable).mpr ready
  have h := prefix_shape (j := patched j a) ok xs
  generalize run (patched j a) (start false) xs = s at *
  cases h <;> simp [queued, start, handed, closed, notice, patched, source]

theorem recovered_three_crashes :
    let s := run (patched fixture sample) (start false)
      [.crash, .commit, .crash, .take, .request, .crash, .request, .answer]
    s.disk = (run fixture (start false) control).disk ∧ s.requests = 2 ∧
    s.disk.parentAnswer = some "parent-read-73491" := by decide

open H07.Durable.FamilyRetry

/-- Each failed write or duplicate may propose a different result. Only the
first accepted write has to satisfy the implementation's turn and text rules. -/
theorem winner_iff {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Event) (a : Attempt) (stable : Stable a.prior a.after)
    (winner : first xs = some (recovered a))
    (done : (execute j xs).disk.parentAnswer ≠ none) :
    (execute j xs).disk = (run j (start false) control).disk ↔
      (execute j xs).cold = false ∨ Ready a j.result := by
  rw [H07.Durable.FamilyRetry.same_iff ok xs done, winner, Option.some.injEq,
      sends_iff a _ stable]

theorem winner_copy {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Event) (a : Attempt) (stable : Stable a.prior a.after)
    (winner : first xs = some (recovered a)) (ready : Ready a j.result) :
    let d := (execute j xs).disk
    d.mq.toList ++ d.history = [notice j false] := by
  have h := DurableFamily.one_copy j a ok stable ready (actions xs)
  have saved : (execute j xs).disk.childResult.isSome = true := by
    rw [execute, commit_flag ok, winner]
    rfl
  rw [collapse ok xs, winner] at saved ⊢
  exact h.trans (if_pos saved)

/-- A crash after saving an answer but before settling it can leave the next
attempt with an identical snapshot. Even a later correct reply cannot change
the first committed, reference-only notification. -/
theorem unchanged_winner {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (xs : List Event) (a : Attempt) (same : a.after = a.prior)
    (winner : first xs = some (recovered a))
    (cold : (execute j xs).cold = true)
    (done : (execute j xs).disk.parentAnswer ≠ none) :
    (execute j xs).disk ≠ (run j (start false) control).disk := by
  have empty : recovered a = none := by simp [recovered, same, DurableFamily.unchanged]
  intro eq
  have h := (H07.Durable.FamilyRetry.same_iff ok xs done).mp eq
  simp [cold, winner, empty] at h

/-- Lost parent requests and conflicting late callbacks after handoff. -/
def losses : List (Option String) → List Event
  | [] => []
  | b :: rest => .request :: .crash :: .commit b :: losses rest

theorem lost_requests (j k : Job) (bs : List (Option String)) (m : Nat) :
    (losses bs).foldl (advance j) (handed k true m false) =
      handed k true (m + bs.length) false := by
  induction bs generalizing m with
  | nil => rfl
  | cons b bs ih =>
    change (losses bs).foldl (advance j) (handed k true (m + 1) false) = _
    rw [ih, List.length_cons, Nat.add_assoc, Nat.add_comm 1]

/-- Non-vacuous traces for every number of interrupted parent requests. -/
theorem unbounded_requests {j : Job} (ok : Eligible j.plan j.child j.visit j.parent)
    (a : Attempt) (stable : Stable a.prior a.after) (ready : Ready a j.result)
    (bs : List (Option String)) :
    let xs := [.crash, .commit (recovered a), .take] ++ losses bs ++ [.request, .answer]
    let s := execute j xs
    s.disk = (run j (start false) control).disk ∧ s.requests = bs.length + 1 := by
  have body := (sends_iff a _ stable).mpr ready
  let k : Job := { j with coldBody := some j.result }
  have go : (advance j (start true) (.commit (recovered a))) = queued k true := by
    rw [body]
    exact commit_route (j := k) ok true
  simp only [execute, List.foldl_append, List.foldl_cons, List.foldl_nil]
  rw [show advance j (start false) .crash = start true from rfl, go]
  have runLosses := lost_requests j k bs 0
  rw [show advance j (queued k true) .take = handed k true 0 false from rfl, runLosses]
  simp [advance, step, handed, closed, notice, k, baseline]

end DurableFamily
