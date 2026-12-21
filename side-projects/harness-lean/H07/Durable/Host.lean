import Init

/-! H07.5.2. A logical thread is named independently of its lock object.
The old and proposed programs differ only in how they resolve this object.
All other launch conditions are inputs, including their failure paths. -/
namespace DurableRecovery.Host

structure Key where
  database : Nat
  thread : Nat
  deriving DecidableEq, Repr

/-- A unique open guard, even if an OS PID or descriptor is recycled.
The counter is ghost state for object identity, not a persisted field. -/
structure Ticket where
  host : Nat
  epoch : Nat
  deriving DecidableEq, Repr

inductive Purpose where
  | prepare | execute
  deriving DecidableEq, Repr

inductive Phase where
  | free
  | held (host : Nat) (purpose : Purpose)
  | running (host : Nat)
  deriving DecidableEq, Repr

structure Slot where
  epoch : Nat
  phase : Phase
  deriving DecidableEq, Repr

inductive Op where
  | acquire (purpose : Purpose) (ioOK : Bool)
  | enqueue (epoch : Nat) (eligible : Bool)
  | dispatch (epoch : Nat) (eligible : Bool)
  | close (epoch : Nat)
  deriving DecidableEq, Repr

inductive Result where
  | fault | busy | granted (ticket : Ticket)
  | ignored | queued | start | finish
  deriving DecidableEq, Repr

/-- A close is the *last* release after failure, completion, or process
death. It cannot occur while a live execution still uses the guard. -/
def step (s : Slot) (host : Nat) : Op → Slot × Result
  | .acquire use ok =>
    if !ok then (s, .fault)
    else if s.phase = .free then (⟨s.epoch, .held host use⟩, .granted ⟨host, s.epoch⟩)
    else (s, .busy)
  | .enqueue g ok =>
    if s.phase = .held host .prepare ∧ g = s.epoch ∧ ok then (s, .queued)
    else (s, .ignored)
  | .dispatch g ok =>
    if s.phase = .held host .execute ∧ g = s.epoch ∧ ok then
      (⟨s.epoch, .running host⟩, .start)
    else (s, .ignored)
  | .close g =>
    if g ≠ s.epoch then (s, .ignored)
    else if s.phase = .running host then (⟨g + 1, .free⟩, .finish)
    else if s.phase = .held host .prepare ∨ s.phase = .held host .execute then (⟨g + 1, .free⟩, .ignored)
    else (s, .ignored)

theorem fault (s : Slot) (h : Nat) (use : Purpose) :
    step s h (.acquire use false) = (s, .fault) := rfl

theorem busy (s : Slot) (h : Nat) (use : Purpose) (occupied : s.phase ≠ .free) :
    step s h (.acquire use true) = (s, .busy) := by simp [step, occupied]

theorem enqueue_iff (s : Slot) (h g : Nat) (ok : Bool) :
    (step s h (.enqueue g ok)).2 = .queued ↔
      s.phase = .held h .prepare ∧ g = s.epoch ∧ ok = true := by
  simp only [step]
  split <;> simp_all

theorem dispatch_iff (s : Slot) (h g : Nat) (ok : Bool) :
    (step s h (.dispatch g ok)).2 = .start ↔
      s.phase = .held h .execute ∧ g = s.epoch ∧ ok = true := by
  simp only [step]
  split <;> simp_all

/-- Preparation produces a queue event but never a dispatch capability. -/
theorem prepare_only (e h : Nat) :
    let held := (step ⟨e, .free⟩ h (.acquire .prepare true)).1
    step held h (.enqueue e true) = (held, .queued) ∧
    step held h (.dispatch e true) = (held, .ignored) ∧
    step (step held h (.close e)).1 h (.dispatch e true) = (⟨e + 1, .free⟩, .ignored) := by
  simp [step]

/-- Eligibility is a fresh observation after acquiring the execution guard.
An earlier positive observation during preparation is insufficient. -/
theorem recheck (s : Slot) (h g : Nat) :
    step s h (.dispatch g false) = (s, .ignored) ∧
    step s h (.enqueue g false) = (s, .ignored) := by simp [step]

theorem wrong_host (s : Slot) (a b : Nat) (use : Purpose)
    (ha : s.phase = .held a use ∨ s.phase = .running a)
    (ne : a ≠ b) (g : Nat) (ok : Bool) :
    step s b (.dispatch g ok) = (s, .ignored) ∧ step s b (.close g) = (s, .ignored) := by
  rcases ha with e | e <;> simp [step, e, ne] <;> split <;> rfl

theorem epoch_mono (s : Slot) (h : Nat) (op : Op) : s.epoch ≤ (step s h op).1.epoch := by
  cases op <;> simp only [step] <;> repeat' first | split | simp_all | omega

/-- Failed setup and an interrupted active turn both permit immediate
reacquisition, conditional on a successful OS operation and eligibility.
We do not assume that a contender will be retried. -/
theorem takeover (s : Slot) (a b : Nat) (use : Purpose)
    (ha : s.phase = .held a use ∨ s.phase = .running a) :
    let released := (step s a (.close s.epoch)).1
    let next := step released b (.acquire .execute true)
    released = ⟨s.epoch + 1, .free⟩ ∧
    next.2 = .granted ⟨b, s.epoch + 1⟩ ∧
    (step next.1 b (.dispatch (s.epoch + 1) true)).2 = .start := by
  cases use <;> rcases ha with e | e <;> simp [step, e]

def live : Phase → Nat
  | .running _ => 1
  | _ => 0

def hit (actual expected : Result) : Nat := if actual = expected then 1 else 0

theorem balance (s : Slot) (h : Nat) (op : Op) :
    live s.phase + hit (step s h op).2 .start =
      live (step s h op).1.phase + hit (step s h op).2 .finish := by
  cases s with
  | mk e p =>
    cases p <;> cases op <;> simp [step, live] <;>
      repeat' first | split | simp_all [live, hit]

structure Event where
  key : Key
  host : Nat
  op : Op

abbrev World := Key × Option Nat → Slot

def empty : World := fun _ => ⟨0, .free⟩

def object (shared : Bool) (e : Event) : Key × Option Nat :=
  (e.key, if shared then none else some e.host)

def atEvent (shared : Bool) (w : World) (e : Event) :=
  step (w (object shared e)) e.host e.op

def advance (shared : Bool) (w : World) (e : Event) : World :=
  fun k => if k = object shared e then (atEvent shared w e).1 else w k

def run (shared : Bool) (w : World) (xs : List Event) := xs.foldl (advance shared) w

/-- Count starts and finishes by logical thread, not by lock object. -/
def count (shared : Bool) (key : Key) (mark : Result) (w : World) : List Event → Nat
  | [] => 0
  | e :: es =>
    (if e.key = key then hit (atEvent shared w e).2 mark else 0) +
      count shared key mark (advance shared w e) es

def slot (w : World) (key : Key) := w (key, none)

theorem unchanged (w : World) (k : Key) (e : Event) (ne : e.key ≠ k) :
    slot (advance true w e) k = slot w k := by
  simp [slot, advance, object, Ne.symm ne]

theorem same (w : World) (e : Event) :
    slot (advance true w e) e.key = (step (slot w e.key) e.host e.op).1 := by
  simp [slot, advance, atEvent, object]

theorem epoch_le (w : World) (k : Key) (xs : List Event) :
    (slot w k).epoch ≤ (slot (run true w xs) k).epoch := by
  induction xs generalizing w with
  | nil => exact Nat.le_refl _
  | cons e es ih =>
    refine Nat.le_trans ?_ (ih (advance true w e))
    by_cases eq : e.key = k
    · rw [← eq, same]
      exact epoch_mono _ _ _
    · simp [unchanged w k e eq]

/-- A retired identity remains obsolete after arbitrarily many
intervening operations, even if the same process reacquires the guard. -/
theorem stale (w : World) (k : Key) (g h : Nat) (old : g < (slot w k).epoch)
    (xs : List Event) :
    let s := slot (run true w xs) k
    step s h (.close g) = (s, .ignored) ∧
    step s h (.dispatch g true) = (s, .ignored) := by
  have ne := Nat.ne_of_lt (Nat.lt_of_lt_of_le old (epoch_le w k xs))
  simp [step, ne]

theorem intervals (w : World) (k : Key) (xs : List Event) :
    live (slot w k).phase + count true k .start w xs =
      live (slot (run true w xs) k).phase + count true k .finish w xs := by
  induction xs generalizing w with
  | nil => rfl
  | cons e es ih =>
    have tail := ih (advance true w e)
    simp only [count, run, List.foldl_cons] at tail ⊢
    by_cases eq : e.key = k
    · subst k
      have b := balance (slot w e.key) e.host e.op
      rw [same] at tail
      have obs : atEvent true w e = step (slot w e.key) e.host e.op := rfl
      simp only [if_true, obs]
      omega
    · rw [unchanged w k e eq] at tail
      simp only [if_neg eq, Nat.zero_add]
      exact tail

def Unique (shared : Bool) : Prop :=
  ∀ k xs, count shared k .finish empty xs ≤ count shared k .start empty xs ∧
    count shared k .start empty xs ≤ count shared k .finish empty xs + 1

theorem shared_unique : Unique true := by
  intro k xs
  have a := intervals empty k xs
  have bounded : live (slot (run true empty xs) k).phase ≤ 1 := by
    cases (slot (run true empty xs) k).phase <;> simp [live]
  have zero : live (slot empty k).phase = 0 := rfl
  omega

def launch (k : Key) (h : Nat) : List Event :=
  [⟨k, h, .acquire .prepare true⟩, ⟨k, h, .enqueue 0 true⟩, ⟨k, h, .close 0⟩,
   ⟨k, h, .acquire .execute true⟩, ⟨k, h, .dispatch 1 true⟩]

theorem old_not_unique : ¬ Unique false := by
  intro all
  exact absurd (all ⟨1, 7⟩ (launch ⟨1, 7⟩ 1 ++ launch ⟨1, 7⟩ 2)) (by decide)

/-- Both hosts were able to prepare before either dispatched. -/
theorem two_prepared :
    let k := Key.mk 1 7
    let xs : List Event := [
      ⟨k, 1, .acquire .prepare true⟩, ⟨k, 1, .enqueue 0 true⟩, ⟨k, 1, .close 0⟩,
      ⟨k, 2, .acquire .prepare true⟩, ⟨k, 2, .enqueue 1 true⟩, ⟨k, 2, .close 1⟩,
      ⟨k, 1, .acquire .execute true⟩, ⟨k, 1, .dispatch 2 true⟩,
      ⟨k, 2, .acquire .execute true⟩, ⟨k, 2, .dispatch 2 true⟩]
    count true k .queued empty xs = 2 ∧
    count true k .start empty xs = 1 ∧ count true k .finish empty xs = 0 := by
  decide

theorem same_thread :
    let k := Key.mk 1 7
    let xs := launch k 1 ++ launch k 2
    count true k .start empty xs = 1 ∧ count true k .finish empty xs = 0 := by
  decide

theorem different_threads :
    let a := Key.mk 1 7
    let b := Key.mk 1 8
    let xs := launch a 1 ++ launch b 2
    count true a .start empty xs = 1 ∧ count true b .start empty xs = 1 ∧
    count true a .finish empty xs = 0 ∧ count true b .finish empty xs = 0 := by
  decide

end DurableRecovery.Host
