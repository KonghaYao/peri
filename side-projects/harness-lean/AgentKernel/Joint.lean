import AgentKernel.Control
import AgentKernel.Dispatch
import AgentKernel.Delivery

/-! Synchronized observations of one RCRA execution. A completed Act
consumes the *same* receipt and catalog as its corresponding Reason.
Points before a failed Act are prefixes, not evidence of tool completion. -/
namespace AgentKernel.Joint

structure Answer where
  batch : Dispatch.Batch
  attempt : Nat
  snapshot : List Nat
  projected : List Nat

structure Packet where
  batch : Dispatch.Batch
  receipt : Mailbox.Receipt

def bind (s : Mailbox.State) (a : Answer) : Packet :=
  ⟨a.batch, Mailbox.receipt s a.attempt a.snapshot a.projected⟩

abbrev Row := Dispatch.Batch × List Dispatch.Grant

def record (ms : List Delivery.Event) : Control.Event → List Delivery.Event
  | .hookStop => ms ++ [.suspend]
  | .limit => ms ++ [.block]
  | _ => ms

inductive Exit where
  | cancelled | error | settlementDue | unhandledError

def Exit.cleanup (ms : List Delivery.Event) : Exit → List Delivery.Event
  | .cancelled => ms ++ [.suspend]
  | .error => ms ++ [.block]
  | .settlementDue | .unhandledError => ms

structure Session where
  owner : Nat
  store : Delivery.Store
  mailbox : Mailbox.State

def Session.visible (base : Session) := Delivery.log base.owner base.store

def Session.current (base : Session) (retire : Nat → Bool) (ms : List Delivery.Event) :=
  (base.visible ms).foldl (Mailbox.step retire) base.mailbox

/-- The lists are observations in chronological order. The witness is indexed
by control state and pending packet, not by the properties we want to prove. -/
inductive Trace (b : Nat) (retire : Nat → Bool) (base : Session) :
    Control.State → Option Packet → List Delivery.Event → List Row → Prop where
  | start : Trace b retire base Control.start none [] []
  | advance {s t ms rows e} (prev : Trace b retire base s none ms rows)
      (ordinary : e ≠ .answered) (notAct : e ≠ .acted) (normal : e ≠ .abort)
      (ok : Control.step b s e = some t) :
      Trace b retire base t none (record ms e) rows
  | transaction {s ms rows} (prev : Trace b retire base s none ms rows)
      (atReceive : s.pc = .receive ∨ s.pc = .steer) (id : Nat) (op : MQ.Op) (hot : Bool) :
      Trace b retire base s none (ms ++ [.tx id op hot]) rows
  | full {s ms rows} (prev : Trace b retire base s none ms rows)
      (preparing : s.pc = .compact ∨ s.pc = .reason) :
      Trace b retire base s none (ms ++ [.full]) rows
  | answer {s t ms rows} (prev : Trace b retire base s none ms rows)
      (ok : Control.step b s .answered = some t) (a : Answer) :
      Trace b retire base t (some (bind (base.current retire ms) a))
        (ms ++ [.capture (bind (base.current retire ms) a).receipt]) rows
  | applied {s t ms rows p} (prev : Trace b retire base s (some p) ms rows)
      (ok : Control.step b s .acted = some t) (committed : Bool) :
      Trace b retire base t none (ms ++ [.act p.receipt committed])
        (rows ++ [(p.batch, Dispatch.dispatch p.batch)])
  | interrupted {s t ms rows p} (prev : Trace b retire base s p ms rows) (why : Exit)
      (ok : Control.step b s .abort = some t) :
      Trace b retire base t none (Exit.cleanup ms why) rows

def Checked (rows : List Row) : Prop :=
  ∀ r ∈ rows, ∀ g ∈ r.2, Dispatch.Authorized r.1 g

theorem composed {b retire base s p ms rows}
    (tr : Trace b retire base s p ms rows) :
    Control.Inv b s ∧ rows.length = s.acts ∧ Checked rows ∧
    (p.isSome = true ↔ s.pc = .act) := by
  induction tr with
  | start => simp [Control.initial, Control.start, Control.Inv, Control.credit, Checked]
  | @advance s t ms rows e _ ordinary notAct normal ok ih =>
    refine ⟨Control.preserve ih.1 ok, ?_⟩
    obtain ⟨_, count, granted, pc⟩ := ih
    rcases s with ⟨ph, used, acts⟩
    cases ph <;> cases e <;> simp [Control.step] at ok <;>
      (try obtain ⟨_, rfl⟩ := ok) <;> (try subst t) <;> simp_all
  | transaction _ _ _ _ _ ih | full _ _ ih => exact ih
  | @answer s t ms rows _ ok a ih =>
    refine ⟨Control.preserve ih.1 ok, ?_⟩
    rcases s with ⟨ph, used, acts⟩
    cases ph <;> simp [Control.step] at ok <;>
      (try obtain ⟨_, rfl⟩ := ok) <;> (try subst t) <;> simp_all
  | @applied s t ms rows p _ ok committed ih =>
    refine ⟨Control.preserve ih.1 ok, ?_⟩
    obtain ⟨_, count, granted, phase⟩ := ih
    have pc : s.pc = .act := phase.mp rfl
    simp [Control.step, pc] at ok
    subst t
    refine ⟨by simp [count], ?_, by simp⟩
    intro r mem
    rcases List.mem_append.mp mem with old | new
    · exact granted r old
    · simp only [List.mem_singleton] at new
      subst r
      exact Dispatch.batch_authorized _
  | @interrupted s t ms rows p _ why ok ih =>
    refine ⟨Control.preserve ih.1 ok, ?_⟩
    rcases s with ⟨ph, used, acts⟩
    cases ph <;> simp [Control.step] at ok <;> subst t <;>
      exact ⟨ih.2.1, ih.2.2.1, by simp⟩

/-- A running loop has no operation that physically erases durable history. -/
theorem no_erase {b retire base s p ms rows}
    (tr : Trace b retire base s p ms rows) (d : Nat) :
    Delivery.erases d ms = 0 := by
  induction tr with
  | start => rfl
  | @advance _ _ _ _ e _ _ _ _ _ ih =>
    cases e <;> simp_all only [record, Delivery.erases, List.filterMap_append,
      List.filterMap_cons, List.filterMap_nil, List.append_nil]
  | @interrupted _ _ _ _ _ _ why _ ih =>
    cases why <;> simp_all only [Exit.cleanup, Delivery.erases, List.filterMap_append,
      List.filterMap_cons, List.filterMap_nil, List.append_nil]
  | transaction _ _ _ _ _ ih | full _ _ ih | answer _ _ _ ih | applied _ _ _ ih =>
    simpa [Delivery.erases, List.filterMap_append] using ih

theorem end_to_end {b retire base s p ms rows}
    (tr : Trace b retire base s p ms rows) (d : Nat)
    (initial : (base.mailbox d).phase.live.toNat ≤ Delivery.hist base.store d) :
    rows.length ≤ b ∧ Checked rows ∧
    Mailbox.confirmations retire base.mailbox (base.visible ms) d ≤ 1 ∧
    Mailbox.confirmations retire base.mailbox (base.visible ms) d +
       (base.current retire ms d).phase.live.toNat =
       (base.mailbox d).phase.live.toNat +
       Mailbox.admissions retire base.mailbox (base.visible ms) d := by
  obtain ⟨⟨le, paid, _⟩, count, granted, _⟩ := composed tr
  exact ⟨by omega, granted,
    Delivery.at_most_once base.owner d base.store ms retire base.mailbox initial (no_erase tr d),
    Mailbox.balance _ _ _ _⟩

/-- One real admission and one confirmation, even after a Full. A trace
witness rules out the degenerate implementation that never takes a step. -/
theorem can_act :
    ∃ ms rows, Trace 1 (fun _ => true) ⟨4, Delivery.empty, Mailbox.empty⟩ ⟨.stopped, 1, 1⟩ none ms rows ∧
      Mailbox.confirmations (fun _ => true) Mailbox.empty (Delivery.log 4 Delivery.empty ms) 7 = 1 ∧
      ∃ row ∈ rows, row.2 ≠ [] := by
  let c : Dispatch.Call := ⟨"u", "Read", "x"⟩
  let b : Dispatch.Batch := ⟨fun _ => some ⟨"builtin", "Read"⟩, [c], fun raw _ => some raw⟩
  let a : Answer := ⟨b, 3, [7], [7]⟩
  have h0 := Trace.start (b := 1) (retire := fun _ => true)
    (base := ⟨4, Delivery.empty, Mailbox.empty⟩)
  have queued := Trace.transaction h0 (.inl rfl) 7 (.enqueue ⟨4, 88, 0, .terminal⟩ 1) false
  have h1 := Trace.transaction queued (.inl rfl) 7 (.receive 4 1 false) true
  have h2 := Trace.advance (t := ⟨.compact, 1, 0⟩) (e := .admit) h1 (by decide) (by decide) (by decide) rfl
  have h3 := Trace.full h2 (.inl rfl)
  have h4 := Trace.advance (t := ⟨.reason, 1, 0⟩) (e := .prepared) h3 (by decide) (by decide) (by decide) rfl
  have h5 := Trace.answer (t := ⟨.act, 1, 0⟩) h4 rfl a
  have h6 := Trace.applied (t := ⟨.receive, 1, 1⟩) h5 rfl true
  have h7 := Trace.advance (t := ⟨.stopped, 1, 1⟩) (e := .limit) h6 (by decide) (by decide) (by decide) rfl
  exact ⟨_, _, h7, rfl, (b, Dispatch.dispatch b), .head _, by
    change Dispatch.dispatch b ≠ []
    simp [b, c, Dispatch.dispatch, Dispatch.check, Dispatch.idGate]⟩

/-- A Hook stop and an exhausted budget must not leave Ready work behind. -/
theorem stopped_cleanup (s : Mailbox.State) (d : Nat) (ready : (s d).phase = .ready)
    (retire : Nat → Bool) :
    ((Delivery.log 4 Delivery.empty (record [] .hookStop)).foldl (Mailbox.step retire) s d).phase = .suspended ∧
    ((Delivery.log 4 Delivery.empty (record [] .limit)).foldl (Mailbox.step retire) s d).phase = .blocked := by
  simp [record, Delivery.log, Delivery.observe, Mailbox.step, ready, Mailbox.Phase.live]

end AgentKernel.Joint
