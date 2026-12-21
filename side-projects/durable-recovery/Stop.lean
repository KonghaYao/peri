import Init

/-! H07.5.4. One stable, active thread. Observe committed storage operations.
A recovery check and its later working-intent operation are distinct events.
A pending count allows several previously authorized operations to arrive late.
There is no assumption of timely cancellation, process cleanup or a single owner. -/

namespace DurableRecovery.Stop

inductive Work where
  | idle | working | stopped
  deriving DecidableEq, Repr

structure State where
  work : Work
  pending : Nat
  deriving DecidableEq, Repr

inductive Action where
  | check                   -- fresh read through the ordinary recovery path
  | pending                 -- additional passive ticket, even from a stale read
  | write                   -- commit point for one earlier automatic admission
  | abandon                 -- failed or withdrawn without a durable change
  | stop                    -- successful stop commit, not receipt of the RPC
  | incoming                -- passive message with EnsureProcessing
  | settle                  -- normal settlement with no required messages left
  | crash                   -- all in-memory operations lost
  | explicit                -- one authorized reactivation committed
  | wait
  deriving DecidableEq, Repr

inductive Observation where
  | selected | accepted | denied | silent
  deriving DecidableEq, Repr

/-- Predicate evaluated on the row at the storage operation, never on a
snapshot taken during the earlier check. True authorizes the Working write. -/
abbrev Predicate := Work → Bool

def previous : Predicate := fun _ => true

def guarded : Predicate := fun w => w != .stopped

def step (p : Predicate) (s : State) : Action → State × Observation
  | .check =>
    if s.work = .working then (⟨s.work, s.pending + 1⟩, .selected)
    else (s, .silent)
  | .pending => (⟨s.work, s.pending + 1⟩, .silent)
  | .write =>
    if s.pending = 0 then (s, .silent)
    else if p s.work then (⟨.working, s.pending - 1⟩, .accepted)
    else (⟨s.work, s.pending - 1⟩, .denied)
  | .abandon => (⟨s.work, s.pending - 1⟩, .silent)
  | .stop => (⟨.stopped, s.pending⟩, .silent)
  | .incoming => (if s.work = .idle then ⟨.working, s.pending⟩ else s, .silent)
  | .settle => (if s.work = .working then ⟨.idle, s.pending⟩ else s, .silent)
  | .crash => (⟨s.work, 0⟩, .silent)
  | .explicit => (⟨.working, s.pending⟩, .silent)
  | .wait => (s, .silent)

def run (p : Predicate) (s : State) : List Action → State × List Observation
  | [] => (s, [])
  | a :: rest =>
    let (t, o) := step p s a
    let (u, os) := run p t rest
    (u, o :: os)

def initial : State := ⟨.idle, 0⟩

/-- No new positive recovery read after a committed stop and in the absence
of deliberate reactivation. Only the externally observable read is counted. -/
def NoReentry (p : Predicate) : Prop :=
  ∀ before after : List Action, Action.explicit ∉ after →
    let s := (run p initial (before ++ [.stop])).1
    Observation.selected ∉ (run p s after).2

theorem selected_iff (p : Predicate) (s : State) :
    (step p s .check).2 = .selected ↔ s.work = .working := by
  by_cases h : s.work = .working <;> simp [step, h]

theorem working_iff (p : Predicate) (s : State) :
    (step p s .write).2 = .accepted ↔ s.pending ≠ 0 ∧ p s.work = true := by
  by_cases h : s.pending = 0 <;> cases t : p s.work <;> simp [step, h, t]

/-- Exact change in behavior of the automatic intent operation. -/
theorem difference_iff (s : State) :
    step guarded s .write ≠ step previous s .write ↔
      s.work = .stopped ∧ s.pending ≠ 0 := by
  rcases s with ⟨w, n⟩
  cases w <;> cases n <;> simp [step, guarded, previous]

theorem run_append (p : Predicate) (s : State) (xs ys : List Action) :
    run p s (xs ++ ys) =
      let (t, os) := run p s xs
      let (u, more) := run p t ys
      (u, os ++ more) := by
  induction xs generalizing s with
  | nil => simp [run]
  | cons a xs ih => simp [run, ih]

theorem stop_commit (p : Predicate) (before : List Action) :
    (run p initial (before ++ [.stop])).1.work = .stopped := by
  simp [run_append, run, step]

theorem stop_step {p : Predicate} (reject : p .stopped = false)
    {s : State} (stopped : s.work = .stopped) (a : Action) (old : a ≠ .explicit) :
    (step p s a).1.work = .stopped ∧
    (step p s a).2 ≠ .selected ∧ (step p s a).2 ≠ .accepted := by
  cases a <;> simp_all [step]
  split <;> simp_all

/-- Any finite prefix, with any number of old operations pending, including
arbitrarily late commits from a still-live host. -/
theorem stop_suffix {p : Predicate} (reject : p .stopped = false)
    {s : State} (stopped : s.work = .stopped) (xs : List Action)
    (old : Action.explicit ∉ xs) :
    (run p s xs).1.work = .stopped ∧
    Observation.selected ∉ (run p s xs).2 ∧ Observation.accepted ∉ (run p s xs).2 := by
  induction xs generalizing s with
  | nil => simp [run, stopped]
  | cons a xs ih =>
    simp only [List.mem_cons, not_or] at old
    obtain ⟨t, n, m⟩ := stop_step reject stopped a (Ne.symm old.1)
    obtain ⟨u, i, j⟩ := ih t old.2
    simp [run, u, i, j, Ne.symm n, Ne.symm m]

def beforeStop : List Action := [.explicit, .crash, .check, .wait]
def afterStop : List Action := [.write, .crash, .check]

theorem reach_stop (p : Predicate) :
    (run p initial (beforeStop ++ [.stop])).1 = ⟨.stopped, 1⟩ := by
  rfl

theorem old_trace :
    run previous ⟨.stopped, 1⟩ afterStop =
      (⟨.working, 1⟩, [.accepted, .silent, .selected]) := by
  decide

theorem fixed_trace :
    run guarded ⟨.stopped, 1⟩ afterStop =
      (⟨.stopped, 0⟩, [.denied, .silent, .silent]) := by
  decide

/-- Exact condition in this family of single-row automatic write policies.
Even the weaker read-only observation forces the guard at the commit point. -/
theorem protection_iff (p : Predicate) : NoReentry p ↔ p .stopped = false := by
  constructor
  · intro h
    have bad := h beforeStop afterStop (by decide)
    rw [reach_stop] at bad
    cases hp : p .stopped with
    | false => rfl
    | true => simp [afterStop, run, step, hp] at bad
  · intro reject before after old
    exact (stop_suffix reject (stop_commit p before) after old).2.1

/-- Stop may race an arbitrary number of already-issued operations. -/
theorem still_denied (n : Nat) :
    (step guarded ⟨.stopped, n + 1⟩ .write) = (⟨.stopped, n⟩, .denied) := by
  simp [step, guarded]

theorem old_fails : ¬ NoReentry previous := by
  simp [protection_iff, previous]

theorem fixed : NoReentry guarded := (protection_iff guarded).2 rfl

/-- A committed new user request can restart work even after a stop. -/
theorem active_restart :
    run guarded ⟨.stopped, 0⟩ [.explicit, .crash, .check, .write] =
      (⟨.working, 0⟩, [.silent, .silent, .selected, .accepted]) := by
  decide


/-! A token for one active input in the same host. An operation requiring
the lock that cannot yet proceed stutters. The storage call must complete
before the input releases its lock. Cancellation can mark the token at
any point. Only the subsequent stop commit needs that same local lock. -/

inductive Token where
  | live | checked | used | cancelled | late | dead
  deriving DecidableEq, Repr

inductive Event where
  | validate | publish | cancel | saveStop
  | check | pending | write | abandon | incoming | settle | crash | wait
  deriving DecidableEq, Repr

/-- Translate token events to operations on the durable row. Late means
validated but now cancelled, with the write still in flight. In the locked
protocol Stop must wait for that write to finish before it can commit. -/
def advance (locked : Bool) (t : Token) : Event → Token × Action
  | .validate => (if t = .live then .checked else t, .wait)
  | .publish =>
    match t with
    | .checked => (.used, .explicit)
    | .late => (.cancelled, .explicit)
    | _ => (t, .wait)
  | .cancel =>
    match t with
    | .checked => (.late, .wait)
    | .dead | .late => (t, .wait)
    | _ => (.cancelled, .wait)
  | .saveStop => (t, if t = .cancelled ∨ (t = .late ∧ locked = false) then .stop else .wait)
  | .check => (t, .check)
  | .pending => (t, .pending)
  | .write => (t, .write)
  | .abandon => (t, .abandon)
  | .incoming => (t, .incoming)
  | .settle => (t, .settle)
  | .crash => (.dead, .crash)
  | .wait => (t, .wait)

def translate (locked : Bool) (t : Token) : List Event → Token × List Action
  | [] => (t, [])
  | e :: rest =>
    let (v, a) := advance locked t e
    let (u, as) := translate locked v rest
    (u, a :: as)

theorem lock_serializes (t : Token) (e : Event) (h : (advance true t e).2 = .stop) :
    (advance true t e).1 = .cancelled := by
  cases t <;> cases e <;> simp_all [advance]

theorem cancelled_no_publish (t : Token) (h : t = .cancelled ∨ t = .dead)
    (events : List Event) : Action.explicit ∉ (translate true t events).2 := by
  induction events generalizing t with
  | nil => simp [translate]
  | cons e rest ih =>
    have step : ((advance true t e).1 = .cancelled ∨ (advance true t e).1 = .dead) ∧
        (advance true t e).2 ≠ .explicit := by
      rcases h with rfl | rfl <;> cases e <;> simp [advance]
    simp [translate, ih _ step.1, Ne.symm step.2]

/-- Composition. Once a real stop is committed, every remaining event of
this old token, including a delayed publish, is harmless to the durable row. -/
theorem serialized_stop (s : State) (before : List Event) (e : Event) (after : List Event)
    (committed : (advance true (translate true .live before).1 e).2 = .stop) :
    let next := (advance true (translate true .live before).1 e).1
    let stopped := (step guarded s .stop).1
    let suffix := (translate true next after).2
    (run guarded stopped suffix).1.work = .stopped ∧
    Observation.selected ∉ (run guarded stopped suffix).2 ∧
    Observation.accepted ∉ (run guarded stopped suffix).2 := by
  have marked := lock_serializes _ _ committed
  exact stop_suffix (p := guarded) rfl (s := (step guarded s .stop).1) rfl _
    (cancelled_no_publish _ (.inl marked) after)

theorem split_check_fails :
    let events := [Event.validate, .cancel, .saveStop, .publish, .crash, .check]
    let xs := (translate false .live events).2
    xs = [.wait, .wait, .stop, .explicit, .crash, .check] ∧
    Observation.selected ∈ (run guarded initial xs).2 := by
  decide

theorem both_orders :
    (translate true .live [.cancel, .saveStop, .validate, .publish]).2 =
      [.wait, .stop, .wait, .wait] ∧
    (translate true .live [.validate, .cancel, .saveStop, .publish, .saveStop]).2 =
      [.wait, .wait, .wait, .explicit, .stop] := by
  decide

end DurableRecovery.Stop
