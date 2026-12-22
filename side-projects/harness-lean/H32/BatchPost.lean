import H32.PostChoice
import H32.BatchExecution

/-! Continuations after the *observed* intermediate version [2,2].
The first write is sunk. If its receipt already gave a usable current
snapshot, both strict methods may use it. Otherwise each must refresh.
No intervening writer is assumed during these finite continuations. -/
namespace H32.BatchPost

open Tokens BatchCommit BatchResolve

def old : Snapshot := ⟨0, Reprice.post.observed⟩
def live : Snapshot := ⟨1, Reprice.post.file⟩
def bare : Request := [([2], [9])]
def full : Request := [([2,2], [2,9])]

abbrev write := BatchExecution.execute

theorem observations :
    write old old [([1], [2])] = some live ∧
    prepare old.doc bare = some [1,9] ∧ write old live bare = none ∧
    prepare live.doc bare = none ∧ write live live bare = none ∧
    write live live full = some ⟨2, Impact.goal⟩ := by decide

/-- The snapshot ID in the write belongs to the frame. Success returns
both fixed and per-item fields. A rejection returns only its diagnostic. -/
structure Extra where
  frame : Turn
  mark : Turn
  labels : Nat
  stale : Nat

inductive Path where
  | prior (x : PostChoice.Path)
  | refresh | retry | readyBatch | readyTag

def current : Impact.State := ⟨live.doc, live.doc⟩

/-- A new read observes exactly the state left by the preceding attempt. -/
def observed (p : Reprice.Fields) (ready : Bool) : Path → Option Splice.Text
  | .prior x => some (Reprice.replay p Reprice.post (PostChoice.calls x)).1.file
  | .refresh => (write live live full).map Snapshot.doc
  | .retry =>
    let next := (write old live bare).getD live
    (write next next full).map Snapshot.doc
  | .readyBatch => if ready then (write live live full).map Snapshot.doc else none
  | .readyTag => if ready then (Reprice.apply current .tagged).map Impact.State.file else none

def valid (p : Reprice.Fields) (ready : Bool) (x : Path) :=
  observed p ready x = some Impact.goal

theorem valid_iff (p : Reprice.Fields) (ready : Bool) (x : Path) :
    valid p ready x ↔ match x with
      | .readyBatch | .readyTag => ready = true
      | _ => True := by
  cases x with
  | prior y =>
    have h := PostChoice.valid p y
    exact iff_true_intro (congrArg some h)
  | refresh | retry => exact iff_true_intro rfl
  | readyBatch | readyTag => cases ready <;> simp only [valid, observed] <;> decide

def success (p : Reprice.Fields) (b : Extra) : Turn :=
  (b.frame.1 + b.mark.1 + (p.context + p.old) + (p.context + p.new),
   b.frame.2 + b.mark.2)

def stale (p : Reprice.Fields) (b : Extra) : Turn :=
  (b.frame.1 + b.mark.1 + p.old + p.new, b.stale)

def trace (p : Reprice.Fields) (b : Extra) : Path → List Turn
  | .prior x => Reprice.trace p (PostChoice.calls x)
  | .refresh => [(p.read.1, p.read.2 + b.labels), success p b]
  | .retry => [stale p b, (p.read.1, p.read.2 + b.labels), success p b]
  | .readyBatch => [success p b]
  | .readyTag => [Reprice.measure p .tagged true]

def cost (p : Reprice.Fields) (b : Extra) (x : Path) := fresh (trace p b x)

theorem retry (p : Reprice.Fields) (b : Extra) :
    cost p b .retry = cost p b .refresh +
      (b.frame.1 + b.mark.1 + p.old + p.new + b.stale) := by
  simp [cost, fresh, trace, size, stale, Nat.add_comm]

def batch (ready : Bool) : Path := if ready then .readyBatch else .refresh
def tagged (ready : Bool) : Path := if ready then .readyTag else .prior .refresh

/-- Lowering the common refresh requirement can only reduce *marginal*
cost. To compare first-write protocols, also charge for their receipts. -/
theorem refresh_cost (p : Reprice.Fields) (b : Extra) :
    cost p b .refresh = cost p b .readyBatch + (size p.read + b.labels) ∧
    cost p b (.prior .refresh) = cost p b .readyTag + (size p.read + p.labels) := by
  simp only [cost, trace, PostChoice.calls, (Reprice.paths p).2.2.1]
  simp [fresh, size, Reprice.measure, Reprice.frame, Reprice.payload]
  omega

def least (p : Reprice.Fields) (b : Extra) (ready : Bool) :=
  min (cost p b (.prior .literal)) (min (cost p b (.prior .patch))
    (min (cost p b (tagged ready)) (cost p b (batch ready))))

theorem lower_iff (p : Reprice.Fields) (b : Extra) (ready : Bool) (z : Nat) :
    (∀ x, valid p ready x → z ≤ cost p b x) ↔ z ≤ least p b ready := by
  simp only [least, Nat.le_min]
  constructor
  · intro h
    exact ⟨h _ ((valid_iff ..).mpr trivial), h _ ((valid_iff ..).mpr trivial),
      h _ (by cases ready <;> simp [valid_iff, tagged]),
      h _ (by cases ready <;> simp [valid_iff, batch])⟩
  · rintro ⟨hc, hp, ht, hb⟩ x hx
    obtain ⟨rb, rt⟩ := refresh_cost p b
    have hz : z ≤ cost p b .refresh := by
      cases ready
      · exact hb
      · change z ≤ cost p b .readyBatch at hb
        omega
    cases x with
    | prior y =>
      apply Nat.le_trans _ (PostChoice.lower p y)
      refine Nat.le_min.mpr ⟨hc, Nat.le_min.mpr ⟨hp, ?_⟩⟩
      change z ≤ cost p b (.prior .refresh)
      cases ready
      · exact ht
      · change z ≤ cost p b .readyTag at ht
        omega
    | refresh => exact hz
    | retry => rw [retry]; exact Nat.le_trans hz (Nat.le_add_right _ _)
    | readyBatch => rw [show ready = true from (valid_iff ..).mp hx] at hb; exact hb
    | readyTag => rw [show ready = true from (valid_iff ..).mp hx] at ht; exact ht

theorem attained (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    ∃ x, valid p ready x ∧ cost p b x = least p b ready := by
  apply Classical.byContradiction
  intro h
  have hl := (lower_iff p b ready _).mpr (Nat.le_refl (least p b ready))
  have bad : least p b ready + 1 ≤ least p b ready := by
    apply (lower_iff p b ready _).mp
    intro x hx
    have ne : cost p b x ≠ least p b ready := fun e => h ⟨x, hx, e⟩
    have := hl x hx
    omega
  omega

def Optimal (p : Reprice.Fields) (b : Extra) (ready : Bool) (x : Path) :=
  valid p ready x ∧ ∀ y, valid p ready y → cost p b x ≤ cost p b y

theorem optimal_iff (p : Reprice.Fields) (b : Extra) (ready : Bool) (x : Path) :
    Optimal p b ready x ↔ valid p ready x ∧ cost p b x = least p b ready := by
  rw [Optimal, lower_iff]
  apply and_congr_right
  intro hx
  have hl := (lower_iff p b ready _).mpr (Nat.le_refl (least p b ready)) x hx
  omega

def read (p : Reprice.Fields) (ready : Bool) (labels : Nat) :=
  if ready then 0 else size p.read + labels

theorem prices (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    cost p b (.prior .literal) = p.new + (size p.literal + p.old + 2*p.context) ∧
    cost p b (.prior .patch) =
      p.new + (size p.patch + p.marks + p.context + p.old + 2*p.edges) ∧
    cost p b (tagged ready) =
      p.new + (read p ready p.labels + size p.snapshot + p.anchor + p.edges) ∧
    cost p b (batch ready) =
      p.new + (read p ready b.labels + size b.frame + size b.mark + p.old + 2*p.context) := by
  obtain ⟨c, a, t, _⟩ := Reprice.paths p
  cases ready <;>
    simp [cost, batch, tagged, trace, PostChoice.calls, c, a, t, fresh,
      success, size, read, Reprice.measure, Reprice.payload, Reprice.frame] <;> omega

theorem minimum (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    least p b ready = p.new + min (size p.literal + p.old + 2*p.context)
      (min (size p.patch + p.marks + p.context + p.old + 2*p.edges)
        (min (read p ready p.labels + size p.snapshot + p.anchor + p.edges)
          (read p ready b.labels + size b.frame + size b.mark + p.old + 2*p.context))) := by
  obtain ⟨c, a, t, w⟩ := prices p b ready
  rw [least, c, a, t, w]
  simp only [Nat.add_min_add_left]

/-- Here batch and ordinary exact use the same disambiguating fragment.
With one site left, only the frame, marker and any extra read distinguish them. -/
theorem batch_iff (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    let k := read p ready b.labels + size b.frame + size b.mark
    Optimal p b ready (batch ready) ↔
      k ≤ size p.literal ∧
      k + p.context ≤ size p.patch + p.marks + 2*p.edges ∧
      k + p.old + 2*p.context ≤ read p ready p.labels + size p.snapshot + p.anchor + p.edges := by
  intro k
  have ok : valid p ready (batch ready) := by cases ready <;> simp [batch, valid_iff]
  rw [Optimal, and_iff_right ok, lower_iff, minimum, (prices p b ready).2.2.2,
    Nat.add_le_add_iff_left, Nat.le_min, Nat.le_min, Nat.le_min]
  unfold k
  omega

theorem retry_iff (p : Reprice.Fields) (b : Extra) (ready : Bool) :
    Optimal p b ready .retry ↔ Optimal p b ready .refresh ∧
      b.frame.1 + b.mark.1 + p.old + p.new + b.stale = 0 := by
  have ok : valid p ready .refresh := (valid_iff ..).mpr trivial
  have hl := (lower_iff p b ready _).mpr (Nat.le_refl (least p b ready)) _ ok
  simp only [optimal_iff, valid_iff, true_and, retry]
  omega

/-- If the only change to the first write is a more informative receipt,
its premium must fit both the savings against refreshing and the ceiling
imposed by the two continuations that need no snapshot. -/
theorem receipt_iff (p : Reprice.Fields) (b : Extra) (premium : Nat) :
    let cap := min (size p.literal + p.old + 2*p.context)
      (size p.patch + p.marks + p.context + p.old + 2*p.edges)
    let h := size p.snapshot + p.anchor + p.edges
    let w := size b.frame + size b.mark + p.old + 2*p.context
    premium + least p b true < least p b false ↔
      premium + min h w < cap ∧
      premium + min h w < min (size p.read + p.labels + h) (size p.read + b.labels + w) := by
  intro cap h w
  have form (ready : Bool) :
      least p b ready = p.new + min cap
        (min (read p ready p.labels + h) (read p ready b.labels + w)) := by
    simp only [minimum, cap, h, w, Nat.min_assoc, Nat.add_assoc]
  rw [form, form]
  simp only [read, if_true, Bool.false_eq_true, if_false, Nat.zero_add]
  generalize min h w = hot
  generalize min (size p.read + p.labels + h) (size p.read + b.labels + w) = cold
  omega

end H32.BatchPost
