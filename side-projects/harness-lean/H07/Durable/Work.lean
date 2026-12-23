import H07.Replay

/-! One active root, successful durable transitions and a serial recovery
coordinator. Original EnsureProcessing rows and recovery reminders are counted
separately. Only the latter use the per-ID storage projection below. -/
namespace H07.Durable.Work

inductive Intent where
  | idle | working | stopped
  deriving DecidableEq, Repr

def Intent.bit : Intent → Nat
  | .working => 1
  | _ => 0

def promote : Intent → Intent
  | .idle => .working
  | other => other

inductive Hot where
  | cold | prepared | running | received | requested
  deriving DecidableEq, Repr

structure State where
  intent : Intent
  inputs : Nat
  notes : List Nat
  store : Delivery.Store
  hot : Hot

/-- An observation records the old work state on a write that can open
or stop an intent. An existing pending row does not count as a new input. -/
inductive Event where
  | input (old : Intent) | existing (old : Intent) | prompt (old : Intent)
  | takeInput | stop (old : Intent) | settle
  | insert (id : Nat) | adopt (id : Nat) | take (id : Nat)
  | launch | request | crash | failed | skip
  deriving DecidableEq, Repr

/-- Rank 0 denotes our thread. The reminder is not a background completion.
The stamp and payload may vary between successful insertions. -/
def enqueue (id : Nat) : Delivery.Event :=
  .tx id (.enqueue ⟨0, id, 0, .other⟩ id) false

def receive (id : Nat) : Delivery.Event := .tx id (.receive 0 id false) true

/-- The remaining checks for launch are environmental. This trace models
one successful coordinator at a time. A failed or bypassed entry can skip.
Consecutive takes can expand one committed batch. A proper prefix of that
expansion need not be an observable database or crash boundary. -/
inductive Step : State → Event → State → Prop where
  | input (s) : Step s (.input s.intent)
      { s with inputs := s.inputs + 1, intent := promote s.intent }
  | existing (s) (pending : 0 < s.inputs) :
      Step s (.existing s.intent) { s with intent := promote s.intent }
  | prompt (s) : Step s (.prompt s.intent) { s with intent := .working, hot := .running }
  | takeInput (s) (pending : 0 < s.inputs)
      (receiving : s.hot = .running ∨ s.hot = .received) :
      Step s .takeInput { s with inputs := s.inputs - 1, hot := .received }
  | stop (s) : Step s (.stop s.intent) { s with intent := .stopped, hot := .cold }
  | settle (s) (active : s.intent = .working) (turn : s.hot ≠ .cold) (noInput : s.inputs = 0)
      (noNote : s.notes = []) : Step s .settle { s with intent := .idle, hot := .cold }
  | insert (s) (id : Nat) (active : s.intent = .working) (free : s.hot = .cold)
      (absent : s.notes = []) (fresh : s.store id = MQ.empty) :
      Step s (.insert id) { s with
        notes := [id], hot := .prepared,
        store := Delivery.next s.store (enqueue id) }
  | adopt (s) (id : Nat) (tail : List Nat) (active : s.intent = .working)
      (free : s.hot = .cold) (found : s.notes = id :: tail) :
      Step s (.adopt id) { s with hot := .prepared }
  | launch (s) (active : s.intent = .working) (prepared : s.hot = .prepared) :
      Step s .launch { s with hot := .running }
  | take (s) (id : Nat) (tail : List Nat)
      (receiving : s.hot = .running ∨ s.hot = .received)
      (found : s.notes = id :: tail)
      (row : s.store id = ⟨some ⟨⟨0, id, 0, .other⟩, id⟩, none⟩) :
      Step s (.take id) { s with
        notes := tail, hot := .received,
        store := Delivery.next s.store (receive id) }
  | request (s) (ready : s.hot = .received) :
      Step s .request { s with hot := .requested }
  | crash (s) : Step s .crash { s with hot := .cold }
  /-- Early launch failure, before any observed handoff or turn settlement. -/
  | failed (s) (early : s.hot = .prepared ∨ s.hot = .running) :
      Step s .failed { s with hot := .cold }
  | skip (s) : Step s .skip s

inductive Trace : State → List Event → State → Prop where
  | nil (s) : Trace s [] s
  | cons {s t u e es} : Step s e t → Trace t es u → Trace s (e :: es) u

def tally (f : Event → Nat) (es : List Event) : Nat := (es.map f).sum

def opens : Event → Nat
  | .input .idle | .existing .idle | .prompt .idle | .prompt .stopped => 1
  | _ => 0

def closes : Event → Nat
  | .stop .working | .settle => 1
  | _ => 0

def arrivals : Event → Nat
  | .input _ => 1
  | _ => 0

def issued : Event → Nat
  | .insert _ => 1
  | _ => 0

def consumed : Event → Nat
  | .take _ => 1
  | _ => 0

theorem one {s t e} (h : Step s e t) :
    t.intent.bit + closes e = s.intent.bit + opens e ∧
    t.inputs + (if e = .takeInput then 1 else 0) = s.inputs + arrivals e ∧
    t.notes.length + consumed e = s.notes.length + issued e ∧
    t.notes.length ≤ max s.notes.length 1 := by
  cases h <;> simp_all [opens, closes, arrivals, issued, consumed, Intent.bit, Nat.le_max_left]
  all_goals first | omega | cases s.intent <;> simp [promote, Intent.bit, closes, opens]

theorem balances {s t es} (h : Trace s es t) :
    t.intent.bit + tally closes es = s.intent.bit + tally opens es ∧
    t.inputs + es.count .takeInput = s.inputs + tally arrivals es ∧
    t.notes.length + tally consumed es = s.notes.length + tally issued es ∧
    t.notes.length ≤ max s.notes.length 1 := by
  induction h with
  | nil => simp [tally, Nat.le_max_left]
  | @cons s t u e es edge _ ih =>
    have facts := one edge
    simp only [tally, List.map_cons, List.sum_cons, List.count_cons, beq_iff_eq] at *
    omega

/-- Any prefix without an effective Stop or settlement preserves a live intent,
even if ordinary inputs arrive while recovering. -/
theorem unfinished {s t es} (h : Trace s es t) (live : s.intent = .working)
    (unclosed : tally closes es = 0) : t.intent = .working ∧ tally opens es = 0 := by
  have b := (balances h).1
  cases ht : t.intent <;> simp [ht, live, unclosed, Intent.bit] at b ⊢ <;> omega

def recoveryOnly : Event → Bool
  | .insert _ | .adopt _ | .launch | .take _ | .request | .crash | .failed | .skip => true
  | _ => false

/-- No replacement input, original handoff, explicit Stop or turn settlement. -/
theorem interruption {s t es} (h : Trace s es t) (only : es.all recoveryOnly = true) :
    t.intent = s.intent ∧ t.inputs = s.inputs ∧ tally opens es = 0 ∧ tally closes es = 0 := by
  induction h with
  | nil => simp [tally]
  | cons edge _ ih =>
    simp only [List.all_cons, Bool.and_eq_true] at only
    obtain ⟨event, rest⟩ := only
    obtain ⟨i, n, a, b⟩ := ih rest
    cases edge <;> simp_all [recoveryOnly, tally, opens, closes]

theorem no_extra_input {es : List Event} (only : es.all recoveryOnly = true) :
    tally arrivals es = 0 ∧ es.count .takeInput = 0 := by
  induction es with
  | nil => simp [tally]
  | cons e es ih =>
    simp only [List.all_cons, Bool.and_eq_true] at only
    have tail := ih only.2
    cases e <;> simp_all [recoveryOnly, tally, arrivals]

def project : Event → List Delivery.Event
  | .insert d => [enqueue d]
  | .take d => [receive d]
  | _ => []

theorem projection {s t e} (h : Step s e t) (d : Nat) :
    (project e).foldl Delivery.next s.store = t.store ∧
    Delivery.commits s.store d (project e) = (if e = .take d then 1 else 0) ∧
    Delivery.erases d (project e) = 0 := by
  cases h with
  | insert k _ _ _ fresh =>
    simp [project, enqueue, Delivery.commits, Delivery.writes, Delivery.erases,
        fresh, MQ.empty, MQ.step, Delivery.fresh]
  | take k _ _ _ row =>
    simp [project, receive, Delivery.commits, Delivery.writes, Delivery.erases,
        row, MQ.step, Delivery.fresh]
  | _ => simp [project, Delivery.commits, Delivery.erases]

theorem transfer {s t es} (h : Trace s es t) (d : Nat) :
    (es.flatMap project).foldl Delivery.next s.store = t.store ∧
    Delivery.commits s.store d (es.flatMap project) = es.count (.take d) ∧
    Delivery.erases d (es.flatMap project) = 0 := by
  have add (q : Delivery.Store) (xs ys : List Delivery.Event) :
      Delivery.commits q d (xs ++ ys) = Delivery.commits q d xs +
        Delivery.commits (xs.foldl Delivery.next q) d ys := by
    induction xs generalizing q with
    | nil => simp [Delivery.commits]
    | cons e es ih => simp [Delivery.commits, ih, Nat.add_assoc]
  induction h with
  | nil => simp [Delivery.commits, Delivery.erases]
  | @cons s t u e es edge _ ih =>
    obtain ⟨state, c, r⟩ := projection edge d
    obtain ⟨st, n, kept⟩ := ih
    simp only [List.flatMap_cons, List.foldl_append, add, state, st, c, n, List.count_cons,
      beq_iff_eq, Delivery.erases, List.filterMap_append, List.count_append] at *
    simp [kept, r, Nat.add_comm]

/-- A fresh reminder identity is required for a second handoff. -/
theorem per_id {s t es} (h : Trace s es t) (d : Nat) :
    es.count (.take d) + Delivery.hist s.store d ≤ Delivery.hist t.store d ∧
    es.count (.take d) ≤ 1 := by
  obtain ⟨st, n, kept⟩ := transfer h d
  have b := (Delivery.ledger 0 d s.store (es.flatMap project)).2
  rw [st, n, kept] at b
  have bit := Delivery.hist_bit t.store d
  omega

/-- The pending index used for adoption agrees with the actual reminder
cells. The other kinds of message are outside this projection. -/
def Indexed (s : State) : Prop :=
  s.notes.Nodup ∧ ∀ d, (s.store d).pending.isSome = true ↔ d ∈ s.notes

theorem index_step {s t e} (h : Step s e t) (ok : Indexed s) : Indexed t := by
  obtain ⟨unique, index⟩ := ok
  cases h with
  | insert k _ _ absent fresh =>
    refine ⟨by simp, fun d => ?_⟩
    by_cases same : k = d
    · subst d
      simp [enqueue, Delivery.next, fresh, MQ.step, MQ.empty]
    · have other := index d
      simp [absent] at other
      simp [enqueue, Delivery.next, same, Ne.symm same, other]
  | take k tail _ found row =>
    rw [found, List.nodup_cons] at unique
    refine ⟨unique.2, fun d => ?_⟩
    by_cases same : k = d
    · subst d
      simp [receive, Delivery.next, row, MQ.step, unique.1]
    · simpa [receive, Delivery.next, found, same, Ne.symm same] using index d
  | _ => exact ⟨unique, index⟩

theorem index_preserved {s t es} (h : Trace s es t) (ok : Indexed s) : Indexed t := by
  induction h with
  | nil => exact ok
  | cons edge _ ih => exact ih (index_step edge ok)

/-- The process just crashed with intent still working. Exactly the first
n distinct reminder IDs are in history. This is a witness, not a TTL. -/
def cold (n : Nat) : State :=
  ⟨.working, 0, [], fun d => if d < n then ⟨none, some (0, d)⟩ else MQ.empty, .cold⟩

theorem cold_indexed (n : Nat) : Indexed (cold n) := by
  refine ⟨by simp [cold], fun d => ?_⟩
  by_cases h : d < n <;> simp [cold, h, MQ.empty]

def cycle (n : Nat) : List Event := [.insert n, .launch, .take n, .request, .crash]

theorem cycle_ok (n : Nat) : Trace (cold n) (cycle n) (cold (n + 1)) := by
  have fresh : (cold n).store n = MQ.empty := by simp [cold]
  have row : Delivery.next (cold n).store (enqueue n) n =
      ⟨some ⟨⟨0, n, 0, .other⟩, n⟩, none⟩ := by
    simp [Delivery.next, enqueue, fresh, MQ.step, MQ.empty]
  have stores : Delivery.next (Delivery.next (cold n).store (enqueue n)) (receive n) =
      (cold (n + 1)).store := by
    funext d
    by_cases same : n = d
    · subst d
      simp [receive, Delivery.next, enqueue, cold, MQ.step, MQ.empty]
    · have lt : d < n + 1 ↔ d < n := by omega
      simp [receive, Delivery.next, enqueue, same, cold, lt]
  refine .cons (.insert _ n rfl rfl rfl fresh) (.cons (.launch _ rfl rfl)
    (.cons (.take _ n [] (.inl rfl) rfl row) (.cons (.request _ rfl) (.cons (.crash _) ?_))))
  rw [stores]
  exact .nil _

theorem join {s t u xs ys} (hx : Trace s xs t) (hy : Trace t ys u) :
    Trace s (xs ++ ys) u := by
  induction hx with
  | nil => exact hy
  | cons edge _ ih => exact .cons edge (ih hy)

def cycles : Nat → List Event
  | 0 => []
  | n + 1 => cycles n ++ cycle n

theorem tally_append (f : Event → Nat) (xs ys : List Event) :
    tally f (xs ++ ys) = tally f xs + tally f ys := by
  induction xs with
  | nil => simp [tally]
  | cons e es ih =>
    simp only [tally, List.cons_append, List.map_cons, List.sum_cons] at *
    omega

theorem arbitrary_restarts (n : Nat) :
    Trace (cold 0) (cycles n) (cold n) ∧ (cycles n).all recoveryOnly = true ∧
    tally issued (cycles n) = n ∧ tally consumed (cycles n) = n ∧
    (cycles n).count .request = n ∧ (cycles n).count .crash = n := by
  induction n with
  | zero => exact ⟨.nil _, by decide⟩
  | succ n ih =>
    obtain ⟨tr, quiet, made, took, started, crashes⟩ := ih
    refine ⟨join tr (cycle_ok n), ?_⟩
    simp only [cycles, tally_append, List.count_append, List.all_append, quiet, made, took, started, crashes]
    simp [cycle, tally, recoveryOnly, issued, consumed]

/-- Even the initial working state has a witness: one new non-reminder
input, admitted run, input handoff and crash, followed by n cold recoveries. -/
theorem from_idle (n : Nat) :
    let idle := { cold 0 with intent := Intent.idle }
    let pre := [Event.input .idle, .prompt .working, .takeInput, .crash]
    let es := pre ++ cycles n
    Trace idle es (cold n) ∧ tally opens es = 1 ∧ tally arrivals es = 1 ∧
      es.count .request = n ∧ tally issued es = n := by
  intro idle pre es
  have first : Trace idle pre (cold 0) :=
    .cons (.input _) (.cons (.prompt _) (.cons (.takeInput _ (by decide) (.inl rfl))
      (.cons (.crash _) (.nil _))))
  obtain ⟨tr, quiet, made, _, calls, _⟩ := arbitrary_restarts n
  refine ⟨join first tr, ?_⟩
  simp only [es, tally_append, List.count_append, (interruption tr quiet).2.2.1,
    (no_extra_input quiet).1, made, calls]
  simp [pre, tally, opens, arrivals, issued]

/-- Refute the stronger reading that a single work intent can generate
at most one reminder or at most one request over all process lifetimes. -/
theorem not_single_attempt :
    ¬ ∀ t es, Trace (cold 0) es t → es.all recoveryOnly = true →
        tally issued es ≤ 1 ∨ es.count .request ≤ 1 := by
  intro tooStrong
  obtain ⟨tr, quiet, made, _, started, _⟩ := arbitrary_restarts 2
  have claim := tooStrong _ _ tr quiet
  omega

/-- A reminder already pending at the start is a stronger condition than
"the thread is working". No new reminder can appear before consumption. -/
theorem before_receive {s t es} (h : Trace s es t) (pending : 0 < s.notes.length)
    (before : tally consumed es = 0) : tally issued es = 0 := by
  obtain ⟨_, _, notes, bound⟩ := balances h
  omega

theorem reused :
    ∃ t, Trace (cold 0) [.insert 7, .crash, .adopt 7, .failed, .adopt 7] t ∧
      t.notes = [7] ∧ t.intent = .working ∧ Indexed t := by
  have h := Trace.cons (.insert (cold 0) 7 rfl rfl rfl rfl)
    (.cons (.crash _) (.cons (.adopt _ 7 [] rfl rfl rfl)
      (.cons (.failed _ (.inl rfl)) (.cons (.adopt _ 7 [] rfl rfl rfl) (.nil _)))))
  exact ⟨_, h, rfl, rfl, index_preserved h (cold_indexed 0)⟩

theorem failed_before_receive {s t} (failure : Step s .failed t) :
    (s.hot = .prepared ∨ s.hot = .running) ∧ t = { s with hot := .cold } := by
  cases failure with
  | failed early => exact ⟨early, rfl⟩

/-- A page already containing two reminders can also carry ordinary input.
This fixture does not assert that a single coordinator created both rows. -/
theorem mixed_page :
    let q := Delivery.next (Delivery.next Delivery.empty (enqueue 7)) (enqueue 8)
    let s : State := ⟨.working, 1, [7, 8], q, .running⟩
    ∃ t, Trace s [.take 7, .takeInput, .take 8] t ∧
      t.notes = [] ∧ t.inputs = 0 ∧ t.hot = .received ∧
      Delivery.hist t.store 7 = 1 ∧ Delivery.hist t.store 8 = 1 := by
  intro q s
  have page := Trace.cons (.take s 7 [8] (.inl rfl) rfl rfl)
    (.cons (.takeInput _ (by decide) (.inr rfl))
      (.cons (.take _ 8 [] (.inr rfl) rfl rfl) (.nil _)))
  exact ⟨_, page, rfl, rfl, rfl, rfl, rfl⟩

/-- Distinct pending inputs can share a single working intent. -/
theorem coalesced :
    let idle := { cold 0 with intent := Intent.idle }
    ∃ t, Trace idle [.input .idle, .input .working, .crash] t ∧
      t.inputs = 2 ∧ t.intent.bit = 1 := by
  intro idle
  exact ⟨_, .cons (.input idle) (.cons (.input _) (.cons (.crash _) (.nil _))), rfl, rfl⟩

/-- After a real registration, crash may erase an unconfirmed *hot* obligation.
Persisted history alone cannot reissue it through the H07.2 delivery port. -/
theorem lost_hot_record :
    let prior := Replay.submit 1 true
    let q := prior.foldl Delivery.next Delivery.empty
    let ms := Delivery.log 4 Delivery.empty prior
    let retire := fun _ : Nat => true
    (ms.foldl (Mailbox.step retire) Mailbox.empty 7).phase.live = true ∧
    Mailbox.confirmations retire Mailbox.empty ms 7 = 0 ∧
    Delivery.hist q 7 = 1 ∧ (q 7).pending = none ∧
    ∀ suffix, Delivery.erases 7 suffix = 0 →
      (Mailbox.handoffs (Delivery.log 4 q suffix)).count 7 = 0 ∧
      Mailbox.confirmations retire Mailbox.empty (Delivery.log 4 q suffix) 7 = 0 := by
  intro prior q ms retire
  refine ⟨rfl, rfl, rfl, rfl, fun suffix kept => ?_⟩
  exact (Delivery.cold_replay 4 7 q suffix retire rfl kept).2

/-- End each segment at a cold restart or the observation cut. A live
record at a restart is no longer resident in the next segment. -/
def registered (owner d : Nat) (retire : Nat → Bool) (q : Delivery.Store) :
    List (List Delivery.Event) → Nat
  | [] => 0
  | xs :: rest =>
    Mailbox.admissions retire Mailbox.empty (Delivery.log owner q xs) d +
      registered owner d retire (xs.foldl Delivery.next q) rest

def unconfirmedAtExit (owner d : Nat) (retire : Nat → Bool) (q : Delivery.Store) :
    List (List Delivery.Event) → Nat
  | [] => 0
  | xs :: rest =>
    (((Delivery.log owner q xs).foldl (Mailbox.step retire) Mailbox.empty) d).phase.live.toNat +
      unconfirmedAtExit owner d retire (xs.foldl Delivery.next q) rest

theorem record_balance (owner d : Nat) (retire : Nat → Bool) (q : Delivery.Store)
    (segments : List (List Delivery.Event)) :
    Delivery.coldTotals owner d retire q segments +
      unconfirmedAtExit owner d retire q segments = registered owner d retire q segments := by
  induction segments generalizing q with
  | nil => rfl
  | cons xs rest ih =>
    have first := Mailbox.balance retire Mailbox.empty (Delivery.log owner q xs) d
    rw [show (Mailbox.empty d).phase.live.toNat = 0 from rfl] at first
    have tail := ih (xs.foldl Delivery.next q)
    rw [Delivery.coldTotals, unconfirmedAtExit, registered]
    omega

/-- Dropping the first crash boundary from the accounting is unsound,
even when the final process still counts its own live obligations. -/
theorem not_all_preserved :
    ¬ ∀ first second, Delivery.erases 7 first = 0 → Delivery.erases 7 second = 0 →
      let q := first.foldl Delivery.next Delivery.empty
      let retire := fun _ : Nat => true
      Delivery.coldTotals 4 7 retire Delivery.empty [first, second] +
        unconfirmedAtExit 4 7 retire q [second] =
          registered 4 7 retire Delivery.empty [first, second] := by
  intro allPreserved
  have eq := allPreserved (Replay.submit 1 true) (Replay.submit 2 true) rfl rfl
  exact absurd eq (by decide)

def requested (s : State) : Nat := if s.hot = .requested then 1 else 0
def occupied (s : State) : Nat :=
  if s.notes ≠ [] ∨ s.hot = .received ∨ s.hot = .requested then 1 else 0

theorem charge_step {s t e} (h : Step s e t) (only : recoveryOnly e = true) :
    (if e = .request then 1 else 0) + requested s ≤
        (if e = .crash then 1 else 0) + requested t ∧
    issued e + occupied s ≤ (if e = .crash then 1 else 0) + occupied t := by
  cases h <;> simp_all [recoveryOnly, requested, occupied, issued]
  all_goals cases hot : s.hot <;> simp_all <;> split <;> omega

theorem charges {s t es} (h : Trace s es t) (only : es.all recoveryOnly = true) :
    es.count .request + requested s ≤ es.count .crash + requested t ∧
    tally issued es + occupied s ≤ es.count .crash + occupied t := by
  induction h with
  | nil => simp [tally]
  | cons edge _ ih =>
    simp only [List.all_cons, Bool.and_eq_true] at only
    have now := charge_step edge only.1
    have tail := ih only.2
    simp only [tally, List.map_cons, List.sum_cons, List.count_cons, beq_iff_eq] at *
    omega

theorem restart_bound {s t es} (h : Trace s es t) (only : es.all recoveryOnly = true) :
    es.count .request ≤ es.count .crash + 1 ∧ tally issued es ≤ es.count .crash + 1 := by
  have b := charges h only
  have r : requested t ≤ 1 := by unfold requested; split <;> decide
  have o : occupied t ≤ 1 := by unfold occupied; split <;> decide
  omega

theorem restart_tight (n : Nat) :
    ∃ t es, Trace (cold 0) es t ∧ es.all recoveryOnly = true ∧
      es.count .crash = n ∧ es.count .request = n + 1 ∧ tally issued es = n + 1 := by
  obtain ⟨tr, quiet, made, _, calls, crashes⟩ := arbitrary_restarts n
  have fresh : (cold n).store n = MQ.empty := by simp [cold]
  have row : Delivery.next (cold n).store (enqueue n) n =
      ⟨some ⟨⟨0, n, 0, .other⟩, n⟩, none⟩ := by
    simp [Delivery.next, enqueue, fresh, MQ.step, MQ.empty]
  have last := Trace.cons (.insert (cold n) n rfl rfl rfl fresh) (.cons (.launch _ rfl rfl)
    (.cons (.take _ n [] (.inl rfl) rfl row) (.cons (.request _ rfl) (.nil _))))
  refine ⟨_, _, join tr last, ?_⟩
  simp only [List.all_append, quiet, List.count_append, crashes, calls, tally_append, made]
  simp [tally, recoveryOnly, issued]

end H07.Durable.Work
