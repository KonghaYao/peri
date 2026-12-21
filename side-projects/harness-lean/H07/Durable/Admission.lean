import Init

/-! Recovery observations for one thread. Entry checks, the coordinator's
admitted map, the per-session prompt lock and the durable work column have
different linearization points. None of these projections counts model calls. -/
namespace H07.Durable.Admission

inductive Work where
  | idle | working | stopped
  deriving DecidableEq, Repr

structure Meta where
  work : Work
  terminal : Bool
  deriving DecidableEq, Repr

def effective (m : Meta) : Work := if m.terminal then .idle else m.work

/-- A child has an extra metadata read and two completion-target checks.
A live child is reused outside the new-admission path. -/
inductive Path where
  | root
  | child (board live : Bool) (first : Meta) (targetBefore targetAfter : Bool)
  deriving DecidableEq, Repr

structure Entry where
  resume : Bool
  setupOK : Bool
  published : Bool
  viewOnly : Bool
  vault : Bool
  inTree : Bool
  scopeWork : Work
  path : Path
  latest : Meta
  deriving DecidableEq, Repr

/-- Reachability of the coordinator's new-admission checks after successful
assembly and reads. Eligibility concerns snapshots, not future database state. -/
def candidate (e : Entry) : Bool :=
  if !e.setupOK || !e.resume || e.viewOnly then false
  else if e.vault || !e.published then false
  else if !e.inTree || e.scopeWork != .working then false
  else match e.path with
    | .root => effective e.latest == .working
    | .child board live first before after =>
      !board && !live && effective first == .working && before &&
        effective e.latest == .working && after

def Eligible (e : Entry) : Prop :=
  e.resume = true ∧ e.setupOK = true ∧ e.published = true ∧ e.viewOnly = false ∧
  e.vault = false ∧ e.inTree = true ∧ e.scopeWork = .working ∧
  e.latest.work = .working ∧ e.latest.terminal = false ∧
  match e.path with
  | .root => True
  | .child board live first before after =>
    board = false ∧ live = false ∧ first.work = .working ∧ first.terminal = false ∧
      before = true ∧ after = true

theorem effective_iff (m : Meta) :
    effective m = .working ↔ m.work = .working ∧ m.terminal = false := by
  cases m with | mk w t => cases t <;> simp [effective]

theorem candidate_iff (e : Entry) : candidate e = true ↔ Eligible e := by
  cases h : e.path <;>
    simp [candidate, Eligible, h, effective_iff, and_assoc, and_comm, and_left_comm]

theorem working_required {e : Entry} (h : candidate e = true) :
    e.scopeWork = .working ∧ e.latest.work = .working ∧ e.latest.terminal = false := by
  obtain ⟨_, _, _, _, _, _, w, m, t, _⟩ := (candidate_iff e).mp h
  exact ⟨w, m, t⟩

structure Key where
  session : Nat
  generation : Nat
  deriving DecidableEq, Repr

inductive Phase where
  | vacant | prepared | launched
  deriving DecidableEq, Repr

/-- The thread is fixed. A different lifecycle's marker cannot block us. -/
def phaseAt (key : Key) (slot : Option (Key × Phase)) : Phase :=
  match slot with
  | some (k, p) => if k = key then p else .vacant
  | none => .vacant

def discard (ticket : Key) (slot : Option (Key × Phase)) : Option (Key × Phase) :=
  if slot = some (ticket, .prepared) then none else slot

theorem stale_discard {now old : Key} (h : now ≠ old) (p : Phase) :
    discard old (some (now, p)) = some (now, p) := by simp [discard, h]

theorem stale_phase {now old : Key} (h : old ≠ now) (p : Phase) :
    phaseAt now (some (old, p)) = .vacant := by simp [phaseAt, h]

inductive Gate where
  | paused | allowed | stopped
  deriving DecidableEq, Repr

/-- Serialized against suppress on the same activation object. -/
def tryAllow : Gate → Gate
  | .stopped => .stopped
  | _ => .allowed

structure Life where
  key : Key
  published : Bool
  closing : Bool
  active : Bool
  deriving DecidableEq, Repr

def ready (k : Key) (now : Life) : Bool :=
  now.published && now.key == k && !now.closing && !now.active

/-- Observations at launch_prepared. The actual send is a later action. -/
def mayLaunch (ticket : Key) (now : Life) (gate : Gate) : Bool :=
  ready ticket now && gate == .allowed

theorem launch_iff (k : Key) (now : Life) (g : Gate) :
    mayLaunch k now g = true ↔ now.published = true ∧ now.key = k ∧
      now.closing = false ∧ now.active = false ∧ g = .allowed := by
  simp [mayLaunch, ready, and_assoc]

theorem stop_wins (k : Key) (now : Life) :
    tryAllow .stopped = .stopped ∧ mayLaunch k now (tryAllow .stopped) = false := by
  simp [tryAllow, mayLaunch]

/-- One pending entry means a matching Defer / SessionRecovery / entry row.
The two reads are separate. Unknown models an unavailable query. -/
inductive Probe where
  | absent | found | unknown
  deriving DecidableEq, Repr

inductive Plan where
  | skip | inject | adopt
  deriving DecidableEq, Repr

def plan (phase : Phase) (earlyFailure : Bool) (recheck lookup : Probe) : Plan :=
  if phase = .prepared then .skip
  else if phase = .launched && !earlyFailure && recheck != .absent then .skip
  else match lookup with
    | .absent => .inject
    | .found => .adopt
    | .unknown => .skip

theorem injection_needs_absence (p : Phase) (failed : Bool) (a b : Probe)
    (h : plan p failed a b = .inject) : b = .absent := by
  unfold plan at h
  split at h
  · contradiction
  split at h
  · contradiction
  cases b <;> simp_all

theorem failed_retry_adopts : plan .launched true .found .found = .adopt ∧
    plan .launched false .found .found = .skip ∧
    plan .launched false .unknown .absent = .skip := by decide

/-! One coalescing window. Root, thread, session and generation are fixed.
No consumer, slot revocation, active-turn reuse or early-failure retry in this
window. A failed post-enqueue check can leave a row without a marker. -/

structure State where
  pending : Bool
  phase : Phase
  gate : Gate
  deriving DecidableEq, Repr

def initial : State := ⟨false, .vacant, .paused⟩

inductive Event where
  | enter (e : Entry) (checked readOK postOK : Bool)
  | stop
  | claim
  deriving DecidableEq, Repr

inductive Label where
  | silent | leftover | prepared (fresh : Bool) | claimed
  deriving DecidableEq, Repr

def observe (s : State) (ok : Bool) : Probe :=
  if !ok then .unknown else if s.pending then .found else .absent

def step (s : State) (ev : Event) : State × Label :=
  match ev with
  | .stop => ({ s with gate := .stopped }, .silent)
  | .claim =>
    if s.phase = .prepared then ({ s with phase := .launched }, .claimed)
    else (s, .silent)
  | .enter e checked readOK postOK =>
    if candidate e && checked && tryAllow s.gate == .allowed then
      let p := plan s.phase false (observe s readOK) (observe s readOK)
      match p with
      | .skip => (s, .silent)
      | .inject =>
        if postOK then (⟨true, .prepared, .allowed⟩, .prepared true)
        else (⟨true, .vacant, .allowed⟩, .leftover)
      | .adopt =>
        if postOK then (⟨true, .prepared, .allowed⟩, .prepared false)
        else ({ s with gate := .allowed }, .silent)
    else (s, .silent)

theorem prepared_eligible {s : State} {ev : Event} {fresh : Bool}
    (h : (step s ev).2 = .prepared fresh) :
    ∃ e ok post, ev = .enter e true ok post ∧ Eligible e ∧ post = true := by
  cases ev <;> simp only [step] at h <;>
    (repeat' first | contradiction | split at h) <;> simp_all [candidate_iff]

/-- Snapshot instantiation of the window. The runtime and all non-query
operations succeed. Each observation is made after its own async boundary. -/
def request (e : Entry) (k : Key) (before pre mid post : Life) : Event :=
  .enter e (ready k before && ready k pre && ready k mid) true (ready k post)

theorem first_prepare_iff (e : Entry) (k : Key) (before pre mid post : Life) :
    (step initial (request e k before pre mid post)).2 = .prepared true ↔
     Eligible e ∧ ready k before = true ∧ ready k pre = true ∧
       ready k mid = true ∧ ready k post = true := by
  simp [initial, step, request, observe, plan, tryAllow]
  split
  · split <;> simp_all [candidate_iff, and_assoc]
  · simp_all [candidate_iff, and_assoc]

theorem post_generation_changed (e : Entry) (k : Key) (before pre mid post : Life)
    (h : post.key.generation ≠ k.generation) :
    (step initial (request e k before pre mid post)).2 ≠ .prepared true := by
  intro ok
  have checked := (first_prepare_iff e k before pre mid post).mp ok
  obtain ⟨_, _, _, _, last⟩ := checked
  simp [ready] at last
  exact h (congrArg Key.generation last.1.1.2)

inductive Count where
  | inserts | admissions | claims
  deriving DecidableEq, Repr

def weight : Count → Label → Nat
  | .inserts, .leftover | .inserts, .prepared true => 1
  | .admissions, .prepared _ => 1
  | .claims, .claimed => 1
  | _, _ => 0

def used (c : Count) (s : State) : Nat :=
  match c with
  | .inserts => if s.pending then 1 else 0
  | .admissions => if s.phase = .vacant then 0 else 1
  | .claims => if s.phase = .launched then 1 else 0

def Valid (s : State) : Prop := s.pending = false → s.phase = .vacant

theorem account (s : State) (ev : Event) (c : Count) (h : Valid s) :
    Valid (step s ev).1 ∧ used c s + weight c (step s ev).2 = used c (step s ev).1 := by
  rcases s with ⟨p, m, g⟩
  cases ev with
  | enter e ok read post =>
    simp only [step]
    split
    · cases p <;> cases m <;> cases read <;> cases post <;> cases c <;>
        simp_all [Valid, observe, plan, weight, used]
    · cases c <;> simp [h, weight]
  | stop => cases c <;> simp_all [Valid, step, used, weight]
  | claim => cases m <;> cases c <;> simp_all [Valid, step, used, weight]

def trace (s : State) : List Event → List Label
  | [] => []
  | a :: xs => (step s a).2 :: trace (step s a).1 xs

theorem window_bound (c : Count) (xs : List Event) (s : State) (h : Valid s) :
    used c s + ((trace s xs).map (weight c)).sum ≤ 1 := by
  induction xs generalizing s with
  | nil =>
    cases c <;> simp [trace, used] <;> split <;> decide
  | cons a xs ih =>
    obtain ⟨hs, he⟩ := account s a c h
    simp only [trace, List.map_cons, List.sum_cons, ← Nat.add_assoc, he]
    exact ih _ hs

theorem single_flight (xs : List Event) (c : Count) :
    ((trace initial xs).map (weight c)).sum ≤ 1 := by
  have h := window_bound c xs initial (by simp [Valid, initial])
  omega

def ordinary (w : Work) : Entry :=
  ⟨true, true, true, false, false, true, w, .root, ⟨w, false⟩⟩

def resume : Event := .enter (ordinary .working) true true true

theorem coalesced :
    trace initial [resume, resume, .claim, .claim, resume] =
      [.prepared true, .silent, .claimed, .silent, .silent] ∧
    trace initial [.enter (ordinary .working) true true false, resume, .claim] =
      [.leftover, .prepared false, .claimed] := by decide

/-- A claim can still consume a marker after Stop. This is not authorization. -/
theorem stopped_claim :
    trace initial [resume, .stop, .claim, resume] =
      [.prepared true, .silent, .claimed, .silent] := by decide

theorem stopped_gate {s : State} (h : s.gate = .stopped) (ev : Event) :
    (step s ev).1.gate = .stopped ∧ ∀ b, (step s ev).2 ≠ .prepared b := by
  cases ev <;> simp [step, h, tryAllow]
  split <;> simp [h]

/-- Even with exactly one durable entry, two independent maps can each
adopt it and claim a launch. This is an interleaving before either consumes. -/
theorem independent_coordinators :
    ¬ ∀ a b : List Event,
      let cold : State := ⟨true, .vacant, .paused⟩
      ((trace cold a).map (weight .claims)).sum +
      ((trace cold b).map (weight .claims)).sum ≤ 1 := by
  intro h
  exact absurd (h [resume, .claim] [resume, .claim]) (by decide)

/-! Independent projection of the prompt lock shared by all dispatchers for
the same session. Epoch changes invalidate queued continuations. A turn's
interval is measured from final dispatch admission to release of the guard. -/
namespace Dispatch

inductive Lock where
  | free | held (owner : Nat) | running (owner : Nat)
  deriving DecidableEq, Repr

structure State where
  lock : Lock
  epoch : Nat
  deriving DecidableEq, Repr

inductive Action where
  | take (id : Nat)
  | check (id epoch : Nat) (otherChecksOK : Bool)
  | release (id : Nat)
  | invalidate
  deriving DecidableEq, Repr

inductive Effect where
  | silent | start | finish
  deriving DecidableEq, Repr

def step (s : State) : Action → State × Effect
  | .take id =>
    if s.lock = .free then (⟨.held id, s.epoch⟩, .silent) else (s, .silent)
  | .check id ticket ok =>
    if s.lock = .held id ∧ ticket = s.epoch ∧ ok then
      (⟨.running id, s.epoch⟩, .start)
    else (s, .silent)
  | .release id =>
    if s.lock = .running id then (⟨.free, s.epoch⟩, .finish)
    else if s.lock = .held id then (⟨.free, s.epoch⟩, .silent)
    else (s, .silent)
  | .invalidate => (⟨s.lock, s.epoch + 1⟩, .silent)

def live : Lock → Nat
  | .running _ => 1
  | _ => 0

def count (label : Effect) (s : State) : List Action → Nat
  | [] => 0
  | a :: rest =>
    (if (step s a).2 = label then 1 else 0) + count label (step s a).1 rest

theorem balance (s : State) (a : Action) :
    live s.lock + (if (step s a).2 = .start then 1 else 0) =
      live (step s a).1.lock + (if (step s a).2 = .finish then 1 else 0) := by
  rcases s with ⟨l, e⟩
  cases l <;> cases a <;> simp [step, live] <;> split <;> simp [live]

/-- Count actual start/finish transitions independently of the lock state. -/
theorem intervals (xs : List Action) (s : State) :
    count .finish s xs ≤ live s.lock + count .start s xs ∧
    live s.lock + count .start s xs ≤ count .finish s xs + 1 := by
  induction xs generalizing s with
  | nil => cases s.lock <;> simp [count, live]
  | cons a xs ih =>
    have b := balance s a
    have t := ih (step s a).1
    simp only [count]
    omega

theorem active_unique (xs : List Action) (epoch : Nat) :
    count .start ⟨.free, epoch⟩ xs ≤ count .finish ⟨.free, epoch⟩ xs + 1 := by
  simpa [live] using (intervals xs ⟨.free, epoch⟩).2

theorem cumulative_not_unique :
    ¬ ∀ xs, count .start ⟨.free, 0⟩ xs ≤ 1 := by
  intro h
  exact absurd (h [.take 1, .check 1 0 true, .release 1,
    .take 2, .check 2 0 true]) (by decide)

theorem independent_locks :
    ¬ ∀ a b : List Action,
      let s : State := ⟨.free, 0⟩
      count .start s a + count .start s b ≤ count .finish s a + count .finish s b + 1 := by
  intro h
  exact absurd (h [.take 1, .check 1 0 true] [.take 2, .check 2 0 true]) (by decide)

theorem stale_epoch (id e : Nat) :
    (step (step ⟨.held id, e⟩ .invalidate).1 (.check id e true)).2 = .silent := by
  simp [step]

end Dispatch

/-! Persistence experiment. One ordinary nonterminal root. The resume action
projects a successful, uncontended path up to (but not including) its durable
Working write. Inside that action unrelated checks succeed. A later Stop
sets the cancel token but cannot undo a check already passed. -/
namespace DurableStop

structure Store where
  work : Work
  gate : Gate
  awaitingWrite : Bool
  deriving DecidableEq, Repr

def authorized (w : Work) (g : Gate) (pending : Bool) : Bool :=
  let prepared := step ⟨pending, .vacant, g⟩ (.enter (ordinary w) true true true)
  let launch := step prepared.1 .claim
  let k : Key := ⟨0, 0⟩
  launch.2 == .claimed && mayLaunch k ⟨k, true, false, false⟩ launch.1.gate

theorem authorized_iff (w : Work) (g : Gate) (p : Bool) :
    authorized w g p = true ↔ w = .working ∧ g ≠ .stopped := by
  cases w <;> cases g <;> cases p <;> decide

inductive Action where
  | resume (pending : Bool)
  | stop
  | passive
  | settle
  | write
  | crash
  deriving DecidableEq, Repr

/-- Guarded = false models the unconditional SQLite column update.
Guarded = true is a hypothetical write that cannot override a durable Stop.
The observable bit counts new recovery authorizations only. -/
def move (guarded : Bool) (s : Store) : Action → Store × Bool
  | .resume p =>
    if !s.awaitingWrite && authorized s.work s.gate p then
      (⟨s.work, .allowed, true⟩, true)
    else (s, false)
  | .stop => (⟨.stopped, .stopped, s.awaitingWrite⟩, false)
  | .passive => (if s.work = .idle then { s with work := .working } else s, false)
  | .settle => (if s.work = .working then { s with work := .idle } else s, false)
  | .write =>
    if s.awaitingWrite then
      let next := if guarded && s.work == .stopped then s.work else .working
      (⟨next, s.gate, false⟩, false)
    else (s, false)
  | .crash => (⟨s.work, .paused, false⟩, false)

def run (guarded : Bool) (s : Store) : List Action → Store × Nat
  | [] => (s, 0)
  | a :: xs =>
    let (next, granted) := move guarded s a
    let (last, n) := run guarded next xs
    (last, (if granted then 1 else 0) + n)

def Protected (guarded : Bool) (s : Store) : Prop :=
  s.work = .stopped ∧ (guarded = true ∨ s.awaitingWrite = false)

theorem protect_step {g : Bool} {s : Store} (h : Protected g s) (a : Action) :
    Protected g (move g s a).1 ∧ (move g s a).2 = false := by
  obtain ⟨w, r⟩ := h
  cases a with
  | resume p =>
    have b : authorized .stopped s.gate p = false := by simp [← Bool.not_eq_true, authorized_iff]
    simp [Protected, move, w, b, r]
  | write => rcases r with h | h <;> simp [Protected, move, w, h] <;> split <;> simp [w]
  | _ => simp [Protected, move, w, r]

theorem stop_prefix {g : Bool} {s : Store} (h : Protected g s) (xs : List Action) :
    Protected g (run g s xs).1 ∧ (run g s xs).2 = 0 := by
  induction xs generalizing s with
  | nil => simp [run, h]
  | cons a xs ih =>
    obtain ⟨hs, hn⟩ := protect_step h a
    simpa [run, hn] using ih hs

theorem cold_stop (xs : List Action) :
    let s := run false ⟨.stopped, .paused, false⟩ xs
    s.1.work = .stopped ∧ s.2 = 0 := by
  have h := stop_prefix (g := false) (s := ⟨.stopped, .paused, false⟩)
    (by simp [Protected]) xs
  exact ⟨h.1.1, h.2⟩

theorem guarded_stop (s : Store) (xs : List Action) :
    let result := run true (move true s .stop).1 xs
    result.1.work = .stopped ∧ result.2 = 0 := by
  have h := stop_prefix (g := true) (s := (move true s .stop).1)
    (by simp [Protected, move]) xs
  exact ⟨h.1.1, h.2⟩

def warm : Store := ⟨.working, .paused, false⟩

theorem overwrite_window :
    let after := run false warm [.resume false, .stop]
    after = (⟨.stopped, .stopped, true⟩, 1) ∧
    run false after.1 [.write, .crash, .resume true] = (⟨.working, .allowed, true⟩, 1) := by
  decide

theorem unguarded_stop_false :
    ¬ ∀ (before after : List Action),
      let stopped := (run false warm (before ++ [.stop])).1
      (run false stopped after).2 = 0 := by
  intro h
  exact absurd (h [.resume false] [.write, .crash, .resume true]) (by decide)

end DurableStop
end H07.Durable.Admission
