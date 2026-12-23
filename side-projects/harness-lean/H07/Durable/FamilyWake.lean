import H07.MQ

/-! H07.5.6. A late callback *after* the child is terminal. The direct parent
exists, all rows belong to it, and inputs are valid. We project only the
parent's durable result rows by delivery ID. No deletion, suppression, rewind,
independent writer or new Active claim. The basic callback has no intervening
writer. receive_between separately covers a non-suppressing Receive between
the terminal transaction and the parent's wake.

Neither a task preview nor a work intent is a durable result row. A live
parent here means wake_live_parent reaches ordinary enqueue. The model does
not establish that a second caller with a fresh seed can pass admission. -/
namespace H07.Durable.FamilyWake

open H07.MQ

inductive Backend where
  | sqlite | remote
  deriving DecidableEq

/-- Already terminal. Both stores return Existing for a landed ID (even
when the reply object carries different input). For a missing ID, SQLite's
settled_without_write returns Existing, remote readback reports Conflict. -/
def finalize (db : Backend) (c : Cell) : MQ.Result :=
  if db = .remote ∧ c = empty then .conflict else .existing

structure Outcome where
  settlement : MQ.Result
  wake : Option MQ.Result
  rows : Cell
  deriving DecidableEq

/-- Only the second call, queue.enqueue, can write a result in this window.
Its input is the caller's candidate, not a read of the original payload. -/
def wake (r : MQ.Result) (live : Bool) (c : Cell) (b : Body) (stamp : Nat) : Outcome :=
  if r = .existing ∧ live then
    let next := MQ.step c (.enqueue b stamp)
    ⟨r, some next.2, next.1⟩
  else ⟨r, none, c⟩

def callback (db : Backend) (live : Bool) (c : Cell) (b : Body) (stamp : Nat) : Outcome :=
  wake (finalize db c) live c b stamp

def queued (b : Body) (stamp : Nat) : Cell := ⟨some ⟨b, stamp⟩, none⟩

def handed (b : Body) : Cell := ⟨none, some (b.thread, b.payload)⟩

theorem pending_replay (db : Backend) (old new : Body) (t u : Nat) :
    callback db true (queued old t) new u =
      ⟨.existing, some (if old = new then .existing else .conflict), queued old t⟩ := by
  by_cases eq : old = new
  · subst new
    simp [callback, wake, finalize, queued, empty, MQ.existing]
  · simp [callback, wake, finalize, queued, empty, MQ.pending_conflict t u eq, eq]

/-- For Defer + SubAgentComplete the history check does not compare bodies. -/
theorem history_replay (db : Backend) (old new : Body) (u : Nat)
    (same : old.thread = new.thread) (kind : new.kind = .terminal) :
    callback db true (handed old) new u =
      ⟨.existing, some .alreadyHandedOff, handed old⟩ := by
  simp [callback, wake, finalize, handed, empty, MQ.step, same, kind]

theorem receive_keeps_id (old : Body) (t : Nat) :
    MQ.step (queued old t) (.receive old.thread t false) =
      (handed old, .committed old) := by
  simp [MQ.step, queued, handed]

/-- Finalize observed the old pending row. The parent consumed it before
the wake. Even then an incoming terminal payload cannot refill the queue. -/
theorem receive_between (db : Backend) (old new : Body) (t u : Nat)
    (same : old.thread = new.thread) (kind : new.kind = .terminal) :
    let c := queued old t
    let r := finalize db c
    let after := (MQ.step c (.receive old.thread t false)).1
    wake r true after new u = ⟨.existing, some .alreadyHandedOff, handed old⟩ := by
  have unchanged : finalize db (queued old t) = finalize db (handed old) := by
    simp [finalize, queued, handed, empty]
  simp only [receive_keeps_id, unchanged]
  exact history_replay db old new u same kind

/-- Even a changed payload or timestamp cannot replace a landed row. -/
theorem landed (db : Backend) (live : Bool) (c : Cell) (b : Body) (u : Nat)
    (present : c ≠ empty) : (callback db live c b u).rows = c := by
  cases live
  · simp [callback, wake]
  rcases c with ⟨p, _ | ⟨owner, payload⟩⟩
  · cases p with
    | none => exact (present rfl).elim
    | some r => simp [callback, wake, finalize, present, MQ.step, apply_ite Prod.fst]
  · simp [callback, wake, finalize, present, MQ.step, apply_ite Prod.fst]

/-- Arbitrarily many late callbacks for this ID may supply different bodies.
The bound parent and child and a stable seed suffice for a stable ID. -/
theorem replay_trace (db : Backend) (c : Cell) (present : c ≠ empty)
    (xs : List (Bool × Body × Nat)) :
    xs.foldl (fun s x => (callback db x.1 s x.2.1 x.2.2).rows) c = c := by
  induction xs with
  | nil => rfl
  | cons x xs ih => rw [List.foldl_cons, landed db _ _ _ _ present, ih]

abbrev Rows := Nat → Cell

/-- Delivery IDs index independent MQ cells in one fixed parent. -/
def deliver (db : Backend) (live : Bool) (s : Rows) (id : Nat) (b : Body) (u : Nat) : Rows :=
  fun k => if k = id then (callback db live (s k) b u).rows else s k

theorem change_iff (db : Backend) (live : Bool) (s : Rows) (id : Nat) (b : Body) (u : Nat) :
    deliver db live s id b u ≠ s ↔ db = .sqlite ∧ live = true ∧ s id = empty := by
  by_cases h : s id = empty
  · cases db <;> cases live
    · simp [deliver, callback, wake, funext_iff]
    · refine iff_of_true ?_ (by simp [h])
      intro he
      have atId := congrFun he id
      simp [deliver, h, callback, wake, finalize, MQ.step, empty] at atId
    · simp [deliver, callback, wake, funext_iff]
    · have unchanged : deliver .remote true s id b u = s := by
        funext k
        by_cases same : k = id
        · subst k
          simp [deliver, h, callback, wake, finalize]
        · simp [deliver, same]
      simp [unchanged]
  · have unchanged : deliver db live s id b u = s := by
      funext k
      by_cases same : k = id
      · subst k
        simp [deliver, landed db live _ b u h]
      · simp [deliver, same]
    simp [unchanged, h]

/-- Starting with only the winner's row, any change needs a different seed.
No injectivity assumption on the fixed parent/child delivery-ID function. -/
theorem fresh_seed_required (key : Nat → Nat) (first late : Nat) (winner : Cell)
    (present : winner ≠ empty) (db : Backend) (live : Bool) (b : Body) (u : Nat)
    (changed : let s : Rows := fun k => if k = key first then winner else empty
               deliver db live s (key late) b u ≠ s) :
    db = .sqlite ∧ live = true ∧ key late ≠ key first ∧ late ≠ first := by
  obtain ⟨store, online, vacant⟩ := (change_iff ..).mp changed
  have different : key late ≠ key first := by
    intro same
    simp [same, present] at vacant
  exact ⟨store, online, different, fun eq => different (congrArg key eq)⟩

/-- Interface counterexample with a second callback and distinct IDs.
The existing row at 7 survives and the normal wake inserts another at 8.
Remote rejects the missing ID before a wake can occur. -/
theorem two_pending :
    let a : Body := ⟨0, 41, 0, .terminal⟩
    let b : Body := ⟨0, 42, 0, .terminal⟩
    let s : Rows := fun k => if k = 7 then queued a 1 else empty
    let out := deliver .sqlite true s 8 b 2
    out 7 = queued a 1 ∧ out 8 = queued b 2 ∧
    callback .sqlite true (s 8) b 2 = ⟨.existing, some .inserted, queued b 2⟩ ∧
    callback .remote true (s 8) b 2 = ⟨.conflict, none, empty⟩ := by
  decide

end H07.Durable.FamilyWake
