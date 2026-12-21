import AgentKernel.Core
import H07.Joint
import H07.LongContext
import H07.Prefix

/-! Re-export cold-run invariants. Concrete multi-tool witnesses and playback
comparisons below remain specific to this topic. -/
namespace H07.Core

export AgentKernel.Core (Segment Valid Chain finish outstanding Safe exact_batches safe_segment
  conservation stable no_late_ack every_prefix extend)

namespace Segment
export AgentKernel.Core.Segment (mk budget control pending events rows after)
end Segment

open Joint

/-- Two valid calls plus a third one rejected by the approval step. -/
def batch : Dispatch.Batch :=
  ⟨fun c => some ⟨"workspace", c.name⟩,
   [⟨"a", "Read", "src"⟩, ⟨"b", "Grep", "term"⟩, ⟨"c", "Write", "dst"⟩],
   fun c _ => if c.name = "Write" then none else some c⟩

def receiptEvents : List Delivery.Event :=
  [.tx 7 (.enqueue ⟨4, 88, 0, .terminal⟩ 1) false, .tx 7 (.receive 4 1 false) true]

def cold (q : Delivery.Store) : Session := ⟨4, q, Mailbox.empty⟩
def retired : Nat → Bool := fun _ => true

def answerAt (q : Delivery.Store) :=
  bind ((cold q).current retired receiptEvents) ⟨batch, 3, [7], [7]⟩

def stopPoint : Segment := ⟨1, Control.start, none, receiptEvents, []⟩

def completed (q : Delivery.Store) : Segment :=
  let r := (answerAt q).receipt
  ⟨1, ⟨.receive, 1, 1⟩, none, receiptEvents ++ [.capture r, .act r true],
    [(batch, Dispatch.dispatch batch)]⟩

theorem at_receive (q : Delivery.Store) : Valid 4 retired q stopPoint := by
  have init := Trace.start (b := 1) (retire := retired) (base := cold q)
  have put := Trace.transaction init (.inl rfl) 7 (.enqueue ⟨4, 88, 0, .terminal⟩ 1) false
  exact Trace.transaction put (.inl rfl) 7 (.receive 4 1 false) true

theorem admitted_pair (q : Delivery.Store) :
    Valid 4 retired q (completed q) ∧
    ((completed q).rows.flatMap fun r => r.2.map fun g => g.applied.id) = ["a", "b"] := by
  have h : Trace 1 retired (cold q) Control.start none receiptEvents [] := at_receive q
  have h1 := Trace.advance (t := ⟨.compact, 1, 0⟩) (e := .admit) h (by decide) (by decide) (by decide) rfl
  have h2 := Trace.advance (t := ⟨.reason, 1, 0⟩) (e := .prepared) h1 (by decide) (by decide) (by decide) rfl
  have h3 := Trace.answer (t := ⟨.act, 1, 0⟩) h2 rfl ⟨batch, 3, [7], [7]⟩
  exact ⟨Trace.applied (t := ⟨.receive, 1, 1⟩) h3 rfl true, rfl⟩

/-- Even a valid two-tool run after a crash cannot recreate a dropped
hot responsibility by enqueueing the same alert again. -/
theorem interrupted_pair :
    let xs := [stopPoint, completed (stopPoint.after Delivery.empty)]
    Chain 4 retired Delivery.empty xs ∧ outstanding 4 7 retired Delivery.empty xs = 1 ∧
    Delivery.coldTotals 4 7 retired Delivery.empty (xs.map Segment.events) = 0 ∧
    Delivery.coldTotals 4 7 retired Delivery.empty [(completed Delivery.empty).events] = 1 := by
  exact ⟨⟨at_receive _, (admitted_pair _).1, trivial⟩, rfl, rfl, rfl⟩

/-- No a priori session-wide bound is needed. Within one invocation with
enough budget, every round can actually admit both tools, even with no MQ input. -/
theorem many_rounds (b n : Nat) (room : n ≤ b) (base : Session) (retire : Nat → Bool) :
    ∃ ms rows, Trace b retire base ⟨.receive, n, n⟩ none ms rows ∧
      rows.length = n ∧ ∀ row ∈ rows, (row.2.map fun g => g.applied.id) = ["a", "b"] := by
  induction n with
  | zero => exact ⟨[], [], Trace.start, rfl, by simp⟩
  | succ n ih =>
    obtain ⟨ms, rows, prev, len, pairs⟩ := ih (by omega)
    have admit := Trace.advance (t := ⟨.compact, n+1, n⟩) (e := .admit) prev
      (by decide) (by decide) (by decide) (by simp [Control.step, show n < b by omega])
    have prep := Trace.advance (t := ⟨.reason, n+1, n⟩) (e := .prepared) admit
      (by decide) (by decide) (by decide) rfl
    have ans := Trace.answer (t := ⟨.act, n+1, n⟩) prep rfl ⟨batch, n, [], []⟩
    refine ⟨_, _, Trace.applied (t := ⟨.receive, n+1, n+1⟩) ans rfl true, by simp [len], ?_⟩
    intro row mem
    rcases List.mem_append.mp mem with old | new
    · exact pairs row old
    · obtain rfl := List.mem_singleton.mp new
      rfl

/-- Successive host admissions use a single coherent stream of stores. -/
def atStart : Nat → Delivery.Store
  | 0 => Delivery.empty
  | n+1 => (completed (atStart n)).after (atStart n)

def stream (n : Nat) := completed (atStart n)

theorem stream_prefix (n : Nat) :
    Chain 4 retired Delivery.empty ((List.range n).map stream) ∧
    finish Delivery.empty ((List.range n).map stream) = atStart n ∧
    ((stream n).rows.flatMap fun r => r.2.map fun g => g.applied.id) = ["a", "b"] := by
  induction n with
  | zero => exact ⟨trivial, rfl, (admitted_pair _).2⟩
  | succ n ih =>
    rw [List.range_succ, List.map_append, List.map_singleton]
    refine ⟨extend ih.1 ?_, ?_, (admitted_pair _).2⟩
    · rw [ih.2.1]
      exact (admitted_pair _).1
    · unfold finish at *
      rw [List.foldl_append, ih.2.1]
      rfl

section Playback
open H07.Durable.Context

/-- Read own rows by segment, preserving the inherited region exactly once.
Filter using the corresponding committed flags, before any consumer projection. -/
def pagedView (s : Snapshot) (xs : List LongContext.Row) (n b : Nat) : View :=
  ⟨region s.inheritedFlags s.ancestor,
   region s.ownFlags
     ((LongContext.segments n b xs.length xs).flatten.map LongContext.Row.payload)⟩

theorem paged_reopen (s : Snapshot) (xs : List LongContext.Row)
    (same : xs.map LongContext.Row.payload = s.own) (hs : Separated s)
    (n b : Nat) (reads : List Read) :
    pagedView s xs n b = openings s reads := by
  rw [reopen_exact s hs, pagedView, LongContext.reassemble n b _ _ (Nat.le_refl _), same]
  rfl

/-- The two reads may use different page limits. A restarted computation
observes the old normalized prefix if all old per-row projections are frozen. -/
theorem paged_prefix (s : Snapshot) (updates : List Update)
    (xs ys : List LongContext.Row) (old : xs.map LongContext.Row.payload = s.own)
    (new : ys.map LongContext.Row.payload = (updates.foldl applyUpdate s).own)
    (hs : Separated s) (ht : Separated (updates.foldl applyUpdate s))
    (frozen : ∀ e ∈ s.own, s.ownFlags e.id = (updates.foldl applyUpdate s).ownFlags e.id)
    (n b m c : Nat) (p : Prefix.Layout) (emit : Entry × Flags → List String) :
    let first := Prefix.request p emit (pagedView s xs n b)
    let next := Prefix.request p emit (pagedView (updates.foldl applyUpdate s) ys m c)
    Prefix.lcp first next = first.length := by
  simp only [paged_reopen _ _ old hs n b [], paged_reopen _ _ new ht m c []]
  exact Prefix.frozen_request s updates [] [] hs ht frozen p emit

end Playback

end H07.Core
