import AgentKernel.Round
import H07.Core

/-! The single-result guarantee for an ordinary round is conditional on an
observed new handoff, actual projection and a successful commit. -/
namespace H07.Pages
open AgentKernel

/-- An isolated capture and Act. A failed barrier cannot confirm any ID. -/
theorem ack_iff (s : Mailbox.State) (retire : Nat → Bool) (a : Joint.Answer)
    (ok : Bool) (d : Nat) :
    let r := (Joint.bind s a).receipt
    Mailbox.confirmations retire s [.capture r, .act r ok] d = 1 ↔
      ok = true ∧ d ∈ a.snapshot ∧ d ∈ a.projected ∧ (s d).phase.live = true := by
  intro r
  cases ok
  · simp [Mailbox.confirmations, Mailbox.confirms]
  · have result := Mailbox.fresh_commit retire s a.attempt a.snapshot a.projected d
    change Mailbox.confirms _ (.act r true) d = true ↔ _ at result
    simpa only [Mailbox.confirmations, show Mailbox.confirms s (.capture r) d = false from rfl,
      Bool.toNat_false, Nat.zero_add, Nat.add_zero, Bool.toNat_eq_one, true_and] using result

/-- The storage row, projected ID and commit barrier all matter. The whole
trajectory is built by the kernel, with the same receipt consumed by Act. -/
theorem single_result {owner q retire flags x a ok s}
    (run : Round.serve owner q retire flags [x] a ok = some s) :
    AgentKernel.Core.Safe s ∧
    (Mailbox.confirmations retire Mailbox.empty (Delivery.log owner q s.events) x.key.id = 1 ↔
      ok = true ∧ x.key.id ∈ a.snapshot ∧ x.key.id ∈ a.projected ∧
      (q x.key.id).history = none ∧ x.suppressed = false ∧ flags.wakeOnly x.key = false ∧
      flags.installed x.key = true ∧ ∃ body, (q x.key.id).pending = some ⟨body, x.key.time⟩ ∧
        body.thread = owner ∧ body.kind = .terminal) := by
  refine ⟨AgentKernel.Core.safe_segment (Round.valid run), ?_⟩
  rw [← Intake.notified_iff owner flags x q]
  unfold Round.serve at run
  split at run
  · contradiction
  obtain rfl := Option.some.inj run
  simp only [Round.events, Round.captured, Intake.page, Receive.no_cut none [x] (.inr rfl),
    List.map_cons, List.map_nil, List.cons_append, List.nil_append, Joint.Session.current,
    Joint.Session.visible, Delivery.log, List.append_nil,
    show ∀ q' r, Delivery.observe owner q' (.capture r) = [.capture r] from fun _ _ => rfl,
    show ∀ q' r, Delivery.observe owner q' (.act r ok) = [.act r ok] from fun _ _ => rfl]
  rcases Intake.signal_shape owner flags x q with h | h
  · simp only [h, List.nil_append, List.foldl_nil, ack_iff]
    simp [Mailbox.empty, Mailbox.Phase.live]
  · simp only [h, List.cons_append, List.nil_append, List.foldl_cons, List.foldl_nil]
    rw [Mailbox.confirmations, show Mailbox.confirms Mailbox.empty (.receive x.key.id)
      x.key.id = false from rfl, Bool.toNat_false, Nat.zero_add]
    simp only [ack_iff]
    simp [Mailbox.step, Mailbox.empty, Mailbox.Phase.live]

/-- Even if future segments request exactly the right ID, a prior cold
cut with an outstanding responsibility precludes a new confirmation. -/
theorem lost_at_cut {rest : List AgentKernel.Core.Segment}
    (ok : AgentKernel.Core.Chain 4 H07.Core.retired Delivery.empty
      (H07.Core.stopPoint :: rest)) :
    Delivery.coldTotals 4 7 H07.Core.retired Delivery.empty
      ((H07.Core.stopPoint :: rest).map AgentKernel.Core.Segment.events) = 0 := by
  apply AgentKernel.Core.no_late_ack ok
  change 0 < 1 + AgentKernel.Core.outstanding 4 7 H07.Core.retired
    (H07.Core.stopPoint.after Delivery.empty) rest
  omega

/-- Evaluate the actual segment log. None denotes a selected stop, not
a failed Act. The tool IDs describe readiness, not external effects. -/
def observe (flags : Intake.Flags) (stop : Bool) (projected : List Nat) (ok : Bool) :=
  let q := Delivery.next Delivery.empty (.tx 7 (.enqueue ⟨4, 88, 0, .terminal⟩ 1) false)
  let x : Receive.Row := ⟨⟨1, 7⟩, stop, false, true⟩
  let a : Joint.Answer := ⟨H07.Core.batch, 3, [7], projected⟩
  let retire := fun _ : Nat => false
  (Round.serve 4 q retire flags [x] a ok).map fun s =>
    (Mailbox.confirmations retire Mailbox.empty (Delivery.log 4 q s.events) 7,
     s.rows.flatMap fun row => row.2.map fun g => g.applied.id)

theorem controls :
    observe {} false [7] true = some (1, ["a", "b"]) ∧
    observe {} false [7,7] true = some (1, ["a", "b"]) ∧
    observe {} false [] true = some (0, ["a", "b"]) ∧
    observe {} false [7] false = some (0, ["a", "b"]) ∧
    observe { installed := fun _ => false } false [7] true = some (0, ["a", "b"]) ∧
    observe {} true [7] true = none := by
  exact ⟨rfl, rfl, rfl, rfl, rfl, rfl⟩

end H07.Pages
