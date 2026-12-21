import AgentKernel.Round
import H26.Team

/-! Project a confirmed wave from a single RCRA invocation. Handoff order
is the chosen order of serial review. Timing observations are separate
inputs, never inferred from an MQ enqueue stamp or an Act count. -/
namespace H26.Results

open AgentKernel H26.Team

structure Wave where
  targets : List Nat
  profile : Nat → Branch

/-- No deduplication here. Uniqueness must follow from the joint trace. -/
def order (w : Wave) (events : List Mailbox.Event) :=
  (Mailbox.handoffs events).filter (fun d => w.targets.contains d)

def complete (w : Wave) (retire : Nat → Bool) (events : List Mailbox.Event) :=
  w.targets.all (fun d => decide (0 < Mailbox.confirmations retire Mailbox.empty events d))

/-- An unconfirmed result is missing evidence. Do not score a shorter wave. -/
def estimate (w : Wave) (retire : Nat → Bool) (events : List Mailbox.Event) : Option Nat :=
  if complete w retire events then some (critical ((order w events).map w.profile)) else none

theorem exact_order {budget retire owner q state packet es rows}
    (tr : Joint.Trace budget retire ⟨owner, q, Mailbox.empty⟩ state packet es rows)
    (w : Wave) (all : complete w retire (Delivery.log owner q es) = true) (d : Nat) :
    (order w (Delivery.log owner q es)).count d = if d ∈ w.targets then 1 else 0 := by
  unfold order
  by_cases picked : d ∈ w.targets
  · rw [List.count_filter, if_pos picked]
    · have ack : 0 < Mailbox.confirmations retire Mailbox.empty (Delivery.log owner q es) d :=
        of_decide_eq_true (List.all_eq_true.mp all d picked)
      have balance := Mailbox.balance retire Mailbox.empty (Delivery.log owner q es) d
      have source := Mailbox.admissions_le_handoffs retire Mailbox.empty (Delivery.log owner q es) d
      obtain ⟨registered, committed⟩ := Delivery.ledger owner d q es
      rw [Joint.no_erase tr d] at committed
      rw [show (Mailbox.empty d).phase.live.toNat = 0 from rfl] at balance
      have bit := Delivery.hist_bit (es.foldl Delivery.next q) d
      omega
    · exact List.contains_iff_mem.mpr picked
  · rw [if_neg picked]
    apply List.count_eq_zero_of_not_mem
    simp [picked]

/-- A finite estimate certifies a complete service order and equals the
minimum feasible finish time on that very order. -/
theorem certified_iff {budget retire owner q state packet es rows}
    (tr : Joint.Trace budget retire ⟨owner, q, Mailbox.empty⟩ state packet es rows)
    (w : Wave) (t : Nat) :
    let events := Delivery.log owner q es
    let ids := order w events
    let jobs := ids.map w.profile
    estimate w retire events = some t ↔
      complete w retire events = true ∧
      (∀ d, ids.count d = if d ∈ w.targets then 1 else 0) ∧
      Feasible 0 jobs t ∧ ∀ u, Feasible 0 jobs u → t ≤ u := by
  intro events ids jobs
  have min := earliest jobs 0
  rw [wave_time] at min
  constructor
  · intro h
    unfold estimate at h
    split at h
    · rename_i covered
      obtain rfl := Option.some.inj h
      exact ⟨covered, exact_order tr w covered, min⟩
    · contradiction
  · rintro ⟨covered, _, feasible, optimal⟩
    rw [estimate, if_pos covered]
    exact congrArg some (Nat.le_antisymm (min.2 _ feasible) (optimal _ min.1))

/-- A cold worker result already present in history cannot contribute a
new confirmation to this invocation. -/
theorem old_result {budget retire owner q state packet es rows}
    (tr : Joint.Trace budget retire ⟨owner, q, Mailbox.empty⟩ state packet es rows)
    (w : Wave) (d : Nat) (needed : d ∈ w.targets) (present : Delivery.hist q d = 1) :
    estimate w retire (Delivery.log owner q es) = none := by
  have zero := (Delivery.cold_replay owner d q es retire present (Joint.no_erase tr d)).2.2
  rw [estimate, if_neg]
  intro covered
  have ack : 0 < Mailbox.confirmations retire Mailbox.empty (Delivery.log owner q es) d :=
    of_decide_eq_true (List.all_eq_true.mp covered d needed)
  omega

def put (d : Nat) (body : MQ.Body) (stamp : Nat) : Delivery.Event :=
  .tx d (.enqueue body stamp) false

theorem silent_put (owner d stamp : Nat) (q : Delivery.Store) (body : MQ.Body) :
    Delivery.observe owner q (put d body stamp) = [] := by
  change Delivery.signal owner d false (MQ.step (q d) (.enqueue body stamp)).2 = []
  cases (MQ.step (q d) (.enqueue body stamp)).2 <;> simp [Delivery.signal]

/-- Inserting a consecutive retransmission leaves all subsequent callbacks
identical, even if the second enqueue uses a different stamp. -/
theorem retry_log (owner d first second : Nat) (q : Delivery.Store) (body : MQ.Body)
    (pre post : List Delivery.Event) :
    Delivery.log owner q (pre ++ put d body first :: put d body second :: post) =
    Delivery.log owner q (pre ++ put d body first :: post) := by
  induction pre generalizing q with
  | nil =>
    have same : Delivery.next (Delivery.next q (put d body first)) (put d body second) =
        Delivery.next q (put d body first) := by
      funext k
      by_cases equal : d = k
      · subst k
        simpa [Delivery.next, put] using MQ.retry (q d) body first second
      · simp [Delivery.next, put, equal]
    simp only [List.nil_append, Delivery.log, silent_put, same]
  | cons e pre ih =>
    simp only [List.cons_append, Delivery.log, ih]

theorem retry_estimate (w : Wave) (retire : Nat → Bool)
    (owner d first second : Nat) (q : Delivery.Store) (body : MQ.Body)
    (pre post : List Delivery.Event) :
    estimate w retire (Delivery.log owner q (pre ++ put d body first :: put d body second :: post)) =
    estimate w retire (Delivery.log owner q (pre ++ put d body first :: post)) := by
  rw [retry_log]

/-- Two worker results, one duplicate enqueue. The first review can overlap
the second worker. Handoffs alone give no score. -/
def twoWorkers : Wave :=
  ⟨[7, 8], fun d => if d = 7 then ⟨4, 0, 0, 2⟩ else ⟨8, 0, 0, 1⟩⟩

def firstBody : MQ.Body := ⟨4, 77, 0, .terminal⟩
def secondBody : MQ.Body := ⟨4, 88, 0, .terminal⟩

def incoming : List Delivery.Event :=
  [put 7 firstBody 10, put 7 firstBody 11, .tx 7 (.receive 4 10 false) true,
    put 8 secondBody 20, .tx 8 (.receive 4 20 false) true]

def response : Joint.Answer :=
  ⟨⟨fun _ => none, [], fun _ _ => none⟩, 1, [7, 8], [7, 8]⟩

theorem before_after :
    let start : Joint.Session := ⟨4, Delivery.empty, Mailbox.empty⟩
    let retire := fun _ : Nat => false
    Joint.Trace 1 retire start Control.start none incoming [] ∧
    order twoWorkers (start.visible incoming) = [7, 8] ∧
    estimate twoWorkers retire (start.visible incoming) = none ∧
    ∃ es rows, Joint.Trace 1 retire start ⟨.receive, 1, 1⟩ none es rows ∧
      order twoWorkers (start.visible es) = [7, 8] ∧
      estimate twoWorkers retire (start.visible es) = some 9 := by
  intro start retire
  have init := Joint.Trace.start (b := 1) (retire := retire) (base := start)
  have a := Joint.Trace.transaction init (.inl rfl) 7 (.enqueue firstBody 10) false
  have b := Joint.Trace.transaction a (.inl rfl) 7 (.enqueue firstBody 11) false
  have c := Joint.Trace.transaction b (.inl rfl) 7 (.receive 4 10 false) true
  have d := Joint.Trace.transaction c (.inl rfl) 8 (.enqueue secondBody 20) false
  have e := Joint.Trace.transaction d (.inl rfl) 8 (.receive 4 20 false) true
  have i := Round.advance e (by decide) response true
  refine ⟨e, rfl, rfl, _, _, i, rfl, ?_⟩
  let accepted : Mailbox.Receipt := ⟨1, [7, 8]⟩
  change estimate twoWorkers retire
    [.receive 7, .receive 8, .capture accepted, .act accepted true] = some 9
  rfl

end H26.Results
