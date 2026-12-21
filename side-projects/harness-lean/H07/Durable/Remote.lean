import H07.Durable.Admission
import H07.Durable.Stop

/-!
Two independent native ACP processes, each with a stable machine UUID.
The thread belongs to one known, immutable workspace on one machine.
Model fresh session/resume observations, not migration or a running tool.
-/
namespace H07.Durable.Remote
open H07.Durable.Admission
open DurableRecovery

structure Attempt where
  machine : Nat
  entry : Entry

/-- In the successful history projection, a foreign binding forces view-only
even when every other check would have permitted recovery. An error instead
of a history projection creates no new admission and needs no event. -/
def canRecover (owner : Nat) (x : Attempt) : Bool :=
  candidate { x.entry with viewOnly := x.entry.viewOnly || decide (x.machine ≠ owner) }

theorem criterion (owner : Nat) (x : Attempt) :
    canRecover owner x = true ↔ x.machine = owner ∧ Eligible x.entry := by
  by_cases h : x.machine = owner
  · simp [canRecover, h, candidate_iff]
  · simp [canRecover, h, candidate]

/-- At most one distinct machine is eligible, not at most one request. -/
theorem same_machine {owner : Nat} {x y : Attempt}
    (a : canRecover owner x = true) (b : canRecover owner y = true) :
    x.machine = y.machine :=
  ((criterion owner x).mp a).1.trans ((criterion owner y).mp b).1.symm

/-- Deleting an arbitrary prefix (e.g. after the original process dies)
cannot unblock an outsider while the saved owner is unchanged. -/
theorem no_foreign_resume (owner machine : Nat) (other : machine ≠ owner)
    (xs : List Entry) :
    (xs.filter fun e => canRecover owner ⟨machine, e⟩) = [] := by
  induction xs with
  | nil => rfl
  | cons e xs ih =>
    have h : canRecover owner ⟨machine, e⟩ = false := by
      simp [canRecover, other, candidate]
    simp [h, ih]

/-- Non-vacuity: a working root can be selected again on its original machine. -/
theorem owner_can_resume (m : Nat) :
    let e : Entry := ⟨true, true, true, false, false, true, .working,
                      .root, ⟨.working, false⟩⟩
    canRecover m ⟨m, e⟩ = true := by
  simp [canRecover, candidate, effective]

/-- Isolate only the DB predicate on the fixed active thread. A second
check after the first commit sees working and may also write working.
The two accepted commits are serial, with no release of the work intent.
There is no inference that two distinct machines can pass the earlier gate. -/
theorem serial_writes :
    Stop.run Stop.guarded ⟨.working, 0⟩ [.check, .write, .check, .write] =
      (⟨.working, 0⟩, [.selected, .accepted, .selected, .accepted]) := by
  decide

end H07.Durable.Remote
