import AgentKernel.Joint

/-! One owner across cold starts. Each segment is a prefix of a
single executor run. No in-memory packet or mailbox is reused after death.
Run boundaries are supplied by the host; there is no automatic new admission. -/
namespace AgentKernel.Core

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

theorem extend {owner retire q xs s} (prev : Chain owner retire q xs)
    (more : Valid owner retire (finish q xs) s) : Chain owner retire q (xs ++ [s]) := by
  induction xs generalizing q with
  | nil => exact ⟨more, trivial⟩
  | cons x xs ih => exact ⟨prev.1, ih prev.2 more⟩

end AgentKernel.Core
