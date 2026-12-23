import AgentKernel.Joint

/-! Control is a safety abstraction. Keep the old transition system intact and
compare it to a restriction by the Rust tool-boundary guard. The selected
instruction predicate is still external. -/
namespace H33.Control
open AgentKernel AgentKernel.Control

/-- The guard consults the previous successful Act. A new invocation has
no such Act, even when the transcript already contains tool results. -/
def allowed (tools : Bool) : Event → Bool
  | .defer => tools
  | .idle | .retry => !tools
  | _ => true

/-- Event paired with that Act's tool flag, ignored except at an Act. -/
def screened (b : Nat) (s : State) (tools : Bool) : List (Event × Bool) → Option State
  | [] => some s
  | (e, next) :: es => do
    if !allowed tools e then none
    let t ← step b s e
    screened b t (if e = .acted then next else tools) es

theorem project {b s tools xs t} (h : screened b s tools xs = some t) :
    run b s (xs.map Prod.fst) = some t := by
  induction xs generalizing s tools with
  | nil => exact h
  | cons pair tail ih =>
    obtain ⟨e, next⟩ := pair
    cases a : allowed tools e <;> cases k : step b s e <;>
      simp [screened, a, k, run] at h ⊢
    exact ih h

/-- Restriction does not invalidate H07's budget bound. -/
theorem budget {b xs t} (h : screened b start false xs = some t) :
    t.acts ≤ t.used ∧ t.used ≤ b := acts_bounded (project h)

/-- First admit, no previous tool Act. Both early and late defer are extra
abstract paths. -/
theorem extra_defer :
    run 1 start [.admit, .defer] = some ⟨.steer, 1, 0⟩ ∧
    run 1 start [.admit, .prepared, .defer] = some ⟨.steer, 1, 0⟩ ∧
    screened 1 start false [(.admit, false), (.defer, false)] = none ∧
    screened 1 start false [(.admit, false), (.prepared, false), (.defer, false)] = none := by
  decide

private def paid : List (Event × Bool) :=
  [(.admit, false), (.prepared, false), (.answered, false), (.acted, true),
   (.admit, false), (.defer, false)]

/-- With tool results, a deferred request can proceed on its prepaid credit.
The idle branch and the queue retries inside it are then closed. -/
theorem after_tools :
    screened 2 start false paid = some ⟨.steer, 2, 1⟩ ∧
    screened 2 start false (paid ++ [(.admit, false)]) = some ⟨.compact, 2, 1⟩ ∧
    screened 2 start false (paid ++ [(.idle, false)]) = none ∧
    screened 2 start false (paid ++ [(.retry, false)]) = none ∧
    run 2 start (paid.map Prod.fst ++ [.idle]) = some ⟨.stopped, 2, 1⟩ ∧
    run 2 start (paid.map Prod.fst ++ [.retry]) = some ⟨.steer, 2, 1⟩ := by decide

/-- prior = 0,1,2 means first, after a final answer, after tools.
    point = 0,1,2,3 means early defer, late defer, idle, idle after defer. -/
def probeTools (fine : Bool) (prior point : Nat) : Bool :=
  let earlier : List (Event × Bool) := if prior == 0 then [] else
    [(.admit, false), (.prepared, false), (.answered, false), (.acted, prior == 2)]
  let tail : List Event := match point with
    | 0 => [.admit, .defer]
    | 1 => [.admit, .prepared, .defer]
    | 2 => [.idle]
    | _ => [.admit, .defer, .idle]
  let es := earlier ++ tail.map fun e => (e, false)
  if fine then (screened 2 start false es).isSome
  else (run 2 start (es.map Prod.fst)).isSome

/-- Count receipt captures, not covered deliveries. -/
def captures (ms : List Delivery.Event) : Nat :=
  (ms.filter fun e => match e with | .capture _ => true | _ => false).length

/-- Joint.Trace delays capture until an answer. Before the first answer,
a Rust request may already have set a record InFlight. -/
theorem capture_clock {b retire base s p ms rows}
    (tr : Joint.Trace b retire base s p ms rows) (alive : s.pc ≠ .stopped) :
    captures ms = rows.length + p.isSome.toNat := by
  induction tr with
  | start => rfl
  | @advance s t ms rows e _ _ _ _ ok ih =>
    have pre : s.pc ≠ .stopped := by
      intro dead
      simp [step, dead] at ok
    specialize ih pre
    cases e <;> simpa [Joint.record, captures] using ih
  | @transaction s _ _ _ _ _ _ _ ih | @full s _ _ _ _ ih =>
    simpa [captures] using ih alive
  | @answer s t _ _ _ ok _ ih =>
    have pre : s.pc ≠ .stopped := by
      intro dead
      simp [step, dead] at ok
    simpa [captures] using congrArg Nat.succ (ih pre)
  | @applied s t _ _ _ _ ok _ ih =>
    have pre : s.pc ≠ .stopped := by
      intro dead
      simp [step, dead] at ok
    simpa [captures] using ih pre
  | @interrupted s _ _ _ _ _ _ ok _ =>
    cases pc : s.pc <;> simp [step, pc] at ok <;> subst_vars <;> contradiction

theorem first_reason {b retire base s p ms rows}
    (tr : Joint.Trace b retire base s p ms rows) (pc : s.pc = .reason) (first : s.acts = 0) :
    captures ms = 0 := by
  obtain ⟨_, rowCount, _, packet⟩ := Joint.composed tr
  have noPacket : p.isSome = false := by
    cases p <;> simp [pc] at packet ⊢
  rw [capture_clock tr (by simp [pc]), rowCount, first, noPacket]
  rfl

/-- Moving capture earlier need not be invisible to phase observers, even
though a single capture leaves the protection and raw bits unchanged. -/
theorem capture_projection (retire s r d) :
    let a := Mailbox.step retire s (.capture r) d
    a.phase.live = (s d).phase.live ∧ a.raw = (s d).raw := by
  simp only [Mailbox.step]
  split
  · rename_i h
    exact ⟨h.2.symm, rfl⟩
  · exact ⟨rfl, rfl⟩

theorem first_inflight :
    let retire := fun _ : Nat => false
    let base : Joint.Session := ⟨4, Delivery.empty, Mailbox.empty⟩
    let events : List Delivery.Event :=
      [.tx 1 (.enqueue ⟨4, 88, 0, .terminal⟩ 1) false, .tx 1 (.receive 4 1 false) true]
    let current := base.current retire events
    let r := Mailbox.receipt current 7 [1] [1]
    Joint.Trace 1 retire base ⟨.reason, 1, 0⟩ none events [] ∧
    Delivery.hist (events.foldl Delivery.next base.store) 1 = 1 ∧
    (current 1).phase = .ready ∧ r.ids = [1] ∧
    (Mailbox.step retire current (.capture r) 1).phase = .flight 7 := by
  intro retire base events current r
  have init := Joint.Trace.start (b := 1) (retire := retire) (base := base)
  have queued := Joint.Trace.transaction init (.inl rfl) 1 (.enqueue ⟨4, 88, 0, .terminal⟩ 1) false
  have received := Joint.Trace.transaction queued (.inl rfl) 1 (.receive 4 1 false) true
  have paid := Joint.Trace.advance (e := .admit) (t := ⟨.compact, 1, 0⟩)
    received
    (by decide) (by decide) (by decide) rfl
  exact ⟨Joint.Trace.advance (e := .prepared) paid (by decide) (by decide) (by decide) rfl,
    rfl, rfl, rfl, rfl⟩

end H33.Control
