import H07.Progress
import H07.Dispatch
import H07.Mailbox

/-! Synchronized observations of one RCRA execution. A completed Act
consumes the *same* receipt and catalog as its corresponding Reason.
Points before a failed Act are prefixes, not evidence of tool completion. -/
namespace H07.Joint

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

def record (ms : List Mailbox.Event) : Control.Event → List Mailbox.Event
  | .hookStop => ms ++ [.suspend]
  | .limit => ms ++ [.block]
  | _ => ms

inductive Exit where
  | cancelled | error | settlementDue | unhandledError

def Exit.cleanup (ms : List Mailbox.Event) : Exit → List Mailbox.Event
  | .cancelled => ms ++ [.suspend]
  | .error => ms ++ [.block]
  | .settlementDue | .unhandledError => ms

/-- The lists are observations in chronological order. The witness is indexed
by control state and pending packet, not by the properties we want to prove. -/
inductive Trace (b : Nat) (retire : Nat → Bool) (base : Mailbox.State) :
    Control.State → Option Packet → List Mailbox.Event → List Row → Prop where
  | start : Trace b retire base Control.start none [] []
  | advance {s t ms rows e} (prev : Trace b retire base s none ms rows)
      (ordinary : e ≠ .answered) (notAct : e ≠ .acted) (normal : e ≠ .abort)
      (ok : Control.step b s e = some t) :
      Trace b retire base t none (record ms e) rows
  | handoff {s ms rows} (prev : Trace b retire base s none ms rows)
      (atReceive : s.pc = .receive ∨ s.pc = .steer) (id : Nat) :
      Trace b retire base s none (ms ++ [.receive id]) rows
  | full {s ms rows} (prev : Trace b retire base s none ms rows)
      (preparing : s.pc = .compact ∨ s.pc = .reason) :
      Trace b retire base s none (ms ++ [.full]) rows
  | answer {s t ms rows} (prev : Trace b retire base s none ms rows)
      (ok : Control.step b s .answered = some t) (a : Answer) :
      Trace b retire base t (some (bind (ms.foldl (Mailbox.step retire) base) a))
        (ms ++ [.capture (bind (ms.foldl (Mailbox.step retire) base) a).receipt]) rows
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
  | handoff _ _ _ ih | full _ _ ih => exact ih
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

theorem end_to_end {b retire base s p ms rows}
    (tr : Trace b retire base s p ms rows) (d : Nat) (keep : retire d = false) :
    rows.length ≤ b ∧ Checked rows ∧
    Mailbox.confirmations retire base ms d ≤ 1 ∧
    Mailbox.confirmations retire base ms d +
       (ms.foldl (Mailbox.step retire) base d).phase.live.toNat =
       (base d).phase.live.toNat + Mailbox.admissions retire base ms d := by
  obtain ⟨⟨le, paid, _⟩, count, granted, _⟩ := composed tr
  exact ⟨by omega, granted, Mailbox.retained_at_most_once _ _ _ _ keep, Mailbox.balance _ _ _ _⟩

/-- One real admission and one confirmation, even after a Full. A trace
witness rules out the degenerate implementation that never takes a step. -/
theorem can_act :
    ∃ ms rows, Trace 1 (fun _ => false) Mailbox.empty ⟨.stopped, 1, 1⟩ none ms rows ∧
      Mailbox.confirmations (fun _ => false) Mailbox.empty ms 7 = 1 ∧
      ∃ row ∈ rows, row.2 ≠ [] := by
  let c : Dispatch.Call := ⟨"u", "Read", "x"⟩
  let b : Dispatch.Batch := ⟨fun _ => some ⟨"builtin", "Read"⟩, [c], fun raw _ => some raw⟩
  let a : Answer := ⟨b, 3, [7], [7]⟩
  have h0 := Trace.start (b := 1) (retire := fun _ => false) (base := Mailbox.empty)
  have h1 := Trace.handoff h0 (.inl rfl) 7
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
    ((record [] .hookStop).foldl (Mailbox.step retire) s d).phase = .suspended ∧
    ((record [] .limit).foldl (Mailbox.step retire) s d).phase = .blocked := by
  simp [record, Mailbox.step, ready, Mailbox.Phase.live]

/-- The control bound does not bound the number of mailbox operations. -/
theorem handoff_unbounded (n : Nat) :
    ∃ ms, Trace 0 (fun _ => false) Mailbox.empty Control.start none ms [] ∧ ms.length = n := by
  induction n with
  | zero => exact ⟨_, .start, rfl⟩
  | succ n ih =>
    obtain ⟨ms,h,count⟩ := ih
    exact ⟨_, Trace.handoff h (.inl rfl) n, by simp [count]⟩

end H07.Joint
