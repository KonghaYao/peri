import AgentKernel.Intake
import AgentKernel.Core

/-! One ordinary RCRA round, assembled from the primitive transitions. Host
admission and response are supplied by the caller. This path has no interposed
stop, deferral, Full or failure before Act. The commit barrier may fail. -/
namespace AgentKernel.Round
open Joint

def captured (base : Session) (retire : Nat → Bool) (ms : List Delivery.Event) (a : Answer) :=
  (bind (base.current retire ms) a).receipt

def events (base : Session) (retire : Nat → Bool) (ms : List Delivery.Event)
    (a : Answer) (ok : Bool) :=
  let r := captured base retire ms a
  ms ++ [.capture r, .act r ok]

/-- A continuation rule. The caller only supplies the input, never the grants. -/
theorem advance {b retire base used acts ms rows}
    (tr : Trace b retire base ⟨.receive, used, acts⟩ none ms rows)
    (room : used < b) (a : Answer) (ok : Bool) :
    Trace b retire base ⟨.receive, used+1, acts+1⟩ none (events base retire ms a ok)
      (rows ++ [(a.batch, Dispatch.dispatch a.batch)]) := by
  have admit := Trace.advance (t := ⟨.compact, used+1, acts⟩) (e := .admit) tr
    (by decide) (by decide) (by decide) (by simp [Control.step, room])
  have prep := Trace.advance (t := ⟨.reason, used+1, acts⟩) (e := .prepared) admit
    (by decide) (by decide) (by decide) rfl
  have ans := Trace.answer (t := ⟨.act, used+1, acts⟩) prep rfl a
  unfold events
  rw [show ∀ r : Mailbox.Receipt, ms ++ [.capture r, .act r ok] =
        (ms ++ [.capture r]) ++ [.act r ok] from fun _ => by simp]
  exact Trace.applied ans rfl ok

/-- A cold round with one unit of budget left has no cutoff watermark.
This constructs the admitted path only. A storage error, a conflict, idle
or a refusal to continue must be handled before choosing this path. -/
def serve (owner : Nat) (q : Delivery.Store) (retire : Nat → Bool) (flags : Intake.Flags)
    (xs : List Receive.Row) (a : Answer) (ok : Bool) : Option Core.Segment :=
  if (Receive.select none xs).stop then none
  else some ⟨1, ⟨.receive, 1, 1⟩, none,
    events ⟨owner, q, Mailbox.empty⟩ retire (Intake.page owner flags none xs) a ok,
    [(a.batch, Dispatch.dispatch a.batch)]⟩

theorem stopped_iff (owner q retire flags xs a ok) :
    serve owner q retire flags xs a ok = none ↔
      ∃ x ∈ xs, x.hookStop = true ∧ x.suppressed = false := by
  rw [← Receive.stop_iff none xs]
  simp [serve]

theorem valid {owner q retire flags xs a ok s}
    (made : serve owner q retire flags xs a ok = some s) :
    Core.Valid owner retire q s := by
  unfold serve at made
  split at made
  · contradiction
  obtain rfl := Option.some.inj made
  have first := Trace.start (b := 1) (retire := retire) (base := ⟨owner, q, Mailbox.empty⟩)
  have receive := Intake.extend first (.inl rfl) flags none xs
  exact advance receive (by decide) a ok

end AgentKernel.Round
