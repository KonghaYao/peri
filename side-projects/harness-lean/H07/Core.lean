import H07.Joint
import H07.LongContext
import H07.Prefix

/-! H07, one owner across cold starts. Each segment is a prefix of a
single executor run. No in-memory packet or mailbox is reused after death.
Run boundaries are supplied by the host; there is no automatic new admission. -/
namespace H07.Core

open Joint

structure Segment where
  budget : Nat
  control : Control.State
  pending : Option Packet
  events : List Delivery.Event
  rows : List Row

def Segment.after (s : Segment) (q : Delivery.Store) := s.events.foldl Delivery.next q

def Valid (owner : Nat) (retire : Nat → Bool) (q : Delivery.Store) (s : Segment) : Prop :=
  Trace s.budget retire ⟨owner, q, Mailbox.empty⟩ s.control s.pending s.events s.rows

/-- The successor actually uses its predecessor's durable state. -/
def Chain (owner : Nat) (retire : Nat → Bool) : Delivery.Store → List Segment → Prop
  | _, [] => True
  | q, s :: rest => Valid owner retire q s ∧ Chain owner retire (s.after q) rest

def finish (q : Delivery.Store) (xs : List Segment) :=
  xs.foldl (fun store s => s.after store) q

/-- Count live responsibilities at the end of each segment. At the last
boundary a responsibility may still be pending; at earlier cuts it was lost. -/
def outstanding (owner id : Nat) (retire : Nat → Bool) :
    Delivery.Store → List Segment → Nat
  | _, [] => 0
  | q, s :: rest =>
    let ms := Delivery.log owner q s.events
    (ms.foldl (Mailbox.step retire) Mailbox.empty id).phase.live.toNat +
      outstanding owner id retire (s.after q) rest

def Safe (s : Segment) : Prop :=
  Control.Inv s.budget s.control ∧ s.rows.length = s.control.acts ∧
  (s.pending.isSome = true ↔ s.control.pc = .act) ∧ Checked s.rows ∧
  ∀ row ∈ s.rows, ∀ k : String, (row.2.map fun g => g.applied.id).count k ≤ 1

/-- Each recorded list is the exact output of its own sealed batch, not
merely a list of grants that happen to be individually authorized. -/
theorem exact_batches {b retire base s p ms rows}
    (tr : Trace b retire base s p ms rows) :
    ∀ row ∈ rows, row.2 = Dispatch.dispatch row.1 := by
  induction tr with
  | start => simp
  | applied _ _ _ ih =>
    intro row mem
    rcases List.mem_append.mp mem with old | new
    · exact ih row old
    · obtain rfl := List.mem_singleton.mp new
      rfl
  | advance _ _ _ _ _ ih | transaction _ _ _ _ _ ih | full _ _ ih |
    answer _ _ _ ih | interrupted _ _ _ ih => exact ih

theorem safe_segment {owner retire q s} (valid : Valid owner retire q s) : Safe s := by
  obtain ⟨inv, count, checked, packet⟩ := composed valid
  refine ⟨inv, count, packet, checked, ?_⟩
  intro row mem id
  rw [exact_batches valid row mem]
  exact Dispatch.ready_count row.1 id

/-- A cold cut destroys in-memory responsibility, but cannot spend the
same durable history bit on a second admission or confirmation. -/
theorem conservation {owner retire q xs} (valid : Chain owner retire q xs) (id : Nat) :
    Delivery.coldTotals owner id retire q (xs.map Segment.events) +
      outstanding owner id retire q xs + Delivery.hist q id ≤
      Delivery.hist (finish q xs) id := by
  induction xs generalizing q with
  | nil => simp [Delivery.coldTotals, outstanding, finish]
  | cons s xs ih =>
    obtain ⟨run, more⟩ := valid
    have here := Delivery.accounting owner id q s.events retire Mailbox.empty
    dsimp only at here
    rw [no_erase run id, show (Mailbox.empty id).phase.live.toNat = 0 from rfl] at here
    have later := ih more
    simp only [List.map_cons, Delivery.coldTotals, outstanding, finish, List.foldl_cons,
      Segment.after] at later ⊢
    omega

theorem stable {owner retire q xs} (valid : Chain owner retire q xs) (id : Nat) :
    (∀ s ∈ xs, Safe s) ∧
      Delivery.coldTotals owner id retire q (xs.map Segment.events) +
      outstanding owner id retire q xs + Delivery.hist q id ≤ 1 := by
  refine ⟨?_, Nat.le_trans (conservation valid id) (Delivery.hist_bit _ _)⟩
  induction xs generalizing q with
  | nil => simp
  | cons s xs ih =>
    obtain ⟨run, more⟩ := valid
    intro t mem
    rcases List.mem_cons.mp mem with rfl | rest
    · exact safe_segment run
    · exact ih more t rest

/-- Once an outstanding responsibility reaches a cold cut, the same ID
cannot be confirmed later in the chain. At-most-once permits zero. -/
theorem no_late_ack {owner retire q xs} (valid : Chain owner retire q xs) (id : Nat)
    (dropped : 0 < outstanding owner id retire q xs) :
    Delivery.coldTotals owner id retire q (xs.map Segment.events) = 0 := by
  have bound := (stable valid id).2
  omega

/-- Observing a longer execution needs no global termination hypothesis. -/
theorem every_prefix {owner retire q} (runs : Nat → Segment)
    (ok : ∀ n, Chain owner retire q ((List.range n).map runs)) (n id : Nat) :
    Safe (runs n) ∧ Delivery.coldTotals owner id retire q
      (((List.range n).map runs).map Segment.events) ≤ 1 := by
  have bound := (stable (ok n) id).2
  have here := (stable (ok (n + 1)) id).1
  exact ⟨here _ (List.mem_map.mpr ⟨n, List.mem_range.mpr (by omega), rfl⟩), by omega⟩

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

theorem extend {owner retire q xs s} (prev : Chain owner retire q xs)
    (more : Valid owner retire (finish q xs) s) : Chain owner retire q (xs ++ [s]) := by
  induction xs generalizing q with
  | nil => exact ⟨more, trivial⟩
  | cons x xs ih => exact ⟨prev.1, ih prev.2 more⟩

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
