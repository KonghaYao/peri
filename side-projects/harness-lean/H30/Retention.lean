import AgentKernel.Queue
import AgentKernel.Mailbox

/-! Charged payload, not capacity or process RSS. The window models completed
page transactions. A separate guard on scratch allocations is a proposed policy. -/
namespace H30.Retention

structure Caps where
  body : Nat
  page : Nat
  temp : Nat
  watermark : Nat

structure Window where
  live : Nat := 0
  pinned : Nat := 0
  pending : Nat := 0
  epoch : Nat := 0
  scratch : Nat := 0

inductive Op where
  | page (incoming victims : Nat)
  | detach (bytes : Nat)
  | pin (bytes : Nat)
  | ack (achieved : Nat)
  | stage (bytes : Nat)
  | free (bytes : Nat)

/-- HistoryWindow.plan_eviction uses a soft watermark and makes room
even for a single page larger than that watermark. -/
def needed (c : Caps) (w : Window) (n : Nat) :=
  w.live + n - max (min c.watermark (c.body - n)) n

theorem plan_fits (c : Caps) (w : Window) (n v : Nat)
    (fits : n ≤ min c.body c.page) (enough : needed c w n ≤ v) :
    w.live + n - v ≤ c.body := by
  unfold needed at enough
  omega

/-- Victims are the successfully detached, eligible old bytes. Pinned
includes bytes without durable ownership. Epochs are strictly increasing
on detachments in this serial abstraction. -/
def step (c : Caps) (w : Window) : Op → Window
  | .page n v =>
    if n ≤ min c.body c.page then
      if w.live + w.pending + n ≤ c.body then { w with live := w.live + n }
      else if w.pending = 0 ∧ v ≤ w.live - w.pinned ∧ needed c w n ≤ v then
        { w with live := w.live + n - v, pending := v, epoch := w.epoch + 1 }
      else w
    else w
  | .detach n =>
    if n ≤ w.live - w.pinned then
      { w with live := w.live - n, pending := w.pending + n, epoch := w.epoch + 1 }
    else w
  | .pin n => if n ≤ w.live then { w with pinned := n } else w
  | .ack a => if w.epoch ≤ a then { w with pending := 0 } else w
  | .stage n => if w.scratch + n ≤ c.temp then { w with scratch := w.scratch + n } else w
  | .free n => { w with scratch := w.scratch - n }

def charge (w : Window) := w.live + w.pending + w.scratch

def Safe (c : Caps) (w : Window) : Prop :=
  w.pinned ≤ w.live ∧ w.live ≤ c.body ∧
  w.live + w.pending ≤ c.body + min c.body c.page ∧ w.scratch ≤ c.temp

theorem preserves (c : Caps) (w : Window) (op : Op) (h : Safe c w) :
    Safe c (step c w op) := by
  unfold Safe at *
  cases op <;> simp only [step, needed] <;> (repeat' split) <;> (try simp only) <;> omega

theorem reachable (c : Caps) (ops : List Op) (w : Window) (h : Safe c w) :
    Safe c (ops.foldl (step c) w) := by
  induction ops generalizing w with
  | nil => exact h
  | cons op _ ih => exact ih _ (preserves c w op h)

theorem uniform (c : Caps) (ops : List Op) :
    charge (ops.foldl (step c) {}) ≤ c.body + min c.body c.page + c.temp := by
  have h := reachable c ops {} (by simp [Safe])
  exact Nat.add_le_add h.2.2.1 h.2.2.2

/-- On either successful path registration precedes victim removal.
Victims transfer ownership and do not make payload disappear. -/
theorem register_peak (c : Caps) (w : Window) (n v : Nat) (h : Safe c w)
    (fits : n ≤ min c.body c.page)
    (plan : w.live + w.pending + n ≤ c.body ∨
        (w.pending = 0 ∧ v ≤ w.live - w.pinned ∧ needed c w n ≤ v)) :
    charge (step c w (.page n v)) = charge w + n ∧
      charge w + n ≤ c.body + min c.body c.page + c.temp := by
  unfold Safe at h
  unfold needed at plan
  simp only [charge, step, needed, if_pos fits]
  split <;> (repeat' split) <;> (try simp only) <;> omega

theorem pending_blocks_swap (c : Caps) (w : Window) (n v : Nat)
    (p : 0 < w.pending) (pressure : c.body < w.live + w.pending + n) :
    step c w (.page n v) = w := by
  simp [step, Nat.ne_of_gt p, Nat.not_le.mpr pressure]

theorem stale_ack (c : Caps) (w : Window) (a : Nat) (h : a < w.epoch) :
    step c w (.ack a) = w := by simp [step, Nat.not_le.mpr h]

theorem oversized (c : Caps) (w : Window) (n v : Nat) (h : min c.body c.page < n) :
    step c w (.page n v) = w := by simp [step, Nat.not_le.mpr h]

theorem tight (b t watermark : Nat) :
    charge ([Op.stage t, .page b 0, .page b b].foldl (step ⟨b,b,t,watermark⟩) {}) = b + b + t := by
  by_cases h : b + b ≤ b
  · have : b = 0 := by omega
    simp [this, charge, step, needed]
  · simp [charge, step, needed, h]

theorem pinned_refusal (c : Caps) (w : Window) (n v : Nat) (locked : w.pinned = w.live)
    (pressure : c.body < w.live + n) : step c w (.page n v) = w := by
  simp only [step, needed]
  split <;> (repeat' split) <;> first | rfl | omega

/-- The admission_test.rs fixture authorizes two 300-byte victims.
Continue it through release publication and a current render ACK. -/
theorem fixture :
    let c : Caps := ⟨1000,1000,0,750⟩
    let before := [Op.page 300 0, .page 300 0, .page 300 0, .pin 300].foldl (step c) {}
    let after := step c before (.page 300 600)
    needed c before 300 = 500 ∧ after.live = 600 ∧ after.pending = 600 ∧
      charge after = 1200 ∧ charge (step c after (.ack 1)) = 600 :=
  ⟨rfl, rfl, rfl, rfl, rfl⟩

/-- An unsafe alternative which treats detachment as immediately returning
credit. Each swap keeps one byte live while no render ACK ever arrives. -/
def unchecked : Nat → Window
  | 0 => { live := 1 }
  | n+1 =>
    let w := unchecked n
    { w with live := w.live + 1 - 1, pending := w.pending + 1, epoch := w.epoch + 1 }

theorem missing_gate (n : Nat) :
    (unchecked n).live = 1 ∧ (unchecked n).pending = n ∧ (unchecked n).scratch = 0 := by
  induction n with
  | zero => exact ⟨rfl, rfl, rfl⟩
  | succ n ih => simp [unchecked, ih.1, ih.2.1, ih.2.2]

theorem unchecked_growth (cap : Nat) : cap < charge (unchecked cap) := by
  obtain ⟨live, pending, scratch⟩ := missing_gate cap
  unfold charge
  omega

/-- Each reference charges the full size of its backing. Deduplicating
by stable backing identity, rather than equal size, can only reduce it. -/
def billed (bytes : Nat → Nat) (ids : List Nat) := (ids.map bytes).sum

def unique : List Nat → List Nat
  | [] => []
  | x :: xs => if x ∈ xs then unique xs else x :: unique xs

theorem unique_mem (d : Nat) (ids : List Nat) : d ∈ unique ids ↔ d ∈ ids := by
  induction ids with
  | nil => simp [unique]
  | cons x xs ih =>
    by_cases h : x ∈ xs
    · simp [unique, h, ih]
      intro e
      subst d
      exact h
    · simp [unique, h, ih]

theorem unique_once (ids : List Nat) : (unique ids).Nodup := by
  induction ids with
  | nil => exact List.nodup_nil
  | cons x xs ih =>
    by_cases h : x ∈ xs <;> simp [unique, h, ih, unique_mem]

theorem sharing (bytes : Nat → Nat) (ids : List Nat) :
    billed bytes (unique ids) ≤ billed bytes ids := by
  induction ids with
  | nil => exact Nat.le_refl _
  | cons x xs ih =>
    by_cases h : x ∈ xs <;> simp only [unique, h, if_true, if_false, billed,
      List.map_cons, List.sum_cons] at * <;> omega

/-- A finite list of independently budgeted owners. At a snapshot, every
reference is reconciled to its owner's charge in the same byte units. -/
structure Pool where
  caps : Caps
  log : List Op
  refs : List Nat

def accounted (bytes : Nat → Nat) (p : Pool) : Prop :=
  billed bytes p.refs = charge (p.log.foldl (step p.caps) {})

def ceiling (p : Pool) := p.caps.body + min p.caps.body p.caps.page + p.caps.temp

theorem billed_append (bytes : Nat → Nat) (xs ys : List Nat) :
    billed bytes (xs ++ ys) = billed bytes xs + billed bytes ys := by
  unfold billed
  induction xs with
  | nil => simp
  | cons _ _ ih => simp only [List.cons_append, List.map_cons, List.sum_cons, ih, Nat.add_assoc]

theorem combined (bytes : Nat → Nat) (pools : List Pool)
    (reconciled : ∀ p ∈ pools, accounted bytes p) :
    billed bytes (unique (pools.flatMap Pool.refs)) ≤ (pools.map ceiling).sum := by
  apply Nat.le_trans (sharing _ _)
  induction pools with
  | nil => exact Nat.le_refl _
  | cons p ps ih =>
    have head : billed bytes p.refs ≤ ceiling p := by
      rw [show billed bytes p.refs = _ from reconciled p (by simp)]
      exact uniform p.caps p.log
    have tail := ih (fun q h => reconciled q (List.mem_cons_of_mem _ h))
    rw [List.flatMap_cons, billed_append, List.map_cons, List.sum_cons]
    exact Nat.add_le_add head tail

theorem one_slot (cap : Nat) :
    ∃ ids : List Nat, ids.length = 1 ∧ cap < billed id ids := by
  exact ⟨[cap + 1], rfl, by simp [billed]⟩

open AgentKernel

/-- A one-slot FIFO is drained after each fresh arrival. Each successful
handoff reaches the ordinary mailbox. No model consumption is scheduled. -/
def stocked : Nat → Mailbox.State
  | 0 => Mailbox.empty
  | n+1 => (Queue.serve [] [n] 1).foldl
      (fun s d => Mailbox.step (fun _ => false) s (.receive d)) (stocked n)

theorem admitted (n : Nat) :
    Queue.offer 1 [] (List.range n) n = .accept := by
  rw [Queue.accept_iff]
  simp

theorem drained (n : Nat) : (Queue.wait [] [n] 1).length = 0 := by
  rw [Queue.wait_length]
  rfl

theorem stocked_at (n d : Nat) :
    stocked n d = if d < n then ⟨.ready, true⟩ else ⟨.missing, false⟩ := by
  induction n with
  | zero => simp [stocked, Mailbox.empty]
  | succ n ih =>
    simp only [stocked, Queue.serve, List.nil_append, List.take_succ_cons, List.take_zero,
      List.foldl_cons, List.foldl_nil, Mailbox.step, ih]
    by_cases h : n = d
    · subst d; simp
    · by_cases k : d < n
      · simp [h, k, Nat.lt_succ_of_lt k]
      · have j : ¬ d < n+1 := by omega
        simp [h, k, j]

/-- Count distinct raw records in [0,n), charging one byte per record. -/
def rawCount (s : Mailbox.State) : Nat → Nat
  | 0 => 0
  | n+1 => rawCount s n + (s n).raw.toNat

theorem raw_full (s : Mailbox.State) (n : Nat) (h : ∀ d < n, Mailbox.Protected s d) :
    rawCount s n = n := by
  induction n with
  | zero => rfl
  | succ n ih =>
    rw [rawCount, ih (fun d hd => h d (Nat.lt_succ_of_lt hd)), (h n (by omega)).2]
    rfl

/-- Arbitrary interleaved compactions, failures and retries without
confirmation cannot restore a uniform bound after these arrivals. -/
theorem backlog (cap : Nat) (events : List Mailbox.Event)
    (no : ∀ d < cap + 1,
      Mailbox.confirmations (fun _ => false) (stocked (cap + 1)) events d = 0) :
    cap < rawCount (events.foldl (Mailbox.step (fun _ => false)) (stocked (cap + 1)))
      (cap + 1) := by
  apply Nat.lt_of_lt_of_eq (Nat.lt_succ_self cap)
  symm
  apply raw_full
  intro d hd
  apply Mailbox.survives _ _ _ _ _ (no d hd)
  simp [Mailbox.Protected, stocked_at, hd, Mailbox.Phase.live]

theorem unbounded (cap : Nat) : cap < rawCount (stocked (cap+1)) (cap+1) :=
  backlog cap [] (by intros; rfl)

end H30.Retention
